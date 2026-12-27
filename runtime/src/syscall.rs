use std::collections::BTreeMap;

use crate::cpu::Cpu;
use crate::memory::{GuestMemory, Prot};
use crate::tty::SIGWINCH;
use crate::vfs::{Vfs, EBADF, EINVAL};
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
pub const SYS_GETPGRP: u64 = 154;
pub const SYS_GETPGID: u64 = 155;
pub const SYS_UNAME: u64 = 160;
pub const SYS_GETPID: u64 = 172;
pub const SYS_GETUID: u64 = 174;
pub const SYS_SETUID: u64 = 146;
pub const SYS_SETGID: u64 = 144;
pub const SYS_SETEUID: u64 = 147;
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
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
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
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!("[openat] dirfd={} flags={:#x} path={:?}", a0 as i64, a2, path);
                }
                vfs.openat_in(a0 as i32, &path, a2 as i32)
            }
            Err(_) => EFAULT,
        },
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
                let readable = vfs.fd_readable(fd);
                let writable = vfs.fd_writable(fd);
                match readable {
                    None => revents |= 0x20, // POLLNVAL
                    Some(r) => {
                        if events & 0x1 != 0 && r {
                            revents |= 0x1;
                        }
                        if vfs.fd_hangup(fd) {
                            revents |= 0x10;
                        }
                    }
                }
                if let Some(w) = writable {
                    if events & 0x4 != 0 && w {
                        revents |= 0x4;
                    }
                }
                    if revents != 0 {
                    let _ = mem.write_bytes(p + 6, &revents.to_le_bytes());
                    ready += 1;
                    any = true;
                }
            }
            if any {
                ready
            } else {
                // timeout pointer: null = infinite, zero = non-blocking.
                let mut block = true;
                if a2 != 0 {
                    if let Ok(t) = mem.read_bytes(a2, 16) {
                        let sec = i64::from_le_bytes(t[0..8].try_into().unwrap());
                        let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap());
                        if sec == 0 && nsec == 0 {
                            block = false;
                        }
                    }
                }
                if block { WOULD_BLOCK } else { 0 }
            }
        }
        SYS_PSELECT6 => {
            let nfds = a0 as usize;
            let mut blocks: Vec<(u64, u8, bool)> = Vec::new(); // (ptr, bit, write)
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
            if ready > 0 {
                if a1 != 0 {
                    let _ = mem.write_bytes(a1, &rfds);
                }
                if a2 != 0 {
                    let _ = mem.write_bytes(a2, &wfds);
                }
                ready
            } else {
                let mut block = true;
                if a4 != 0 {
                    if let Ok(t) = mem.read_bytes(a4, 16) {
                        let sec = i64::from_le_bytes(t[0..8].try_into().unwrap());
                        let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap());
                        if sec == 0 && nsec == 0 {
                            block = false;
                        }
                    }
                }
                if block { WOULD_BLOCK } else { 0 }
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
                match vfs.socket_recv(fd, max_len, true) {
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
        SYS_SOCKETPAIR => -38,
        SYS_CONNECT => {
            let fd = a0 as i32;
            match read_sockaddr(mem, a1, a2) {
                Some(addr) => {
                    vfs.socket_connect(fd, addr)
                }
                None => -97,
            }
        }
        SYS_BIND | SYS_LISTEN => 0,
        SYS_GETSOCKNAME | SYS_GETPEERNAME => {
            if a1 != 0 && a2 != 0 {
                let addr = if vfs.socket_domain(a0 as i32) == Some(10) {
                    "[::]:0".parse().unwrap()
                } else {
                    "0.0.0.0:0".parse().unwrap()
                };
                let cap = if a2 != 0 { mem.read_u32(a2).unwrap_or(16) as u64 } else { 16 };
                write_sockaddr(mem, a1, a2, addr, cap.max(16));
            }
            0
        }
        SYS_SENDTO => {
            let fd = a0 as i32;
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
        SYS_RECVFROM => {
            let fd = a0 as i32;
            let want_addr = a4 != 0;
            match vfs.socket_recv(fd, a2 as usize, want_addr) {
                Ok((data, src)) => {
                    if mem.write_bytes(a1, &data).is_err() {
                        return SysOutcome::Continue(EFAULT);
                    }
                    if let Some(addr) = src {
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
        SYS_SETSOCKOPT => 0,
        SYS_GETSOCKOPT => {
            if a3 != 0 && a4 != 0 {
                let _ = mem.write_bytes(a3, &0u32.to_le_bytes());
            }
            let _ = a0; let _ = a1; let _ = a2;
            0
        }
        SYS_SHUTDOWN => vfs.socket_shutdown(a0 as i32),
        SYS_ACCEPT | SYS_ACCEPT4 => -11,
        SYS_MKDIRAT => match mem.read_cstring(a1, 4096) {
            Ok(b) => {
                let p = String::from_utf8_lossy(&b);
                let host = vfs.resolve_at(a0 as i32, &p);
                if std::fs::create_dir_all(&host).is_ok() { 0 } else { -2 }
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
                let host = vfs.resolve_at(-100, &String::from_utf8_lossy(&b));
                match std::fs::OpenOptions::new().write(true).open(&host) {
                    Ok(f) => if f.set_len(a1).is_ok() { 0 } else { -1 },
                    Err(_) => -2,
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
                } else if let Some(rest) = path.strip_prefix("/proc/self/fd/") {
                    if let Ok(gfd) = rest.parse::<i32>() {
                        use std::os::unix::io::AsRawFd;
                        let link = match vfs.get_file_fd(gfd) {
                            Some(hfd) => std::fs::read_link(format!("/proc/self/fd/{hfd}"))
                                .map(|p| p.to_string_lossy().into_owned().into_bytes())
                                .unwrap_or_default(),
                            None => Vec::new(),
                        };
                        if link.is_empty() {
                            -22
                        } else {
                            let n = link.len().min(a3 as usize);
                            let _ = mem.write_bytes(a2, &link[..n]);
                            n as i64
                        }
                    } else {
                        -22
                    }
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
        // aarch64 numbers used by glibc startup and apt/sq: registration of
        // rseq/robust-list and sigaltstack are advisory in this runtime.
        99 | 132 | 167 => 0,
        SYS_RSEQ => 0,
        43 | 44 => {
            // statfs/fstatfs: report a generic filesystem so tools that probe
            // free space do not abort with ENOSYS.
            if a1 != 0 {
                let _ = mem.write_bytes(a1, &[0u8; 120]);
            }
            0
        }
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
        SYS_GETUID => sigs.uid as i64,
        SYS_GETEUID => sigs.euid as i64,
        SYS_GETGID => sigs.gid as i64,
        SYS_GETEGID => sigs.egid as i64,
        // apt drops its method child to _apt (42:65534) and verifies the
        // switch by reading the ids back, so track them instead of
        // pretending every set succeeded while still reporting root.
        SYS_SETUID => {
            sigs.uid = a0 as u32;
            sigs.euid = a0 as u32;
            0
        }
        SYS_SETGID => {
            sigs.gid = a0 as u32;
            sigs.egid = a0 as u32;
            0
        }
        SYS_SETREUID => {
            if a0 as i32 != -1 {
                sigs.uid = a0 as u32;
            }
            if a1 as i32 != -1 {
                sigs.euid = a1 as u32;
            }
            0
        }
        SYS_SETREGID => {
            if a0 as i32 != -1 {
                sigs.gid = a0 as u32;
            }
            if a1 as i32 != -1 {
                sigs.egid = a1 as u32;
            }
            0
        }
        147 => {
            // setresuid(ruid, euid, suid), -1 leaves a field alone
            if a0 as i32 != -1 {
                sigs.uid = a0 as u32;
            }
            if a1 as i32 != -1 {
                sigs.euid = a1 as u32;
            }
            0
        }
        149 => {
            // setresgid
            if a0 as i32 != -1 {
                sigs.gid = a0 as u32;
            }
            if a1 as i32 != -1 {
                sigs.egid = a1 as u32;
            }
            0
        }
        SYS_SETFSUID | SYS_SETFSGID => 0,
        SYS_GETGROUPS => {
            // If the caller supplied a buffer, return no supplementary groups.
            if a1 != 0 && a0 != 0 {
                // nothing to write: return 0 groups
            }
            0
        }
        SYS_SETGROUPS => 0,
        SYS_GETRESUID => {
            let _ = mem.write_bytes(a0, &sigs.uid.to_le_bytes());
            let _ = mem.write_bytes(a1, &sigs.euid.to_le_bytes());
            let _ = mem.write_bytes(a2, &sigs.uid.to_le_bytes());
            0
        }
        SYS_GETRESGID => {
            let _ = mem.write_bytes(a0, &sigs.gid.to_le_bytes());
            let _ = mem.write_bytes(a1, &sigs.egid.to_le_bytes());
            let _ = mem.write_bytes(a2, &sigs.gid.to_le_bytes());
            0
        }
        SYS_UMASK => 0o022,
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
