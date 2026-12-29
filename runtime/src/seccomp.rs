//! seccomp(2) filter mode: classic BPF over `struct seccomp_data`,
//! implemented from the documented Linux ABI (linux/seccomp.h,
//! linux/filter.h). Honest subset: ALLOW / LOG proceed, ERRNO
//! returns the encoded errno, TRAP delivers SIGSYS, KILL_THREAD /
//! KILL_PROCESS terminate with SIGSYS. USER_NOTIF and TRACE are
//! reported as ENOSYS at install time rather than faked, because
//! there is no supervisor/ptracer in this runtime to service them.

use std::rc::Rc;

pub const SECCOMP_SET_MODE_STRICT: u64 = 0;
pub const SECCOMP_SET_MODE_FILTER: u64 = 1;
pub const SECCOMP_GET_ACTION_AVAIL: u64 = 2;
pub const SECCOMP_GET_NOTIF_SIZES: u64 = 3;

pub const SECCOMP_FILTER_FLAG_TSYNC: u64 = 1;
pub const SECCOMP_FILTER_FLAG_LOG: u64 = 2;
pub const SECCOMP_FILTER_FLAG_SPEC_ALLOW: u64 = 4;
pub const SECCOMP_FILTER_FLAG_NEW_LISTENER: u64 = 8;
pub const SECCOMP_FILTER_FLAG_TSYNC_ESRCH: u64 = 16;
pub const SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV: u64 = 32;

pub const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
pub const SECCOMP_RET_KILL_THREAD: u32 = 0x0000_0000;
pub const SECCOMP_RET_TRAP: u32 = 0x0003_0000;
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
pub const SECCOMP_RET_USER_NOTIF: u32 = 0x7fc0_0000;
pub const SECCOMP_RET_TRACE: u32 = 0x7ff0_0000;
pub const SECCOMP_RET_LOG: u32 = 0x7ffc_0000;
pub const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_ACTION_FULL: u32 = 0xffff_0000;

/// AUDIT_ARCH_AARCH64.
pub const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;

#[derive(Debug, Clone, Copy)]
pub struct BpfInsn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

pub type Filter = Rc<Vec<BpfInsn>>;

/// What the kernel would do with this syscall under the filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeccompAction {
    Allow,
    Errno(u16),
    Trap,
    KillThread,
    KillProcess,
}

fn action_rank(ret: u32) -> u32 {
    // Most restrictive wins, in kernel precedence order.
    match ret & SECCOMP_RET_ACTION_FULL {
        SECCOMP_RET_KILL_PROCESS => 0,
        SECCOMP_RET_KILL_THREAD => 1,
        SECCOMP_RET_TRAP => 2,
        SECCOMP_RET_ERRNO => 3,
        SECCOMP_RET_USER_NOTIF => 4,
        SECCOMP_RET_TRACE => 5,
        SECCOMP_RET_LOG => 6,
        _ => 7, // ALLOW and anything unknown (validated at install)
    }
}

/// Validate a filter the way the kernel does at install: bounded
/// length, ends in RET, jumps land inside, no div/mod by zero,
/// only known instruction encodings. Returns errno (negative).
pub fn validate_filter(insns: &[BpfInsn]) -> Result<(), i64> {
    const EINVAL: i64 = -22;
    if insns.is_empty() || insns.len() > 4096 {
        return Err(EINVAL);
    }
    if insns[insns.len() - 1].code & 0x07 != 0x06 {
        return Err(EINVAL); // must end in RET
    }
    for (i, insn) in insns.iter().enumerate() {
        let class = insn.code & 0x07;
        match class {
            0x00 | 0x01 => {
                // LD/LDX: size W/H/B, mode IMM/ABS/IND/MEM/LEN/MSH
                let size = insn.code & 0x18;
                let mode = insn.code & 0xe0;
                if size == 0x18 || !matches!(mode, 0x00 | 0x20 | 0x40 | 0x60 | 0x80 | 0xa0) {
                    return Err(EINVAL);
                }
                if mode == 0x60 && insn.k >= 16 {
                    return Err(EINVAL); // scratch slot out of range
                }
            }
            0x02 | 0x03 => {
                if insn.k >= 16 {
                    return Err(EINVAL);
                }
            }
            0x04 => {
                let op = insn.code & 0xf0;
                if !matches!(op, 0x00 | 0x10 | 0x20 | 0x30 | 0x40 | 0x50 | 0x60 | 0x70 | 0x80 | 0x90 | 0xa0) {
                    return Err(EINVAL);
                }
                if matches!(op, 0x30 | 0x90) && insn.code & 0x08 == 0 && insn.k == 0 {
                    return Err(EINVAL); // div/mod by constant zero
                }
            }
            0x05 => {
                let op = insn.code & 0xf0;
                if !matches!(op, 0x00 | 0x10 | 0x20 | 0x30 | 0x40) {
                    return Err(EINVAL);
                }
                let targets: &[u32] = if op == 0 {
                    &[insn.k]
                } else {
                    &[insn.jt as u32, insn.jf as u32]
                };
                for &t in targets {
                    if i + 1 + t as usize >= insns.len() {
                        return Err(EINVAL); // jump out of program
                    }
                }
            }
            0x06 => {
                // RET K / RET A only.
                if !matches!(insn.code & 0x18, 0x00 | 0x10) {
                    return Err(EINVAL);
                }
                if insn.code & 0x10 == 0 {
                    // Constant return: action must be one we can
                    // actually honour. USER_NOTIF/TRACE need a
                    // supervisor we do not have: ENOSYS, honestly,
                    // instead of silently allowing.
                    match insn.k & SECCOMP_RET_ACTION_FULL {
                        SECCOMP_RET_KILL_PROCESS
                        | SECCOMP_RET_KILL_THREAD
                        | SECCOMP_RET_TRAP
                        | SECCOMP_RET_ERRNO
                        | SECCOMP_RET_LOG
                        | SECCOMP_RET_ALLOW => {}
                        SECCOMP_RET_USER_NOTIF | SECCOMP_RET_TRACE => return Err(-38),
                        _ => return Err(EINVAL),
                    }
                }
            }
            0x07 => {
                if !matches!(insn.code, 0x07 | 0x87) {
                    return Err(EINVAL); // TAX / TXA only
                }
            }
            _ => return Err(EINVAL),
        }
    }
    Ok(())
}

/// Run one classic-BPF program over seccomp_data. The data image
/// is the 64-byte struct: nr(i32) arch(u32) ip(u64) args[6](u64).
fn run_filter(insns: &[BpfInsn], data: &[u8; 64]) -> u32 {
    let mut a: u32 = 0;
    let mut x: u32 = 0;
    let mut mem = [0u32; 16];
    let mut pc = 0usize;
    // Bounded by program length + jumps only move forward.
    while pc < insns.len() {
        let insn = insns[pc];
        let class = insn.code & 0x07;
        let mut next = pc + 1;
        match class {
            0x00 | 0x01 => {
                let mode = insn.code & 0xe0;
                let size = insn.code & 0x18;
                let val = match mode {
                    0x00 => insn.k, // IMM
                    0x80 => 64,     // LEN
                    0x60 => mem[(insn.k & 15) as usize],
                    0xa0 => {
                        // MSH: low nibble of byte at k, times 4.
                        let b = data.get(insn.k as usize).copied().unwrap_or(0);
                        (b & 0x0f) as u32 * 4
                    }
                    _ => {
                        let off = if mode == 0x40 {
                            x.wrapping_add(insn.k)
                        } else {
                            insn.k
                        } as usize;
                        match size {
                            0x08 => data
                                .get(off..off + 2)
                                .map(|b| u16::from_le_bytes(b.try_into().unwrap()) as u32)
                                .unwrap_or(0),
                            0x10 => data.get(off).copied().unwrap_or(0) as u32,
                            _ => data
                                .get(off..off + 4)
                                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                                .unwrap_or(0),
                        }
                    }
                };
                if class == 0x00 {
                    a = val;
                } else {
                    x = val;
                }
            }
            0x02 => mem[(insn.k & 15) as usize] = a,
            0x03 => mem[(insn.k & 15) as usize] = x,
            0x04 => {
                let src = if insn.code & 0x08 != 0 { x } else { insn.k };
                a = match insn.code & 0xf0 {
                    0x00 => a.wrapping_add(src),
                    0x10 => a.wrapping_sub(src),
                    0x20 => a.wrapping_mul(src),
                    0x30 => {
                        if src == 0 {
                            return SECCOMP_RET_KILL_THREAD;
                        }
                        a / src
                    }
                    0x40 => a | src,
                    0x50 => a & src,
                    0x60 => a.wrapping_shl(src & 31),
                    0x70 => a.wrapping_shr(src & 31),
                    0x80 => (a as i32).wrapping_neg() as u32,
                    0x90 => {
                        if src == 0 {
                            return SECCOMP_RET_KILL_THREAD;
                        }
                        a % src
                    }
                    0xa0 => a ^ src,
                    _ => a,
                };
            }
            0x05 => {
                let src = if insn.code & 0x08 != 0 { x } else { insn.k };
                let taken = match insn.code & 0xf0 {
                    0x00 => {
                        next = pc + 1 + insn.k as usize;
                        None
                    }
                    0x10 => Some(a == src),
                    0x20 => Some(a > src),
                    0x30 => Some(a >= src),
                    0x40 => Some(a & src != 0),
                    _ => Some(false),
                };
                if let Some(t) = taken {
                    next = pc + 1 + if t { insn.jt } else { insn.jf } as usize;
                }
            }
            0x06 => {
                return if insn.code & 0x10 != 0 { a } else { insn.k };
            }
            0x07 => {
                if insn.code == 0x07 {
                    x = a;
                } else {
                    a = x;
                }
            }
            _ => return SECCOMP_RET_KILL_THREAD,
        }
        pc = next;
    }
    SECCOMP_RET_KILL_THREAD
}

/// Evaluate every installed filter; the most restrictive action
/// wins (kernel precedence), ties keep the first errno.
pub fn evaluate(
    filters: &[Filter],
    nr: u64,
    ip: u64,
    args: [u64; 6],
) -> SeccompAction {
    if filters.is_empty() {
        return SeccompAction::Allow;
    }
    let mut data = [0u8; 64];
    data[0..4].copy_from_slice(&(nr as i32).to_le_bytes());
    data[4..8].copy_from_slice(&AUDIT_ARCH_AARCH64.to_le_bytes());
    data[8..16].copy_from_slice(&ip.to_le_bytes());
    for (i, arg) in args.iter().enumerate() {
        data[16 + i * 8..24 + i * 8].copy_from_slice(&arg.to_le_bytes());
    }
    let mut best = SECCOMP_RET_ALLOW;
    for f in filters {
        let ret = run_filter(f, &data);
        if action_rank(ret) < action_rank(best) {
            best = ret;
        }
    }
    match best & SECCOMP_RET_ACTION_FULL {
        SECCOMP_RET_KILL_PROCESS => SeccompAction::KillProcess,
        SECCOMP_RET_KILL_THREAD => SeccompAction::KillThread,
        SECCOMP_RET_TRAP => SeccompAction::Trap,
        SECCOMP_RET_ERRNO => SeccompAction::Errno((best & 0xffff) as u16),
        _ => SeccompAction::Allow, // LOG / ALLOW
    }
}

/// Strict mode allowlist (read/write/exit/exit_group/rt_sigreturn
/// on aarch64), everything else kills the thread.
pub fn strict_action(nr: u64) -> SeccompAction {
    match nr {
        63 | 64 | 93 | 94 | 139 => SeccompAction::Allow,
        _ => SeccompAction::KillThread,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insn(code: u16, jt: u8, jf: u8, k: u32) -> BpfInsn {
        BpfInsn { code, jt, jf, k }
    }
    // LD W ABS nr; JEQ 64 -> ALLOW else ERRNO(1)
    fn write_allow() -> Filter {
        Rc::new(vec![
            insn(0x20, 0, 0, 0),
            insn(0x15, 0, 1, 64),
            insn(0x06, 0, 0, SECCOMP_RET_ALLOW),
            insn(0x06, 0, 0, SECCOMP_RET_ERRNO | 1),
        ])
    }

    #[test]
    fn filter_allow_errno_and_arch() {
        let f = vec![write_allow()];
        assert_eq!(evaluate(&f, 64, 0, [0; 6]), SeccompAction::Allow);
        assert_eq!(evaluate(&f, 56, 0, [0; 6]), SeccompAction::Errno(1));
        // Arch check program: LD arch, JEQ aarch64 allow else kill.
        let arch = vec![Rc::new(vec![
            insn(0x20, 0, 0, 4),
            insn(0x15, 0, 1, AUDIT_ARCH_AARCH64),
            insn(0x06, 0, 0, SECCOMP_RET_ALLOW),
            insn(0x06, 0, 0, SECCOMP_RET_KILL_PROCESS),
        ])];
        assert_eq!(evaluate(&arch, 64, 0, [0; 6]), SeccompAction::Allow);
    }

    #[test]
    fn most_restrictive_wins() {
        let kill = Rc::new(vec![insn(0x06, 0, 0, SECCOMP_RET_KILL_THREAD)]);
        let f = vec![write_allow(), kill];
        assert_eq!(evaluate(&f, 64, 0, [0; 6]), SeccompAction::KillThread);
    }

    #[test]
    fn validation_rejects_bad_programs() {
        assert!(validate_filter(&[]).is_err());
        assert!(validate_filter(&[insn(0x20, 0, 0, 0)]).is_err()); // no RET
        assert!(validate_filter(&[
            insn(0x05, 0, 0, 9),
            insn(0x06, 0, 0, SECCOMP_RET_ALLOW)
        ])
        .is_err()); // jump out
        assert_eq!(
            validate_filter(&[insn(0x06, 0, 0, SECCOMP_RET_USER_NOTIF)]),
            Err(-38)
        );
        assert!(validate_filter(&write_allow()).is_ok());
    }
}
