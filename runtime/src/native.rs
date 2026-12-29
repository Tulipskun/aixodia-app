//! Native-code DBT backend prototype (clean-room, tier-2).
//!
//! Tier-1 (`dbt.rs`) removes fetch+decode but still pays one host
//! match arm per guest instruction. This module proves the next
//! step: translate a guest basic block once into *host machine
//! code*, cache it in an mmap'd code cache, and run it directly.
//! The x86_64 emitter is implemented and measured here (this VM /
//! test machine); the aarch64 emitter for the Android device is
//! designed in `docs/native-dbt.md` and stubbed to
//! [`Error::UnsupportedHost`] until it lands, so this file compiles
//! on both hosts and the dispatch tier remains the fallback.
//!
//! Deliberately self-contained like `dbt.rs`: no `crate::` deps, no
//! external crates (the runtime has zero Cargo dependencies and
//! stays that way). Host `mmap`/`mprotect`/`munmap` are raw Linux
//! syscalls via inline asm — no libc declarations either. The
//! decoder covers the integer core (the same forms tier-1
//! translates, minus SIMD/FP); anything else is an explicit
//! [`Exit::Fallback`], never a wrong translation. Integration
//! (later, outside this module's ownership) feeds blocks from
//! `dbt::Op` instead of re-decoding, and declares `pub mod native`
//! in `lib.rs`; until then tests include this file with `#[path]`.
//!
//! Execution model:
//! - Guest state lives in [`NativeState`] (repr(C), fixed offsets
//!   the emitted code addresses through a pinned host register).
//! - The six hottest guest registers of a block (by static
//!   frequency) are pinned in caller-saved host registers for the
//!   block's duration, loaded on entry and stored back on *every*
//!   exit path, so architectural state is exact whenever control
//!   returns to Rust. The rest are memory-backed in the state
//!   struct. SP is always memory-backed (it is read/written by
//!   stack addressing modes and rarely hot in ALU loops).
//! - Guest memory is a flat arena: one host mapping, guest
//!   accesses are `host_base + (guest_addr - guest_base)` with an
//!   unsigned range check against the arena length baked into the
//!   block at compile time (compile is per-arena-length; see
//!   [`NativeCache::compile`]). Out-of-range branches to a fault
//!   exit with the faulting PC/address, destination register
//!   uncommitted, writeback not performed — matching tier-1.
//! - NZCV is kept in a pinned host register in x86 flag layout
//!   (SF/ZF/CF from `lahf`, OF from `seto`, plus an invert bit for
//!   ARM's C = NOT-borrow on subtract) and converted to/from the
//!   architectural NZCV word only on block entry/exit. Conditional
//!   branches evaluate from that register. (Lazy flags — fusing
//!   `subs`+`b.cond` into one host compare — is the next
//!   optimisation; see the design doc.)
//! - Branches to PCs inside the block are native jumps (loops run
//!   without leaving generated code); branches out, `svc`, `brk`,
//!   fallback, fault and budget exhaustion are exits through
//!   per-site stubs that store state back first. Budget is charged
//!   at taken back-edges by the static loop-body length; the final
//!   partial pass is charged by the caller from the exit PC, the
//!   same refund contract tier-1 uses.
//! - Code cache is W^X: pages are flipped RW to append a block,
//!   then RX to run it, never RWX. Single-threaded cooperative
//!   scheduling (today's runtime) makes the whole-cache flip safe;
//!   production needs per-page or dual mapping (design doc).

use std::collections::HashMap;

/// Why native execution stopped. `state.pc` is already exact:
/// for `Syscall`/`Brk` it points just past the instruction
/// (matching `Cpu::step`), for `Fallback`/`Fault` at it, for
/// `Branch`/`Budget` at the next guest instruction to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Ran off the block (fallthrough or branch to outside).
    /// Caller looks up / translates the block at `state.pc`.
    Branch,
    /// Step budget exhausted at a back-edge; `state.pc` resumable.
    Budget,
    /// `svc #imm` executed; syscall number in x8 as usual.
    Syscall(u16),
    /// `brk #imm` executed.
    Brk(u16),
    /// Instruction not covered by this backend. Run one
    /// interpreter (or tier-1) step at `pc`, then re-enter.
    Fallback { pc: u64, insn: u32 },
    /// Guest load/store outside the arena at this address.
    Fault(u64),
    /// Table-mode load/store whose region is not in the
    /// [`MemTable`] (or a store to an executable region, which
    /// must go through Rust for SMC invalidation). Nothing was
    /// committed; caller inserts the region and re-enters, or
    /// runs one tier-1/interpreter step for exact fault /
    /// zero-tail / SMC semantics.
    MemMiss { pc: u64, addr: u64, write: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // UnsupportedHost only constructed off x86_64
pub enum Error {
    /// No emitter for this host architecture yet (aarch64).
    UnsupportedHost,
    /// Code cache mmap/mprotect failed (errno-ish, negated).
    Mmap(i64),
    /// Block does not fit the remaining code cache; clear() first.
    CacheFull,
    /// Empty block, or arena length does not match compile time.
    BadInput,
    /// aarch64 emitter declined this block (reserved guest
    /// registers); caller runs tier-1 for it.
    Declined,
}

/// Guest CPU state, layout fixed for emitted code. Offsets:
/// x[i] at i*8, sp 248, pc 256, nzcv 264, exit 268, info 272,
/// budget_left 280. `nzcv` is the architectural NZCV in bits
/// 31..28 (N=31, Z=30, C=29, V=28), as in PSTATE.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeState {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub nzcv: u32,
    /// Exit kind code written by generated code (internal).
    pub exit: u32,
    /// Fault address / fallback instruction / svc imm (internal).
    pub info: u64,
    /// Budget remaining after back-edge charges (internal).
    pub budget_left: i64,
}

impl NativeState {
    pub fn new(pc: u64, sp: u64) -> Self {
        Self {
            x: [0; 31],
            sp,
            pc,
            nzcv: 0,
            exit: 0,
            info: 0,
            budget_left: 0,
        }
    }
    pub fn n(&self) -> bool {
        self.nzcv >> 31 != 0
    }
    pub fn z(&self) -> bool {
        (self.nzcv >> 30) & 1 != 0
    }
    pub fn c(&self) -> bool {
        (self.nzcv >> 29) & 1 != 0
    }
    pub fn v(&self) -> bool {
        (self.nzcv >> 28) & 1 != 0
    }
    #[allow(dead_code)]
    pub fn set_nzcv(&mut self, n: bool, z: bool, c: bool, v: bool) {
        self.nzcv = (u32::from(n) << 31)
            | (u32::from(z) << 30)
            | (u32::from(c) << 29)
            | (u32::from(v) << 28);
    }
}

/// Flat guest-memory arena: `host` points at `len` bytes backing
/// guest addresses `[guest_base, guest_base + len)`. This is the
/// shape of the planned production fast path (one large reserved
/// host range, guest regions mapped inside it); here the caller
/// supplies any contiguous buffer.
pub struct Arena {
    pub host: *mut u8,
    pub guest_base: u64,
    pub len: usize,
}

impl Arena {
    pub fn from_slice(buf: &mut [u8], guest_base: u64) -> Self {
        Self {
            host: buf.as_mut_ptr(),
            guest_base,
            len: buf.len(),
        }
    }
}

/// One region-table entry, layout fixed for generated code:
/// base 0, backed_end 8, bias (host_ptr - base) 16, exec 24.
/// Empty entries are base=u64::MAX so every address misses.
#[repr(C)]
#[derive(Clone, Copy)]
struct RegionEntry {
    base: u64,
    end: u64,
    bias: u64,
    exec: u64,
}

pub const MEM_TABLE_ENTRIES: usize = 1024;

/// Direct-mapped guest-region table for table-mode blocks: the
/// production memory model over the runtime's existing sparse
/// `GuestMemory` regions (guest addresses span ~2^47, so a flat
/// arena cannot cover a real process). Generated code hashes the
/// address, validates [base, end) and computes host = addr+bias;
/// a miss exits to Rust, which inserts the region (or falls back
/// for unmapped / zero-tail / exec-store) and re-enters. Entries
/// hold raw host pointers into region backing store, so the
/// caller must clear the table whenever the memory generation
/// changes (mapping change or backing-store move).
pub struct MemTable {
    entries: Box<[RegionEntry; MEM_TABLE_ENTRIES]>,
}

impl Default for MemTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MemTable {
    pub fn new() -> Self {
        Self {
            entries: Box::new(
                [RegionEntry { base: u64::MAX, end: 0, bias: 0, exec: 0 };
                    MEM_TABLE_ENTRIES],
            ),
        }
    }
    pub fn clear(&mut self) {
        for e in self.entries.iter_mut() {
            e.base = u64::MAX;
            e.end = 0;
        }
    }
    fn slot(addr: u64) -> usize {
        (((addr >> 12) ^ (addr >> 22) ^ (addr >> 32)) & 1023) as usize
    }
    /// Insert the backed region [base, backed_end) at host_ptr.
    /// Keyed by the faulting address's slot; other pages of the
    /// same region miss once and insert their own entry.
    pub fn insert(&mut self, addr: u64, base: u64, backed_end: u64, host_ptr: usize, exec: bool) {
        let slot = Self::slot(addr);
        self.entries[slot] = RegionEntry {
            base,
            end: backed_end,
            bias: (host_ptr as u64).wrapping_sub(base),
            exec: u64::from(exec),
        };
    }
    pub fn ptr(&mut self) -> *mut u8 {
        self.entries.as_mut_ptr() as *mut u8
    }
}

// ------------------------------------------------------------------
// Host memory management: raw Linux syscalls, no libc, no crates.
// ------------------------------------------------------------------

const PROT_READ: i64 = 1;
const PROT_WRITE: i64 = 2;
const PROT_EXEC: i64 = 4;
const MAP_PRIVATE: i64 = 2;
const MAP_ANONYMOUS: i64 = 0x20;

#[cfg(target_arch = "x86_64")]
unsafe fn sys6(nr: i64, a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "syscall",
        inlateout("rax") nr => ret,
        in("rdi") a,
        in("rsi") b,
        in("rdx") c,
        in("r10") d,
        in("r8") e,
        in("r9") f,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
unsafe fn sys6(nr: i64, a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "svc #0",
        inlateout("x0") a => ret,
        in("x1") b,
        in("x2") c,
        in("x3") d,
        in("x4") e,
        in("x5") f,
        in("x8") nr,
        options(nostack),
    );
    ret
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe fn sys6(_nr: i64, _a: i64, _b: i64, _c: i64, _d: i64, _e: i64, _f: i64) -> i64 {
    -38 // ENOSYS
}

#[cfg(target_arch = "x86_64")]
const SYS_MMAP: i64 = 9;
#[cfg(target_arch = "x86_64")]
const SYS_MPROTECT: i64 = 10;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: i64 = 11;
#[cfg(target_arch = "aarch64")]
const SYS_MMAP: i64 = 222;
#[cfg(target_arch = "aarch64")]
const SYS_MPROTECT: i64 = 226;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: i64 = 215;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SYS_MMAP: i64 = 0;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SYS_MPROTECT: i64 = 0;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SYS_MUNMAP: i64 = 0;

unsafe fn host_mmap(len: usize) -> Result<*mut u8, Error> {
    let r = sys6(
        SYS_MMAP,
        0,
        len as i64,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS,
        -1,
        0,
    );
    if (-4095..0).contains(&r) {
        Err(Error::Mmap(r))
    } else {
        Ok(r as *mut u8)
    }
}

unsafe fn host_mprotect(ptr: *mut u8, len: usize, prot: i64) -> Result<(), Error> {
    let r = sys6(SYS_MPROTECT, ptr as i64, len as i64, prot, 0, 0, 0);
    if r != 0 {
        Err(Error::Mmap(r))
    } else {
        Ok(())
    }
}

/// Make freshly written code executable-visible. x86 is coherent;
/// aarch64 needs D-cache clean + I-cache invalidate per line
/// (the emitter does not exist there yet, but the cache plumbing
/// is ready for it).
unsafe fn flush_icache(ptr: *mut u8, len: usize) {
    #[cfg(target_arch = "aarch64")]
    {
        let mut p = ptr as usize & !63;
        let end = ptr as usize + len;
        while p < end {
            core::arch::asm!("dc cvau, {0}", in(reg) p, options(nostack));
            p += 64;
        }
        core::arch::asm!("dsb ish", options(nostack));
        let mut p = ptr as usize & !63;
        while p < end {
            core::arch::asm!("ic ivau, {0}", in(reg) p, options(nostack));
            p += 64;
        }
        core::arch::asm!("dsb ish", "isb", options(nostack));
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (ptr, len);
    }
}

// ------------------------------------------------------------------
// Decoder: integer core, mirroring tier-1 semantics exactly
// (including its sp/xzr choices). Uncovered -> Fallback.
// ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Nop,
    MovWide { rd: u8, imm: u64, shift: u8, kind: u8, is64: bool },
    AddImm { rd: u8, rn: u8, imm: u64, sub: bool, flags: bool, is64: bool },
    LogicImm { rd: u8, rn: u8, imm: u64, opc: u8, is64: bool },
    AddReg { rd: u8, rn: u8, rm: u8, shift: u8, amount: u8, sub: bool, flags: bool, is64: bool },
    LogicReg { rd: u8, rn: u8, rm: u8, shift: u8, amount: u8, opc: u8, invert: bool, is64: bool },
    Adr { rd: u8, value: u64 },
    Madd { rd: u8, rn: u8, rm: u8, ra: u8, sub: bool, is64: bool },
    MaddLong { rd: u8, rn: u8, rm: u8, ra: u8, op: u8, sub: bool },
    Div { rd: u8, rn: u8, rm: u8, signed: bool, is64: bool },
    ShiftVar { rd: u8, rn: u8, rm: u8, kind: u8, is64: bool },
    Csel { rd: u8, rn: u8, rm: u8, cond: u8, op: bool, o2: bool, is64: bool },
    Ccmp { rn: u8, rm: u8, cond: u8, nzcv: u8, is64: bool, sub: bool, imm: bool },
    AddExt { rd: u8, rn: u8, rm: u8, option: u8, imm3: u8, sub: bool, flags: bool, is64: bool },
    Extr { rd: u8, rn: u8, rm: u8, lsb: u8, is64: bool },
    OneSrc { rd: u8, rn: u8, op: u8, is64: bool },
    Bitfield { rd: u8, rn: u8, immr: u8, imms: u8, opc: u8, is64: bool },
    /// mode: 0 offset, 1 post, 3 pre, 2 register-offset.
    Load { rt: u8, rn: u8, offset: i64, rm: u8, opt: u8, scaled: bool, mode: u8, size: u8, sign: bool, dst64: bool },
    Store { rt: u8, rn: u8, offset: i64, rm: u8, opt: u8, scaled: bool, mode: u8, size: u8 },
    LoadLit { rt: u8, addr: u64, is64: bool },
    /// mode: 1 post, 2 signed-offset, 3 pre.
    Pair { rt: u8, rt2: u8, rn: u8, offset: i64, mode: u8, load: bool, size: u8, sign: bool },
    Branch { target: u64, link: bool },
    BranchCond { target: u64, cond: u8 },
    Cbz { rt: u8, target: u64, nonzero: bool, is64: bool },
    Tbz { rt: u8, bit: u8, target: u64, nonzero: bool },
    BranchReg { rn: u8, link: bool },
    Svc(u16),
    Brk(u16),
    Fallback(u32),
}

fn sext(v: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((v << shift) as i64) >> shift
}

/// A64 logical-immediate bitmask (standard construction).
fn decode_bitmask(n: u32, imms: u32, immr: u32, is64: bool) -> Option<u64> {
    let len = if n == 1 {
        6
    } else {
        let x = (!imms) & 0x3F;
        if x == 0 {
            return None;
        }
        31 - x.leading_zeros() as i32
    };
    if len < 1 {
        return None;
    }
    let levels = (1u32 << len) - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let esize = 1u32 << len;
    if !is64 && esize > 32 {
        return None;
    }
    let elem = (1u64 << (s + 1)) - 1;
    let rotated = if esize == 64 {
        elem.rotate_right(r)
    } else if r == 0 {
        elem
    } else {
        let mask = (1u64 << esize) - 1;
        ((elem >> r) | (elem << (esize - r))) & mask
    };
    let mut out = 0u64;
    let mut shift = 0;
    while shift < 64 {
        out |= rotated << shift;
        shift += esize;
    }
    Some(if is64 { out } else { out & 0xFFFF_FFFF })
}

fn decode(insn: u32, pc: u64) -> Op {
    let rd = (insn & 31) as u8;
    let rn = ((insn >> 5) & 31) as u8;
    let rm = ((insn >> 16) & 31) as u8;
    let is64 = (insn >> 31) != 0;

    // Atomics/exclusives decline to tier-1 (no decode arm matches
    // them), which owns the exclusive monitor. CLREX must decline
    // too: the barrier mask below would nop it, leaving a monitor
    // armed by a tier-1 LDXR live across the CLREX.
    if (insn & 0xFFFF_F0FF) == 0xD503_305F {
        return Op::Fallback(insn);
    }
    if (insn & 0xFFFF_F000) == 0xD503_2000
        || (insn & 0xFFFF_F01F) == 0xD503_301F
        || insn == 0xD503_251F
    {
        return Op::Nop;
    }
    if (insn & 0xFFE0_001F) == 0xD400_0001 {
        return Op::Svc(((insn >> 5) & 0xFFFF) as u16);
    }
    if (insn & 0xFFE0_001F) == 0xD420_0000 {
        return Op::Brk(((insn >> 5) & 0xFFFF) as u16);
    }
    if (insn & 0x7C00_0000) == 0x1400_0000 {
        let off = sext(u64::from(insn & 0x03FF_FFFF), 26) << 2;
        return Op::Branch { target: pc.wrapping_add(off as u64), link: is64 };
    }
    if (insn & 0xFE1F_FC1F) == 0xD61F_0000
        || (insn & 0xFE1F_FC1F) == 0xD63F_0000
        || (insn & 0xFFFF_FC1F) == 0xD65F_0000
    {
        return Op::BranchReg { rn, link: (insn >> 21) & 3 == 1 };
    }
    if (insn & 0xFF00_0010) == 0x5400_0000 {
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::BranchCond { target: pc.wrapping_add(off as u64), cond: (insn & 0xF) as u8 };
    }
    if (insn & 0x7E00_0000) == 0x3400_0000 {
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::Cbz { rt: rd, target: pc.wrapping_add(off as u64), nonzero: (insn >> 24) & 1 != 0, is64 };
    }
    if (insn & 0x7E00_0000) == 0x3600_0000 {
        let off = sext(u64::from((insn >> 5) & 0x3FFF), 14) << 2;
        return Op::Tbz {
            rt: rd,
            bit: ((((insn >> 31) & 1) << 5) | ((insn >> 19) & 31)) as u8,
            target: pc.wrapping_add(off as u64),
            nonzero: (insn >> 24) & 1 != 0,
        };
    }
    if (insn & 0x1F00_0000) == 0x1000_0000 {
        let imm = sext((u64::from((insn >> 5) & 0x7FFFF) << 2) | u64::from((insn >> 29) & 3), 21);
        let value = if is64 {
            (pc & !0xFFF).wrapping_add((imm << 12) as u64)
        } else {
            pc.wrapping_add(imm as u64)
        };
        return Op::Adr { rd, value };
    }
    if (insn & 0x1F80_0000) == 0x1280_0000 {
        let kind = ((insn >> 29) & 3) as u8;
        if kind == 1 {
            return Op::Fallback(insn);
        }
        return Op::MovWide {
            rd,
            imm: u64::from((insn >> 5) & 0xFFFF),
            shift: (((insn >> 21) & 3) * 16) as u8,
            kind,
            is64,
        };
    }
    if (insn & 0x1F00_0000) == 0x1100_0000 {
        let imm12 = u64::from((insn >> 10) & 0xFFF);
        return Op::AddImm {
            rd,
            rn,
            imm: if (insn >> 22) & 1 != 0 { imm12 << 12 } else { imm12 },
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    if (insn & 0x1F80_0000) == 0x1200_0000 {
        return match decode_bitmask((insn >> 22) & 1, (insn >> 10) & 63, (insn >> 16) & 63, is64) {
            Some(imm) => Op::LogicImm { rd, rn, imm, opc: ((insn >> 29) & 3) as u8, is64 },
            None => Op::Fallback(insn),
        };
    }
    if (insn & 0x1F20_0000) == 0x0B00_0000 && (insn >> 22) & 3 != 3 {
        return Op::AddReg {
            rd, rn, rm,
            shift: ((insn >> 22) & 3) as u8,
            amount: ((insn >> 10) & 63) as u8,
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    if (insn & 0x1F00_0000) == 0x0A00_0000 {
        return Op::LogicReg {
            rd, rn, rm,
            shift: ((insn >> 22) & 3) as u8,
            amount: ((insn >> 10) & 63) as u8,
            opc: ((insn >> 29) & 3) as u8,
            invert: (insn >> 21) & 1 != 0,
            is64,
        };
    }
    // MADD/MSUB only (bits 21-23 distinguish the long forms).
    if (insn & 0x7FE0_0000) == 0x1B00_0000 {
        return Op::Madd {
            rd, rn, rm,
            ra: ((insn >> 10) & 31) as u8,
            sub: (insn >> 15) & 1 != 0,
            is64,
        };
    }
    if (insn & 0xFF00_0000) == 0x9B00_0000 && (insn >> 21) & 7 != 0 {
        let op = ((insn >> 21) & 7) as u8;
        if matches!(op, 1 | 2 | 5 | 6) {
            return Op::MaddLong {
                rd, rn, rm,
                ra: ((insn >> 10) & 31) as u8,
                op,
                sub: (insn >> 15) & 1 != 0,
            };
        }
        return Op::Fallback(insn);
    }
    if (insn & 0x5FE0_0000) == 0x1AC0_0000 {
        let opcode = (insn >> 10) & 63;
        return match opcode {
            2 | 3 => Op::Div { rd, rn, rm, signed: opcode == 3, is64 },
            8..=11 => Op::ShiftVar { rd, rn, rm, kind: (opcode - 8) as u8, is64 },
            _ => Op::Fallback(insn),
        };
    }
    if (insn & 0x1FE0_0800) == 0x1A80_0000 {
        return Op::Csel {
            rd, rn, rm,
            cond: ((insn >> 12) & 0xF) as u8,
            op: (insn >> 30) & 1 != 0,
            o2: (insn >> 10) & 1 != 0,
            is64,
        };
    }
    if (insn & 0x1FE0_0410) == 0x1A40_0000 {
        return Op::Ccmp {
            rn, rm,
            cond: ((insn >> 12) & 0xF) as u8,
            nzcv: (insn & 0xF) as u8,
            is64,
            sub: (insn >> 30) & 1 != 0,
            imm: (insn >> 11) & 1 != 0,
        };
    }
    if (insn & 0x1F20_0000) == 0x0B20_0000 {
        return Op::AddExt {
            rd, rn, rm,
            option: ((insn >> 13) & 7) as u8,
            imm3: ((insn >> 10) & 7) as u8,
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    if matches!(
        insn & 0xFFC0_0000,
        0xA900_0000 | 0xA940_0000 | 0xA980_0000 | 0xA9C0_0000 | 0xA880_0000 | 0xA8C0_0000
    ) {
        return Op::Pair {
            rt: rd,
            rt2: ((insn >> 10) & 31) as u8,
            rn,
            offset: sext(u64::from((insn >> 15) & 0x7F), 7) << 3,
            mode: ((insn >> 23) & 3) as u8,
            load: (insn >> 22) & 1 != 0,
            size: 8,
            sign: false,
        };
    }
    if (insn & 0x3E00_0000) == 0x2800_0000
        && ((insn >> 31) == 0 || (insn >> 30) & 3 == 1)
        && (insn >> 23) & 3 >= 1
    {
        return Op::Pair {
            rt: rd,
            rt2: ((insn >> 10) & 31) as u8,
            rn,
            offset: sext(u64::from((insn >> 15) & 0x7F), 7) << 2,
            mode: ((insn >> 23) & 3) as u8,
            load: (insn >> 22) & 1 != 0,
            size: 4,
            sign: (insn >> 30) & 3 == 1,
        };
    }
    if (insn & 0x7FA0_0000) == 0x1380_0000 {
        return Op::Extr { rd, rn, rm, lsb: ((insn >> 10) & 63) as u8, is64 };
    }
    if (insn & 0x5FFF_E000) == 0x5AC0_0000 {
        let op = ((insn >> 10) & 0x3F) as u8;
        // RBIT (op 0) has no single x86 instruction; fall back
        // rather than emit a long sequence for a rare form.
        if (1..=5).contains(&op) && (op != 3 || is64) {
            return Op::OneSrc { rd, rn, op, is64 };
        }
        return Op::Fallback(insn);
    }
    if (insn & 0x1F80_0000) == 0x1300_0000 && (insn >> 29) & 3 != 3 {
        let immr = ((insn >> 16) & 63) as u8;
        let imms = ((insn >> 10) & 63) as u8;
        if !is64 && (immr >= 32 || imms >= 32) {
            return Op::Fallback(insn);
        }
        return Op::Bitfield { rd, rn, immr, imms, opc: ((insn >> 29) & 3) as u8, is64 };
    }
    if (insn & 0x3F00_0000) == 0x1800_0000 {
        let opc = (insn >> 30) & 3;
        if opc > 1 {
            return Op::Fallback(insn);
        }
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::LoadLit { rt: rd, addr: pc.wrapping_add(off as u64), is64: opc == 1 };
    }
    if (insn & 0x3F00_0000) == 0x3900_0000
        || (insn & 0x3F20_0000) == 0x3800_0000
        || (insn & 0x3F20_0C00) == 0x3820_0800
    {
        let size_bits = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let size = 1u8 << size_bits;
        let (offset, rm2, opt, scaled, mode) = if (insn & 0x3F00_0000) == 0x3900_0000 {
            ((u64::from((insn >> 10) & 0xFFF) << size_bits) as i64, 0, 0, false, 0)
        } else if (insn & 0x3F20_0C00) == 0x3820_0800 {
            let opt = ((insn >> 13) & 7) as u8;
            if !matches!(opt, 2 | 3 | 6) {
                return Op::Fallback(insn);
            }
            (0, ((insn >> 16) & 31) as u8, opt, (insn >> 12) & 1 != 0, 2)
        } else {
            let mode = ((insn >> 10) & 3) as u8;
            if mode == 2 {
                return Op::Fallback(insn);
            }
            (sext(u64::from((insn >> 12) & 0x1FF), 9), 0, 0, false, mode)
        };
        if opc == 0 {
            return Op::Store { rt: rd, rn, offset, rm: rm2, opt, scaled, mode, size };
        }
        if size_bits == 3 && opc >= 2 {
            return if mode == 0 && (insn & 0x3F00_0000) == 0x3900_0000 {
                Op::Nop // PRFM hint, parity with tier-1
            } else {
                Op::Fallback(insn)
            };
        }
        let sign = opc >= 2;
        return Op::Load {
            rt: rd, rn, offset, rm: rm2, opt, scaled, mode, size, sign,
            dst64: if sign { opc == 2 } else { size_bits == 3 },
        };
    }
    Op::Fallback(insn)
}

/// Static guest-register use counts for pinning decisions.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
fn reg_freq(ops: &[Op]) -> [u32; 31] {
    let mut f = [0u32; 31];
    let mut bump = |r: u8| {
        if r < 31 {
            f[r as usize] += 1;
        }
    };
    for op in ops {
        match *op {
            Op::MovWide { rd, .. } | Op::Adr { rd, .. } => bump(rd),
            Op::AddImm { rd, rn, .. } | Op::LogicImm { rd, rn, .. } => {
                bump(rd);
                bump(rn);
            }
            Op::AddReg { rd, rn, rm, .. }
            | Op::LogicReg { rd, rn, rm, .. }
            | Op::Div { rd, rn, rm, .. }
            | Op::ShiftVar { rd, rn, rm, .. }
            | Op::Csel { rd, rn, rm, .. }
            | Op::AddExt { rd, rn, rm, .. }
            | Op::Extr { rd, rn, rm, .. } => {
                bump(rd);
                bump(rn);
                bump(rm);
            }
            Op::Madd { rd, rn, rm, ra, .. } | Op::MaddLong { rd, rn, rm, ra, .. } => {
                bump(rd);
                bump(rn);
                bump(rm);
                bump(ra);
            }
            Op::Ccmp { rn, rm, imm, .. } => {
                bump(rn);
                if !imm {
                    bump(rm);
                }
            }
            Op::OneSrc { rd, rn, .. } | Op::Bitfield { rd, rn, .. } => {
                bump(rd);
                bump(rn);
            }
            Op::Load { rt, rn, rm, mode, .. } => {
                bump(rt);
                bump(rn);
                if mode == 2 {
                    bump(rm);
                }
            }
            Op::Store { rt, rn, rm, mode, .. } => {
                bump(rt);
                bump(rn);
                if mode == 2 {
                    bump(rm);
                }
            }
            Op::LoadLit { rt, .. } => bump(rt),
            Op::Pair { rt, rt2, rn, .. } => {
                bump(rt);
                bump(rt2);
                bump(rn);
            }
            Op::Cbz { rt, .. } | Op::Tbz { rt, .. } => bump(rt),
            Op::BranchReg { rn, .. } => bump(rn),
            Op::Branch { link, .. } => {
                if link {
                    bump(30);
                }
            }
            _ => {}
        }
    }
    f
}

// ------------------------------------------------------------------
// x86_64 emitter.
//
// Pinned host registers for the whole block:
//   rbx = &NativeState        r12 = arena host base
//   r13 = arena guest base    r14 = arena length (unused: baked)
//   r15 = flags, x86 layout   rbp = remaining budget (i64)
//   rsi,rdi,r8,r9,r10,r11 = pinned guest registers (up to 6)
// Temps: rax, rcx, rdx. Nothing else is touched; callee-saved
// rbx/rbp/r12-r15 are pushed/popped around the block.
// ------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
mod x64 {
    pub const RAX: u8 = 0;
    pub const RCX: u8 = 1;
    pub const RDX: u8 = 2;
    pub const RBX: u8 = 3;
    pub const RSP: u8 = 4;
    pub const RBP: u8 = 5;
    pub const RSI: u8 = 6;
    pub const RDI: u8 = 7;
    pub const R8: u8 = 8;
    pub const R9: u8 = 9;
    pub const R10: u8 = 10;
    pub const R11: u8 = 11;
    pub const R12: u8 = 12;
    pub const R13: u8 = 13;
    pub const R14: u8 = 14;
    pub const R15: u8 = 15;

    pub const OFF_SP: i32 = 248;
    pub const OFF_PC: i32 = 256;
    pub const OFF_NZCV: i32 = 264;
    pub const OFF_EXIT: i32 = 268;
    pub const OFF_INFO: i32 = 272;
    pub const OFF_BUDGET: i32 = 280;

    /// Exit-kind codes written to NativeState.exit by stubs.
    pub const X_BRANCH: u32 = 0;
    pub const X_BUDGET: u32 = 1;
    pub const X_SVC: u32 = 2;
    pub const X_BRK: u32 = 3;
    pub const X_FALLBACK: u32 = 4;
    pub const X_FAULT: u32 = 5;
    pub const X_MEMMISS_R: u32 = 6;
    pub const X_MEMMISS_W: u32 = 7;

    pub struct E {
        pub buf: Vec<u8>,
        /// (patch position of rel32, target) resolved at finish.
        pub fixups: Vec<(usize, Fix)>,
    }

    #[derive(Clone, Copy)]
    pub enum Fix {
        /// Guest PC inside the block -> code offset of its label.
        Label(u64),
        /// Exit stub index -> its code offset.
        Stub(usize),
        /// Absolute code offset (forward skip inside one op).
        Offset(usize),
    }

    impl E {
        pub fn new() -> Self {
            Self { buf: Vec::with_capacity(1024), fixups: Vec::new() }
        }
        pub fn b(&mut self, v: u8) {
            self.buf.push(v);
        }
        pub fn bytes(&mut self, v: &[u8]) {
            self.buf.extend_from_slice(v);
        }
        pub fn imm32(&mut self, v: u32) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        pub fn imm64(&mut self, v: u64) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        fn rex(&mut self, w: bool, reg: u8, rm: u8) {
            let r = 0x40
                | if w { 8 } else { 0 }
                | if reg >= 8 { 4 } else { 0 }
                | if rm >= 8 { 1 } else { 0 };
            if r != 0x40 || w {
                self.b(r);
            }
        }
        fn modrm(&mut self, mode: u8, reg: u8, rm: u8) {
            self.b((mode << 6) | ((reg & 7) << 3) | (rm & 7));
        }
        /// opcode reg, rm (register-direct). `op` is 1 or 2 bytes
        /// (0x0F-prefixed forms pass [0x0F, x]).
        pub fn rr(&mut self, op: &[u8], reg: u8, rm: u8, is64: bool) {
            self.rex(is64, reg, rm);
            self.bytes(op);
            self.modrm(3, reg, rm);
        }
        /// opcode reg, [rbx + disp32] (state field / guest reg).
        pub fn r_state(&mut self, op: &[u8], reg: u8, disp: i32, is64: bool) {
            self.rex(is64, reg, RBX);
            self.bytes(op);
            self.modrm(2, reg, RBX);
            self.imm32(disp as u32);
        }
        /// opcode [rbx + disp32], reg.
        pub fn state_r(&mut self, op: &[u8], reg: u8, disp: i32, is64: bool) {
            self.r_state(op, reg, disp, is64);
        }
        /// opcode reg, [r12 + rcx + disp] (arena access; rcx holds
        /// the checked guest offset).
        pub fn r_arena(&mut self, op: &[u8], reg: u8, disp: i32, is64: bool) {
            self.rex(is64, reg, R12);
            self.bytes(op);
            if disp == 0 {
                self.modrm(1, reg, RSP); // rm=4 => SIB follows
                self.b(0x0C); // scale 0, index rcx, base r12
                self.b(0); // disp8 = 0 (mod=1: r12 base needs disp)
            } else {
                self.modrm(2, reg, RSP);
                self.b(0x0C);
                self.imm32(disp as u32);
            }
        }
        /// opcode reg, [rcx + disp32] (table mode: rcx is the
        /// checked host address).
        pub fn r_host(&mut self, op: &[u8], reg: u8, disp: i32, is64: bool) {
            self.rex(is64, reg, RCX);
            self.bytes(op);
            self.modrm(2, reg, RCX);
            self.imm32(disp as u32);
        }
        pub fn push(&mut self, r: u8) {
            if r >= 8 {
                self.b(0x41);
            }
            self.b(0x50 + (r & 7));
        }
        pub fn pop(&mut self, r: u8) {
            if r >= 8 {
                self.b(0x41);
            }
            self.b(0x58 + (r & 7));
        }
        pub fn mov_rr(&mut self, dst: u8, src: u8, is64: bool) {
            if dst != src || !is64 {
                self.rr(&[0x89], src, dst, is64);
            }
        }
        pub fn mov_imm64(&mut self, dst: u8, v: u64) {
            if v <= 0xFFFF_FFFF {
                // mov dst32, imm32 (zero-extends)
                if dst >= 8 {
                    self.b(0x41);
                }
                self.b(0xB8 + (dst & 7));
                self.imm32(v as u32);
            } else if (v as i64) >= -0x8000_0000 && (v as i64) < 0 {
                // mov dst, imm32 sign-extended (C7 /0)
                self.rex(true, 0, dst);
                self.b(0xC7);
                self.modrm(3, 0, dst);
                self.imm32(v as u32);
            } else {
                self.rex(true, 0, dst);
                self.b(0xB8 + (dst & 7));
                self.imm64(v);
            }
        }
        /// ALU op (digit: add0 or1 and4 sub5 xor6 cmp7) reg, imm.
        pub fn alu_ri(&mut self, digit: u8, dst: u8, imm: i64, is64: bool) {
            if (-128..=127).contains(&imm) {
                self.rex(is64, 0, dst);
                self.b(0x83);
                self.modrm(3, digit, dst);
                self.b(imm as u8);
            } else {
                self.rex(is64, 0, dst);
                self.b(0x81);
                self.modrm(3, digit, dst);
                self.imm32(imm as u32);
            }
        }
        /// Shift reg by imm8 (digit: rol0 ror1 shl4 shr5 sar7).
        pub fn shift_ri(&mut self, digit: u8, dst: u8, amount: u8, is64: bool) {
            if amount == 0 {
                return;
            }
            self.rex(is64, 0, dst);
            self.b(0xC1);
            self.modrm(3, digit, dst);
            self.b(amount);
        }
        /// Shift reg by cl.
        pub fn shift_rcl(&mut self, digit: u8, dst: u8, is64: bool) {
            self.rex(is64, 0, dst);
            self.b(0xD3);
            self.modrm(3, digit, dst);
        }
        pub fn jmp_fix(&mut self, fix: Fix) {
            self.b(0xE9);
            let pos = self.buf.len();
            self.imm32(0);
            self.fixups.push((pos, fix));
        }
        /// jcc rel32; cc is the x86 condition nibble.
        pub fn jcc_fix(&mut self, cc: u8, fix: Fix) {
            self.b(0x0F);
            self.b(0x80 + cc);
            let pos = self.buf.len();
            self.imm32(0);
            self.fixups.push((pos, fix));
        }
        /// Placeholder jcc to a forward offset patched by caller
        /// via Fix::Offset once known; returns fixup index.
        pub fn jcc_fwd(&mut self, cc: u8) -> usize {
            self.b(0x0F);
            self.b(0x80 + cc);
            let pos = self.buf.len();
            self.imm32(0);
            self.fixups.push((pos, Fix::Offset(usize::MAX)));
            self.fixups.len() - 1
        }
        pub fn jmp_fwd(&mut self) -> usize {
            self.b(0xE9);
            let pos = self.buf.len();
            self.imm32(0);
            self.fixups.push((pos, Fix::Offset(usize::MAX)));
            self.fixups.len() - 1
        }
        pub fn patch_fwd(&mut self, idx: usize) {
            let here = self.buf.len();
            self.fixups[idx].1 = Fix::Offset(here);
        }
    }
}

// ------------------------------------------------------------------
// Block compiler (x86_64).
// ------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
mod compile_x64 {
    use super::x64::*;
    use super::{reg_freq, Op};
    use std::collections::HashMap;

    #[derive(Clone, Copy)]
    enum StubPc {
        Imm(u64),
        Rax,
    }
    #[derive(Clone, Copy)]
    enum StubInfo {
        Imm(u64),
        Rdx,
    }
    #[derive(Clone, Copy)]
    struct Stub {
        kind: u32,
        pc: StubPc,
        info: StubInfo,
    }

    pub struct Compiler {
        e: E,
        labels: HashMap<u64, usize>,
        stubs: Vec<Stub>,
        /// guest reg -> pinned host reg
        pinned: [Option<u8>; 31],
        pinned_list: Vec<(u8, u8)>,
        arena_len: u64,
        table_mode: bool,
        start_pc: u64,
        end_pc: u64,
    }

    const PIN_HOSTS: [u8; 6] = [RSI, RDI, R8, R9, R10, R11];

    impl Compiler {
        pub fn new(start_pc: u64, ops: &[Op], arena_len: u64, table_mode: bool) -> Self {
            let freq = reg_freq(ops);
            let mut order: Vec<u8> = (0..31).collect();
            order.sort_by_key(|&r| std::cmp::Reverse(freq[r as usize]));
            let mut pinned = [None; 31];
            let mut pinned_list = Vec::new();
            for (i, &g) in order.iter().take(PIN_HOSTS.len()).enumerate() {
                if freq[g as usize] == 0 {
                    break;
                }
                pinned[g as usize] = Some(PIN_HOSTS[i]);
                pinned_list.push((g, PIN_HOSTS[i]));
            }
            Self {
                e: E::new(),
                labels: HashMap::new(),
                stubs: Vec::new(),
                pinned,
                pinned_list,
                arena_len,
                table_mode,
                start_pc,
                end_pc: start_pc + (ops.len() as u64) * 4,
            }
        }

        fn stub(&mut self, kind: u32, pc: StubPc, info: StubInfo) -> usize {
            self.stubs.push(Stub { kind, pc, info });
            self.stubs.len() - 1
        }
        fn jmp_stub(&mut self, kind: u32, pc: StubPc, info: StubInfo) {
            let s = self.stub(kind, pc, info);
            self.e.jmp_fix(Fix::Stub(s));
        }
        fn internal(&self, target: u64) -> bool {
            target >= self.start_pc && target < self.end_pc && target % 4 == 0
        }
        /// Charge budget for a taken back-edge to `target` from
        /// `pc`; exits Budget (pc=target) when exhausted.
        fn charge_back_edge(&mut self, pc: u64, target: u64) {
            let body = ((pc - target) / 4 + 1) as i64;
            self.e.alu_ri(5, RBP, body, true); // sub rbp, body
            self.e.alu_ri(7, RBP, 0, true); // cmp rbp, 0
            let s = self.stub(X_BUDGET, StubPc::Imm(target), StubInfo::Imm(0));
            self.e.jcc_fix(0xE, Fix::Stub(s)); // jle
        }
        /// Conditional branch to guest target (taken when cc).
        fn branch_cc(&mut self, cc: u8, pc: u64, target: u64) {
            if self.internal(target) {
                if target <= pc {
                    // Taken path charges budget, then jumps.
                    let taken = self.e.jcc_fwd(cc);
                    let done = self.e.jmp_fwd();
                    self.e.patch_fwd(taken);
                    self.charge_back_edge(pc, target);
                    self.e.jmp_fix(Fix::Label(target));
                    self.e.patch_fwd(done);
                } else {
                    self.e.jcc_fix(cc, Fix::Label(target));
                }
            } else {
                let s = self.stub(X_BRANCH, StubPc::Imm(target), StubInfo::Imm(0));
                self.e.jcc_fix(cc, Fix::Stub(s));
            }
        }
        fn branch_always(&mut self, pc: u64, target: u64) {
            if self.internal(target) {
                if target <= pc {
                    self.charge_back_edge(pc, target);
                }
                self.e.jmp_fix(Fix::Label(target));
            } else {
                self.jmp_stub(X_BRANCH, StubPc::Imm(target), StubInfo::Imm(0));
            }
        }

        /// tmp = guest reg (31 = xzr, or sp when `sp_sem`).
        fn load_guest(&mut self, tmp: u8, guest: u8, is64: bool, sp_sem: bool) {
            if guest == 31 {
                if sp_sem {
                    self.e.r_state(&[0x8B], tmp, OFF_SP, is64);
                } else {
                    self.e.rr(&[0x31], tmp, tmp, false); // xor tmp,tmp
                }
            } else if let Some(host) = self.pinned[guest as usize] {
                self.e.mov_rr(tmp, host, is64);
            } else {
                self.e.r_state(&[0x8B], tmp, (guest as i32) * 8, is64);
            }
        }
        /// guest reg = tmp (31 discarded, or sp when `sp_sem`).
        /// 32-bit writes zero-extend, including the memory form.
        fn store_guest(&mut self, guest: u8, tmp: u8, is64: bool, sp_sem: bool) {
            if guest == 31 {
                if sp_sem {
                    self.e.state_r(&[0x89], tmp, OFF_SP, is64);
                    if !is64 {
                        self.store_state_imm32(OFF_SP + 4, 0);
                    }
                }
            } else if let Some(host) = self.pinned[guest as usize] {
                self.e.mov_rr(host, tmp, is64);
            } else {
                self.e.state_r(&[0x89], tmp, (guest as i32) * 8, is64);
                if !is64 {
                    self.store_state_imm32((guest as i32) * 8 + 4, 0);
                }
            }
        }
        fn store_state_imm32(&mut self, disp: i32, v: u32) {
            self.e.b(0xC7);
            self.e.buf.push((2 << 6) | (0 << 3) | (RBX & 7));
            self.e.imm32(disp as u32);
            self.e.imm32(v);
        }
        fn set_link(&mut self, pc: u64) {
            if let Some(host) = self.pinned[30] {
                self.e.mov_imm64(host, pc + 4);
            } else {
                self.e.mov_imm64(RAX, pc + 4);
                self.e.state_r(&[0x89], RAX, 30 * 8, true);
            }
        }

        /// Capture host flags into r15 after a flag-setting op.
        /// Clobbers rax. Result must already be stored.
        fn capture_flags(&mut self, sub: bool, logical: bool) {
            self.e.b(0x9F); // lahf
            self.e.bytes(&[0x0F, 0x90]); // seto al
            self.e.buf.push((3 << 6) | RAX);
            self.e.rr(&[0x0F, 0xB7], RAX, RAX, false); // movzx eax, ax
            if logical {
                self.e.alu_ri(4, RAX, 0xC000, false); // and eax, SF|ZF
            }
            if sub {
                self.e.alu_ri(1, RAX, 0x1_0000, false); // or eax, invert
            }
            self.e.mov_rr(R15, RAX, false);
        }

        /// dl = 1 if ARM condition holds else 0. Clobbers rcx, rdx.
        fn eval_cond(&mut self, cond: u8) {
            // bt r15d, bit; setc reg8
            let getbit = |e: &mut E, bit: u8, dst: u8| {
                e.b(0x41); // REX.B for r15
                e.bytes(&[0x0F, 0xBA]);
                e.buf.push((3 << 6) | (4 << 3) | (R15 & 7));
                e.b(bit);
                e.bytes(&[0x0F, 0x92]); // setc dst8
                if dst >= 4 {
                    // setc dl/cl need no REX (dl=2, cl=1 encodings)
                }
                e.buf.push((3 << 6) | (dst & 7));
            };
            let get_c = |e: &mut E, dst: u8, scratch: u8| {
                getbit(e, 8, dst); // x86 CF
                getbit(e, 16, scratch); // invert bit
                e.bytes(&[0x30]); // xor dst8, scratch8
                e.buf.push((3 << 6) | ((scratch & 7) << 3) | (dst & 7));
            };
            match (cond >> 1) & 7 {
                0 => getbit(&mut self.e, 14, RDX), // Z
                1 => get_c(&mut self.e, RDX, RCX), // C
                2 => getbit(&mut self.e, 15, RDX), // N
                3 => getbit(&mut self.e, 0, RDX),  // V
                4 => {
                    // HI: C && !Z
                    get_c(&mut self.e, RDX, RCX);
                    getbit(&mut self.e, 14, RCX);
                    self.e.bytes(&[0xF6]); // not cl
                    self.e.buf.push((3 << 6) | (2 << 3) | RCX);
                    self.e.bytes(&[0x20]); // and dl, cl
                    self.e.buf.push((3 << 6) | (RCX << 3) | RDX);
                    self.e.alu_ri(4, RDX, 1, false); // and edx, 1
                }
                5 | 6 => {
                    // GE: N == V ; GT: !Z && N == V
                    getbit(&mut self.e, 15, RDX);
                    getbit(&mut self.e, 0, RCX);
                    self.e.bytes(&[0x30]); // xor dl, cl
                    self.e.buf.push((3 << 6) | (RCX << 3) | RDX);
                    self.e.bytes(&[0x80]); // xor dl, 1
                    self.e.buf.push((3 << 6) | (6 << 3) | RDX);
                    self.e.b(1);
                    if (cond >> 1) & 7 == 6 {
                        getbit(&mut self.e, 14, RCX);
                        self.e.bytes(&[0xF6]); // not cl
                        self.e.buf.push((3 << 6) | (2 << 3) | RCX);
                        self.e.bytes(&[0x20]); // and dl, cl
                        self.e.buf.push((3 << 6) | (RCX << 3) | RDX);
                        self.e.alu_ri(4, RDX, 1, false);
                    }
                }
                _ => {
                    self.e.mov_imm64(RDX, 1);
                }
            }
            if cond & 1 != 0 && cond & 0xE != 0xE {
                self.e.bytes(&[0x80]); // xor dl, 1
                self.e.buf.push((3 << 6) | (6 << 3) | RDX);
                self.e.b(1);
            }
        }

        /// rdx = shifted (optionally inverted) rm operand.
        fn shifted_operand(&mut self, rm: u8, shift: u8, amount: u8, is64: bool, invert: bool) {
            if !is64 && amount >= 32 && shift != 3 {
                if shift == 2 {
                    // ASR by >=32: sign fill from bit31
                    self.load_guest(RDX, rm, false, false);
                    self.e.shift_ri(7, RDX, 31, false);
                } else {
                    self.e.rr(&[0x31], RDX, RDX, false);
                }
            } else {
                self.load_guest(RDX, rm, is64, false);
                let digit = [4u8, 5, 7, 1][shift as usize];
                let amt = if is64 { amount } else { amount & 31 };
                self.e.shift_ri(digit, RDX, amt, is64);
            }
            if invert {
                // not rdx / edx
                self.e.buf.push(if is64 { 0x48 } else { 0x40 });
                self.e.b(0xF7);
                self.e.buf.push((3 << 6) | (2 << 3) | RDX);
            }
        }

        /// Bounds-check guest address in rax for `total` bytes;
        /// on success rcx = guest offset. Fault exits with
        /// info = faulting address. `pushed` = a saved base is on
        /// the stack and must be popped on the fault path.
        fn check_addr(&mut self, pc: u64, total: u64, pushed: bool, write: bool) {
            if self.table_mode {
                // rcx = slot offset; r12 = MemTable base.
                self.e.mov_rr(RCX, RAX, true);
                self.e.shift_ri(5, RCX, 12, true);
                self.e.mov_rr(RDX, RAX, true);
                self.e.shift_ri(5, RDX, 22, true);
                self.e.rr(&[0x31], RDX, RCX, true); // xor rcx, rdx
                self.e.mov_rr(RDX, RAX, true);
                self.e.shift_ri(5, RDX, 32, true);
                self.e.rr(&[0x31], RDX, RCX, true);
                self.e.alu_ri(4, RCX, 1023, true); // and rcx, 1023
                self.e.shift_ri(4, RCX, 5, true); // shl rcx, 5
                let mut misses = Vec::new();
                self.e.r_arena(&[0x8B], RDX, 0, true); // rdx = base
                self.e.rr(&[0x39], RDX, RAX, true); // cmp rax, rdx
                misses.push(self.e.jcc_fwd(0x2)); // jb miss
                self.e.r_arena(&[0x8B], RDX, 8, true); // rdx = end
                self.e.alu_ri(5, RDX, total as i64, true); // sub rdx, total
                self.e.rr(&[0x39], RDX, RAX, true); // cmp rax, rdx
                misses.push(self.e.jcc_fwd(0x7)); // ja miss
                if write {
                    // cmp byte [r12+rcx+24], 0 ; jne miss (exec store)
                    self.e.bytes(&[0x41, 0x80, 0x7C, 0x0C, 24, 0]);
                    misses.push(self.e.jcc_fwd(0x5));
                }
                self.e.r_arena(&[0x8B], RCX, 16, true); // rcx = bias
                self.e.rr(&[0x01], RAX, RCX, true); // add rcx, rax
                let done = self.e.jmp_fwd();
                for m in misses {
                    self.e.patch_fwd(m);
                }
                self.e.mov_rr(RDX, RAX, true); // miss addr -> info
                if pushed {
                    self.e.pop(RCX);
                }
                self.jmp_stub(
                    if write { X_MEMMISS_W } else { X_MEMMISS_R },
                    StubPc::Imm(pc),
                    StubInfo::Rdx,
                );
                self.e.patch_fwd(done);
                return;
            }
            self.e.mov_rr(RCX, RAX, true);
            self.e.rr(&[0x29], R13, RCX, true); // sub rcx, r13
            let limit = self.arena_len.saturating_sub(total);
            if limit <= 0x7FFF_FFFF {
                self.e.alu_ri(7, RCX, limit as i64, true); // cmp rcx, limit
            } else {
                self.e.mov_imm64(RDX, limit);
                self.e.rr(&[0x39], RDX, RCX, true); // cmp rcx, rdx
            }
            let ok = self.e.jcc_fwd(0x6); // jbe ok (unsigned <=)
            self.e.mov_rr(RDX, RAX, true); // fault addr -> info
            if pushed {
                self.e.pop(RCX);
            }
            self.jmp_stub(X_FAULT, StubPc::Imm(pc), StubInfo::Rdx);
            self.e.patch_fwd(ok);
        }

        /// rax = arena[rcx + disp] loaded per size/sign.
        fn arena_load(&mut self, disp: i32, size: u8, sign: bool) {
            let (op, is64): (&[u8], bool) = match (size, sign) {
                (1, false) => (&[0x0F, 0xB6], false),
                (1, true) => (&[0x0F, 0xBE], true),
                (2, false) => (&[0x0F, 0xB7], false),
                (2, true) => (&[0x0F, 0xBF], true),
                (4, false) => (&[0x8B], false),
                (4, true) => (&[0x63], true),
                _ => (&[0x8B], true),
            };
            if self.table_mode {
                self.e.r_host(op, RAX, disp, is64);
            } else {
                self.e.r_arena(op, RAX, disp, is64);
            }
        }
        /// arena[rcx + disp] = guest reg rt (low `size` bytes).
        fn arena_store(&mut self, disp: i32, size: u8, rt: u8) {
            let src = if rt < 31 {
                if let Some(host) = self.pinned[rt as usize] {
                    Some(host)
                } else {
                    None
                }
            } else {
                None
            };
            let reg = match src {
                Some(host) => host,
                None => {
                    self.load_guest(RAX, rt, true, false);
                    RAX
                }
            };
            if size == 2 {
                self.e.b(0x66);
            }
            let op: &[u8] = if size == 1 { &[0x88] } else { &[0x89] };
            if self.table_mode {
                // Byte store from sil/dil needs a REX prefix or
                // the encoding means ah/bh; r_host only emits REX
                // for extended regs / 64-bit operands.
                if size == 1 && (4..8).contains(&reg) {
                    self.e.b(0x40);
                }
                self.e.r_host(op, reg, disp, size == 8);
            } else {
                self.e.r_arena(op, reg, disp, size == 8);
            }
        }
    }

    impl Compiler {
        /// Address computation for single load/store: rax = guest
        /// address. When writeback applies, base is pushed first
        /// (caller pops it on success and on fault via check_addr).
        fn ls_addr(&mut self, rn: u8, offset: i64, rm: u8, opt: u8, scaled: bool, mode: u8, size: u8) {
            self.load_guest(RAX, rn, true, true);
            if mode == 1 || mode == 3 {
                self.e.push(RAX);
            }
            match mode {
                1 => {} // post: addr = base
                2 => {
                    self.load_guest(RDX, rm, true, false);
                    match opt {
                        2 => self.e.mov_rr(RDX, RDX, false), // uxtw
                        6 => {
                            // movsxd rdx, edx
                            self.e.rr(&[0x63], RDX, RDX, true);
                        }
                        _ => {}
                    }
                    if scaled {
                        self.e.shift_ri(4, RDX, size.trailing_zeros() as u8, true);
                    }
                    self.e.rr(&[0x01], RDX, RAX, true); // add rax, rdx
                }
                _ => {
                    if offset != 0 {
                        self.e.alu_ri(0, RAX, offset, true);
                    }
                }
            }
        }
        /// After successful access with writeback: pop base,
        /// rn = base + offset.
        fn ls_writeback(&mut self, rn: u8, offset: i64) {
            self.e.pop(RDX);
            if offset != 0 {
                self.e.alu_ri(0, RDX, offset, true);
            }
            self.store_guest(rn, RDX, true, true);
        }

        fn emit_op(&mut self, op: Op, pc: u64) {
            match op {
                Op::Nop => {}
                Op::MovWide { rd, imm, shift, kind, is64 } => {
                    match kind {
                        2 => {
                            let v = if is64 {
                                imm << shift
                            } else if shift >= 32 {
                                0
                            } else {
                                (imm << shift) & 0xFFFF_FFFF
                            };
                            self.e.mov_imm64(RAX, v);
                        }
                        0 => {
                            let v = !(imm << shift);
                            self.e.mov_imm64(RAX, if is64 { v } else { v & 0xFFFF_FFFF });
                        }
                        _ => {
                            // MOVK: insert imm16 into old value.
                            self.load_guest(RAX, rd, is64, false);
                            if is64 || shift < 32 {
                                let mask = 0xFFFFu64 << shift;
                                self.e.mov_imm64(RDX, !mask);
                                self.e.rr(&[0x21], RDX, RAX, is64); // and
                                self.e.mov_imm64(RDX, imm << shift);
                                self.e.rr(&[0x09], RDX, RAX, is64); // or
                            }
                        }
                    }
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::Adr { rd, value } => {
                    self.e.mov_imm64(RAX, value);
                    self.store_guest(rd, RAX, true, false);
                }
                Op::AddImm { rd, rn, imm, sub, flags, is64 } => {
                    let digit = if sub { 5 } else { 0 };
                    if rd == rn && rd < 31 {
                        if let Some(host) = self.pinned[rd as usize] {
                            self.e.alu_ri(digit, host, imm as i64, is64);
                            if flags {
                                self.capture_flags(sub, false);
                            }
                            return;
                        }
                    }
                    self.load_guest(RAX, rn, is64, true);
                    self.e.alu_ri(digit, RAX, imm as i64, is64);
                    if flags {
                        self.store_guest(rd, RAX, is64, false);
                        self.capture_flags(sub, false);
                    } else {
                        self.store_guest(rd, RAX, is64, true);
                    }
                }
                Op::LogicImm { rd, rn, imm, opc, is64 } => {
                    self.e.mov_imm64(RDX, imm);
                    if rd == rn && rd < 31 {
                        if let Some(host) = self.pinned[rd as usize] {
                            self.e.rr(&[[0x21, 0x09, 0x31, 0x21][opc as usize]], RDX, host, is64);
                            if opc == 3 {
                                self.capture_flags(false, true);
                            }
                            return;
                        }
                    }
                    self.load_guest(RAX, rn, is64, false);
                    self.e.rr(&[[0x21, 0x09, 0x31, 0x21][opc as usize]], RDX, RAX, is64);
                    self.store_guest(rd, RAX, is64, opc != 3);
                    if opc == 3 {
                        self.capture_flags(false, true);
                    }
                }
                Op::AddReg { rd, rn, rm, shift, amount, sub, flags, is64 } => {
                    self.shifted_operand(rm, shift, amount, is64, false);
                    let opcode: &[u8] = if sub { &[0x29] } else { &[0x01] };
                    if rd == rn && rd < 31 {
                        if let Some(host) = self.pinned[rd as usize] {
                            self.e.rr(opcode, RDX, host, is64);
                            if flags {
                                self.capture_flags(sub, false);
                            }
                            return;
                        }
                    }
                    self.load_guest(RAX, rn, is64, false);
                    self.e.rr(opcode, RDX, RAX, is64);
                    self.store_guest(rd, RAX, is64, false);
                    if flags {
                        self.capture_flags(sub, false);
                    }
                }
                Op::LogicReg { rd, rn, rm, shift, amount, opc, invert, is64 } => {
                    self.shifted_operand(rm, shift, amount, is64, invert);
                    let opcode: &[u8] = [&[0x21u8][..], &[0x09][..], &[0x31][..], &[0x21][..]][opc as usize];
                    if rd == rn && rd < 31 {
                        if let Some(host) = self.pinned[rd as usize] {
                            self.e.rr(opcode, RDX, host, is64);
                            if opc == 3 {
                                self.capture_flags(false, true);
                            }
                            return;
                        }
                    }
                    self.load_guest(RAX, rn, is64, false);
                    self.e.rr(opcode, RDX, RAX, is64);
                    self.store_guest(rd, RAX, is64, false);
                    if opc == 3 {
                        self.capture_flags(false, true);
                    }
                }
                Op::Madd { rd, rn, rm, ra, sub, is64 } => {
                    self.load_guest(RAX, rn, is64, false);
                    self.load_guest(RDX, rm, is64, false);
                    self.e.rr(&[0x0F, 0xAF], RAX, RDX, is64); // imul rax, rdx
                    self.load_guest(RDX, ra, is64, false);
                    if sub {
                        self.e.rr(&[0x29], RAX, RDX, is64); // sub rdx, rax
                        self.e.mov_rr(RAX, RDX, is64);
                    } else {
                        self.e.rr(&[0x01], RDX, RAX, is64); // add rax, rdx
                    }
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::MaddLong { rd, rn, rm, ra, op, sub } => {
                    match op {
                        1 => {
                            // SMADDL/SMSUBL
                            self.load_guest(RAX, rn, false, false);
                            self.e.rr(&[0x63], RAX, RAX, true);
                            self.load_guest(RDX, rm, false, false);
                            self.e.rr(&[0x63], RDX, RDX, true);
                            self.e.rr(&[0x0F, 0xAF], RAX, RDX, true);
                        }
                        5 => {
                            // UMADDL/UMSUBL
                            self.load_guest(RAX, rn, false, false);
                            self.load_guest(RDX, rm, false, false);
                            self.e.rr(&[0x0F, 0xAF], RAX, RDX, true);
                        }
                        2 => {
                            // SMULH: rdx:rax = rax * rcx (signed)
                            self.load_guest(RAX, rn, true, false);
                            self.load_guest(RCX, rm, true, false);
                            self.e.buf.push(0x48);
                            self.e.b(0xF7);
                            self.e.buf.push((3 << 6) | (5 << 3) | RCX);
                            self.e.mov_rr(RAX, RDX, true);
                        }
                        _ => {
                            // UMULH
                            self.load_guest(RAX, rn, true, false);
                            self.load_guest(RCX, rm, true, false);
                            self.e.buf.push(0x48);
                            self.e.b(0xF7);
                            self.e.buf.push((3 << 6) | (4 << 3) | RCX);
                            self.e.mov_rr(RAX, RDX, true);
                        }
                    }
                    if op == 1 || op == 5 {
                        self.load_guest(RDX, ra, true, false);
                        if sub {
                            self.e.rr(&[0x29], RAX, RDX, true);
                            self.e.mov_rr(RAX, RDX, true);
                        } else {
                            self.e.rr(&[0x01], RDX, RAX, true);
                        }
                    }
                    self.store_guest(rd, RAX, true, false);
                }
                Op::Div { rd, rn, rm, signed, is64 } => {
                    self.load_guest(RAX, rn, is64, false);
                    self.load_guest(RCX, rm, is64, false);
                    self.e.rr(&[0x85], RCX, RCX, is64); // test rcx, rcx
                    let do_div = self.e.jcc_fwd(0x5); // jne
                    self.e.rr(&[0x31], RAX, RAX, false); // result 0
                    let done1 = self.e.jmp_fwd();
                    self.e.patch_fwd(do_div);
                    if signed {
                        // INT_MIN / -1 wraps to INT_MIN (no trap).
                        self.e.mov_imm64(RDX, if is64 { 0x8000_0000_0000_0000 } else { 0x8000_0000 });
                        self.e.rr(&[0x39], RDX, RAX, is64); // cmp rax, rdx
                        let ok1 = self.e.jcc_fwd(0x5); // jne do
                        self.e.alu_ri(7, RCX, -1, is64); // cmp rcx, -1
                        let ok2 = self.e.jcc_fwd(0x5);
                        let done2 = self.e.jmp_fwd(); // rax already INT_MIN
                        self.e.patch_fwd(ok1);
                        self.e.patch_fwd(ok2);
                        if is64 {
                            self.e.bytes(&[0x48, 0x99]); // cqo
                        } else {
                            self.e.b(0x99); // cdq
                        }
                        self.e.buf.push(if is64 { 0x48 } else { 0x40 });
                        self.e.b(0xF7);
                        self.e.buf.push((3 << 6) | (7 << 3) | RCX); // idiv rcx
                        self.e.patch_fwd(done2);
                    } else {
                        self.e.rr(&[0x31], RDX, RDX, false); // xor edx, edx
                        self.e.buf.push(if is64 { 0x48 } else { 0x40 });
                        self.e.b(0xF7);
                        self.e.buf.push((3 << 6) | (6 << 3) | RCX); // div rcx
                    }
                    self.e.patch_fwd(done1);
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::ShiftVar { rd, rn, rm, kind, is64 } => {
                    self.load_guest(RAX, rn, is64, false);
                    self.load_guest(RCX, rm, true, false);
                    self.e.shift_rcl([4u8, 5, 7, 1][kind as usize], RAX, is64);
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::Csel { rd, rn, rm, cond, op, o2, is64 } => {
                    self.eval_cond(cond); // dl
                    self.load_guest(RAX, rn, is64, false);
                    self.load_guest(RCX, rm, is64, false);
                    if op {
                        self.e.buf.push(if is64 { 0x48 } else { 0x40 });
                        self.e.b(0xF7);
                        self.e.buf.push((3 << 6) | (2 << 3) | RCX); // not rcx
                    }
                    if o2 {
                        self.e.alu_ri(0, RCX, 1, is64);
                    }
                    self.e.bytes(&[0x84]); // test dl, dl
                    self.e.buf.push((3 << 6) | (RDX << 3) | RDX);
                    self.e.rr(&[0x0F, 0x44], RAX, RCX, is64); // cmove rax, rcx
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::Ccmp { rn, rm, cond, nzcv, is64, sub, imm } => {
                    self.eval_cond(cond); // dl
                    self.e.bytes(&[0x84]);
                    self.e.buf.push((3 << 6) | (RDX << 3) | RDX);
                    let do_cmp = self.e.jcc_fwd(0x5); // jne
                    let fmt = (u64::from(nzcv & 8) << 12)
                        | (u64::from(nzcv & 4) << 12)
                        | (u64::from(nzcv & 2) << 7)
                        | u64::from(nzcv & 1);
                    self.e.mov_imm64(R15, fmt);
                    let done = self.e.jmp_fwd();
                    self.e.patch_fwd(do_cmp);
                    self.load_guest(RAX, rn, is64, false);
                    if imm {
                        if sub {
                            self.e.alu_ri(7, RAX, i64::from(rm), is64); // cmp
                        } else {
                            self.e.alu_ri(0, RAX, i64::from(rm), is64); // add
                        }
                    } else {
                        self.load_guest(RDX, rm, is64, false);
                        if sub {
                            self.e.rr(&[0x39], RDX, RAX, is64); // cmp rax, rdx
                        } else {
                            self.e.rr(&[0x01], RDX, RAX, is64); // add rax, rdx
                        }
                    }
                    self.capture_flags(sub, false);
                    self.e.patch_fwd(done);
                }
                Op::AddExt { rd, rn, rm, option, imm3, sub, flags, is64 } => {
                    self.load_guest(RAX, rm, true, false);
                    match option {
                        0 => self.e.rr(&[0x0F, 0xB6], RAX, RAX, false),
                        1 => self.e.rr(&[0x0F, 0xB7], RAX, RAX, false),
                        2 => self.e.mov_rr(RAX, RAX, false),
                        4 => self.e.rr(&[0x0F, 0xBE], RAX, RAX, true),
                        5 => self.e.rr(&[0x0F, 0xBF], RAX, RAX, true),
                        6 => self.e.rr(&[0x63], RAX, RAX, true),
                        _ => {}
                    }
                    self.e.shift_ri(4, RAX, imm3, true);
                    self.e.mov_rr(RDX, RAX, true);
                    self.load_guest(RAX, rn, is64, true);
                    self.e.rr(if sub { &[0x29] } else { &[0x01] }, RDX, RAX, is64);
                    if flags {
                        self.store_guest(rd, RAX, is64, false);
                        self.capture_flags(sub, false);
                    } else {
                        self.store_guest(rd, RAX, is64, true);
                    }
                }
                Op::Extr { rd, rn, rm, lsb, is64 } => {
                    let lsb = if is64 { lsb } else { lsb & 31 };
                    if lsb == 0 {
                        self.load_guest(RAX, rm, is64, false);
                    } else {
                        let width = if is64 { 64 } else { 32 };
                        self.load_guest(RAX, rm, is64, false);
                        self.e.shift_ri(5, RAX, lsb, is64);
                        self.load_guest(RDX, rn, is64, false);
                        self.e.shift_ri(4, RDX, width - lsb, is64);
                        self.e.rr(&[0x09], RDX, RAX, is64);
                    }
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::OneSrc { rd, rn, op, is64 } => {
                    self.load_guest(RAX, rn, is64, false);
                    match op {
                        1 => {
                            // REV16
                            let mask = if is64 { 0x00FF_00FF_00FF_00FF } else { 0x00FF_00FF };
                            self.e.mov_rr(RDX, RAX, is64);
                            self.e.shift_ri(5, RDX, 8, is64);
                            self.e.mov_imm64(RCX, mask);
                            self.e.rr(&[0x21], RCX, RAX, is64);
                            self.e.shift_ri(4, RAX, 8, is64);
                            self.e.rr(&[0x21], RCX, RDX, is64);
                            self.e.rr(&[0x09], RDX, RAX, is64);
                        }
                        2 if !is64 => {
                            self.e.bytes(&[0x0F, 0xC8]); // bswap eax
                        }
                        2 => {
                            // REV32 (64-bit): swap each half
                            self.e.mov_rr(RDX, RAX, true);
                            self.e.shift_ri(5, RDX, 32, true);
                            self.e.bytes(&[0x0F, 0xCA]); // bswap edx
                            self.e.bytes(&[0x0F, 0xC8]); // bswap eax
                            self.e.shift_ri(4, RDX, 32, true);
                            self.e.rr(&[0x09], RDX, RAX, true);
                        }
                        3 => {
                            self.e.bytes(&[0x48, 0x0F, 0xC8]); // bswap rax
                        }
                        4 => self.emit_clz(is64),
                        _ => {
                            // CLS
                            self.e.mov_rr(RCX, RAX, is64);
                            self.e.shift_ri(7, RCX, if is64 { 63 } else { 31 }, is64);
                            self.e.rr(&[0x31], RCX, RAX, is64); // xor rax, rcx
                            self.emit_clz(is64);
                            self.e.alu_ri(5, RAX, 1, is64);
                        }
                    }
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::Bitfield { rd, rn, immr, imms, opc, is64 } => {
                    let width: u32 = if is64 { 64 } else { 32 };
                    self.load_guest(RAX, rn, is64, false);
                    if opc == 1 {
                        self.load_guest(RCX, rd, is64, false);
                    }
                    if imms >= immr {
                        let len = u32::from(imms - immr) + 1;
                        let mask = if len >= 64 { u64::MAX } else { (1u64 << len) - 1 };
                        self.e.shift_ri(5, RAX, immr, is64);
                        self.e.mov_imm64(RDX, mask);
                        self.e.rr(&[0x21], RDX, RAX, is64);
                        match opc {
                            0 => {
                                if len < width {
                                    let sh = (width - len) as u8;
                                    self.e.shift_ri(4, RAX, sh, is64);
                                    self.e.shift_ri(7, RAX, sh, is64);
                                }
                            }
                            1 => {
                                self.e.mov_imm64(RDX, !mask);
                                self.e.rr(&[0x21], RDX, RCX, is64);
                                self.e.rr(&[0x09], RCX, RAX, is64);
                            }
                            _ => {}
                        }
                    } else {
                        let shift = width - u32::from(immr);
                        let len = u32::from(imms) + 1;
                        let mask = (1u64 << len) - 1;
                        self.e.mov_imm64(RDX, mask);
                        self.e.rr(&[0x21], RDX, RAX, is64);
                        self.e.shift_ri(4, RAX, shift as u8, is64);
                        match opc {
                            0 => {
                                if shift + len < width {
                                    // bt rax, shift+imms; jnc done;
                                    // or rax, fill
                                    self.e.buf.push(if is64 { 0x48 } else { 0x40 });
                                    self.e.bytes(&[0x0F, 0xBA]);
                                    self.e.buf.push((3 << 6) | (4 << 3) | RAX);
                                    self.e.b((shift + u32::from(imms)) as u8);
                                    let done = self.e.jcc_fwd(0x3); // jnc
                                    let fill = !0u64 << (shift + len);
                                    self.e.mov_imm64(RDX, fill);
                                    self.e.rr(&[0x09], RDX, RAX, is64);
                                    self.e.patch_fwd(done);
                                }
                            }
                            1 => {
                                self.e.mov_imm64(RDX, !(mask << shift));
                                self.e.rr(&[0x21], RDX, RCX, is64);
                                self.e.rr(&[0x09], RCX, RAX, is64);
                            }
                            _ => {}
                        }
                    }
                    self.store_guest(rd, RAX, is64, false);
                }
                Op::Load { rt, rn, offset, rm, opt, scaled, mode, size, sign, dst64 } => {
                    self.ls_addr(rn, offset, rm, opt, scaled, mode, size);
                    self.check_addr(pc, u64::from(size), mode == 1 || mode == 3, false);
                    self.arena_load(0, size, sign);
                    self.store_guest(rt, RAX, dst64, false);
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn, offset);
                    }
                }
                Op::Store { rt, rn, offset, rm, opt, scaled, mode, size } => {
                    self.ls_addr(rn, offset, rm, opt, scaled, mode, size);
                    self.check_addr(pc, u64::from(size), mode == 1 || mode == 3, true);
                    self.arena_store(0, size, rt);
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn, offset);
                    }
                }
                Op::LoadLit { rt, addr, is64 } => {
                    self.e.mov_imm64(RAX, addr);
                    self.check_addr(pc, if is64 { 8 } else { 4 }, false, false);
                    self.arena_load(0, if is64 { 8 } else { 4 }, false);
                    self.store_guest(rt, RAX, is64, false);
                }
                Op::Pair { rt, rt2, rn, offset, mode, load, size, sign } => {
                    self.load_guest(RAX, rn, true, true);
                    if mode == 1 || mode == 3 {
                        self.e.push(RAX);
                    }
                    if mode != 1 && offset != 0 {
                        self.e.alu_ri(0, RAX, offset, true);
                    }
                    self.check_addr(pc, u64::from(size) * 2, mode == 1 || mode == 3, !load);
                    if load {
                        self.arena_load(0, size, sign);
                        self.e.mov_rr(RDX, RAX, true);
                        // second element into rax, first kept in rdx;
                        // commit rt2 first so rt wins ties like the
                        // sequential tier-1 order when rt == rt2
                        // (second load overwrites first there too:
                        // wx(rt) then wx(rt2) => rt2 value wins).
                        self.arena_load(size as i32, size, sign);
                        let dst64 = sign || size == 8;
                        self.store_guest(rt2, RAX, dst64, false);
                        self.store_guest(rt, RDX, dst64, false);
                        if rt == rt2 {
                            // tier-1: rt2 write is last; redo it.
                            self.store_guest(rt2, RAX, dst64, false);
                        }
                    } else {
                        self.arena_store(0, size, rt);
                        self.arena_store(size as i32, size, rt2);
                    }
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn, offset);
                    }
                }
                Op::Branch { target, link } => {
                    if link {
                        self.set_link(pc);
                    }
                    self.branch_always(pc, target);
                }
                Op::BranchCond { target, cond } => {
                    self.eval_cond(cond);
                    self.e.bytes(&[0x84]); // test dl, dl
                    self.e.buf.push((3 << 6) | (RDX << 3) | RDX);
                    self.branch_cc(0x5, pc, target); // jne taken
                }
                Op::Cbz { rt, target, nonzero, is64 } => {
                    self.load_guest(RAX, rt, is64, false);
                    self.e.rr(&[0x85], RAX, RAX, is64); // test
                    self.branch_cc(if nonzero { 0x5 } else { 0x4 }, pc, target);
                }
                Op::Tbz { rt, bit, target, nonzero } => {
                    self.load_guest(RAX, rt, true, false);
                    self.e.bytes(&[0x48, 0x0F, 0xBA]); // bt rax, bit
                    self.e.buf.push((3 << 6) | (4 << 3) | RAX);
                    self.e.b(bit);
                    self.branch_cc(if nonzero { 0x2 } else { 0x3 }, pc, target); // jc / jnc
                }
                Op::BranchReg { rn, link } => {
                    self.load_guest(RAX, rn, true, false);
                    if link {
                        // set_link must not clobber rax (target)
                        if let Some(host) = self.pinned[30] {
                            self.e.mov_imm64(host, pc + 4);
                        } else {
                            self.e.mov_imm64(RCX, pc + 4);
                            self.e.state_r(&[0x89], RCX, 30 * 8, true);
                        }
                    }
                    self.jmp_stub(X_BRANCH, StubPc::Rax, StubInfo::Imm(0));
                }
                Op::Svc(imm) => {
                    self.jmp_stub(X_SVC, StubPc::Imm(pc + 4), StubInfo::Imm(u64::from(imm)));
                }
                Op::Brk(imm) => {
                    self.jmp_stub(X_BRK, StubPc::Imm(pc + 4), StubInfo::Imm(u64::from(imm)));
                }
                Op::Fallback(insn) => {
                    self.jmp_stub(X_FALLBACK, StubPc::Imm(pc), StubInfo::Imm(u64::from(insn)));
                }
            }
        }

        /// rax = count-leading-zeros(rax) at guest width.
        fn emit_clz(&mut self, is64: bool) {
            let width = if is64 { 64 } else { 32 };
            self.e.rr(&[0x85], RAX, RAX, is64); // test
            let nz = self.e.jcc_fwd(0x5); // jne
            self.e.mov_imm64(RAX, width);
            let done = self.e.jmp_fwd();
            self.e.patch_fwd(nz);
            self.e.rr(&[0x0F, 0xBD], RCX, RAX, is64); // bsr rcx, rax
            self.e.alu_ri(6, RCX, (width - 1) as i64, is64); // xor
            self.e.mov_rr(RAX, RCX, is64);
            self.e.patch_fwd(done);
        }

        fn emit_entry(&mut self, entry_pc: u64) {
            for r in [RBX, RBP, R12, R13, R14, R15] {
                self.e.push(r);
            }
            self.e.mov_rr(RBX, RDI, true);
            self.e.mov_rr(R12, RSI, true);
            self.e.mov_rr(R13, RDX, true);
            self.e.mov_rr(R14, RCX, true);
            self.e.mov_rr(RBP, R8, true);
            // budget <= 0: exit before running anything
            self.e.alu_ri(7, RBP, 0, true);
            let ok = self.e.jcc_fwd(0xF); // jg
            self.jmp_stub(X_BUDGET, StubPc::Imm(entry_pc), StubInfo::Imm(0));
            self.e.patch_fwd(ok);
            // NZCV (bits31..28) -> r15 x86 layout
            self.e.r_state(&[0x8B], RAX, OFF_NZCV, false);
            self.e.mov_rr(RCX, RAX, false);
            self.e.shift_ri(5, RCX, 16, false);
            self.e.alu_ri(4, RCX, 0xC000, false);
            self.e.mov_rr(RDX, RAX, false);
            self.e.shift_ri(5, RDX, 21, false);
            self.e.alu_ri(4, RDX, 0x100, false);
            self.e.rr(&[0x09], RDX, RCX, false); // or ecx, edx
            self.e.shift_ri(5, RAX, 28, false);
            self.e.alu_ri(4, RAX, 1, false);
            self.e.rr(&[0x09], RCX, RAX, false); // or eax, ecx
            self.e.mov_rr(R15, RAX, false);
            // load pinned guest registers
            for &(g, host) in &self.pinned_list.clone() {
                self.e.r_state(&[0x8B], host, (g as i32) * 8, true);
            }
        }

        fn emit_stub(&mut self, stub: Stub) {
            // Dynamic pc/info first: conversion clobbers rax/rdx.
            if let StubPc::Rax = stub.pc {
                self.e.state_r(&[0x89], RAX, OFF_PC, true);
            }
            if let StubInfo::Rdx = stub.info {
                self.e.state_r(&[0x89], RDX, OFF_INFO, true);
            }
            for &(g, host) in &self.pinned_list.clone() {
                self.e.state_r(&[0x89], host, (g as i32) * 8, true);
            }
            // r15 x86 layout -> NZCV bits31..28
            self.e.mov_rr(RAX, R15, false);
            self.e.mov_rr(RCX, RAX, false);
            self.e.alu_ri(4, RCX, 0xC000, false);
            self.e.shift_ri(4, RCX, 16, false);
            self.e.mov_rr(RDX, R15, false);
            self.e.shift_ri(5, RDX, 16, false);
            self.e.alu_ri(4, RDX, 1, false);
            self.e.mov_rr(RSI, R15, false);
            self.e.shift_ri(5, RSI, 8, false);
            self.e.alu_ri(4, RSI, 1, false);
            self.e.rr(&[0x31], RSI, RDX, false); // xor edx, esi (C)
            self.e.shift_ri(4, RDX, 29, false);
            self.e.rr(&[0x09], RDX, RCX, false);
            self.e.mov_rr(RDX, R15, false);
            self.e.alu_ri(4, RDX, 1, false);
            self.e.shift_ri(4, RDX, 28, false);
            self.e.rr(&[0x09], RDX, RCX, false);
            self.e.state_r(&[0x89], RCX, OFF_NZCV, false);
            if let StubPc::Imm(pc) = stub.pc {
                self.e.mov_imm64(RAX, pc);
                self.e.state_r(&[0x89], RAX, OFF_PC, true);
            }
            if let StubInfo::Imm(info) = stub.info {
                self.e.mov_imm64(RAX, info);
                self.e.state_r(&[0x89], RAX, OFF_INFO, true);
            }
            self.store_state_imm32(OFF_EXIT, stub.kind);
            self.e.state_r(&[0x89], RBP, OFF_BUDGET, true);
            for r in [R15, R14, R13, R12, RBP, RBX] {
                self.e.pop(r);
            }
            self.e.b(0xC3); // ret
        }

        /// Returns code + entry trampolines (pc, code offset) for
        /// load/store instructions: a MemMiss/Fault exit leaves pc
        /// mid-block, and re-entry must resume exactly there with
        /// pinned registers reloaded, not restart the block.
        pub fn compile(mut self, ops: &[Op]) -> (Vec<u8>, Vec<(u64, usize)>) {
            self.emit_entry(self.start_pc);
            for (i, &op) in ops.iter().enumerate() {
                let pc = self.start_pc + (i as u64) * 4;
                self.labels.insert(pc, self.e.buf.len());
                self.emit_op(op, pc);
            }
            self.jmp_stub(X_BRANCH, StubPc::Imm(self.end_pc), StubInfo::Imm(0));
            let mut entries = Vec::new();
            for (i, &op) in ops.iter().enumerate() {
                if matches!(
                    op,
                    Op::Load { .. } | Op::Store { .. } | Op::Pair { .. } | Op::LoadLit { .. }
                ) {
                    let pc = self.start_pc + (i as u64) * 4;
                    entries.push((pc, self.e.buf.len()));
                    self.emit_entry(pc);
                    self.e.jmp_fix(Fix::Label(pc));
                }
            }
            let mut stub_offsets = Vec::new();
            for i in 0..self.stubs.len() {
                stub_offsets.push(self.e.buf.len());
                let stub = self.stubs[i];
                self.emit_stub(stub);
            }
            for (pos, fix) in &self.e.fixups {
                let target = match fix {
                    Fix::Label(pc) => *self.labels.get(pc).expect("internal label"),
                    Fix::Stub(i) => stub_offsets[*i],
                    Fix::Offset(o) => *o,
                };
                let rel = target as i64 - (*pos as i64 + 4);
                self.e.buf[*pos..*pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
            }
            (self.e.buf, entries)
        }
    }
}

// ------------------------------------------------------------------
// aarch64 emitter (device host).
//
// Guest and host ISA match, so this is mostly 1:1 re-encoding of
// the shared `Op` decoder with register renaming:
//
//   guest x0-x15, x19-x25, x29, x30 -> same host registers
//   guest x18 (platform register on Android: never touched)
//     -> memory-backed in NativeState, staged through x16
//   guest SP -> memory-backed in NativeState (like x64)
//   host x26 = remaining budget, x27 = &NativeState,
//        x28 = arena host base, x16/x17 = temps
//
// A block whose ops reference guest x16/x17/x26/x27/x28 in any
// operand (including rd) is DECLINED: `compile` returns
// `Error::Declined` and the caller runs tier-1 for that block.
// That keeps the hot path free of staging for the reserved
// registers; blocks touching them are rare in compiled code
// (x16/x17 are intra-procedure scratch, x26-x28 callee-saved).
//
// Host NZCV *is* guest NZCV (msr on entry, mrs in every exit
// stub), so flag-setting forms, b.cond, csel and ccmp map 1:1.
// The two places that must not clobber NZCV are the budget
// charge (flag-free `sub` + tbz/cbnz sign/zero test) and the
// memory bounds check (mrs/msr save-restore around the compare,
// isolated in `check_addr` so the region-table memory model can
// replace that one helper).
//
// Entry saves host callee-saved x19-x30 in a 128-byte frame
// (plus guest_base / nzcv-save / writeback slots), loads guest
// registers, installs NZCV, and exits Budget immediately if the
// budget is already exhausted. Every exit stub stores guest
// registers + NZCV + pc/info/exit/budget_left, restores host
// x19-x30 and returns — same Exit semantics as the x64 emitter.
//
// This module is compiled unconditionally (pure byte
// generation) so encoding/decline tests run on x86_64;
// `NativeCache::compile` only dispatches to it on aarch64.
// ------------------------------------------------------------------

/// Pure aarch64 instruction encoders. Kept separate (and
/// unconditional) so unit tests can pin known encodings on any
/// host. Register operands are raw numbers 0..=31 (31 = xzr/sp
/// per instruction); immediates are the encoded fields unless
/// noted.
pub mod arm64_enc {
    fn sf(is64: bool) -> u32 {
        if is64 { 1 << 31 } else { 0 }
    }
    /// ADD (immediate): imm12 optionally shifted left 12.
    pub fn add_imm(is64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> u32 {
        sf(is64) | 0x1100_0000 | u32::from(shift12) << 22 | (imm12 & 0xFFF) << 10
            | u32::from(rn) << 5 | u32::from(rd)
    }
    /// SUB (immediate).
    pub fn sub_imm(is64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> u32 {
        sf(is64) | 0x5100_0000 | u32::from(shift12) << 22 | (imm12 & 0xFFF) << 10
            | u32::from(rn) << 5 | u32::from(rd)
    }
    /// SUBS (immediate); rd=31 is CMP.
    pub fn subs_imm(is64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> u32 {
        sf(is64) | 0x7100_0000 | u32::from(shift12) << 22 | (imm12 & 0xFFF) << 10
            | u32::from(rn) << 5 | u32::from(rd)
    }
    /// ADDS (immediate); rd=31 is CMN.
    pub fn adds_imm(is64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> u32 {
        sf(is64) | 0x3100_0000 | u32::from(shift12) << 22 | (imm12 & 0xFFF) << 10
            | u32::from(rn) << 5 | u32::from(rd)
    }
    /// CMP rn, #imm12 (SUBS xzr).
    pub fn cmp_imm(is64: bool, rn: u8, imm12: u32, shift12: bool) -> u32 {
        subs_imm(is64, 31, rn, imm12, shift12)
    }
    /// ADD/SUB (shifted register), shift: 0 lsl, 1 lsr, 2 asr, 3 ror.
    pub fn addsub_reg(
        is64: bool, sub: bool, flags: bool, rd: u8, rn: u8, rm: u8, shift: u8, amount: u8,
    ) -> u32 {
        sf(is64) | u32::from(sub) << 30 | u32::from(flags) << 29 | 0x0B00_0000
            | u32::from(shift & 3) << 22 | u32::from(rm) << 16
            | u32::from(amount & 63) << 10 | u32::from(rn) << 5 | u32::from(rd)
    }
    /// AND/ORR/EOR/ANDS (shifted register); opc 0..3, invert =
    /// BIC/ORN/EON/BICS.
    pub fn logic_reg(
        is64: bool, opc: u8, invert: bool, rd: u8, rn: u8, rm: u8, shift: u8, amount: u8,
    ) -> u32 {
        sf(is64) | u32::from(opc & 3) << 29 | 0x0A00_0000 | u32::from(shift & 3) << 22
            | u32::from(invert) << 21 | u32::from(rm) << 16
            | u32::from(amount & 63) << 10 | u32::from(rn) << 5 | u32::from(rd)
    }
    /// AND/ORR/EOR/ANDS (bitmask immediate), pre-encoded fields.
    pub fn logic_imm(is64: bool, opc: u8, rd: u8, rn: u8, n: u32, immr: u32, imms: u32) -> u32 {
        sf(is64) | u32::from(opc & 3) << 29 | 0x1200_0000 | (n & 1) << 22
            | (immr & 63) << 16 | (imms & 63) << 10 | u32::from(rn) << 5 | u32::from(rd)
    }
    /// MOVN/MOVZ/MOVK: kind 0/2/3 (the opc field), hw = shift/16.
    pub fn mov_wide(is64: bool, kind: u8, rd: u8, imm16: u32, hw: u8) -> u32 {
        sf(is64) | u32::from(kind & 3) << 29 | 0x1280_0000 | u32::from(hw & 3) << 21
            | (imm16 & 0xFFFF) << 5 | u32::from(rd)
    }
    pub fn movz(is64: bool, rd: u8, imm16: u32, hw: u8) -> u32 {
        mov_wide(is64, 2, rd, imm16, hw)
    }
    pub fn movk(is64: bool, rd: u8, imm16: u32, hw: u8) -> u32 {
        mov_wide(is64, 3, rd, imm16, hw)
    }
    pub fn movn(is64: bool, rd: u8, imm16: u32, hw: u8) -> u32 {
        mov_wide(is64, 0, rd, imm16, hw)
    }
    /// MOV rd, rm (ORR rd, xzr, rm).
    pub fn mov_reg(is64: bool, rd: u8, rm: u8) -> u32 {
        sf(is64) | 0x2A00_03E0 | u32::from(rm) << 16 | u32::from(rd)
    }
    /// B with signed byte offset (multiple of 4).
    pub fn b(byte_off: i32) -> u32 {
        0x1400_0000 | ((byte_off >> 2) as u32 & 0x03FF_FFFF)
    }
    /// B.cond with signed byte offset.
    pub fn b_cond(cond: u8, byte_off: i32) -> u32 {
        0x5400_0000 | (((byte_off >> 2) as u32 & 0x7_FFFF) << 5) | u32::from(cond & 0xF)
    }
    pub fn cbz(is64: bool, rt: u8, byte_off: i32) -> u32 {
        sf(is64) | 0x3400_0000 | (((byte_off >> 2) as u32 & 0x7_FFFF) << 5) | u32::from(rt)
    }
    pub fn cbnz(is64: bool, rt: u8, byte_off: i32) -> u32 {
        sf(is64) | 0x3500_0000 | (((byte_off >> 2) as u32 & 0x7_FFFF) << 5) | u32::from(rt)
    }
    pub fn tbz(rt: u8, bit: u8, byte_off: i32) -> u32 {
        0x3600_0000 | u32::from(bit >> 5) << 31 | u32::from(bit & 31) << 19
            | (((byte_off >> 2) as u32 & 0x3FFF) << 5) | u32::from(rt)
    }
    pub fn tbnz(rt: u8, bit: u8, byte_off: i32) -> u32 {
        tbz(rt, bit, byte_off) | 1 << 24
    }
    pub fn svc(imm16: u32) -> u32 {
        0xD400_0001 | (imm16 & 0xFFFF) << 5
    }
    pub fn ret(rn: u8) -> u32 {
        0xD65F_0000 | u32::from(rn) << 5
    }
    pub fn nop() -> u32 {
        0xD503_201F
    }
    /// LDR x rt, [rn, #imm12*8].
    pub fn ldr_x(rt: u8, rn: u8, imm12: u32) -> u32 {
        0xF940_0000 | (imm12 & 0xFFF) << 10 | u32::from(rn) << 5 | u32::from(rt)
    }
    /// STR x rt, [rn, #imm12*8].
    pub fn str_x(rt: u8, rn: u8, imm12: u32) -> u32 {
        0xF900_0000 | (imm12 & 0xFFF) << 10 | u32::from(rn) << 5 | u32::from(rt)
    }
    /// LDP x rt, rt2, [rn, #imm7*8] (signed offset).
    pub fn ldp_off(rt: u8, rt2: u8, rn: u8, imm7: i32) -> u32 {
        0xA940_0000 | ((imm7 as u32 & 0x7F) << 15) | u32::from(rt2) << 10
            | u32::from(rn) << 5 | u32::from(rt)
    }
    /// STP x rt, rt2, [rn, #imm7*8] (signed offset).
    pub fn stp_off(rt: u8, rt2: u8, rn: u8, imm7: i32) -> u32 {
        0xA900_0000 | ((imm7 as u32 & 0x7F) << 15) | u32::from(rt2) << 10
            | u32::from(rn) << 5 | u32::from(rt)
    }
    /// LDP x rt, rt2, [rn], #imm7*8 (post-index).
    pub fn ldp_post(rt: u8, rt2: u8, rn: u8, imm7: i32) -> u32 {
        0xA8C0_0000 | ((imm7 as u32 & 0x7F) << 15) | u32::from(rt2) << 10
            | u32::from(rn) << 5 | u32::from(rt)
    }
    /// STP x rt, rt2, [rn, #imm7*8]! (pre-index).
    pub fn stp_pre(rt: u8, rt2: u8, rn: u8, imm7: i32) -> u32 {
        0xA980_0000 | ((imm7 as u32 & 0x7F) << 15) | u32::from(rt2) << 10
            | u32::from(rn) << 5 | u32::from(rt)
    }
    pub fn mrs_nzcv(rd: u8) -> u32 {
        0xD53B_4200 | u32::from(rd)
    }
    pub fn msr_nzcv(rn: u8) -> u32 {
        0xD51B_4200 | u32::from(rn)
    }
}

pub mod compile_arm64 {
    use super::arm64_enc as enc;
    use super::{decode, Error, Op};
    use std::collections::HashMap;

    const BUDGET: u8 = 26;
    const STATE: u8 = 27;
    const ARENA: u8 = 28;
    const T0: u8 = 16;
    const T1: u8 = 17;
    /// Guest x18: host platform register, memory-backed.
    const PLAT: u8 = 18;
    const SP: u8 = 31;

    const OFF_SP: u32 = 248;
    const OFF_PC: u32 = 256;
    const OFF_NZCV: u32 = 264;
    const OFF_EXIT: u32 = 268;
    const OFF_INFO: u32 = 272;
    const OFF_BUDGET: u32 = 280;

    // Exit-kind codes, same numbering as the x64 emitter.
    const X_BRANCH: u32 = 0;
    const X_BUDGET: u32 = 1;
    const X_SVC: u32 = 2;
    const X_BRK: u32 = 3;
    const X_FALLBACK: u32 = 4;
    const X_FAULT: u32 = 5;
    const X_MEMMISS_R: u32 = 6;
    const X_MEMMISS_W: u32 = 7;

    // Frame slots (128-byte frame; x19-x30 saved at +32..+128).
    const SLOT_GUEST_BASE: u32 = 0;
    const SLOT_NZCV: u32 = 8;
    const SLOT_WB: u32 = 16;

    #[derive(Clone, Copy)]
    enum StubPc {
        Imm(u64),
        Reg16,
    }
    #[derive(Clone, Copy)]
    enum StubInfo {
        Imm(u64),
        Reg17,
    }
    #[derive(Clone, Copy)]
    struct Stub {
        kind: u32,
        pc: StubPc,
        info: StubInfo,
    }
    #[derive(Clone, Copy)]
    enum Fix {
        Label(u64),
        Stub(usize),
        Offset(usize),
    }
    #[derive(Clone, Copy, PartialEq)]
    enum FixKind {
        B26,
        Cond19,
    }

    /// Guest registers this backend declines (reserved hosts).
    fn reserved(g: u8) -> bool {
        matches!(g, 16 | 17 | 26 | 27 | 28)
    }

    /// True if any operand of `op` references a reserved guest
    /// register. Unused fields (ccmp immediate, non-register
    /// load/store rm) do not count; implicit x30 link is fine.
    fn op_declines(op: &Op) -> bool {
        let any = |regs: &[u8]| regs.iter().any(|&r| reserved(r));
        match *op {
            Op::Nop | Op::Svc(_) | Op::Brk(_) | Op::Fallback(_) => false,
            Op::MovWide { rd, .. } | Op::Adr { rd, .. } | Op::LoadLit { rt: rd, .. } => {
                reserved(rd)
            }
            Op::AddImm { rd, rn, .. }
            | Op::LogicImm { rd, rn, .. }
            | Op::OneSrc { rd, rn, .. }
            | Op::Bitfield { rd, rn, .. } => any(&[rd, rn]),
            Op::AddReg { rd, rn, rm, .. }
            | Op::LogicReg { rd, rn, rm, .. }
            | Op::Div { rd, rn, rm, .. }
            | Op::ShiftVar { rd, rn, rm, .. }
            | Op::Csel { rd, rn, rm, .. }
            | Op::AddExt { rd, rn, rm, .. }
            | Op::Extr { rd, rn, rm, .. } => any(&[rd, rn, rm]),
            Op::Madd { rd, rn, rm, ra, .. } | Op::MaddLong { rd, rn, rm, ra, .. } => {
                any(&[rd, rn, rm, ra])
            }
            Op::Ccmp { rn, rm, imm, .. } => reserved(rn) || (!imm && reserved(rm)),
            Op::Load { rt, rn, rm, mode, .. } | Op::Store { rt, rn, rm, mode, .. } => {
                any(&[rt, rn]) || (mode == 2 && reserved(rm))
            }
            Op::Pair { rt, rt2, rn, .. } => any(&[rt, rt2, rn]),
            Op::Branch { .. } => false,
            Op::BranchCond { .. } => false,
            Op::Cbz { rt, .. } | Op::Tbz { rt, .. } => reserved(rt),
            Op::BranchReg { rn, .. } => reserved(rn),
        }
    }

    /// Re-encode a decoded logical-immediate bitmask into
    /// (N, immr, imms). Inverse of `decode_bitmask`; None only
    /// for values that are not a valid bitmask immediate.
    fn encode_bitmask(imm: u64, is64: bool) -> Option<(u32, u32, u32)> {
        let width = if is64 { 64 } else { 32 };
        let imm = if is64 { imm } else { imm & 0xFFFF_FFFF };
        if imm == 0 || (!is64 && imm == 0xFFFF_FFFF) || (is64 && imm == u64::MAX) {
            return None;
        }
        for esize in [2u32, 4, 8, 16, 32, 64] {
            if esize > width {
                break;
            }
            let mask = if esize == 64 { u64::MAX } else { (1u64 << esize) - 1 };
            let elem = imm & mask;
            // Replication check.
            let mut rep = 0u64;
            let mut shift = 0;
            while shift < 64 {
                rep |= elem << shift;
                shift += esize;
            }
            if (if is64 { rep } else { rep & 0xFFFF_FFFF }) != imm {
                continue;
            }
            // elem must be a rotation of `ones` contiguous 1s.
            let ones = elem.count_ones();
            if ones == 0 || ones >= esize {
                continue;
            }
            let run = if ones == 64 { u64::MAX } else { (1u64 << ones) - 1 };
            for r in 0..esize {
                let rotated = if esize == 64 {
                    run.rotate_right(r)
                } else if r == 0 {
                    run
                } else {
                    ((run >> r) | (run << (esize - r))) & mask
                };
                if rotated == elem {
                    let len = esize.trailing_zeros();
                    let n = u32::from(esize == 64);
                    let imms = if esize == 64 {
                        ones - 1
                    } else {
                        (0x3F ^ ((1u32 << (len + 1)) - 1)) | (ones - 1)
                    };
                    return Some((n, r, imms));
                }
            }
        }
        None
    }

    struct Compiler {
        buf: Vec<u8>,
        fixups: Vec<(usize, Fix, FixKind)>,
        labels: HashMap<u64, usize>,
        stubs: Vec<Stub>,
        arena_len: u64,
        table_mode: bool,
        start_pc: u64,
        end_pc: u64,
    }

    impl Compiler {
        fn new(start_pc: u64, n_ops: usize, arena_len: u64, table_mode: bool) -> Self {
            Self {
                buf: Vec::with_capacity(1024),
                fixups: Vec::new(),
                labels: HashMap::new(),
                stubs: Vec::new(),
                arena_len,
                table_mode,
                start_pc,
                end_pc: start_pc + (n_ops as u64) * 4,
            }
        }

        fn w(&mut self, word: u32) {
            self.buf.extend_from_slice(&word.to_le_bytes());
        }
        fn here(&self) -> usize {
            self.buf.len()
        }
        fn emit_fix(&mut self, base: u32, kind: FixKind, fix: Fix) {
            let pos = self.here();
            self.w(base);
            self.fixups.push((pos, fix, kind));
        }
        fn b_fix(&mut self, fix: Fix) {
            self.emit_fix(enc::b(0), FixKind::B26, fix);
        }
        fn b_stub(&mut self, stub: usize) {
            self.b_fix(Fix::Stub(stub));
        }
        fn fwd_b(&mut self) -> usize {
            let pos = self.here();
            self.w(enc::b(0));
            self.fixups.push((pos, Fix::Offset(usize::MAX), FixKind::B26));
            self.fixups.len() - 1
        }
        fn fwd_bcond(&mut self, cond: u8) -> usize {
            let pos = self.here();
            self.w(enc::b_cond(cond, 0));
            self.fixups.push((pos, Fix::Offset(usize::MAX), FixKind::Cond19));
            self.fixups.len() - 1
        }
        fn fwd_cbnz(&mut self, rt: u8) -> usize {
            let pos = self.here();
            self.w(enc::cbnz(true, rt, 0));
            self.fixups.push((pos, Fix::Offset(usize::MAX), FixKind::Cond19));
            self.fixups.len() - 1
        }
        fn patch_fwd(&mut self, idx: usize) {
            let here = self.here();
            self.fixups[idx].1 = Fix::Offset(here);
        }
        fn stub(&mut self, kind: u32, pc: StubPc, info: StubInfo) -> usize {
            self.stubs.push(Stub { kind, pc, info });
            self.stubs.len() - 1
        }
        fn jmp_stub(&mut self, kind: u32, pc: StubPc, info: StubInfo) {
            let s = self.stub(kind, pc, info);
            self.b_stub(s);
        }
        fn internal(&self, target: u64) -> bool {
            target >= self.start_pc && target < self.end_pc && target % 4 == 0
        }

        /// Materialise a 64-bit constant (movz/movk chunks).
        fn imm64(&mut self, reg: u8, v: u64) {
            let mut first = true;
            for hw in 0..4u8 {
                let chunk = ((v >> (hw * 16)) & 0xFFFF) as u32;
                if chunk == 0 && !first {
                    continue;
                }
                if first {
                    self.w(enc::movz(true, reg, chunk, hw));
                    first = false;
                } else {
                    self.w(enc::movk(true, reg, chunk, hw));
                }
            }
            if first {
                self.w(enc::movz(true, reg, 0, 0));
            }
        }
        /// dst = src + val (i64). `scratch` may equal dst when
        /// dst != src; must not be live otherwise.
        fn add_const(&mut self, dst: u8, src: u8, val: i64, scratch: u8) {
            if (0..4096).contains(&val) {
                self.w(enc::add_imm(true, dst, src, val as u32, false));
            } else if val > 0 && val % 4096 == 0 && val >> 12 < 4096 {
                self.w(enc::add_imm(true, dst, src, (val >> 12) as u32, true));
            } else if (-4096..0).contains(&val) {
                self.w(enc::sub_imm(true, dst, src, (-val) as u32, false));
            } else if val < 0 && val % 4096 == 0 && (-val) >> 12 < 4096 {
                self.w(enc::sub_imm(true, dst, src, ((-val) >> 12) as u32, true));
            } else {
                self.imm64(scratch, val as u64);
                self.w(enc::addsub_reg(true, false, false, dst, src, scratch, 0, 0));
            }
        }
        fn ldr_state(&mut self, reg: u8, off: u32) {
            self.w(enc::ldr_x(reg, STATE, off / 8));
        }
        fn str_state(&mut self, reg: u8, off: u32) {
            self.w(enc::str_x(reg, STATE, off / 8));
        }
        /// Host register standing in for a guest register:
        /// identity except guest x18 -> x16 (staged).
        fn map(g: u8) -> u8 {
            if g == PLAT { T0 } else { g }
        }
        fn preload18(&mut self, sources: &[u8]) {
            if sources.contains(&PLAT) {
                self.ldr_state(T0, u32::from(PLAT) * 8);
            }
        }
        fn commit18(&mut self, rd: u8) {
            if rd == PLAT {
                self.str_state(T0, u32::from(PLAT) * 8);
            }
        }

        /// Charge budget for a taken back-edge; exit Budget
        /// (pc = target) when exhausted. Flag-free: guest NZCV
        /// in the host flags register must survive.
        fn charge_back_edge(&mut self, pc: u64, target: u64) {
            let body = ((pc - target) / 4 + 1) as i64;
            self.add_const(BUDGET, BUDGET, -body, T1);
            let s = self.stub(X_BUDGET, StubPc::Imm(target), StubInfo::Imm(0));
            self.w(enc::tbz(BUDGET, 63, 8)); // sign clear: not negative
            self.b_stub(s);
            self.w(enc::cbnz(true, BUDGET, 8)); // nonzero: budget left
            self.b_stub(s);
        }
        fn branch_always(&mut self, pc: u64, target: u64) {
            if self.internal(target) {
                if target <= pc {
                    self.charge_back_edge(pc, target);
                }
                self.b_fix(Fix::Label(target));
            } else {
                self.jmp_stub(X_BRANCH, StubPc::Imm(target), StubInfo::Imm(0));
            }
        }
        /// Conditional branch; `taken`/`not_taken` are the base
        /// encodings (offset field zero) for the two senses,
        /// both Cond19/Tbz14-shaped. Layout keeps the conditional
        /// offset tiny (+8) and puts range on the unconditional b.
        fn branch_cond_base(
            &mut self, taken: u32, not_taken: u32, pc: u64, target: u64,
        ) {
            if self.internal(target) && target > pc {
                self.w(not_taken | (2 << 5)); // skip the b
                self.b_fix(Fix::Label(target));
            } else if self.internal(target) {
                self.w(taken | (2 << 5)); // skip the b done
                let done = self.fwd_b();
                self.charge_back_edge(pc, target);
                self.b_fix(Fix::Label(target));
                self.patch_fwd(done);
            } else {
                self.w(not_taken | (2 << 5));
                self.jmp_stub(X_BRANCH, StubPc::Imm(target), StubInfo::Imm(0));
            }
        }
        fn branch_bcond(&mut self, cond: u8, pc: u64, target: u64) {
            if cond >= 14 {
                // AL/NV: always taken (tier-1 semantics).
                self.branch_always(pc, target);
                return;
            }
            self.branch_cond_base(
                enc::b_cond(cond, 0),
                enc::b_cond(cond ^ 1, 0),
                pc,
                target,
            );
        }
        fn branch_cbz(&mut self, is64: bool, rt: u8, nonzero: bool, pc: u64, target: u64) {
            let (taken, not_taken) = if nonzero {
                (enc::cbnz(is64, rt, 0), enc::cbz(is64, rt, 0))
            } else {
                (enc::cbz(is64, rt, 0), enc::cbnz(is64, rt, 0))
            };
            self.branch_cond_base(taken, not_taken, pc, target);
        }
        fn branch_tbz(&mut self, rt: u8, bit: u8, nonzero: bool, pc: u64, target: u64) {
            let (taken, not_taken) = if nonzero {
                (enc::tbnz(rt, bit, 0), enc::tbz(rt, bit, 0))
            } else {
                (enc::tbz(rt, bit, 0), enc::tbnz(rt, bit, 0))
            };
            self.branch_cond_base(taken, not_taken, pc, target);
        }

        /// Bounds-check guest address in x16 for `total` bytes;
        /// on success x16 = host pointer. Fault exit reports
        /// pc + faulting address, NZCV preserved, nothing
        /// committed. ISOLATED memory-model seam: the
        /// region-table model replaces this helper (and the
        /// x28 meaning) without touching op emission.
        fn check_addr(&mut self, pc: u64, total: u64, write: bool) {
            if self.table_mode {
                // x16 = guest addr, x28 = MemTable, x17 = temp.
                // Save NZCV, hash to entry, validate, x16 = host.
                self.w(enc::mrs_nzcv(T1));
                self.w(enc::str_x(T1, SP, SLOT_NZCV / 8));
                // x17 = (addr>>12)^(addr>>22)^(addr>>32), &255, <<5
                self.w(0xD340_0000 | 12 << 16 | 63 << 10 | u32::from(T0) << 5 | u32::from(T1)); // ubfm x17,x16,12,51 = lsr 12
                self.w(enc::logic_reg(true, 2, false, T1, T1, T0, 1, 22)); // eor x17,x17,x16,lsr22
                self.w(enc::logic_reg(true, 2, false, T1, T1, T0, 1, 32)); // eor x17,x17,x16,lsr32
                self.w(enc::logic_imm(true, 0, T1, T1, 0, 0, 9)); // and x17,x17,#1023
                self.w(0xD340_0000 | 59 << 16 | 58 << 10 | u32::from(T1) << 5 | u32::from(T1)); // lsl x17,#5
                self.w(enc::addsub_reg(true, false, false, T1, ARENA, T1, 0, 0)); // entry ptr
                // Preserve entry ptr in frame slot 24 (unused).
                self.w(enc::str_x(T1, SP, 3));
                let mut misses = Vec::new();
                self.w(enc::ldr_x(T1, T1, 0)); // base
                self.w(enc::addsub_reg(true, true, true, 31, T0, T1, 0, 0)); // cmp addr,base
                misses.push(self.fwd_bcond(3)); // b.lo miss
                self.w(enc::ldr_x(T1, SP, 3));
                self.w(enc::ldr_x(T1, T1, 1)); // end
                self.add_const(T1, T1, -(total as i64), T1);
                self.w(enc::addsub_reg(true, true, true, 31, T0, T1, 0, 0)); // cmp addr,end-total
                misses.push(self.fwd_bcond(8)); // b.hi miss
                if write {
                    self.w(enc::ldr_x(T1, SP, 3));
                    self.w(enc::ldr_x(T1, T1, 3)); // exec flag
                    misses.push(self.fwd_cbnz(T1));
                }
                self.w(enc::ldr_x(T1, SP, 3));
                self.w(enc::ldr_x(T1, T1, 2)); // bias
                self.w(enc::addsub_reg(true, false, false, T0, T0, T1, 0, 0)); // host ptr
                self.w(enc::ldr_x(T1, SP, SLOT_NZCV / 8));
                self.w(enc::msr_nzcv(T1));
                let done = self.fwd_b();
                for m in misses { self.patch_fwd(m); }
                self.w(enc::ldr_x(T1, SP, SLOT_NZCV / 8));
                self.w(enc::msr_nzcv(T1));
                self.w(enc::mov_reg(true, T1, T0)); // miss addr -> info
                self.jmp_stub(if write { X_MEMMISS_W } else { X_MEMMISS_R }, StubPc::Imm(pc), StubInfo::Reg17);
                self.patch_fwd(done);
                return;
            }
            self.w(enc::ldr_x(T1, SP, SLOT_GUEST_BASE / 8));
            self.w(enc::addsub_reg(true, true, false, T0, T0, T1, 0, 0)); // offset
            self.w(enc::mrs_nzcv(T1));
            self.w(enc::str_x(T1, SP, SLOT_NZCV / 8));
            let limit = self.arena_len.saturating_sub(total);
            if limit < 4096 {
                self.w(enc::cmp_imm(true, T0, limit as u32, false));
            } else if limit % 4096 == 0 && limit >> 12 < 4096 {
                self.w(enc::cmp_imm(true, T0, (limit >> 12) as u32, true));
            } else {
                self.imm64(T1, limit);
                // cmp x16, x17 = subs xzr, x16, x17
                self.w(enc::addsub_reg(true, true, true, 31, T0, T1, 0, 0));
            }
            // b.ls ok (unsigned offset <= limit); fault path is
            // 5 instructions, so ok is +24 bytes.
            self.w(enc::b_cond(9, 24));
            self.w(enc::ldr_x(T1, SP, SLOT_NZCV / 8));
            self.w(enc::msr_nzcv(T1));
            self.w(enc::ldr_x(T1, SP, SLOT_GUEST_BASE / 8));
            self.w(enc::addsub_reg(true, false, false, T1, T1, T0, 0, 0)); // fault addr
            self.jmp_stub(X_FAULT, StubPc::Imm(pc), StubInfo::Reg17);
            self.w(enc::ldr_x(T1, SP, SLOT_NZCV / 8));
            self.w(enc::msr_nzcv(T1));
            self.w(enc::addsub_reg(true, false, false, T0, T0, ARENA, 0, 0)); // host ptr
        }

        /// x16 = base guest register value (rn=31 is SP).
        fn base_to_t0(&mut self, rn: u8) {
            match rn {
                31 => self.ldr_state(T0, OFF_SP),
                PLAT => self.ldr_state(T0, u32::from(PLAT) * 8),
                g => self.w(enc::mov_reg(true, T0, g)),
            }
        }
        /// Single load/store address into x16; writeback value
        /// (modes 1/3) saved to the frame slot, committed by
        /// `ls_writeback` only after a successful access.
        fn ls_addr(&mut self, rn: u8, offset: i64, rm: u8, opt: u8, scaled: bool, mode: u8, size: u8) {
            self.base_to_t0(rn);
            match mode {
                1 => {
                    // post: addr = base, wb = base + offset
                    self.add_const(T1, T0, offset, T1);
                    self.w(enc::str_x(T1, SP, SLOT_WB / 8));
                }
                2 => {
                    match rm {
                        PLAT => self.ldr_state(T1, u32::from(PLAT) * 8),
                        31 => self.w(enc::mov_reg(true, T1, 31)),
                        g => self.w(enc::mov_reg(true, T1, g)),
                    }
                    match opt {
                        2 => self.w(enc::mov_reg(false, T1, T1)), // uxtw
                        6 => {
                            // sxtw x17, w17 = sbfm x17, x17, #0, #31
                            self.w(0x9340_0000 | 31 << 10 | u32::from(T1) << 5 | u32::from(T1));
                        }
                        _ => {} // lsl (uxtx)
                    }
                    if scaled && size > 1 {
                        let sh = u32::from(size.trailing_zeros());
                        // lsl x17, x17, #sh = ubfm immr=64-sh, imms=63-sh
                        self.w(
                            0xD340_0000 | (64 - sh) << 16 | (63 - sh) << 10
                                | u32::from(T1) << 5 | u32::from(T1),
                        );
                    }
                    self.w(enc::addsub_reg(true, false, false, T0, T0, T1, 0, 0));
                }
                3 => {
                    self.add_const(T0, T0, offset, T1);
                    self.w(enc::str_x(T0, SP, SLOT_WB / 8));
                }
                _ => self.add_const(T0, T0, offset, T1),
            }
        }
        fn ls_writeback(&mut self, rn: u8) {
            self.w(enc::ldr_x(T1, SP, SLOT_WB / 8));
            match rn {
                31 => self.str_state(T1, OFF_SP),
                PLAT => self.str_state(T1, u32::from(PLAT) * 8),
                g => self.w(enc::mov_reg(true, g, T1)),
            }
        }
        /// Load [x16 + byte_off] per size/sign into `reg`
        /// (unsigned-offset encoding; byte_off is 0 or size).
        fn arena_load(&mut self, reg: u8, size: u8, sign: bool, dst64: bool, byte_off: u32) {
            let base = match (size, sign, dst64) {
                (1, false, _) => 0x3940_0000, // ldrb w
                (1, true, true) => 0x3980_0000, // ldrsb x
                (1, true, false) => 0x39C0_0000, // ldrsb w
                (2, false, _) => 0x7940_0000, // ldrh w
                (2, true, true) => 0x7980_0000, // ldrsh x
                (2, true, false) => 0x79C0_0000, // ldrsh w
                (4, false, _) => 0xB940_0000, // ldr w
                (4, true, _) => 0xB980_0000, // ldrsw x
                _ => 0xF940_0000,             // ldr x
            };
            let imm12 = byte_off >> size.trailing_zeros();
            self.w(base | imm12 << 10 | u32::from(T0) << 5 | u32::from(reg));
        }
        fn arena_store(&mut self, reg: u8, size: u8, byte_off: u32) {
            let base = match size {
                1 => 0x3900_0000, // strb
                2 => 0x7900_0000, // strh
                4 => 0xB900_0000, // str w
                _ => 0xF900_0000, // str x
            };
            let imm12 = byte_off >> size.trailing_zeros();
            self.w(base | imm12 << 10 | u32::from(T0) << 5 | u32::from(reg));
        }
        /// Commit a loaded element (in x17) to guest rt.
        fn commit_load(&mut self, rt: u8) {
            match rt {
                PLAT => self.str_state(T1, u32::from(PLAT) * 8),
                31 => {}
                g => self.w(enc::mov_reg(true, g, T1)),
            }
        }
        fn load_elem(&mut self, rt: u8, size: u8, sign: bool, dst64: bool, byte_off: u32) {
            if rt == PLAT || rt == 31 {
                self.arena_load(T1, size, sign, dst64, byte_off);
                self.commit_load(rt);
            } else {
                self.arena_load(rt, size, sign, dst64, byte_off);
            }
        }
        fn store_elem(&mut self, rt: u8, size: u8, byte_off: u32) {
            match rt {
                PLAT => {
                    self.ldr_state(T1, u32::from(PLAT) * 8);
                    self.arena_store(T1, size, byte_off);
                }
                g => self.arena_store(g, size, byte_off), // 31 = xzr/wzr
            }
        }

        fn emit_op(&mut self, op: Op, pc: u64) {
            match op {
                Op::Nop => self.w(enc::nop()),
                Op::MovWide { rd, imm, shift, kind, is64 } => {
                    if !is64 && shift >= 32 {
                        // Unallocated encoding; tier-1/x64 semantics:
                        // movz -> 0, movn -> all-ones, movk -> zero-extend.
                        match (kind, rd) {
                            (_, 31) => {}
                            (2, PLAT) => {
                                self.w(enc::movz(true, T0, 0, 0));
                                self.commit18(rd);
                            }
                            (2, g) => self.w(enc::mov_reg(false, g, 31)),
                            (0, PLAT) => {
                                self.w(enc::movn(true, T0, 0, 0));
                                self.commit18(rd);
                            }
                            (0, g) => self.w(enc::movn(false, g, 0, 0)),
                            (_, PLAT) => {
                                self.preload18(&[PLAT]);
                                self.w(enc::mov_reg(false, T0, T0));
                                self.commit18(rd);
                            }
                            (_, g) => self.w(enc::mov_reg(false, g, g)),
                        }
                        return;
                    }
                    if kind == 3 {
                        self.preload18(&[rd]); // movk reads rd
                    }
                    self.w(enc::mov_wide(is64, kind, Self::map(rd), imm as u32, shift / 16));
                    self.commit18(rd);
                }
                Op::Adr { rd, value } => {
                    if rd != 31 {
                        self.imm64(Self::map(rd), value);
                        self.commit18(rd);
                    }
                }
                Op::AddImm { rd, rn, imm, sub, flags, is64 } => {
                    // rd/rn = 31 encode SP (or xzr for flags rd)
                    // architecturally, matching tier-1 exactly.
                    self.preload18(&[rn]);
                    let (sh, imm12) = if imm >= 4096 { (true, (imm >> 12) as u32) } else { (false, imm as u32) };
                    let word = if sub && flags {
                        enc::subs_imm(is64, Self::map(rd), Self::map(rn), imm12, sh)
                    } else if sub {
                        enc::sub_imm(is64, Self::map(rd), Self::map(rn), imm12, sh)
                    } else if flags {
                        enc::adds_imm(is64, Self::map(rd), Self::map(rn), imm12, sh)
                    } else {
                        enc::add_imm(is64, Self::map(rd), Self::map(rn), imm12, sh)
                    };
                    self.w(word);
                    self.commit18(rd);
                }
                Op::LogicImm { rd, rn, imm, opc, is64 } => {
                    let (n, immr, imms) =
                        encode_bitmask(imm, is64).expect("validated in compile_block");
                    self.preload18(&[rn]);
                    self.w(enc::logic_imm(is64, opc, Self::map(rd), Self::map(rn), n, immr, imms));
                    self.commit18(rd);
                }
                Op::AddReg { rd, rn, rm, shift, amount, sub, flags, is64 } => {
                    self.preload18(&[rn, rm]);
                    if !is64 && amount >= 32 && shift != 3 {
                        self.shifted_w_operand(rm, shift);
                        self.w(enc::addsub_reg(is64, sub, flags, Self::map(rd), Self::map(rn), T1, 0, 0));
                    } else {
                        let amt = if is64 { amount } else { amount & 31 };
                        self.w(enc::addsub_reg(
                            is64, sub, flags, Self::map(rd), Self::map(rn), Self::map(rm), shift, amt,
                        ));
                    }
                    self.commit18(rd);
                }
                Op::LogicReg { rd, rn, rm, shift, amount, opc, invert, is64 } => {
                    self.preload18(&[rn, rm]);
                    if !is64 && amount >= 32 && shift != 3 {
                        self.shifted_w_operand(rm, shift);
                        self.w(enc::logic_reg(is64, opc, invert, Self::map(rd), Self::map(rn), T1, 0, 0));
                    } else {
                        let amt = if is64 { amount } else { amount & 31 };
                        self.w(enc::logic_reg(
                            is64, opc, invert, Self::map(rd), Self::map(rn), Self::map(rm), shift, amt,
                        ));
                    }
                    self.commit18(rd);
                }
                Op::Madd { rd, rn, rm, ra, sub, is64 } => {
                    self.preload18(&[rn, rm, ra]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | 0x1B00_0000 | u32::from(Self::map(rm)) << 16
                            | u32::from(sub) << 15 | u32::from(Self::map(ra)) << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::MaddLong { rd, rn, rm, ra, op, sub } => {
                    self.preload18(&[rn, rm, ra]);
                    // SMULH/UMULH: ra/sub fields are opcode bits;
                    // tier-1 ignores them, force the valid form.
                    let (ra, sub) = if op == 2 || op == 6 { (31, false) } else { (Self::map(ra), sub) };
                    self.w(
                        0x9B00_0000 | u32::from(op) << 21 | u32::from(Self::map(rm)) << 16
                            | u32::from(sub) << 15 | u32::from(ra) << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Div { rd, rn, rm, signed, is64 } => {
                    self.preload18(&[rn, rm]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    let opcode = if signed { 3u32 } else { 2 };
                    self.w(
                        sf | 0x1AC0_0000 | u32::from(Self::map(rm)) << 16 | opcode << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::ShiftVar { rd, rn, rm, kind, is64 } => {
                    self.preload18(&[rn, rm]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | 0x1AC0_0000 | u32::from(Self::map(rm)) << 16
                            | u32::from(8 + kind) << 10 | u32::from(Self::map(rn)) << 5
                            | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Csel { rd, rn, rm, cond, op, o2, is64 } => {
                    self.preload18(&[rn, rm]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | u32::from(op) << 30 | 0x1A80_0000 | u32::from(Self::map(rm)) << 16
                            | u32::from(cond) << 12 | u32::from(o2) << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Ccmp { rn, rm, cond, nzcv, is64, sub, imm } => {
                    if imm {
                        self.preload18(&[rn]);
                    } else {
                        self.preload18(&[rn, rm]);
                    }
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    let rm_field = if imm { u32::from(rm) } else { u32::from(Self::map(rm)) };
                    self.w(
                        sf | u32::from(sub) << 30 | 0x1A40_0000 | rm_field << 16
                            | u32::from(cond) << 12 | u32::from(imm) << 11
                            | u32::from(Self::map(rn)) << 5 | u32::from(nzcv & 0xF),
                    );
                }
                Op::AddExt { rd, rn, rm, option, imm3, sub, flags, is64 } => {
                    self.preload18(&[rn, rm]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | u32::from(sub) << 30 | u32::from(flags) << 29 | 0x0B20_0000
                            | u32::from(Self::map(rm)) << 16 | u32::from(option) << 13
                            | u32::from(imm3) << 10 | u32::from(Self::map(rn)) << 5
                            | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Extr { rd, rn, rm, lsb, is64 } => {
                    self.preload18(&[rn, rm]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    let lsb = if is64 { lsb } else { lsb & 31 };
                    self.w(
                        sf | 0x1380_0000 | if is64 { 1 << 22 } else { 0 }
                            | u32::from(Self::map(rm)) << 16 | u32::from(lsb) << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::OneSrc { rd, rn, op, is64 } => {
                    self.preload18(&[rn]);
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | 0x5AC0_0000 | u32::from(op) << 10
                            | u32::from(Self::map(rn)) << 5 | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Bitfield { rd, rn, immr, imms, opc, is64 } => {
                    // BFM (opc 1) also reads rd.
                    if opc == 1 {
                        self.preload18(&[rn, rd]);
                    } else {
                        self.preload18(&[rn]);
                    }
                    let sf = if is64 { 1u32 << 31 } else { 0 };
                    self.w(
                        sf | u32::from(opc) << 29 | 0x1300_0000
                            | if is64 { 1 << 22 } else { 0 } | u32::from(immr) << 16
                            | u32::from(imms) << 10 | u32::from(Self::map(rn)) << 5
                            | u32::from(Self::map(rd)),
                    );
                    self.commit18(rd);
                }
                Op::Load { rt, rn, offset, rm, opt, scaled, mode, size, sign, dst64 } => {
                    self.ls_addr(rn, offset, rm, opt, scaled, mode, size);
                    self.check_addr(pc, u64::from(size), false);
                    self.load_elem(rt, size, sign, dst64, 0);
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn);
                    }
                }
                Op::Store { rt, rn, offset, rm, opt, scaled, mode, size } => {
                    self.ls_addr(rn, offset, rm, opt, scaled, mode, size);
                    self.check_addr(pc, u64::from(size), true);
                    self.store_elem(rt, size, 0);
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn);
                    }
                }
                Op::LoadLit { rt, addr, is64 } => {
                    self.imm64(T0, addr);
                    self.check_addr(pc, if is64 { 8 } else { 4 }, false);
                    self.load_elem(rt, if is64 { 8 } else { 4 }, false, is64, 0);
                }
                Op::Pair { rt, rt2, rn, offset, mode, load, size, sign } => {
                    self.base_to_t0(rn);
                    match mode {
                        1 => {
                            self.add_const(T1, T0, offset, T1);
                            self.w(enc::str_x(T1, SP, SLOT_WB / 8));
                        }
                        3 => {
                            self.add_const(T0, T0, offset, T1);
                            self.w(enc::str_x(T0, SP, SLOT_WB / 8));
                        }
                        _ => self.add_const(T0, T0, offset, T1),
                    }
                    // Whole pair checked as one range: no partial
                    // pair access on fault.
                    self.check_addr(pc, u64::from(size) * 2, !load);
                    if load {
                        // Sequential commit matches tier-1 order
                        // (rt2 wins when rt == rt2; writeback last).
                        let dst64 = sign || size == 8;
                        self.load_elem(rt, size, sign, dst64, 0);
                        self.load_elem(rt2, size, sign, dst64, u32::from(size));
                    } else {
                        self.store_elem(rt, size, 0);
                        self.store_elem(rt2, size, u32::from(size));
                    }
                    if mode == 1 || mode == 3 {
                        self.ls_writeback(rn);
                    }
                }
                Op::Branch { target, link } => {
                    if link {
                        self.imm64(30, pc + 4);
                    }
                    self.branch_always(pc, target);
                }
                Op::BranchCond { target, cond } => self.branch_bcond(cond, pc, target),
                Op::Cbz { rt, target, nonzero, is64 } => {
                    self.preload18(&[rt]);
                    self.branch_cbz(is64, Self::map(rt), nonzero, pc, target);
                }
                Op::Tbz { rt, bit, target, nonzero } => {
                    self.preload18(&[rt]);
                    self.branch_tbz(Self::map(rt), bit, nonzero, pc, target);
                }
                Op::BranchReg { rn, link } => {
                    // Copy target to x16 first: BLR x30 must read
                    // the old x30 before the link write.
                    match rn {
                        PLAT => self.ldr_state(T0, u32::from(PLAT) * 8),
                        31 => self.w(enc::mov_reg(true, T0, 31)),
                        g => self.w(enc::mov_reg(true, T0, g)),
                    }
                    if link {
                        self.imm64(30, pc + 4);
                    }
                    self.jmp_stub(X_BRANCH, StubPc::Reg16, StubInfo::Imm(0));
                }
                Op::Svc(imm) => {
                    self.jmp_stub(X_SVC, StubPc::Imm(pc + 4), StubInfo::Imm(u64::from(imm)));
                }
                Op::Brk(imm) => {
                    self.jmp_stub(X_BRK, StubPc::Imm(pc + 4), StubInfo::Imm(u64::from(imm)));
                }
                Op::Fallback(insn) => {
                    self.jmp_stub(X_FALLBACK, StubPc::Imm(pc), StubInfo::Imm(u64::from(insn)));
                }
            }
        }

        /// w17 = w(rm) shifted by >= 32 (unallocated imm6 in
        /// 32-bit shifted-register forms; tier-1 semantics).
        /// Caller has preloaded guest x18 into x16 if needed.
        fn shifted_w_operand(&mut self, rm: u8, shift: u8) {
            match shift {
                2 => {
                    // asr w17, wRm, #31 = sbfm w17, wRm, #31, #31
                    self.w(0x1300_0000 | 31 << 16 | 31 << 10 | u32::from(Self::map(rm)) << 5 | u32::from(T1));
                }
                _ => self.w(enc::mov_reg(false, T1, 31)), // lsl/lsr -> 0
            }
        }

        fn emit_entry(&mut self, entry_pc: u64) {
            // Frame: slots + saved host x19-x30.
            self.w(enc::sub_imm(true, SP, SP, 128, false));
            for (i, (a, b)) in [(19u8, 20u8), (21, 22), (23, 24), (25, 26), (27, 28), (29, 30)]
                .iter()
                .enumerate()
            {
                self.w(enc::stp_off(*a, *b, SP, 4 + (i as i32) * 2));
            }
            // Args: x0 state, x1 arena host, x2 guest base,
            // x3 arena len (baked), x4 budget.
            self.w(enc::str_x(2, SP, SLOT_GUEST_BASE / 8));
            self.w(enc::mov_reg(true, STATE, 0));
            self.w(enc::mov_reg(true, ARENA, 1));
            self.w(enc::mov_reg(true, BUDGET, 4));
            // Load guest registers (x18/x26/x27/x28 stay in state).
            for (a, b, off) in [
                (0u8, 1u8, 0u32), (2, 3, 16), (4, 5, 32), (6, 7, 48), (8, 9, 64),
                (10, 11, 80), (12, 13, 96), (14, 15, 112), (19, 20, 152), (21, 22, 168),
                (23, 24, 184), (29, 30, 232),
            ] {
                self.w(enc::ldp_off(a, b, STATE, (off / 8) as i32));
            }
            self.ldr_state(25, 200);
            // Install guest NZCV, then flag-free budget test so
            // the Budget stub stores the guest flags unchanged.
            self.w(0xB940_0000 | (OFF_NZCV / 4) << 10 | u32::from(STATE) << 5 | u32::from(T0)); // ldr w16
            self.w(enc::msr_nzcv(T0));
            let s = self.stub(X_BUDGET, StubPc::Imm(entry_pc), StubInfo::Imm(0));
            self.w(enc::tbz(BUDGET, 63, 8));
            self.b_stub(s);
            self.w(enc::cbnz(true, BUDGET, 8));
            self.b_stub(s);
        }

        fn emit_stub(&mut self, stub: Stub) {
            // Dynamic pc/info first (temps hold them), then NZCV
            // before anything that could set flags.
            if let StubPc::Reg16 = stub.pc {
                self.str_state(T0, OFF_PC);
            }
            if let StubInfo::Reg17 = stub.info {
                self.str_state(T1, OFF_INFO);
            }
            self.w(enc::mrs_nzcv(T0));
            self.w(0xB900_0000 | (OFF_NZCV / 4) << 10 | u32::from(STATE) << 5 | u32::from(T0)); // str w16
            for (a, b, off) in [
                (0u8, 1u8, 0u32), (2, 3, 16), (4, 5, 32), (6, 7, 48), (8, 9, 64),
                (10, 11, 80), (12, 13, 96), (14, 15, 112), (19, 20, 152), (21, 22, 168),
                (23, 24, 184), (29, 30, 232),
            ] {
                self.w(enc::stp_off(a, b, STATE, (off / 8) as i32));
            }
            self.str_state(25, 200);
            if let StubPc::Imm(pc) = stub.pc {
                self.imm64(T0, pc);
                self.str_state(T0, OFF_PC);
            }
            if let StubInfo::Imm(info) = stub.info {
                self.imm64(T0, info);
                self.str_state(T0, OFF_INFO);
            }
            self.w(enc::movz(false, T0, stub.kind, 0));
            self.w(0xB900_0000 | (OFF_EXIT / 4) << 10 | u32::from(STATE) << 5 | u32::from(T0)); // str w16
            self.str_state(BUDGET, OFF_BUDGET);
            for (i, (a, b)) in [(19u8, 20u8), (21, 22), (23, 24), (25, 26), (27, 28), (29, 30)]
                .iter()
                .enumerate()
            {
                self.w(enc::ldp_off(*a, *b, SP, 4 + (i as i32) * 2));
            }
            self.w(enc::add_imm(true, SP, SP, 128, false));
            self.w(enc::ret(30));
        }

        fn compile(mut self, ops: &[Op]) -> (Vec<u8>, Vec<(u64, usize)>) {
            self.emit_entry(self.start_pc);
            for (i, &op) in ops.iter().enumerate() {
                let pc = self.start_pc + (i as u64) * 4;
                self.labels.insert(pc, self.here());
                self.emit_op(op, pc);
            }
            self.jmp_stub(X_BRANCH, StubPc::Imm(self.end_pc), StubInfo::Imm(0));
            // Mid-block entry trampolines for load/store insns
            // (MemMiss resume), same contract as the x64 emitter.
            let mut entries = Vec::new();
            for (i, &op) in ops.iter().enumerate() {
                if matches!(op, Op::Load { .. } | Op::Store { .. } | Op::Pair { .. } | Op::LoadLit { .. }) {
                    let pc = self.start_pc + (i as u64) * 4;
                    entries.push((pc, self.here()));
                    self.emit_entry(pc);
                    self.b_fix(Fix::Label(pc));
                }
            }
            let mut stub_offsets = Vec::new();
            for i in 0..self.stubs.len() {
                stub_offsets.push(self.here());
                let stub = self.stubs[i];
                self.emit_stub(stub);
            }
            for (pos, fix, kind) in &self.fixups {
                let target = match fix {
                    Fix::Label(pc) => *self.labels.get(pc).expect("internal label"),
                    Fix::Stub(i) => stub_offsets[*i],
                    Fix::Offset(o) => *o,
                };
                let rel = target as i64 - *pos as i64;
                debug_assert_eq!(rel % 4, 0);
                let field = match kind {
                    FixKind::B26 => (rel >> 2) as u32 & 0x03FF_FFFF,
                    FixKind::Cond19 => ((rel >> 2) as u32 & 0x7_FFFF) << 5,
                };
                let mut word = u32::from_le_bytes(self.buf[*pos..*pos + 4].try_into().unwrap());
                word |= field;
                self.buf[*pos..*pos + 4].copy_from_slice(&word.to_le_bytes());
            }
            (self.buf, entries)
        }
    }

    /// Compile decoded ops; `Error::Declined` when the block
    /// references reserved guest registers (caller: tier-1).
    pub(super) fn compile_block(pc: u64, ops: &[Op], arena_len: u64, table_mode: bool) -> Result<(Vec<u8>, Vec<(u64, usize)>), Error> {
        for op in ops {
            if op_declines(op) {
                return Err(Error::Declined);
            }
            if let Op::LogicImm { imm, is64, .. } = *op {
                if encode_bitmask(imm, is64).is_none() {
                    return Err(Error::Declined);
                }
            }
        }
        Ok(Compiler::new(pc, ops.len(), arena_len, table_mode).compile(ops))
    }

    /// Decode + compile a guest block. Public so encoding and
    /// decline behaviour are testable on non-aarch64 hosts.
    pub fn compile_words(pc: u64, words: &[u32], arena_len: usize) -> Result<Vec<u8>, Error> {
        compile_words_mode(pc, words, arena_len, false)
    }
    pub fn compile_words_table(pc: u64, words: &[u32]) -> Result<Vec<u8>, Error> {
        compile_words_mode(pc, words, 0, true)
    }
    fn compile_words_mode(pc: u64, words: &[u32], arena_len: usize, table_mode: bool) -> Result<Vec<u8>, Error> {
        let ops: Vec<Op> = words
            .iter()
            .enumerate()
            .map(|(i, &w)| decode(w, pc + (i as u64) * 4))
            .collect();
        compile_block(pc, &ops, arena_len as u64, table_mode).map(|(code, _)| code)
    }
}


// ------------------------------------------------------------------
// Code cache + public API.
// ------------------------------------------------------------------

struct BlockInfo {
    code_off: usize,
    guest_len: u64,
    arena_len: usize,
    table_mode: bool,
    /// Source words, for shared-cache adoption validation.
    words: Vec<u32>,
}

/// mmap'd native code cache. Blocks are keyed by guest start PC.
/// Appending flips the whole mapping RW, copies, flushes icache,
/// flips RX (never RWX). Safe under today's cooperative
/// single-host-thread scheduling; a multi-threaded runtime needs
/// per-page flips or dual mappings (docs/native-dbt.md).
pub struct NativeCache {
    ptr: *mut u8,
    cap: usize,
    used: usize,
    blocks: HashMap<u64, BlockInfo>,
    /// Mid-block entry trampolines: guest pc -> (block start, code off).
    entries: HashMap<u64, (u64, usize)>,
    pub stats_compiled: u64,
    pub stats_code_bytes: u64,
}

// The cache is only ever used from the thread that owns the
// guest process slice; generated code holds no Rust references.
unsafe impl Send for NativeCache {}

impl NativeCache {
    pub fn new(cap: usize) -> Result<Self, Error> {
        let cap = cap.max(4096).next_multiple_of(4096);
        let ptr = unsafe { host_mmap(cap)? };
        unsafe { host_mprotect(ptr, cap, PROT_READ | PROT_EXEC)? };
        Ok(Self {
            ptr,
            cap,
            used: 0,
            blocks: HashMap::new(),
            entries: HashMap::new(),
            stats_compiled: 0,
            stats_code_bytes: 0,
        })
    }

    pub fn cached_blocks(&self) -> usize {
        self.blocks.len()
    }
    pub fn contains(&self, pc: u64) -> bool {
        self.blocks.contains_key(&pc)
    }
    /// Block start for a block-start or mid-block entry pc.
    pub fn entry_block(&self, pc: u64) -> Option<u64> {
        if self.blocks.contains_key(&pc) {
            Some(pc)
        } else {
            self.entries.get(&pc).map(|&(start, _)| start)
        }
    }

    /// Translate `words` (the guest block starting at `pc`) into
    /// native code. `arena_len` is baked into bounds checks, so a
    /// block must only run against an arena of that length
    /// ([`NativeCache::run`] enforces it). Branch targets inside
    /// `[pc, pc + 4*words.len())` become native jumps; the caller
    /// chooses block extent (tier-1 stops at control flow / page
    /// boundary; a loop body including its back-edge is the
    /// profitable unit here).
    pub fn compile(&mut self, pc: u64, words: &[u32], arena_len: usize) -> Result<(), Error> {
        self.compile_mode(pc, words, arena_len, false)
    }

    /// Compile a table-mode block (region table instead of flat
    /// arena; see [`MemTable`]). Run with [`NativeCache::run_table`].
    pub fn compile_table(&mut self, pc: u64, words: &[u32]) -> Result<(), Error> {
        self.compile_mode(pc, words, 0, true)
    }

    /// Source words of the cached block at `pc`, for adoption
    /// validation against a different address space.
    pub fn block_words(&self, pc: u64) -> Option<&[u32]> {
        self.blocks.get(&pc).map(|b| b.words.as_slice())
    }

    fn compile_mode(
        &mut self,
        pc: u64,
        words: &[u32],
        arena_len: usize,
        table_mode: bool,
    ) -> Result<(), Error> {
        if words.is_empty() || (!table_mode && arena_len < 16) {
            return Err(Error::BadInput);
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = (pc, words, arena_len, table_mode);
            return Err(Error::UnsupportedHost);
        }
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            let ops: Vec<Op> = words
                .iter()
                .enumerate()
                .map(|(i, &w)| decode(w, pc + (i as u64) * 4))
                .collect();
            #[cfg(target_arch = "x86_64")]
            let (code, entries) =
                compile_x64::Compiler::new(pc, &ops, arena_len as u64, table_mode).compile(&ops);
            #[cfg(target_arch = "aarch64")]
            let (code, entries) =
                compile_arm64::compile_block(pc, &ops, arena_len as u64, table_mode)?;
            let off = self.used.next_multiple_of(16);
            if off + code.len() > self.cap {
                return Err(Error::CacheFull);
            }
            // Flip only the pages being written, not the whole
            // cache: mprotect over a multi-MB range per block
            // compile dominated spawn-path native cost (TLB /
            // page-table work under load). Cooperative single
            // host thread: nothing executes from the cache while
            // compiling, so a writable page holding older blocks
            // is never executed in that state.
            let page_start = off & !4095;
            let page_len = (off + code.len()).next_multiple_of(4096) - page_start;
            unsafe {
                host_mprotect(self.ptr.add(page_start), page_len, PROT_READ | PROT_WRITE)?;
                core::ptr::copy_nonoverlapping(code.as_ptr(), self.ptr.add(off), code.len());
                flush_icache(self.ptr.add(off), code.len());
                host_mprotect(self.ptr.add(page_start), page_len, PROT_READ | PROT_EXEC)?;
            }
            self.used = off + code.len();
            for (epc, eoff) in entries {
                self.entries.insert(epc, (pc, off + eoff));
            }
            self.blocks.insert(
                pc,
                BlockInfo {
                    code_off: off,
                    guest_len: (words.len() as u64) * 4,
                    arena_len,
                    table_mode,
                    words: words.to_vec(),
                },
            );
            self.stats_compiled += 1;
            self.stats_code_bytes += code.len() as u64;
            Ok(())
        }
    }

    /// Run the cached block at `state.pc`. Returns `None` when no
    /// block is cached there or the arena length differs from
    /// compile time (caller falls back to tier-1/interpreter).
    /// `budget` is in guest instructions, charged at taken
    /// back-edges; `state.budget_left` reports the remainder
    /// before the caller's final-pass charge.
    pub fn run(&mut self, state: &mut NativeState, arena: &Arena, budget: i64) -> Option<Exit> {
        let (block, entry_off) = self.lookup(state.pc)?;
        if block.table_mode || block.arena_len != arena.len {
            return None;
        }
        let entry = unsafe { self.ptr.add(entry_off) };
        type Entry = unsafe extern "C" fn(*mut NativeState, *mut u8, u64, u64, i64);
        let f: Entry = unsafe { core::mem::transmute(entry) };
        unsafe {
            f(
                state as *mut NativeState,
                arena.host,
                arena.guest_base,
                arena.len as u64,
                budget,
            );
        }
        Some(match state.exit {
            0 => Exit::Branch,
            1 => Exit::Budget,
            2 => Exit::Syscall(state.info as u16),
            3 => Exit::Brk(state.info as u16),
            4 => Exit::Fallback {
                pc: state.pc,
                insn: state.info as u32,
            },
            6 => Exit::MemMiss { pc: state.pc, addr: state.info, write: false },
            7 => Exit::MemMiss { pc: state.pc, addr: state.info, write: true },
            _ => Exit::Fault(state.info),
        })
    }

    /// Run the cached table-mode block at `state.pc` against
    /// `table`. `None` when no table-mode block is cached there.
    pub fn run_table(
        &mut self,
        state: &mut NativeState,
        table: &mut MemTable,
        budget: i64,
    ) -> Option<Exit> {
        let (block, entry_off) = self.lookup(state.pc)?;
        if !block.table_mode {
            return None;
        }
        let entry = unsafe { self.ptr.add(entry_off) };
        type Entry = unsafe extern "C" fn(*mut NativeState, *mut u8, u64, u64, i64);
        let f: Entry = unsafe { core::mem::transmute(entry) };
        unsafe {
            f(state as *mut NativeState, table.ptr(), 0, 0, budget);
        }
        Some(match state.exit {
            0 => Exit::Branch,
            1 => Exit::Budget,
            2 => Exit::Syscall(state.info as u16),
            3 => Exit::Brk(state.info as u16),
            4 => Exit::Fallback { pc: state.pc, insn: state.info as u32 },
            6 => Exit::MemMiss { pc: state.pc, addr: state.info, write: false },
            7 => Exit::MemMiss { pc: state.pc, addr: state.info, write: true },
            _ => Exit::Fault(state.info),
        })
    }

    fn lookup(&self, pc: u64) -> Option<(&BlockInfo, usize)> {
        if let Some(block) = self.blocks.get(&pc) {
            return Some((block, block.code_off));
        }
        let &(start, off) = self.entries.get(&pc)?;
        self.blocks.get(&start).map(|b| (b, off))
    }

    /// Drop cached blocks overlapping `[addr, addr+len)` (SMC /
    /// munmap / mprotect). Code bytes are reclaimed on `clear`;
    /// dropped blocks are unreachable immediately.
    pub fn invalidate_range(&mut self, addr: u64, len: u64) {
        let end = addr.saturating_add(len);
        self.blocks
            .retain(|&pc, b| pc + b.guest_len <= addr || pc >= end);
        self.entries.retain(|&pc, _| pc < addr || pc >= end);
    }

    /// Drop everything and reclaim code space (execve).
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.entries.clear();
        self.used = 0;
    }
}

impl Drop for NativeCache {
    fn drop(&mut self) {
        unsafe {
            sys6(SYS_MUNMAP, self.ptr as i64, self.cap as i64, 0, 0, 0, 0);
        }
    }
}
