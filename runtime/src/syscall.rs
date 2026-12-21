use crate::cpu::Cpu;
use crate::memory::{GuestMemory, Prot};
use crate::vfs::{Vfs, EBADF, EINVAL};

// Linux aarch64 syscall numbers
pub const SYS_GETCWD: u64 = 17;
pub const SYS_FCNTL: u64 = 25;
pub const SYS_FACCESSAT: u64 = 48;
pub const SYS_CHDIR: u64 = 49;
pub const SYS_READLINKAT: u64 = 78;
pub const SYS_NEWFSTATAT: u64 = 79;
pub const SYS_FSTAT: u64 = 80;
pub const SYS_FUTEX: u64 = 98;
pub const SYS_CLOCK_GETTIME: u64 = 113;
pub const SYS_RT_SIGACTION: u64 = 134;
pub const SYS_RT_SIGPROCMASK: u64 = 135;
pub const SYS_PRLIMIT64: u64 = 261;
pub const SYS_RSEQ: u64 = 293;
pub const SYS_IOCTL: u64 = 29;
pub const SYS_OPENAT: u64 = 56;
pub const SYS_CLOSE: u64 = 57;
pub const SYS_LSEEK: u64 = 62;
pub const SYS_READ: u64 = 63;
pub const SYS_WRITE: u64 = 64;
pub const SYS_WRITEV: u64 = 66;
pub const SYS_EXIT: u64 = 93;
pub const SYS_EXIT_GROUP: u64 = 94;
pub const SYS_SET_TID_ADDRESS: u64 = 96;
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
pub const SYS_MPROTECT: u64 = 226;
pub const SYS_GETRANDOM: u64 = 278;

const ENOSYS: i64 = -38;
const EFAULT: i64 = -14;
const ENOTTY: i64 = -25;

pub enum SysOutcome {
    Continue(i64),
    Exit(i32),
}

fn write_uts_field(mem: &mut GuestMemory, base: u64, off: u64, s: &str) {
    let mut field = [0u8; 65];
    let b = s.as_bytes();
    let n = b.len().min(64);
    field[..n].copy_from_slice(&b[..n]);
    let _ = mem.write_bytes(base + off, &field);
}

pub fn dispatch(cpu: &Cpu, mem: &mut GuestMemory, vfs: &mut Vfs) -> SysOutcome {
    let nr = cpu.rx(8);
    let a0 = cpu.rx(0);
    let a1 = cpu.rx(1);
    let a2 = cpu.rx(2);
    let a3 = cpu.rx(3);

    let ret = match nr {
        SYS_EXIT | SYS_EXIT_GROUP => return SysOutcome::Exit(a0 as i32),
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
                vfs.openat(&path, a2 as i32)
            }
            Err(_) => EFAULT,
        },
        SYS_CLOSE => vfs.close(a0 as i32),
        SYS_LSEEK => vfs.lseek(a0 as i32, a1 as i64, a2 as i32),
        SYS_GETCWD => {
            let cwd = b"/root\0";
            if a1 as usize >= cwd.len() {
                match mem.write_bytes(a0, cwd) {
                    Ok(()) => cwd.len() as i64,
                    Err(_) => EFAULT,
                }
            } else {
                -34
            }
        }
        SYS_CHDIR => 0,
        SYS_FCNTL => 0,
        SYS_FACCESSAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                if vfs.resolve(&path).exists() {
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
        SYS_NEWFSTATAT => match mem.read_cstring(a1, 4096) {
            Ok(bytes) => {
                let path = String::from_utf8_lossy(&bytes);
                let host = vfs.resolve(&path);
                match std::fs::metadata(&host) {
                    Ok(m) => {
                        let mut st = [0u8; 128];
                        let mode: u32 = if m.is_dir() { 0o040755 } else { 0o100755 };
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
            let mode: u32 = if vfs.is_tty(a0 as i32) {
                0o020620
            } else {
                0o100644
            };
            st[16..20].copy_from_slice(&mode.to_le_bytes());
            st[20..24].copy_from_slice(&1u32.to_le_bytes());
            st[56..60].copy_from_slice(&4096i32.to_le_bytes());
            let _ = mem.write_bytes(a1, &st);
            0
        }
        SYS_CLOCK_GETTIME => {
            let d = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let _ = mem.write_u64(a1, d.as_secs());
            let _ = mem.write_u64(a1 + 8, d.subsec_nanos() as u64);
            0
        }
        SYS_RT_SIGACTION | SYS_RT_SIGPROCMASK | SYS_PRLIMIT64 | SYS_FUTEX => 0,
        SYS_RSEQ => -38,
        SYS_IOCTL => {
            if !vfs.is_tty(a0 as i32) {
                ENOTTY
            } else {
                0
            }
        }
        SYS_BRK => mem.brk(a0) as i64,
        SYS_MMAP => {
            let prot = Prot::from_linux(a2);
            if a0 != 0 && (a3 & 0x10) != 0 {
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
        SYS_MPROTECT => {
            mem.protect(a0, a1, Prot::from_linux(a2));
            0
        }
        SYS_SET_TID_ADDRESS => 1,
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
