use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::net::{SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirEntryExt, FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use crate::namespace::{
    CgroupNs, IpcNs, NetNs, NsKind, NsState, PidNs, TcpEndpoint, TimeNs, UdpEndpoint, UserNs,
    UtsNs,
};
use crate::procfs::{KernelFs, ProcInfo, VEntry};
use crate::tty::TtyState;

pub const ENOENT: i64 = -2;
pub const EBADF: i64 = -9;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;

static PIPE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// fstat result: real host metadata for regular files/dirs,
/// synthetic values for pipes/sockets/virtual files.
pub struct FStat {
    pub mode: u32,
    pub size: i64,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
}

pub struct SocketState {
    pub domain: i32,
    pub kind: i32,
    pub udp: Option<UdpSocket>,
    pub tcp: Option<TcpStream>,
    pub listener: Option<TcpListener>,
    pub connected_udp: Option<SocketAddr>,
    pub bound: Option<SocketAddr>,
    pub listening: bool,
    /// AF_UNIX pathname bound by bind(2), guest-absolute.
    pub unix_path: Option<String>,
    /// Net namespace the socket was created in; setns does not
    /// move existing sockets, as on Linux.
    pub net: Rc<NetNs>,
    /// Virtual loopback endpoint when bound inside a non-initial
    /// net namespace (no host socket exists there).
    pub vtcp: Option<Rc<TcpEndpoint>>,
    pub vudp: Option<Rc<UdpEndpoint>>,
    /// Netlink request queue (AF_NETLINK route dumps).
    pub netlink_queue: VecDeque<Vec<u8>>,
    pub netlink_port: u32,
}

impl SocketState {
    /// fork/dup copy: the host sockets duplicate like real fds, so a
    /// child inherits its parent's connections instead of losing them.
    fn try_clone(&self) -> Option<SocketState> {
        Some(SocketState {
            domain: self.domain,
            kind: self.kind,
            udp: match &self.udp {
                Some(u) => Some(u.try_clone().ok()?),
                None => None,
            },
            tcp: match &self.tcp {
                Some(t) => Some(t.try_clone().ok()?),
                None => None,
            },
            listener: match &self.listener {
                Some(l) => Some(l.try_clone().ok()?),
                None => None,
            },
            connected_udp: self.connected_udp,
            bound: self.bound,
            listening: self.listening,
            unix_path: self.unix_path.clone(),
            net: Rc::clone(&self.net),
            vtcp: self.vtcp.clone(),
            vudp: self.vudp.clone(),
            netlink_queue: self.netlink_queue.clone(),
            netlink_port: self.netlink_port,
        })
    }
}

pub struct Pipe {
    pub id: u32,
    pub buf: VecDeque<u8>,
    pub writers: usize,
    /// Monotonic byte count ever written: edge-triggered epoll
    /// compares it across waits so a drain+refill between two
    /// epoll_pwait calls still counts as a new edge.
    pub total_written: u64,
}

pub type PipeQueue = Rc<RefCell<Pipe>>;

// epoll event bits (asm-generic / linux/eventpoll.h).
pub const EPOLLIN: u32 = 0x001;
pub const EPOLLPRI: u32 = 0x002;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDNORM: u32 = 0x040;
pub const EPOLLRDBAND: u32 = 0x080;
pub const EPOLLWRNORM: u32 = 0x100;
pub const EPOLLWRBAND: u32 = 0x200;
pub const EPOLLMSG: u32 = 0x400;
pub const EPOLLRDHUP: u32 = 0x2000;
pub const EPOLLEXCLUSIVE: u32 = 1 << 28;
pub const EPOLLWAKEUP: u32 = 1 << 29;
pub const EPOLLONESHOT: u32 = 1 << 30;
pub const EPOLLET: u32 = 1 << 31;

#[derive(Clone)]
pub struct EpollInterest {
    pub events: u32,
    pub data: u64,
    /// Edge/oneshot bookkeeping: `was_ready` is the readiness seen
    /// at the last wait that reported (or observed) this interest,
    /// `level` the monotonic activity token at that moment, and
    /// `armed` false after an EPOLLONESHOT report until re-armed
    /// by EPOLL_CTL_MOD.
    pub was_ready: bool,
    pub level: u64,
    pub armed: bool,
    /// Set by ADD/MOD: a fresh registration reports current
    /// readiness once even in edge-triggered mode.
    pub fresh: bool,
}

#[derive(Default)]
pub struct EpollState {
    pub interests: BTreeMap<i32, EpollInterest>,
}

pub struct EventFdState {
    pub counter: u64,
    pub semaphore: bool,
    /// Monotonic total ever written, for edge-triggered epoll
    /// (the counter itself resets on read).
    pub total: u64,
}

pub struct TimerFdState {
    pub clockid: i32,
    pub deadline: Option<std::time::Instant>,
    pub interval: std::time::Duration,
    pub pending: u64,
    pub total: u64,
}

impl TimerFdState {
    pub fn refresh(&mut self) {
        let now = std::time::Instant::now();
        while let Some(d) = self.deadline {
            if d > now {
                break;
            }
            self.pending += 1;
            self.total += 1;
            if self.interval.is_zero() {
                self.deadline = None;
            } else {
                self.deadline = Some(d + self.interval);
            }
        }
    }
}

#[derive(Clone)]
pub struct InotifyEvent {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: String,
}

pub struct InotifyWatch {
    pub host: PathBuf,
    pub mask: u32,
    pub exists: bool,
    pub mtime_ns: i128,
    pub size: u64,
    pub is_dir: bool,
    pub entries: BTreeSet<String>,
}

#[derive(Default)]
pub struct InotifyState {
    pub watches: BTreeMap<i32, InotifyWatch>,
    pub queue: VecDeque<InotifyEvent>,
    pub next_wd: i32,
    pub total: u64,
}

pub type UnixPending =
    Rc<RefCell<VecDeque<(PipeQueue, PipeQueue, Option<SocketAddr>, Option<SocketAddr>)>>>;

/// A namespace object behind an ns fd.
#[derive(Clone)]
pub enum NsObject {
    Mnt(Rc<RefCell<KernelFs>>),
    Uts(Rc<UtsNs>),
    Ipc(Rc<IpcNs>),
    User(Rc<UserNs>),
    Pid(Rc<PidNs>),
    Net(Rc<NetNs>),
    Cgroup(Rc<CgroupNs>),
    Time(Rc<TimeNs>),
}

impl NsObject {
    pub fn kind(&self) -> NsKind {
        match self {
            NsObject::Mnt(_) => NsKind::Mnt,
            NsObject::Uts(_) => NsKind::Uts,
            NsObject::Ipc(_) => NsKind::Ipc,
            NsObject::User(_) => NsKind::User,
            NsObject::Pid(_) => NsKind::Pid,
            NsObject::Net(_) => NsKind::Net,
            NsObject::Cgroup(_) => NsKind::Cgroup,
            NsObject::Time(_) => NsKind::Time,
        }
    }
    pub fn id(&self) -> u64 {
        match self {
            NsObject::Mnt(k) => k.borrow().mnt_ns,
            NsObject::Uts(n) => n.id,
            NsObject::Ipc(n) => n.id,
            NsObject::User(n) => n.id,
            NsObject::Pid(n) => n.id,
            NsObject::Net(n) => n.id,
            NsObject::Cgroup(n) => n.id,
            NsObject::Time(n) => n.id,
        }
    }
}

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    File(File),
    Socket(SocketState),
    /// A pipe end: both ends share one queue (Rc so fork keeps sharing).
    PipeRead(PipeQueue),
    PipeWrite(PipeQueue),
    /// /dev/ptmx master: reads what the slave writes, writes what the
    /// slave reads. apt runs dpkg on a pty slave when its stdout is a
    /// terminal, so without this `apt-get install` deadlocks in the
    /// terminal-forwarding child.
    PtyMaster {
        id: u32,
        from_slave: PipeQueue,
        to_slave: PipeQueue,
    },
    /// /dev/pts/<id> slave end of the same pair.
    PtySlave {
        from_master: PipeQueue,
        to_master: PipeQueue,
    },
    /// /dev/null: reads EOF, writes vanish.
    Null,
    /// /dev/zero: reads NUL bytes, writes vanish.
    Zero,
    /// /dev/full: reads NUL bytes, writes fail ENOSPC.
    Full,
    /// A generated proc/sys file (or tmpfs file): content is shared
    /// so dup/fork share the offset, like a real open file description.
    Virtual {
        path: String,
        data: Rc<RefCell<Vec<u8>>>,
        pos: Rc<RefCell<usize>>,
        mode: u32,
        ino: u64,
        writable: bool,
    },
    /// A generated proc/sys/tmpfs directory listing.
    VirtualDir {
        path: String,
        entries: Vec<VEntry>,
        cursor: Rc<RefCell<usize>>,
    },
    /// epoll instance: interests keyed by guest fd number in the
    /// owning process; dup/fork share the instance like a real
    /// open file description.
    Epoll(Rc<RefCell<EpollState>>),
    EventFd(Rc<RefCell<EventFdState>>),
    TimerFd(Rc<RefCell<TimerFdState>>),
    /// signalfd: mask of signals dequeued by read(2). The pending
    /// queue itself lives on Vfs (shared by every signalfd).
    SignalFd { mask: u64 },
    Inotify(Rc<RefCell<InotifyState>>),
    /// One end of an AF_UNIX stream pair (socketpair or a connected
    /// pathname socket): reads rx, writes tx.
    StreamPair {
        rx: PipeQueue,
        tx: PipeQueue,
        shut_read: bool,
        shut_write: bool,
        /// Virtual TCP addresses when this pair is a loopback
        /// connection inside an isolated net namespace.
        local: Option<SocketAddr>,
        peer: Option<SocketAddr>,
    },
    /// An open /proc/<pid>/ns/<kind> file: the namespace object
    /// itself, for setns(2).
    Ns(NsObject),
    /// Listening AF_UNIX pathname socket: connect(2) from another
    /// guest fd queues the server end of a fresh pair here.
    UnixListener {
        path: String,
        pending: UnixPending,
    },
    /// A directory opened for reading: getdents64 walks it from `cursor`,
    /// the index of the next entry in the virtual list (".", "..", then
    /// the host entries by name) — the cookie d_off hands back is that
    /// index, so the walk needs no stored position beyond it.
    Dir {
        host: PathBuf,
        cursor: usize,
    },
}

impl Fd {
    /// Duplicate this fd entry for fork/dup, bumping pipe writer
    /// counts for every write end the copy holds.
    fn dup_entry(&self) -> Option<Fd> {
        Some(match self {
            Fd::File(f) => Fd::File(f.try_clone().ok()?),
            Fd::Dir { host, cursor } => Fd::Dir {
                host: host.clone(),
                cursor: *cursor,
            },
            Fd::Stdin => Fd::Stdin,
            Fd::Stdout => Fd::Stdout,
            Fd::Stderr => Fd::Stderr,
            Fd::Socket(s) => Fd::Socket(s.try_clone()?),
            Fd::PipeRead(q) => Fd::PipeRead(Rc::clone(q)),
            Fd::PipeWrite(q) => {
                q.borrow_mut().writers += 1;
                Fd::PipeWrite(Rc::clone(q))
            }
            Fd::PtyMaster {
                id,
                from_slave,
                to_slave,
            } => {
                to_slave.borrow_mut().writers += 1;
                Fd::PtyMaster {
                    id: *id,
                    from_slave: Rc::clone(from_slave),
                    to_slave: Rc::clone(to_slave),
                }
            }
            Fd::PtySlave {
                from_master,
                to_master,
            } => {
                to_master.borrow_mut().writers += 1;
                Fd::PtySlave {
                    from_master: Rc::clone(from_master),
                    to_master: Rc::clone(to_master),
                }
            }
            Fd::Null => Fd::Null,
            Fd::Zero => Fd::Zero,
            Fd::Full => Fd::Full,
            Fd::Virtual { path, data, pos, mode, ino, writable } => Fd::Virtual {
                path: path.clone(),
                data: Rc::clone(data),
                pos: Rc::clone(pos),
                mode: *mode,
                ino: *ino,
                writable: *writable,
            },
            Fd::VirtualDir { path, entries, cursor } => Fd::VirtualDir {
                path: path.clone(),
                entries: entries.clone(),
                cursor: Rc::clone(cursor),
            },
            Fd::Epoll(s) => Fd::Epoll(Rc::clone(s)),
            Fd::EventFd(s) => Fd::EventFd(Rc::clone(s)),
            Fd::TimerFd(s) => Fd::TimerFd(Rc::clone(s)),
            Fd::SignalFd { mask } => Fd::SignalFd { mask: *mask },
            Fd::Inotify(s) => Fd::Inotify(Rc::clone(s)),
            Fd::StreamPair {
                rx,
                tx,
                shut_read,
                shut_write,
                local,
                peer,
            } => {
                if !shut_write {
                    tx.borrow_mut().writers += 1;
                }
                Fd::StreamPair {
                    rx: Rc::clone(rx),
                    tx: Rc::clone(tx),
                    shut_read: *shut_read,
                    shut_write: *shut_write,
                    local: *local,
                    peer: *peer,
                }
            }
            Fd::Ns(obj) => Fd::Ns(obj.clone()),
            Fd::UnixListener { path, pending } => Fd::UnixListener {
                path: path.clone(),
                pending: Rc::clone(pending),
            },
        })
    }

    /// The queue this fd is a writer of, if any: closing the fd must
    /// drop that queue's writer count so readers see EOF/hangup.
    fn write_queue(&self) -> Option<&PipeQueue> {
        match self {
            Fd::PipeWrite(q) => Some(q),
            Fd::PtyMaster { to_slave, .. } => Some(to_slave),
            Fd::PtySlave { to_master, .. } => Some(to_master),
            // A shut-down write side already dropped its writer
            // count at shutdown(2); close must not drop it again.
            Fd::StreamPair { tx, shut_write: false, .. } => Some(tx),
            _ => None,
        }
    }

    /// The queue this fd reads from, if it is pipe-like.
    fn read_queue(&self) -> Option<&PipeQueue> {
        match self {
            Fd::PipeRead(q) => Some(q),
            Fd::PtyMaster { from_slave, .. } => Some(from_slave),
            Fd::PtySlave { from_master, .. } => Some(from_master),
            Fd::StreamPair { rx, .. } => Some(rx),
            _ => None,
        }
    }
}

/// An O_TMPFILE backing file. The path is shared (Rc) across fork and
/// dup: closing one process's copy must not unlink the file while
/// another process still holds the fd — apt creates the temp file,
/// forks a method child whose exec closes its CLOEXEC copy, and only
/// then links the file into place from the parent. `take` on linkat
/// also stops a later close in any holder deleting the renamed file.
pub type TmpFile = Rc<RefCell<Option<PathBuf>>>;

pub struct Vfs {
    pub(crate) root: PathBuf,
    /// Rootfs as constructed; pivot_root/chroot move `root`, and
    /// fd targets under the old root are reported via /oldroot.
    pub(crate) orig_root: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) fds: BTreeMap<i32, Fd>,
    pub(crate) cloexec: BTreeSet<i32>,
    pub(crate) nonblock: BTreeSet<i32>,
    /// Mount table + hostname + tmpfs stores, shared across fork
    /// until unshare(CLONE_NEWNS) clones it (procfs.rs).
    pub(crate) kernel: Rc<RefCell<KernelFs>>,
    /// This process's namespace bundle (user/pid/net/ipc/cgroup/
    /// uts/time). Fork shares the objects; unshare/setns replace
    /// individual references.
    pub ns: NsState,
    /// Global guest process registry, shared across fork so /proc
    /// sees the whole tree; visibility is filtered by pid
    /// namespace at lookup time.
    pub proc_registry: Rc<RefCell<BTreeMap<i32, ProcInfo>>>,
    /// Identity of the owning process for /proc/self; the runtime
    /// refreshes it (and `processes`) before path syscalls.
    pub(crate) current: ProcInfo,
    pub(crate) processes: Vec<ProcInfo>,
    /// Guest cwd when it is not simply the host cwd under root
    /// (virtual dirs, chroot).
    pub(crate) cwd_guest: Option<String>,
    tmp_files: BTreeMap<i32, TmpFile>,
    /// Live pty pairs by id: (master->slave queue, slave->master queue).
    pub(crate) ptys: BTreeMap<u32, (PipeQueue, PipeQueue)>,
    pub tty: TtyState,
    pub pending_signals: VecDeque<i32>,
    /// Blocked signals captured for signalfd readers (the runtime
    /// moves them here instead of delivering), plus a monotonic
    /// count for edge-triggered epoll.
    pub signal_queue: VecDeque<i32>,
    pub signal_total: u64,
    /// AF_UNIX listening pathname sockets by guest path, shared
    /// across fork so a child can connect to a parent's listener.
    pub unix_listeners: Rc<RefCell<BTreeMap<String, UnixPending>>>,
    pub stdout_buf: Vec<u8>,
    pub stderr_buf: Vec<u8>,
    /// Sorted host directory listings for getdents64, keyed by
    /// host path and validated against the directory's
    /// (ino, mtime, mtime_nsec, size). Without it every
    /// getdents64 call — including the EOF call that ends each
    /// listing — re-read, re-sorted and re-allocated the whole
    /// directory. Guest mutations clear it via
    /// `clear_dir_cache` (syscall layer), so create/delete/
    /// rename between listings is always seen.
    dir_cache: BTreeMap<PathBuf, (u64, i64, i64, u64, Rc<Vec<(u64, u8, Vec<u8>)>>)>,
    /// Guest-absolute path -> host path after guest-side symlink
    /// resolution. resolve_follow otherwise stats every ancestor
    /// component on the host for every openat/stat (Go's package
    /// loading stats thousands of deep paths). Cleared with the
    /// dir cache on any guest mutation (create/unlink/rename/
    /// symlink/mount/chroot/setns), so a changed link is seen.
    resolve_cache: std::cell::RefCell<BTreeMap<String, PathBuf>>,
}

impl Vfs {
    pub fn new(root: PathBuf) -> Self {
        let mut fds = BTreeMap::new();
        fds.insert(0, Fd::Stdin);
        fds.insert(1, Fd::Stdout);
        fds.insert(2, Fd::Stderr);
        let cwd = if root.join("root").is_dir() {
            root.join("root")
        } else {
            root.clone()
        };
        Self {
            orig_root: root.clone(),
            root,
            cwd,
            fds,
            cloexec: BTreeSet::new(),
            nonblock: BTreeSet::new(),
            tmp_files: BTreeMap::new(),
            ptys: BTreeMap::new(),
            kernel: Rc::new(RefCell::new(KernelFs::new())),
            ns: NsState::initial(crate::procfs::HOSTNAME_DEFAULT),
            proc_registry: Rc::new(RefCell::new(BTreeMap::new())),
            current: ProcInfo::new(1, "/bin/sh"),
            processes: Vec::new(),
            cwd_guest: None,
            tty: TtyState::new(),
            pending_signals: VecDeque::new(),
            signal_queue: VecDeque::new(),
            signal_total: 0,
            unix_listeners: Rc::new(RefCell::new(BTreeMap::new())),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
            dir_cache: BTreeMap::new(),
            resolve_cache: std::cell::RefCell::new(BTreeMap::new()),
        }
    }

    /// Drop cached directory listings after a guest mutation
    /// (create/unlink/rename/mkdir/...). Cheap: mutations are
    /// rare next to traversals, and the cache rebuilds lazily.
    pub fn clear_dir_cache(&mut self) {
        self.dir_cache.clear();
        self.resolve_cache.borrow_mut().clear();
    }

    /// Feed host input through the tty line discipline; echo lands in
    /// `stdout_buf` and generated signals queue in `pending_signals`.
    /// Returns the first generated signal, if any.
    pub fn write_stdin(&mut self, data: &[u8]) -> Option<i32> {
        let mut echo = Vec::new();
        let mut signals = VecDeque::new();
        self.tty.feed_input(data, &mut echo, &mut signals);
        self.stdout_buf.extend_from_slice(&echo);
        let first = signals.front().copied();
        self.pending_signals.extend(signals);
        first
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Snapshot for clone/fork: duplicated fd table, independent tty input
    /// queues (both sides then diverge, as after a real fork).
    pub fn fork_child(&self) -> Vfs {
        let mut fds = BTreeMap::new();
        for (&fd, entry) in &self.fds {
            if let Some(cloned) = entry.dup_entry() {
                fds.insert(fd, cloned);
            }
        }
        Vfs {
            orig_root: self.orig_root.clone(),
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            fds,
            cloexec: self.cloexec.clone(),
            nonblock: self.nonblock.clone(),
            tmp_files: self.tmp_files.clone(),
            ptys: self.ptys.clone(),
            kernel: Rc::clone(&self.kernel),
            ns: self.ns.clone(),
            proc_registry: Rc::clone(&self.proc_registry),
            current: self.current.clone(),
            processes: self.processes.clone(),
            cwd_guest: self.cwd_guest.clone(),
            tty: self.tty.clone(),
            pending_signals: VecDeque::new(),
            signal_queue: self.signal_queue.clone(),
            signal_total: self.signal_total,
            unix_listeners: Rc::clone(&self.unix_listeners),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
            dir_cache: self.dir_cache.clone(),
            resolve_cache: std::cell::RefCell::new(self.resolve_cache.borrow().clone()),
        }
    }

    pub fn resolve(&self, guest_path: &str) -> PathBuf {
        let mut out = self.root.clone();
        for comp in Path::new(guest_path).components() {
            match comp {
                Component::Normal(p) => out.push(p),
                Component::ParentDir => {
                    if out != self.root {
                        out.pop();
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Resolve a path the way *at syscalls do: absolute paths from the
    /// rootfs, relative paths under the directory fd (or the root, which
    /// stands in for the fake cwd on AT_FDCWD).
    pub fn resolve_at(&self, dirfd: i32, guest_path: &str) -> PathBuf {
        // Guest-absolute normalisation first (cwd may be a virtual
        // dir), then bind mounts map the subtree to its backing.
        let abs = self.guest_abs(dirfd, guest_path);
        self.host_for_guest(&abs)
    }

    /// Resolve following symlinks the guest way: an absolute link
    /// target restarts at the guest root, not the host root.
    /// Without this, /usr/bin/awk -> /etc/alternatives/awk ->
    /// /usr/bin/mawk escaped the rootfs and exec'd the HOST's
    /// x86_64 mawk ("Exec format error"). Only for callers that
    /// follow links (open without O_NOFOLLOW, execve); unlink,
    /// rename and readlink must keep using resolve_at.
    pub fn resolve_follow(&self, dirfd: i32, guest_path: &str) -> PathBuf {
        let mut guest = self.guest_abs(dirfd, guest_path);
        if let Some(host) = self.resolve_cache.borrow().get(&guest) {
            return host.clone();
        }
        let cache_key = guest.clone();
        for _ in 0..40 {
            let parts: Vec<String> = guest
                .split('/')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
            let mut cur = String::new();
            let mut restarted = false;
            for (i, part) in parts.iter().enumerate() {
                cur.push('/');
                cur.push_str(part);
                let host = self.host_for_guest(&cur);
                let Ok(md) = std::fs::symlink_metadata(&host) else {
                    break;
                };
                if !md.file_type().is_symlink() {
                    continue;
                }
                let Ok(target) = std::fs::read_link(&host) else {
                    break;
                };
                let target = target.to_string_lossy().into_owned();
                let rest = parts[i + 1..].join("/");
                let joined = if target.starts_with('/') {
                    if rest.is_empty() {
                        target
                    } else {
                        format!("{target}/{rest}")
                    }
                } else {
                    let parent = cur.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if rest.is_empty() {
                        format!("{parent}/{target}")
                    } else {
                        format!("{parent}/{target}/{rest}")
                    }
                };
                guest = crate::procfs::normalize_guest_path("/", &joined);
                restarted = true;
                break;
            }
            if !restarted {
                let host = self.host_for_guest(&guest);
                let mut cache = self.resolve_cache.borrow_mut();
                if cache.len() >= 8192 {
                    cache.clear();
                }
                cache.insert(cache_key, host.clone());
                return host;
            }
        }
        self.host_for_guest(&guest)
    }

    /// Fast host path for the traversal pattern every walker
    /// uses (find/fts, git, ls): openat/stat relative to an
    /// already-open directory fd with a single-component name.
    /// The directory was resolved when it was opened, so only
    /// the final component can still be a symlink — one lstat
    /// instead of resolve_follow stat-ing every ancestor
    /// component and re-resolving mounts per component.
    /// Returns None (caller takes the full path) when the name
    /// is not a single component, the dirfd is not a host-backed
    /// directory, the child is itself a mountpoint or on a
    /// virtual mount, or the child is a symlink the caller must
    /// follow guest-side (absolute targets stay in the rootfs).
    pub(crate) fn dirfd_single_host(
        &self,
        dirfd: i32,
        guest_path: &str,
        guest_abs: &str,
        allow_symlink: bool,
        write: bool,
    ) -> Option<PathBuf> {
        if guest_path.is_empty() || guest_path.contains('/') || guest_path == ".." {
            return None;
        }
        let dir_host = match self.fds.get(&dirfd) {
            Some(Fd::Dir { host, .. }) => host.clone(),
            _ => return None,
        };
        if guest_path == "." {
            return Some(dir_host);
        }
        {
            let kernel = self.kernel.borrow();
            if let Some((mount, _)) = kernel.mounts.resolve(guest_abs) {
                if mount.is_virtual()
                    || mount.target == guest_abs
                    || (write && mount.read_only())
                {
                    return None;
                }
            }
        }
        let host = dir_host.join(guest_path);
        if !allow_symlink
            && std::fs::symlink_metadata(&host).is_ok_and(|m| m.file_type().is_symlink())
        {
            return None;
        }
        Some(host)
    }

    pub fn openat(&mut self, guest_path: &str, flags: i32) -> i64 {
        self.openat_in(-100, guest_path, flags)
    }

    pub fn openat_in(&mut self, dirfd: i32, guest_path: &str, flags: i32) -> i64 {
        let guest_abs = self.guest_abs(dirfd, guest_path);
        // Traversal fast path (see dirfd_single_host): a
        // single-component name under an open directory fd needs
        // no ns/device/virtual checks and no ancestor symlink
        // walk. O_TMPFILE keeps the full path (its host argument
        // is the directory itself).
        if flags & 0x400000 == 0 {
            let write = flags & 3 != 0 || flags & 0o100 != 0 || flags & 0o1000 != 0;
            if let Some(host) =
                self.dirfd_single_host(dirfd, guest_path, &guest_abs, false, write)
            {
                return self.open_host(host, flags);
            }
        }
        // /proc/<pid>/ns/<kind>: an ns fd for setns, not a symlink
        // to follow.
        if let Some(r) = self.open_ns(&guest_abs, flags) {
            return r;
        }
        // Device nodes the rootfs cannot provide as real files.
        // Only when /dev is the devtmpfs: after bwrap mounts a
        // fresh tmpfs on /dev, /dev/null is a regular file there
        // until the device is bind-mounted over it.
        let dev_is_devtmpfs = self
            .kernel
            .borrow()
            .mounts
            .resolve(&guest_abs)
            .is_some_and(|(m, _)| {
                m.fstype == "devtmpfs"
                    || m.fstype == "devpts"
                    // Device bind-mounted over a tmpfs /dev.
                    || m.backing.as_deref() == Some(guest_abs.as_str())
            });
        let device = if !dev_is_devtmpfs {
            None
        } else {
            match guest_abs.as_str() {
            "/dev/null" => Some(Fd::Null),
            "/dev/zero" | "/dev/random" | "/dev/urandom" => Some(Fd::Zero),
            "/dev/full" => Some(Fd::Full),
            "/dev/tty" | "/dev/console" => Some(Fd::Stdin),
            "/dev/ptmx" => {
                let id = self.ptys.keys().max().map_or(0, |m| m + 1);
                let mk = || {
                    Rc::new(RefCell::new(Pipe {
                        id: PIPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                        buf: VecDeque::new(),
                        writers: 1,
                        total_written: 0,
                    }))
                };
                let to_slave = mk();
                let from_slave = mk();
                self.ptys
                    .insert(id, (Rc::clone(&to_slave), Rc::clone(&from_slave)));
                Some(Fd::PtyMaster {
                    id,
                    from_slave,
                    to_slave,
                })
            }
            _ => guest_abs
                .strip_prefix("/dev/pts/")
                .and_then(|rest| rest.parse::<u32>().ok())
                .and_then(|id| self.ptys.get(&id).cloned())
                .map(|(to_slave, from_slave)| {
                    // The slave is a second writer of from_slave; the
                    // master created the queue with writers=1 for it.
                    Fd::PtySlave {
                        from_master: to_slave,
                        to_master: from_slave,
                    }
                }),
            }
        };
        if let Some(entry) = device {
            let fd = self.next_free_fd();
            self.fds.insert(fd, entry);
            if flags & 0x80000 != 0 {
                self.cloexec.insert(fd);
            }
            if flags & 0x800 != 0 {
                self.nonblock.insert(fd);
            }
            return fd as i64;
        }
        // Overlay mount: merged dirs, copy-up on write/create.
        if self.overlay_for(&guest_abs).is_some() {
            let write = flags & 3 != 0 || flags & 0o100 != 0 || flags & 0o1000 != 0;
            if !write {
                if let Some(entries) = self.overlay_dir_entries(&guest_abs) {
                    if flags & 0o100 != 0 && flags & 0o200 != 0 {
                        return -17; // EEXIST
                    }
                    let fd = self.next_free_fd();
                    self.fds.insert(
                        fd,
                        Fd::VirtualDir {
                            path: guest_abs.clone(),
                            entries,
                            cursor: Rc::new(RefCell::new(0)),
                        },
                    );
                    if flags & 0x80000 != 0 {
                        self.cloexec.insert(fd);
                    }
                    return fd as i64;
                }
                let host = if flags & 0x20000 != 0 {
                    self.resolve_at(dirfd, guest_path)
                } else {
                    self.resolve_follow(dirfd, guest_path)
                };
                return self.open_host(host, flags);
            }
            // Write path: existing entry copies up, new entry is
            // created in upper (whiteout removed).
            let exists = self
                .overlay_candidate(&guest_abs)
                .is_some_and(|c| c.symlink_metadata().is_ok());
            if exists && flags & 0o100 != 0 && flags & 0o200 != 0 {
                return -17;
            }
            let host = if exists {
                match self.overlay_copy_up(&guest_abs) {
                    Ok(Some(h)) => h,
                    Ok(None) => self.resolve_at(dirfd, guest_path),
                    Err(e) => return e,
                }
            } else {
                match self.overlay_create_path(&guest_abs) {
                    Ok(Some(h)) => h,
                    Ok(None) => self.resolve_at(dirfd, guest_path),
                    Err(e) => return e,
                }
            };
            if host.is_dir() && flags & 3 != 0 {
                return EISDIR;
            }
            return self.open_host(host, flags);
        }
        // Virtual mounts (proc/sys/dev/tmpfs) generate their nodes;
        // everything else is host-backed under the rootfs/bind backing.
        if let Some(r) = self.open_virtual(&guest_abs, flags, 0) {
            return r;
        }
        // Read-only bind/remount: writes to host-backed files fail EROFS.
        if flags & 3 != 0 || flags & 0o100 != 0 || flags & 0o1000 != 0 {
            let ro = self
                .kernel
                .borrow()
                .mounts
                .resolve(&guest_abs)
                .is_some_and(|(m, _)| m.read_only());
            if ro {
                return -30; // EROFS
            }
        }
        // Follow symlinks guest-side (absolute targets stay in
        // the rootfs), except O_NOFOLLOW and O_CREAT|O_EXCL,
        // which must see the link itself.
        let host = if flags & 0x20000 != 0 || (flags & 0o100 != 0 && flags & 0o200 != 0) {
            self.resolve_at(dirfd, guest_path)
        } else {
            self.resolve_follow(dirfd, guest_path)
        };
        self.open_host(host, flags)
    }

    /// Open a resolved host path with guest flags (the tail of
    /// openat_in, shared with its dirfd fast path).
    fn open_host(&mut self, host: PathBuf, flags: i32) -> i64 {
        // O_TMPFILE: create an anonymous file in the directory (create+unlink
        // keeps the open handle valid). apt's temp files use this.
        if flags & 0x400000 != 0 {
            use std::sync::atomic::{AtomicU64, Ordering};
            static TMP: AtomicU64 = AtomicU64::new(1);
            let dir = if host.is_dir() { host.clone() } else { self.root.clone() };
            for _ in 0..16 {
                let n = TMP.fetch_add(1, Ordering::Relaxed);
                let p = dir.join(format!(".aixodia-tmp-{}-{}", std::process::id(), n));
                if let Ok(f) = OpenOptions::new().read(true).write(true).create_new(true).open(&p) {
                    let fd = self.next_free_fd();
                    self.fds.insert(fd, Fd::File(f));
                    self.tmp_files
                        .insert(fd, Rc::new(RefCell::new(Some(p))));
                    if flags & 0x80000 != 0 {
                        self.cloexec.insert(fd);
                    }
                    return fd as i64;
                }
            }
            return -13;
        }
        let acc = flags & 3;
        let create = (flags & 0o100) != 0;
        let excl = (flags & 0o200) != 0;
        let trunc = (flags & 0o1000) != 0;
        let append = (flags & 0o2000) != 0;
        let mut opts = OpenOptions::new();
        // O_PATH (0o10000000) carries no access mode; open the host
        // path read-only so dirfd-relative lookups still work.
        let o_path = (flags & 0o10000000) != 0;
        opts.read(acc == 0 || acc == 2 || o_path);
        opts.write(acc == 1 || acc == 2);
        if create && excl {
            // tar extracts with O_CREAT|O_EXCL and unlinks+retries
            // on EEXIST. Ignoring O_EXCL opened the stale file
            // without O_TRUNC, so a shorter new control file kept
            // the previous package's tail and dpkg rejected it.
            opts.create_new(true);
        } else {
            opts.create(create);
            opts.truncate(trunc);
        }
        opts.append(append);
        match opts.open(&host) {
            Ok(f) => {
                let fd = self.next_free_fd();
                let entry = if f.metadata().is_ok_and(|m| m.is_dir()) {
                    Fd::Dir { host, cursor: 0 }
                } else {
                    Fd::File(f)
                };
                self.fds.insert(fd, entry);
                if flags & 0x80000 != 0 {
                    self.cloexec.insert(fd);
                }
                fd as i64
            }
            Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
        }
    }

    /// Release one fd slot: drop its pipe-writer count and, when this
    /// was the last holder of an O_TMPFILE backing path, unlink it.
    /// Every path that removes an fd (close, dup3 overwriting its
    /// target, process exit) goes through here so none of them leaks
    /// a writer count and leaves a pipe reader waiting for EOF.
    fn release_fd(&mut self, fd: i32) {
        self.cloexec.remove(&fd);
        self.nonblock.remove(&fd);
        // Closing a watched fd drops its epoll interests, so a
        // later open reusing the number does not inherit stale
        // readiness — but only when this table is the epoll
        // instance's sole holder. Threads and fork children share
        // the instance (Rc) and the fd numbers; a worker thread
        // closing its copy of the eventfd must not delete the
        // main thread's interest, which is exactly how node's
        // libuv loop hung: the wakeup eventfd stayed ready
        // forever with no interest left to report it. The kernel
        // removes the interest at the last reference to the
        // target file description; without cross-table identity
        // tracking, sole-holder cleanup is the safe subset.
        let epolls: Vec<Rc<RefCell<EpollState>>> = self
            .fds
            .values()
            .filter_map(|e| match e {
                Fd::Epoll(s) => Some(Rc::clone(s)),
                _ => None,
            })
            .collect();
        for ep in &epolls {
            // Holders = entries in this table + clones in
            // `epolls` + entries in other tables (threads/fork).
            // Sole-holder means the last term is zero.
            let mine = epolls.iter().filter(|e| Rc::ptr_eq(e, ep)).count();
            if Rc::strong_count(ep) == 2 * mine {
                ep.borrow_mut().interests.remove(&fd);
            }
        }
        if let Some(Fd::UnixListener { path, pending }) = self.fds.get(&fd) {
            let (path, pending) = (path.clone(), Rc::clone(pending));
            // Registry holds one reference; only unregister when
            // no other table still holds this listener.
            if Rc::strong_count(&pending) <= 3 {
                let mut reg = self.unix_listeners.borrow_mut();
                if reg.get(&path).is_some_and(|p| Rc::ptr_eq(p, &pending)) {
                    reg.remove(&path);
                }
            }
        }
        if let Some(tmp) = self.tmp_files.remove(&fd) {
            if Rc::strong_count(&tmp) == 1 {
                if let Some(p) = tmp.borrow_mut().take() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        if let Some(Fd::Socket(sock)) = self.fds.get(&fd) {
            // Last holder of a virtual endpoint unregisters it, so
            // the port frees in this net namespace.
            if let Some(ep) = &sock.vtcp {
                if Rc::strong_count(ep) <= 2 {
                    sock.net.tcp_unbind(ep);
                }
            }
            if let Some(ep) = &sock.vudp {
                if Rc::strong_count(ep) <= 2 {
                    sock.net.udp_unbind(ep);
                }
            }
        }
        if let Some(entry) = self.fds.remove(&fd) {
            if let Some(q) = entry.write_queue() {
                let mut q = q.borrow_mut();
                q.writers = q.writers.saturating_sub(1);
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[pipe-close] id={} writers={}", q.id, q.writers);
                }
            }
        }
    }

    pub fn close(&mut self, fd: i32) -> i64 {
        if self.fds.contains_key(&fd) {
            self.release_fd(fd);
            0
        } else {
            EBADF
        }
    }

    pub fn read(&mut self, fd: i32, len: usize) -> Result<Vec<u8>, i64> {
        // Sockets read through socket_recv so read/readv work
        // the same as recv (libuv reads accepted sockets).
        if self.is_socket(fd) {
            return self.socket_recv(fd, len, false).map(|(data, _)| data);
        }
        // Special fds first: their state lives behind Rc cells or
        // on the Vfs itself (signal queue), so clone the handle
        // out before touching self again.
        match self.fds.get(&fd) {
            None => return Err(EBADF),
            Some(Fd::EventFd(st)) => {
                if len < 8 {
                    return Err(EINVAL);
                }
                let mut st = st.borrow_mut();
                if st.counter == 0 {
                    return Err(-11); // EAGAIN; syscall layer blocks if needed
                }
                let v = if st.semaphore {
                    st.counter -= 1;
                    1
                } else {
                    std::mem::take(&mut st.counter)
                };
                return Ok(v.to_le_bytes().to_vec());
            }
            Some(Fd::TimerFd(st)) => {
                if len < 8 {
                    return Err(EINVAL);
                }
                let mut st = st.borrow_mut();
                st.refresh();
                if st.pending == 0 {
                    return Err(-11);
                }
                let v = std::mem::take(&mut st.pending);
                return Ok(v.to_le_bytes().to_vec());
            }
            Some(Fd::Ns(_)) => return Err(EINVAL),
            Some(Fd::SignalFd { mask }) => {
                if len < 128 {
                    return Err(EINVAL);
                }
                let mask = *mask;
                let mut out = Vec::new();
                while out.len() + 128 <= len {
                    let pos = self.signal_queue.iter().position(|&sig| {
                        sig >= 1 && sig <= 64 && (mask >> (sig - 1)) & 1 == 1
                    });
                    match pos {
                        Some(i) => {
                            let sig = self.signal_queue.remove(i).unwrap();
                            // struct signalfd_siginfo, 128 bytes:
                            // ssi_signo first, rest zero.
                            let mut buf = vec![0u8; 128];
                            buf[0..4].copy_from_slice(&(sig as u32).to_le_bytes());
                            out.extend_from_slice(&buf);
                        }
                        None => break,
                    }
                }
                return if out.is_empty() { Err(-11) } else { Ok(out) };
            }
            Some(Fd::Inotify(st)) => {
                let st = Rc::clone(st);
                self.inotify_refresh(&st);
                let mut st = st.borrow_mut();
                if st.queue.is_empty() {
                    return Err(-11);
                }
                let mut out = Vec::new();
                while let Some(ev) = st.queue.front() {
                    let name = if ev.name.is_empty() {
                        Vec::new()
                    } else {
                        let mut n = ev.name.clone().into_bytes();
                        n.push(0);
                        while n.len() % 4 != 0 {
                            n.push(0);
                        }
                        n
                    };
                    if out.len() + 16 + name.len() > len {
                        if out.is_empty() {
                            return Err(EINVAL);
                        }
                        break;
                    }
                    let ev = st.queue.pop_front().unwrap();
                    out.extend_from_slice(&ev.wd.to_le_bytes());
                    out.extend_from_slice(&ev.mask.to_le_bytes());
                    out.extend_from_slice(&ev.cookie.to_le_bytes());
                    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    out.extend_from_slice(&name);
                }
                return Ok(out);
            }
            Some(Fd::Epoll(_)) | Some(Fd::UnixListener { .. }) => return Err(EINVAL),
            Some(Fd::StreamPair { shut_read: true, .. }) => return Ok(Vec::new()),
            _ => {}
        }
        let entry = self.fds.get_mut(&fd).ok_or(EBADF)?;
        if let Some(q) = entry.read_queue().cloned() {
            let mut q = q.borrow_mut();
            let n = q.buf.len().min(len);
            let out: Vec<u8> = q.buf.drain(..n).collect();
            if std::env::var_os("AIXODIA_TRACE").is_some() && !out.is_empty() && out[0].is_ascii_graphic() {
                eprintln!("[pipe-read] fd={fd} id={} n={} head={:?}", q.id, out.len(), String::from_utf8_lossy(&out[..out.len().min(80)]));
            }
            return Ok(out);
        }
        match entry {
            Fd::Stdin => Ok(self.tty.read(len)),
            Fd::Null => Ok(Vec::new()),
            Fd::Zero | Fd::Full => Ok(vec![0u8; len]),
            Fd::Virtual { data, pos, .. } => {
                let buf = data.borrow();
                let start = (*pos.borrow()).min(buf.len());
                let end = (start + len).min(buf.len());
                let out = buf[start..end].to_vec();
                *pos.borrow_mut() = end;
                Ok(out)
            }
            Fd::VirtualDir { .. } => Err(EISDIR),
            Fd::Socket(_) => {
                // handled by socket path in syscall before reaching here
                Err(EINVAL)
            }
            Fd::File(f) => {
                let mut buf = vec![0u8; len];
                let n = f.read(&mut buf).map_err(|_| EINVAL)?;
                buf.truncate(n);
                Ok(buf)
            }
            Fd::Dir { .. } => Err(EISDIR),
            _ => Err(EBADF),
        }
    }

    /// Positional read for file-backed mmap; short at EOF, EBADF for non-files.
    pub fn read_at(&mut self, fd: i32, offset: u64, len: usize) -> Result<Vec<u8>, i64> {
        if let Some(Fd::Virtual { data, .. }) = self.fds.get(&fd) {
            let buf = data.borrow();
            let start = (offset as usize).min(buf.len());
            let end = (start + len).min(buf.len());
            return Ok(buf[start..end].to_vec());
        }
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => {
                let mut buf = vec![0u8; len];
                let mut done = 0usize;
                while done < len {
                    match f.read_at(&mut buf[done..], offset + done as u64) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(_) => return Err(EINVAL),
                    }
                }
                buf.truncate(done);
                Ok(buf)
            }
            _ => Err(EBADF),
        }
    }

    /// A cloned host handle for a regular-file fd, so a MAP_SHARED
    /// mapping can write back through it after the guest closes
    /// its fd (apt closes pkgcache.bin's fd before msync/munmap
    /// in some paths; the mapping must outlive the descriptor).
    pub fn clone_file_handle(&self, fd: i32) -> Option<std::fs::File> {
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => f.try_clone().ok(),
            _ => None,
        }
    }

    pub fn write(&mut self, fd: i32, bytes: &[u8]) -> i64 {
        // Sockets write through socket_send so write/writev
        // work the same as send (libuv answers HTTP with
        // writev on the accepted socket).
        if self.is_socket(fd) {
            return match self.socket_send(fd, bytes, None) {
                Ok(n) => n as i64,
                Err(e) => e,
            };
        }
        match self.fds.get(&fd) {
            None => return EBADF,
            Some(Fd::EventFd(st)) => {
                if bytes.len() < 8 {
                    return EINVAL;
                }
                let v = u64::from_le_bytes(bytes[..8].try_into().unwrap());
                if v == u64::MAX {
                    return EINVAL;
                }
                let mut st = st.borrow_mut();
                // Counter saturates at u64::MAX-1; a write that
                // would pass it blocks (EAGAIN when non-blocking).
                if st.counter.checked_add(v).is_none_or(|n| n >= u64::MAX) {
                    return -11;
                }
                st.counter += v;
                st.total += v;
                return 8;
            }
            Some(Fd::StreamPair { shut_write: true, .. }) => return -32, // EPIPE
            Some(
                Fd::Epoll(_)
                | Fd::TimerFd(_)
                | Fd::SignalFd { .. }
                | Fd::Inotify(_)
                | Fd::Ns(_)
                | Fd::UnixListener { .. },
            ) => return EINVAL,
            _ => {}
        }
        if let Some(q) = self.fds.get(&fd).and_then(|e| e.write_queue().cloned()) {
            let mut q = q.borrow_mut();
            if std::env::var_os("AIXODIA_TRACE").is_some() {
                eprintln!("[pipe-write] fd={fd} id={} n={} buf_before={} head={:?}", q.id, bytes.len(), q.buf.len(), String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(160)..]));
            }
            q.buf.extend(bytes);
            q.total_written += bytes.len() as u64;
            return bytes.len() as i64;
        }
        if let Some(Fd::Virtual { path, data, pos, writable, .. }) = self.fds.get(&fd) {
            if !writable {
                return -30; // EROFS
            }
            let (path, data, pos) = (path.clone(), Rc::clone(data), Rc::clone(pos));
            return self.virtual_write(&path, &data, &pos, bytes);
        }
        match self.fds.get_mut(&fd) {
            Some(Fd::Stdout) => {
                self.stdout_buf.extend_from_slice(bytes);
                bytes.len() as i64
            }
            Some(Fd::Stderr) => {
                self.stderr_buf.extend_from_slice(bytes);
                bytes.len() as i64
            }
            Some(Fd::Null | Fd::Zero) => bytes.len() as i64,
            Some(Fd::Full) => -28, // ENOSPC
            Some(Fd::VirtualDir { .. }) => EISDIR,
            Some(Fd::Socket(_)) => EINVAL,
            Some(Fd::File(f)) => f.write(bytes).map(|n| n as i64).unwrap_or(EINVAL),
            _ => EBADF,
        }
    }

    pub fn write_at(&mut self, fd: i32, offset: u64, data: &[u8]) -> i64 {
        if let Some(Fd::Virtual { data: buf, writable, .. }) = self.fds.get(&fd) {
            if !writable {
                return -30;
            }
            let mut buf = buf.borrow_mut();
            let off = offset as usize;
            if buf.len() < off + data.len() {
                buf.resize(off + data.len(), 0);
            }
            buf[off..off + data.len()].copy_from_slice(data);
            return data.len() as i64;
        }
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => {
                let mut done = 0usize;
                while done < data.len() {
                    match f.write_at(&data[done..], offset + done as u64) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(_) => return EINVAL,
                    }
                }
                done as i64
            }
            _ => EBADF,
        }
    }

    pub fn symlinkat(&mut self, target: &str, dirfd: i32, linkpath: &str) -> i64 {
        let abs = self.guest_abs(dirfd, linkpath);
        if self.overlay_for(&abs).is_some() {
            if self
                .overlay_candidate(&abs)
                .is_some_and(|c| c.symlink_metadata().is_ok())
            {
                return -17;
            }
            return match self.overlay_create_path(&abs) {
                Ok(Some(host)) => match std::os::unix::fs::symlink(target, &host) {
                    Ok(()) => 0,
                    Err(e) => -(e.raw_os_error().unwrap_or(22) as i64),
                },
                Ok(None) => EINVAL,
                Err(e) => e,
            };
        }
        if let Some(r) = self.virtual_symlink(&abs, target) {
            return r;
        }
        let host = self.resolve_at(dirfd, linkpath);
        match std::os::unix::fs::symlink(target, &host) {
            Ok(()) => 0,
            Err(e) => -(e.raw_os_error().unwrap_or(22) as i64),
        }
    }

    pub fn mknodat(&mut self, dirfd: i32, path: &str, mode: u32) -> i64 {
        let host = self.resolve_at(dirfd, path);
        if host.symlink_metadata().is_ok() {
            return -17; // EEXIST
        }
        let kind = mode & 0o170000;
        let res = if kind == 0o040000 {
            std::fs::create_dir(&host)
        } else if kind == 0o010000 {
            // FIFO via host mkfifo; no libc crate in this runtime.
            extern "C" {
                fn mkfifo(path: *const u8, mode: u32) -> i32;
            }
            let c = std::ffi::CString::new(host.as_os_str().as_bytes()).unwrap();
            if unsafe { mkfifo(c.as_ptr() as *const u8, mode & 0o7777) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        } else {
            // Device nodes cannot be created inside an Android app;
            // a regular placeholder keeps dpkg/tar moving, and the
            // well-known /dev paths are special-cased at open.
            OpenOptions::new().write(true).create_new(true).open(&host).map(|_| ())
        };
        match res {
            Ok(()) => 0,
            Err(e) => -(e.raw_os_error().unwrap_or(22) as i64),
        }
    }

    /// utimensat(2): tar/dpkg stamp every extracted file, and
    /// ENOSYS here failed the whole unpack ("Cannot utime").
    pub fn utimensat(
        &mut self,
        dirfd: i32,
        path: Option<&str>,
        times: Option<[(i64, i64); 2]>,
        flags: i32,
    ) -> i64 {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        extern "C" {
            fn utimensat(
                dirfd: i32,
                path: *const u8,
                times: *const Timespec,
                flags: i32,
            ) -> i32;
        }
        let ts: Vec<Timespec> = times
            .map(|t| {
                t.iter()
                    .map(|&(sec, nsec)| Timespec {
                        tv_sec: sec,
                        tv_nsec: nsec,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ts_ptr = if times.is_some() {
            ts.as_ptr()
        } else {
            std::ptr::null()
        };
        let rc = match path {
            Some(p) => {
                let host = self.resolve_at(dirfd, p);
                let Ok(c) = std::ffi::CString::new(host.as_os_str().as_bytes()) else {
                    return EINVAL;
                };
                unsafe { utimensat(-100, c.as_ptr() as *const u8, ts_ptr, flags) }
            }
            None => {
                use std::os::unix::io::AsRawFd;
                let opened;
                let host_fd = match self.fds.get(&dirfd) {
                    Some(Fd::File(f)) => f.as_raw_fd(),
                    Some(Fd::Dir { host, .. }) => {
                        opened = match File::open(host) {
                            Ok(f) => f,
                            Err(_) => return EBADF,
                        };
                        opened.as_raw_fd()
                    }
                    _ => return EBADF,
                };
                unsafe { utimensat(host_fd, std::ptr::null(), ts_ptr, flags) }
            }
        };
        if rc == 0 {
            0
        } else {
            -(std::io::Error::last_os_error().raw_os_error().unwrap_or(22) as i64)
        }
    }

    pub fn lseek(&mut self, fd: i32, off: i64, whence: i32) -> i64 {
        // A directory's file position is the getdents64 cookie, so
        // SEEK_SET/SEEK_CUR rewind or advance the walk (rewinddir is a
        // SEEK_SET to 0).
        if let Some(Fd::Virtual { data, pos, .. }) = self.fds.get(&fd) {
            let len = data.borrow().len() as i64;
            let cur = *pos.borrow() as i64;
            let next = match whence {
                0 => off,
                1 => cur + off,
                2 => len + off,
                _ => return EINVAL,
            };
            if next < 0 {
                return EINVAL;
            }
            *pos.borrow_mut() = next as usize;
            return next;
        }
        if let Some(Fd::VirtualDir { cursor, .. }) = self.fds.get(&fd) {
            let cur = *cursor.borrow() as i64;
            let next = match whence {
                0 => off,
                1 => cur + off,
                _ => return EINVAL,
            };
            if next < 0 {
                return EINVAL;
            }
            *cursor.borrow_mut() = next as usize;
            return next;
        }
        if let Some(Fd::Dir { cursor, .. }) = self.fds.get_mut(&fd) {
            let next = match whence {
                0 => off,
                1 => *cursor as i64 + off,
                _ => return EINVAL,
            };
            if next < 0 {
                return EINVAL;
            }
            *cursor = next as usize;
            return next;
        }
        if !self.fds.contains_key(&fd) {
            return EBADF;
        }
        let Some(Fd::File(f)) = self.fds.get_mut(&fd) else {
            // Pipes/sockets/tty: ESPIPE, not EBADF. tar seeks to
            // skip padding in the decompressor stream and falls
            // back to read-and-discard only on ESPIPE; EBADF was
            // fatal ("cannot skip padding ... Bad file descriptor").
            return -29;
        };
        let pos = match whence {
            0 => SeekFrom::Start(off.max(0) as u64),
            1 => SeekFrom::Current(off),
            2 => SeekFrom::End(off),
            _ => return EINVAL,
        };
        f.seek(pos).map(|n| n as i64).unwrap_or(EINVAL)
    }

    /// Full fstat. dev/ino must be the host file's: the dynamic
    /// loader dedupes objects by file id, and all-zero ids make
    /// every library look like an already-loaded one. Times must
    /// be real too: apt compares index/cache mtimes between the
    /// stat-by-path and fstat views, and an fstat mtime of 0 made
    /// its pkgcache look permanently stale.
    pub fn fstat(&self, fd: i32) -> Option<FStat> {
        fn from_meta(m: &std::fs::Metadata) -> FStat {
            FStat {
                mode: m.mode(),
                size: m.len() as i64,
                dev: m.dev(),
                ino: m.ino(),
                nlink: m.nlink() as u32,
                uid: m.uid(),
                gid: m.gid(),
                rdev: m.rdev(),
                atime: m.atime(),
                mtime: m.mtime(),
                ctime: m.ctime(),
            }
        }
        fn synthetic(mode: u32, size: i64, dev: u64, ino: u64) -> FStat {
            FStat {
                mode,
                size,
                dev,
                ino,
                nlink: 1,
                uid: 0,
                gid: 0,
                rdev: 0,
                atime: 0,
                mtime: 0,
                ctime: 0,
            }
        }
        let result = match self.fds.get(&fd) {
            Some(Fd::File(f)) => f.metadata().ok().map(|m| from_meta(&m)),
            Some(Fd::Dir { host, .. }) => {
                std::fs::metadata(host).ok().map(|m| from_meta(&m))
            }
            Some(Fd::Stdin | Fd::Stdout | Fd::Stderr | Fd::PtyMaster { .. } | Fd::PtySlave { .. }) => {
                Some(synthetic(0o020620, 0, 0, 0))
            }
            Some(Fd::Null | Fd::Zero | Fd::Full) => Some(synthetic(0o020666, 0, 0, 0)),
            Some(Fd::Virtual { mode, ino, data, path, .. }) => Some(synthetic(
                *mode,
                if path.starts_with("/dev/shm") || path.starts_with("/memfd:") { data.borrow().len() as i64 } else { 0 },
                4,
                *ino,
            )),
            Some(Fd::VirtualDir { path, .. }) => {
                Some(synthetic(0o040555, 0, 4, crate::procfs::ino_for(path)))
            }
            Some(Fd::PipeRead(_) | Fd::PipeWrite(_)) => Some(synthetic(0o010600, 0, 0, 0)),
            Some(Fd::Socket(_)) | Some(Fd::StreamPair { .. }) | Some(Fd::UnixListener { .. }) => {
                Some(synthetic(0o140777, 0, 0, 0))
            }
            // anon_inode fds report as regular files with the
            // anon_inode inode; tools only check the type bits.
            Some(Fd::Epoll(_))
            | Some(Fd::EventFd(_))
            | Some(Fd::TimerFd(_))
            | Some(Fd::SignalFd { .. })
            | Some(Fd::Inotify(_)) => Some(synthetic(0o100600, 0, 0, 0)),
            // ns fds stat as the symlink they were opened through.
            Some(Fd::Ns(obj)) => Some(synthetic(
                0o120777,
                format!("{}:[{}]", obj.kind().name(), obj.id()).len() as i64,
                4,
                crate::procfs::ino_for(&format!("ns:{}", obj.id())),
            )),
            None => None,
        };
        result.map(|mut st| {
            st.uid = self.current.user_ns.uid_out(st.uid);
            st.gid = self.current.user_ns.gid_out(st.gid);
            st
        })
    }

    /// One getdents64 batch: linux_dirent64 records (ino@0, d_off@8,
    /// reclen@16, type@18, name@19, NUL-padded to 8) filling at most
    /// `count` bytes, starting at the fd's cookie. An empty result is
    /// end-of-directory; a first record that cannot fit is EINVAL, as
    /// in the kernel. Without this the syscall answered ENOSYS and
    /// every directory read in the guest — `ls` first of all — failed
    /// with "Function not implemented".
    pub fn getdents(&mut self, fd: i32, count: usize) -> Result<Vec<u8>, i64> {
        const DT_DIR: u8 = 4;
        const DT_REG: u8 = 8;
        const DT_LNK: u8 = 10;
        if let Some(Fd::VirtualDir { entries, cursor, .. }) = self.fds.get(&fd) {
            let ents: Vec<(u64, u8, Vec<u8>)> = entries
                .iter()
                .map(|e| (e.ino, e.dtype, e.name.clone().into_bytes()))
                .collect();
            let cur = *cursor.borrow();
            let out = self.pack_dirents(fd, &ents, cur, count)?;
            // pack_dirents advances Fd::Dir cursors; mirror it here.
            if let Some(Fd::VirtualDir { cursor, .. }) = self.fds.get(&fd) {
                let mut c = cursor.borrow_mut();
                *c = cur + out_dirent_count(&out);
            }
            return Ok(out);
        }
        let (host, cursor) = match self.fds.get(&fd) {
            Some(Fd::Dir { host, cursor }) => (host.clone(), *cursor),
            Some(_) => return Err(ENOTDIR),
            None => return Err(EBADF),
        };
        // Mid-walk calls (including the EOF call that ends every
        // listing — half the getdents64 calls in a find walk)
        // reuse the snapshot taken at the start of the walk
        // without re-validating: Linux gives no guarantee that
        // concurrent changes are seen mid-listing either.
        if cursor > 0 {
            if let Some((_, _, _, _, ents)) = self.dir_cache.get(&host) {
                let ents = Rc::clone(ents);
                return self.pack_dirents(fd, &ents, cursor, count);
            }
        }
        let meta = std::fs::metadata(&host).map_err(|_| ENOENT)?;
        // Cached listing, validated by directory identity +
        // mtime + size. Repeated listings of one directory then
        // cost one stat instead of a full read_dir + sort +
        // per-name allocation.
        let key = (meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.len());
        let ents = match self.dir_cache.get(&host) {
            Some((ino, mt, mtn, len, ents)) if (*ino, *mt, *mtn, *len) == key => {
                Rc::clone(ents)
            }
            _ => {
                let parent_ino = host
                    .parent()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.ino())
                    .unwrap_or_else(|| meta.ino());
                // (ino, type, name): "." and ".." first, as a real
                // getdents64 stream starts, then the host entries.
                // Sorting by name keeps the walk deterministic
                // between the calls of one listing — listings sort
                // for display themselves. d_type comes from the
                // dirent itself, no per-entry stat.
                let mut ents: Vec<(u64, u8, Vec<u8>)> = vec![
                    (meta.ino(), DT_DIR, b".".to_vec()),
                    (parent_ino, DT_DIR, b"..".to_vec()),
                ];
                let mut host_ents: Vec<_> = std::fs::read_dir(&host)
                    .map_err(|_| ENOENT)?
                    .filter_map(|e| e.ok())
                    .collect();
                host_ents.sort_by_key(|e| e.file_name());
                for e in host_ents {
                    let ty = e
                        .file_type()
                        .map(|t| {
                            if t.is_dir() {
                                DT_DIR
                            } else if t.is_symlink() {
                                DT_LNK
                            } else if t.is_file() {
                                DT_REG
                            } else {
                                0
                            }
                        })
                        .unwrap_or(0);
                    ents.push((e.ino(), ty, e.file_name().as_os_str().as_bytes().to_vec()));
                }
                let ents = Rc::new(ents);
                // Bound the cache: a full-tree walk caches every
                // directory it visits; 4096 listings is far past
                // one find over /usr (693 dirs) and keeps a long
                // session from pinning the whole filesystem.
                if self.dir_cache.len() >= 4096 {
                    self.dir_cache.clear();
                }
                self.dir_cache.insert(
                    host.clone(),
                    (key.0, key.1, key.2, key.3, Rc::clone(&ents)),
                );
                ents
            }
        };
        self.pack_dirents(fd, &ents, cursor, count)
    }

    fn pack_dirents(
        &mut self,
        fd: i32,
        ents: &[(u64, u8, Vec<u8>)],
        cursor: usize,
        count: usize,
    ) -> Result<Vec<u8>, i64> {
        let mut out = Vec::new();
        let mut idx = cursor;
        while idx < ents.len() {
            let (ino, ty, name) = &ents[idx];
            let reclen = (19 + name.len() + 1 + 7) & !7;
            if reclen > count && out.is_empty() {
                return Err(EINVAL);
            }
            if out.len() + reclen > count {
                break;
            }
            let start = out.len();
            out.extend_from_slice(&ino.to_le_bytes());
            out.extend_from_slice(&((idx + 1) as u64).to_le_bytes());
            out.extend_from_slice(&(reclen as u16).to_le_bytes());
            out.push(*ty);
            out.extend_from_slice(name);
            out.push(0);
            out.resize(start + reclen, 0);
            idx += 1;
        }
        if let Some(Fd::Dir { cursor: c, .. }) = self.fds.get_mut(&fd) {
            *c = idx;
        }
        Ok(out)
    }

    /// chdir(2): move the process cwd (kept as a host path inside rootfs).
    pub fn chdir(&mut self, guest_path: &str) -> i64 {
        let abs = self.guest_abs(-100, guest_path);
        match self.stat_at(-100, &abs, true) {
            Ok(s) if s.mode & 0o170000 == 0o040000 => {
                self.cwd = self.host_for_guest(&abs);
                self.cwd_guest = Some(abs);
                0
            }
            Ok(_) => ENOTDIR,
            Err(e) => e,
        }
    }

    pub fn fchdir(&mut self, fd: i32) -> i64 {
        match self.fds.get(&fd) {
            Some(Fd::Dir { host, .. }) => {
                self.cwd = host.clone();
                self.cwd_guest = Some(self.host_to_guest(host));
                0
            }
            Some(Fd::VirtualDir { path, .. }) => {
                self.cwd = self.host_for_guest(path);
                self.cwd_guest = Some(path.clone());
                0
            }
            Some(_) => ENOTDIR,
            None => EBADF,
        }
    }

    pub fn getcwd(&self) -> String {
        if let Some(g) = &self.cwd_guest {
            return g.clone();
        }
        let rel = self.cwd.strip_prefix(&self.root).unwrap_or(std::path::Path::new(""));
        let s = rel.to_string_lossy();
        if s.is_empty() {
            "/".to_string()
        } else {
            format!("/{s}")
        }
    }

    pub fn set_nonblock(&mut self, fd: i32, on: bool) {
        if on {
            self.nonblock.insert(fd);
        } else {
            self.nonblock.remove(&fd);
        }
    }

    pub fn is_nonblock(&self, fd: i32) -> bool {
        self.nonblock.contains(&fd)
    }

    pub fn set_cloexec(&mut self, fd: i32, on: bool) {
        if on {
            self.cloexec.insert(fd);
        } else {
            self.cloexec.remove(&fd);
        }
    }

    pub fn is_cloexec(&self, fd: i32) -> bool {
        self.cloexec.contains(&fd)
    }

    /// execve closes every fd marked FD_CLOEXEC.
    pub fn close_cloexec(&mut self) {
        let fds: Vec<i32> = self.cloexec.iter().copied().collect();
        for fd in fds {
            self.close(fd);
        }
    }

    /// Close every fd (a process exit closes its ends of shared pipes).
    pub fn close_all_fds(&mut self) {
        let fds: Vec<i32> = self.fds.keys().copied().collect();
        for fd in fds {
            self.release_fd(fd);
        }
        self.cloexec.clear();
        self.nonblock.clear();
    }

    /// CLONE_FILES/CLONE_FS: threads share one fd table and cwd,
    /// but each thread here owns a Vfs copy. The scheduler moves
    /// the leader's table into the thread before its slice and
    /// back afterwards, so an fd created by one thread (node's
    /// tracing-agent eventfd/epoll pair) is the same object when
    /// another thread writes or waits on that number. The
    /// destination's stale table — the dup'd copy from clone
    /// time, empty on later moves — is released first so pipe
    /// writer counts stay balanced.
    pub fn move_thread_state_to(&mut self, other: &mut Vfs) {
        other.close_all_fds();
        std::mem::swap(&mut self.fds, &mut other.fds);
        std::mem::swap(&mut self.cloexec, &mut other.cloexec);
        std::mem::swap(&mut self.nonblock, &mut other.nonblock);
        std::mem::swap(&mut self.tmp_files, &mut other.tmp_files);
        std::mem::swap(&mut self.signal_queue, &mut other.signal_queue);
        std::mem::swap(&mut self.signal_total, &mut other.signal_total);
        std::mem::swap(&mut self.cwd, &mut other.cwd);
        std::mem::swap(&mut self.cwd_guest, &mut other.cwd_guest);
    }

    pub fn ftruncate(&mut self, fd: i32, len: i64) -> i64 {
        if len < 0 {
            return EINVAL;
        }
        if let Some(Fd::Virtual { data, writable, .. }) = self.fds.get(&fd) {
            if !writable {
                return -30;
            }
            data.borrow_mut().resize(len as usize, 0);
            return 0;
        }
        match self.fds.get_mut(&fd) {
            Some(Fd::File(f)) => match f.set_len(len as u64) {
                Ok(()) => 0,
                Err(_) => -1,
            },
            Some(_) => EINVAL,
            None => EBADF,
        }
    }

    pub fn unlinkat(&mut self, dirfd: i32, guest_path: &str, flags: i32) -> i64 {
        let abs = self.guest_abs(dirfd, guest_path);
        if let Some(r) = self.overlay_unlink(&abs, flags & 0x200 != 0) {
            return r;
        }
        if let Some(r) = self.virtual_unlink(&abs, flags & 0x200 != 0) {
            return r;
        }
        let host = self.resolve_at(dirfd, guest_path);
        let res = if flags & 0x200 != 0 {
            std::fs::remove_dir(&host)
        } else {
            std::fs::remove_file(&host)
        };
        match res {
            Ok(()) => 0,
            Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
        }
    }

    pub fn linkat(
        &mut self,
        olddir: i32,
        old: &str,
        newdir: i32,
        new: &str,
        flags: i32,
    ) -> i64 {
        use std::ffi::CString;
        use std::os::unix::io::AsRawFd;
        // Linking an O_TMPFILE into place consumes its backing path:
        // taking it out of the shared cell means no holder's later
        // close can unlink the file under its new name.
        let take_tmp = |vfs: &mut Vfs, fd: i32| -> Option<(TmpFile, PathBuf)> {
            let tmp = vfs.tmp_files.remove(&fd)?;
            let path = tmp.borrow_mut().take()?;
            Some((tmp, path))
        };
        let errno = || -(std::io::Error::last_os_error().raw_os_error().unwrap_or(2) as i64);
        if let Some(rest) = old
            .strip_prefix("/proc/self/fd/")
            .or_else(|| old.strip_prefix("/proc/thread-self/fd/"))
        {
            if let Ok(fd) = rest.parse::<i32>() {
                if let Some((tmp, src)) = take_tmp(self, fd) {
                    let new_host = self.resolve_at(newdir, new);
                    return match std::fs::rename(&src, &new_host) {
                        Ok(()) => 0,
                        Err(e) => {
                            *tmp.borrow_mut() = Some(src);
                            self.tmp_files.insert(fd, tmp);
                            -(e.raw_os_error().unwrap_or(2) as i64)
                        }
                    };
                }
                // A plain open file linked via its /proc/self/fd
                // name (apt stages .debs into its dpkg temp dir
                // this way): link the host fd itself with
                // AT_EMPTY_PATH, falling back to the host path
                // behind the fd when the kernel refuses.
                if let Some(Fd::File(f)) = self.fds.get(&fd) {
                    let host_fd = f.as_raw_fd();
                    let new_host = self.resolve_at(newdir, new);
                    let Ok(c_new) = CString::new(new_host.to_string_lossy().as_bytes())
                    else {
                        return EINVAL;
                    };
                    let empty = CString::new("").unwrap();
                    extern "C" {
                        fn linkat(
                            olddirfd: i32,
                            oldpath: *const std::os::raw::c_char,
                            newdirfd: i32,
                            newpath: *const std::os::raw::c_char,
                            flags: i32,
                        ) -> i32;
                    }
                    let r = unsafe {
                        linkat(host_fd, empty.as_ptr(), -100, c_new.as_ptr(), 0x1000)
                    };
                    if r == 0 {
                        return 0;
                    }
                    if let Ok(src) =
                        std::fs::read_link(format!("/proc/self/fd/{host_fd}"))
                    {
                        return match std::fs::hard_link(&src, &new_host) {
                            Ok(()) => 0,
                            Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
                        };
                    }
                    return errno();
                }
            }
        }
        extern "C" {
            fn linkat(
                olddirfd: i32,
                oldpath: *const std::os::raw::c_char,
                newdirfd: i32,
                newpath: *const std::os::raw::c_char,
                flags: i32,
            ) -> i32;
        }
        let new_host = self.resolve_at(newdir, new);
        let Ok(c_new) = CString::new(new_host.to_string_lossy().as_bytes()) else { return EINVAL };
        if flags & 0x1000 != 0 && old.is_empty() {
            if let Some((tmp, src)) = take_tmp(self, olddir) {
                return match std::fs::rename(&src, &new_host) {
                    Ok(()) => 0,
                    Err(e) => {
                        *tmp.borrow_mut() = Some(src);
                        self.tmp_files.insert(olddir, tmp);
                        -(e.raw_os_error().unwrap_or(2) as i64)
                    }
                };
            }
            let old_fd = match self.fds.get(&olddir) {
                Some(Fd::File(f)) => f.as_raw_fd(),
                _ => return EBADF,
            };
            let empty = CString::new("").unwrap();
            let r = unsafe { linkat(old_fd, empty.as_ptr(), -100, c_new.as_ptr(), 0x1000) };
            if r == 0 {
                return 0;
            }
            // AT_EMPTY_PATH needs CAP_DAC_READ_SEARCH on some
            // kernels; the host path behind the fd links fine.
            if let Ok(src) = std::fs::read_link(format!("/proc/self/fd/{old_fd}")) {
                return match std::fs::hard_link(&src, &new_host) {
                    Ok(()) => 0,
                    Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
                };
            }
            return errno();
        }
        let old_host = self.resolve_at(olddir, old);
        let Ok(c_old) = CString::new(old_host.to_string_lossy().as_bytes()) else { return EINVAL };
        let r = unsafe { linkat(-100, c_old.as_ptr(), -100, c_new.as_ptr(), flags & !0x1000) };
        // Real errno, not a blanket ENOENT: apt decides whether
        // to fall back to copying based on why the link failed,
        // and a fake ENOENT sent dpkg looking for a staged .deb
        // that was never created.
        if r == 0 { 0 } else { errno() }
    }

    pub fn renameat(&mut self, olddir: i32, old: &str, newdir: i32, new: &str) -> i64 {
        let old_abs = self.guest_abs(olddir, old);
        let new_abs = self.guest_abs(newdir, new);
        if self.overlay_for(&old_abs).is_some() || self.overlay_for(&new_abs).is_some() {
            // Copy source up (recursively for dirs), rename within
            // upper, whiteout the lower source name.
            fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
                let md = src.symlink_metadata()?;
                if md.file_type().is_symlink() {
                    let t = std::fs::read_link(src)?;
                    std::os::unix::fs::symlink(&t, dst)
                } else if md.is_dir() {
                    std::fs::create_dir_all(dst)?;
                    for e in std::fs::read_dir(src)?.flatten() {
                        copy_tree(&e.path(), &dst.join(e.file_name()))?;
                    }
                    Ok(())
                } else {
                    std::fs::copy(src, dst).map(|_| ())
                }
            }
            let src_cand = self.overlay_candidate(&old_abs);
            let Some(src_cand) = src_cand.filter(|c| c.symlink_metadata().is_ok()) else {
                return ENOENT;
            };
            let dst = match self.overlay_create_path(&new_abs) {
                Ok(Some(h)) => h,
                Ok(None) => self.resolve_at(newdir, new),
                Err(e) => return e,
            };
            // Stage through upper when source is in a lower layer.
            let staged = match self.overlay_copy_up(&old_abs) {
                Ok(Some(h)) => h,
                Ok(None) => src_cand.clone(),
                Err(e) => return e,
            };
            if staged.is_dir() && src_cand.is_dir() && staged != src_cand {
                // copy_up made an empty dir; fill it from lower.
                if let Err(e) = copy_tree(&src_cand, &staged) {
                    return -(e.raw_os_error().unwrap_or(2) as i64);
                }
            }
            if dst.symlink_metadata().is_ok() {
                if dst.is_dir() {
                    let _ = std::fs::remove_dir(&dst);
                } else {
                    let _ = std::fs::remove_file(&dst);
                }
            }
            return match std::fs::rename(&staged, &dst) {
                Ok(()) => {
                    // Whiteout lower source if it still shows.
                    let _ = self.overlay_unlink(&old_abs, staged.is_dir());
                    0
                }
                Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
            };
        }
        if self.is_virtual_path(olddir, old) || self.is_virtual_path(newdir, new) {
            return -30; // EROFS: rename across/inside virtual mounts unsupported
        }
        let oh = self.resolve_at(olddir, old);
        let nh = self.resolve_at(newdir, new);
        match std::fs::rename(&oh, &nh) {
            Ok(()) => 0,
            Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
        }
    }

    pub fn open_socket(&mut self, domain: i32, kind: i32) -> i64 {
        let kind = kind & 0xf; // strip SOCK_CLOEXEC/SOCK_NONBLOCK
        // AF_UNIX, AF_INET, AF_INET6, AF_NETLINK exist; anything
        // else is EAFNOSUPPORT rather than a socket that silently
        // goes nowhere.
        if !matches!(domain, 1 | 2 | 10 | 16) {
            return -97; // EAFNOSUPPORT
        }
        if domain == 16 && !matches!(kind, 2 | 3) {
            return -93; // EPROTONOSUPPORT
        }
        let isolated = !self.ns.net.initial;
        let udp = if kind == 2 && (domain == 2 || domain == 10) && !isolated {
            let bind_addr = if domain == 10 { "[::]:0" } else { "0.0.0.0:0" };
            match UdpSocket::bind(bind_addr) {
                Ok(s) => {
                    let _ = s.set_nonblocking(true);
                    Some(s)
                }
                Err(_) => None,
            }
        } else {
            None
        };
        if kind == 2 && (domain == 2 || domain == 10) && !isolated && udp.is_none() {
            return -97; // EAFNOSUPPORT
        }
        let fd = self.next_free_fd();
        self.fds.insert(
            fd,
            Fd::Socket(SocketState {
                domain,
                kind,
                udp,
                tcp: None,
                listener: None,
                connected_udp: None,
                bound: None,
                listening: false,
                unix_path: None,
                net: Rc::clone(&self.ns.net),
                vtcp: None,
                vudp: None,
                netlink_queue: VecDeque::new(),
                netlink_port: 0,
            }),
        );
        fd as i64
    }

    pub fn socket_domain(&self, fd: i32) -> Option<i32> {
        match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => Some(s.domain),
            _ => None,
        }
    }

    pub fn socket_local_addr(&self, fd: i32) -> Option<SocketAddr> {
        match self.fds.get(&fd) {
            Some(Fd::StreamPair { local, .. }) => *local,
            Some(Fd::Socket(s)) => {
                if let Some(u) = &s.udp {
                    u.local_addr().ok()
                } else if let Some(t) = &s.tcp {
                    t.local_addr().ok()
                } else if let Some(l) = &s.listener {
                    l.local_addr().ok()
                } else {
                    s.bound
                }
            }
            _ => None,
        }
    }

    pub fn socket_peer_addr(&self, fd: i32) -> Option<SocketAddr> {
        match self.fds.get(&fd) {
            Some(Fd::StreamPair { peer, .. }) => *peer,
            Some(Fd::Socket(s)) => {
                if let Some(t) = &s.tcp {
                    t.peer_addr().ok()
                } else {
                    s.connected_udp
                }
            }
            _ => None,
        }
    }

    /// IPv6 sockets on Linux report IPv4 peers as ::ffff:a.b.c.d. glibc's
    /// getaddrinfo asserts the returned sockaddr is either the socket family or
    /// an IPv4-mapped IPv6 address; returning AF_INET here crashed apt.
    pub fn source_for_domain(&self, fd: i32, addr: SocketAddr) -> SocketAddr {
        if self.socket_domain(fd) == Some(10) {
            if let SocketAddr::V4(v4) = addr {
                return SocketAddr::V6(SocketAddrV6::new(
                    v4.ip().to_ipv6_mapped(),
                    v4.port(),
                    0,
                    0,
                ));
            }
        }
        addr
    }

    pub fn socket_connect(&mut self, fd: i32, addr: SocketAddr) -> i64 {
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[connect] fd={fd} addr={addr}");
        }
        // Isolated net namespace: loopback only, through this
        // namespace's own endpoint registry. External addresses
        // are unreachable and parent-namespace listeners do not
        // exist here.
        let isolated = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if !s.net.initial && s.domain != 1 => {
                Some((Rc::clone(&s.net), s.kind))
            }
            _ => None,
        };
        if let Some((net, kind)) = isolated {
            if !net.lo_up.get() || !addr.ip().is_loopback() {
                return -101; // ENETUNREACH
            }
            if kind == 2 {
                // UDP connect: bind an ephemeral loopback source
                // if needed, remember the peer.
                let need_bind = match self.fds.get(&fd) {
                    Some(Fd::Socket(s)) => s.vudp.is_none(),
                    _ => false,
                };
                if need_bind {
                    let src: SocketAddr = if addr.is_ipv6() {
                        format!("[::1]:{}", net.alloc_port()).parse().unwrap()
                    } else {
                        format!("127.0.0.1:{}", net.alloc_port()).parse().unwrap()
                    };
                    match net.udp_bind(src) {
                        Ok(ep) => {
                            if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                                s.bound = Some(src);
                                s.vudp = Some(ep);
                            }
                        }
                        Err(e) => return e,
                    }
                }
                if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                    s.connected_udp = Some(addr);
                }
                return 0;
            }
            let Some(ep) = net.tcp_lookup(&addr) else {
                return -111; // ECONNREFUSED
            };
            if !ep.listening.get() {
                return -111;
            }
            let client_local: SocketAddr = if addr.is_ipv6() {
                format!("[::1]:{}", net.alloc_port()).parse().unwrap()
            } else {
                format!("127.0.0.1:{}", net.alloc_port()).parse().unwrap()
            };
            let server_local = if ep.addr.ip().is_unspecified() {
                let mut a = addr;
                a.set_port(ep.addr.port());
                a
            } else {
                ep.addr
            };
            let (mut client, server) = Self::stream_pair();
            if let Fd::StreamPair { rx, tx, .. } = server {
                ep.pending
                    .borrow_mut()
                    .push_back((rx, tx, Some(server_local), Some(client_local)));
            }
            if let Fd::StreamPair { local, peer, .. } = &mut client {
                *local = Some(client_local);
                *peer = Some(server_local);
            }
            self.fds.insert(fd, client);
            return 0;
        }
        let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) else {
            return EBADF;
        };
        if s.domain == 1 {
            return -111; // AF_UNIX not implemented: connect refused
        }
        if s.kind == 2 {
            if let Some(u) = &s.udp {
                match u.connect(addr) {
                    Ok(()) => {
                        s.connected_udp = Some(addr);
                        return 0;
                    }
                    Err(_) => return -101,
                }
            }
            return -97;
        }
        match TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(10)) {
            Ok(t) => {
                let _ = t.set_nonblocking(true);
                s.tcp = Some(t);
                0
            }
            Err(e) => {
                use std::io::ErrorKind::*;
                match e.kind() {
                    ConnectionRefused => -111,
                    TimedOut => -110,
                    _ => -101, // ENETUNREACH
                }
            }
        }
    }

    pub fn socket_send(
        &mut self,
        fd: i32,
        data: &[u8],
        addr: Option<SocketAddr>,
    ) -> Result<usize, i64> {
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!(
                "[sock-send] fd={fd} n={} addr={addr:?} head={:?}",
                data.len(),
                String::from_utf8_lossy(&data[..data.len().min(120)])
            );
        }
        if self.is_stream_pair(fd) {
            let w = self.write(fd, data);
            return if w < 0 { Err(w) } else { Ok(w as usize) };
        }
        // Netlink: the request generates dump replies queued for
        // recvmsg, like the kernel's rtnetlink.
        if matches!(self.fds.get(&fd), Some(Fd::Socket(s)) if s.domain == 16) {
            return self.netlink_send(fd, data);
        }
        // Isolated-namespace UDP: deliver into the destination
        // endpoint's queue in this namespace, or drop (UDP).
        let vudp = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if !s.net.initial && s.kind == 2 => {
                Some((Rc::clone(&s.net), s.connected_udp, s.bound))
            }
            _ => None,
        };
        if let Some((net, connected, bound)) = vudp {
            let Some(dest) = addr.or(connected) else {
                return Err(-89); // EDESTADDRREQ
            };
            if !net.lo_up.get() || !dest.ip().is_loopback() {
                return Err(-101); // ENETUNREACH
            }
            if let Some(ep) = net.udp_lookup(&dest) {
                let src = bound.unwrap_or_else(|| {
                    if dest.is_ipv6() {
                        "[::1]:0".parse().unwrap()
                    } else {
                        "127.0.0.1:0".parse().unwrap()
                    }
                });
                ep.queue.borrow_mut().push_back((data.to_vec(), src));
            }
            return Ok(data.len());
        }
        let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) else {
            return Err(EBADF);
        };
        if s.domain == 1 {
            return Err(-111);
        }
        if s.kind == 2 {
            let Some(u) = &s.udp else { return Err(-97) };
            let res = match addr.or(s.connected_udp) {
                Some(a) => u.send_to(data, a),
                None => u.send(data),
            };
            return match res {
                Ok(n) => Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(-11),
                Err(_) => Err(-111),
            };
        }
        let Some(t) = &mut s.tcp else { return Err(-107) }; // ENOTCONN
        use std::io::Write;
        match (&*t).write(data) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(-11),
            Err(_) => Err(-111),
        }
    }

    pub fn socket_recv(
        &mut self,
        fd: i32,
        len: usize,
        want_addr: bool,
    ) -> Result<(Vec<u8>, Option<SocketAddr>), i64> {
        if self.is_stream_pair(fd) {
            return match self.read(fd, len) {
                Ok(data) => {
                    if data.is_empty() && self.fd_hangup(fd) {
                        Ok((data, None))
                    } else if data.is_empty() {
                        Err(-11)
                    } else {
                        Ok((data, None))
                    }
                }
                Err(e) => Err(e),
            };
        }
        if matches!(self.fds.get(&fd), Some(Fd::Socket(s)) if s.domain == 16) {
            return match self.fds.get_mut(&fd) {
                Some(Fd::Socket(s)) => match s.netlink_queue.pop_front() {
                    Some(msg) => Ok((msg, None)),
                    None => Err(-11),
                },
                _ => Err(EBADF),
            };
        }
        let vudp = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if !s.net.initial && s.kind == 2 => s.vudp.clone(),
            _ => None,
        };
        if let Some(ep) = vudp {
            return match ep.queue.borrow_mut().pop_front() {
                Some((data, src)) => Ok((data, if want_addr { Some(src) } else { None })),
                None => Err(-11),
            };
        }
        if matches!(self.fds.get(&fd), Some(Fd::Socket(s)) if !s.net.initial && s.kind == 2) {
            return Err(-11); // unbound isolated UDP: nothing queued
        }
        let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) else {
            return Err(EBADF);
        };
        if s.domain == 1 {
            return Ok((Vec::new(), None));
        }
        if s.kind == 2 {
            let Some(u) = &s.udp else { return Err(-97) };
            let mut buf = vec![0u8; len];
            let res = if want_addr {
                u.recv_from(&mut buf)
            } else {
                match u.recv(&mut buf) {
                    Ok(n) => Ok((n, u.local_addr().unwrap_or_else(|_| "0.0.0.0:0".parse().unwrap()))),
                    Err(e) => Err(e),
                }
            };
            return match res {
                Ok((n, src)) => {
                    buf.truncate(n);
                    Ok((buf, if want_addr { Some(src) } else { None }))
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(-11),
                Err(_) => Ok((Vec::new(), None)),
            };
        }
        let Some(t) = &mut s.tcp else { return Err(-107) };
        use std::io::Read;
        let mut buf = vec![0u8; len];
        match (&*t).read(&mut buf) {
            Ok(0) => Ok((Vec::new(), None)),
            Ok(n) => {
                buf.truncate(n);
                Ok((buf, None))
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(-11),
            Err(_) => Ok((Vec::new(), None)),
        }
    }

    pub fn socket_shutdown(&mut self, fd: i32) -> i64 {
        if let Some(Fd::Socket(s)) = self.fds.get(&fd) {
            if let Some(t) = &s.tcp {
                let _ = t.shutdown(std::net::Shutdown::Both);
            }
            0
        } else {
            EBADF
        }
    }

    pub fn get_file_fd(&self, fd: i32) -> Option<i32> {
        use std::os::unix::io::AsRawFd;
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => Some(f.as_raw_fd()),
            _ => None,
        }
    }

    pub fn is_socket(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Socket(_)))
    }

    pub fn fd_numbers(&self) -> Vec<i32> {
        self.fds.keys().copied().collect()
    }

    pub fn has_fd(&self, fd: i32) -> bool {
        self.fds.contains_key(&fd)
    }

    /// Host poll(2) on a real socket fd: the only honest source
    /// of TCP/UDP/listener readiness, hangup and error state.
    fn host_poll(raw_fd: i32, events: i16) -> i16 {
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        extern "C" {
            fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
        }
        let mut pfd = PollFd { fd: raw_fd, events, revents: 0 };
        let rc = unsafe { poll(&mut pfd, 1, 0) };
        if rc > 0 { pfd.revents } else { 0 }
    }

    fn socket_revents(sock: &SocketState) -> i16 {
        use std::os::unix::io::AsRawFd;
        const POLLIN: i16 = 0x1;
        const POLLOUT: i16 = 0x4;
        let raw = if let Some(u) = &sock.udp {
            Some(u.as_raw_fd())
        } else if let Some(t) = &sock.tcp {
            Some(t.as_raw_fd())
        } else if let Some(l) = &sock.listener {
            Some(l.as_raw_fd())
        } else {
            None
        };
        match raw {
            Some(r) => Self::host_poll(r, POLLIN | POLLOUT),
            // Unconnected stream socket: writable, never readable.
            None => POLLOUT,
        }
    }

    /// Full readiness mask in epoll bits for one fd; None = bad
    /// fd. This is the single source poll/ppoll/epoll all read,
    /// so the three can never disagree about a socket or pipe.
    pub fn fd_ready_mask(&self, fd: i32) -> Option<u32> {
        self.fd_ready_mask_depth(fd, 0)
    }

    fn fd_ready_mask_depth(&self, fd: i32, depth: usize) -> Option<u32> {
        let entry = self.fds.get(&fd)?;
        let mut mask = 0u32;
        match entry {
            Fd::Stdin => {
                if self.tty.readable_len() > 0 || self.tty.stdin_eof_pending() {
                    mask |= EPOLLIN;
                }
                mask |= EPOLLOUT;
            }
            Fd::Stdout | Fd::Stderr => mask |= EPOLLOUT,
            Fd::Null | Fd::Zero | Fd::Full => mask |= EPOLLIN | EPOLLOUT,
            Fd::File(_) | Fd::Dir { .. } | Fd::VirtualDir { .. } => {
                mask |= EPOLLIN | EPOLLOUT;
            }
            Fd::Virtual { writable, .. } => {
                mask |= EPOLLIN;
                if *writable {
                    mask |= EPOLLOUT;
                }
            }
            Fd::Socket(sock) => {
                if let Some(ep) = &sock.vtcp {
                    if ep.listening.get() && !ep.pending.borrow().is_empty() {
                        mask |= EPOLLIN;
                    }
                }
                if let Some(ep) = &sock.vudp {
                    if !ep.queue.borrow().is_empty() {
                        mask |= EPOLLIN;
                    }
                    mask |= EPOLLOUT;
                }
                if sock.domain == 16 && !sock.netlink_queue.is_empty() {
                    mask |= EPOLLIN;
                }
                let rev = Self::socket_revents(sock);
                if rev & 0x1 != 0 {
                    mask |= EPOLLIN;
                }
                if rev & 0x4 != 0 && sock.listener.is_none() {
                    mask |= EPOLLOUT;
                }
                if rev & 0x8 != 0 {
                    mask |= EPOLLERR;
                }
                if rev & 0x10 != 0 {
                    mask |= EPOLLHUP | EPOLLRDHUP;
                }
                // A connected stream socket whose peer closed reads
                // as readable (EOF) even when poll only says HUP.
                if mask & EPOLLHUP != 0 {
                    mask |= EPOLLIN;
                }
            }
            Fd::Epoll(state) => {
                // Nested epoll: readable when a wait would return
                // events. Depth-capped so a cycle cannot recurse.
                if depth < 4 && self.epoll_has_ready(state, depth + 1) {
                    mask |= EPOLLIN;
                }
            }
            Fd::EventFd(st) => {
                let st = st.borrow();
                if st.counter > 0 {
                    mask |= EPOLLIN;
                }
                if st.counter < u64::MAX - 1 {
                    mask |= EPOLLOUT;
                }
            }
            Fd::TimerFd(st) => {
                let mut st = st.borrow_mut();
                st.refresh();
                if st.pending > 0 {
                    mask |= EPOLLIN;
                }
            }
            Fd::SignalFd { mask: m } => {
                if self
                    .signal_queue
                    .iter()
                    .any(|&sig| sig >= 1 && sig <= 64 && (m >> (sig - 1)) & 1 == 1)
                {
                    mask |= EPOLLIN;
                }
            }
            Fd::Inotify(st) => {
                let st = Rc::clone(st);
                self.inotify_refresh(&st);
                if !st.borrow().queue.is_empty() {
                    mask |= EPOLLIN;
                }
            }
            Fd::UnixListener { pending, .. } => {
                if !pending.borrow().is_empty() {
                    mask |= EPOLLIN;
                }
            }
            _ => {}
        }
        if let Some(q) = entry.read_queue() {
            let q = q.borrow();
            if !q.buf.is_empty() || q.writers == 0 {
                mask |= EPOLLIN;
            }
            if q.writers == 0 {
                mask |= EPOLLHUP | EPOLLRDHUP;
                if !q.buf.is_empty() {
                    // Data remains: HUP only once drained, RDHUP now.
                    mask &= !EPOLLHUP;
                }
            }
        }
        if entry.write_queue().is_some() {
            mask |= EPOLLOUT;
        }
        if let Fd::StreamPair { shut_read: true, .. } = entry {
            mask &= !EPOLLIN;
        }
        Some(mask)
    }

    /// Monotonic activity token for edge-triggered epoll: changes
    /// whenever new input arrives, even if readiness never dropped
    /// in between (drain+refill between waits).
    fn fd_level(&self, fd: i32) -> u64 {
        match self.fds.get(&fd) {
            Some(entry) if entry.read_queue().is_some() => {
                entry.read_queue().unwrap().borrow().total_written
            }
            Some(Fd::EventFd(st)) => st.borrow().total,
            Some(Fd::TimerFd(st)) => {
                let mut st = st.borrow_mut();
                st.refresh();
                st.total
            }
            Some(Fd::SignalFd { .. }) => self.signal_total,
            Some(Fd::Inotify(st)) => st.borrow().total,
            Some(Fd::UnixListener { pending, .. }) => pending.borrow().len() as u64,
            Some(Fd::Stdin) => self.tty.readable_len() as u64,
            _ => 0,
        }
    }

    fn epoll_has_ready(&self, state: &Rc<RefCell<EpollState>>, depth: usize) -> bool {
        let interests: Vec<(i32, u32)> = state
            .borrow()
            .interests
            .iter()
            .map(|(&fd, i)| (fd, i.events))
            .collect();
        interests.iter().any(|&(fd, events)| {
            self.fd_ready_mask_depth(fd, depth)
                .is_some_and(|m| m & (events | EPOLLERR | EPOLLHUP) != 0)
        })
    }

    /// Read readiness for poll/select: None = bad fd, Some(false) = would block.
    pub fn fd_readable(&self, fd: i32) -> Option<bool> {
        self.fd_ready_mask(fd).map(|m| m & EPOLLIN != 0)
    }

    pub fn fd_writable(&self, fd: i32) -> Option<bool> {
        self.fd_ready_mask(fd).map(|m| m & EPOLLOUT != 0)
    }

    pub fn fd_hangup(&self, fd: i32) -> bool {
        self.fd_ready_mask(fd).is_some_and(|m| m & EPOLLHUP != 0)
    }

    /// Bytes readable now, for FIONREAD: pipe queue depth, socket
    /// peek count, eventfd/timerfd/signalfd/inotify record sizes.
    pub fn fd_readable_bytes(&self, fd: i32) -> i32 {
        match self.fds.get(&fd) {
            Some(entry) if entry.read_queue().is_some() => {
                entry.read_queue().unwrap().borrow().buf.len() as i32
            }
            Some(Fd::Stdin) => self.tty.readable_len() as i32,
            Some(Fd::EventFd(st)) => {
                if st.borrow().counter > 0 { 8 } else { 0 }
            }
            Some(Fd::TimerFd(st)) => {
                let mut st = st.borrow_mut();
                st.refresh();
                if st.pending > 0 { 8 } else { 0 }
            }
            Some(Fd::SignalFd { .. }) => {
                if self.fd_readable(fd) == Some(true) { 128 } else { 0 }
            }
            Some(Fd::Socket(sock)) => {
                let mut buf = vec![0u8; 65536];
                if let Some(t) = &sock.tcp {
                    t.peek(&mut buf).map(|n| n as i32).unwrap_or(0)
                } else if let Some(u) = &sock.udp {
                    u.peek(&mut buf).map(|n| n as i32).unwrap_or(0)
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    pub fn pipe_writers(&self, fd: i32) -> usize {
        match self.fds.get(&fd).and_then(|e| e.read_queue()) {
            Some(q) => q.borrow().writers,
            None => 0,
        }
    }

    pub fn pipe_info(&self, fd: i32) -> String {
        match self.fds.get(&fd) {
            Some(Fd::PipeRead(q)) => {
                let q = q.borrow();
                format!("id={} buf={} writers={}", q.id, q.buf.len(), q.writers)
            }
            _ => "notpipe".into(),
        }
    }

    pub fn read_would_block(&self, fd: i32) -> bool {
        match self.fds.get(&fd).and_then(|e| e.read_queue()) {
            Some(q) => {
                let q = q.borrow();
                q.buf.is_empty() && q.writers > 0
            }
            None => false,
        }
    }

    /// Lowest free fd, as POSIX requires of open/pipe/dup: programs
    /// that close a std fd and reopen expect to land back on it.
    pub fn next_free_fd(&self) -> i32 {
        self.next_free_fd_from(0)
    }

    pub fn next_free_fd_from(&self, min: i32) -> i32 {
        let mut fd = min.max(0);
        while self.fds.contains_key(&fd) {
            fd += 1;
        }
        fd
    }

    /// pipe2(2): returns the two new fds (read, write).
    pub fn pipe(&mut self) -> (i32, i32) {
        let id = PIPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let q = Rc::new(RefCell::new(Pipe {
            id,
            buf: VecDeque::new(),
            writers: 1,
            total_written: 0,
        }));
        let rd = self.next_free_fd();
        self.fds.insert(rd, Fd::PipeRead(Rc::clone(&q)));
        let wr = self.next_free_fd();
        self.fds.insert(wr, Fd::PipeWrite(q));
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[pipe] id={id} rd={rd} wr={wr}");
        }
        (rd, wr)
    }

    /// dup3(2): copy oldfd onto newfd (pipes keep sharing the queue).
    /// An occupied target is closed first, with its pipe-writer count
    /// and tmpfile reference released like a plain close.
    pub fn dup3(&mut self, oldfd: i32, newfd: i32) -> i64 {
        if oldfd == newfd {
            return EINVAL;
        }
        let entry = match self.fds.get(&oldfd) {
            Some(entry) => match entry.dup_entry() {
                Some(e) => e,
                None => return EINVAL,
            },
            None => return EBADF,
        };
        let tmp = self.tmp_files.get(&oldfd).cloned();
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[dup3] old={oldfd} new={newfd}");
        }
        if self.fds.contains_key(&newfd) {
            self.release_fd(newfd);
        }
        self.cloexec.remove(&newfd);
        self.nonblock.remove(&newfd);
        self.fds.insert(newfd, entry);
        if let Some(tmp) = tmp {
            self.tmp_files.insert(newfd, tmp);
        }
        newfd as i64
    }

    fn alloc_fd(&mut self, entry: Fd, flags: i32) -> i64 {
        let fd = self.next_free_fd();
        self.fds.insert(fd, entry);
        if flags & 0x80000 != 0 {
            self.cloexec.insert(fd);
        }
        if flags & 0x800 != 0 {
            self.nonblock.insert(fd);
        }
        fd as i64
    }

    // ---- epoll -------------------------------------------------
    pub fn epoll_create(&mut self, flags: i32) -> i64 {
        if flags & !0x80000 != 0 {
            return EINVAL;
        }
        self.alloc_fd(Fd::Epoll(Rc::new(RefCell::new(EpollState::default()))), flags)
    }

    fn epoll_pollable(&self, fd: i32) -> bool {
        !matches!(
            self.fds.get(&fd),
            Some(
                Fd::File(_)
                    | Fd::Dir { .. }
                    | Fd::Virtual { .. }
                    | Fd::VirtualDir { .. }
                    | Fd::Null
                    | Fd::Zero
                    | Fd::Full
            )
        )
    }

    /// epoll_ctl(epfd, op, fd, event): op 1=ADD 2=DEL 3=MOD.
    pub fn epoll_ctl(&mut self, epfd: i32, op: i32, fd: i32, events: u32, data: u64) -> i64 {
        let state = match self.fds.get(&epfd) {
            None => return EBADF,
            Some(Fd::Epoll(s)) => Rc::clone(s),
            Some(_) => return EINVAL,
        };
        if !self.fds.contains_key(&fd) {
            return EBADF;
        }
        if fd == epfd {
            return EINVAL;
        }
        match op {
            1 => {
                if state.borrow().interests.contains_key(&fd) {
                    return -17; // EEXIST
                }
                if !self.epoll_pollable(fd) {
                    return -1; // EPERM: regular files do not support epoll
                }
                state.borrow_mut().interests.insert(
                    fd,
                    EpollInterest {
                        events,
                        data,
                        was_ready: false,
                        level: 0,
                        armed: true,
                        fresh: true,
                    },
                );
                0
            }
            2 => {
                if state.borrow_mut().interests.remove(&fd).is_some() {
                    0
                } else {
                    ENOENT
                }
            }
            3 => {
                let mut st = state.borrow_mut();
                match st.interests.get_mut(&fd) {
                    Some(i) => {
                        i.events = events;
                        i.data = data;
                        i.armed = true;
                        i.fresh = true;
                        i.was_ready = false;
                        0
                    }
                    None => ENOENT,
                }
            }
            _ => EINVAL,
        }
    }

    /// One epoll_pwait scan: collect up to `maxevents` ready
    /// (events, data) pairs, applying LT/ET/ONESHOT bookkeeping.
    /// Empty vec = nothing ready (caller blocks or times out).
    pub fn epoll_collect(&mut self, epfd: i32, maxevents: usize) -> Result<Vec<(u32, u64)>, i64> {
        let state = match self.fds.get(&epfd) {
            None => return Err(EBADF),
            Some(Fd::Epoll(s)) => Rc::clone(s),
            Some(_) => return Err(EINVAL),
        };
        let snapshot: Vec<(i32, EpollInterest)> = state
            .borrow()
            .interests
            .iter()
            .map(|(&fd, i)| (fd, i.clone()))
            .collect();
        let mut out: Vec<(u32, u64)> = Vec::new();
        let mut updates: Vec<(i32, bool, u64, bool, bool)> = Vec::new();
        for (fd, interest) in snapshot {
            let ready_mask = self.fd_ready_mask(fd).unwrap_or(0);
            // EPOLLERR/EPOLLHUP are always reported; EPOLLRDHUP
            // only when requested, like the kernel.
            let report = ready_mask & (interest.events | EPOLLERR | EPOLLHUP);
            let level = self.fd_level(fd);
            let is_ready = report != 0;
            let edge = interest.events & EPOLLET != 0;
            let mut deliver = false;
            if is_ready && interest.armed {
                deliver = if edge {
                    interest.fresh || !interest.was_ready || level != interest.level
                } else {
                    true
                };
            }
            if deliver && out.len() < maxevents {
                out.push((report, interest.data));
                let armed = interest.events & EPOLLONESHOT == 0;
                updates.push((fd, true, level, armed, false));
            } else if deliver {
                // Ready but no room in this batch: keep it fresh
                // so the next wait reports it (kernel ready list).
                updates.push((fd, interest.was_ready, interest.level, interest.armed, true));
            } else {
                updates.push((fd, is_ready, level, interest.armed, false));
            }
        }
        let mut st = state.borrow_mut();
        for (fd, was_ready, level, armed, fresh) in updates {
            if let Some(i) = st.interests.get_mut(&fd) {
                i.was_ready = was_ready;
                i.level = level;
                i.armed = armed;
                i.fresh = fresh;
            }
        }
        Ok(out)
    }

    // ---- eventfd / timerfd / signalfd / inotify / memfd --------
    pub fn epoll_debug(&mut self, epfd: i32) -> Vec<(i32, u32, u32, u64)> {
        let Some(Fd::Epoll(state)) = self.fds.get(&epfd) else {
            return Vec::new();
        };
        let state = Rc::clone(state);
        let interests: Vec<(i32, u32)> = state
            .borrow()
            .interests
            .iter()
            .map(|(&fd, i)| (fd, i.events))
            .collect();
        interests
            .into_iter()
            .map(|(fd, ev)| {
                (
                    fd,
                    ev,
                    self.fd_ready_mask(fd).unwrap_or(0xffff),
                    self.fd_level(fd),
                )
            })
            .collect()
    }

    pub fn eventfd(&mut self, init: u32, flags: i32) -> i64 {
        if flags & !(1 | 0x800 | 0x80000) != 0 {
            return EINVAL;
        }
        self.alloc_fd(
            Fd::EventFd(Rc::new(RefCell::new(EventFdState {
                counter: init as u64,
                semaphore: flags & 1 != 0,
                total: init as u64,
            }))),
            flags,
        )
    }

    pub fn timerfd_create(&mut self, clockid: i32, flags: i32) -> i64 {
        if !matches!(clockid, 0 | 1 | 7 | 8 | 9) {
            return EINVAL;
        }
        if flags & !(0x800 | 0x80000) != 0 {
            return EINVAL;
        }
        self.alloc_fd(
            Fd::TimerFd(Rc::new(RefCell::new(TimerFdState {
                clockid,
                deadline: None,
                interval: std::time::Duration::ZERO,
                pending: 0,
                total: 0,
            }))),
            flags,
        )
    }

    fn timerfd_state(&self, fd: i32) -> Option<Rc<RefCell<TimerFdState>>> {
        match self.fds.get(&fd) {
            Some(Fd::TimerFd(s)) => Some(Rc::clone(s)),
            _ => None,
        }
    }

    /// Returns ((interval_sec, interval_nsec), (value_sec, value_nsec))
    /// remaining, the itimerspec layout.
    pub fn timerfd_gettime(&self, fd: i32) -> Result<((i64, i64), (i64, i64)), i64> {
        let st = self.timerfd_state(fd).ok_or(EINVAL)?;
        let mut st = st.borrow_mut();
        st.refresh();
        let remain = st
            .deadline
            .map(|d| d.saturating_duration_since(std::time::Instant::now()))
            .unwrap_or_default();
        Ok((
            (st.interval.as_secs() as i64, st.interval.subsec_nanos() as i64),
            (remain.as_secs() as i64, remain.subsec_nanos() as i64),
        ))
    }

    pub fn timerfd_settime(
        &self,
        fd: i32,
        flags: i32,
        interval: (i64, i64),
        value: (i64, i64),
    ) -> Result<((i64, i64), (i64, i64)), i64> {
        if interval.0 < 0 || value.0 < 0 || !(0..1_000_000_000).contains(&interval.1)
            || !(0..1_000_000_000).contains(&value.1)
        {
            return Err(EINVAL);
        }
        let old = self.timerfd_gettime(fd)?;
        let st = self.timerfd_state(fd).ok_or(EINVAL)?;
        let mut st = st.borrow_mut();
        st.interval = std::time::Duration::new(interval.0 as u64, interval.1 as u32);
        st.pending = 0;
        if value == (0, 0) {
            st.deadline = None;
        } else if flags & 1 != 0 {
            // TFD_TIMER_ABSTIME: value is on the fd's clock.
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let target = std::time::Duration::new(value.0 as u64, value.1 as u32);
            let delta = if matches!(st.clockid, 0 | 8) {
                target.saturating_sub(now_unix)
            } else {
                // Monotonic-family abstime cannot be mapped to a
                // host Instant epoch; treat the value as relative
                // rather than expiring instantly or never.
                target
            };
            st.deadline = Some(std::time::Instant::now() + delta);
        } else {
            st.deadline = Some(
                std::time::Instant::now()
                    + std::time::Duration::new(value.0 as u64, value.1 as u32),
            );
        }
        Ok(old)
    }

    pub fn signalfd(&mut self, fd: i32, mask: u64, flags: i32) -> i64 {
        if flags & !(0x800 | 0x80000) != 0 {
            return EINVAL;
        }
        if fd == -1 {
            return self.alloc_fd(Fd::SignalFd { mask }, flags);
        }
        match self.fds.get_mut(&fd) {
            Some(Fd::SignalFd { mask: m }) => {
                *m = mask;
                fd as i64
            }
            Some(_) => EINVAL,
            None => EBADF,
        }
    }

    /// Union of every signalfd mask in this process: the runtime
    /// routes blocked signals in this set to the signal queue.
    pub fn signalfd_masks(&self) -> u64 {
        self.fds
            .values()
            .filter_map(|e| match e {
                Fd::SignalFd { mask } => Some(*mask),
                _ => None,
            })
            .fold(0, |a, m| a | m)
    }

    pub fn queue_signalfd(&mut self, sig: i32) {
        self.signal_queue.push_back(sig);
        self.signal_total += 1;
    }

    pub fn inotify_init(&mut self, flags: i32) -> i64 {
        if flags & !(0x800 | 0x80000) != 0 {
            return EINVAL;
        }
        self.alloc_fd(
            Fd::Inotify(Rc::new(RefCell::new(InotifyState {
                next_wd: 1,
                ..Default::default()
            }))),
            flags,
        )
    }

    fn inotify_snapshot(host: &Path) -> (bool, i128, u64, bool, BTreeSet<String>) {
        match std::fs::metadata(host) {
            Ok(m) => {
                let mtime_ns = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as i128)
                    .unwrap_or(0);
                let entries = if m.is_dir() {
                    std::fs::read_dir(host)
                        .map(|rd| {
                            rd.filter_map(|e| e.ok())
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    BTreeSet::new()
                };
                (true, mtime_ns, m.len(), m.is_dir(), entries)
            }
            Err(_) => (false, 0, 0, false, BTreeSet::new()),
        }
    }

    pub fn inotify_add_watch(&mut self, fd: i32, guest_path: &str, mask: u32) -> i64 {
        let state = match self.fds.get(&fd) {
            Some(Fd::Inotify(s)) => Rc::clone(s),
            Some(_) => return EINVAL,
            None => return EBADF,
        };
        let host = self.resolve_at(-100, guest_path);
        let (exists, mtime_ns, size, is_dir, entries) = Self::inotify_snapshot(&host);
        if !exists {
            return ENOENT;
        }
        const IN_ONLYDIR: u32 = 0x0100_0000;
        if mask & IN_ONLYDIR != 0 && !is_dir {
            return ENOTDIR;
        }
        let mut st = state.borrow_mut();
        if let Some((&wd, w)) = st.watches.iter_mut().find(|(_, w)| w.host == host) {
            const IN_MASK_ADD: u32 = 0x2000_0000;
            if mask & IN_MASK_ADD != 0 {
                w.mask |= mask;
            } else {
                w.mask = mask;
            }
            return wd as i64;
        }
        let wd = st.next_wd;
        st.next_wd += 1;
        st.watches.insert(
            wd,
            InotifyWatch {
                host,
                mask,
                exists,
                mtime_ns,
                size,
                is_dir,
                entries,
            },
        );
        wd as i64
    }

    pub fn inotify_rm_watch(&mut self, fd: i32, wd: i32) -> i64 {
        let state = match self.fds.get(&fd) {
            Some(Fd::Inotify(s)) => Rc::clone(s),
            Some(_) => return EINVAL,
            None => return EBADF,
        };
        let mut st = state.borrow_mut();
        if st.watches.remove(&wd).is_some() {
            st.queue.push_back(InotifyEvent {
                wd,
                mask: 0x8000, // IN_IGNORED
                cookie: 0,
                name: String::new(),
            });
            st.total += 1;
            0
        } else {
            EINVAL
        }
    }

    /// Poll watched paths for changes and queue events. There is
    /// no host inotify fd to borrow (the guest paths live under
    /// the rootfs and the runtime is cooperative), so readiness
    /// checks diff metadata/entry snapshots instead.
    pub fn inotify_refresh(&self, state: &Rc<RefCell<InotifyState>>) {
        const IN_MODIFY: u32 = 0x2;
        const IN_ATTRIB: u32 = 0x4;
        const IN_MOVED_FROM: u32 = 0x40;
        const IN_MOVED_TO: u32 = 0x80;
        const IN_CREATE: u32 = 0x100;
        const IN_DELETE: u32 = 0x200;
        const IN_DELETE_SELF: u32 = 0x400;
        const IN_MOVE_SELF: u32 = 0x800;
        const IN_IGNORED: u32 = 0x8000;
        const IN_ISDIR: u32 = 0x4000_0000;
        const IN_ONESHOT: u32 = 0x8000_0000;
        let mut st = state.borrow_mut();
        let wds: Vec<i32> = st.watches.keys().copied().collect();
        for wd in wds {
            let Some(w) = st.watches.get(&wd) else { continue };
            let (exists, mtime_ns, size, is_dir, entries) = Self::inotify_snapshot(&w.host);
            let mut events: Vec<InotifyEvent> = Vec::new();
            let mut drop_watch = false;
            if w.exists && !exists {
                if w.mask & IN_DELETE_SELF != 0 {
                    events.push(InotifyEvent { wd, mask: IN_DELETE_SELF, cookie: 0, name: String::new() });
                }
                events.push(InotifyEvent { wd, mask: IN_IGNORED, cookie: 0, name: String::new() });
                drop_watch = true;
            } else if exists {
                if is_dir {
                    for name in entries.difference(&w.entries) {
                        if w.mask & IN_CREATE != 0 {
                            events.push(InotifyEvent { wd, mask: IN_CREATE, cookie: 0, name: name.clone() });
                        }
                    }
                    for name in w.entries.difference(&entries) {
                        if w.mask & IN_DELETE != 0 {
                            events.push(InotifyEvent { wd, mask: IN_DELETE, cookie: 0, name: name.clone() });
                        }
                    }
                }
                if mtime_ns != w.mtime_ns || size != w.size {
                    let m = if size != w.size { IN_MODIFY } else { IN_ATTRIB };
                    if w.mask & m != 0 {
                        events.push(InotifyEvent {
                            wd,
                            mask: m | if is_dir { IN_ISDIR } else { 0 },
                            cookie: 0,
                            name: String::new(),
                        });
                    }
                }
            }
            let _ = (IN_MOVED_FROM, IN_MOVED_TO, IN_MOVE_SELF);
            let oneshot = w.mask & IN_ONESHOT != 0;
            if drop_watch {
                st.watches.remove(&wd);
            } else if let Some(w) = st.watches.get_mut(&wd) {
                w.exists = exists;
                w.mtime_ns = mtime_ns;
                w.size = size;
                w.is_dir = is_dir;
                w.entries = entries;
            }
            if !events.is_empty() {
                st.total += events.len() as u64;
                st.queue.extend(events);
                if oneshot {
                    st.watches.remove(&wd);
                    st.queue.push_back(InotifyEvent { wd, mask: IN_IGNORED, cookie: 0, name: String::new() });
                    st.total += 1;
                }
            }
        }
    }

    pub fn memfd_create(&mut self, name: &str, flags: i32) -> i64 {
        // MFD_CLOEXEC=1, MFD_ALLOW_SEALING=2, MFD_HUGETLB=4,
        // MFD_NOEXEC_SEAL=8, MFD_EXEC=0x10. Seals are accepted
        // and not enforced beyond fcntl reporting none set.
        if flags & !0x1f != 0 {
            return EINVAL;
        }
        static MEMFD_INO: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0x6d65_6d00);
        let ino = MEMFD_INO.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fd = self.next_free_fd();
        self.fds.insert(
            fd,
            Fd::Virtual {
                path: format!("/memfd:{name}"),
                data: Rc::new(RefCell::new(Vec::new())),
                pos: Rc::new(RefCell::new(0)),
                mode: 0o100600,
                ino,
                writable: true,
            },
        );
        if flags & 1 != 0 {
            self.cloexec.insert(fd);
        }
        fd as i64
    }

    // ---- AF_UNIX stream pairs / pathname sockets ---------------
    fn make_pipe_queue() -> PipeQueue {
        Rc::new(RefCell::new(Pipe {
            id: PIPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            buf: VecDeque::new(),
            writers: 1,
            total_written: 0,
        }))
    }

    /// Both ends of a fresh stream pair: (a, b) where a reads what
    /// b writes and vice versa.
    fn stream_pair() -> (Fd, Fd) {
        let ab = Self::make_pipe_queue();
        let ba = Self::make_pipe_queue();
        (
            Fd::StreamPair {
                rx: Rc::clone(&ba),
                tx: Rc::clone(&ab),
                shut_read: false,
                shut_write: false,
                local: None,
                peer: None,
            },
            Fd::StreamPair {
                rx: ab,
                tx: ba,
                shut_read: false,
                shut_write: false,
                local: None,
                peer: None,
            },
        )
    }

    pub fn socketpair(&mut self, flags: i32) -> (i32, i32) {
        let (a, b) = Self::stream_pair();
        let fd_a = self.alloc_fd(a, flags) as i32;
        let fd_b = self.alloc_fd(b, flags) as i32;
        (fd_a, fd_b)
    }

    pub fn is_stream_pair(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::StreamPair { .. }))
    }

    pub fn is_unix_listener(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::UnixListener { .. }))
    }

    pub fn socket_is_unix(&self, fd: i32) -> bool {
        match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => s.domain == 1,
            Some(Fd::StreamPair { local: None, .. }) | Some(Fd::UnixListener { .. }) => true,
            _ => false,
        }
    }

    /// Registry key for a unix listener: abstract sockets live in
    /// the net namespace, pathname sockets in the mount namespace
    /// (the path itself), as on Linux.
    fn unix_key(&self, abs: &str) -> String {
        if abs.starts_with("/tmp/.abstract/") {
            format!("net{}:{abs}", self.ns.net.id)
        } else {
            abs.to_string()
        }
    }

    pub fn unix_bind(&mut self, fd: i32, guest_path: &str) -> i64 {
        let abs = self.guest_abs(-100, guest_path);
        let key = self.unix_key(&abs);
        match self.fds.get_mut(&fd) {
            Some(Fd::Socket(s)) if s.domain == 1 => {
                if s.unix_path.is_some() {
                    return EINVAL;
                }
                if self.unix_listeners.borrow().contains_key(&key) {
                    return -98; // EADDRINUSE
                }
                s.unix_path = Some(key);
                0
            }
            Some(_) => EINVAL,
            None => EBADF,
        }
    }

    pub fn unix_listen(&mut self, fd: i32) -> i64 {
        let path = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if s.domain == 1 => match &s.unix_path {
                Some(p) => p.clone(),
                None => return EINVAL,
            },
            Some(_) => return EINVAL,
            None => return EBADF,
        };
        let pending: UnixPending = Rc::new(RefCell::new(VecDeque::new()));
        self.unix_listeners
            .borrow_mut()
            .insert(path.clone(), Rc::clone(&pending));
        self.fds.insert(fd, Fd::UnixListener { path, pending });
        0
    }

    pub fn unix_connect(&mut self, fd: i32, guest_path: &str) -> i64 {
        let abs = self.guest_abs(-100, guest_path);
        let abs = self.unix_key(&abs);
        match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if s.domain == 1 => {}
            Some(_) => return EINVAL,
            None => return EBADF,
        }
        let pending = self.unix_listeners.borrow().get(&abs).cloned();
        let Some(pending) = pending else {
            return -111; // ECONNREFUSED: no listener at that path
        };
        let (client, server) = Self::stream_pair();
        // Queue the server end's queues for accept().
        if let Fd::StreamPair { rx, tx, .. } = server {
            pending.borrow_mut().push_back((rx, tx, None, None));
        }
        self.fds.insert(fd, client);
        0
    }

    pub fn unix_accept(&mut self, fd: i32, flags: i32) -> i64 {
        let pending = match self.fds.get(&fd) {
            Some(Fd::UnixListener { pending, .. }) => Rc::clone(pending),
            Some(_) => return EINVAL,
            None => return EBADF,
        };
        let next = pending.borrow_mut().pop_front();
        match next {
            Some((rx, tx, local, peer)) => self.alloc_fd(
                Fd::StreamPair {
                    rx,
                    tx,
                    shut_read: false,
                    shut_write: false,
                    local,
                    peer,
                },
                flags,
            ),
            None => -11, // EAGAIN; syscall layer blocks if needed
        }
    }

    pub fn stream_shutdown(&mut self, fd: i32, how: i32) -> i64 {
        match self.fds.get_mut(&fd) {
            Some(Fd::StreamPair {
                tx,
                shut_read,
                shut_write,
                ..
            }) => {
                if how == 0 || how == 2 {
                    *shut_read = true;
                }
                if (how == 1 || how == 2) && !*shut_write {
                    *shut_write = true;
                    let mut q = tx.borrow_mut();
                    q.writers = q.writers.saturating_sub(1);
                }
                0
            }
            Some(_) => EINVAL,
            None => EBADF,
        }
    }

    // ---- TCP/UDP bind, listen, accept --------------------------
    pub fn socket_bind(&mut self, fd: i32, addr: SocketAddr) -> i64 {
        // Isolated net namespace: only loopback/wildcard binds,
        // registered in this namespace alone.
        let isolated = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if !s.net.initial => Some((Rc::clone(&s.net), s.kind)),
            _ => None,
        };
        if let Some((net, kind)) = isolated {
            if !addr.ip().is_loopback() && !addr.ip().is_unspecified() {
                return -99; // EADDRNOTAVAIL
            }
            let mut addr = addr;
            if addr.port() == 0 {
                addr.set_port(net.alloc_port());
            }
            if kind == 2 {
                return match net.udp_bind(addr) {
                    Ok(ep) => {
                        if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                            s.bound = Some(addr);
                            s.vudp = Some(ep);
                        }
                        0
                    }
                    Err(e) => e,
                };
            }
            return match net.tcp_bind(addr) {
                Ok(ep) => {
                    if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                        s.bound = Some(addr);
                        s.vtcp = Some(ep);
                    }
                    0
                }
                Err(e) => e,
            };
        }
        let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) else {
            return EBADF;
        };
        if s.bound.is_some() || s.tcp.is_some() || s.listener.is_some() {
            return EINVAL;
        }
        if s.kind == 2 {
            match UdpSocket::bind(addr) {
                Ok(u) => {
                    let _ = u.set_nonblocking(true);
                    s.bound = u.local_addr().ok();
                    s.udp = Some(u);
                    0
                }
                Err(e) => -(e.raw_os_error().unwrap_or(98) as i64),
            }
        } else if s.kind == 1 {
            match TcpListener::bind(addr) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    s.bound = l.local_addr().ok();
                    s.listener = Some(l);
                    0
                }
                Err(e) => -(e.raw_os_error().unwrap_or(98) as i64),
            }
        } else {
            -97
        }
    }

    pub fn socket_listen(&mut self, fd: i32) -> i64 {
        let isolated = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if !s.net.initial => {
                Some((Rc::clone(&s.net), s.domain, s.vtcp.clone()))
            }
            _ => None,
        };
        if let Some((net, domain, vtcp)) = isolated {
            let ep = match vtcp {
                Some(ep) => ep,
                None => {
                    let addr: SocketAddr = if domain == 10 {
                        format!("[::]:{}", net.alloc_port()).parse().unwrap()
                    } else {
                        format!("0.0.0.0:{}", net.alloc_port()).parse().unwrap()
                    };
                    match net.tcp_bind(addr) {
                        Ok(ep) => {
                            if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                                s.bound = Some(addr);
                                s.vtcp = Some(Rc::clone(&ep));
                            }
                            ep
                        }
                        Err(e) => return e,
                    }
                }
            };
            ep.listening.set(true);
            if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                s.listening = true;
            }
            return 0;
        }
        let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) else {
            return EBADF;
        };
        if s.kind != 1 {
            return -95; // EOPNOTSUPP
        }
        if s.listener.is_none() {
            // listen() on an unbound socket assigns an ephemeral port.
            let addr: SocketAddr = if s.domain == 10 {
                "[::]:0".parse().unwrap()
            } else {
                "0.0.0.0:0".parse().unwrap()
            };
            match TcpListener::bind(addr) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    s.bound = l.local_addr().ok();
                    s.listener = Some(l);
                }
                Err(e) => return -(e.raw_os_error().unwrap_or(98) as i64),
            }
        }
        s.listening = true;
        0
    }

    pub fn socket_accept(&mut self, fd: i32, flags: i32) -> Result<(i32, Option<SocketAddr>), i64> {
        let vtcp = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => s.vtcp.clone(),
            _ => None,
        };
        if let Some(ep) = vtcp {
            if !ep.listening.get() {
                return Err(EINVAL);
            }
            let next = ep.pending.borrow_mut().pop_front();
            return match next {
                Some((rx, tx, local, peer)) => {
                    let new_fd = self.alloc_fd(
                        Fd::StreamPair {
                            rx,
                            tx,
                            shut_read: false,
                            shut_write: false,
                            local,
                            peer,
                        },
                        flags,
                    );
                    Ok((new_fd as i32, peer))
                }
                None => Err(-11),
            };
        }
        let (domain, kind) = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => (s.domain, s.kind),
            Some(_) => return Err(EINVAL),
            None => return Err(EBADF),
        };
        let listener = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => match &s.listener {
                Some(l) => l.try_clone().map_err(|_| EINVAL)?,
                None => return Err(EINVAL),
            },
            _ => return Err(EINVAL),
        };
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(true);
                let local = stream.local_addr().ok();
                let new_fd = self.alloc_fd(
                    Fd::Socket(SocketState {
                        domain,
                        kind,
                        udp: None,
                        tcp: Some(stream),
                        listener: None,
                        connected_udp: None,
                        bound: local,
                        listening: false,
                        unix_path: None,
                        net: Rc::clone(&self.ns.net),
                        vtcp: None,
                        vudp: None,
                        netlink_queue: VecDeque::new(),
                        netlink_port: 0,
                    }),
                    flags,
                );
                Ok((new_fd as i32, Some(peer)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(-11),
            Err(e) => Err(-(e.raw_os_error().unwrap_or(22) as i64)),
        }
    }


    // ---- AF_NETLINK (rtnetlink) --------------------------------
    // `ip link/addr/route` and libnl speak this. We model the
    // interfaces the namespace actually has (lo, plus eth0 in the
    // initial namespace) and honour RTM_NEWLINK lo up/down, which
    // is how a fresh net namespace gets its loopback working.
    pub fn netlink_bind(&mut self, fd: i32, port: u32) -> i64 {
        match self.fds.get_mut(&fd) {
            Some(Fd::Socket(s)) if s.domain == 16 => {
                s.netlink_port = if port == 0 {
                    self.current.ns_pid as u32
                } else {
                    port
                };
                0
            }
            Some(_) => EINVAL,
            None => EBADF,
        }
    }

    pub fn netlink_port(&self, fd: i32) -> Option<u32> {
        match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if s.domain == 16 => Some(s.netlink_port),
            _ => None,
        }
    }

    pub fn netlink_peek(&self, fd: i32) -> Option<Vec<u8>> {
        match self.fds.get(&fd) {
            Some(Fd::Socket(s)) if s.domain == 16 => {
                s.netlink_queue.front().cloned()
            }
            _ => None,
        }
    }

    fn netlink_send(&mut self, fd: i32, data: &[u8]) -> Result<usize, i64> {
        // nlmsghdr { u32 len; u16 type; u16 flags; u32 seq; u32 pid }
        if data.len() < 16 {
            return Err(EINVAL);
        }
        let msg_type = u16::from_le_bytes(data[4..6].try_into().unwrap());
        let flags = u16::from_le_bytes(data[6..8].try_into().unwrap());
        let seq = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let (net, port) = match self.fds.get(&fd) {
            Some(Fd::Socket(s)) => (
                Rc::clone(&s.net),
                // Kernel replies carry nlmsg_pid = recipient
                // portid; libmnl discards replies addressed to
                // another port (0 included) and recvmsg-loops.
                if s.netlink_port != 0 {
                    s.netlink_port
                } else {
                    self.current.ns_pid as u32
                },
            ),
            _ => return Err(EBADF),
        };
        const RTM_NEWLINK: u16 = 16;
        const RTM_GETLINK: u16 = 18;
        const RTM_NEWADDR: u16 = 20;
        const RTM_GETADDR: u16 = 22;
        const RTM_GETROUTE: u16 = 26;
        const NLM_F_ACK: u16 = 4;
        let mut replies: Vec<Vec<u8>> = Vec::new();
        let ack = |errno: i32| -> Vec<u8> {
            // NLMSG_ERROR with the original header echoed.
            let mut m = Vec::new();
            m.extend_from_slice(&((16 + 4 + 16) as u32).to_le_bytes());
            m.extend_from_slice(&2u16.to_le_bytes()); // NLMSG_ERROR
            m.extend_from_slice(&0u16.to_le_bytes());
            m.extend_from_slice(&seq.to_le_bytes());
            m.extend_from_slice(&port.to_le_bytes());
            m.extend_from_slice(&errno.to_le_bytes());
            m.extend_from_slice(&data[..16]);
            m
        };
        // Request family byte (ifinfomsg/ifaddrmsg/rtmsg first
        // byte): AF_UNSPEC dumps everything, AF_INET/AF_INET6
        // filter, AF_PACKET is how `ip link` asks.
        let family = data.get(16).copied().unwrap_or(0);
        match msg_type {
            RTM_GETLINK => {
                replies.push(self.rtm_link_msg(seq, port, 1, "lo", net.lo_up.get(), true));
                if net.initial {
                    replies.push(self.rtm_link_msg(seq, port, 2, "eth0", net.eth_up.get(), false));
                }
                replies.push(nlmsg_done(seq, port));
            }
            RTM_GETADDR => {
                if family == 0 || family == 2 {
                    if net.lo_up.get() {
                        replies.push(rtm_addr_msg(seq, port, 1, &[127, 0, 0, 1], 8));
                    }
                    if net.initial {
                        replies.push(rtm_addr_msg(seq, port, 2, &[192, 168, 0, 2], 24));
                    }
                }
                if family == 0 || family == 10 {
                    if net.lo_up.get() {
                        let mut lo6 = [0u8; 16];
                        lo6[15] = 1;
                        replies.push(rtm_addr_msg(seq, port, 1, &lo6, 128));
                    }
                }
                for (index, addr, prefix) in net.addrs.borrow().iter() {
                    let fam = if addr.len() == 16 { 10 } else { 2 };
                    if family == 0 || family == fam {
                        replies.push(rtm_addr_msg(seq, port, *index, addr, *prefix));
                    }
                }
                replies.push(nlmsg_done(seq, port));
            }
            RTM_GETROUTE => {
                if net.initial && (family == 0 || family == 2) {
                    replies.push(rtm_route_msg(seq, port));
                }
                replies.push(nlmsg_done(seq, port));
            }
            RTM_NEWLINK => {
                if data.len() < 16 + 16 {
                    return Err(EINVAL);
                }
                let index = i32::from_le_bytes(data[16 + 4..16 + 8].try_into().unwrap());
                let ifflags = u32::from_le_bytes(data[16 + 8..16 + 12].try_into().unwrap());
                let change = u32::from_le_bytes(data[16 + 12..16 + 16].try_into().unwrap());
                let known = index == 1 || (index == 2 && net.initial);
                if known && change & 0x1 != 0 {
                    if index == 1 {
                        net.lo_up.set(ifflags & 0x1 != 0);
                    } else {
                        net.eth_up.set(ifflags & 0x1 != 0);
                    }
                    if flags & NLM_F_ACK != 0 {
                        replies.push(ack(0));
                    }
                } else if flags & NLM_F_ACK != 0 {
                    replies.push(ack(if known { 0 } else { -19 })); // ENODEV
                }
            }
            RTM_NEWADDR | 21 => {
                // RTM_NEWADDR(20) / RTM_DELADDR(21): ifaddrmsg
                // {family,prefixlen,flags,scope,index} + IFA_LOCAL.
                if data.len() < 16 + 8 {
                    return Err(EINVAL);
                }
                let fam = data[16];
                let prefix = data[17];
                let index = u32::from_le_bytes(data[20..24].try_into().unwrap());
                let want = if fam == 10 { 16 } else { 4 };
                let mut addr: Option<Vec<u8>> = None;
                let mut off = 24;
                while off + 4 <= data.len() {
                    let alen = u16::from_le_bytes(data[off..off + 2].try_into().unwrap()) as usize;
                    let kind = u16::from_le_bytes(data[off + 2..off + 4].try_into().unwrap());
                    if alen < 4 || off + alen > data.len() {
                        break;
                    }
                    if kind == 2 && alen - 4 >= want {
                        addr = Some(data[off + 4..off + 4 + want].to_vec());
                    }
                    off += (alen + 3) & !3;
                }
                match addr {
                    Some(addr) => {
                        let mut addrs = net.addrs.borrow_mut();
                        addrs.retain(|(i, a, _)| !(*i == index && *a == addr));
                        if msg_type == RTM_NEWADDR {
                            addrs.push((index, addr, prefix));
                        }
                        if flags & NLM_F_ACK != 0 {
                            replies.push(ack(0));
                        }
                    }
                    None if flags & NLM_F_ACK != 0 => replies.push(ack(EINVAL as i32)),
                    None => {}
                }
            }
            _ => {
                if flags & NLM_F_ACK != 0 {
                    replies.push(ack(-95));
                }
            }
        }
        if !replies.is_empty() {
            // The kernel packs a whole dump (entries + NLMSG_DONE)
            // into as few datagrams as the receive buffer allows;
            // libmnl/ip iterate messages within one datagram and
            // stop at NLMSG_DONE. Queueing one message per
            // datagram left `ip` waiting for more after DONE in
            // some paths, so pack the dump into a single datagram.
            let packed: Vec<u8> = replies.concat();
            if let Some(Fd::Socket(s)) = self.fds.get_mut(&fd) {
                s.netlink_queue.push_back(packed);
            }
        }
        Ok(data.len())
    }

    fn rtm_link_msg(&self, seq: u32, port: u32, index: i32, name: &str, up: bool, is_lo: bool) -> Vec<u8> {
        let mut body = Vec::new();
        // ifinfomsg
        body.push(0u8); // AF_UNSPEC
        body.push(0);
        body.extend_from_slice(&(if is_lo { 772u16 } else { 1u16 }).to_le_bytes());
        body.extend_from_slice(&index.to_le_bytes());
        let ifflags: u32 = (if is_lo { 0x8 } else { 0x1002 }) | if up { 0x1 | 0x40 } else { 0 };
        body.extend_from_slice(&ifflags.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // change
        // attrs: IFLA_IFNAME(3), IFLA_MTU(4), IFLA_ADDRESS(1),
        // IFLA_OPERSTATE(16)
        let attr = |body: &mut Vec<u8>, kind: u16, val: &[u8]| {
            let len = 4 + val.len();
            body.extend_from_slice(&(len as u16).to_le_bytes());
            body.extend_from_slice(&kind.to_le_bytes());
            body.extend_from_slice(val);
            while body.len() % 4 != 0 {
                body.push(0);
            }
        };
        let mut namez = name.as_bytes().to_vec();
        namez.push(0);
        attr(&mut body, 3, &namez);
        attr(&mut body, 4, &(if is_lo { 65536u32 } else { 1500 }).to_le_bytes());
        attr(
            &mut body,
            1,
            if is_lo { &[0, 0, 0, 0, 0, 0] } else { &[2, 0, 0, 0, 0, 1] },
        );
        attr(&mut body, 16, &[if up { 6 } else { 2 }]);
        attr(&mut body, 6, b"noqueue\0"); // IFLA_QDISC
        attr(&mut body, 23, &[0u8; 192]); // IFLA_STATS64 (24 u64 counters)
        nlmsg(16, seq, port, &body) // RTM_NEWLINK
    }

    pub fn is_tty(&self, fd: i32) -> bool {
        matches!(
            self.fds.get(&fd),
            Some(
                Fd::Stdin
                    | Fd::Stdout
                    | Fd::Stderr
                    | Fd::PtyMaster { .. }
                    | Fd::PtySlave { .. }
            )
        )
    }

    /// TIOCGPTN: the pty index of a master fd.
    pub fn pty_id(&self, fd: i32) -> Option<u32> {
        match self.fds.get(&fd) {
            Some(Fd::PtyMaster { id, .. }) => Some(*id),
            _ => None,
        }
    }

    pub fn is_stdin(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin))
    }
}


fn nlmsg(msg_type: u16, seq: u32, port: u32, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::new();
    m.extend_from_slice(&((16 + body.len()) as u32).to_le_bytes());
    m.extend_from_slice(&msg_type.to_le_bytes());
    m.extend_from_slice(&2u16.to_le_bytes()); // NLM_F_MULTI
    m.extend_from_slice(&seq.to_le_bytes());
    m.extend_from_slice(&port.to_le_bytes());
    m.extend_from_slice(body);
    while m.len() % 4 != 0 {
        m.push(0);
    }
    m
}

fn nlmsg_done(seq: u32, port: u32) -> Vec<u8> {
    nlmsg(3, seq, port, &0i32.to_le_bytes()) // NLMSG_DONE
}

fn rtm_addr_msg(seq: u32, port: u32, index: u32, addr: &[u8], prefix: u8) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(if addr.len() == 16 { 10u8 } else { 2u8 });
    body.push(prefix);
    body.push(0); // flags
    body.push(0); // scope host/universe
    body.extend_from_slice(&index.to_le_bytes());
    let attr = |body: &mut Vec<u8>, kind: u16, val: &[u8]| {
        body.extend_from_slice(&((4 + val.len()) as u16).to_le_bytes());
        body.extend_from_slice(&kind.to_le_bytes());
        body.extend_from_slice(val);
        while body.len() % 4 != 0 {
            body.push(0);
        }
    };
    attr(&mut body, 1, addr); // IFA_ADDRESS
    attr(&mut body, 2, addr); // IFA_LOCAL
    nlmsg(20, seq, port, &body) // RTM_NEWADDR
}

fn rtm_route_msg(seq: u32, port: u32) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(2u8); // AF_INET
    body.push(0); // dst_len: default
    body.push(0); // src_len
    body.push(0); // tos
    body.push(254); // table main
    body.push(4); // protocol static
    body.push(0); // scope universe
    body.push(1); // type unicast
    body.extend_from_slice(&0u32.to_le_bytes()); // flags
    let attr = |body: &mut Vec<u8>, kind: u16, val: &[u8]| {
        body.extend_from_slice(&((4 + val.len()) as u16).to_le_bytes());
        body.extend_from_slice(&kind.to_le_bytes());
        body.extend_from_slice(val);
        while body.len() % 4 != 0 {
            body.push(0);
        }
    };
    attr(&mut body, 5, &[192, 168, 0, 1]); // RTA_GATEWAY
    attr(&mut body, 4, &2u32.to_le_bytes()); // RTA_OIF eth0
    nlmsg(24, seq, port, &body) // RTM_NEWROUTE
}

fn out_dirent_count(buf: &[u8]) -> usize {
    let mut n = 0;
    let mut off = 0;
    while off + 19 <= buf.len() {
        let reclen = u16::from_le_bytes([buf[off + 16], buf[off + 17]]) as usize;
        if reclen == 0 {
            break;
        }
        off += reclen;
        n += 1;
    }
    n
}

impl Drop for Vfs {
    fn drop(&mut self) {
        self.close_all_fds();
    }
}
