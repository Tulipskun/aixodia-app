use std::collections::BTreeMap;

use crate::cpu::Cpu;
use crate::memory::{GuestMemory, Prot};
use crate::tty::SIGWINCH;
use crate::vfs::{Vfs, EBADF, EINVAL};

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
pub const SYS_OPENAT: u64 = 56;
pub const SYS_CLOSE: u64 = 57;
pub const SYS_LSEEK: u64 = 62;
pub const SYS_GETDENTS64: u64 = 61;
pub const SYS_READ: u64 = 63;
pub const SYS_WRITE: u64 = 64;
pub const SYS_WRITEV: u64 = 66;
pub const SYS_EXIT: u64 = 93;
pub const SYS_EXIT_GROUP: u64 = 94;
pub const SYS_SET_TID_ADDRESS: u64 = 96;
pub const SYS_KILL: u64 = 129;
pub const SYS_GETPGRP: u64 = 154;
pub const SYS_GETPGID: u64 = 155;
pub const SYS_UNAME: u64 = 160;
pub const SYS_GETPID: u64 = 172;
pub const SYS_GETUID: u64 = 174;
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
const EFAULT: i64 = -14;
const ENOTTY: i64 = -25;

/// Returned by a syscall that must wait for data or a child: the process
/// loop rewinds pc and lets the scheduler run someone else.
pub const WOULD_BLOCK: i64 = i64::MIN + 2;

pub enum SysOutcome {
    Continue(i64),
    Exit(i32),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SigAction {
    pub handler: u64, // 0 = SIG_DFL, 1 = SIG_IGN, else guest address
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

#[derive(Debug, Default)]
pub struct SigState {
    pub handlers: BTreeMap<i32, SigAction>,
    pub blocked: u64,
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

pub fn dispatch(
    cpu: &Cpu,
    mem: &mut GuestMemory,
    vfs: &mut Vfs,
    sigs: &mut SigState,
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
        SYS_READ => match vfs.read(a0 as i32, a2 as usize) {
            Ok(data) => match mem.write_bytes(a1, &data) {
                Ok(()) => data.len() as i64,
                Err(_) => EFAULT,
            },
            Err(e) => e,
        },
        SYS_WRITE => match mem.read_bytes(a1, a2 as usize) {
            Ok(data) => vfs.write(a0 as i32, &data),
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
                            return SysOutcome::Continue(w);
                        }
                        total += w;
                    }
                    Err(_) => return SysOutcome::Continue(EFAULT),
                }
            }
            total
        }
        SYS_OPENAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                vfs.openat_in(a0 as i32, &path, a2 as i32)
            }
            Err(_) => EFAULT,
        },
        SYS_PIPE2 => {
            let (rd, wr) = vfs.pipe();
            let ok = mem.write_bytes(a0, &(rd as i32).to_le_bytes()).is_ok()
                && mem.write_bytes(a0 + 4, &(wr as i32).to_le_bytes()).is_ok();
            if ok { 0 } else { EFAULT }
        }
        SYS_DUP3 => vfs.dup3(a0 as i32, a1 as i32),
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
                1 => if vfs.has_fd(fd) { 0 } else { EBADF },
                2 => if vfs.has_fd(fd) { 0 } else { EBADF },
                3 | 4 => if vfs.has_fd(fd) { 2 } else { EBADF }, // F_GETFL (O_RDWR)
                0 => {
                    // F_DUPFD
                    let new = vfs.next_free_fd();
                    vfs.dup3(fd, new)
                }
                _ => 0,
            }
        }
        // faccessat2 adds a flags argument (AT_EACCESS/AT_SYMLINK_NOFOLLOW)
        // that changes nothing for this single-uid guest.
        SYS_FACCESSAT | SYS_FACCESSAT2 => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                if vfs.resolve_at(a0 as i32, &path).exists() {
                    0
                } else {
                    -2
                }
            }
            Err(_) => EFAULT,
        },
        SYS_READLINKAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                if path == "/proc/self/exe" {
                    let exe = b"/bin/sh";
                    let n = exe.len().min(a3 as usize);
                    let _ = mem.write_bytes(a2, &exe[..n]);
                    n as i64
                } else {
                    -22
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
                let host = vfs.resolve_at(a0 as i32, &path);
                match std::fs::metadata(&host) {
                    Ok(m) => {
                        use std::os::unix::fs::MetadataExt;
                        let mut st = [0u8; 256];
                        let mode: u16 = if m.is_dir() { 0o040755 } else { 0o100755 };
                        st[0..4].copy_from_slice(&0x7ffu32.to_le_bytes());
                        st[4..8].copy_from_slice(&4096u32.to_le_bytes());
                        st[16..20].copy_from_slice(&(m.nlink() as u32).to_le_bytes());
                        st[20..24].copy_from_slice(&(m.uid()).to_le_bytes());
                        st[24..28].copy_from_slice(&(m.gid()).to_le_bytes());
                        st[28..30].copy_from_slice(&mode.to_le_bytes());
                        st[32..40].copy_from_slice(&m.ino().to_le_bytes());
                        st[40..48].copy_from_slice(&(m.len() as i64).to_le_bytes());
                        st[48..56].copy_from_slice(&(m.blocks()).to_le_bytes());
                        let times = [(64usize, m.atime(), m.atime_nsec()),
                                     (96, m.ctime(), m.ctime_nsec()),
                                     (112, m.mtime(), m.mtime_nsec())];
                        for (off, sec, nsec) in times {
                            st[off..off + 8].copy_from_slice(&sec.to_le_bytes());
                            st[off + 8..off + 12]
                                .copy_from_slice(&(nsec as u32).to_le_bytes());
                        }
                        let dev = m.dev();
                        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
                        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
                        st[136..140].copy_from_slice(&(major as u32).to_le_bytes());
                        st[140..144].copy_from_slice(&(minor as u32).to_le_bytes());
                        let _ = mem.write_bytes(a4, &st);
                        0
                    }
                    Err(_) => -2,
                }
            }
            Err(_) => EFAULT,
        },
        SYS_NEWFSTATAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                let host = vfs.resolve_at(a0 as i32, &path);
                match std::fs::metadata(&host) {
                    Ok(m) => {
                        let mut st = [0u8; 128];
                        let mode: u32 = if m.is_dir() { 0o040755 } else { 0o100755 };
                        {
                            use std::os::unix::fs::MetadataExt;
                            st[0..8].copy_from_slice(&m.dev().to_le_bytes());
                            st[8..16].copy_from_slice(&m.ino().to_le_bytes());
                        }
                        st[16..20].copy_from_slice(&mode.to_le_bytes());
                        st[20..24].copy_from_slice(&1u32.to_le_bytes());
                        st[48..56].copy_from_slice(&(m.len() as i64).to_le_bytes());
                        st[56..60].copy_from_slice(&4096i32.to_le_bytes());
                        let _ = mem.write_bytes(a2, &st);
                        0
                    }
                    Err(_) => -2,
                }
            }
            Err(_) => EFAULT,
        },
        SYS_FSTAT => {
            let mut st = [0u8; 128];
            match vfs.fstat(a0 as i32) {
                Some((mode, size, dev, ino)) => {
                    st[0..8].copy_from_slice(&dev.to_le_bytes());
                    st[8..16].copy_from_slice(&ino.to_le_bytes());
                    st[16..20].copy_from_slice(&mode.to_le_bytes());
                    st[20..24].copy_from_slice(&1u32.to_le_bytes());
                    st[48..56].copy_from_slice(&size.to_le_bytes());
                    st[56..60].copy_from_slice(&4096i32.to_le_bytes());
                    let _ = mem.write_bytes(a1, &st);
                    0
                }
                None => EBADF,
            }
        }
        SYS_CLOCK_GETTIME => {
            let d = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let _ = mem.write_u64(a1, d.as_secs());
            let _ = mem.write_u64(a1 + 8, d.subsec_nanos() as u64);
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
        SYS_FUTEX => 0,
        SYS_RSEQ => -38,
        SYS_IOCTL => {
            if !vfs.is_tty(a0 as i32) {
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
                    _ => 0,
                }
            }
        }
        SYS_BRK => mem.brk(a0) as i64,
        SYS_MMAP => {
            const MAP_FIXED: u64 = 0x10;
            const MAP_ANONYMOUS: u64 = 0x20;
            let prot = Prot::from_linux(a2);
            if a3 & MAP_ANONYMOUS == 0 && (a4 as i64) >= 0 {
                // File-backed: the dynamic loader maps ELF segments this way
                // and expects the file's bytes, not zero pages.
                match vfs.read_at(a4 as i32, a5, a1 as usize) {
                    Ok(mut data) => {
                        let addr = if a3 & MAP_FIXED != 0 || a0 != 0 {
                            mem.map_fixed(a0, a1, prot);
                            a0
                        } else {
                            mem.map_anon(a1, prot)
                        };
                        data.resize(a1 as usize, 0);
                        match mem.write_bytes(addr, &data) {
                            Ok(()) => addr as i64,
                            Err(_) => EFAULT,
                        }
                    }
                    Err(e) => e,
                }
            } else if a0 != 0 && a3 & MAP_FIXED != 0 {
                mem.map_fixed(a0, a1, prot);
                a0 as i64
            } else {
                mem.map_anon(a1, prot) as i64
            }
        }
        SYS_MUNMAP => {
            mem.unmap(a0, a1);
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
        SYS_SET_TID_ADDRESS => 1,
        SYS_KILL => {
            let pid = a0 as i32;
            let sig = a1 as i32;
            if sig == 0 {
                if pid == 0 || pid == 1 || pid == -1 {
                    0
                } else {
                    -3
                }
            } else if !(1..=64).contains(&sig) {
                EINVAL
            } else if pid == 0 || pid == 1 || pid == -1 || pid < 0 {
                // This process is the terminal's only process group, so
                // process-group and self kills both land here.
                vfs.pending_signals.push_back(sig);
                0
            } else {
                -3 // ESRCH: no such guest pid
            }
        }
        SYS_GETPGRP => vfs.tty.fg_pgrp as i64,
        SYS_GETPGID => match a0 as i32 {
            0 | 1 => vfs.tty.fg_pgrp as i64,
            _ => -3,
        },
        SYS_GETPID | SYS_GETTID => 1,
        SYS_GETUID | SYS_GETEUID | SYS_GETGID | SYS_GETEGID => 0,
        SYS_UNAME => {
            write_uts_field(mem, a0, 0, "Linux");
            write_uts_field(mem, a0, 65, "aixodia");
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
        _ => {
            let _ = (EBADF, EINVAL);
            ENOSYS
        }
    };
    SysOutcome::Continue(ret)
}
