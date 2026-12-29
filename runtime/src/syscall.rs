use std::collections::BTreeMap;

use crate::cpu::Cpu;
use crate::memory::{GuestMemory, Prot};
use crate::tty::SIGWINCH;
use crate::vfs::{Vfs, EBADF, EINVAL, ENOENT};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

// Linux aarch64 syscall numbers
pub const SYS_GETCWD: u64 = 17;
pub const SYS_FCNTL: u64 = 25;
pub const SYS_FACCESSAT: u64 = 48;
pub const SYS_CHDIR: u64 = 49;
pub const SYS_FCHDIR: u64 = 50;
pub const SYS_READLINKAT: u64 = 78;
pub const SYS_NEWFSTATAT: u64 = 79;
pub const SYS_FSTAT: u64 = 80;
pub const SYS_FUTEX: u64 = 98;
pub const SYS_CLOCK_GETTIME: u64 = 113;
pub const SYS_RT_SIGACTION: u64 = 134;
pub const SYS_RT_SIGPROCMASK: u64 = 135;
pub const SYS_PRLIMIT64: u64 = 261;
pub const SYS_GETRLIMIT: u64 = 163;
pub const SYS_SETRLIMIT: u64 = 164;
pub const SYS_RSEQ: u64 = 293;
pub const SYS_IOCTL: u64 = 29;
pub const SYS_DUP: u64 = 23;
pub const SYS_DUP3: u64 = 24;
pub const SYS_PIPE2: u64 = 59;
pub const SYS_MKDIRAT: u64 = 34;
pub const SYS_UNLINKAT: u64 = 35;
pub const SYS_LINKAT: u64 = 37;
pub const SYS_RENAMEAT: u64 = 38;
pub const SYS_RENAMEAT2: u64 = 276;
pub const SYS_FTRUNCATE: u64 = 46;
pub const SYS_TRUNCATE: u64 = 45;
pub const SYS_FCHMOD: u64 = 52;
pub const SYS_FCHMODAT: u64 = 53;
pub const SYS_FCHOWNAT: u64 = 54;
pub const SYS_FCHOWN: u64 = 55;
pub const SYS_PSELECT6: u64 = 72;
pub const SYS_PPOLL: u64 = 73;
pub const SYS_OPENAT: u64 = 56;
pub const SYS_CLOSE: u64 = 57;
pub const SYS_LSEEK: u64 = 62;
pub const SYS_GETDENTS64: u64 = 61;
pub const SYS_SOCKET: u64 = 198;
pub const SYS_SOCKETPAIR: u64 = 199;
pub const SYS_BIND: u64 = 200;
pub const SYS_LISTEN: u64 = 201;
pub const SYS_ACCEPT: u64 = 202;
pub const SYS_CONNECT: u64 = 203;
pub const SYS_GETSOCKNAME: u64 = 204;
pub const SYS_GETPEERNAME: u64 = 205;
pub const SYS_SENDTO: u64 = 206;
pub const SYS_RECVFROM: u64 = 207;
pub const SYS_SETSOCKOPT: u64 = 208;
pub const SYS_GETSOCKOPT: u64 = 209;
pub const SYS_SHUTDOWN: u64 = 210;
pub const SYS_SENDMSG: u64 = 211;
pub const SYS_RECVMSG: u64 = 212;
pub const SYS_ACCEPT4: u64 = 242;
pub const SYS_RECVMMSG: u64 = 243;
pub const SYS_SENDMMSG: u64 = 269;
pub const SYS_READ: u64 = 63;
pub const SYS_WRITE: u64 = 64;
pub const SYS_WRITEV: u64 = 66;
pub const SYS_EXIT: u64 = 93;
pub const SYS_EXIT_GROUP: u64 = 94;
pub const SYS_SET_TID_ADDRESS: u64 = 96;
pub const SYS_KILL: u64 = 129;
pub const SYS_SETPGID: u64 = 154;
pub const SYS_GETPGID: u64 = 155;
pub const SYS_UNAME: u64 = 160;
pub const SYS_GETPID: u64 = 172;
pub const SYS_GETUID: u64 = 174;
pub const SYS_SETUID: u64 = 146;
pub const SYS_SETGID: u64 = 144;
// 147 is setresuid on aarch64 (seteuid is a glibc wrapper).
pub const SYS_SETREUID: u64 = 145;
pub const SYS_SETREGID: u64 = 143;
pub const SYS_GETRESUID: u64 = 148;
pub const SYS_GETRESGID: u64 = 150;
pub const SYS_SETFSGID: u64 = 152;
pub const SYS_SETFSUID: u64 = 151;
pub const SYS_GETGROUPS: u64 = 158;
pub const SYS_SETGROUPS: u64 = 159;
pub const SYS_UMASK: u64 = 166;
pub const SYS_GETEUID: u64 = 175;
pub const SYS_GETGID: u64 = 176;
pub const SYS_GETEGID: u64 = 177;
pub const SYS_GETTID: u64 = 178;
pub const SYS_BRK: u64 = 214;
pub const SYS_MUNMAP: u64 = 215;
pub const SYS_MMAP: u64 = 222;
pub const SYS_MINCORE: u64 = 232;
pub const SYS_MADVISE: u64 = 233;
pub const SYS_MPROTECT: u64 = 226;
pub const SYS_GETRANDOM: u64 = 278;
pub const SYS_STATX: u64 = 291;
pub const SYS_FACCESSAT2: u64 = 439;

fn rlimits(resource: i32) -> [u8; 16] {
    // struct rlimit { rlim_cur: u64, rlim_max: u64 }
    let (cur, max): (u64, u64) = match resource {
        7 => (1024, 4096),          // RLIMIT_NOFILE
        3 => (8 << 20, 8 << 20),    // RLIMIT_STACK
        0 => (u64::MAX, u64::MAX),  // RLIMIT_CPU
        8 => (1024, 4096),          // RLIMIT_AS
        _ => (u64::MAX, u64::MAX),
    };
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&cur.to_le_bytes());
    b[8..16].copy_from_slice(&max.to_le_bytes());
    b
}

const ENOSYS: i64 = -38;
const EPERM: i64 = -1;
const EFAULT: i64 = -14;
const ENOTTY: i64 = -25;

/// Returned by a syscall that must wait for data or a child: the process
/// loop rewinds pc and lets the scheduler run someone else.
pub const WOULD_BLOCK: i64 = i64::MIN + 2;

pub enum SysOutcome {
    Continue(i64),
    Exit(i32),
    /// seccomp KILL: terminate as if by this signal (SIGSYS).
    Kill(i32),
    /// seccomp TRAP: queue SIGSYS, syscall does not run, x0 is
    /// left for the handler/sigreturn path (-ENOSYS convention
    /// is applied by the caller when no handler runs).
    Trap,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SigAction {
    pub handler: u64, // 0 = SIG_DFL, 1 = SIG_IGN, else guest address
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

#[derive(Debug)]
pub struct SigState {
    pub handlers: BTreeMap<i32, SigAction>,
    pub blocked: u64,
    /// Credentials as kuid/kgid (initial user namespace ids);
    /// getuid() maps them through the process's user namespace.
    pub uid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub gid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    pub groups: Vec<u32>,
    pub cap_eff: u64,
    pub cap_prm: u64,
    pub cap_inh: u64,
    pub cap_bnd: u64,
    pub cap_amb: u64,
    pub no_new_privs: bool,
    pub dumpable: bool,
    pub pdeathsig: i32,
    pub keep_caps: bool,
    pub securebits: u64,
    pub comm_name: String,
    /// In-flight ppoll/pselect finite timeout: (call key, deadline).
    /// The process loop rewinds and retries a WOULD_BLOCK poll, so
    /// the deadline must survive across retries or a finite timeout
    /// would never expire and the guest would hang forever.
    pub poll_wait: Option<(u64, std::time::Instant)>,
    /// Blocked mask saved while a ppoll/pselect sigmask is
    /// installed for the duration of the wait, restored on return.
    pub poll_saved_mask: Option<u64>,
    /// A handler ran during the poll wait: return -EINTR.
    pub poll_interrupted: bool,
    /// sigaltstack: (base, size) of this thread's alternate
    /// signal stack, and whether a handler is running on it.
    /// Go installs every handler with SA_ONSTACK and a per-thread
    /// gsignal stack; delivering SIGURG on the goroutine stack
    /// instead left its preemption handler unable to return and
    /// the main goroutine parked forever.
    pub altstack: Option<(u64, u64)>,
    pub on_altstack: bool,
    /// In-flight futex WAIT deadline: (addr, expected, deadline).
    /// Retries re-enter dispatch with the same args, so the
    /// deadline must persist or a timed wait never expires.
    /// Go's note sleep parks threads in timed futex waits; with
    /// the timeout ignored every thread stayed blocked and
    /// `go build` deadlocked at ~3% CPU.
    pub futex_wait: Option<(u64, u32, u64, std::time::Instant)>,
    /// seccomp mode: 0 none, 1 strict, 2 filter (as /proc status).
    pub seccomp_mode: u8,
    /// Installed filters, most restrictive action wins. Inherited
    /// across fork/clone and preserved across exec, as on Linux.
    pub seccomp_filters: Vec<crate::seccomp::Filter>,
    /// SysV shm attachments: (guest addr, len, shmid).
    pub shm_attachments: Vec<(u64, u64, i32)>,
}

impl Default for SigState {
    fn default() -> Self {
        Self {
            handlers: BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            suid: 0,
            fsuid: 0,
            gid: 0,
            egid: 0,
            sgid: 0,
            fsgid: 0,
            groups: Vec::new(),
            cap_eff: crate::namespace::CAP_FULL,
            cap_prm: crate::namespace::CAP_FULL,
            cap_inh: 0,
            cap_bnd: crate::namespace::CAP_FULL,
            cap_amb: 0,
            no_new_privs: false,
            dumpable: true,
            pdeathsig: 0,
            keep_caps: false,
            securebits: 0,
            comm_name: String::new(),
            poll_wait: None,
            poll_saved_mask: None,
            poll_interrupted: false,
            altstack: None,
            on_altstack: false,
            futex_wait: None,
            seccomp_mode: 0,
            seccomp_filters: Vec::new(),
            shm_attachments: Vec::new(),
        }
    }
}

impl SigState {
    /// Credentials/handlers a fork/clone child inherits.
    pub fn fork_clone(&self) -> SigState {
        SigState {
            handlers: self.handlers.clone(),
            blocked: self.blocked,
            uid: self.uid,
            euid: self.euid,
            suid: self.suid,
            fsuid: self.fsuid,
            gid: self.gid,
            egid: self.egid,
            sgid: self.sgid,
            fsgid: self.fsgid,
            groups: self.groups.clone(),
            cap_eff: self.cap_eff,
            cap_prm: self.cap_prm,
            cap_inh: self.cap_inh,
            cap_bnd: self.cap_bnd,
            cap_amb: self.cap_amb,
            no_new_privs: self.no_new_privs,
            dumpable: self.dumpable,
            pdeathsig: 0,
            keep_caps: self.keep_caps,
            securebits: self.securebits,
            comm_name: self.comm_name.clone(),
            poll_wait: None,
            poll_saved_mask: None,
            poll_interrupted: false,
            altstack: self.altstack,
            on_altstack: false,
            futex_wait: None,
            seccomp_mode: self.seccomp_mode,
            seccomp_filters: self.seccomp_filters.clone(),
            shm_attachments: self.shm_attachments.clone(),
        }
    }
    pub fn has_cap(&self, cap: u32) -> bool {
        self.cap_eff & (1u64 << cap) != 0
    }
    /// Entering a new user namespace (unshare/clone/setns) grants
    /// the full capability set inside it; ambient is cleared.
    /// setuid away from namespace-root drops permitted/effective
    /// capabilities unless PR_SET_KEEPCAPS is set.
    pub fn caps_after_setuid(&mut self, inside_euid: u32) {
        if inside_euid != 0 && !self.keep_caps {
            self.cap_eff = 0;
            self.cap_prm = 0;
            self.cap_amb = 0;
        }
    }
    pub fn enter_user_ns(&mut self) {
        self.cap_eff = crate::namespace::CAP_FULL;
        self.cap_prm = crate::namespace::CAP_FULL;
        self.cap_amb = 0;
    }
    /// Decide a not-ready poll: block, or return 0 on timeout expiry.
    pub fn poll_block(&mut self, key: u64, timeout: Option<std::time::Duration>) -> i64 {
        match timeout {
            None => {
                // Record the in-flight wait anyway so a handler
                // delivered during it can turn the retry into
                // -EINTR instead of re-blocking forever.
                if !matches!(self.poll_wait, Some((k, _)) if k == key) {
                    self.poll_wait = Some((
                        key,
                        std::time::Instant::now()
                            + std::time::Duration::from_secs(86_400),
                    ));
                }
                WOULD_BLOCK
            }
            Some(d) if d.is_zero() => {
                self.poll_wait = None;
                0
            }
            Some(d) => match self.poll_wait {
                Some((k, deadline)) if k == key => {
                    if std::time::Instant::now() >= deadline {
                        self.poll_wait = None;
                        0
                    } else {
                        WOULD_BLOCK
                    }
                }
                _ => {
                    self.poll_wait = Some((key, std::time::Instant::now() + d));
                    WOULD_BLOCK
                }
            },
        }
    }

    /// Install a ppoll/pselect sigmask for the wait's duration,
    /// saving the caller's mask once (retries see it already saved).
    pub fn poll_install_mask(&mut self, mask: Option<u64>) {
        if let Some(mask) = mask {
            if self.poll_saved_mask.is_none() {
                self.poll_saved_mask = Some(self.blocked);
                self.blocked = mask;
            }
        }
    }

    /// Finish a poll wait: restore the saved mask, clear state.
    /// Returns Some(-EINTR) if a handler ran during the wait.
    pub fn poll_finish(&mut self) -> Option<i64> {
        self.poll_wait = None;
        if let Some(saved) = self.poll_saved_mask.take() {
            self.blocked = saved;
        }
        if self.poll_interrupted {
            self.poll_interrupted = false;
            Some(-4)
        } else {
            None
        }
    }
}

impl SigState {
    pub fn handler_of(&self, sig: i32) -> u64 {
        self.handlers.get(&sig).map(|a| a.handler).unwrap_or(0)
    }
    pub fn is_blocked(&self, sig: i32) -> bool {
        sig >= 1 && sig <= 64 && (self.blocked >> (sig - 1)) & 1 == 1
    }
    /// Kernel sigaction is preserved across exec only for SIG_IGN.
    pub fn on_exec(&mut self) {
        self.handlers.retain(|_, a| a.handler == 1);
        self.altstack = None;
        self.on_altstack = false;
        self.futex_wait = None;
    }
}

// aarch64 asm-generic ioctl requests
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541B;
const TIOCGPGRP: u64 = 0x540F;
const TIOCSPGRP: u64 = 0x5410;

fn write_uts_field(mem: &mut GuestMemory, base: u64, off: u64, s: &str) {
    let mut field = [0u8; 65];
    let b = s.as_bytes();
    let n = b.len().min(64);
    field[..n].copy_from_slice(&b[..n]);
    let _ = mem.write_bytes(base + off, &field);
}

fn read_sockaddr(mem: &GuestMemory, ptr: u64, len: u64) -> Option<SocketAddr> {
    if ptr == 0 || len < 2 {
        return None;
    }
    let fam = mem.read_u16(ptr).ok()?;
    if fam == 2 && len >= 8 {
        let b = mem.read_bytes(ptr + 2, 6).ok()?;
        let port = u16::from_be_bytes([b[0], b[1]]);
        let ip = Ipv4Addr::new(b[2], b[3], b[4], b[5]);
        Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
    } else if fam == 10 && len >= 24 {
        let b = mem.read_bytes(ptr + 2, 22).ok()?;
        let port = u16::from_be_bytes([b[0], b[1]]);
        let mut oct = [0u8; 16];
        oct.copy_from_slice(&b[6..22]);
        Some(SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::from(oct),
            port,
            0,
            0,
        )))
    } else {
        None
    }
}

fn read_unix_path(mem: &GuestMemory, ptr: u64, len: u64) -> Option<String> {
    if ptr == 0 || len < 3 {
        return None;
    }
    let fam = mem.read_u16(ptr).ok()?;
    if fam != 1 {
        return None;
    }
    // sockaddr_un: family u16, then sun_path[108]. Abstract
    // sockets start with a NUL byte; map them under /tmp/.abstract
    // so the pathname registry can hold them too.
    let raw = mem.read_bytes(ptr + 2, (len - 2).min(108) as usize).ok()?;
    if raw.first() == Some(&0) {
        let name: Vec<u8> = raw[1..].iter().copied().take_while(|&b| b != 0).collect();
        return Some(format!("/tmp/.abstract/{}", String::from_utf8_lossy(&name)));
    }
    let name: Vec<u8> = raw.iter().copied().take_while(|&b| b != 0).collect();
    if name.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&name).into_owned())
    }
}

/// sockaddr_nl for a kernel netlink reply: family AF_NETLINK,
/// port 0 (the kernel). libmnl checks the sender port; leaving
/// msg_name untouched made `ip` discard dump replies and loop.
fn write_sockaddr_nl(mem: &mut GuestMemory, ptr: u64, len_ptr: u64) {
    if ptr == 0 {
        return;
    }
    let mut buf = [0u8; 12];
    buf[0..2].copy_from_slice(&16u16.to_le_bytes());
    let _ = mem.write_bytes(ptr, &buf);
    if len_ptr != 0 {
        let _ = mem.write_u32(len_ptr, 12);
    }
}

fn write_sockaddr(mem: &mut GuestMemory, ptr: u64, len_ptr: u64, addr: SocketAddr, cap: u64) -> i64 {
    let (bytes, plen): (Vec<u8>, u64) = match addr {
        SocketAddr::V4(v4) => {
            let mut v = vec![0u8; 16];
            v[0..2].copy_from_slice(&2u16.to_le_bytes());
            v[2..4].copy_from_slice(&v4.port().to_be_bytes());
            v[4..8].copy_from_slice(&v4.ip().octets());
            (v, 16)
        }
        SocketAddr::V6(v6) => {
            let mut v = vec![0u8; 28];
            v[0..2].copy_from_slice(&10u16.to_le_bytes());
            v[2..4].copy_from_slice(&v6.port().to_be_bytes());
            v[8..24].copy_from_slice(&v6.ip().octets());
            (v, 28)
        }
    };
    let n = cap.min(plen) as usize;
    let _ = mem.write_bytes(ptr, &bytes[..n]);
    if len_ptr != 0 {
        let _ = mem.write_u32(len_ptr, plen as u32);
    }
    0
}

/// Host clock reading as a Duration since that clock's epoch,
/// for converting guest absolute deadlines (futex WAIT_BITSET,
/// clock_nanosleep TIMER_ABSTIME) into relative waits. Guest
/// clock_gettime reads the same host clocks, so deadlines the
/// guest computed from its own readings line up.
pub fn host_clock_duration(clockid: i32) -> std::time::Duration {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clockid: i32, tp: *mut Timespec) -> i32;
    }
    let mut ts = Timespec { sec: 0, nsec: 0 };
    if unsafe { clock_gettime(clockid, &mut ts) } != 0 || ts.sec < 0 {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::new(ts.sec as u64, ts.nsec.clamp(0, 999_999_999) as u32)
}

/// `pid`/`tid` are the caller's ids in its own pid namespace.

/// Install strict mode (mode=1) or a BPF filter (mode=2, prog
/// points at struct sock_fprog { u16 len; pad; filter* }).
/// Filter install requires no_new_privs or CAP_SYS_ADMIN, as on
/// Linux. TSYNC is accepted: threads here are separate Procs that
/// inherit filters at clone; already-running siblings are not
/// retro-fitted (documented subset).
fn install_seccomp(
    mem: &GuestMemory,
    sigs: &mut SigState,
    mode: u64,
    flags: u64,
    prog: u64,
) -> i64 {
    use crate::seccomp::*;
    if flags & !(SECCOMP_FILTER_FLAG_TSYNC
        | SECCOMP_FILTER_FLAG_LOG
        | SECCOMP_FILTER_FLAG_SPEC_ALLOW
        | SECCOMP_FILTER_FLAG_TSYNC_ESRCH)
        != 0
    {
        // NEW_LISTENER / WAIT_KILLABLE_RECV need a supervisor fd.
        return ENOSYS;
    }
    match mode {
        1 => {
            if sigs.seccomp_mode == 2 {
                return EINVAL; // cannot go filter -> strict
            }
            sigs.seccomp_mode = 1;
            0
        }
        2 => {
            if sigs.seccomp_mode == 1 {
                return EINVAL;
            }
            if !sigs.no_new_privs && !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                return EPERM;
            }
            if prog == 0 {
                return EFAULT;
            }
            let len = match mem.read_u16(prog) {
                Ok(l) => l as usize,
                Err(_) => return EFAULT,
            };
            let filter_ptr = match mem.read_u64(prog + 8) {
                Ok(p) => p,
                Err(_) => return EFAULT,
            };
            if len == 0 || len > 4096 || filter_ptr == 0 {
                return EINVAL;
            }
            let mut insns = Vec::with_capacity(len);
            for i in 0..len {
                let at = filter_ptr + (i as u64) * 8;
                let Ok(b) = mem.read_bytes(at, 8) else {
                    return EFAULT;
                };
                insns.push(BpfInsn {
                    code: u16::from_le_bytes(b[0..2].try_into().unwrap()),
                    jt: b[2],
                    jf: b[3],
                    k: u32::from_le_bytes(b[4..8].try_into().unwrap()),
                });
            }
            if let Err(e) = validate_filter(&insns) {
                return e;
            }
            sigs.seccomp_filters.push(std::rc::Rc::new(insns));
            sigs.seccomp_mode = 2;
            0
        }
        _ => EINVAL,
    }
}

pub fn dispatch(
    cpu: &Cpu,
    mem: &mut GuestMemory,
    vfs: &mut Vfs,
    sigs: &mut SigState,
    pid: i32,
    tid: i32,
) -> SysOutcome {
    // Directory-listing cache invalidation: any guest mutation
    // that can change a directory's entries drops the cached
    // listings (validated by mtime as a second line of defence
    // for changes from other processes/host).
    let nr0 = cpu.rx(8);
    // seccomp applies to every syscall, including seccomp/prctl
    // themselves once a filter is installed.
    if sigs.seccomp_mode != 0 {
        let action = if sigs.seccomp_mode == 1 {
            crate::seccomp::strict_action(nr0)
        } else {
            crate::seccomp::evaluate(
                &sigs.seccomp_filters,
                nr0,
                cpu.pc,
                [cpu.rx(0), cpu.rx(1), cpu.rx(2), cpu.rx(3), cpu.rx(4), cpu.rx(5)],
            )
        };
        use crate::seccomp::SeccompAction;
        match action {
            SeccompAction::Allow => {}
            SeccompAction::Errno(e) => return SysOutcome::Continue(-(e as i64)),
            SeccompAction::Trap => return SysOutcome::Trap,
            SeccompAction::KillThread | SeccompAction::KillProcess => {
                return SysOutcome::Kill(31) // SIGSYS
            }
        }
    }
    let mutates_dir = matches!(nr0, 33 | 34 | 35 | 36 | 37 | 38 | 39 | 40 | 51 | 155 | 268 | 276)
        || (nr0 == SYS_OPENAT && cpu.rx(2) & (0o100 | 0o1000) != 0);
    // Per-syscall wall-time accounting lives in runtime.rs
    // (SYSCALL_PROFILE, printed by aixodia-run under
    // AIXODIA_PROFILE); this wrapper only invalidates the
    // directory-listing cache after mutating calls.
    // SysV shm visibility at syscall boundaries (see
    // GuestMemory::sync_shared).
    if !sigs.shm_attachments.is_empty() {
        mem.sync_shared();
    }
    // cgroup memory.max: approximate enforcement at mmap/brk
    // against total mapped guest bytes.
    if matches!(nr0, 222 | 214) {
        if let Some(max) = vfs.ns.cgroup.limits.borrow().memory_max {
            let want = if nr0 == 222 { cpu.rx(1) } else { 0 };
            if mem.total_mapped().saturating_add(want) > max {
                return SysOutcome::Continue(-12); // ENOMEM
            }
        }
    }
    let out = dispatch_inner(cpu, mem, vfs, sigs, pid, tid);
    if !sigs.shm_attachments.is_empty() {
        mem.sync_shared();
    }
    if mutates_dir {
        vfs.clear_dir_cache();
    }
    out
}

fn dispatch_inner(
    cpu: &Cpu,
    mem: &mut GuestMemory,
    vfs: &mut Vfs,
    sigs: &mut SigState,
    pid: i32,
    tid: i32,
) -> SysOutcome {
    let nr = cpu.rx(8);
    let a0 = cpu.rx(0);
    let a1 = cpu.rx(1);
    let a2 = cpu.rx(2);
    let a3 = cpu.rx(3);
    let a4 = cpu.rx(4);
    let a5 = cpu.rx(5);

    let ret = match nr {
        SYS_EXIT | SYS_EXIT_GROUP => return SysOutcome::Exit(a0 as i32),
        SYS_GETDENTS64 => match vfs.getdents(a0 as i32, a2 as usize) {
            Ok(data) => match mem.write_bytes(a1, &data) {
                Ok(()) => data.len() as i64,
                Err(_) => EFAULT,
            },
            Err(e) => e,
        },
        SYS_READ if vfs.is_socket(a0 as i32) => {
            let fd = a0 as i32;
            match vfs.socket_recv(fd, a2 as usize, false) {
                Ok((data, _)) => match mem.write_bytes(a1, &data) {
                    Ok(()) => data.len() as i64,
                    Err(_) => EFAULT,
                },
                Err(-11) => {
                    if vfs.is_nonblock(fd) { -11 } else { WOULD_BLOCK }
                }
                Err(e) => e,
            }
        }
        SYS_READ => match vfs.read(a0 as i32, a2 as usize) {
            Ok(data) => {
                if std::env::var_os("AIXODIA_TRACE").is_some() && a0 as i32 >= 3 && !data.is_empty() {
                    eprintln!("[read fd={}] {:?}", a0 as i32, String::from_utf8_lossy(&data[..data.len().min(160)]));
                }
                match mem.write_bytes(a1, &data) {
                Ok(()) => data.len() as i64,
                Err(_) => EFAULT,
                }
            }
            Err(-11) if !vfs.is_nonblock(a0 as i32) => WOULD_BLOCK,
            Err(e) => e,
        },
        SYS_WRITE if vfs.is_socket(a0 as i32) => {
            let fd = a0 as i32;
            match mem.read_bytes(a1, a2 as usize) {
                Ok(data) => match vfs.socket_send(fd, &data, None) {
                    Ok(n) => n as i64,
                    Err(-11) => {
                        if vfs.is_nonblock(fd) { -11 } else { WOULD_BLOCK }
                    }
                    Err(e) => e,
                },
                Err(_) => EFAULT,
            }
        }
        SYS_WRITE => match mem.read_bytes(a1, a2 as usize) {
            Ok(data) => {
                let w = vfs.write(a0 as i32, &data);
                if w == -11 && !vfs.is_nonblock(a0 as i32) {
                    WOULD_BLOCK
                } else {
                    w
                }
            }
            Err(_) => EFAULT,
        },
        SYS_WRITEV => {
            let mut total = 0i64;
            for i in 0..a2 {
                let iov = a1 + i * 16;
                let (Ok(base), Ok(len)) = (mem.read_u64(iov), mem.read_u64(iov + 8)) else {
                    return SysOutcome::Continue(EFAULT);
                };
                match mem.read_bytes(base, len as usize) {
                    Ok(data) => {
                        let w = vfs.write(a0 as i32, &data);
                        if w < 0 {
                            // Partial writev reports the bytes
                            // already written, not the error.
                            if total > 0 {
                                break;
                            }
                            return SysOutcome::Continue(if w == -11 && !vfs.is_nonblock(a0 as i32) {
                                WOULD_BLOCK
                            } else {
                                w
                            });
                        }
                        total += w;
                        if (w as u64) < len {
                            break;
                        }
                    }
                    Err(_) => return SysOutcome::Continue(EFAULT),
                }
            }
            total
        }
        // mknodat / symlinkat / utimensat: dpkg and tar stamp and
        // link every file they unpack; ENOSYS failed the unpack.
        33 => match mem.read_cstring(a1, 4096) {
            Ok(b) => vfs.mknodat(a0 as i32, &String::from_utf8_lossy(&b), a2 as u32),
            Err(_) => EFAULT,
        },
        36 => match (mem.read_cstring(a0, 4096), mem.read_cstring(a2, 4096)) {
            (Ok(t), Ok(l)) => vfs.symlinkat(
                &String::from_utf8_lossy(&t),
                a1 as i32,
                &String::from_utf8_lossy(&l),
            ),
            _ => EFAULT,
        },
        88 => {
            let path = if a1 == 0 {
                None
            } else {
                match mem.read_cstring(a1, 4096) {
                    Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                    Err(_) => return SysOutcome::Continue(EFAULT),
                }
            };
            let times = if a2 == 0 {
                None
            } else {
                let rd = |off: u64| mem.read_u64(a2 + off).unwrap_or(0) as i64;
                Some([(rd(0), rd(8)), (rd(16), rd(24))])
            };
            vfs.utimensat(a0 as i32, path.as_deref(), times, a3 as i32)
        }
        // readv / pread64 / pwrite64 / sendfile
        65 => {
            let mut total = 0i64;
            for i in 0..a2 {
                let iov = a1 + i * 16;
                let (Ok(base), Ok(len)) = (mem.read_u64(iov), mem.read_u64(iov + 8)) else {
                    return SysOutcome::Continue(EFAULT);
                };
                if len == 0 {
                    continue;
                }
                match vfs.read(a0 as i32, len as usize) {
                    Ok(data) => {
                        if mem.write_bytes(base, &data).is_err() {
                            return SysOutcome::Continue(EFAULT);
                        }
                        total += data.len() as i64;
                        if (data.len() as u64) < len {
                            break;
                        }
                    }
                    Err(e) => {
                        if total > 0 {
                            break;
                        }
                        return SysOutcome::Continue(e);
                    }
                }
            }
            total
        }
        67 => match vfs.read_at(a0 as i32, a3, a2 as usize) {
            Ok(data) => match mem.write_bytes(a1, &data) {
                Ok(()) => data.len() as i64,
                Err(_) => EFAULT,
            },
            Err(e) => e,
        },
        68 => match mem.read_bytes(a1, a2 as usize) {
            Ok(data) => vfs.write_at(a0 as i32, a3, &data),
            Err(_) => EFAULT,
        },
        71 => {
            // sendfile(out, in, offset_ptr, count)
            let count = a3 as usize;
            let data = if a2 != 0 {
                let off = mem.read_u64(a2).unwrap_or(0);
                match vfs.read_at(a1 as i32, off, count) {
                    Ok(d) => {
                        let _ = mem.write_u64(a2, off + d.len() as u64);
                        d
                    }
                    Err(e) => return SysOutcome::Continue(e),
                }
            } else {
                match vfs.read(a1 as i32, count) {
                    Ok(d) => d,
                    Err(e) => return SysOutcome::Continue(e),
                }
            };
            if data.is_empty() {
                0
            } else if vfs.is_socket(a0 as i32) {
                match vfs.socket_send(a0 as i32, &data, None) {
                    Ok(n) => n as i64,
                    Err(e) => e,
                }
            } else {
                vfs.write(a0 as i32, &data)
            }
        }
        SYS_OPENAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[openat] dirfd={} flags={:#x} path={:?}", a0 as i64, a2, path);
                }
                vfs.openat_in(a0 as i32, &path, a2 as i32)
            }
            Err(_) => EFAULT,
        },
        // openat2(dirfd, path, how, size): how = {flags, mode,
        // resolve}. bwrap uses it for mkdir-parents; resolve
        // restrictions are accepted (our rootfs is already a
        // jail) but unknown how fields are EINVAL.
        437 => {
            if a3 < 24 {
                EINVAL
            } else {
                match (
                    mem.read_cstring(a1, 4096),
                    mem.read_u64(a2),
                    mem.read_u64(a2 + 8),
                ) {
                    (Ok(bytes), Ok(flags), Ok(_mode)) => {
                        let path = String::from_utf8_lossy(&bytes);
                        vfs.openat_in(a0 as i32, &path, flags as i32)
                    }
                    _ => EFAULT,
                }
            }
        }
        SYS_PPOLL => {
            let nfds = a1 as usize;
            let mut ready = 0i64;
            let mut any = false;
            for i in 0..nfds {
                let p = a0 + (i as u64) * 8;
                let (Ok(fdb), Ok(evb)) = (
                    mem.read_bytes(p, 4),
                    mem.read_bytes(p + 4, 2),
                ) else {
                    return SysOutcome::Continue(EFAULT);
                };
                let fd = i32::from_le_bytes(fdb.try_into().unwrap());
                let events = u16::from_le_bytes([evb[0], evb[1]]);
                let mut revents = 0u16;
                match vfs.fd_ready_mask(fd) {
                    None => revents |= 0x20, // POLLNVAL
                    Some(mask) => {
                        if events & 0x1 != 0 && mask & crate::vfs::EPOLLIN != 0 {
                            revents |= 0x1;
                        }
                        if events & 0x4 != 0 && mask & crate::vfs::EPOLLOUT != 0 {
                            revents |= 0x4;
                        }
                        if mask & crate::vfs::EPOLLERR != 0 {
                            revents |= 0x8;
                        }
                        if mask & crate::vfs::EPOLLHUP != 0 {
                            revents |= 0x10;
                        }
                        if events & 0x2000 != 0 && mask & crate::vfs::EPOLLRDHUP != 0 {
                            revents |= 0x2000;
                        }
                    }
                }
                    if revents != 0 {
                    let _ = mem.write_bytes(p + 6, &revents.to_le_bytes());
                    ready += 1;
                    any = true;
                }
            }
            if sigs.poll_interrupted {
                sigs.poll_finish().unwrap()
            } else if any {
                sigs.poll_finish();
                ready
            } else {
                // timeout pointer: null = infinite, zero =
                // non-blocking, finite = expires (the old code
                // blocked forever on any nonzero timeout).
                let timeout = if a2 == 0 {
                    None
                } else if let Ok(t) = mem.read_bytes(a2, 16) {
                    let sec = i64::from_le_bytes(t[0..8].try_into().unwrap());
                    let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap());
                    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
                        sigs.poll_finish();
                        return SysOutcome::Continue(EINVAL);
                    }
                    Some(std::time::Duration::new(sec as u64, nsec as u32))
                } else {
                    sigs.poll_finish();
                    return SysOutcome::Continue(EFAULT);
                };
                // ppoll sigmask (a3, size a4) is installed
                // atomically for the wait and restored on return.
                let mask = if a3 != 0 && a4 == 8 {
                    mem.read_u64(a3).ok()
                } else {
                    None
                };
                sigs.poll_install_mask(mask);
                let key = nr ^ a0.rotate_left(17) ^ a1.rotate_left(33)
                    ^ timeout.map(|d| d.as_nanos() as u64).unwrap_or(u64::MAX);
                let ret = sigs.poll_block(key, timeout);
                if ret != WOULD_BLOCK {
                    sigs.poll_finish();
                }
                ret
            }
        }
        SYS_PSELECT6 => {
            let nfds = a0 as usize;
            let mut ready = 0i64;
            let check = |bits: &mut Vec<u8>, ptr: u64, write: bool, vfs: &Vfs| -> i64 {
                let mut cnt = 0;
                if ptr == 0 {
                    return 0;
                }
                if bits.is_empty() {
                    return 0;
                }
                for fd in 0..nfds.min(bits.len() * 8) {
                    if bits[fd / 8] & (1 << (fd % 8)) != 0 {
                        let ok = if write {
                            vfs.fd_writable(fd as i32)
                        } else {
                            vfs.fd_readable(fd as i32)
                        };
                        if ok == Some(true) {
                            cnt += 1;
                        } else {
                            bits[fd / 8] &= !(1 << (fd % 8));
                        }
                    }
                }
                cnt
            };
            let mut rfds = if a1 != 0 {
                mem.read_bytes(a1, (nfds + 7) / 8).unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut wfds = if a2 != 0 {
                mem.read_bytes(a2, (nfds + 7) / 8).unwrap_or_default()
            } else {
                Vec::new()
            };
            ready += check(&mut rfds, a1, false, vfs);
            ready += check(&mut wfds, a2, true, vfs);
            if sigs.poll_interrupted {
                sigs.poll_finish().unwrap()
            } else if ready > 0 {
                sigs.poll_finish();
                if a1 != 0 {
                    let _ = mem.write_bytes(a1, &rfds);
                }
                if a2 != 0 {
                    let _ = mem.write_bytes(a2, &wfds);
                }
                ready
            } else {
                let timeout = if a4 == 0 {
                    None
                } else if let Ok(t) = mem.read_bytes(a4, 16) {
                    let sec = i64::from_le_bytes(t[0..8].try_into().unwrap());
                    let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap());
                    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
                        sigs.poll_finish();
                        return SysOutcome::Continue(EINVAL);
                    }
                    Some(std::time::Duration::new(sec as u64, nsec as u32))
                } else {
                    sigs.poll_finish();
                    return SysOutcome::Continue(EFAULT);
                };
                // pselect6 sigmask arg points at {sigset_t*, size_t}.
                let mask = if a5 != 0 {
                    match (mem.read_u64(a5), mem.read_u64(a5 + 8)) {
                        (Ok(ptr), Ok(8)) if ptr != 0 => mem.read_u64(ptr).ok(),
                        _ => None,
                    }
                } else {
                    None
                };
                sigs.poll_install_mask(mask);
                let key = nr ^ a0.rotate_left(13) ^ a1.rotate_left(29)
                    ^ a2.rotate_left(43)
                    ^ timeout.map(|d| d.as_nanos() as u64).unwrap_or(u64::MAX);
                let ret = sigs.poll_block(key, timeout);
                if ret != WOULD_BLOCK {
                    sigs.poll_finish();
                }
                ret
            }
        }
        SYS_SENDMMSG => {
            let fd = a0 as i32;
            let vlen = a2 as usize;
            let mut sent = 0i64;
            for i in 0..vlen {
                let m = a1 + (i as u64) * 64;
                let name_ptr = mem.read_u64(m).unwrap_or(0);
                let name_len = mem.read_u32(m + 8).unwrap_or(0) as u64;
                let iov_ptr = mem.read_u64(m + 16).unwrap_or(0);
                let iov_len = mem.read_u64(m + 24).unwrap_or(0) as usize;
                let mut data = Vec::new();
                for j in 0..iov_len.min(8) {
                    let base = mem.read_u64(iov_ptr + (j as u64) * 16).unwrap_or(0);
                    let len = mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize;
                    if let Ok(b) = mem.read_bytes(base, len) {
                        data.extend_from_slice(&b);
                    }
                }
                let addr = read_sockaddr(mem, name_ptr, name_len);
                match vfs.socket_send(fd, &data, addr) {
                    Ok(n) => {
                        let _ = mem.write_u32(m + 56, n as u32);
                        sent += 1;
                    }
                    Err(-11) if sent == 0 => {
                        if vfs.is_nonblock(fd) {
                            return SysOutcome::Continue(-11);
                        }
                        return SysOutcome::Continue(WOULD_BLOCK);
                    }
                    Err(e) if sent == 0 => return SysOutcome::Continue(e),
                    Err(_) => break,
                }
            }
            sent
        }
        SYS_RECVMMSG => {
            let fd = a0 as i32;
            let vlen = a2 as usize;
            let mut got = 0i64;
            for i in 0..vlen {
                let m = a1 + (i as u64) * 64;
                let iov_ptr = mem.read_u64(m + 16).unwrap_or(0);
                let iov_len = mem.read_u64(m + 24).unwrap_or(0) as usize;
                let max_len: usize = (0..iov_len.min(8))
                    .map(|j| mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize)
                    .sum();
                // MSG_PEEK|MSG_TRUNC with a zero-length iov is how
            // libmnl sizes its buffer: report the full message
            // length without consuming it.
            // recvmmsg(fd, msgvec, vlen, flags, timeout): flags
            // is a3, not a2 (vlen) — testing vlen&MSG_PEEK peeked
            // or consumed depending on the vector length parity.
            let peeked = if a3 & 0x2 != 0 {
                vfs.netlink_peek(fd).map(|d| (d, None))
            } else {
                None
            };
            match peeked
                .map(Ok)
                .unwrap_or_else(|| vfs.socket_recv(fd, max_len, true))
            {
                    Ok((data, src)) => {
                        let mut at = 0usize;
                        for j in 0..iov_len.min(8) {
                            if at >= data.len() {
                                break;
                            }
                            let base = mem.read_u64(iov_ptr + (j as u64) * 16).unwrap_or(0);
                            let len = mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize;
                            let n = len.min(data.len() - at);
                            let _ = mem.write_bytes(base, &data[at..at + n]);
                            at += n;
                        }
                        let _ = mem.write_u32(m + 56, at as u32);
                        if let Some(addr) = src {
                            let name_ptr = mem.read_u64(m).unwrap_or(0);
                            let name_len_ptr = m + 8;
                            if name_ptr != 0 {
                                let cap = mem.read_u32(name_len_ptr).unwrap_or(16) as u64;
                                let addr = vfs.source_for_domain(fd, addr);
                                write_sockaddr(mem, name_ptr, name_len_ptr, addr, cap);
                            }
                        }
                        got += 1;
                    }
                    Err(-11) if got == 0 => {
                        if vfs.is_nonblock(fd) {
                            return SysOutcome::Continue(-11);
                        }
                        return SysOutcome::Continue(WOULD_BLOCK);
                    }
                    Err(e) if got == 0 => return SysOutcome::Continue(e),
                    Err(_) => break,
                }
            }
            got
        }
        SYS_SOCKET => {
            let domain = a0 as i32;
            let kind = (a1 as i32) & 0xf;
            let fd = vfs.open_socket(domain, kind);
            if fd >= 0 {
                if a1 & 0x800 != 0 {
                    vfs.set_nonblock(fd as i32, true);
                }
                if a1 & 0x80000 != 0 {
                    vfs.set_cloexec(fd as i32, true);
                }
            }
            fd
        }
        SYS_SOCKETPAIR => {
            // socketpair(domain, type, protocol, sv[2])
            let kind = (a1 as i32) & 0xf;
            if a0 != 1 {
                -97 // EAFNOSUPPORT: only AF_UNIX pairs exist here
            } else if kind != 1 && kind != 5 {
                // SOCK_STREAM and SOCK_SEQPACKET: Rust std's
                // process spawn reports exec errors over a
                // SEQPACKET socketpair; refusing it (EPROTONO-
                // SUPPORT) made every rustc linker spawn fail
                // before clone. Message boundaries are not
                // modelled; the pair is a byte stream, which
                // serves the single-message error protocol.
                -93 // EPROTONOSUPPORT
            } else if a2 != 0 {
                -93
            } else {
                let mut flags = 0i32;
                if a1 & 0x800 != 0 {
                    flags |= 0x800;
                }
                if a1 & 0x80000 != 0 {
                    flags |= 0x80000;
                }
                let (x, y) = vfs.socketpair(flags);
                let ok = mem.write_bytes(a3, &x.to_le_bytes()).is_ok()
                    && mem.write_bytes(a3 + 4, &y.to_le_bytes()).is_ok();
                if ok { 0 } else { EFAULT }
            }
        }
        SYS_CONNECT => {
            let fd = a0 as i32;
            if vfs.socket_is_unix(fd) {
                match read_unix_path(mem, a1, a2) {
                    Some(path) => vfs.unix_connect(fd, &path),
                    None => EINVAL,
                }
            } else {
                match read_sockaddr(mem, a1, a2) {
                    Some(addr) => vfs.socket_connect(fd, addr),
                    None => -97,
                }
            }
        }
        SYS_BIND => {
            let fd = a0 as i32;
            if vfs.socket_domain(fd) == Some(16) {
                // sockaddr_nl { u16 family; u16 pad; u32 port; u32 groups }
                let port = mem.read_u32(a1 + 4).unwrap_or(0);
                vfs.netlink_bind(fd, port)
            } else if vfs.socket_is_unix(fd) {
                match read_unix_path(mem, a1, a2) {
                    Some(path) => vfs.unix_bind(fd, &path),
                    None => EINVAL,
                }
            } else {
                match read_sockaddr(mem, a1, a2) {
                    Some(addr) => vfs.socket_bind(fd, addr),
                    None => EINVAL,
                }
            }
        }
        SYS_LISTEN => {
            let fd = a0 as i32;
            if vfs.socket_is_unix(fd) {
                vfs.unix_listen(fd)
            } else {
                vfs.socket_listen(fd)
            }
        }
        SYS_GETSOCKNAME | SYS_GETPEERNAME => {
            if vfs.socket_domain(a0 as i32) == Some(16) {
                // sockaddr_nl answer for netlink sockets.
                let port = vfs.netlink_port(a0 as i32).unwrap_or(0);
                let mut buf = [0u8; 12];
                buf[0..2].copy_from_slice(&16u16.to_le_bytes());
                buf[4..8].copy_from_slice(&port.to_le_bytes());
                let _ = mem.write_bytes(a1, &buf);
                if a2 != 0 {
                    let _ = mem.write_u32(a2, 12);
                }
                0
            } else if a1 != 0 && a2 != 0 {
                let found = if nr == SYS_GETSOCKNAME {
                    vfs.socket_local_addr(a0 as i32)
                } else {
                    vfs.socket_peer_addr(a0 as i32)
                };
                let addr = found.unwrap_or_else(|| {
                    if vfs.socket_domain(a0 as i32) == Some(10) {
                        "[::]:0".parse().unwrap()
                    } else {
                        "0.0.0.0:0".parse().unwrap()
                    }
                });
                let addr = vfs.source_for_domain(a0 as i32, addr);
                let cap = mem.read_u32(a2).unwrap_or(16) as u64;
                write_sockaddr(mem, a1, a2, addr, cap.max(16));
                0
            } else {
                0
            }
        }
        SYS_SENDTO => {
            let fd = a0 as i32;
            if vfs.is_stream_pair(fd) {
                match mem.read_bytes(a1, a2 as usize) {
                    Ok(data) => vfs.write(fd, &data),
                    Err(_) => EFAULT,
                }
            } else {
            let data = match mem.read_bytes(a1, a2 as usize) {
                Ok(d) => d,
                Err(_) => return SysOutcome::Continue(EFAULT),
            };
            let addr = read_sockaddr(mem, a4, a5);
            match vfs.socket_send(fd, &data, addr) {
                Ok(n) => n as i64,
                Err(-11) => {
                    if vfs.is_nonblock(fd) { -11 } else { WOULD_BLOCK }
                }
                Err(e) => e,
            }
            }
        }
        SYS_RECVFROM => {
            let fd = a0 as i32;
            if vfs.is_stream_pair(fd) {
                match vfs.read(fd, a2 as usize) {
                    Ok(data) => match mem.write_bytes(a1, &data) {
                        Ok(()) => data.len() as i64,
                        Err(_) => EFAULT,
                    },
                    Err(-11) if !vfs.is_nonblock(fd) => WOULD_BLOCK,
                    Err(e) => e,
                }
            } else {
            let want_addr = a4 != 0;
            match vfs.socket_recv(fd, a2 as usize, want_addr) {
                Ok((data, src)) => {
                    if mem.write_bytes(a1, &data).is_err() {
                        return SysOutcome::Continue(EFAULT);
                    }
                    if vfs.socket_domain(fd) == Some(16) {
                        write_sockaddr_nl(mem, a4, a5);
                    } else if let Some(addr) = src {
                        let cap = if a5 != 0 { mem.read_u32(a5).unwrap_or(16) as u64 } else { 16 };
                        let addr = vfs.source_for_domain(fd, addr);
                        write_sockaddr(mem, a4, a5, addr, cap);
                    }
                    data.len() as i64
                }
                Err(-11) => {
                    if vfs.is_nonblock(fd) { -11 } else { WOULD_BLOCK }
                }
                Err(e) => e,
            }
            }
        }
        SYS_SENDMSG => {
            // struct msghdr: name, namelen, iov, iovlen, control,
            // controllen, flags. glibc's resolver and apt's http
            // method send through here; without it they got ENOSYS.
            let fd = a0 as i32;
            let name_ptr = mem.read_u64(a1).unwrap_or(0);
            let name_len = mem.read_u32(a1 + 8).unwrap_or(0) as u64;
            let iov_ptr = mem.read_u64(a1 + 16).unwrap_or(0);
            let iov_len = mem.read_u64(a1 + 24).unwrap_or(0) as usize;
            let mut data = Vec::new();
            for j in 0..iov_len.min(64) {
                let base = mem.read_u64(iov_ptr + (j as u64) * 16).unwrap_or(0);
                let len = mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize;
                if let Ok(b) = mem.read_bytes(base, len) {
                    data.extend_from_slice(&b);
                }
            }
            let addr = read_sockaddr(mem, name_ptr, name_len);
            match vfs.socket_send(fd, &data, addr) {
                Ok(n) => n as i64,
                Err(-11) => {
                    if vfs.is_nonblock(fd) || a2 & 0x40 != 0 { -11 } else { WOULD_BLOCK }
                }
                Err(e) => e,
            }
        }
        SYS_RECVMSG => {
            let fd = a0 as i32;
            let iov_ptr = mem.read_u64(a1 + 16).unwrap_or(0);
            let iov_len = mem.read_u64(a1 + 24).unwrap_or(0) as usize;
            let max_len: usize = (0..iov_len.min(64))
                .map(|j| mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize)
                .sum();
            // MSG_PEEK|MSG_TRUNC with a zero-length iov is how
            // libmnl sizes its buffer: report the full message
            // length without consuming it.
            // recvmsg(fd, msg, flags): flags is a2.
            let peeked = if a2 & 0x2 != 0 {
                vfs.netlink_peek(fd).map(|d| (d, None))
            } else {
                None
            };
            match peeked
                .map(Ok)
                .unwrap_or_else(|| vfs.socket_recv(fd, max_len, true))
            {
                Ok((data, src)) => {
                    let mut at = 0usize;
                    for j in 0..iov_len.min(64) {
                        if at >= data.len() {
                            break;
                        }
                        let base = mem.read_u64(iov_ptr + (j as u64) * 16).unwrap_or(0);
                        let len = mem.read_u64(iov_ptr + (j as u64) * 16 + 8).unwrap_or(0) as usize;
                        let n = len.min(data.len() - at);
                        let _ = mem.write_bytes(base, &data[at..at + n]);
                        at += n;
                    }
                    if vfs.socket_domain(fd) == Some(16) {
                        let name_ptr = mem.read_u64(a1).unwrap_or(0);
                        write_sockaddr_nl(mem, name_ptr, a1 + 8);
                    } else if let Some(addr) = src {
                        let name_ptr = mem.read_u64(a1).unwrap_or(0);
                        if name_ptr != 0 {
                            let cap = mem.read_u32(a1 + 8).unwrap_or(16) as u64;
                            let addr = vfs.source_for_domain(fd, addr);
                            write_sockaddr(mem, name_ptr, a1 + 8, addr, cap);
                        }
                    }
                    let _ = mem.write_u32(a1 + 48, 0); // msg_flags
                    if a2 & 0x20 != 0 {
                        data.len() as i64 // MSG_TRUNC: full length
                    } else {
                        at as i64
                    }
                }
                Err(-11) => {
                    if vfs.is_nonblock(fd) || a2 & 0x40 != 0 { -11 } else { WOULD_BLOCK }
                }
                Err(e) => e,
            }
        }
        SYS_SETSOCKOPT => {
            if vfs.has_fd(a0 as i32) { 0 } else { EBADF }
        }
        SYS_GETSOCKOPT => {
            // SO_ERROR (level 1, opt 4) must read 0 after a
            // completed non-blocking connect or libuv fails the
            // connection; SO_TYPE (opt 3) reports the socket kind.
            if !vfs.has_fd(a0 as i32) {
                EBADF
            } else {
                let val: u32 = if a1 == 1 && a2 == 3 {
                    1 // SOCK_STREAM
                } else {
                    0
                };
                if a3 != 0 && a4 != 0 {
                    let cap = mem.read_u32(a4).unwrap_or(4).min(4);
                    let _ = mem.write_bytes(a3, &val.to_le_bytes()[..cap as usize]);
                    let _ = mem.write_u32(a4, 4);
                }
                0
            }
        }
        SYS_SHUTDOWN => {
            if vfs.is_stream_pair(a0 as i32) {
                vfs.stream_shutdown(a0 as i32, a1 as i32)
            } else {
                vfs.socket_shutdown(a0 as i32)
            }
        }
        SYS_ACCEPT | SYS_ACCEPT4 => {
            let fd = a0 as i32;
            let mut flags = 0i32;
            if nr == SYS_ACCEPT4 {
                if a3 & 0x800 != 0 {
                    flags |= 0x800;
                }
                if a3 & 0x80000 != 0 {
                    flags |= 0x80000;
                }
            }
            if vfs.is_unix_listener(fd) {
                let r = vfs.unix_accept(fd, flags);
                if r == -11 && !vfs.is_nonblock(fd) {
                    WOULD_BLOCK
                } else {
                    r
                }
            } else {
                match vfs.socket_accept(fd, flags) {
                    Ok((new_fd, peer)) => {
                        if a1 != 0 && a2 != 0 {
                            if let Some(peer) = peer {
                                let cap = mem.read_u32(a2).unwrap_or(16) as u64;
                                write_sockaddr(mem, a1, a2, peer, cap);
                            }
                        }
                        new_fd as i64
                    }
                    Err(-11) if !vfs.is_nonblock(fd) => WOULD_BLOCK,
                    Err(e) => e,
                }
            }
        }
        SYS_MKDIRAT => match mem.read_cstring(a1, 4096) {
            Ok(b) => {
                let p = String::from_utf8_lossy(&b);
                let abs = vfs.guest_abs(a0 as i32, &p);
                if let Some(r) = vfs.overlay_mkdir(&abs) {
                    r
                } else if let Some(r) = vfs.virtual_mkdir(&abs) {
                    r
                } else {
                    let host = vfs.resolve_at(a0 as i32, &p);
                    // mkdirat is not mkdir -p: EEXIST must surface.
                    // create_dir_all reported success for dpkg's stale
                    // tmp.ci, so it extracted the next package's
                    // control files over the previous package's and
                    // ran the wrong preinst.
                    match std::fs::create_dir(&host) {
                        Ok(()) => 0,
                        Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
                    }
                }
            }
            Err(_) => EFAULT,
        },
        SYS_UNLINKAT => match mem.read_cstring(a1, 4096) {
            Ok(b) => vfs.unlinkat(a0 as i32, &String::from_utf8_lossy(&b), a2 as i32),
            Err(_) => EFAULT,
        },
        SYS_LINKAT => {
            let old = mem.read_cstring(a1, 4096).unwrap_or_default();
            let new = mem.read_cstring(a3, 4096).unwrap_or_default();
            let r = vfs.linkat(
                a0 as i32,
                &String::from_utf8_lossy(&old),
                a2 as i32,
                &String::from_utf8_lossy(&new),
                a4 as i32,
            );
            if std::env::var_os("AIXODIA_TRACE").is_some() {
                eprintln!(
                    "[linkat] olddir={} old={:?} newdir={} new={:?} flags={:#x} -> {r}",
                    a0 as i32,
                    String::from_utf8_lossy(&old),
                    a2 as i32,
                    String::from_utf8_lossy(&new),
                    a4 as i32
                );
            }
            r
        }
        SYS_RENAMEAT | SYS_RENAMEAT2 => {
            let old = mem.read_cstring(a1, 4096).ok();
            let new = mem.read_cstring(a3, 4096).ok();
            let r = match (old, new) {
                (Some(o), Some(n)) => {
                    vfs.renameat(
                        a0 as i32,
                        &String::from_utf8_lossy(&o),
                        a2 as i32,
                        &String::from_utf8_lossy(&n),
                    )
                }
                _ => EFAULT,
            };
            r
        }
        SYS_FTRUNCATE => vfs.ftruncate(a0 as i32, a1 as i64),
        SYS_TRUNCATE => match mem.read_cstring(a0, 4096) {
            Ok(b) => {
                if vfs.is_virtual_path(-100, &String::from_utf8_lossy(&b)) {
                    -30 // EROFS
                } else {
                let guest = String::from_utf8_lossy(&b).into_owned();
                let abs = vfs.guest_abs(-100, &guest);
                if vfs.overlay_for(&abs).is_some() {
                    if let Err(e) = vfs.overlay_copy_up(&abs) {
                        return SysOutcome::Continue(e);
                    }
                }
                let host = vfs.resolve_at(-100, &guest);
                match std::fs::OpenOptions::new().write(true).open(&host) {
                    Ok(f) => if f.set_len(a1).is_ok() { 0 } else { -1 },
                    Err(_) => -2,
                }
                }
            }
            Err(_) => EFAULT,
        },
        SYS_FCHMOD | SYS_FCHMODAT | SYS_FCHOWN | SYS_FCHOWNAT => 0,
        SYS_PIPE2 => {
            let (rd, wr) = vfs.pipe();
            if a1 & 0x80000 != 0 {
                vfs.set_cloexec(rd, true);
                vfs.set_cloexec(wr, true);
            }
            let ok = mem.write_bytes(a0, &(rd as i32).to_le_bytes()).is_ok()
                && mem.write_bytes(a0 + 4, &(wr as i32).to_le_bytes()).is_ok();
            if ok { 0 } else { EFAULT }
        }
        SYS_DUP3 => {
            let r = vfs.dup3(a0 as i32, a1 as i32);
            if r >= 0 && a2 & 0x80000 != 0 {
                vfs.set_cloexec(r as i32, true);
            }
            r
        }
        SYS_DUP => {
            let old = a0 as i32;
            let new = vfs.next_free_fd();
            vfs.dup3(old, new)
        }
        SYS_CLOSE => vfs.close(a0 as i32),
        SYS_LSEEK => vfs.lseek(a0 as i32, a1 as i64, a2 as i32),
        SYS_GETCWD => {
            let mut cwd = vfs.getcwd().into_bytes();
            cwd.push(0);
            if a1 as usize >= cwd.len() {
                match mem.write_bytes(a0, &cwd) {
                    Ok(()) => cwd.len() as i64,
                    Err(_) => EFAULT,
                }
            } else {
                -34
            }
        }
        SYS_CHDIR => match mem.read_cstring(a0, 4096) {
            Ok(b) => vfs.chdir(&String::from_utf8_lossy(&b)),
            Err(_) => EFAULT,
        },
        SYS_FCHDIR => vfs.fchdir(a0 as i32),
        SYS_FCNTL => {
            let fd = a0 as i32;
            match a1 as i32 {
                // F_GETFD: 0 only for an open fd. Returning success for
                // every number made apt's close_fds loop run to 2^20.
                1 => {
                    if vfs.has_fd(fd) {
                        if vfs.is_cloexec(fd) { 1 } else { 0 }
                    } else {
                        EBADF
                    }
                }
                2 => {
                    if vfs.has_fd(fd) {
                        vfs.set_cloexec(fd, a2 as i32 & 1 != 0);
                        0
                    } else {
                        EBADF
                    }
                }
                3 => {
                    if vfs.has_fd(fd) {
                        if vfs.is_nonblock(fd) { 2 | 0x800 } else { 2 }
                    } else {
                        EBADF
                    }
                }
                4 => {
                    if vfs.has_fd(fd) {
                        vfs.set_nonblock(fd, a2 & 0x800 != 0);
                        0
                    } else {
                        EBADF
                    }
                }
                0 | 1030 => {
                    // F_DUPFD / F_DUPFD_CLOEXEC: lowest free fd at
                    // or above the argument. Returning 0 for the
                    // CLOEXEC form made rm -rf use fd 0 as its
                    // directory fd and delete nothing.
                    if !vfs.has_fd(fd) {
                        EBADF
                    } else {
                        let new = vfs.next_free_fd_from(a2 as i32);
                        let r = vfs.dup3(fd, new);
                        if r >= 0 {
                            vfs.set_cloexec(new, a1 as i32 == 1030);
                        }
                        r
                    }
                }
                5 | 36 => {
                    // F_GETLK / F_OFD_GETLK: report unlocked.
                    if vfs.has_fd(fd) {
                        let _ = mem.write_u16(a2, 2); // F_UNLCK
                        0
                    } else {
                        EBADF
                    }
                }
                6 | 7 | 37 | 38 => {
                    // F_SETLK(W) / F_OFD_SETLK(W): one cooperative
                    // guest, locks always grant. dpkg's frontend
                    // lock goes through here.
                    if vfs.has_fd(fd) { 0 } else { EBADF }
                }
                1033 | 1034 => {
                    // F_ADD_SEALS / F_GET_SEALS (memfd): no seals
                    // are enforced; reporting none set is truthful.
                    if vfs.has_fd(fd) { 0 } else { EBADF }
                }
                1031 => {
                    if vfs.has_fd(fd) { 65536 } else { EBADF }
                }
                1032 => {
                    if vfs.has_fd(fd) { 65536 } else { EBADF }
                }
                _ => -22, // EINVAL for unknown commands
            }
        }
        // faccessat2 adds a flags argument (AT_EACCESS/AT_SYMLINK_NOFOLLOW)
        // that changes nothing for this single-uid guest.
        SYS_FACCESSAT | SYS_FACCESSAT2 => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                match vfs.stat_at(a0 as i32, &path, true) {
                    Ok(st) => {
                        // W_OK against a file with no write bits (proc/sys)
                        if a2 & 2 != 0 && st.mode & 0o222 == 0 {
                            -13 // EACCES
                        } else {
                            0
                        }
                    }
                    Err(e) => e,
                }
            }
            Err(_) => EFAULT,
        },
        SYS_READLINKAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                match vfs.readlink_at(a0 as i32, &path) {
                    Ok(target) => {
                        let n = target.len().min(a3 as usize);
                        match mem.write_bytes(a2, &target.as_bytes()[..n]) {
                            Ok(()) => n as i64,
                            Err(_) => EFAULT,
                        }
                    }
                    Err(e) => e,
                }
            }
            Err(_) => EFAULT,
        },
        // glibc's stat() on aarch64 is statx(291). ls uses it to decide
        // whether an argument is a directory; a stubbed answer leaves
        // stx_mode zero, so `ls /` printed "/" as a plain file and never
        // called getdents64.
        SYS_STATX => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                // AT_SYMLINK_NOFOLLOW = 0x100, AT_EMPTY_PATH =
                // 0x1000 in flags (a2); empty path + AT_EMPTY_PATH
                // stats the fd itself (glibc fstat, rustc rlibs).
                match if path.is_empty() && a2 & 0x1000 != 0 {
                    vfs.stat_fd(a0 as i32)
                } else {
                    vfs.stat_at(a0 as i32, &path, a2 & 0x100 == 0)
                } {
                    Ok(st) => {
                        let mut buf = [0u8; 256];
                        buf[0..4].copy_from_slice(&0x7ffu32.to_le_bytes());
                        buf[4..8].copy_from_slice(&4096u32.to_le_bytes());
                        buf[16..20].copy_from_slice(&st.nlink.to_le_bytes());
                        buf[20..24].copy_from_slice(&st.uid.to_le_bytes());
                        buf[24..28].copy_from_slice(&st.gid.to_le_bytes());
                        buf[28..30].copy_from_slice(&(st.mode as u16).to_le_bytes());
                        buf[32..40].copy_from_slice(&st.ino.to_le_bytes());
                        buf[40..48].copy_from_slice(&st.size.to_le_bytes());
                        buf[48..56].copy_from_slice(&((st.size + 511) / 512).to_le_bytes());
                        buf[64..72].copy_from_slice(&st.atime.to_le_bytes());
                        buf[96..104].copy_from_slice(&st.ctime.to_le_bytes());
                        buf[112..120].copy_from_slice(&st.mtime.to_le_bytes());
                        let major = ((st.dev >> 8) & 0xfff) | ((st.dev >> 32) & !0xfff);
                        let minor = (st.dev & 0xff) | ((st.dev >> 12) & !0xff);
                        buf[136..140].copy_from_slice(&(major as u32).to_le_bytes());
                        buf[140..144].copy_from_slice(&(minor as u32).to_le_bytes());
                        let rmajor = ((st.rdev >> 8) & 0xfff) | ((st.rdev >> 32) & !0xfff);
                        let rminor = (st.rdev & 0xff) | ((st.rdev >> 12) & !0xff);
                        buf[128..132].copy_from_slice(&(rmajor as u32).to_le_bytes());
                        buf[132..136].copy_from_slice(&(rminor as u32).to_le_bytes());
                        match mem.write_bytes(a4, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    Err(e) => e,
                }
            }
            Err(_) => EFAULT,
        },
        SYS_NEWFSTATAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                match if path.is_empty() && a3 & 0x1000 != 0 {
                    vfs.stat_fd(a0 as i32)
                } else {
                    vfs.stat_at(a0 as i32, &path, a3 & 0x100 == 0)
                } {
                    Ok(st) => {
                        let mut buf = [0u8; 128];
                        buf[0..8].copy_from_slice(&st.dev.to_le_bytes());
                        buf[8..16].copy_from_slice(&st.ino.to_le_bytes());
                        buf[16..20].copy_from_slice(&st.mode.to_le_bytes());
                        buf[20..24].copy_from_slice(&st.nlink.to_le_bytes());
                        buf[24..28].copy_from_slice(&st.uid.to_le_bytes());
                        buf[28..32].copy_from_slice(&st.gid.to_le_bytes());
                        buf[32..40].copy_from_slice(&st.rdev.to_le_bytes());
                        buf[48..56].copy_from_slice(&st.size.to_le_bytes());
                        buf[56..60].copy_from_slice(&4096i32.to_le_bytes());
                        buf[64..72].copy_from_slice(&((st.size + 511) / 512).to_le_bytes());
                        buf[72..80].copy_from_slice(&st.atime.to_le_bytes());
                        buf[88..96].copy_from_slice(&st.mtime.to_le_bytes());
                        buf[104..112].copy_from_slice(&st.ctime.to_le_bytes());
                        match mem.write_bytes(a2, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    Err(e) => e,
                }
            }
            Err(_) => EFAULT,
        },
        SYS_FSTAT => {
            let mut st = [0u8; 128];
            match vfs.fstat(a0 as i32) {
                Some(s) => {
                    st[0..8].copy_from_slice(&s.dev.to_le_bytes());
                    st[8..16].copy_from_slice(&s.ino.to_le_bytes());
                    st[16..20].copy_from_slice(&s.mode.to_le_bytes());
                    st[20..24].copy_from_slice(&s.nlink.to_le_bytes());
                    st[24..28].copy_from_slice(&s.uid.to_le_bytes());
                    st[28..32].copy_from_slice(&s.gid.to_le_bytes());
                    st[32..40].copy_from_slice(&s.rdev.to_le_bytes());
                    st[48..56].copy_from_slice(&s.size.to_le_bytes());
                    st[56..60].copy_from_slice(&4096i32.to_le_bytes());
                    st[64..72].copy_from_slice(&((s.size + 511) / 512).to_le_bytes());
                    st[72..80].copy_from_slice(&s.atime.to_le_bytes());
                    st[88..96].copy_from_slice(&s.mtime.to_le_bytes());
                    st[104..112].copy_from_slice(&s.ctime.to_le_bytes());
                    let _ = mem.write_bytes(a1, &st);
                    0
                }
                None => EBADF,
            }
        }
        SYS_CLOCK_GETTIME => {
            #[repr(C)]
            struct Timespec {
                sec: i64,
                nsec: i64,
            }
            extern "C" {
                fn clock_gettime(clockid: i32, tp: *mut Timespec) -> i32;
            }
            let mut ts = Timespec { sec: 0, nsec: 0 };
            if unsafe { clock_gettime(a0 as i32, &mut ts) } != 0 {
                EINVAL
            } else {
                // Time namespace offsets apply to monotonic (1)
                // and boottime (7) clocks.
                let offset_ns = match a0 as i32 {
                    1 => vfs.ns.time.monotonic_offset_ns.get(),
                    7 => vfs.ns.time.boottime_offset_ns.get(),
                    _ => 0,
                };
                if offset_ns != 0 {
                    let total = ts.sec * 1_000_000_000 + ts.nsec + offset_ns;
                    ts.sec = total.div_euclid(1_000_000_000);
                    ts.nsec = total.rem_euclid(1_000_000_000);
                }
                if a1 != 0 {
                    let _ = mem.write_u64(a1, ts.sec as u64);
                    let _ = mem.write_u64(a1 + 8, ts.nsec as u64);
                }
                0
            }
        }
        // gettimeofday: perl's debconf path calls it directly.
        169 => {
            let d = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            if a0 != 0 {
                let _ = mem.write_u64(a0, d.as_secs());
                let _ = mem.write_u64(a0 + 8, d.subsec_micros() as u64);
            }
            0
        }
        SYS_RT_SIGACTION => {
            let sig = a0 as i32;
            if !(1..=64).contains(&sig) {
                EINVAL
            } else {
                let old = sigs.handlers.get(&sig).copied().unwrap_or_default();
                if a2 != 0 {
                    let mut buf = [0u8; 32];
                    buf[0..8].copy_from_slice(&old.handler.to_le_bytes());
                    buf[8..16].copy_from_slice(&old.flags.to_le_bytes());
                    buf[16..24].copy_from_slice(&old.restorer.to_le_bytes());
                    buf[24..32].copy_from_slice(&old.mask.to_le_bytes());
                    if mem.write_bytes(a2, &buf).is_err() {
                        return SysOutcome::Continue(EFAULT);
                    }
                }
                if a1 != 0 {
                    match mem.read_bytes(a1, 32) {
                        Ok(b) => {
                            let rd = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
                            if std::env::var_os("AIXODIA_TRACE").is_some() {
                                eprintln!(
                                    "[sigaction] sig={sig} handler={:#x} flags={:#x} restorer={:#x} mask={:#x}",
                                    rd(0),
                                    rd(8),
                                    rd(16),
                                    rd(24)
                                );
                            }
                            sigs.handlers.insert(
                                sig,
                                SigAction {
                                    handler: rd(0),
                                    flags: rd(8),
                                    restorer: rd(16),
                                    mask: rd(24),
                                },
                            );
                        }
                        Err(_) => return SysOutcome::Continue(EFAULT),
                    }
                }
                0
            }
        }
        SYS_RT_SIGPROCMASK => {
            let old = sigs.blocked;
            if a2 != 0 && mem.write_u64(a2, old).is_err() {
                return SysOutcome::Continue(EFAULT);
            }
            let mut new_mask = old;
            if a1 != 0 {
                match mem.read_u64(a1) {
                    Ok(set) => match a0 {
                        0 => new_mask = old | set,
                        1 => new_mask = old & !set,
                        2 => new_mask = set,
                        _ => return SysOutcome::Continue(EINVAL),
                    },
                    Err(_) => return SysOutcome::Continue(EFAULT),
                }
            }
            sigs.blocked = new_mask;
            0
        }
        // Resource limits: apt's close_fds loop reads RLIMIT_NOFILE and
        // walks every fd below it. Leaving the old_limit buffer untouched
        // gave it garbage (gigantic) and the loop never ended.
        SYS_GETRLIMIT => {
            let vals = rlimits(a0 as i32);
            if a1 != 0 {
                let _ = mem.write_bytes(a1, &vals);
            }
            0
        }
        SYS_SETRLIMIT => 0,
        SYS_PRLIMIT64 => {
            if a3 != 0 {
                let vals = rlimits(a1 as i32);
                if mem.write_bytes(a3, &vals).is_err() {
                    return SysOutcome::Continue(EFAULT);
                }
            }
            if a2 != 0 {
                // Accept new soft/hard values as a no-op; the caller gets 0.
            }
            0
        }
        SYS_FUTEX => {
            // WAIT/WAIT_BITSET: block (scheduler retries the syscall)
            // while the word still holds the expected value; once a
            // waker changes it, report EAGAIN so glibc rechecks its
            // atomic. Returning 0 unconditionally made pthread mutex
            // waits spin at full speed. WAKE reports one waiter.
            let op = (a1 as u32) & 0x7F;
            if std::env::var_os("AIXODIA_TRACE").is_some()
                && (matches!(op, 1 | 10) || mem.read_u32(a0) != Ok(a2 as u32))
            {
                eprintln!("[futex] pid={pid} op={op} addr={a0:#x} val={} word={:?}", a2, mem.read_u32(a0));
            }
            match op {
                0 | 9 => match mem.read_u32(a0) {
                    Ok(v) if v == a2 as u32 => {
                        // Timed wait: a3 is a timespec (relative
                        // for WAIT, absolute monotonic for
                        // WAIT_BITSET unless FUTEX_CLOCK_REALTIME).
                        if a3 == 0 {
                            sigs.futex_wait = None;
                            WOULD_BLOCK
                        } else {
                            match mem.read_bytes(a3, 16) {
                                Ok(b) => {
                                    let sec = i64::from_le_bytes(
                                        b[0..8].try_into().unwrap(),
                                    );
                                    let nsec = i64::from_le_bytes(
                                        b[8..16].try_into().unwrap(),
                                    );
                                    let now = std::time::Instant::now();
                                    let deadline = match sigs.futex_wait {
                                        Some((addr, val, tptr, dl))
                                            if addr == a0
                                                && val == a2 as u32
                                                && tptr == a3 =>
                                        {
                                            dl
                                        }
                                        _ => {
                                            let dur = if op == 9 {
                                                // Absolute: convert
                                                // against host clocks.
                                                // WAIT_BITSET timeout is
                                                // absolute: CLOCK_REALTIME
                                                // with FUTEX_CLOCK_REALTIME
                                                // (0x100), CLOCK_MONOTONIC
                                                // otherwise. Go's note
                                                // sleep parks every idle
                                                // thread this way; treating
                                                // the monotonic deadline
                                                // (seconds since boot) as a
                                                // relative duration parked
                                                // them for ~11 days, so go
                                                // build only advanced when
                                                // sysmon's nanosleep nudged
                                                // it (8% CPU).
                                                let host = if a1 & 0x100 != 0 {
                                                    host_clock_duration(0)
                                                } else {
                                                    host_clock_duration(1)
                                                };
                                                let target =
                                                    std::time::Duration::new(
                                                        sec.max(0) as u64,
                                                        nsec.clamp(0, 999_999_999)
                                                            as u32,
                                                    );
                                                target.saturating_sub(host)
                                            } else {
                                                std::time::Duration::new(
                                                    sec.max(0) as u64,
                                                    nsec.clamp(0, 999_999_999)
                                                        as u32,
                                                )
                                            };
                                            let dl = now + dur;
                                            sigs.futex_wait =
                                                Some((a0, a2 as u32, a3, dl));
                                            dl
                                        }
                                    };
                                    if now >= deadline {
                                        sigs.futex_wait = None;
                                        -110 // ETIMEDOUT
                                    } else {
                                        WOULD_BLOCK
                                    }
                                }
                                Err(_) => EFAULT,
                            }
                        }
                    }
                    Ok(_) => {
                        sigs.futex_wait = None;
                        -11 // EAGAIN
                    }
                    Err(_) => EFAULT,
                },
                1 | 10 => 1,
                _ => 0,
            }
        }
        // aarch64 numbers used by glibc startup and apt/sq: registration of
        // set_robust_list registration is advisory in this runtime.
        99 => 0,
        // prctl(option, arg2..): the options container runtimes
        // actually use, with real state; unknown options EINVAL
        // rather than fake success.
        167 => {
            const PR_SET_PDEATHSIG: u64 = 1;
            const PR_GET_PDEATHSIG: u64 = 2;
            const PR_GET_DUMPABLE: u64 = 3;
            const PR_SET_DUMPABLE: u64 = 4;
            const PR_SET_NAME: u64 = 15;
            const PR_GET_NAME: u64 = 16;
            const PR_GET_KEEPCAPS: u64 = 7;
            const PR_SET_KEEPCAPS: u64 = 8;
            const PR_CAPBSET_READ: u64 = 23;
            const PR_CAPBSET_DROP: u64 = 24;
            const PR_SET_SECUREBITS: u64 = 27;
            const PR_GET_SECUREBITS: u64 = 28;
            const PR_SET_NO_NEW_PRIVS: u64 = 38;
            const PR_GET_NO_NEW_PRIVS: u64 = 39;
            const PR_CAP_AMBIENT: u64 = 47;
            match a0 {
                PR_SET_PDEATHSIG => {
                    if a1 > 64 {
                        EINVAL
                    } else {
                        sigs.pdeathsig = a1 as i32;
                        0
                    }
                }
                PR_GET_PDEATHSIG => {
                    let _ = mem.write_u32(a1, sigs.pdeathsig as u32);
                    0
                }
                PR_GET_DUMPABLE => sigs.dumpable as i64,
                PR_SET_DUMPABLE => {
                    if a1 > 2 {
                        EINVAL
                    } else {
                        sigs.dumpable = a1 != 0;
                        0
                    }
                }
                PR_SET_NAME => match mem.read_cstring(a1, 16) {
                    Ok(b) => {
                        sigs.comm_name = String::from_utf8_lossy(&b).into_owned();
                        0
                    }
                    Err(_) => EFAULT,
                },
                PR_GET_NAME => {
                    let mut buf = [0u8; 16];
                    let b = sigs.comm_name.as_bytes();
                    buf[..b.len().min(15)].copy_from_slice(&b[..b.len().min(15)]);
                    match mem.write_bytes(a1, &buf) {
                        Ok(()) => 0,
                        Err(_) => EFAULT,
                    }
                }
                PR_GET_KEEPCAPS => sigs.keep_caps as i64,
                PR_SET_KEEPCAPS => {
                    if a1 > 1 {
                        EINVAL
                    } else {
                        sigs.keep_caps = a1 != 0;
                        0
                    }
                }
                PR_CAPBSET_READ => {
                    if a1 > 40 {
                        EINVAL
                    } else {
                        (sigs.cap_bnd >> a1 & 1) as i64
                    }
                }
                PR_CAPBSET_DROP => {
                    if a1 > 40 {
                        EINVAL
                    } else if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN)
                        && sigs.cap_bnd & (1u64 << a1) != 0
                    {
                        EPERM
                    } else {
                        sigs.cap_bnd &= !(1u64 << a1);
                        sigs.cap_amb &= !(1u64 << a1);
                        0
                    }
                }
                PR_GET_SECUREBITS => sigs.securebits as i64,
                PR_SET_SECUREBITS => {
                    sigs.securebits = a1 & 0xff;
                    0
                }
                PR_SET_NO_NEW_PRIVS => {
                    if a1 != 1 {
                        EINVAL
                    } else {
                        sigs.no_new_privs = true;
                        0
                    }
                }
                PR_GET_NO_NEW_PRIVS => sigs.no_new_privs as i64,
                PR_CAP_AMBIENT => {
                    // arg2: 0=is_set,1=raise,2=lower,3=clear_all
                    match a1 {
                        0 => {
                            if a2 > 40 {
                                EINVAL
                            } else {
                                (sigs.cap_amb >> a2 & 1) as i64
                            }
                        }
                        1 => {
                            // Raise requires the cap in both
                            // permitted and inheritable.
                            if a2 > 40
                                || sigs.cap_prm & (1u64 << a2) == 0
                                || sigs.cap_inh & (1u64 << a2) == 0
                            {
                                EPERM
                            } else {
                                sigs.cap_amb |= 1u64 << a2;
                                0
                            }
                        }
                        2 => {
                            if a2 > 40 {
                                EINVAL
                            } else {
                                sigs.cap_amb &= !(1u64 << a2);
                                0
                            }
                        }
                        3 => {
                            sigs.cap_amb = 0;
                            0
                        }
                        _ => EINVAL,
                    }
                }
                // PR_GET_SECCOMP(21) / PR_SET_SECCOMP(22, mode, prog)
                21 => sigs.seccomp_mode as i64,
                22 => install_seccomp(mem, sigs, a1, 0, a2),
                _ => EINVAL,
            }
        }
        // sigaltstack(ss, oldss): stack_t is {ss_sp, ss_flags,
        // ss_size} with ss_flags at offset 8 (i32) and ss_size
        // at offset 16.
        132 => {
            const SS_ONSTACK: i32 = 1;
            const SS_DISABLE: i32 = 2;
            if a1 != 0 {
                let (sp, flags, size) = match sigs.altstack {
                    Some((base, size)) => (
                        base,
                        if sigs.on_altstack { SS_ONSTACK } else { 0 },
                        size,
                    ),
                    None => (0, SS_DISABLE, 0),
                };
                let mut buf = [0u8; 24];
                buf[0..8].copy_from_slice(&sp.to_le_bytes());
                buf[8..12].copy_from_slice(&flags.to_le_bytes());
                buf[16..24].copy_from_slice(&size.to_le_bytes());
                if mem.write_bytes(a1, &buf).is_err() {
                    return SysOutcome::Continue(EFAULT);
                }
            }
            if a0 != 0 {
                if sigs.on_altstack {
                    -1 // EPERM: cannot change it while in use
                } else {
                    match mem.read_bytes(a0, 24) {
                        Ok(b) => {
                            let sp = u64::from_le_bytes(b[0..8].try_into().unwrap());
                            let flags =
                                i32::from_le_bytes(b[8..12].try_into().unwrap());
                            let size =
                                u64::from_le_bytes(b[16..24].try_into().unwrap());
                            if flags & SS_DISABLE != 0 {
                                sigs.altstack = None;
                                0
                            } else if size < 2048 {
                                -12 // ENOMEM: below MINSIGSTKSZ
                            } else {
                                sigs.altstack = Some((sp, size));
                                0
                            }
                        }
                        Err(_) => EFAULT,
                    }
                }
            } else {
                0
            }
        }
        SYS_RSEQ => 0,
        43 | 44 => {
            // statfs(path, buf) / fstatfs(fd, buf): real f_type magic
            // per mount (proc 0x9fa0, sysfs 0x62656572, tmpfs
            // 0x1021994) so tools probing the fs type get truth.
            let guest = if nr == 43 {
                mem.read_cstring(a0, 4096)
                    .map(|b| vfs.guest_abs(-100, &String::from_utf8_lossy(&b)))
                    .unwrap_or_else(|_| "/".to_string())
            } else {
                "/".to_string()
            };
            let (magic, bsize, blocks, bfree) = vfs.statfs_guest(&guest);
            if a1 != 0 {
                let mut buf = [0u8; 120];
                let put = |buf: &mut [u8; 120], off: usize, v: u64| {
                    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
                };
                put(&mut buf, 0, magic);
                put(&mut buf, 8, bsize);
                put(&mut buf, 16, blocks);
                put(&mut buf, 24, bfree);
                put(&mut buf, 32, bfree);
                put(&mut buf, 40, 1_048_576);
                put(&mut buf, 48, 1_048_576);
                put(&mut buf, 64, 255);
                put(&mut buf, 72, bsize);
                match mem.write_bytes(a1, &buf) {
                    Ok(()) => 0,
                    Err(_) => EFAULT,
                }
            } else {
                EFAULT
            }
        }
        SYS_IOCTL => {
            // FIONBIO / FIOCLEX / FIONCLEX apply to any fd;
            // python's socket.setblocking() goes through FIONBIO
            // on its asyncio self-pipe socketpair.
            if matches!(a1, 0x5421 | 0x5451 | 0x5450) {
                if !vfs.has_fd(a0 as i32) {
                    EBADF
                } else if a1 == 0x5421 {
                    match mem.read_u32(a2) {
                        Ok(v) => {
                            vfs.set_nonblock(a0 as i32, v != 0);
                            0
                        }
                        Err(_) => EFAULT,
                    }
                } else {
                    vfs.set_cloexec(a0 as i32, a1 == 0x5451);
                    0
                }
            } else if a1 == FIONREAD && !vfs.is_tty(a0 as i32) {
                if !vfs.has_fd(a0 as i32) {
                    EBADF
                } else {
                    let n = vfs.fd_readable_bytes(a0 as i32);
                    match mem.write_bytes(a2, &n.to_le_bytes()) {
                        Ok(()) => 0,
                        Err(_) => EFAULT,
                    }
                }
            } else if !vfs.is_tty(a0 as i32) {
                ENOTTY
            } else {
                match a1 {
                    TCGETS => {
                        let buf = vfs.tty.termios_to_bytes();
                        match mem.write_bytes(a2, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    TCSETS | TCSETSW | TCSETSF => {
                        match mem.read_bytes(a2, crate::tty::KERNEL_TERMIOS_LEN) {
                            Ok(buf) => {
                                vfs.tty.termios_from_bytes(&buf);
                                0
                            }
                            Err(_) => EFAULT,
                        }
                    }
                    TIOCGWINSZ => {
                        let mut buf = [0u8; 8];
                        buf[0..2].copy_from_slice(&vfs.tty.winsize_rows.to_le_bytes());
                        buf[2..4].copy_from_slice(&vfs.tty.winsize_cols.to_le_bytes());
                        match mem.write_bytes(a2, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    TIOCSWINSZ => match mem.read_bytes(a2, 8) {
                        Ok(b) => {
                            vfs.tty.winsize_rows = u16::from_le_bytes([b[0], b[1]]);
                            vfs.tty.winsize_cols = u16::from_le_bytes([b[2], b[3]]);
                            vfs.pending_signals.push_back(SIGWINCH);
                            0
                        }
                        Err(_) => EFAULT,
                    },
                    // Job-control startup asks who owns the terminal: an
                    // unanswered TIOCGPGRP leaves whatever was in the
                    // caller's buffer (0) there, dash reads a foreign
                    // process group and loops sending itself SIGTTIN
                    // forever — the prompt never appears.
                    TIOCGPGRP => match mem.write_bytes(a2, &vfs.tty.fg_pgrp.to_le_bytes()) {
                        Ok(()) => 0,
                        Err(_) => EFAULT,
                    },
                    TIOCSPGRP => match mem.read_bytes(a2, 4) {
                        Ok(b) => {
                            vfs.tty.fg_pgrp = i32::from_le_bytes(b.try_into().unwrap());
                            0
                        }
                        Err(_) => EFAULT,
                    },
                    FIONREAD => {
                        let n = vfs.tty.readable_len() as i32;
                        match mem.write_bytes(a2, &n.to_le_bytes()) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    // TIOCGPTN: pty index of a master fd, so the
                    // caller can open /dev/pts/<n>. TIOCSPTLCK
                    // (unlockpt) is a no-op: slaves are never locked.
                    0x8004_5430 => match vfs.pty_id(a0 as i32) {
                        Some(id) => match mem.write_bytes(a2, &id.to_le_bytes()) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        },
                        None => ENOTTY,
                    },
                    0x4004_5431 => 0,
                    _ => 0,
                }
            }
        }
        SYS_BRK => mem.brk(a0) as i64,
        SYS_MMAP => {
            const MAP_SHARED: u64 = 0x01;
            const MAP_FIXED: u64 = 0x10;
            const MAP_ANONYMOUS: u64 = 0x20;
            const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
            let prot = Prot::from_linux(a2);
            if a3 & MAP_ANONYMOUS == 0 && (a4 as i64) >= 0 {
                // File-backed: the dynamic loader maps ELF segments this way
                // and expects the file's bytes, not zero pages.
                // Real files load straight into the region
                // (write_from_file); virtual fds keep the copy path.
                let host_file = vfs.clone_file_handle(a4 as i32);
                let data = if host_file.is_some() {
                    Ok(Vec::new())
                } else {
                    vfs.read_at(a4 as i32, a5, a1 as usize)
                };
                match data {
                    Ok(data) => {
                        let addr = if a3 & MAP_FIXED != 0 {
                            // Replacing a range flushes and drops
                            // any shared mapping it held.
                            mem.remove_shared(a0, a1);
                            mem.map_fixed(a0, a1, prot);
                            Some(a0)
                        } else if a0 != 0 {
                            match mem.map_hint(a0, a1, prot) {
                                Some(addr) => Some(addr),
                                None if a3 & MAP_FIXED_NOREPLACE != 0 => None,
                                None => Some(mem.map_anon(a1, prot)),
                            }
                        } else {
                            Some(mem.map_anon(a1, prot))
                        };
                        // No resize to a1: bytes past the file
                        // data are the mapping's zero tail (fresh
                        // or in-place-zeroed by map_fixed), and
                        // zero-filling 1.7 MB to copy over it was
                        // per-spawn waste.
                        match addr {
                            None => -17, // EEXIST (MAP_FIXED_NOREPLACE)
                            Some(addr) => match match &host_file {
                                Some(file) => mem
                                    .write_from_file(addr, file, a5, a1 as usize)
                                    .map(|_| ()),
                                None => mem.write_bytes(addr, &data),
                            } {
                            Ok(()) => {
                                // MAP_SHARED writes must reach the
                                // file (apt's pkgcache): register
                                // the mapping for write-back on
                                // msync/munmap/exit. MAP_PRIVATE
                                // (ELF segments) stays a snapshot.
                                if a3 & MAP_SHARED != 0 && prot.write {
                                    if let Some(file) = vfs.clone_file_handle(a4 as i32) {
                                        mem.add_shared(addr, a1, file, a5);
                                    }
                                }
                                addr as i64
                                }
                                Err(_) => EFAULT,
                            },
                        }
                    }
                    Err(e) => e,
                }
            } else if a0 != 0 && a3 & MAP_FIXED != 0 {
                mem.remove_shared(a0, a1);
                mem.map_fixed(a0, a1, prot);
                a0 as i64
            } else if a0 != 0 {
                // Address hint without MAP_FIXED: honour it when
                // free. Go's arena allocator probes hints and
                // munmaps any other result, so ignoring the hint
                // made it probe the whole address space.
                match mem.map_hint(a0, a1, prot) {
                    Some(addr) => addr as i64,
                    None if a3 & MAP_FIXED_NOREPLACE != 0 => -17, // EEXIST
                    None => mem.map_anon(a1, prot) as i64,
                }
            } else {
                mem.map_anon(a1, prot) as i64
            }
        }
        SYS_MUNMAP => {
            // Unmapping a shared file mapping writes it back.
            mem.remove_shared(a0, a1);
            mem.unmap(a0, a1);
            0
        }
        // mremap(old, old_size, new_size, flags): apt grows its
        // Dynamic MMap package cache this way; ENOSYS here surfaced
        // as "Dynamic MMap ran out of room" at 61% of the list parse.
        // The region model has no in-place growth guarantee, so move:
        // copy the surviving bytes to a fresh mapping and drop the old.
        216 => {
            let (old_addr, old_size, new_size) = (a0, a1, a2);
            if new_size <= old_size {
                old_addr as i64
            } else {
                match mem.read_bytes(old_addr, old_size as usize) {
                    Ok(data) => {
                        let addr = mem.map_anon(new_size, Prot::RW);
                        if mem.write_bytes(addr, &data).is_err() {
                            EFAULT
                        } else {
                            // A shared file mapping follows the
                            // move (apt grows pkgcache.bin this
                            // way); flush happens at the new home.
                            mem.remap_shared(old_addr, addr, new_size);
                            mem.unmap(old_addr, old_size);
                            addr as i64
                        }
                    }
                    Err(_) => EFAULT,
                }
            }
        }
        // msync: write MAP_SHARED file mappings back to disk.
        // This used to be a no-op because file mappings were
        // snapshots, which silently discarded apt's pkgcache:
        // every apt invocation then re-parsed the full Packages
        // index (apt-cache policy alone exceeded 900s).
        227 => {
            mem.flush_shared(a0, a1);
            0
        }
        // grep probes its heap with mincore to see which pages are resident
        // before it decides an allocation succeeded; answering ENOSYS made
        // it report "memory exhausted".
        SYS_MINCORE => {
            let addr = a0;
            let len = a1;
            let pages = ((len + 4095) / 4096).min(4096) as usize;
            let vec = vec![1u8; pages];
            let mut res = 0i64;
            for i in 0..pages {
                let page = addr.wrapping_add((i as u64) * 4096);
                if mem.read_bytes(page, 1).is_err() {
                    // An address range with any unmapped page fails with
                    // ENOMEM. grep's allocator walks down this way until
                    // it finds mapped memory; success everywhere made it
                    // scan the whole address space forever.
                    res = -12;
                    break;
                }
            }
            if res == 0 {
                if mem.write_bytes(a2, &vec).is_err() {
                    res = EFAULT;
                }
            }
            res
        }
        SYS_MADVISE => 0,
        SYS_MPROTECT => {
            mem.protect(a0, a1, Prot::from_linux(a2));
            0
        }
        SYS_SET_TID_ADDRESS => tid as i64,
        SYS_KILL => {
            let target = a0 as i32;
            let sig = a1 as i32;
            if sig == 0 {
                if target == 0 || target == pid || target == -1 {
                    0
                } else {
                    -3
                }
            } else if !(1..=64).contains(&sig) {
                EINVAL
            } else if target == 0 || target == pid || target == -1 || target < 0 {
                // This process is the terminal's only process group, so
                // process-group and self kills both land here. Kills of
                // a child are intercepted by the process loop, which
                // owns the process table.
                vfs.pending_signals.push_back(sig);
                0
            } else {
                -3 // ESRCH: no such guest pid
            }
        }
        // 154 is setpgid on aarch64 (getpgrp is a glibc wrapper over
        // getpgid(0)); answering it with the pgrp made setsid-style
        // session setup in apt/dpkg fail with ENOSYS-adjacent errors.
        SYS_SETPGID => 0,
        // setsid/getsid: one session, led by the terminal process.
        157 => pid as i64,
        156 => pid as i64,
        SYS_GETPGID => match a0 as i32 {
            0 => vfs.tty.fg_pgrp as i64,
            p if p == pid => vfs.tty.fg_pgrp as i64,
            _ => -3,
        },
        // Every process reporting pid 1 breaks temp-name uniqueness,
        // lock files and method bookkeeping in apt/dpkg children.
        SYS_GETPID => pid as i64,
        SYS_GETTID => tid as i64,
        // sched_getaffinity: one CPU. Returning ENOSYS left glibc's
        // thread sizing to guess from a zeroed mask.
        123 => {
            // Kernel returns the size of the mask it wrote (one
            // 64-bit word for one CPU), not the buffer size:
            // returning 128 made glibc count uninitialised bytes
            // beyond the mask as extra CPUs.
            let size = (a1 as usize).min(8);
            let mut mask = vec![0u8; size];
            if !mask.is_empty() {
                mask[0] = 1;
            }
            match mem.write_bytes(a2, &mask) {
                Ok(()) => size as i64,
                Err(_) => EFAULT,
            }
        }
        // sysinfo: uptime and a plausible memory size; glibc and
        // liblzma size thread pools from it.
        179 => {
            let mut st = [0u8; 112];
            let uptime = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            st[0..8].copy_from_slice(&uptime.to_le_bytes());
            // totalram/freeram/sharedram/bufferram at 32..64, mem_unit at 104
            st[32..40].copy_from_slice(&(4u64 << 30).to_le_bytes());
            st[40..48].copy_from_slice(&(2u64 << 30).to_le_bytes());
            st[80..82].copy_from_slice(&1u16.to_le_bytes()); // procs
            st[104..108].copy_from_slice(&1u32.to_le_bytes());
            match mem.write_bytes(a0, &st) {
                Ok(()) => 0,
                Err(_) => EFAULT,
            }
        }
        SYS_GETUID => vfs.ns.user.uid_out(sigs.uid) as i64,
        SYS_GETEUID => vfs.ns.user.uid_out(sigs.euid) as i64,
        SYS_GETGID => vfs.ns.user.gid_out(sigs.gid) as i64,
        SYS_GETEGID => vfs.ns.user.gid_out(sigs.egid) as i64,
        // Credential changes follow Linux rules in the caller's
        // user namespace: ids are given in namespace numbering and
        // must be mapped; CAP_SETUID/CAP_SETGID (effective, in this
        // namespace) allows arbitrary changes, otherwise only
        // ruid/euid/suid (resp. gid) values may be selected.
        // apt drops its method child to _apt and verifies by
        // reading ids back, so they must be tracked truthfully.
        SYS_SETUID => {
            match vfs.ns.user.uid_in(a0 as u32) {
                None => EINVAL,
                Some(kuid) => {
                    if sigs.has_cap(crate::namespace::CAP_SETUID) {
                        sigs.uid = kuid;
                        sigs.euid = kuid;
                        sigs.suid = kuid;
                        sigs.fsuid = kuid;
                        sigs.caps_after_setuid(a0 as u32);
                        0
                    } else if kuid == sigs.uid || kuid == sigs.euid || kuid == sigs.suid {
                        sigs.euid = kuid;
                        sigs.fsuid = kuid;
                        sigs.caps_after_setuid(a0 as u32);
                        0
                    } else {
                        EPERM
                    }
                }
            }
        }
        SYS_SETGID => {
            match vfs.ns.user.gid_in(a0 as u32) {
                None => EINVAL,
                Some(kgid) => {
                    if sigs.has_cap(crate::namespace::CAP_SETGID) {
                        sigs.gid = kgid;
                        sigs.egid = kgid;
                        sigs.sgid = kgid;
                        sigs.fsgid = kgid;
                        0
                    } else if kgid == sigs.gid || kgid == sigs.egid || kgid == sigs.sgid {
                        sigs.egid = kgid;
                        sigs.fsgid = kgid;
                        0
                    } else {
                        EPERM
                    }
                }
            }
        }
        SYS_SETREUID => {
            let r = if a0 as i32 == -1 { None } else { vfs.ns.user.uid_in(a0 as u32) };
            let e = if a1 as i32 == -1 { None } else { vfs.ns.user.uid_in(a1 as u32) };
            if (a0 as i32 != -1 && r.is_none()) || (a1 as i32 != -1 && e.is_none()) {
                EINVAL
            } else if sigs.has_cap(crate::namespace::CAP_SETUID)
                || r.is_none_or(|k| k == sigs.uid || k == sigs.euid)
                    && e.is_none_or(|k| k == sigs.uid || k == sigs.euid || k == sigs.suid)
            {
                if let Some(k) = r {
                    sigs.uid = k;
                }
                if let Some(k) = e {
                    sigs.euid = k;
                    sigs.fsuid = k;
                    // setreuid also sets suid when ruid changes or
                    // euid is set to something other than old ruid.
                    sigs.suid = k;
                }
                0
            } else {
                EPERM
            }
        }
        SYS_SETREGID => {
            let r = if a0 as i32 == -1 { None } else { vfs.ns.user.gid_in(a0 as u32) };
            let e = if a1 as i32 == -1 { None } else { vfs.ns.user.gid_in(a1 as u32) };
            if (a0 as i32 != -1 && r.is_none()) || (a1 as i32 != -1 && e.is_none()) {
                EINVAL
            } else if sigs.has_cap(crate::namespace::CAP_SETGID)
                || r.is_none_or(|k| k == sigs.gid || k == sigs.egid)
                    && e.is_none_or(|k| k == sigs.gid || k == sigs.egid || k == sigs.sgid)
            {
                if let Some(k) = r {
                    sigs.gid = k;
                }
                if let Some(k) = e {
                    sigs.egid = k;
                    sigs.fsgid = k;
                    sigs.sgid = k;
                }
                0
            } else {
                EPERM
            }
        }
        147 => {
            // setresuid(ruid, euid, suid), -1 leaves a field alone.
            let conv = |v: u64| -> Option<Option<u32>> {
                if v as i32 == -1 {
                    Some(None)
                } else {
                    vfs.ns.user.uid_in(v as u32).map(Some)
                }
            };
            match (conv(a0), conv(a1), conv(a2)) {
                (Some(r), Some(e), Some(su)) => {
                    let allowed = sigs.has_cap(crate::namespace::CAP_SETUID)
                        || [r, e, su].iter().all(|v| {
                            v.is_none_or(|k| k == sigs.uid || k == sigs.euid || k == sigs.suid)
                        });
                    if !allowed {
                        EPERM
                    } else {
                        if let Some(k) = r {
                            sigs.uid = k;
                        }
                        if let Some(k) = e {
                            sigs.euid = k;
                            sigs.fsuid = k;
                        }
                        if let Some(k) = su {
                            sigs.suid = k;
                        }
                        0
                    }
                }
                _ => EINVAL,
            }
        }
        149 => {
            // setresgid(rgid, egid, sgid)
            let conv = |v: u64| -> Option<Option<u32>> {
                if v as i32 == -1 {
                    Some(None)
                } else {
                    vfs.ns.user.gid_in(v as u32).map(Some)
                }
            };
            match (conv(a0), conv(a1), conv(a2)) {
                (Some(r), Some(e), Some(sg)) => {
                    let allowed = sigs.has_cap(crate::namespace::CAP_SETGID)
                        || [r, e, sg].iter().all(|v| {
                            v.is_none_or(|k| k == sigs.gid || k == sigs.egid || k == sigs.sgid)
                        });
                    if !allowed {
                        EPERM
                    } else {
                        if let Some(k) = r {
                            sigs.gid = k;
                        }
                        if let Some(k) = e {
                            sigs.egid = k;
                            sigs.fsgid = k;
                        }
                        if let Some(k) = sg {
                            sigs.sgid = k;
                        }
                        0
                    }
                }
                _ => EINVAL,
            }
        }
        SYS_SETFSUID => {
            // Returns the previous fsuid (in namespace numbering).
            let old = vfs.ns.user.uid_out(sigs.fsuid) as i64;
            if a0 as i32 != -1 {
                if let Some(k) = vfs.ns.user.uid_in(a0 as u32) {
                    if sigs.has_cap(crate::namespace::CAP_SETUID)
                        || k == sigs.uid
                        || k == sigs.euid
                        || k == sigs.suid
                        || k == sigs.fsuid
                    {
                        sigs.fsuid = k;
                    }
                }
            }
            old
        }
        SYS_SETFSGID => {
            let old = vfs.ns.user.gid_out(sigs.fsgid) as i64;
            if a0 as i32 != -1 {
                if let Some(k) = vfs.ns.user.gid_in(a0 as u32) {
                    if sigs.has_cap(crate::namespace::CAP_SETGID)
                        || k == sigs.gid
                        || k == sigs.egid
                        || k == sigs.sgid
                        || k == sigs.fsgid
                    {
                        sigs.fsgid = k;
                    }
                }
            }
            old
        }
        SYS_GETGROUPS => {
            let size = a0 as usize;
            if size == 0 {
                sigs.groups.len() as i64
            } else if size < sigs.groups.len() {
                EINVAL
            } else {
                let mut ok = true;
                for (i, g) in sigs.groups.iter().enumerate() {
                    let v = vfs.ns.user.gid_out(*g);
                    if mem.write_u32(a1 + (i as u64) * 4, v).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    sigs.groups.len() as i64
                } else {
                    EFAULT
                }
            }
        }
        SYS_SETGROUPS => {
            let size = a0 as usize;
            if size > 65536 {
                EINVAL
            } else if !sigs.has_cap(crate::namespace::CAP_SETGID)
                || !vfs.ns.user.setgroups_allow()
            {
                // Also denied after setgroups=deny, which is the
                // point of the bwrap gid_map dance.
                EPERM
            } else {
                let mut groups = Vec::new();
                let mut err = 0i64;
                for i in 0..size {
                    match mem.read_u32(a1 + (i as u64) * 4) {
                        Ok(g) => match vfs.ns.user.gid_in(g) {
                            Some(kg) => groups.push(kg),
                            None => {
                                err = EINVAL;
                                break;
                            }
                        },
                        Err(_) => {
                            err = EFAULT;
                            break;
                        }
                    }
                }
                if err != 0 {
                    err
                } else {
                    sigs.groups = groups;
                    0
                }
            }
        }
        SYS_GETRESUID => {
            let _ = mem.write_u32(a0, vfs.ns.user.uid_out(sigs.uid));
            let _ = mem.write_u32(a1, vfs.ns.user.uid_out(sigs.euid));
            let _ = mem.write_u32(a2, vfs.ns.user.uid_out(sigs.suid));
            0
        }
        SYS_GETRESGID => {
            let _ = mem.write_u32(a0, vfs.ns.user.gid_out(sigs.gid));
            let _ = mem.write_u32(a1, vfs.ns.user.gid_out(sigs.egid));
            let _ = mem.write_u32(a2, vfs.ns.user.gid_out(sigs.sgid));
            0
        }
        SYS_UMASK => 0o022,
        // fsync/fdatasync/sync/syncfs: host writes are already
        // visible to every guest process; durability is the host
        // filesystem's business. ENOSYS here aborted dpkg with
        // "unable to sync new file '/var/lib/dpkg/status-new'".
        81 | 82 | 83 | 267 => 0,
        // flock: single guest, locks always succeed.
        32 => 0,
        // sched_yield: cooperative scheduler, nothing to yield to
        // inside one slice. nanosleep/clock_nanosleep (101/115)
        // are intercepted by the process loop, which really waits.
        124 => 0,
        SYS_UNAME => {
            write_uts_field(mem, a0, 0, "Linux");
            write_uts_field(mem, a0, 65, &vfs.hostname());
            write_uts_field(mem, a0, 130, "6.1.0-aixodia");
            write_uts_field(mem, a0, 195, "#1 SMP PREEMPT");
            write_uts_field(mem, a0, 260, "aarch64");
            0
        }
        SYS_GETRANDOM => {
            let len = (a1 as usize).min(4096);
            let mut buf = vec![0u8; len];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((i as u64)
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407)
                    >> 32) as u8;
            }
            match mem.write_bytes(a0, &buf) {
                Ok(()) => len as i64,
                Err(_) => EFAULT,
            }
        }
        // mount(source, target, fstype, flags, data) = 40,
        // umount2(target, flags) = 39. Backed by the mount table in
        // procfs.rs; unsupported fstypes answer ENODEV there.
        40 => {
            let source = if a0 != 0 {
                mem.read_cstring(a0, 4096)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let target = mem.read_cstring(a1, 4096).ok();
            let fstype = if a2 != 0 {
                mem.read_cstring(a2, 256)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let data = if a4 != 0 {
                mem.read_cstring(a4, 4096)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
            match target {
                Some(t) => {
                    let r = vfs.mount_guest(
                    &source,
                    &String::from_utf8_lossy(&t),
                    &fstype,
                    a3,
                    &data,
                    );
                    if std::env::var_os("AIXODIA_TRACE").is_some() {
                        eprintln!("[mount] src={source:?} tgt={:?} fs={fstype:?} flags={a3:#x} -> {r}", String::from_utf8_lossy(&t));
                    }
                    r
                }
                None => EFAULT,
            }
            }
        }
        39 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
                match mem.read_cstring(a0, 4096) {
                    Ok(b) => vfs.umount_guest(&String::from_utf8_lossy(&b), a1),
                    Err(_) => EFAULT,
                }
            }
        }
        // unshare(flags) = 97. A new user namespace needs no
        // privilege and grants CAP_SYS_ADMIN inside itself, which
        // then authorises the other namespaces in the same call
        // (the bwrap combination); without it, CAP_SYS_ADMIN in
        // the current user namespace is required.
        97 => {
            use crate::namespace::{CLONE_NEWUSER, NS_FLAGS};
            if a0 & !NS_FLAGS != 0 {
                EINVAL
            } else if a0 & !CLONE_NEWUSER != 0
                && a0 & CLONE_NEWUSER == 0
                && !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN)
            {
                EPERM
            } else {
                let r = vfs.unshare(a0);
                if r == 0 && a0 & CLONE_NEWUSER != 0 {
                    sigs.enter_user_ns();
                }
                r
            }
        }
        // setns(fd, nstype) = 268: adopt the namespace behind an
        // ns fd. Requires CAP_SYS_ADMIN in the current user
        // namespace (or in the target user namespace itself).
        268 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
                match vfs.setns(a0 as i32, a1) {
                    Ok(kind) => {
                        if kind == crate::namespace::NsKind::User {
                            sigs.enter_user_ns();
                        }
                        0
                    }
                    Err(e) => e,
                }
            }
        }
        // chroot(path) = 51: re-root at a host-backed directory.
        51 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_CHROOT) {
                EPERM
            } else {
                match mem.read_cstring(a0, 4096) {
                    Ok(b) => vfs.chroot_guest(&String::from_utf8_lossy(&b)),
                    Err(_) => EFAULT,
                }
            }
        }
        // pivot_root(new_root, put_old) = 41.
        41 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
                match (mem.read_cstring(a0, 4096), mem.read_cstring(a1, 4096)) {
                    (Ok(n), Ok(o)) => vfs.pivot_root_guest(
                        &String::from_utf8_lossy(&n),
                        &String::from_utf8_lossy(&o),
                    ),
                    _ => EFAULT,
                }
            }
        }
        // sethostname(name, len) = 161, setdomainname = 162.
        161 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
                match mem.read_bytes(a0, (a1 as usize).min(65)) {
                    Ok(b) => vfs.set_hostname(&String::from_utf8_lossy(&b)),
                    Err(_) => EFAULT,
                }
            }
        }
        162 => {
            if !sigs.has_cap(crate::namespace::CAP_SYS_ADMIN) {
                EPERM
            } else {
                match mem.read_bytes(a0, (a1 as usize).min(65)) {
                    Ok(b) => vfs.set_domainname(&String::from_utf8_lossy(&b)),
                    Err(_) => EFAULT,
                }
            }
        }
        // ---- epoll / eventfd / timerfd / signalfd / inotify ----
        // libuv's loop is built on these; ENOSYS on epoll_create1
        // aborted node in uv_loop_init before any JS ran.
        19 => vfs.eventfd(a0 as u32, a1 as i32),
        20 => vfs.epoll_create(a0 as i32),
        21 => {
            // epoll_ctl(epfd, op, fd, event*); event is
            // { u32 events; u64 data } at offsets 0/8 on aarch64,
            // and may be NULL for EPOLL_CTL_DEL.
            let (events, data) = if a3 != 0 {
                match (mem.read_u32(a3), mem.read_u64(a3 + 8)) {
                    (Ok(e), Ok(d)) => (e, d),
                    _ => return SysOutcome::Continue(EFAULT),
                }
            } else if a1 == 2 {
                (0, 0)
            } else {
                return SysOutcome::Continue(EFAULT);
            };
            let r = vfs.epoll_ctl(a0 as i32, a1 as i32, a2 as i32, events, data);
            if std::env::var_os("AIXODIA_TRACE").is_some() {
                eprintln!("[epoll_ctl] epfd={} op={} fd={} events={:#x} data={:#x} -> {r}", a0, a1, a2, events, data);
            }
            r
        }
        22 | 441 => {
            // epoll_pwait(epfd, events, maxevents, timeout_ms,
            // sigmask, sigsetsize) and epoll_pwait2 (441, timeout
            // is a timespec*). Blocking reuses the ppoll wait
            // state so timeouts expire and handlers interrupt.
            let maxevents = a2 as i64;
            if maxevents <= 0 {
                sigs.poll_finish();
                return SysOutcome::Continue(EINVAL);
            }
            if a1 == 0 {
                sigs.poll_finish();
                return SysOutcome::Continue(EFAULT);
            }
            match vfs.epoll_collect(a0 as i32, maxevents as usize) {
                Err(e) => {
                    sigs.poll_finish();
                    e
                }
                Ok(ready) if !ready.is_empty() => {
                    if std::env::var_os("AIXODIA_TRACE").is_some() {
                        eprintln!("[epoll_wait] epfd={} ready={ready:?}", a0);
                    }
                    if sigs.poll_interrupted {
                        sigs.poll_finish().unwrap()
                    } else {
                        sigs.poll_finish();
                        let mut written = 0i64;
                        for (events, data) in &ready {
                            let at = a1 + (written as u64) * 16;
                            if mem.write_u32(at, *events).is_err()
                                || mem.write_u64(at + 8, *data).is_err()
                            {
                                return SysOutcome::Continue(EFAULT);
                            }
                            written += 1;
                        }
                        written
                    }
                }
                Ok(_) => {
                    if std::env::var_os("AIXODIA_TRACE").is_some() && sigs.poll_wait.is_none() {
                        eprintln!(
                            "[epoll_wait] pid={pid} epfd={} a3={} interests={:?}",
                            a0,
                            a3 as i64,
                            vfs.epoll_debug(a0 as i32)
                        );
                    }
                    if sigs.poll_interrupted {
                        sigs.poll_finish().unwrap()
                    } else {
                        let timeout = if nr == 22 {
                            match a3 as i64 {
                                t if t < 0 => None,
                                t => Some(std::time::Duration::from_millis(t as u64)),
                            }
                        } else if a3 == 0 {
                            None
                        } else if let Ok(t) = mem.read_bytes(a3, 16) {
                            let sec = i64::from_le_bytes(t[0..8].try_into().unwrap());
                            let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap());
                            if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
                                sigs.poll_finish();
                                return SysOutcome::Continue(EINVAL);
                            }
                            Some(std::time::Duration::new(sec as u64, nsec as u32))
                        } else {
                            sigs.poll_finish();
                            return SysOutcome::Continue(EFAULT);
                        };
                        let (mask_ptr, mask_size) = if nr == 22 { (a4, a5) } else { (a4, a5) };
                        let mask = if mask_ptr != 0 && mask_size == 8 {
                            mem.read_u64(mask_ptr).ok()
                        } else {
                            None
                        };
                        sigs.poll_install_mask(mask);
                        let key = nr ^ a0.rotate_left(19) ^ a1.rotate_left(37)
                            ^ timeout.map(|d| d.as_nanos() as u64).unwrap_or(u64::MAX);
                        let ret = sigs.poll_block(key, timeout);
                        if ret != WOULD_BLOCK {
                            sigs.poll_finish();
                        }
                        ret
                    }
                }
            }
        }
        26 => vfs.inotify_init(a0 as i32),
        27 => match mem.read_cstring(a1, 4096) {
            Ok(b) => vfs.inotify_add_watch(
                a0 as i32,
                &String::from_utf8_lossy(&b),
                a2 as u32,
            ),
            Err(_) => EFAULT,
        },
        28 => vfs.inotify_rm_watch(a0 as i32, a1 as i32),
        74 => {
            // signalfd4(fd, mask*, sigsetsize, flags)
            if a2 != 8 {
                EINVAL
            } else {
                match mem.read_u64(a1) {
                    Ok(mask) => vfs.signalfd(a0 as i32, mask, a3 as i32),
                    Err(_) => EFAULT,
                }
            }
        }
        85 => vfs.timerfd_create(a0 as i32, a1 as i32),
        86 => {
            // timerfd_settime(fd, flags, new*, old*)
            let rd = |ptr: u64, off: u64| mem.read_u64(ptr + off).unwrap_or(0) as i64;
            if a2 == 0 {
                EFAULT
            } else {
                let interval = (rd(a2, 0), rd(a2, 8));
                let value = (rd(a2, 16), rd(a2, 24));
                match vfs.timerfd_settime(a0 as i32, a1 as i32, interval, value) {
                    Ok(old) => {
                        if a3 != 0 {
                            let _ = mem.write_u64(a3, old.0 .0 as u64);
                            let _ = mem.write_u64(a3 + 8, old.0 .1 as u64);
                            let _ = mem.write_u64(a3 + 16, old.1 .0 as u64);
                            let _ = mem.write_u64(a3 + 24, old.1 .1 as u64);
                        }
                        0
                    }
                    Err(e) => e,
                }
            }
        }
        87 => match vfs.timerfd_gettime(a0 as i32) {
            Ok(cur) => {
                if a1 != 0 {
                    let _ = mem.write_u64(a1, cur.0 .0 as u64);
                    let _ = mem.write_u64(a1 + 8, cur.0 .1 as u64);
                    let _ = mem.write_u64(a1 + 16, cur.1 .0 as u64);
                    let _ = mem.write_u64(a1 + 24, cur.1 .1 as u64);
                }
                0
            }
            Err(e) => e,
        },
        // capget(90)/capset(91): header { u32 version; int pid },
        // data is two cap_user_data { effective, permitted,
        // inheritable } u32 triples. Real sets are reported and
        // capset enforces the kernel subset rules. An unknown
        // version writes back the preferred one and fails EINVAL,
        // which is how libcap probes.
        90 | 91 => {
            const CAP_VERSION_3: u32 = 0x2008_0522;
            match mem.read_u32(a0) {
                Ok(v) if v == CAP_VERSION_3 || v == 0x2007_1026 || v == 0x1998_0330 => {
                    let target_pid = mem.read_u32(a0 + 4).unwrap_or(0) as i32;
                    if target_pid != 0 && target_pid != pid {
                        // Other processes' caps are not ours to
                        // read/write without ptrace access.
                        return SysOutcome::Continue(EPERM);
                    }
                    if a1 == 0 {
                        return SysOutcome::Continue(EFAULT);
                    }
                    if nr == 90 {
                        let mut buf = [0u8; 24];
                        let put = |buf: &mut [u8; 24], off: usize, v: u64| {
                            buf[off..off + 4].copy_from_slice(&(v as u32).to_le_bytes());
                            buf[off + 12..off + 16]
                                .copy_from_slice(&((v >> 32) as u32).to_le_bytes());
                        };
                        put(&mut buf, 0, sigs.cap_eff);
                        put(&mut buf, 4, sigs.cap_prm);
                        put(&mut buf, 8, sigs.cap_inh);
                        match mem.write_bytes(a1, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    } else {
                        let Ok(buf) = mem.read_bytes(a1, 24) else {
                            return SysOutcome::Continue(EFAULT);
                        };
                        let get = |off: usize| -> u64 {
                            let lo = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
                            let hi = u32::from_le_bytes(
                                buf[off + 12..off + 16].try_into().unwrap(),
                            );
                            lo as u64 | (hi as u64) << 32
                        };
                        let (eff, prm, inh) = (get(0), get(4), get(8));
                        // Kernel rules: new permitted/inheritable
                        // must be subsets of current permitted
                        // (inheritable may also draw on current
                        // inheritable), effective subset of new
                        // permitted, nothing outside the bounding
                        // set may be raised into inheritable.
                        if prm & !sigs.cap_prm != 0
                            || eff & !prm != 0
                            || inh & !(sigs.cap_prm | sigs.cap_inh) != 0
                            || inh & !sigs.cap_bnd != 0 && inh & !sigs.cap_inh != 0
                        {
                            EPERM
                        } else {
                            sigs.cap_eff = eff & crate::namespace::CAP_FULL;
                            sigs.cap_prm = prm & crate::namespace::CAP_FULL;
                            sigs.cap_inh = inh & crate::namespace::CAP_FULL;
                            sigs.cap_amb &= sigs.cap_prm & sigs.cap_inh;
                            0
                        }
                    }
                }
                Ok(_) => {
                    let _ = mem.write_u32(a0, CAP_VERSION_3);
                    EINVAL
                }
                Err(_) => EFAULT,
            }
        }
        // clock_getres(114): host resolution for the requested clock.
        114 => {
            #[repr(C)]
            struct Timespec {
                sec: i64,
                nsec: i64,
            }
            extern "C" {
                fn clock_getres(clockid: i32, tp: *mut Timespec) -> i32;
            }
            let mut ts = Timespec { sec: 0, nsec: 1 };
            let rc = unsafe { clock_getres(a0 as i32, &mut ts) };
            if rc != 0 {
                EINVAL
            } else {
                if a1 != 0 {
                    let _ = mem.write_u64(a1, ts.sec as u64);
                    let _ = mem.write_u64(a1 + 8, ts.nsec as u64);
                }
                0
            }
        }
        // getcpu(168): one guest CPU on node 0.
        168 => {
            if a0 != 0 {
                let _ = mem.write_u32(a0, 0);
            }
            if a1 != 0 {
                let _ = mem.write_u32(a1, 0);
            }
            0
        }
        279 => match mem.read_cstring(a0, 256) {
            Ok(b) => vfs.memfd_create(&String::from_utf8_lossy(&b), a1 as i32),
            Err(_) => EFAULT,
        },
        // membarrier(283): QUERY reports no supported commands so
        // callers take their fallback path; anything else EINVAL.
        283 => {
            if a0 == 0 {
                0
            } else {
                EINVAL
            }
        }
        // preadv(69)/pwritev(70)/preadv2(286)/pwritev2(287):
        // positional iovec IO; the v2 flags (RWF_*) do not change
        // semantics for regular files here.
        69 | 286 => {
            let mut total = 0i64;
            let mut off = a3;
            for i in 0..a2 {
                let iov = a1 + i * 16;
                let (Ok(base), Ok(len)) = (mem.read_u64(iov), mem.read_u64(iov + 8)) else {
                    return SysOutcome::Continue(EFAULT);
                };
                if len == 0 {
                    continue;
                }
                match vfs.read_at(a0 as i32, off, len as usize) {
                    Ok(data) => {
                        if mem.write_bytes(base, &data).is_err() {
                            return SysOutcome::Continue(EFAULT);
                        }
                        total += data.len() as i64;
                        off += data.len() as u64;
                        if (data.len() as u64) < len {
                            break;
                        }
                    }
                    Err(e) => {
                        if total > 0 {
                            break;
                        }
                        return SysOutcome::Continue(e);
                    }
                }
            }
            total
        }
        70 | 287 => {
            let mut total = 0i64;
            let mut off = a3;
            for i in 0..a2 {
                let iov = a1 + i * 16;
                let (Ok(base), Ok(len)) = (mem.read_u64(iov), mem.read_u64(iov + 8)) else {
                    return SysOutcome::Continue(EFAULT);
                };
                if len == 0 {
                    continue;
                }
                match mem.read_bytes(base, len as usize) {
                    Ok(data) => {
                        let w = vfs.write_at(a0 as i32, off, &data);
                        if w < 0 {
                            if total > 0 {
                                break;
                            }
                            return SysOutcome::Continue(w);
                        }
                        total += w;
                        off += w as u64;
                    }
                    Err(_) => return SysOutcome::Continue(EFAULT),
                }
            }
            total
        }
        // copy_file_range(285): positional copy between regular
        // files (node fs.copyFile and coreutils cp probe this).
        285 => {
            // NULL offset pointers mean "use and advance the file
            // position". Treating NULL as offset 0 made coreutils
            // cp copy the first chunk forever (base-files
            // postinst `cp -p info.dir` looped writing gigabytes
            // during guest apt install gcc).
            let in_off = if a1 != 0 { mem.read_u64(a1).unwrap_or(0) } else { 0 };
            let out_off = if a3 != 0 { mem.read_u64(a3).unwrap_or(0) } else { 0 };
            let chunk = (a4 as usize).min(1 << 20);
            let read_res = if a1 != 0 {
                vfs.read_at(a0 as i32, in_off, chunk)
            } else {
                vfs.read(a0 as i32, chunk)
            };
            match read_res {
                Ok(data) => {
                    if data.is_empty() {
                        0
                    } else {
                        let w = if a3 != 0 {
                            vfs.write_at(a2 as i32, out_off, &data)
                        } else {
                            vfs.write(a2 as i32, &data)
                        };
                        if w > 0 {
                            if a1 != 0 {
                                let _ = mem.write_u64(a1, in_off + w as u64);
                            }
                            if a3 != 0 {
                                let _ = mem.write_u64(a3, out_off + w as u64);
                            }
                        }
                        w
                    }
                }
                Err(e) => e,
            }
        }
        // seccomp(operation, flags, args)
        277 => match a0 {
            crate::seccomp::SECCOMP_SET_MODE_STRICT => {
                install_seccomp(mem, sigs, 1, a1, 0)
            }
            crate::seccomp::SECCOMP_SET_MODE_FILTER => {
                install_seccomp(mem, sigs, 2, a1, a2)
            }
            crate::seccomp::SECCOMP_GET_ACTION_AVAIL => {
                // args points at a u32 action; 0 if available.
                match mem.read_u32(a2) {
                    Ok(action) => match action & 0xffff_0000 {
                        0x8000_0000 | 0x0000_0000 | 0x0003_0000 | 0x0005_0000
                        | 0x7ffc_0000 | 0x7fff_0000 => 0,
                        _ => -95, // EOPNOTSUPP
                    },
                    Err(_) => EFAULT,
                }
            }
            _ => EINVAL,
        },

        // ---- SysV IPC (per IPC namespace) ----
        // msgget(186) msgsnd(187) msgrcv(188) msgctl(189)
        // semget(190) semctl(191) semtimedop(192) semop(193)
        // shmget(194) shmctl(195) shmat(196) shmdt(197)
        186 | 190 | 194 => {
            let key = a0 as i32;
            let size_or_nsems = a1 as usize;
            let flags = a2 as i32;
            let create = flags & 0o1000 != 0;
            let excl = flags & 0o2000 != 0;
            let mode = (flags & 0o777) as u32;
            let mut state = vfs.ns.ipc.state.borrow_mut();
            macro_rules! get_or_create {
                ($map:ident, $make:expr) => {{
                    let existing = if key == 0 {
                        None
                    } else {
                        state.$map.iter().find(|(_, o)| o.key == key).map(|(id, _)| *id)
                    };
                    match existing {
                        Some(_) if create && excl => -17, // EEXIST
                        Some(id) => id as i64,
                        None if !create && key != 0 => ENOENT,
                        None => {
                            let id = state.alloc_id();
                            let obj = $make;
                            state.$map.insert(id, obj);
                            id as i64
                        }
                    }
                }};
            }
            match nr {
                186 => get_or_create!(msg, crate::namespace::MsgQueue {
                    key,
                    mode,
                    messages: Default::default(),
                }),
                190 => {
                    if size_or_nsems == 0 || size_or_nsems > 250 {
                        EINVAL
                    } else {
                        get_or_create!(sem, crate::namespace::SemSet {
                            key,
                            values: vec![0; size_or_nsems],
                            mode,
                        })
                    }
                }
                _ => {
                    if size_or_nsems == 0 {
                        EINVAL
                    } else {
                        // Existing segment smaller than requested
                        // size is EINVAL on Linux.
                        let too_small = key != 0
                            && state
                                .shm
                                .values()
                                .any(|o| o.key == key && o.size < size_or_nsems);
                        if too_small {
                            EINVAL
                        } else {
                            get_or_create!(shm, {
                                let id_hint = state.next_id + 1;
                                let path = std::env::temp_dir().join(format!(
                                    "aixodia-shm-{}-{}-{}",
                                    std::process::id(),
                                    vfs.ns.ipc.id,
                                    id_hint
                                ));
                                let f = std::fs::OpenOptions::new()
                                    .read(true)
                                    .write(true)
                                    .create(true)
                                    .truncate(true)
                                    .open(&path);
                                match f {
                                    Ok(f) => {
                                        let _ = f.set_len(size_or_nsems as u64);
                                    }
                                    Err(_) => {}
                                }
                                crate::namespace::ShmSeg {
                                    key,
                                    size: size_or_nsems,
                                    path,
                                    mode,
                                    nattch: 0,
                                    marked_rm: false,
                                    cpid: pid,
                                    lpid: 0,
                                }
                            })
                        }
                    }
                }
            }
        }
        189 => {
            // msgsnd (aarch64: msgctl=187, msgrcv=188, msgsnd=189)(id, msgp{long mtype; char mtext[]}, msgsz, flags)
            let mtype = mem.read_u64(a1).unwrap_or(0) as i64;
            if mtype < 1 {
                EINVAL
            } else {
                match mem.read_bytes(a1 + 8, a2 as usize) {
                    Ok(data) => {
                        let mut state = vfs.ns.ipc.state.borrow_mut();
                        match state.msg.get_mut(&(a0 as i32)) {
                            Some(q) => {
                                q.messages.push_back((mtype, data));
                                0
                            }
                            None => EINVAL,
                        }
                    }
                    Err(_) => EFAULT,
                }
            }
        }
        188 => {
            // msgrcv(id, msgp, msgsz, msgtyp, flags)
            let msgtyp = a3 as i64;
            let nowait = a4 & 0o4000 != 0;
            let noerror = a4 & 0o10000 != 0;
            let mut state = vfs.ns.ipc.state.borrow_mut();
            let Some(q) = state.msg.get_mut(&(a0 as i32)) else {
                return SysOutcome::Continue(EINVAL);
            };
            let pos = if msgtyp == 0 {
                if q.messages.is_empty() { None } else { Some(0) }
            } else if msgtyp > 0 {
                q.messages.iter().position(|(t, _)| *t == msgtyp)
            } else {
                // Lowest type <= |msgtyp|.
                let limit = -msgtyp;
                q.messages
                    .iter()
                    .enumerate()
                    .filter(|(_, (t, _))| *t <= limit)
                    .min_by_key(|(_, (t, _))| *t)
                    .map(|(i, _)| i)
            };
            match pos {
                None => {
                    if nowait {
                        -11 // EAGAIN
                    } else {
                        WOULD_BLOCK
                    }
                }
                Some(i) => {
                    if q.messages[i].1.len() > a2 as usize && !noerror {
                        -7 // E2BIG, message stays queued
                    } else {
                        let (t, data) = q.messages.remove(i).unwrap();
                        let n = data.len().min(a2 as usize);
                        let _ = mem.write_u64(a1, t as u64);
                        let _ = mem.write_bytes(a1 + 8, &data[..n]);
                        n as i64
                    }
                }
            }
        }

        191 => {
            // semctl(id, semnum, cmd, arg)
            let semnum = a1 as usize;
            // glibc adds IPC_64 (0x100) to ctl commands.
            let cmd = (a2 as i32) & !0x100;
            let mut state = vfs.ns.ipc.state.borrow_mut();
            match cmd {
                0 => {
                    if state.sem.remove(&(a0 as i32)).is_some() { 0 } else { EINVAL }
                }
                12 => state // GETVAL
                    .sem
                    .get(&(a0 as i32))
                    .and_then(|s| s.values.get(semnum))
                    .map(|v| *v as i64)
                    .unwrap_or(EINVAL),
                16 => match state.sem.get_mut(&(a0 as i32)) {
                    // SETVAL: arg is int value in a3
                    Some(s) if semnum < s.values.len() => {
                        s.values[semnum] = a3 as i32;
                        0
                    }
                    _ => EINVAL,
                },
                13 => match state.sem.get(&(a0 as i32)) {
                    // GETALL: u16 array at a3
                    Some(s) => {
                        let mut buf = Vec::new();
                        for v in &s.values {
                            buf.extend_from_slice(&(*v as u16).to_le_bytes());
                        }
                        match mem.write_bytes(a3, &buf) {
                            Ok(()) => 0,
                            Err(_) => EFAULT,
                        }
                    }
                    None => EINVAL,
                },
                17 => match state.sem.get_mut(&(a0 as i32)) {
                    // SETALL
                    Some(s) => {
                        let n = s.values.len();
                        match mem.read_bytes(a3, n * 2) {
                            Ok(b) => {
                                for i in 0..n {
                                    s.values[i] =
                                        u16::from_le_bytes(b[i * 2..i * 2 + 2].try_into().unwrap())
                                            as i32;
                                }
                                0
                            }
                            Err(_) => EFAULT,
                        }
                    }
                    None => EINVAL,
                },
                2 | 1 => {
                    if state.sem.contains_key(&(a0 as i32)) {
                        if cmd == 2 && a3 != 0 {
                            let _ = mem.write_bytes(a3, &[0u8; 96]);
                        }
                        0
                    } else {
                        EINVAL
                    }
                }
                11 | 14 | 15 => 0, // GETPID/GETNCNT/GETZCNT
                _ => EINVAL,
            }
        }
        187 | 195 => {
            // msgctl/shmctl(id, cmd, buf); glibc adds IPC_64.
            let cmd = (a1 as i32) & !0x100;
            let mut state = vfs.ns.ipc.state.borrow_mut();
            match (nr, cmd) {
                (187, 0) => {
                    if state.msg.remove(&(a0 as i32)).is_some() { 0 } else { EINVAL }
                }
                (195, 0) => {
                    // IPC_RMID: mark; segment dies at last detach.
                    match state.shm.get_mut(&(a0 as i32)) {
                        Some(seg) => {
                            seg.marked_rm = true;
                            seg.key = 0;
                            if seg.nattch == 0 {
                                let path = seg.path.clone();
                                state.shm.remove(&(a0 as i32));
                                let _ = std::fs::remove_file(path);
                            }
                            0
                        }
                        None => EINVAL,
                    }
                }
                (195, 2) => {
                    // IPC_STAT into struct shmid_ds (approx layout:
                    // ipc_perm 48B, segsz@48, atime/dtime/ctime,
                    // cpid@80, lpid@84, nattch@88).
                    match state.shm.get(&(a0 as i32)) {
                        Some(seg) => {
                            let mut buf = [0u8; 112];
                            buf[0..4].copy_from_slice(&seg.key.to_le_bytes());
                            buf[16..20].copy_from_slice(&seg.mode.to_le_bytes());
                            buf[48..56].copy_from_slice(&(seg.size as u64).to_le_bytes());
                            buf[80..84].copy_from_slice(&seg.cpid.to_le_bytes());
                            buf[84..88].copy_from_slice(&seg.lpid.to_le_bytes());
                            buf[88..96].copy_from_slice(&(seg.nattch as u64).to_le_bytes());
                            match mem.write_bytes(a2, &buf) {
                                Ok(()) => 0,
                                Err(_) => EFAULT,
                            }
                        }
                        None => EINVAL,
                    }
                }
                (187, 2) | (187, 1) | (195, 1) => {
                    // IPC_STAT/IPC_SET for msg/sem: zeroed ds is
                    // enough for callers checking existence.
                    let exists = match nr {
                        187 => state.msg.contains_key(&(a0 as i32)),
                        _ => state.shm.contains_key(&(a0 as i32)),
                    };
                    if !exists {
                        EINVAL
                    } else if cmd == 2 && a2 != 0 {
                        let _ = mem.write_bytes(a2, &[0u8; 96]);
                        0
                    } else {
                        0
                    }
                }
                _ => EINVAL,
            }
        }
        192 | 193 => {
            // semop/semtimedop(id, sops, nsops[, timeout])
            let nsops = a2 as usize;
            let mut ops = Vec::new();
            for i in 0..nsops.min(64) {
                let at = a1 + (i as u64) * 6;
                let Ok(b) = mem.read_bytes(at, 6) else {
                    return SysOutcome::Continue(EFAULT);
                };
                ops.push((
                    u16::from_le_bytes(b[0..2].try_into().unwrap()) as usize,
                    i16::from_le_bytes(b[2..4].try_into().unwrap()) as i32,
                    i16::from_le_bytes(b[4..6].try_into().unwrap()) as i32,
                ));
            }
            let mut state = vfs.ns.ipc.state.borrow_mut();
            let Some(set) = state.sem.get_mut(&(a0 as i32)) else {
                return SysOutcome::Continue(EINVAL);
            };
            if ops.iter().any(|(num, _, _)| *num >= set.values.len()) {
                EINVAL
            } else {
                // Atomic check: simulate, apply only if all pass.
                let mut sim = set.values.clone();
                let mut blocked = false;
                for (num, op, _flg) in &ops {
                    if *op > 0 {
                        sim[*num] += op;
                    } else if *op < 0 {
                        if sim[*num] + op < 0 {
                            blocked = true;
                        } else {
                            sim[*num] += op;
                        }
                    } else if sim[*num] != 0 {
                        blocked = true;
                    }
                }
                if blocked {
                    if ops.iter().any(|(_, _, flg)| flg & 0o4000 != 0) {
                        -11 // EAGAIN (IPC_NOWAIT)
                    } else {
                        WOULD_BLOCK
                    }
                } else {
                    set.values = sim;
                    0
                }
            }
        }
        196 => {
            // shmat(id, addr, flags) -> guest address
            let (path, size) = {
                let mut state = vfs.ns.ipc.state.borrow_mut();
                match state.shm.get_mut(&(a0 as i32)) {
                    Some(seg) => {
                        seg.nattch += 1;
                        seg.lpid = pid;
                        (seg.path.clone(), seg.size)
                    }
                    None => return SysOutcome::Continue(EINVAL),
                }
            };
            let len = (size as u64 + 4095) & !4095;
            let addr = if a1 != 0 {
                a1 & !4095
            } else {
                mem.map_anon(len, crate::memory::Prot::RW)
            };
            if addr == 0 {
                EINVAL
            } else {
                mem.map_fixed(addr, len, crate::memory::Prot::RW);
                match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
                    Ok(f) => {
                        mem.add_shared(addr, len, f, 0);
                        mem.sync_shared();
                        sigs.shm_attachments.push((addr, len, a0 as i32));
                        addr as i64
                    }
                    Err(_) => EINVAL,
                }
            }
        }
        197 => {
            // shmdt(addr)
            let pos = sigs.shm_attachments.iter().position(|(addr, _, _)| *addr == a0);
            match pos {
                Some(i) => {
                    let (addr, len, id) = sigs.shm_attachments.remove(i);
                    mem.sync_shared();
                    mem.remove_shared(addr, len);
                    mem.unmap(addr, len);
                    let mut state = vfs.ns.ipc.state.borrow_mut();
                    if let Some(seg) = state.shm.get_mut(&id) {
                        seg.nattch = seg.nattch.saturating_sub(1);
                        seg.lpid = pid;
                        if seg.marked_rm && seg.nattch == 0 {
                            let path = seg.path.clone();
                            state.shm.remove(&id);
                            let _ = std::fs::remove_file(path);
                        }
                    }
                    0
                }
                None => EINVAL,
            }
        }
        // landlock_*(444-446), io_uring (425-427): not
        // implemented, ENOSYS is the honest fallback answer.
        // SysV IPC (186-197) is implemented below via vfs IPC ns.
        444 | 445 | 446 | 425 | 426 | 427 => ENOSYS,
        _ => {
            let _ = (EBADF, EINVAL);
            ENOSYS
        }
    };
    SysOutcome::Continue(ret)
}
