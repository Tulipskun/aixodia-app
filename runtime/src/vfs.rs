use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::net::{SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirEntryExt, FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use crate::tty::TtyState;

pub const ENOENT: i64 = -2;
pub const EBADF: i64 = -9;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;

static PIPE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

pub struct SocketState {
    pub domain: i32,
    pub kind: i32,
    pub udp: Option<UdpSocket>,
    pub tcp: Option<TcpStream>,
    pub listener: Option<TcpListener>,
    pub connected_udp: Option<SocketAddr>,
}

pub struct Pipe {
    pub id: u32,
    pub buf: VecDeque<u8>,
    pub writers: usize,
}

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    File(File),
    Socket(SocketState),
    /// A pipe end: both ends share one queue (Rc so fork keeps sharing).
    PipeRead(Rc<RefCell<Pipe>>),
    PipeWrite(Rc<RefCell<Pipe>>),
    /// A directory opened for reading: getdents64 walks it from `cursor`,
    /// the index of the next entry in the virtual list (".", "..", then
    /// the host entries by name) — the cookie d_off hands back is that
    /// index, so the walk needs no stored position beyond it.
    Dir {
        host: PathBuf,
        cursor: usize,
    },
}

pub struct Vfs {
    root: PathBuf,
    cwd: PathBuf,
    fds: BTreeMap<i32, Fd>,
    cloexec: BTreeSet<i32>,
    nonblock: BTreeSet<i32>,
    tmp_files: BTreeMap<i32, PathBuf>,
    next_fd: i32,
    pub tty: TtyState,
    pub pending_signals: VecDeque<i32>,
    pub stdout_buf: Vec<u8>,
    pub stderr_buf: Vec<u8>,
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
            root,
            cwd,
            fds,
            cloexec: BTreeSet::new(),
            nonblock: BTreeSet::new(),
            tmp_files: BTreeMap::new(),
            next_fd: 3,
            tty: TtyState::new(),
            pending_signals: VecDeque::new(),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
        }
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
            let cloned = match entry {
                Fd::File(f) => match f.try_clone() {
                    Ok(f2) => Fd::File(f2),
                    Err(_) => continue,
                },
                Fd::Dir { host, cursor } => Fd::Dir {
                    host: host.clone(),
                    cursor: *cursor,
                },
                Fd::Stdin => Fd::Stdin,
                Fd::Stdout => Fd::Stdout,
                Fd::Stderr => Fd::Stderr,
                Fd::Socket(_) => continue,
                Fd::PipeRead(q) => Fd::PipeRead(Rc::clone(q)),
                Fd::PipeWrite(q) => {
                    q.borrow_mut().writers += 1;
                    Fd::PipeWrite(Rc::clone(q))
                }
            };
            fds.insert(fd, cloned);
        }
        Vfs {
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            fds,
            cloexec: self.cloexec.clone(),
            nonblock: self.nonblock.clone(),
            tmp_files: self.tmp_files.clone(),
            next_fd: self.next_fd,
            tty: self.tty.clone(),
            pending_signals: VecDeque::new(),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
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
        if guest_path.starts_with('/') {
            return self.resolve(guest_path);
        }
        let mut out = match dirfd {
            -100 => self.cwd.clone(),
            fd => match self.fds.get(&fd) {
                Some(Fd::Dir { host, .. }) => host.clone(),
                _ => self.cwd.clone(),
            },
        };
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

    pub fn openat(&mut self, guest_path: &str, flags: i32) -> i64 {
        self.openat_in(-100, guest_path, flags)
    }

    pub fn openat_in(&mut self, dirfd: i32, guest_path: &str, flags: i32) -> i64 {
        if guest_path == "/proc/self/fd" {
            let fd = self.next_fd;
            self.next_fd += 1;
            self.fds.insert(
                fd,
                Fd::Dir {
                    host: PathBuf::from("/proc/self/fd"),
                    cursor: 0,
                },
            );
            return fd as i64;
        }
        if let Some(rest) = guest_path.strip_prefix("/proc/self/fd/") {
            if let Ok(ofd) = rest.parse::<i32>() {
                let nfd = self.next_free_fd();
                let r = self.dup3(ofd, nfd);
                if r >= 0 {
                    return r;
                }
                return -2;
            }
        }
        let host = self.resolve_at(dirfd, guest_path);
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
                    let fd = self.next_fd;
                    self.next_fd += 1;
                    self.fds.insert(fd, Fd::File(f));
                    self.tmp_files.insert(fd, p);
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
        let trunc = (flags & 0o1000) != 0;
        let append = (flags & 0o2000) != 0;
        let mut opts = OpenOptions::new();
        opts.read(acc == 0 || acc == 2);
        opts.write(acc == 1 || acc == 2);
        opts.create(create);
        opts.truncate(trunc);
        opts.append(append);
        match opts.open(&host) {
            Ok(f) => {
                let fd = self.next_fd;
                self.next_fd += 1;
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
            Err(_) => ENOENT,
        }
    }

    pub fn close(&mut self, fd: i32) -> i64 {
        self.cloexec.remove(&fd);
        self.nonblock.remove(&fd);
        if let Some(p) = self.tmp_files.remove(&fd) {
            let _ = std::fs::remove_file(p);
        }
        match self.fds.remove(&fd) {
            Some(Fd::PipeWrite(q)) => {
                let mut q = q.borrow_mut();
                q.writers = q.writers.saturating_sub(1);
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[pipe-close] id={} writers={}", q.id, q.writers);
                }
                0
            }
            Some(_) => 0,
            None => EBADF,
        }
    }

    pub fn read(&mut self, fd: i32, len: usize) -> Result<Vec<u8>, i64> {
        match self.fds.get_mut(&fd).ok_or(EBADF)? {
            Fd::Stdin => Ok(self.tty.read(len)),
            Fd::PipeRead(q) => {
                let mut q = q.borrow_mut();
                let n = q.buf.len().min(len);
                let out: Vec<u8> = q.buf.drain(..n).collect();
                if std::env::var_os("AIXODIA_TRACE").is_some() && !out.is_empty() && out[0].is_ascii_graphic() {
                    eprintln!("[pipe-read] fd={fd} id={} n={} head={:?}", q.id, out.len(), String::from_utf8_lossy(&out[..out.len().min(80)]));
                }
                Ok(out)
            }
            Fd::PipeWrite(_) => Err(EBADF),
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

    pub fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        match self.fds.get_mut(&fd) {
            Some(Fd::Stdout) => {
                self.stdout_buf.extend_from_slice(data);
                data.len() as i64
            }
            Some(Fd::Stderr) => {
                self.stderr_buf.extend_from_slice(data);
                data.len() as i64
            }
            Some(Fd::PipeWrite(q)) => {
                let mut q = q.borrow_mut();
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[pipe-write] fd={fd} id={} n={} buf_before={} head={:?}", q.id, data.len(), q.buf.len(), String::from_utf8_lossy(&data[data.len().saturating_sub(160)..]));
                }
                q.buf.extend(data);
                data.len() as i64
            }
            Some(Fd::PipeRead(_)) => EBADF,
            Some(Fd::Socket(_)) => EINVAL,
            Some(Fd::File(f)) => f.write(data).map(|n| n as i64).unwrap_or(EINVAL),
            _ => EBADF,
        }
    }

    pub fn lseek(&mut self, fd: i32, off: i64, whence: i32) -> i64 {
        // A directory's file position is the getdents64 cookie, so
        // SEEK_SET/SEEK_CUR rewind or advance the walk (rewinddir is a
        // SEEK_SET to 0).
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
        let Some(Fd::File(f)) = self.fds.get_mut(&fd) else {
            return EBADF;
        };
        let pos = match whence {
            0 => SeekFrom::Start(off.max(0) as u64),
            1 => SeekFrom::Current(off),
            2 => SeekFrom::End(off),
            _ => return EINVAL,
        };
        f.seek(pos).map(|n| n as i64).unwrap_or(EINVAL)
    }

    /// (mode, size, dev, ino) for fstat. dev/ino must be the host file's:
    /// the dynamic loader dedupes objects by file id, and all-zero ids make
    /// every library look like an already-loaded one.
    pub fn fstat(&self, fd: i32) -> Option<(u32, i64, u64, u64)> {
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => f.metadata().ok().map(|m| {
                (
                    if m.is_dir() { 0o040755 } else { 0o100644 },
                    m.len() as i64,
                    m.dev(),
                    m.ino(),
                )
            }),
            Some(Fd::Dir { host, .. }) => std::fs::metadata(host)
                .ok()
                .map(|m| (0o040755, m.len() as i64, m.dev(), m.ino())),
            Some(Fd::Stdin | Fd::Stdout | Fd::Stderr) => Some((0o020620, 0, 0, 0)),
            Some(Fd::PipeRead(_) | Fd::PipeWrite(_)) => Some((0o010600, 0, 0, 0)),
            Some(Fd::Socket(_)) => Some((0o140777, 0, 0, 0)),
            None => None,
        }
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
        let (host, cursor) = match self.fds.get(&fd) {
            Some(Fd::Dir { host, cursor }) => (host.clone(), *cursor),
            Some(_) => return Err(ENOTDIR),
            None => return Err(EBADF),
        };
        let meta = std::fs::metadata(&host).map_err(|_| ENOENT)?;
        let parent_ino = host
            .parent()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.ino())
            .unwrap_or_else(|| meta.ino());
        // (ino, type, name): "." and ".." first, as a real getdents64
        // stream starts, then the host entries. The host order is the
        // filesystem's; sorting by name only keeps the walk
        // deterministic between the calls of one listing — listings
        // sort for display themselves.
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
        let target = self.resolve_at(-100, guest_path);
        if target.is_dir() {
            self.cwd = target;
            0
        } else {
            ENOENT
        }
    }

    pub fn fchdir(&mut self, fd: i32) -> i64 {
        match self.fds.get(&fd) {
            Some(Fd::Dir { host, .. }) => {
                self.cwd = host.clone();
                0
            }
            Some(_) => ENOTDIR,
            None => EBADF,
        }
    }

    pub fn getcwd(&self) -> String {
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
        self.cloexec.clear();
        self.nonblock.clear();
        let fds = std::mem::take(&mut self.fds);
        for (_, entry) in fds {
            if let Fd::PipeWrite(q) = entry {
                let mut q = q.borrow_mut();
                q.writers = q.writers.saturating_sub(1);
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[pipe-exit-close] id={} writers={}", q.id, q.writers);
                }
            }
        }
    }

    pub fn ftruncate(&mut self, fd: i32, len: i64) -> i64 {
        if len < 0 {
            return EINVAL;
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
        let host = self.resolve_at(dirfd, guest_path);
        if flags & 0x200 != 0 {
            if std::fs::remove_dir(&host).is_ok() { 0 } else { -2 }
        } else if std::fs::remove_file(&host).is_ok() {
            0
        } else if std::fs::remove_dir(&host).is_ok() {
            0
        } else {
            -2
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
        if let Some(rest) = old.strip_prefix("/proc/self/fd/") {
            if let Ok(fd) = rest.parse::<i32>() {
                if let Some(src) = self.tmp_files.remove(&fd) {
                    let new_host = self.resolve_at(newdir, new);
                    let r = std::fs::rename(&src, &new_host);
                    return if r.is_ok() { 0 } else { -1 };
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
            if let Some(src) = self.tmp_files.remove(&olddir) {
                let r = std::fs::rename(&src, &new_host);
                return if r.is_ok() { 0 } else { -1 };
            }
            let old_fd = match self.fds.get(&olddir) {
                Some(Fd::File(f)) => f.as_raw_fd(),
                _ => return EBADF,
            };
            let empty = CString::new("").unwrap();
            let r = unsafe { linkat(old_fd, empty.as_ptr(), -100, c_new.as_ptr(), 0x1000) };
            return if r == 0 { 0 } else { -1 };
        }
        let old_host = self.resolve_at(olddir, old);
        let Ok(c_old) = CString::new(old_host.to_string_lossy().as_bytes()) else { return EINVAL };
        let r = unsafe { linkat(-100, c_old.as_ptr(), -100, c_new.as_ptr(), flags & !0x1000) };
        if r == 0 { 0 } else { -2 }
    }

    pub fn renameat(&mut self, olddir: i32, old: &str, newdir: i32, new: &str) -> i64 {
        let oh = self.resolve_at(olddir, old);
        let nh = self.resolve_at(newdir, new);
        if std::fs::rename(&oh, &nh).is_ok() { 0 } else { -2 }
    }

    pub fn open_socket(&mut self, domain: i32, kind: i32) -> i64 {
        let udp = if kind == 2 && (domain == 2 || domain == 10) {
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
        if kind == 2 && udp.is_none() {
            return -97; // EAFNOSUPPORT
        }
        let fd = self.next_fd;
        self.next_fd += 1;
        self.fds.insert(
            fd,
            Fd::Socket(SocketState {
                domain,
                kind,
                udp,
                tcp: None,
                listener: None,
                connected_udp: None,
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

    pub fn has_fd(&self, fd: i32) -> bool {
        self.fds.contains_key(&fd)
    }

    /// Read readiness for poll/select: None = bad fd, Some(false) = would block.
    pub fn fd_readable(&self, fd: i32) -> Option<bool> {
        match self.fds.get(&fd) {
            Some(Fd::Stdin) => Some(
                self.tty.readable_len() > 0 || self.tty.stdin_eof_pending(),
            ),
            Some(Fd::PipeRead(q)) => {
                let q = q.borrow();
                Some(!q.buf.is_empty() || q.writers == 0)
            }
            Some(Fd::File(_)) | Some(Fd::Dir { .. }) => Some(true),
            Some(Fd::Stdout) | Some(Fd::Stderr) | Some(Fd::PipeWrite(_)) => Some(false),
            Some(Fd::Socket(sock)) => {
                if sock.kind == 2 {
                    if let Some(u) = &sock.udp {
                        let mut b = [0u8; 1];
                        return Some(!matches!(u.peek_from(&mut b), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock));
                    }
                } else if let Some(t) = &sock.tcp {
                    let mut b = [0u8; 1];
                    return Some(!matches!(t.peek(&mut b), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock));
                }
                Some(true)
            }
            None => None,
        }
    }

    pub fn fd_writable(&self, fd: i32) -> Option<bool> {
        match self.fds.get(&fd) {
            Some(Fd::Stdout) | Some(Fd::Stderr) | Some(Fd::PipeWrite(_)) => Some(true),
            Some(Fd::File(_)) => Some(true),
            Some(Fd::Stdin) | Some(Fd::PipeRead(_)) | Some(Fd::Dir { .. }) => Some(false),
            Some(Fd::Socket(_)) => Some(true),
            None => None,
        }
    }

    pub fn fd_hangup(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::PipeRead(q)) if q.borrow().writers == 0 && q.borrow().buf.is_empty())
    }

    pub fn pipe_writers(&self, fd: i32) -> usize {
        match self.fds.get(&fd) {
            Some(Fd::PipeRead(q)) => q.borrow().writers,
            _ => 0,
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
        match self.fds.get(&fd) {
            Some(Fd::PipeRead(q)) => {
                let q = q.borrow();
                q.buf.is_empty() && q.writers > 0
            }
            _ => false,
        }
    }

    pub fn next_free_fd(&self) -> i32 {
        let mut fd = 3;
        while self.fds.contains_key(&fd) {
            fd += 1;
        }
        fd
    }

    /// pipe2(2): returns the two new fds (read, write).
    pub fn pipe(&mut self) -> (i32, i32) {
        let id = PIPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[pipe] id={id} rd={} wr={}", self.next_fd, self.next_fd + 1);
        }
        let q = Rc::new(RefCell::new(Pipe {
            id,
            buf: VecDeque::new(),
            writers: 1,
        }));
        let rd = self.next_fd;
        let wr = rd + 1;
        self.next_fd += 2;
        self.fds.insert(rd, Fd::PipeRead(Rc::clone(&q)));
        self.fds.insert(wr, Fd::PipeWrite(q));
        (rd, wr)
    }

    /// dup3(2): copy oldfd onto newfd (pipes keep sharing the queue).
    pub fn dup3(&mut self, oldfd: i32, newfd: i32) -> i64 {
        let entry = match self.fds.get(&oldfd) {
            Some(Fd::File(f)) => match f.try_clone() {
                Ok(f2) => Fd::File(f2),
                Err(_) => return EINVAL,
            },
            Some(Fd::Dir { host, cursor }) => Fd::Dir {
                host: host.clone(),
                cursor: *cursor,
            },
            Some(Fd::Stdin) => Fd::Stdin,
            Some(Fd::Stdout) => Fd::Stdout,
            Some(Fd::Stderr) => Fd::Stderr,
            Some(Fd::PipeRead(q)) => Fd::PipeRead(Rc::clone(q)),
            Some(Fd::PipeWrite(q)) => {
                q.borrow_mut().writers += 1;
                Fd::PipeWrite(Rc::clone(q))
            }
            Some(Fd::Socket(_)) => return EINVAL,
            None => return EBADF,
        };
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[dup3] old={oldfd} new={newfd}");
        }
        self.cloexec.remove(&newfd);
        self.nonblock.remove(&newfd);
        self.fds.insert(newfd, entry);
        if newfd >= self.next_fd {
            self.next_fd = newfd + 1;
        }
        newfd as i64
    }

    pub fn is_tty(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin | Fd::Stdout | Fd::Stderr))
    }

    pub fn is_stdin(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin))
    }
}

impl Drop for Vfs {
    fn drop(&mut self) {
        self.close_all_fds();
    }
}
