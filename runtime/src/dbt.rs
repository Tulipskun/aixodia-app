//! Tier-1 dynamic binary translation prototype (clean-room).
//!
//! This module is deliberately self-contained: it does not depend on
//! `crate::cpu` / `crate::memory`. Integration in `runtime.rs` adapts
//! [`State`] to `Cpu` and [`GuestMem`] to `GuestMemory`; see
//! `docs/dbt-design.md`.
//!
//! Model: guest basic blocks are decoded once into a portable IR
//! ([`Op`]), cached by guest PC, and executed by a threaded-code
//! dispatch loop. Decoding is the expensive part of interpretation
//! (fetch + a long mask/compare chain per instruction, every time);
//! a cached block pays it once and then runs pre-decoded ops with
//! immediates and branch targets already resolved. The IR is the
//! seam where an aarch64 native-code backend will later replace the
//! dispatch loop on Android; on x86_64 (this VM, the test machine)
//! the dispatch loop is the backend.
//!
//! Anything not translated becomes an explicit [`Exit::Fallback`]
//! carrying the guest PC and raw instruction, so the caller can run
//! exactly one interpreter step there and re-enter translation at
//! the next PC. Syscalls, `brk`, and memory faults are exits too:
//! translated code never handles them itself.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

/// FxHash-style hasher for integer keys: std SipHash per lookup
/// was measurable in spawn (174k shared-pool adoptions + cache
/// inserts per 100 spawns, all keyed by PC). Keys are guest PCs,
/// not attacker-controlled strings; hash-flooding resistance is
/// not the threat model here.
#[derive(Default)]
pub struct FastHasher(u64);

impl Hasher for FastHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

pub type FastBuildHasher = BuildHasherDefault<FastHasher>;
pub type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;
pub type FastSet<T> = HashSet<T, FastBuildHasher>;

/// Process-wide (per host thread) pool of translated blocks that
/// outlives any one guest address space. execve used to throw the
/// whole cache away, so every spawn of /bin/true re-translated
/// ~1,744 ld.so/libc blocks before doing any work; spawn cost was
/// mostly re-decoding the same bytes at the same fixed addresses
/// (PIE base and interp base are constants, ld.so maps libc
/// deterministically). A block is adopted into a fresh cache only
/// after every source word is re-fetched from the new address
/// space and matches, so a different binary (or SMC) at the same
/// PC can never run stale ops: identical words at an identical PC
/// decode to identical ops, including PC-relative immediates.
/// Keyed by (pc, simd_enabled) because SIMD translation embeds
/// real ops vs Fallback depending on that flag. Thread-local: the
/// scheduler is cooperative on one host thread, and separate
/// terminal tabs on other host threads get their own pool rather
/// than needing synchronization. Capped; on overflow the pool is
/// dropped wholesale (retranslation is always correct).
const SHARED_CACHE_CAP: usize = 65_536;

thread_local! {
    static SHARED_CACHE: RefCell<FastMap<(u64, bool), Rc<Block>>> =
        RefCell::new(FastMap::default());
    /// Cumulative across every Dbt on this thread (per-Dbt Stats
    /// die with reaped children; spawn profiling needs totals).
    static SHARED_TOTALS: RefCell<(u64, u64, u64, u64)> =
        const { RefCell::new((0, 0, 0, 0)) };
}

/// (translations, adoptions, translate_ns, adopt_ns) cumulative
/// on this host thread.
pub fn shared_totals() -> (u64, u64, u64, u64) {
    SHARED_TOTALS.with(|t| *t.borrow())
}

fn shared_cache_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("AIXODIA_NO_SHARED_DBT").is_none())
}

/// Drop the shared pool (tests that need a cold cache, and any
/// caller that wants to bound memory after a big workload).
pub fn clear_shared_cache() {
    SHARED_CACHE.with(|c| c.borrow_mut().clear());
}

pub fn shared_cache_len() -> usize {
    SHARED_CACHE.with(|c| c.borrow().len())
}

/// AIXODIA_PROFILE=1 turns on wall-time accounting in Stats
/// (translate_ns / adopt_ns). Off by default: no Instant calls on
/// the hot path.
pub fn profiling_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("AIXODIA_PROFILE").is_some())
}

/// Guest CPU state the translator operates on. Mirrors the integer
/// half of `crate::cpu::Cpu` (x0..x30, sp, pc, NZCV). SIMD/FP state
/// is not touched by tier-1 ops; instructions that need it fall back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
}

impl State {
    pub fn new(pc: u64, sp: u64) -> Self {
        Self {
            x: [0; 31],
            sp,
            pc,
            n: false,
            z: false,
            c: false,
            v: false,
        }
    }

    #[inline]
    pub fn rx(&self, r: u8) -> u64 {
        if r == 31 {
            0
        } else {
            self.x[r as usize]
        }
    }

    #[inline]
    pub fn rx_sp(&self, r: u8) -> u64 {
        if r == 31 {
            self.sp
        } else {
            self.x[r as usize]
        }
    }

    #[inline]
    pub fn wx(&mut self, r: u8, v: u64, is64: bool) {
        if r != 31 {
            self.x[r as usize] = if is64 { v } else { v as u32 as u64 };
        }
    }

    #[inline]
    pub fn wx_sp(&mut self, r: u8, v: u64, is64: bool) {
        let val = if is64 { v } else { v as u32 as u64 };
        if r == 31 {
            self.sp = val;
        } else {
            self.x[r as usize] = val;
        }
    }

    fn cond_holds(&self, cond: u8) -> bool {
        let base = match (cond >> 1) & 0x7 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => true,
        };
        if (cond & 1) == 1 && (cond & 0xE) != 0xE {
            !base
        } else {
            base
        }
    }

    fn set_flags_add(&mut self, a: u64, b: u64, is64: bool, sub: bool) -> u64 {
        if is64 {
            let rhs = if sub { !b } else { b };
            let (r1, c1) = a.overflowing_add(rhs);
            let (res, c2) = r1.overflowing_add(u64::from(sub));
            self.n = (res as i64) < 0;
            self.z = res == 0;
            self.c = c1 || c2;
            self.v = ((a ^ res) & (rhs ^ res)) >> 63 != 0;
            res
        } else {
            let (a, b) = (a as u32, b as u32);
            let rhs = if sub { !b } else { b };
            let (r1, c1) = a.overflowing_add(rhs);
            let (res, c2) = r1.overflowing_add(u32::from(sub));
            self.n = (res as i32) < 0;
            self.z = res == 0;
            self.c = c1 || c2;
            self.v = ((a ^ res) & (rhs ^ res)) >> 31 != 0;
            u64::from(res)
        }
    }
}

/// Why translated execution stopped. The caller (runtime) owns all
/// of these; the translator only reports them with `state.pc`
/// already pointing at the responsible guest instruction (or, for
/// `Syscall`/`Brk`, just past it, matching `Cpu::step` which
/// pre-advances pc before returning `Step::Syscall`/`Step::Brk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Step budget exhausted; `state.pc` is resumable.
    Budget,
    /// `svc #imm` executed; syscall number is in x8 as usual.
    Syscall(u16),
    /// `brk #imm` executed.
    Brk(u16),
    /// Instruction not covered by tier-1 translation. Run one
    /// interpreter step at `pc`, then re-enter.
    Fallback { pc: u64, insn: u32 },
    /// Checked memory access failed at this guest address.
    Fault(u64),
    /// Instruction fetch failed at this guest PC (unmapped code).
    /// Separate from Fault because the interpreter leaves pc at
    /// the faulting fetch, while a load/store fault reports pc
    /// already advanced past the instruction.
    FetchFault(u64),
    /// `state.pc` reached the configured stop PC (the runtime's
    /// sigreturn magic address): not guest code, never translate.
    StopPc,
}

/// Checked guest-memory interface for translated code. Every load
/// and store goes through here, so protection/mapping semantics
/// stay owned by the runtime's memory model. `size` is 1/2/4/8.
pub trait GuestMem {
    fn read(&mut self, addr: u64, size: u8) -> Result<u64, Exit>;
    fn write(&mut self, addr: u64, size: u8, val: u64) -> Result<(), Exit>;
    fn fetch32(&mut self, addr: u64) -> Result<u32, Exit> {
        Ok(self.read(addr, 4)? as u32)
    }
    /// Do the words at `addr` equal `words`? Shared-pool adoption
    /// validates every block this way; the default fetches word
    /// by word, adapters with a region model override with one
    /// slice compare (per-word fetch through the scalar path
    /// cost ~170 ns/word and ate half the adoption win).
    fn words_match(&mut self, addr: u64, words: &[u32]) -> Result<bool, Exit> {
        for (i, w) in words.iter().enumerate() {
            if self.fetch32(addr + (i as u64) * 4)? != *w {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// Drain guest-code pages written since the last call, as
    /// (addr, len) ranges. The runtime adapter records writes to
    /// executable pages in `GuestMemory`; the dispatch loop drains
    /// after every translated store so self-modifying code
    /// invalidates precisely instead of needing validate-on-entry.
    fn drain_code_writes(&mut self) -> Vec<(u64, u64)> {
        Vec::new()
    }
}

/// Flat byte-arena memory for tests and benchmarks: one contiguous
/// guest region with bounds checks. This is also the shape of the
/// planned Android fast path (guest arena mapped once, accesses
/// become base+offset with a range check).
pub struct FlatMem {
    pub base: u64,
    pub data: Vec<u8>,
}

impl FlatMem {
    pub fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: vec![0; size],
        }
    }

    pub fn load(&mut self, addr: u64, bytes: &[u8]) {
        let off = (addr - self.base) as usize;
        self.data[off..off + bytes.len()].copy_from_slice(bytes);
    }

    pub fn load_words(&mut self, addr: u64, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.load(addr + (i as u64) * 4, &w.to_le_bytes());
        }
    }

    fn offset(&self, addr: u64, size: u8) -> Result<usize, Exit> {
        let off = addr.checked_sub(self.base).ok_or(Exit::Fault(addr))?;
        let end = off
            .checked_add(u64::from(size))
            .ok_or(Exit::Fault(addr))?;
        if end > self.data.len() as u64 {
            return Err(Exit::Fault(addr));
        }
        Ok(off as usize)
    }
}

impl GuestMem for FlatMem {
    fn read(&mut self, addr: u64, size: u8) -> Result<u64, Exit> {
        let off = self.offset(addr, size)?;
        let mut buf = [0u8; 8];
        buf[..size as usize].copy_from_slice(&self.data[off..off + size as usize]);
        Ok(u64::from_le_bytes(buf))
    }

    fn write(&mut self, addr: u64, size: u8, val: u64) -> Result<(), Exit> {
        let off = self.offset(addr, size)?;
        self.data[off..off + size as usize].copy_from_slice(&val.to_le_bytes()[..size as usize]);
        Ok(())
    }
}

/// One pre-decoded guest instruction. Immediates are materialised,
/// branch targets resolved to absolute guest PCs, and register
/// fields unpacked, so execution is a flat match with no bit
/// surgery. `pc` is kept per-op only where an exit must report it
/// (fallback/fault attribution is by block start + index instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Nop,
    /// MOVN/MOVZ/MOVK: kind 0=not, 2=zero, 3=keep.
    MovWide {
        rd: u8,
        imm: u64,
        shift: u8,
        kind: u8,
        is64: bool,
    },
    /// ADD/SUB immediate; `sp` selects sp semantics for rn/rd
    /// (only when flags are not set, per the architecture).
    AddImm {
        rd: u8,
        rn: u8,
        imm: u64,
        sub: bool,
        flags: bool,
        is64: bool,
    },
    /// ADD/SUB shifted register. shift: 0=lsl 1=lsr 2=asr.
    AddReg {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: u8,
        amount: u8,
        sub: bool,
        flags: bool,
        is64: bool,
    },
    /// AND/ORR/EOR/ANDS shifted register. opc 0/1/2/3 as encoded.
    LogicReg {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: u8,
        amount: u8,
        opc: u8,
        invert: bool,
        is64: bool,
    },
    /// AND/ORR/EOR/ANDS immediate with the bitmask already decoded.
    LogicImm {
        rd: u8,
        rn: u8,
        imm: u64,
        opc: u8,
        is64: bool,
    },
    /// ADR/ADRP with the result precomputed (pc-relative, and the
    /// block's pc is fixed, so this is a constant).
    Adr { rd: u8, value: u64 },
    /// MADD/MSUB (MUL is MADD with ra=xzr).
    Madd {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
        sub: bool,
        is64: bool,
    },
    /// UDIV/SDIV.
    Div {
        rd: u8,
        rn: u8,
        rm: u8,
        signed: bool,
        is64: bool,
    },
    /// Variable shifts LSLV/LSRV/ASRV/RORV. kind 0..3 as above + ror.
    ShiftVar {
        rd: u8,
        rn: u8,
        rm: u8,
        kind: u8,
        is64: bool,
    },
    /// CSEL family: op/o2 select plain/invert/+1 on the rm side.
    Csel {
        rd: u8,
        rn: u8,
        rm: u8,
        cond: u8,
        op: bool,
        o2: bool,
        is64: bool,
    },
    /// LDR/STR single, sizes 1/2/4/8: unsigned-immediate,
    /// unscaled/pre/post imm9, and register-offset forms.
    /// mode: 0=immediate offset, 1=post-index, 3=pre-index,
    /// 2=register offset (rm extended by opt, optionally scaled
    /// by size). `sign` = sign-extend load; `dst64` = write the
    /// full x register.
    Load {
        rt: u8,
        rn: u8,
        offset: i64,
        rm: u8,
        opt: u8,
        scaled: bool,
        mode: u8,
        size: u8,
        sign: bool,
        dst64: bool,
    },
    Store {
        rt: u8,
        rn: u8,
        offset: i64,
        rm: u8,
        opt: u8,
        scaled: bool,
        mode: u8,
        size: u8,
    },
    /// LDR (literal) W/X, target resolved at translation time.
    LoadLit { rt: u8, addr: u64, is64: bool },
    /// LDP/STP 32/64-bit (+ LDPSW when size=4 and sign).
    /// mode: 1=post 2=signed-offset 3=pre.
    Pair {
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        mode: u8,
        load: bool,
        size: u8,
        sign: bool,
    },
    /// EXTR (ROR immediate is the rn==rm alias): the hot fallback
    /// in md5/sha256 scalar cores.
    Extr {
        rd: u8,
        rn: u8,
        rm: u8,
        lsb: u8,
        is64: bool,
    },
    /// Data-processing 1-source: op 0=RBIT 1=REV16 2=REV32/REV
    /// 3=REV (64-bit) 4=CLZ 5=CLS, as encoded in bits15-10.
    OneSrc { rd: u8, rn: u8, op: u8, is64: bool },
    /// SBFM/BFM/UBFM (opc 0/1/2): shifts, extracts, inserts.
    Bitfield {
        rd: u8,
        rn: u8,
        immr: u8,
        imms: u8,
        opc: u8,
        is64: bool,
    },
    /// Unconditional direct branch; `link` writes x30.
    Branch { target: u64, link: bool },
    BranchCond { target: u64, cond: u8 },
    Cbz {
        rt: u8,
        target: u64,
        nonzero: bool,
        is64: bool,
    },
    Tbz {
        rt: u8,
        bit: u8,
        target: u64,
        nonzero: bool,
    },
    /// BR/BLR/RET (register-indirect).
    BranchReg { rn: u8, link: bool },
    /// SMADDL/UMADDL/SMSUBL/UMSUBL (op 1/5) and SMULH/UMULH
    /// (op 2/6), op as encoded in bits23-21.
    MaddLong {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
        op: u8,
        sub: bool,
    },
    /// CCMP/CCMN register and immediate.
    Ccmp {
        rn: u8,
        rm: u8,
        cond: u8,
        nzcv: u8,
        is64: bool,
        sub: bool,
        imm: bool,
    },
    /// ADD/SUB extended register.
    AddExt {
        rd: u8,
        rn: u8,
        rm: u8,
        option: u8,
        imm3: u8,
        sub: bool,
        flags: bool,
        is64: bool,
    },
    Svc(u16),
    Brk(u16),
    // ---- SIMD/FP batch (coverage widening 2) ----
    // These operate on `Dbt::vregs`, not `State` (see the field
    // docs): they only execute when `Dbt::simd_enabled` is set by
    // an integration that copies guest v registers in/out around
    // each dispatch segment. Otherwise translation emits Fallback
    // for them, preserving the pre-batch behaviour exactly.
    /// SIMD LDR/STR single B/H/S/D/Q: unsigned-imm, imm9
    /// unscaled/pre/post, register offset. `size` is bytes
    /// (1/2/4/8/16); addressing fields as in `Load`.
    VLoad {
        rt: u8,
        rn: u8,
        offset: i64,
        rm: u8,
        opt: u8,
        scaled: bool,
        mode: u8,
        size: u8,
    },
    VStore {
        rt: u8,
        rn: u8,
        offset: i64,
        rm: u8,
        opt: u8,
        scaled: bool,
        mode: u8,
        size: u8,
    },
    /// SIMD LDP/STP S/D/Q. mode: 1=post 2=signed-offset 3=pre.
    VPair {
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        mode: u8,
        load: bool,
        size: u8,
    },
    /// LD1/ST1 single- and multi-structure (LD2/3/4 deinterleave,
    /// ST2/3/4 interleave). `esize` is element bits; the single
    /// 1-register form uses esize = register bits (one lane).
    VStruct {
        rt: u8,
        rn: u8,
        rm: u8,
        structs: u8,
        regs: u8,
        q: bool,
        load: bool,
        post: bool,
        esize: u8,
    },
    /// LD1R/LD2R/LD3R/LD4R replicate. `esize` is element bytes.
    VStructRep {
        rt: u8,
        rn: u8,
        rm: u8,
        regs: u8,
        q: bool,
        post: bool,
        esize: u8,
    },
    /// Scalar FP two-source: op 0..5 = add/sub/mul/div/max/min.
    FpBin { rd: u8, rn: u8, rm: u8, op: u8, dbl: bool },
    /// FCMP/FCMPE (conditional=false) and FCCMP/FCCMPE
    /// (conditional=true: NZCV from compare if cond holds, else
    /// the `nzcv` immediate). `vs_zero` compares against #0.0.
    FpCmp {
        rn: u8,
        rm: u8,
        dbl: bool,
        vs_zero: bool,
        conditional: bool,
        cond: u8,
        nzcv: u8,
    },
    /// FABS/FNEG/FSQRT: kind 0/1/2.
    FpOne { rd: u8, rn: u8, kind: u8, dbl: bool },
    /// FCVT between single and double.
    FpCvt { rd: u8, rn: u8, to_dbl: bool },
    /// FMOV immediate, bits precomputed at translation time.
    FpImm { rd: u8, bits: u64 },
    /// FMOV register (s/d): copies the low 32/64 bits, zeroing
    /// the rest of the destination, as the interpreter does.
    FpMovReg { rd: u8, rn: u8, dbl: bool },
    /// FCSEL.
    FpSel {
        rd: u8,
        rn: u8,
        rm: u8,
        cond: u8,
        dbl: bool,
    },
    /// FMADD/FMSUB/FNMADD/FNMSUB.
    FpFma {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
        dbl: bool,
        neg: bool,
        sub: bool,
    },
    /// FRINT*: mode 0=ties-even 1=ceil 2=floor 3=trunc 4=away.
    FpRint { rd: u8, rn: u8, mode: u8, dbl: bool },
    /// SCVTF/UCVTF general -> FP scalar.
    CvtToFp {
        rd: u8,
        rn: u8,
        sf: bool,
        dbl: bool,
        unsigned: bool,
    },
    /// FCVTZS/FCVTZU and rounding variants FP scalar -> general.
    /// mode as in FpRint.
    CvtToInt {
        rd: u8,
        rn: u8,
        sf: bool,
        dbl: bool,
        unsigned: bool,
        mode: u8,
    },
    /// FMOV general <-> FP: to_vec selects direction; dbl picks
    /// the 64-bit (x/d) over the 32-bit (w/s) form.
    FmovGen {
        rd: u8,
        rn: u8,
        to_vec: bool,
        dbl: bool,
    },
    /// AdvSIMD three-same integer. kind: 0=add 1=sub 2=mul
    /// 3=mla 4=mls 5=and 6=bic 7=orr 8=orn 9=eor 10=bsl 11=bit
    /// 12=bif 13=cmeq 14=cmgt 15=cmge 16=cmhi 17=cmhs 18=cmtst
    /// 19=smax 20=umax 21=smin 22=umin. `size` is the encoded
    /// element-size field (bitwise kinds ignore it); `scalar`
    /// is the one-lane D form of add/sub and compares.
    VecThree {
        rd: u8,
        rn: u8,
        rm: u8,
        kind: u8,
        q: bool,
        size: u8,
        scalar: bool,
    },
    /// AdvSIMD compare against zero: kind 0=cmgt 1=cmge 2=cmeq
    /// 3=cmle 4=cmlt.
    VecCmpZero {
        rd: u8,
        rn: u8,
        kind: u8,
        q: bool,
        size: u8,
        scalar: bool,
    },
    /// AdvSIMD shift by immediate (SSHR/USHR/SSRA/USRA/SRSHR/
    /// URSHR/SRSRA/URSRA/SRI/SHL/SLI). `opcode` is bits15-11 as
    /// encoded; `esize`/`shift` are resolved at translation.
    VecShiftImm {
        rd: u8,
        rn: u8,
        opcode: u8,
        unsigned: bool,
        scalar: bool,
        q: bool,
        esize: u8,
        shift: u8,
    },
    /// AdvSIMD modified immediate MOVI/MVN/ORR/BIC with the
    /// immediate pre-expanded. rmw: 0=plain 1=orr-dest 2=bic-dest
    /// 3=not-imm (MVN).
    VecImm { rd: u8, imm: u128, q: bool, rmw: u8 },
    /// UMOV/SMOV lane -> general.
    VecMovLane {
        rd: u8,
        rn: u8,
        imm5: u8,
        sign: bool,
    },
    /// INS general -> lane.
    VecInsGen { rd: u8, rn: u8, imm5: u8 },
    /// INS element -> element.
    VecInsElem {
        rd: u8,
        rn: u8,
        imm5: u8,
        imm4: u8,
    },
    /// DUP general -> vector.
    VecDupGen { rd: u8, rn: u8, q: bool, imm5: u8 },
    /// DUP element -> vector.
    VecDupElem { rd: u8, rn: u8, q: bool, imm5: u8 },
    /// LDAR (excl=false) / LDXR+LDAXR (excl=true), sizes 1/2/4/8.
    /// Exclusive loads arm the monitor in `Dbt::monitor`.
    AtomicLoad { rt: u8, rn: u8, size: u8, excl: bool },
    /// STLR (excl=false, rs unused) / STXR+STLXR (excl=true:
    /// status in rs, 0 = stored, 1 = monitor lost).
    AtomicStore { rs: u8, rt: u8, rn: u8, size: u8, excl: bool },
    /// LDXP/LDAXP: pair of 4- or 8-byte halves, arms monitor.
    AtomicPairLoad { rt: u8, rt2: u8, rn: u8, size: u8 },
    /// STXP/STLXP: status in rs as in AtomicStore.
    AtomicPairStore { rs: u8, rt: u8, rt2: u8, rn: u8, size: u8 },
    /// LSE CAS/CASA/CASL/CASAL, sizes 1/2/4/8. rs is both the
    /// expected-value source and the old-value destination.
    Cas { rs: u8, rt: u8, rn: u8, size: u8 },
    /// LSE CASP family: rs/rt name even register pairs, size is
    /// the half size (4 or 8).
    CasPair { rs: u8, rt: u8, rn: u8, size: u8 },
    /// LSE atomic RMW: opc 0=LDADD 1=LDCLR 2=LDEOR 3=LDSET
    /// 4=LDSMAX 5=LDSMIN 6=LDUMAX 7=LDUMIN 8=SWP (acquire/
    /// release variants and ST* aliases with rt=31 included).
    AtomicRmw { rs: u8, rt: u8, rn: u8, size: u8, opc: u8 },
    /// CLREX: clear the exclusive monitor.
    Clrex,
    /// Not translated: exit to the interpreter for one step.
    Fallback(u32),
}

impl Op {
    /// SIMD/FP ops need the v register file (`Dbt::vregs`); the
    /// translator only emits them when integration has opted in
    /// via `Dbt::simd_enabled`.
    fn is_simd(&self) -> bool {
        matches!(
            self,
            Op::VLoad { .. }
                | Op::VStore { .. }
                | Op::VPair { .. }
                | Op::VStruct { .. }
                | Op::VStructRep { .. }
                | Op::FpBin { .. }
                | Op::FpCmp { .. }
                | Op::FpOne { .. }
                | Op::FpCvt { .. }
                | Op::FpImm { .. }
                | Op::FpMovReg { .. }
                | Op::FpSel { .. }
                | Op::FpFma { .. }
                | Op::FpRint { .. }
                | Op::CvtToFp { .. }
                | Op::CvtToInt { .. }
                | Op::FmovGen { .. }
                | Op::VecThree { .. }
                | Op::VecCmpZero { .. }
                | Op::VecShiftImm { .. }
                | Op::VecImm { .. }
                | Op::VecMovLane { .. }
                | Op::VecInsGen { .. }
                | Op::VecInsElem { .. }
                | Op::VecDupGen { .. }
                | Op::VecDupElem { .. }
        )
    }
}

impl Op {
    fn is_block_end(&self) -> bool {
        matches!(
            self,
            Op::Branch { .. }
                | Op::BranchCond { .. }
                | Op::Cbz { .. }
                | Op::Tbz { .. }
                | Op::BranchReg { .. }
                | Op::Svc(_)
                | Op::Brk(_)
                | Op::Fallback(_)
        )
    }
}

/// A translated basic block: straight-line ops ending in exactly
/// one control-flow/exit op (or falling through at `end_pc` when
/// the instruction cap or page boundary cut it).
#[derive(Debug)]
pub struct Block {
    pub start_pc: u64,
    pub ops: Vec<Op>,
    /// Guest PC just past the last instruction in the block.
    pub end_pc: u64,
    /// Source words, kept for self-modifying-code validation and
    /// for cache invalidation accounting.
    pub words: Vec<u32>,
}

impl Block {
    pub fn insn_count(&self) -> usize {
        self.ops.len()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub blocks_translated: u64,
    pub insns_translated: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub insns_executed: u64,
    pub fallbacks: u64,
    pub invalidations: u64,
    /// Blocks adopted from the shared pool after word validation
    /// instead of being re-translated (see SHARED_CACHE).
    pub adoptions: u64,
    /// Wall time in translate() / shared-pool adoption, only
    /// accumulated under AIXODIA_PROFILE.
    pub translate_ns: u64,
    pub adopt_ns: u64,
}

/// Exclusive monitor state for LDXR/STXR (and pair forms).
///
/// The scheduler is cooperative on one host thread, but a guest
/// thread can still lose the monitor between LDXR and STXR: its
/// slice can expire, it can block in a syscall, or a signal can
/// run a handler, and another guest thread (or process sharing
/// the mapping) stores to the monitored address meanwhile. The
/// interpreter ignores this and always reports STXR success,
/// which loses updates in exactly that window.
///
/// Instead of hooking every store path (translated, interpreted,
/// native tier, syscall writes into guest buffers, other
/// processes), the monitor snapshots the value LDXR read and
/// STXR re-reads and compares: success requires the monitored
/// bytes to be unchanged, whoever may have written them. A
/// store that restores the original value (ABA) still succeeds
/// where hardware would fail the STXR; that is CAS semantics,
/// which is what LDXR/STXR loops are written to tolerate, and
/// it can never lose an update. Spurious failure is always
/// architectural, so one slot shared by every CLONE_VM thread
/// using this `Dbt` is legal: a second thread's LDXR evicting
/// the first thread's monitor only makes its STXR retry.
#[derive(Debug, Clone, Copy)]
struct Monitor {
    addr: u64,
    /// Total monitored bytes: 1/2/4/8 single, 8/16 pair.
    size: u8,
    lo: u64,
    hi: u64,
}

/// Block cache + translator + dispatch executor.
pub struct Dbt {
    cache: FastMap<u64, Rc<Block>>,
    /// 4 KiB pages holding at least one cached block. Lets
    /// `invalidate_range` early-out in O(pages) instead of scanning
    /// the whole cache on every guest store to an executable page
    /// (a guest JIT writing fresh code stores constantly to pages
    /// with nothing cached yet).
    block_pages: FastSet<u64>,
    /// Direct-mapped front cache: loop blocks are re-entered every
    /// iteration, and a HashMap lookup per iteration ate most of
    /// the translation win in the first benchmark (1.08x). Slot
    /// index is (pc >> 2) & mask; tag is the block's start_pc.
    slots: Vec<Option<Rc<Block>>>,
    /// Cap on instructions per block; bounds translation latency
    /// and keeps invalidation granular.
    pub max_block_insns: usize,
    /// When true, source words are re-fetched and compared on every
    /// cache entry (SMC-safe without write tracking, at fetch cost).
    /// Integration should prefer `invalidate_range` on guest writes
    /// and leave this off; it exists for correctness testing and
    /// for mappings the runtime cannot track writes to.
    pub validate_on_entry: bool,
    /// PC that must exit dispatch instead of being translated
    /// (runtime sigreturn magic). Checked on every block entry.
    pub stop_pc: Option<u64>,
    pub stats: Stats,
    /// Guest SIMD/FP register file (v0..v31) for translated
    /// SIMD/FP ops. It lives here rather than in [`State`] so the
    /// existing integration (which copies only the integer half
    /// of `Cpu` in/out per dispatch segment) keeps compiling and
    /// behaving identically: with `simd_enabled` false the
    /// translator emits Fallback for every SIMD/FP instruction,
    /// exactly as before this batch.
    ///
    /// Integration hook to enable SIMD translation (runtime.rs,
    /// in `step_dbt`, around the `run_counted` call):
    /// `dbt.vregs = self.cpu.v; dbt.simd_enabled = true;` before,
    /// and `self.cpu.v = dbt.vregs;` after. Copying both ways per
    /// segment keeps the shared-cache/thread case correct:
    /// fallback interpreter steps and signal-frame restores
    /// mutate `cpu.v` between segments and are picked up on the
    /// next copy-in, and segments run sequentially on one host
    /// thread so the shared storage is never live for two guest
    /// threads at once.
    pub vregs: [u128; 32],
    /// Opt-in for SIMD/FP translation; see `vregs`.
    pub simd_enabled: bool,
    /// Fallback histogram keyed by instruction word with the
    /// rd/rn/rm fields masked out, for coverage profiling
    /// (which encodings still exit to the interpreter, and how
    /// often). Fallbacks already exit dispatch, so counting them
    /// here costs nothing measurable.
    pub fallback_hist: FastMap<u32, u64>,
    /// Exclusive monitor armed by the last LDXR/LDAXP executed
    /// through this translator; see [`Monitor`].
    monitor: Option<Monitor>,
}

impl Default for Dbt {
    fn default() -> Self {
        Self::new()
    }
}

fn sext(v: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((v << shift) as i64) >> shift
}

/// Decode an A64 logical-immediate bitmask (the standard
/// element-size/rotation construction). Returns None for the
/// reserved encodings.
fn decode_bitmask(n: u32, imms: u32, immr: u32, is64: bool) -> Option<u64> {
    let len = if n == 1 {
        6
    } else {
        // Highest set bit position among ~imms<5:0>, must be >= 1.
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
        return None; // reserved: all-ones element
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
        // Rotate within the element, not the whole register.
        let mask = (1u64 << esize) - 1;
        ((elem >> r) | (elem << (esize - r))) & mask
    };
    // Replicate the element across the register width.
    let mut out = 0u64;
    let mut shift = 0;
    while shift < 64 {
        out |= rotated << shift;
        shift += esize;
    }
    Some(if is64 { out } else { out & 0xFFFF_FFFF })
}

/// Decode one instruction at `pc`. Uncovered encodings become
/// `Op::Fallback` — never a wrong translation.
fn decode(insn: u32, pc: u64) -> Op {
    let rd = (insn & 31) as u8;
    let rn = ((insn >> 5) & 31) as u8;
    let rm = ((insn >> 16) & 31) as u8;
    let is64 = (insn >> 31) != 0;

    // CLREX (any CRm): clears the exclusive monitor. Must be
    // claimed before the barrier mask below, which also matches
    // it; the interpreter treats it as a no-op because it has no
    // monitor, but translated STXR consults `Dbt::monitor`.
    if (insn & 0xFFFF_F0FF) == 0xD503_305F {
        return Op::Clrex;
    }
    // NOP and the whole HINT space (YIELD/WFE/SEV/...), barriers
    // (DMB/DSB/ISB): interpreter treats all as no-ops.
    // Hints were the top remaining fallback class in md5/sha256
    // (~33k per 4 MiB run, mostly in libc lock/condvar paths).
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
    // B / BL
    if (insn & 0x7C00_0000) == 0x1400_0000 {
        let off = sext(u64::from(insn & 0x03FF_FFFF), 26) << 2;
        return Op::Branch {
            target: pc.wrapping_add(off as u64),
            link: is64,
        };
    }
    // BR / BLR / RET
    if (insn & 0xFE1F_FC1F) == 0xD61F_0000
        || (insn & 0xFE1F_FC1F) == 0xD63F_0000
        || (insn & 0xFFFF_FC1F) == 0xD65F_0000
    {
        return Op::BranchReg {
            rn,
            link: (insn >> 21) & 3 == 1,
        };
    }
    // B.cond
    if (insn & 0xFF00_0010) == 0x5400_0000 {
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::BranchCond {
            target: pc.wrapping_add(off as u64),
            cond: (insn & 0xF) as u8,
        };
    }
    // CBZ / CBNZ
    if (insn & 0x7E00_0000) == 0x3400_0000 {
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::Cbz {
            rt: rd,
            target: pc.wrapping_add(off as u64),
            nonzero: (insn >> 24) & 1 != 0,
            is64,
        };
    }
    // TBZ / TBNZ
    if (insn & 0x7E00_0000) == 0x3600_0000 {
        let off = sext(u64::from((insn >> 5) & 0x3FFF), 14) << 2;
        return Op::Tbz {
            rt: rd,
            bit: ((((insn >> 31) & 1) << 5) | ((insn >> 19) & 31)) as u8,
            target: pc.wrapping_add(off as u64),
            nonzero: (insn >> 24) & 1 != 0,
        };
    }
    // ADR / ADRP
    if (insn & 0x1F00_0000) == 0x1000_0000 {
        let imm = sext(
            (u64::from((insn >> 5) & 0x7FFFF) << 2) | u64::from((insn >> 29) & 3),
            21,
        );
        let value = if is64 {
            (pc & !0xFFF).wrapping_add((imm << 12) as u64)
        } else {
            pc.wrapping_add(imm as u64)
        };
        return Op::Adr { rd, value };
    }
    // MOVN / MOVZ / MOVK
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
    // ADD / SUB immediate
    if (insn & 0x1F00_0000) == 0x1100_0000 {
        let imm12 = u64::from((insn >> 10) & 0xFFF);
        return Op::AddImm {
            rd,
            rn,
            imm: if (insn >> 22) & 1 != 0 {
                imm12 << 12
            } else {
                imm12
            },
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    // Logical immediate
    if (insn & 0x1F80_0000) == 0x1200_0000 {
        let n = (insn >> 22) & 1;
        let immr = (insn >> 16) & 63;
        let imms = (insn >> 10) & 63;
        return match decode_bitmask(n, imms, immr, is64) {
            Some(imm) => Op::LogicImm {
                rd,
                rn,
                imm,
                opc: ((insn >> 29) & 3) as u8,
                is64,
            },
            None => Op::Fallback(insn),
        };
    }
    // ADD / SUB shifted register (shift type 3 is reserved here)
    if (insn & 0x1F20_0000) == 0x0B00_0000 && (insn >> 22) & 3 != 3 {
        return Op::AddReg {
            rd,
            rn,
            rm,
            shift: ((insn >> 22) & 3) as u8,
            amount: ((insn >> 10) & 63) as u8,
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    // Logical shifted register
    if (insn & 0x1F00_0000) == 0x0A00_0000 {
        return Op::LogicReg {
            rd,
            rn,
            rm,
            shift: ((insn >> 22) & 3) as u8,
            amount: ((insn >> 10) & 63) as u8,
            opc: ((insn >> 29) & 3) as u8,
            invert: (insn >> 21) & 1 != 0,
            is64,
        };
    }
    // MADD / MSUB only: bits 21-23 distinguish SMADDL/UMADDL/
    // SMULH/UMULH (0x9B2/9BA/9B4/9BC...), which must fall back --
    // a looser mask translated UMULL as a 64-bit MADD and ld.so
    // computed a 91 TB mmap from the un-truncated product.
    if (insn & 0x7FE0_0000) == 0x1B00_0000 {
        return Op::Madd {
            rd,
            rn,
            rm,
            ra: ((insn >> 10) & 31) as u8,
            sub: (insn >> 15) & 1 != 0,
            is64,
        };
    }
    // UDIV / SDIV and variable shifts (data-processing, 2 source)
    if (insn & 0x5FE0_0000) == 0x1AC0_0000 {
        let opcode = (insn >> 10) & 63;
        return match opcode {
            2 | 3 => Op::Div {
                rd,
                rn,
                rm,
                signed: opcode == 3,
                is64,
            },
            8..=11 => Op::ShiftVar {
                rd,
                rn,
                rm,
                kind: (opcode - 8) as u8,
                is64,
            },
            _ => Op::Fallback(insn),
        };
    }
    // CSEL / CSINC / CSINV / CSNEG
    if (insn & 0x1FE0_0800) == 0x1A80_0000 {
        return Op::Csel {
            rd,
            rn,
            rm,
            cond: ((insn >> 12) & 0xF) as u8,
            op: (insn >> 30) & 1 != 0,
            o2: (insn >> 10) & 1 != 0,
            is64,
        };
    }
    // LDP / STP 64-bit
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
    // LDP/STP 32-bit and LDPSW.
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
    // EXTR.
    if (insn & 0x7FA0_0000) == 0x1380_0000 {
        return Op::Extr {
            rd,
            rn,
            rm,
            lsb: ((insn >> 10) & 63) as u8,
            is64,
        };
    }
    // RBIT/REV16/REV32/REV/CLZ/CLS.
    if (insn & 0x5FFF_E000) == 0x5AC0_0000 {
        let op = ((insn >> 10) & 0x3F) as u8;
        if op <= 5 && (op != 3 || is64) {
            return Op::OneSrc { rd, rn, op, is64 };
        }
        return Op::Fallback(insn);
    }
    // SBFM/BFM/UBFM. opc 3 is unallocated.
    if (insn & 0x1F80_0000) == 0x1300_0000 && (insn >> 29) & 3 != 3 {
        return Op::Bitfield {
            rd,
            rn,
            immr: ((insn >> 16) & 63) as u8,
            imms: ((insn >> 10) & 63) as u8,
            opc: ((insn >> 29) & 3) as u8,
            is64,
        };
    }
    // LDR literal (W/X); opc 2/3 here are LDRSW / PRFM: fall back.
    if (insn & 0x3F00_0000) == 0x1800_0000 {
        let opc = (insn >> 30) & 3;
        if opc > 1 {
            return Op::Fallback(insn);
        }
        let off = sext(u64::from((insn >> 5) & 0x7FFFF), 19) << 2;
        return Op::LoadLit {
            rt: rd,
            addr: pc.wrapping_add(off as u64),
            is64: opc == 1,
        };
    }
    // Atomics/exclusives. These were the top remaining fallback
    // class in Go (~1% of instructions: LDAR/STLR/LDXR/STXR in
    // the runtime's lock/atomic paths). Masks are exact; the
    // interpreter claims the pair forms and CASP before its
    // broad acquire/release mask, so both engines agree.
    // Acquire/release ordering
    // bits are not distinguished: one cooperative host thread
    // has no reordering to fence. Natural alignment is likewise
    // unchecked, matching the interpreter.
    {
        let size = 1u8 << ((insn >> 30) & 3);
        // LDAR/STLR: size 001000 1 L 1 11111 1 11111 Rn Rt
        if (insn & 0x3FFF_FC00) == 0x08DF_FC00 {
            return Op::AtomicLoad { rt: rd, rn, size, excl: false };
        }
        if (insn & 0x3FFF_FC00) == 0x089F_FC00 {
            return Op::AtomicStore { rs: 31, rt: rd, rn, size, excl: false };
        }
        // LDXR/LDAXR: size 001000 0 1 0 11111 o0 11111 Rn Rt
        if (insn & 0x3FFF_7C00) == 0x085F_7C00 {
            return Op::AtomicLoad { rt: rd, rn, size, excl: true };
        }
        // STXR/STLXR: size 001000 0 0 0 Rs o0 11111 Rn Rt
        if (insn & 0x3FE0_7C00) == 0x0800_7C00 {
            return Op::AtomicStore { rs: rm, rt: rd, rn, size, excl: true };
        }
        // LDXP/LDAXP: sf 0 001000 0 1 1 11111 o0 Rt2 Rn Rt
        if (insn & 0x3FFF_0000) == 0x087F_0000 {
            return Op::AtomicPairLoad {
                rt: rd,
                rt2: ((insn >> 10) & 31) as u8,
                rn,
                size: if is64 { 8 } else { 4 },
            };
        }
        // CASP must be claimed before STXP: CASP W encoding is
        // exactly STXP with Rt2=11111, which is how the encoding
        // space allocates it.
        // CASP family: sz 001000 0 A 1 Rs R 11111 Rn Rt, sz in
        // bit30 (0 = W pair, 1 = X pair), bit31 clear.
        if (insn & 0xBFA0_7C00) == 0x0820_7C00 {
            return Op::CasPair {
                rs: rm,
                rt: rd,
                rn,
                size: if (insn >> 30) & 1 != 0 { 8 } else { 4 },
            };
        }
        // STXP/STLXP: sf 0 001000 0 0 1 Rs o0 Rt2 Rn Rt
        if (insn & 0x3FE0_0000) == 0x0820_0000 {
            return Op::AtomicPairStore {
                rs: rm,
                rt: rd,
                rt2: ((insn >> 10) & 31) as u8,
                rn,
                size: if is64 { 8 } else { 4 },
            };
        }
        // CAS family: size 001000 1 A 1 Rs R 11111 Rn Rt
        if (insn & 0x3FA0_7C00) == 0x08A0_7C00 {
            return Op::Cas { rs: rm, rt: rd, rn, size };
        }
        // LSE RMW: size 111000 A R 1 Rs opc 00 Rn Rt, opc <= 8
        // (higher opc values are unallocated; the interpreter
        // writes the old value back for them, so fall back to
        // keep that behaviour rather than inventing one).
        if (insn & 0x3F20_0C00) == 0x3820_0000 {
            let opc = ((insn >> 12) & 0xF) as u8;
            if opc <= 8 {
                return Op::AtomicRmw { rs: rm, rt: rd, rn, size, opc };
            }
            return Op::Fallback(insn);
        }
    }
    // LDR / STR single (B/H/W/X): unsigned immediate, unscaled /
    // pre / post imm9, register offset. Integer forms only
    // (bit 26 clear); SIMD variants fall back.
    if (insn & 0x3F00_0000) == 0x3900_0000
        || (insn & 0x3F20_0000) == 0x3800_0000
        || (insn & 0x3F20_0C00) == 0x3820_0800
    {
        let size_bits = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let size = 1u8 << size_bits;
        let (offset, rm, opt, scaled, mode) = if (insn & 0x3F00_0000) == 0x3900_0000 {
            (
                (u64::from((insn >> 10) & 0xFFF) << size_bits) as i64,
                0,
                0,
                false,
                0,
            )
        } else if (insn & 0x3F20_0C00) == 0x3820_0800 {
            let opt = ((insn >> 13) & 7) as u8;
            // Extend options the interpreter implements: UXTW,
            // LSL/UXTX, SXTW. Others fall back to it unchanged.
            if !matches!(opt, 2 | 3 | 6) {
                return Op::Fallback(insn);
            }
            (
                0,
                ((insn >> 16) & 31) as u8,
                opt,
                (insn >> 12) & 1 != 0,
                2,
            )
        } else {
            let mode = ((insn >> 10) & 3) as u8;
            if mode == 2 {
                return Op::Fallback(insn);
            }
            (sext(u64::from((insn >> 12) & 0x1FF), 9), 0, 0, false, mode)
        };
        if opc == 0 {
            return Op::Store {
                rt: rd,
                rn,
                offset,
                rm,
                opt,
                scaled,
                mode,
                size,
            };
        }
        if size_bits == 3 && opc >= 2 {
            // PRFM (unsigned form) / unallocated: interpreter
            // treats the unsigned form as a hint; keep parity by
            // only nop-ing that form.
            return if mode == 0 && (insn & 0x3F00_0000) == 0x3900_0000 {
                Op::Nop
            } else {
                Op::Fallback(insn)
            };
        }
        let sign = opc >= 2;
        return Op::Load {
            rt: rd,
            rn,
            offset,
            rm,
            opt,
            scaled,
            mode,
            size,
            sign,
            dst64: if sign { opc == 2 } else { size_bits == 3 },
        };
    }
    // SMADDL/UMADDL/SMSUBL/UMSUBL/SMULH/UMULH (MADD op!=0).
    if (insn & 0xFF00_0000) == 0x9B00_0000 && (insn >> 21) & 7 != 0 {
        let op = ((insn >> 21) & 7) as u8;
        if matches!(op, 1 | 2 | 5 | 6) {
            return Op::MaddLong {
                rd,
                rn,
                rm,
                ra: ((insn >> 10) & 31) as u8,
                op,
                sub: (insn >> 15) & 1 != 0,
            };
        }
        return Op::Fallback(insn);
    }
    // CCMP/CCMN.
    if (insn & 0x1FE0_0410) == 0x1A40_0000 {
        return Op::Ccmp {
            rn,
            rm,
            cond: ((insn >> 12) & 0xF) as u8,
            nzcv: (insn & 0xF) as u8,
            is64,
            sub: (insn >> 30) & 1 != 0,
            imm: (insn >> 11) & 1 != 0,
        };
    }
    // ADD/SUB extended register.
    if (insn & 0x1F20_0000) == 0x0B20_0000 {
        return Op::AddExt {
            rd,
            rn,
            rm,
            option: ((insn >> 13) & 7) as u8,
            imm3: ((insn >> 10) & 7) as u8,
            sub: (insn >> 30) & 1 != 0,
            flags: (insn >> 29) & 1 != 0,
            is64,
        };
    }
    decode_simd(insn).unwrap_or(Op::Fallback(insn))
}

/// Decode SIMD/FP instructions (coverage widening batch 2).
/// Semantics mirror the interpreter (`cpu_ext.rs`) exactly,
/// including its quirks (e.g. scalar FP arithmetic computed via
/// f64, FMOV register zeroing the upper bits), because the
/// differential fuzz compares against it. Encodings the
/// interpreter does not implement return None (fallback), with
/// one deliberate exception: AdvSIMD three-same SMAX/UMAX/
/// SMIN/UMIN, which the interpreter lacks entirely -- gzip dies
/// with SIGILL on UMAX v30.8h (0x6e7f67de) in both modes today.
/// Translating them here fixes gzip once SIMD is wired, but the
/// interpreter still needs the same four forms for DBT-off
/// parity (cpu_ext.rs, outside this module's ownership).
fn decode_simd(insn: u32) -> Option<Op> {
    let rd = (insn & 31) as u8;
    let rn = ((insn >> 5) & 31) as u8;
    let rm = ((insn >> 16) & 31) as u8;
    let q = (insn >> 30) & 1 != 0;

    // SIMD LDR/STR single B/H/S/D/Q: unsigned immediate (0x3D),
    // imm9 unscaled/pre/post and register offset (0x3C, bit26
    // set distinguishes from the integer forms). opc>=2 is the
    // 128-bit Q form (opc 2=store, 3=load); opc 0/1 use the
    // size field for B/H/S/D.
    if (insn & 0x3F00_0000) == 0x3D00_0000
        || (insn & 0x3F20_0000) == 0x3C00_0000
        || (insn & 0x3F20_0C00) == 0x3C20_0800
    {
        let size_bits = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let size: u8 = if opc >= 2 { 16 } else { 1 << size_bits };
        let load = opc == 1 || opc == 3;
        let (offset, rm, opt, scaled, mode) = if (insn & 0x3F00_0000) == 0x3D00_0000 {
            let shift = if opc >= 2 { 4 } else { size_bits };
            (
                (u64::from((insn >> 10) & 0xFFF) << shift) as i64,
                0,
                0,
                false,
                0,
            )
        } else if (insn & 0x3F20_0C00) == 0x3C20_0800 {
            let opt = ((insn >> 13) & 7) as u8;
            if !matches!(opt, 2 | 3 | 6) {
                return None;
            }
            // The interpreter shifts the index by 4 for Q, else
            // by size_bits; `scaled`+size reproduces that via
            // load_store_addr's log2(size) shift (size=16 -> 4).
            (0, rm, opt, (insn >> 12) & 1 != 0, 2)
        } else {
            let mode = ((insn >> 10) & 3) as u8;
            if mode == 2 {
                return None;
            }
            (sext(u64::from((insn >> 12) & 0x1FF), 9), 0, 0, false, mode)
        };
        return Some(if load {
            Op::VLoad {
                rt: rd,
                rn,
                offset,
                rm,
                opt,
                scaled,
                mode,
                size,
            }
        } else {
            Op::VStore {
                rt: rd,
                rn,
                offset,
                rm,
                opt,
                scaled,
                mode,
                size,
            }
        });
    }
    // SIMD LDP/STP S/D (opc 0/1) and Q (0xAC/0xAD/0xAE/0xAF top
    // byte: opc=2). Mode 0 is not a pair form the interpreter
    // handles consistently; fall back.
    if (insn & 0x3E00_0000) == 0x2C00_0000 || (insn & 0xFE00_0000) == 0xAC00_0000 {
        let mode = ((insn >> 23) & 3) as u8;
        if mode == 0 {
            return None;
        }
        let (size, scale) = if (insn & 0xFE00_0000) == 0xAC00_0000 {
            (16u8, 4)
        } else if (insn >> 30) & 3 == 1 {
            (8, 3)
        } else if (insn >> 30) & 3 == 0 {
            (4, 2)
        } else {
            return None;
        };
        return Some(Op::VPair {
            rt: rd,
            rt2: ((insn >> 10) & 31) as u8,
            rn,
            offset: sext(u64::from((insn >> 15) & 0x7F), 7) << scale,
            mode,
            load: (insn >> 22) & 1 != 0,
            size,
        });
    }
    // LD1/ST1 single register, incl. post-index.
    if (insn & 0xBFC0_F000) == 0x0CC0_7000
        || (insn & 0xBFBF_F000) == 0x0C40_7000
        || (insn & 0xBFBF_F000) == 0x0C00_7000
    {
        return Some(Op::VStruct {
            rt: rd,
            rn,
            rm,
            structs: 1,
            regs: 1,
            q,
            load: (insn >> 22) & 1 != 0,
            post: (insn & 0xBFC0_F000) == 0x0CC0_7000,
            esize: if q { 128 } else { 64 },
        });
    }
    // LD1-4/ST1-4 multiple structures.
    if (insn & 0xBF00_0000) == 0x0C00_0000 {
        let (structs, regs): (u8, u8) = match (insn >> 12) & 0xF {
            0b1010 => (1, 2),
            0b0110 => (1, 3),
            0b0010 => (1, 4),
            0b1000 => (2, 2),
            0b0100 => (3, 3),
            0b0000 => (4, 4),
            _ => return None,
        };
        return Some(Op::VStruct {
            rt: rd,
            rn,
            rm,
            structs,
            regs,
            q,
            load: (insn >> 22) & 1 != 0,
            post: (insn >> 23) & 1 != 0,
            esize: 8 << ((insn >> 10) & 3) as u8,
        });
    }
    // LD1R/LD2R/LD3R/LD4R replicate.
    let rep_form = insn & 0xBF00_F000;
    if (rep_form == 0x0D00_C000 || rep_form == 0x0D00_E000) && (insn >> 22) & 1 != 0 {
        let base_regs: u8 = if (insn >> 13) & 1 != 0 { 3 } else { 1 };
        return Some(Op::VStructRep {
            rt: rd,
            rn,
            rm,
            regs: base_regs + u8::from((insn >> 21) & 1 != 0),
            q,
            post: (insn >> 23) & 1 != 0,
            esize: 1 << ((insn >> 10) & 3) as u8,
        });
    }
    // Scalar FP two-source arithmetic.
    let fop = insn & 0x7FA0_FC00;
    if let Some(op) = match fop {
        0x1E20_2800 => Some(0),
        0x1E20_3800 => Some(1),
        0x1E20_0800 => Some(2),
        0x1E20_1800 => Some(3),
        0x1E20_4800 => Some(4),
        0x1E20_5800 => Some(5),
        _ => None,
    } {
        return Some(Op::FpBin {
            rd,
            rn,
            rm,
            op,
            dbl: (insn >> 22) & 1 != 0,
        });
    }
    // FCMP/FCMPE.
    if insn & 0x7FA0_FC00 == 0x1E20_2000 {
        return Some(Op::FpCmp {
            rn,
            rm,
            dbl: (insn >> 22) & 1 != 0,
            vs_zero: (insn >> 3) & 1 != 0,
            conditional: false,
            cond: 0,
            nzcv: 0,
        });
    }
    // FCCMP/FCCMPE.
    if insn & 0xFFA0_0C00 == 0x1E20_0400 {
        return Some(Op::FpCmp {
            rn,
            rm,
            dbl: (insn >> 22) & 1 != 0,
            vs_zero: false,
            conditional: true,
            cond: ((insn >> 12) & 0xF) as u8,
            nzcv: (insn & 0xF) as u8,
        });
    }
    // FCSEL.
    if insn & 0xFFA0_0C00 == 0x1E20_0C00 {
        return Some(Op::FpSel {
            rd,
            rn,
            rm,
            cond: ((insn >> 12) & 0xF) as u8,
            dbl: (insn >> 22) & 1 != 0,
        });
    }
    // FMOV immediate (VFPExpandImm, precomputed).
    if insn & 0xFFA0_1FE0 == 0x1E20_1000 {
        let dbl = (insn >> 22) & 1 != 0;
        let imm8 = (insn >> 13) & 0xFF;
        let sign = u64::from((imm8 >> 7) & 1);
        let b = (imm8 >> 6) & 1;
        let cd = u64::from((imm8 >> 4) & 3);
        let frac = u64::from(imm8 & 0xF);
        let bits = if dbl {
            let exp = (u64::from(b ^ 1) << 10) | (if b != 0 { 0xFF << 2 } else { 0 }) | cd;
            (sign << 63) | (exp << 52) | (frac << 48)
        } else {
            let exp = (u64::from(b ^ 1) << 7) | (if b != 0 { 0x1F << 2 } else { 0 }) | cd;
            (sign << 31) | (exp << 23) | (frac << 19)
        };
        return Some(Op::FpImm { rd, bits });
    }
    // FMADD/FMSUB/FNMADD/FNMSUB.
    let fm = insn & 0x7F20_8000;
    if matches!(fm, 0x1F00_0000 | 0x1F00_8000 | 0x1F20_0000 | 0x1F20_8000) {
        return Some(Op::FpFma {
            rd,
            rn,
            rm,
            ra: ((insn >> 10) & 31) as u8,
            dbl: (insn >> 22) & 1 != 0,
            neg: (insn >> 21) & 1 != 0,
            sub: (insn >> 15) & 1 != 0,
        });
    }
    // FABS/FNEG/FSQRT and FCVT s<->d.
    match insn & 0x7FBF_FC00 {
        0x1E20_C000 | 0x1E21_4000 | 0x1E21_C000 => {
            return Some(Op::FpOne {
                rd,
                rn,
                kind: match insn & 0x7FBF_FC00 {
                    0x1E20_C000 => 0,
                    0x1E21_4000 => 1,
                    _ => 2,
                },
                dbl: (insn >> 22) & 1 != 0,
            });
        }
        0x1E22_C000 => return Some(Op::FpCvt { rd, rn, to_dbl: true }),
        0x1E22_4000 => return Some(Op::FpCvt { rd, rn, to_dbl: false }),
        _ => {}
    }
    // FRINT*.
    let frint = insn & 0xFFBF_FC00;
    if matches!(
        frint,
        0x1E24_4000 | 0x1E24_C000 | 0x1E25_4000 | 0x1E25_C000 | 0x1E26_4000 | 0x1E27_4000
            | 0x1E27_C000
    ) {
        return Some(Op::FpRint {
            rd,
            rn,
            mode: match frint {
                0x1E24_4000 => 0,
                0x1E24_C000 => 1,
                0x1E25_4000 => 2,
                0x1E25_C000 => 3,
                0x1E26_4000 => 4,
                _ => 0,
            },
            dbl: (insn >> 22) & 1 != 0,
        });
    }
    // SCVTF/UCVTF general -> FP, FCVTZ*/rounding FP -> general.
    let conv = insn & 0x7FBF_FC00;
    if conv == 0x1E22_0000 || conv == 0x1E23_0000 {
        return Some(Op::CvtToFp {
            rd,
            rn,
            sf: (insn >> 31) & 1 != 0,
            dbl: (insn >> 22) & 1 != 0,
            unsigned: conv == 0x1E23_0000,
        });
    }
    if matches!(
        conv,
        0x1E20_0000
            | 0x1E21_0000
            | 0x1E24_0000
            | 0x1E25_0000
            | 0x1E28_0000
            | 0x1E29_0000
            | 0x1E30_0000
            | 0x1E31_0000
            | 0x1E38_0000
            | 0x1E39_0000
    ) {
        return Some(Op::CvtToInt {
            rd,
            rn,
            sf: (insn >> 31) & 1 != 0,
            dbl: (insn >> 22) & 1 != 0,
            unsigned: conv & 1 != 0,
            mode: match conv & !1 {
                0x1E20_0000 => 0,
                0x1E28_0000 => 1,
                0x1E30_0000 => 2,
                0x1E24_0000 => 4,
                _ => 3,
            },
        });
    }
    // FMOV register and general<->FP.
    match insn & 0xFFFF_FC00 {
        0x1E60_4000 => return Some(Op::FpMovReg { rd, rn, dbl: true }),
        0x1E20_4000 => return Some(Op::FpMovReg { rd, rn, dbl: false }),
        0x9E67_0000 => {
            return Some(Op::FmovGen {
                rd,
                rn,
                to_vec: true,
                dbl: true,
            })
        }
        0x9E66_0000 => {
            return Some(Op::FmovGen {
                rd,
                rn,
                to_vec: false,
                dbl: true,
            })
        }
        0x1E27_0000 => {
            return Some(Op::FmovGen {
                rd,
                rn,
                to_vec: true,
                dbl: false,
            })
        }
        0x1E26_0000 => {
            return Some(Op::FmovGen {
                rd,
                rn,
                to_vec: false,
                dbl: false,
            })
        }
        _ => {}
    }
    // AdvSIMD three-same ADD/SUB (vector + scalar D).
    let three_same = insn & 0xBF20_FC00;
    if matches!(
        three_same,
        0x0E20_8400 | 0x2E20_8400 | 0x1E20_8400 | 0x3E20_8400
    ) {
        return Some(Op::VecThree {
            rd,
            rn,
            rm,
            kind: u8::from(three_same & 0x2000_0000 != 0),
            q,
            size: ((insn >> 22) & 3) as u8,
            scalar: three_same & 0x1000_0000 != 0,
        });
    }
    // AdvSIMD three-same MUL/MLA/MLS.
    if matches!(three_same, 0x0E20_9C00 | 0x0E20_9400 | 0x2E20_9400) {
        return Some(Op::VecThree {
            rd,
            rn,
            rm,
            kind: match three_same {
                0x0E20_9C00 => 2,
                0x0E20_9400 => 3,
                _ => 4,
            },
            q,
            size: ((insn >> 22) & 3) as u8,
            scalar: false,
        });
    }
    // AdvSIMD three-same SMAX/UMAX/SMIN/UMIN. Not in the
    // interpreter (see fn docs): gzip's UMAX is 0x6e7f67de.
    if matches!(
        three_same,
        0x0E20_6400 | 0x2E20_6400 | 0x0E20_6C00 | 0x2E20_6C00
    ) {
        return Some(Op::VecThree {
            rd,
            rn,
            rm,
            kind: match three_same {
                0x0E20_6400 => 19,
                0x2E20_6400 => 20,
                0x0E20_6C00 => 21,
                _ => 22,
            },
            q,
            size: ((insn >> 22) & 3) as u8,
            scalar: false,
        });
    }
    // AdvSIMD bitwise AND/BIC/ORR/ORN/EOR/BSL/BIT/BIF.
    if (insn & 0x9F20_FC00) == 0x0E20_1C00 {
        let u = (insn >> 29) & 1;
        let size = (insn >> 22) & 3;
        return Some(Op::VecThree {
            rd,
            rn,
            rm,
            kind: match (u, size) {
                (0, 0) => 5,
                (0, 1) => 6,
                (0, 2) => 7,
                (0, 3) => 8,
                (1, 0) => 9,
                (1, 1) => 10,
                (1, 2) => 11,
                _ => 12,
            },
            q,
            size: 0,
            scalar: false,
        });
    }
    // AdvSIMD compare register (incl. scalar D forms).
    let scalar_cmp = insn & 0xDF00_0000 == 0x5E00_0000;
    let cmp_reg = if scalar_cmp {
        (insn & 0xBF20_FC00) & !0x1000_0000
    } else {
        insn & 0xBF20_FC00
    };
    if matches!(
        cmp_reg,
        0x2E20_8C00 | 0x0E20_8C00 | 0x0E20_3400 | 0x0E20_3C00 | 0x2E20_3400 | 0x2E20_3C00
    ) {
        return Some(Op::VecThree {
            rd,
            rn,
            rm,
            kind: match cmp_reg {
                0x2E20_8C00 => 13,
                0x0E20_3400 => 14,
                0x0E20_3C00 => 15,
                0x2E20_3400 => 16,
                0x2E20_3C00 => 17,
                _ => 18,
            },
            q,
            size: ((insn >> 22) & 3) as u8,
            scalar: scalar_cmp,
        });
    }
    // AdvSIMD compare against zero (incl. scalar D forms).
    let cmp_imm = if scalar_cmp {
        (insn & 0xBF3F_FC00) & !0x1000_0000
    } else {
        insn & 0xBF3F_FC00
    };
    if matches!(
        cmp_imm,
        0x0E20_8800 | 0x0E20_9800 | 0x2E20_8800 | 0x2E20_9800 | 0x0E20_A800
    ) {
        return Some(Op::VecCmpZero {
            rd,
            rn,
            kind: match cmp_imm {
                0x0E20_8800 => 0,
                0x2E20_8800 => 1,
                0x0E20_9800 => 2,
                0x2E20_9800 => 3,
                _ => 4,
            },
            q,
            size: ((insn >> 22) & 3) as u8,
            scalar: scalar_cmp,
        });
    }
    // AdvSIMD shift by immediate. immh==0 is modified-immediate.
    if (insn & 0x8F80_0400) == 0x0F00_0400
        && (insn >> 19) & 0xF != 0
        && matches!((insn >> 11) & 0x1F, 0 | 2 | 4 | 6 | 8 | 10)
    {
        let opcode = ((insn >> 11) & 0x1F) as u8;
        let immh = (insn >> 19) & 0xF;
        let imm7 = (insn >> 16) & 0x7F;
        let esize: u32 = if immh & 8 != 0 {
            64
        } else if immh & 4 != 0 {
            32
        } else if immh & 2 != 0 {
            16
        } else {
            8
        };
        let shift = if opcode == 10 {
            imm7.wrapping_sub(esize)
        } else {
            2 * esize - imm7
        };
        if shift > esize {
            return None; // unallocated immh:immb combination
        }
        return Some(Op::VecShiftImm {
            rd,
            rn,
            opcode,
            unsigned: (insn >> 29) & 1 != 0,
            scalar: (insn >> 28) & 1 != 0,
            q,
            esize: esize as u8,
            shift: shift as u8,
        });
    }
    // AdvSIMD modified immediate MOVI/MVN/ORR/BIC. cmode 0xF is
    // FMOV (vector immediate), which the interpreter also lacks.
    if (insn & 0x9FF8_0400) == 0x0F00_0400 {
        let op = (insn >> 29) & 1;
        let cmode = (insn >> 12) & 0xF;
        if cmode == 0xF {
            return None;
        }
        let imm8 = u128::from((((insn >> 16) & 7) << 5) | ((insn >> 5) & 0x1F));
        let rep32 = |w: u128| w | (w << 32) | (w << 64) | (w << 96);
        let rep16 = |h: u128| {
            let mut v = 0u128;
            for i in 0..8 {
                v |= h << (i * 16);
            }
            v
        };
        let (imm, rmw) = match cmode {
            0x0..=0x7 => (rep32(imm8 << (((cmode >> 1) & 3) * 8)), cmode & 1 != 0),
            0x8..=0xB => (rep16(imm8 << (((cmode >> 1) & 1) * 8)), cmode & 1 != 0),
            0xC => (rep32((imm8 << 8) | 0xFF), false),
            0xD => (rep32((imm8 << 16) | 0xFFFF), false),
            0xE if op == 0 => (u128::from_ne_bytes([imm8 as u8; 16]), false),
            _ => {
                let mut v = 0u64;
                for i in 0..8 {
                    if (imm8 >> i) & 1 != 0 {
                        v |= 0xFFu64 << (i * 8);
                    }
                }
                ((v as u128) | ((v as u128) << 64), false)
            }
        };
        return Some(Op::VecImm {
            rd,
            imm,
            q,
            rmw: if rmw {
                if op == 0 {
                    1
                } else {
                    2
                }
            } else if op == 1 && cmode != 0xE {
                3
            } else {
                0
            },
        });
    }
    // UMOV/SMOV, INS (general), DUP (element): copy class.
    if (insn & 0x9FE0_FC00) == 0x0E00_3C00 && (insn >> 16) & 0x1F != 0 {
        return Some(Op::VecMovLane {
            rd,
            rn,
            imm5: ((insn >> 16) & 0x1F) as u8,
            sign: (insn >> 29) & 1 != 0,
        });
    }
    if (insn & 0x9FE0_FC00) == 0x0E00_1C00
        && (insn >> 29) & 1 == 0
        && (insn >> 16) & 0x17 != 0
    {
        return Some(Op::VecInsGen {
            rd,
            rn,
            imm5: ((insn >> 16) & 0x1F) as u8,
        });
    }
    if (insn & 0xBF20_8400) == 0x2E00_0400 && (insn >> 16) & 0xF != 0 {
        return Some(Op::VecInsElem {
            rd,
            rn,
            imm5: ((insn >> 16) & 0x1F) as u8,
            imm4: ((insn >> 11) & 0xF) as u8,
        });
    }
    if (insn & 0xBFE0_FC00) == 0x0E00_0C00 && (insn >> 16) & 0xF != 0 {
        return Some(Op::VecDupGen {
            rd,
            rn,
            q,
            imm5: ((insn >> 16) & 0x1F) as u8,
        });
    }
    if (insn & 0x9FE0_FC00) == 0x0E00_0400 && (insn >> 16) & 0xF != 0 {
        return Some(Op::VecDupElem {
            rd,
            rn,
            q,
            imm5: ((insn >> 16) & 0x1F) as u8,
        });
    }
    None
}

/// Effective address for single load/store forms. Register
/// offset extend options match the interpreter: 2=UXTW,
/// 3=LSL/UXTX, 6=SXTW, optionally shifted by log2(size).
fn load_store_addr(
    st: &State,
    base: u64,
    offset: i64,
    rm: u8,
    opt: u8,
    scaled: bool,
    mode: u8,
    size: u8,
) -> u64 {
    match mode {
        1 => base,
        2 => {
            let mut idx = st.rx(rm);
            idx = match opt {
                2 => idx as u32 as u64,
                6 => idx as i32 as i64 as u64,
                _ => idx,
            };
            if scaled {
                idx = idx.wrapping_shl(u32::from(size.trailing_zeros()));
            }
            base.wrapping_add(idx)
        }
        _ => base.wrapping_add(offset as u64),
    }
}

impl Dbt {
    pub fn new() -> Self {
        Self {
            cache: FastMap::default(),
            block_pages: FastSet::default(),
            slots: vec![None; 8192],
            max_block_insns: 256,
            validate_on_entry: false,
            stop_pc: None,
            stats: Stats::default(),
            vregs: [0; 32],
            simd_enabled: false,
            fallback_hist: FastMap::default(),
            monitor: None,
        }
    }

    /// Most frequent fallback encodings (register fields masked),
    /// descending. For coverage profiling only.
    pub fn top_fallbacks(&self, n: usize) -> Vec<(u32, u64)> {
        let mut v: Vec<(u32, u64)> = self.fallback_hist.iter().map(|(&k, &c)| (k, c)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(n);
        v
    }

    pub fn cached_blocks(&self) -> usize {
        self.cache.len()
    }

    /// Drop every cached block overlapping [addr, addr+len).
    /// Integration calls this on guest writes to executable pages,
    /// munmap/mprotect, and execve (whole-cache `clear` there).
    pub fn invalidate_range(&mut self, addr: u64, len: u64) {
        let end = addr.saturating_add(len);
        if len == 0
            || !(addr & !0xFFF..end)
                .step_by(4096)
                .any(|page| self.block_pages.contains(&page))
        {
            return;
        }
        let before = self.cache.len();
        self.cache
            .retain(|_, b| b.end_pc <= addr || b.start_pc >= end);
        for slot in self.slots.iter_mut() {
            if let Some(b) = slot {
                if b.end_pc > addr && b.start_pc < end {
                    *slot = None;
                }
            }
        }
        self.stats.invalidations += (before - self.cache.len()) as u64;
        self.rebuild_block_pages();
    }

    fn rebuild_block_pages(&mut self) {
        self.block_pages.clear();
        for block in self.cache.values() {
            let mut page = block.start_pc & !0xFFF;
            while page < block.end_pc {
                self.block_pages.insert(page);
                page += 4096;
            }
        }
    }

    pub fn clear(&mut self) {
        self.monitor = None;
        self.stats.invalidations += self.cache.len() as u64;
        self.cache.clear();
        self.block_pages.clear();
        for slot in self.slots.iter_mut() {
            *slot = None;
        }
    }

    fn slot_index(pc: u64) -> usize {
        ((pc >> 2) & 8191) as usize
    }

    fn translate(&mut self, mem: &mut impl GuestMem, pc: u64) -> Result<Rc<Block>, Exit> {
        let t0 = profiling_enabled().then(std::time::Instant::now);
        let mut ops = Vec::new();
        let mut words = Vec::new();
        let mut cur = pc;
        loop {
            // Never cross a 4 KiB page: invalidation stays per-page
            // and a block never spans two mappings.
            if cur != pc && cur & 0xFFF == 0 {
                break;
            }
            let insn = mem.fetch32(cur).map_err(|_| Exit::FetchFault(cur))?;
            words.push(insn);
            let op = decode(insn, cur);
            // SIMD/FP ops need the v register file synced by
            // integration; until it opts in, they fall back to
            // the interpreter one instruction at a time.
            let op = if op.is_simd() && !self.simd_enabled {
                Op::Fallback(insn)
            } else {
                op
            };
            let end = op.is_block_end();
            ops.push(op);
            cur += 4;
            if end || ops.len() >= self.max_block_insns {
                break;
            }
        }
        let block = Rc::new(Block {
            start_pc: pc,
            ops,
            end_pc: cur,
            words,
        });
        self.stats.blocks_translated += 1;
        self.stats.insns_translated += block.ops.len() as u64;
        self.slots[Self::slot_index(pc)] = Some(Rc::clone(&block));
        self.block_pages.insert(pc & !0xFFF);
        self.cache.insert(pc, Rc::clone(&block));
        if shared_cache_enabled() {
            SHARED_CACHE.with(|c| {
                let mut pool = c.borrow_mut();
                if pool.len() >= SHARED_CACHE_CAP {
                    pool.clear();
                }
                pool.insert((pc, self.simd_enabled), Rc::clone(&block));
            });
        }
        let ns = t0.map(|t| t.elapsed().as_nanos() as u64).unwrap_or(0);
        self.stats.translate_ns += ns;
        SHARED_TOTALS.with(|t| { let mut t = t.borrow_mut(); t.0 += 1; t.2 += ns; });
        Ok(block)
    }

    /// Try to adopt a block for `pc` from the shared pool. Every
    /// source word must match the bytes in this address space;
    /// any mismatch (different binary, SMC, unmapped) declines
    /// and the caller translates fresh. Fetch faults propagate
    /// as they would from translate().
    fn adopt_shared(
        &mut self,
        mem: &mut impl GuestMem,
        pc: u64,
    ) -> Result<Option<Rc<Block>>, Exit> {
        if !shared_cache_enabled() {
            return Ok(None);
        }
        let t0 = profiling_enabled().then(std::time::Instant::now);
        let candidate = SHARED_CACHE.with(|c| {
            c.borrow().get(&(pc, self.simd_enabled)).cloned()
        });
        let Some(block) = candidate else {
            return Ok(None);
        };
        if !mem.words_match(pc, &block.words)? {
            return Ok(None);
        }
        self.stats.adoptions += 1;
        self.slots[Self::slot_index(pc)] = Some(Rc::clone(&block));
        self.block_pages.insert(pc & !0xFFF);
        self.cache.insert(pc, Rc::clone(&block));
        let ns = t0.map(|t| t.elapsed().as_nanos() as u64).unwrap_or(0);
        self.stats.adopt_ns += ns;
        SHARED_TOTALS.with(|t| { let mut t = t.borrow_mut(); t.1 += 1; t.3 += ns; });
        Ok(Some(block))
    }

    fn block_at(&mut self, mem: &mut impl GuestMem, pc: u64) -> Result<Rc<Block>, Exit> {
        if !self.validate_on_entry {
            if let Some(block) = &self.slots[Self::slot_index(pc)] {
                if block.start_pc == pc {
                    self.stats.cache_hits += 1;
                    return Ok(Rc::clone(block));
                }
            }
        }
        if let Some(block) = self.cache.get(&pc).cloned() {
            if self.validate_on_entry {
                let mut fresh = true;
                for (i, w) in block.words.iter().enumerate() {
                    if mem
                        .fetch32(pc + (i as u64) * 4)
                        .map_err(|_| Exit::FetchFault(pc + (i as u64) * 4))?
                        != *w
                    {
                        fresh = false;
                        break;
                    }
                }
                if !fresh {
                    self.invalidate_range(pc, block.end_pc - pc);
                    self.stats.cache_misses += 1;
                    return self.translate(mem, pc);
                }
            }
            self.stats.cache_hits += 1;
            self.slots[Self::slot_index(pc)] = Some(Rc::clone(&block));
            return Ok(block);
        }
        self.stats.cache_misses += 1;
        if let Some(block) = self.adopt_shared(mem, pc)? {
            return Ok(block);
        }
        self.translate(mem, pc)
    }

    /// Run translated code until an exit or the guest-instruction
    /// budget runs out. Budget accounting is per guest instruction,
    /// matching the interpreter's step budget, so scheduler slices
    /// keep their meaning when this is wired in.
    pub fn run(&mut self, state: &mut State, mem: &mut impl GuestMem, budget: usize) -> Exit {
        self.run_counted(state, mem, budget).0
    }

    /// Like `run`, also returning guest instructions actually
    /// executed (the fallback/faulting instruction is not counted:
    /// the caller charges it when the interpreter runs it). The
    /// scheduler charges exactly this against its slice budget.
    pub fn run_counted(
        &mut self,
        state: &mut State,
        mem: &mut impl GuestMem,
        budget: usize,
    ) -> (Exit, usize) {
        let mut left = budget;
        loop {
            if left == 0 {
                return (Exit::Budget, budget);
            }
            if self.stop_pc == Some(state.pc) {
                return (Exit::StopPc, budget - left);
            }
            let block = match self.block_at(mem, state.pc) {
                Ok(b) => b,
                Err(e) => return (e, budget - left),
            };
            match self.exec_block(&block, state, mem, &mut left) {
                Flow::Next => continue,
                Flow::Exit(e) => return (e, budget - left),
            }
        }
    }

    /// After a translated store: invalidate blocks overlapping
    /// executable pages the store wrote. Returns a Fallback exit
    /// for the next instruction when the store rewrote the rest of
    /// the block currently executing (its remaining ops are stale);
    /// the interpreter executes that one instruction and dispatch
    /// re-enters on retranslated code.
    fn after_store(
        &mut self,
        block: &Block,
        pc: u64,
        mem: &mut impl GuestMem,
    ) -> Option<Exit> {
        let writes = mem.drain_code_writes();
        if writes.is_empty() {
            return None;
        }
        let mut self_mod = false;
        for (addr, len) in writes {
            if addr < block.end_pc && addr.saturating_add(len) > pc + 4 {
                self_mod = true;
            }
            self.invalidate_range(addr, len);
        }
        self_mod.then_some(Exit::Fallback { pc: pc + 4, insn: 0 })
    }

    fn exec_block(
        &mut self,
        block: &Block,
        st: &mut State,
        mem: &mut impl GuestMem,
        budget: &mut usize,
    ) -> Flow {
        // Fast path: the whole block fits the budget, so charge it
        // once instead of per instruction; mid-block exits refund
        // the unexecuted tail so budget accounting stays exact
        // (the scheduler slice must mean the same as interpreted).
        let fits = block.ops.len() <= *budget;
        macro_rules! exit {
            ($e:expr, $i:expr, $done:expr) => {{
                let charged = if fits { block.ops.len() } else { $i + 1 };
                let refund = charged - $done;
                *budget += refund;
                self.stats.insns_executed -= refund as u64;
                return Flow::Exit($e);
            }};
        }
        if fits {
            *budget -= block.ops.len();
            self.stats.insns_executed += block.ops.len() as u64;
        }
        for (i, op) in block.ops.iter().enumerate() {
            if !fits {
                if *budget == 0 {
                    st.pc = block.start_pc + (i as u64) * 4;
                    return Flow::Exit(Exit::Budget);
                }
                *budget -= 1;
                self.stats.insns_executed += 1;
            }
            let pc = block.start_pc + (i as u64) * 4;
            match *op {
                Op::Nop => {}
                Op::MovWide {
                    rd,
                    imm,
                    shift,
                    kind,
                    is64,
                } => {
                    let res = match kind {
                        0 => !(imm << shift),
                        2 => imm << shift,
                        _ => (st.rx(rd) & !(0xFFFFu64 << shift)) | (imm << shift),
                    };
                    st.wx(rd, res, is64);
                }
                Op::AddImm {
                    rd,
                    rn,
                    imm,
                    sub,
                    flags,
                    is64,
                } => {
                    let a = st.rx_sp(rn);
                    if flags {
                        let res = st.set_flags_add(a, imm, is64, sub);
                        st.wx(rd, res, is64);
                    } else {
                        let res = if sub {
                            a.wrapping_sub(imm)
                        } else {
                            a.wrapping_add(imm)
                        };
                        st.wx_sp(rd, res, is64);
                    }
                }
                Op::AddReg {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                    sub,
                    flags,
                    is64,
                } => {
                    let b = shift_val(st.rx(rm), shift, amount, is64);
                    let a = st.rx(rn);
                    let res = if flags {
                        st.set_flags_add(a, b, is64, sub)
                    } else if sub {
                        a.wrapping_sub(b)
                    } else {
                        a.wrapping_add(b)
                    };
                    st.wx(rd, res, is64);
                }
                Op::LogicReg {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                    opc,
                    invert,
                    is64,
                } => {
                    let mut b = shift_val(st.rx(rm), shift, amount, is64);
                    if invert {
                        b = !b;
                    }
                    let res = logic(st.rx(rn), b, opc);
                    if opc == 3 {
                        st.n = if is64 {
                            (res as i64) < 0
                        } else {
                            (res as i32) < 0
                        };
                        st.z = if is64 { res == 0 } else { res as u32 == 0 };
                        st.c = false;
                        st.v = false;
                    }
                    st.wx(rd, res, is64);
                }
                Op::LogicImm {
                    rd,
                    rn,
                    imm,
                    opc,
                    is64,
                } => {
                    // rn=31 is xzr (ORR x0, xzr, #imm is the
                    // bitmask MOV); rd=31 is sp except ANDS, where
                    // it is xzr (the flags are the point, e.g. tst).
                    // Reading rn as sp broke ld.so symbol lookup:
                    // every bitmask MOV picked up stack bits.
                    let a = st.rx(rn);
                    let res = logic(a, imm, opc);
                    if opc == 3 {
                        st.n = if is64 {
                            (res as i64) < 0
                        } else {
                            (res as i32) < 0
                        };
                        st.z = if is64 { res == 0 } else { res as u32 == 0 };
                        st.c = false;
                        st.v = false;
                        st.wx(rd, res, is64);
                    } else {
                        st.wx_sp(rd, res, is64);
                    }
                }
                Op::Adr { rd, value } => st.wx(rd, value, true),
                Op::Madd {
                    rd,
                    rn,
                    rm,
                    ra,
                    sub,
                    is64,
                } => {
                    let prod = st.rx(rn).wrapping_mul(st.rx(rm));
                    let res = if sub {
                        st.rx(ra).wrapping_sub(prod)
                    } else {
                        st.rx(ra).wrapping_add(prod)
                    };
                    st.wx(rd, res, is64);
                }
                Op::Div {
                    rd,
                    rn,
                    rm,
                    signed,
                    is64,
                } => {
                    let (a, b) = (st.rx(rn), st.rx(rm));
                    let res = if is64 {
                        if signed {
                            let (a, b) = (a as i64, b as i64);
                            if b == 0 {
                                0
                            } else {
                                a.wrapping_div(b) as u64
                            }
                        } else if b == 0 {
                            0
                        } else {
                            a / b
                        }
                    } else {
                        let (a, b) = (a as u32, b as u32);
                        if signed {
                            let (a, b) = (a as i32, b as i32);
                            if b == 0 {
                                0
                            } else {
                                a.wrapping_div(b) as u32 as u64
                            }
                        } else if b == 0 {
                            0
                        } else {
                            u64::from(a / b)
                        }
                    };
                    st.wx(rd, res, is64);
                }
                Op::ShiftVar {
                    rd,
                    rn,
                    rm,
                    kind,
                    is64,
                } => {
                    let amount = (st.rx(rm) & if is64 { 63 } else { 31 }) as u8;
                    let res = shift_val(st.rx(rn), kind, amount, is64);
                    st.wx(rd, res, is64);
                }
                Op::Csel {
                    rd,
                    rn,
                    rm,
                    cond,
                    op,
                    o2,
                    is64,
                } => {
                    let v = if st.cond_holds(cond) {
                        st.rx(rn)
                    } else {
                        let mut m = st.rx(rm);
                        if op {
                            m = !m;
                        }
                        if o2 {
                            m = m.wrapping_add(1);
                        }
                        m
                    };
                    st.wx(rd, v, is64);
                }
                Op::Load {
                    rt,
                    rn,
                    offset,
                    rm,
                    opt,
                    scaled,
                    mode,
                    size,
                    sign,
                    dst64,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = load_store_addr(&st, base, offset, rm, opt, scaled, mode, size);
                    match mem.read(addr, size) {
                        Ok(raw) => {
                            let v = if sign {
                                match size {
                                    1 => raw as u8 as i8 as i64 as u64,
                                    2 => raw as u16 as i16 as i64 as u64,
                                    _ => raw as u32 as i32 as i64 as u64,
                                }
                            } else {
                                raw
                            };
                            st.wx(rt, v, dst64);
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::Store {
                    rt,
                    rn,
                    offset,
                    rm,
                    opt,
                    scaled,
                    mode,
                    size,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = load_store_addr(&st, base, offset, rm, opt, scaled, mode, size);
                    if let Err(e) = mem.write(addr, size, st.rx(rt)) {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    if let Some(flow) = self.after_store(block, pc, mem) {
                        st.pc = pc + 4;
                        // Writeback must still happen: the next
                        // instruction executes interpreted, this
                        // one does not re-execute.
                        if mode == 1 || mode == 3 {
                            st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                        }
                        exit!(flow, i, i + 1);
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::LoadLit { rt, addr, is64 } => {
                    match mem.read(addr, if is64 { 8 } else { 4 }) {
                        Ok(v) => st.wx(rt, v, is64),
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::Pair {
                    rt,
                    rt2,
                    rn,
                    offset,
                    mode,
                    load,
                    size,
                    sign,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = if mode == 1 {
                        base
                    } else {
                        base.wrapping_add(offset as u64)
                    };
                    let r = if load {
                        match (
                            mem.read(addr, size),
                            mem.read(addr.wrapping_add(u64::from(size)), size),
                        ) {
                            (Ok(v1), Ok(v2)) => {
                                if sign {
                                    st.wx(rt, v1 as u32 as i32 as i64 as u64, true);
                                    st.wx(rt2, v2 as u32 as i32 as i64 as u64, true);
                                } else {
                                    st.wx(rt, v1, size == 8);
                                    st.wx(rt2, v2, size == 8);
                                }
                                Ok(())
                            }
                            (Err(e), _) | (_, Err(e)) => Err(e),
                        }
                    } else {
                        mem.write(addr, size, st.rx(rt)).and_then(|_| {
                            mem.write(addr.wrapping_add(u64::from(size)), size, st.rx(rt2))
                        })
                    };
                    if let Err(e) = r {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    if load {
                        // loads write no guest code
                    } else if let Some(flow) = self.after_store(block, pc, mem) {
                        st.pc = pc + 4;
                        // writeback below is skipped: the fallback
                        // step re-executes nothing, it executes the
                        // *next* instruction interpreted, so the
                        // pair writeback must still happen here.
                        if mode == 1 || mode == 3 {
                            st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                        }
                        exit!(flow, i, i + 1);
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::Extr {
                    rd,
                    rn,
                    rm,
                    lsb,
                    is64,
                } => {
                    let res = if is64 {
                        let concat = ((st.rx(rn) as u128) << 64) | (st.rx(rm) as u128);
                        (concat >> lsb) as u64
                    } else {
                        let concat =
                            ((st.rx(rn) as u32 as u64) << 32) | (st.rx(rm) as u32 as u64);
                        (concat >> (lsb & 31)) as u32 as u64
                    };
                    st.wx(rd, res, is64);
                }
                Op::OneSrc { rd, rn, op, is64 } => {
                    let a = st.rx(rn);
                    let res = match op {
                        0 => {
                            if is64 {
                                a.reverse_bits()
                            } else {
                                u64::from((a as u32).reverse_bits())
                            }
                        }
                        1 => {
                            if is64 {
                                ((a & 0x00FF_00FF_00FF_00FF) << 8)
                                    | ((a & 0xFF00_FF00_FF00_FF00) >> 8)
                            } else {
                                let v = a as u32;
                                u64::from(((v & 0x00FF_00FF) << 8) | ((v & 0xFF00_FF00) >> 8))
                            }
                        }
                        2 if !is64 => u64::from((a as u32).swap_bytes()),
                        2 => {
                            u64::from((a as u32).swap_bytes())
                                | (u64::from(((a >> 32) as u32).swap_bytes()) << 32)
                        }
                        3 => a.swap_bytes(),
                        4 => {
                            if is64 {
                                u64::from(a.leading_zeros())
                            } else {
                                u64::from((a as u32).leading_zeros())
                            }
                        }
                        _ => {
                            if is64 {
                                let sg = ((a as i64) >> 63) as u64;
                                u64::from((a ^ sg).leading_zeros().saturating_sub(1))
                            } else {
                                let v = a as u32;
                                let sg = ((v as i32) >> 31) as u32;
                                u64::from((v ^ sg).leading_zeros().saturating_sub(1))
                            }
                        }
                    };
                    st.wx(rd, res, is64);
                }
                Op::Bitfield {
                    rd,
                    rn,
                    immr,
                    imms,
                    opc,
                    is64,
                } => {
                    let width: u32 = if is64 { 64 } else { 32 };
                    let immr = u32::from(immr);
                    let imms = u32::from(imms);
                    let src = if is64 {
                        st.rx(rn)
                    } else {
                        u64::from(st.rx(rn) as u32)
                    };
                    let dst = if opc == 1 {
                        if is64 {
                            st.rx(rd)
                        } else {
                            u64::from(st.rx(rd) as u32)
                        }
                    } else {
                        0
                    };
                    let res = if imms >= immr {
                        let len = imms - immr + 1;
                        let mask = if len >= 64 {
                            u64::MAX
                        } else {
                            (1u64 << len) - 1
                        };
                        let mut val = (src >> immr) & mask;
                        if opc == 0 {
                            val = sext(val, len) as u64;
                            if !is64 {
                                val &= 0xFFFF_FFFF;
                            }
                        } else if opc == 1 {
                            val |= dst & !mask;
                        }
                        val
                    } else {
                        let shift = width.wrapping_sub(immr);
                        let len = imms + 1;
                        let mask = if len >= 64 {
                            u64::MAX
                        } else {
                            (1u64 << len) - 1
                        };
                        let mut val = (src & mask).wrapping_shl(shift);
                        if opc == 0 {
                            if (src >> imms) & 1 != 0 {
                                let hi = if shift + len >= 64 {
                                    0
                                } else {
                                    !0u64 << (shift + len)
                                };
                                val |= hi;
                            }
                            if !is64 {
                                val &= 0xFFFF_FFFF;
                            }
                        } else if opc == 1 {
                            val |= dst & !(mask.wrapping_shl(shift));
                        }
                        val
                    };
                    st.wx(rd, res, is64);
                }
                Op::MaddLong {
                    rd,
                    rn,
                    rm,
                    ra,
                    op,
                    sub,
                } => {
                    let a = st.rx(rn);
                    let b = st.rx(rm);
                    let acc = st.rx(ra);
                    let res = match op {
                        1 => {
                            let prod =
                                (a as i32 as i64).wrapping_mul(b as i32 as i64) as u64;
                            if sub {
                                acc.wrapping_sub(prod)
                            } else {
                                acc.wrapping_add(prod)
                            }
                        }
                        2 => (((a as i64) as i128).wrapping_mul((b as i64) as i128) >> 64)
                            as u64,
                        5 => {
                            let prod = (a as u32 as u64).wrapping_mul(b as u32 as u64);
                            if sub {
                                acc.wrapping_sub(prod)
                            } else {
                                acc.wrapping_add(prod)
                            }
                        }
                        _ => (((a as u128).wrapping_mul(b as u128)) >> 64) as u64,
                    };
                    st.wx(rd, res, true);
                }
                Op::Ccmp {
                    rn,
                    rm,
                    cond,
                    nzcv,
                    is64,
                    sub,
                    imm,
                } => {
                    if st.cond_holds(cond) {
                        let a = if is64 {
                            st.rx(rn)
                        } else {
                            u64::from(st.rx(rn) as u32)
                        };
                        let b = if imm {
                            u64::from(rm)
                        } else if is64 {
                            st.rx(rm)
                        } else {
                            u64::from(st.rx(rm) as u32)
                        };
                        st.set_flags_add(a, b, is64, sub);
                    } else {
                        st.n = nzcv & 8 != 0;
                        st.z = nzcv & 4 != 0;
                        st.c = nzcv & 2 != 0;
                        st.v = nzcv & 1 != 0;
                    }
                }
                Op::AddExt {
                    rd,
                    rn,
                    rm,
                    option,
                    imm3,
                    sub,
                    flags,
                    is64,
                } => {
                    let raw_m = st.rx(rm);
                    let ext = match option {
                        0 => u64::from(raw_m as u8),
                        1 => u64::from(raw_m as u16),
                        2 => u64::from(raw_m as u32),
                        3 => raw_m,
                        4 => raw_m as i8 as i64 as u64,
                        5 => raw_m as i16 as i64 as u64,
                        6 => raw_m as i32 as i64 as u64,
                        _ => raw_m,
                    }
                    .wrapping_shl(u32::from(imm3));
                    let a = st.rx_sp(rn);
                    if flags {
                        let res = st.set_flags_add(a, ext, is64, sub);
                        st.wx(rd, res, is64);
                    } else {
                        let res = if sub {
                            a.wrapping_sub(ext)
                        } else {
                            a.wrapping_add(ext)
                        };
                        st.wx_sp(rd, res, is64);
                    }
                }
                Op::Branch { target, link } => {
                    if link {
                        st.x[30] = pc + 4;
                    }
                    st.pc = target;
                    return Flow::Next;
                }
                Op::BranchCond { target, cond } => {
                    st.pc = if st.cond_holds(cond) { target } else { pc + 4 };
                    return Flow::Next;
                }
                Op::Cbz {
                    rt,
                    target,
                    nonzero,
                    is64,
                } => {
                    let v = if is64 {
                        st.rx(rt)
                    } else {
                        u64::from(st.rx(rt) as u32)
                    };
                    st.pc = if (v != 0) == nonzero {
                        target
                    } else {
                        pc + 4
                    };
                    return Flow::Next;
                }
                Op::Tbz {
                    rt,
                    bit,
                    target,
                    nonzero,
                } => {
                    let set = (st.rx(rt) >> bit) & 1 != 0;
                    st.pc = if set == nonzero { target } else { pc + 4 };
                    return Flow::Next;
                }
                Op::BranchReg { rn, link } => {
                    let target = st.rx(rn);
                    if link {
                        st.x[30] = pc + 4;
                    }
                    st.pc = target;
                    return Flow::Next;
                }
                Op::Svc(imm) => {
                    st.pc = pc + 4;
                    exit!(Exit::Syscall(imm), i, i + 1);
                }
                Op::Brk(imm) => {
                    st.pc = pc + 4;
                    exit!(Exit::Brk(imm), i, i + 1);
                }
                Op::VLoad {
                    rt,
                    rn,
                    offset,
                    rm,
                    opt,
                    scaled,
                    mode,
                    size,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = load_store_addr(&st, base, offset, rm, opt, scaled, mode, size);
                    match read_vec(mem, addr, size) {
                        Ok(v) => self.vregs[rt as usize] = v,
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::VStore {
                    rt,
                    rn,
                    offset,
                    rm,
                    opt,
                    scaled,
                    mode,
                    size,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = load_store_addr(&st, base, offset, rm, opt, scaled, mode, size);
                    if let Err(e) = write_vec(mem, addr, size, self.vregs[rt as usize]) {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    if let Some(flow) = self.after_store(block, pc, mem) {
                        st.pc = pc + 4;
                        if mode == 1 || mode == 3 {
                            st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                        }
                        exit!(flow, i, i + 1);
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::VPair {
                    rt,
                    rt2,
                    rn,
                    offset,
                    mode,
                    load,
                    size,
                } => {
                    let base = st.rx_sp(rn);
                    let addr = if mode == 1 {
                        base
                    } else {
                        base.wrapping_add(offset as u64)
                    };
                    let r = if load {
                        match (
                            read_vec(mem, addr, size),
                            read_vec(mem, addr.wrapping_add(u64::from(size)), size),
                        ) {
                            (Ok(a), Ok(b)) => {
                                self.vregs[rt as usize] = a;
                                self.vregs[rt2 as usize] = b;
                                Ok(())
                            }
                            (Err(e), _) | (_, Err(e)) => Err(e),
                        }
                    } else {
                        write_vec(mem, addr, size, self.vregs[rt as usize]).and_then(|_| {
                            write_vec(
                                mem,
                                addr.wrapping_add(u64::from(size)),
                                size,
                                self.vregs[rt2 as usize],
                            )
                        })
                    };
                    if let Err(e) = r {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    if !load {
                        if let Some(flow) = self.after_store(block, pc, mem) {
                            st.pc = pc + 4;
                            if mode == 1 || mode == 3 {
                                st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                            }
                            exit!(flow, i, i + 1);
                        }
                    }
                    if mode == 1 || mode == 3 {
                        st.wx_sp(rn, base.wrapping_add(offset as u64), true);
                    }
                }
                Op::VStruct {
                    rt,
                    rn,
                    rm,
                    structs,
                    regs,
                    q,
                    load,
                    post,
                    esize,
                } => {
                    let vec_bytes: usize = if q { 16 } else { 8 };
                    let esize = usize::from(esize);
                    let lanes = vec_bytes * 8 / esize;
                    let total = usize::from(regs) * vec_bytes;
                    let addr = st.rx_sp(rn);
                    let mut block_bytes = [0u8; 64];
                    let r = if load {
                        let mut at = 0usize;
                        let mut res = Ok(());
                        while at < total && res.is_ok() {
                            res = mem.read(addr + at as u64, 8).map(|v| {
                                block_bytes[at..at + 8].copy_from_slice(&v.to_le_bytes())
                            });
                            at += 8;
                        }
                        res
                    } else {
                        for s in 0..usize::from(regs) {
                            let src = self.vregs[(usize::from(rt) + s) % 32];
                            let bytes = src.to_le_bytes();
                            for lane in 0..lanes {
                                let pos = if structs == 1 {
                                    s * lanes + lane
                                } else {
                                    lane * usize::from(structs) + s
                                };
                                let dst = pos * esize / 8;
                                let src_at = lane * esize / 8;
                                let n = esize / 8;
                                block_bytes[dst..dst + n]
                                    .copy_from_slice(&bytes[src_at..src_at + n]);
                            }
                        }
                        let mut at = 0usize;
                        let mut res = Ok(());
                        while at < total && res.is_ok() {
                            let v = u64::from_le_bytes(
                                block_bytes[at..at + 8].try_into().unwrap(),
                            );
                            res = mem.write(addr + at as u64, 8, v);
                            at += 8;
                        }
                        res
                    };
                    if let Err(e) = r {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    if load {
                        for s in 0..usize::from(regs) {
                            let mut out = [0u8; 16];
                            for lane in 0..lanes {
                                let pos = if structs == 1 {
                                    s * lanes + lane
                                } else {
                                    lane * usize::from(structs) + s
                                };
                                let src_at = pos * esize / 8;
                                let dst_at = lane * esize / 8;
                                let n = esize / 8;
                                out[dst_at..dst_at + n]
                                    .copy_from_slice(&block_bytes[src_at..src_at + n]);
                            }
                            self.vregs[(usize::from(rt) + s) % 32] = u128::from_le_bytes(out);
                        }
                    }
                    if post {
                        let amt = if rm == 31 {
                            total as u64
                        } else {
                            st.rx(rm)
                        };
                        st.wx_sp(rn, addr.wrapping_add(amt), true);
                    }
                    if !load {
                        if let Some(flow) = self.after_store(block, pc, mem) {
                            st.pc = pc + 4;
                            exit!(flow, i, i + 1);
                        }
                    }
                }
                Op::VStructRep {
                    rt,
                    rn,
                    rm,
                    regs,
                    q,
                    post,
                    esize,
                } => {
                    let addr = st.rx_sp(rn);
                    let esize = usize::from(esize);
                    let total = usize::from(regs) * esize;
                    let mut elems = [0u8; 32];
                    let mut res = Ok(());
                    let mut at = 0usize;
                    while at < total && res.is_ok() {
                        let chunk = core::cmp::min(8, total - at);
                        res = mem.read(addr + at as u64, chunk as u8).map(|v| {
                            elems[at..at + chunk]
                                .copy_from_slice(&v.to_le_bytes()[..chunk])
                        });
                        at += chunk;
                    }
                    if let Err(e) = res {
                        st.pc = pc;
                        exit!(e, i, i);
                    }
                    let vec_bytes = if q { 16 } else { 8 };
                    for r in 0..usize::from(regs) {
                        let elem = &elems[r * esize..(r + 1) * esize];
                        let mut out = [0u8; 16];
                        let mut o = 0;
                        while o < vec_bytes {
                            out[o..o + esize].copy_from_slice(elem);
                            o += esize;
                        }
                        self.vregs[(usize::from(rt) + r) % 32] = u128::from_le_bytes(out);
                    }
                    if post {
                        let amt = if rm == 31 {
                            total as u64
                        } else {
                            st.rx(rm)
                        };
                        st.wx_sp(rn, addr.wrapping_add(amt), true);
                    }
                }
                Op::FpBin { rd, rn, rm, op, dbl } => {
                    let a = fp_read(&self.vregs, rn, dbl);
                    let b = fp_read(&self.vregs, rm, dbl);
                    let r = match op {
                        0 => a + b,
                        1 => a - b,
                        2 => a * b,
                        3 => a / b,
                        4 => a.max(b),
                        _ => a.min(b),
                    };
                    self.vregs[rd as usize] = fp_bits(r, dbl);
                }
                Op::FpCmp {
                    rn,
                    rm,
                    dbl,
                    vs_zero,
                    conditional,
                    cond,
                    nzcv,
                } => {
                    if conditional && !st.cond_holds(cond) {
                        st.n = nzcv & 8 != 0;
                        st.z = nzcv & 4 != 0;
                        st.c = nzcv & 2 != 0;
                        st.v = nzcv & 1 != 0;
                    } else {
                        let a = fp_read(&self.vregs, rn, dbl);
                        let b = if vs_zero {
                            0.0
                        } else {
                            fp_read(&self.vregs, rm, dbl)
                        };
                        let (n, z, c, v) = if a.is_nan() || b.is_nan() {
                            (false, false, true, true)
                        } else if a == b {
                            (false, true, true, false)
                        } else if a < b {
                            (true, false, false, false)
                        } else {
                            (false, false, true, false)
                        };
                        st.n = n;
                        st.z = z;
                        st.c = c;
                        st.v = v;
                    }
                }
                Op::FpOne { rd, rn, kind, dbl } => {
                    let r = if dbl {
                        let v = f64::from_bits(self.vregs[rn as usize] as u64);
                        match kind {
                            0 => v.abs(),
                            1 => -v,
                            _ => v.sqrt(),
                        }
                    } else {
                        let v = f32::from_bits(self.vregs[rn as usize] as u32);
                        (match kind {
                            0 => v.abs(),
                            1 => -v,
                            _ => v.sqrt(),
                        }) as f64
                    };
                    self.vregs[rd as usize] = fp_bits(r, dbl);
                }
                Op::FpCvt { rd, rn, to_dbl } => {
                    self.vregs[rd as usize] = if to_dbl {
                        (f32::from_bits(self.vregs[rn as usize] as u32) as f64).to_bits() as u128
                    } else {
                        (f64::from_bits(self.vregs[rn as usize] as u64) as f32).to_bits() as u128
                    };
                }
                Op::FpImm { rd, bits } => {
                    self.vregs[rd as usize] = u128::from(bits);
                }
                Op::FpMovReg { rd, rn, dbl } => {
                    self.vregs[rd as usize] = if dbl {
                        self.vregs[rn as usize] as u64 as u128
                    } else {
                        self.vregs[rn as usize] as u32 as u128
                    };
                }
                Op::FpSel {
                    rd,
                    rn,
                    rm,
                    cond,
                    dbl,
                } => {
                    let pick = if st.cond_holds(cond) { rn } else { rm };
                    self.vregs[rd as usize] = if dbl {
                        self.vregs[pick as usize] & 0xFFFF_FFFF_FFFF_FFFF
                    } else {
                        self.vregs[pick as usize] & 0xFFFF_FFFF
                    };
                }
                Op::FpFma {
                    rd,
                    rn,
                    rm,
                    ra,
                    dbl,
                    neg,
                    sub,
                } => {
                    let a = fp_read(&self.vregs, ra, dbl);
                    let b = fp_read(&self.vregs, rn, dbl);
                    let c = fp_read(&self.vregs, rm, dbl);
                    let prod = b * c;
                    let mut r = if sub { a - prod } else { a + prod };
                    if neg {
                        r = -r;
                    }
                    self.vregs[rd as usize] = fp_bits(r, dbl);
                }
                Op::FpRint { rd, rn, mode, dbl } => {
                    let f = fp_read(&self.vregs, rn, dbl);
                    let r = fp_round(f, mode);
                    self.vregs[rd as usize] = fp_bits(r, dbl);
                }
                Op::CvtToFp {
                    rd,
                    rn,
                    sf,
                    dbl,
                    unsigned,
                } => {
                    let raw = st.rx(rn);
                    let f: f64 = if sf {
                        if unsigned {
                            raw as f64
                        } else {
                            raw as i64 as f64
                        }
                    } else if unsigned {
                        raw as u32 as f64
                    } else {
                        raw as u32 as i32 as f64
                    };
                    self.vregs[rd as usize] = fp_bits(f, dbl);
                }
                Op::CvtToInt {
                    rd,
                    rn,
                    sf,
                    dbl,
                    unsigned,
                    mode,
                } => {
                    let f = fp_read(&self.vregs, rn, dbl);
                    let val = if f.is_nan() {
                        0u64
                    } else {
                        let t = fp_round(f, mode);
                        if unsigned {
                            let max = if sf { u64::MAX as f64 } else { u32::MAX as f64 };
                            if t <= 0.0 {
                                0
                            } else if t >= max {
                                max as u64
                            } else {
                                t as u64
                            }
                        } else if sf {
                            if t <= i64::MIN as f64 {
                                i64::MIN as u64
                            } else if t >= i64::MAX as f64 {
                                i64::MAX as u64
                            } else {
                                t as i64 as u64
                            }
                        } else if t <= i32::MIN as f64 {
                            i32::MIN as u32 as u64
                        } else if t >= i32::MAX as f64 {
                            i32::MAX as u32 as u64
                        } else {
                            t as i32 as u32 as u64
                        }
                    };
                    st.wx(rd, val, sf);
                }
                Op::FmovGen {
                    rd,
                    rn,
                    to_vec,
                    dbl,
                } => {
                    if to_vec {
                        self.vregs[rd as usize] = if dbl {
                            st.rx(rn) as u128
                        } else {
                            st.rx(rn) as u32 as u128
                        };
                    } else if dbl {
                        st.wx(rd, self.vregs[rn as usize] as u64, true);
                    } else {
                        st.wx(rd, self.vregs[rn as usize] as u32 as u64, false);
                    }
                }
                Op::VecThree {
                    rd,
                    rn,
                    rm,
                    kind,
                    q,
                    size,
                    scalar,
                } => {
                    let a = self.vregs[rn as usize];
                    let b = self.vregs[rm as usize];
                    let dest = self.vregs[rd as usize];
                    self.vregs[rd as usize] = vec_three(a, b, dest, kind, q, size, scalar);
                }
                Op::VecCmpZero {
                    rd,
                    rn,
                    kind,
                    q,
                    size,
                    scalar,
                } => {
                    let a = self.vregs[rn as usize];
                    self.vregs[rd as usize] = vec_cmp_zero(a, kind, q, size, scalar);
                }
                Op::VecShiftImm {
                    rd,
                    rn,
                    opcode,
                    unsigned,
                    scalar,
                    q,
                    esize,
                    shift,
                } => {
                    let src = self.vregs[rn as usize];
                    let dest = self.vregs[rd as usize];
                    self.vregs[rd as usize] =
                        vec_shift_imm(src, dest, opcode, unsigned, scalar, q, esize, shift);
                }
                Op::VecImm { rd, imm, q, rmw } => {
                    let val = match rmw {
                        1 => self.vregs[rd as usize] | imm,
                        2 => self.vregs[rd as usize] & !imm,
                        3 => !imm,
                        _ => imm,
                    };
                    self.vregs[rd as usize] = if q {
                        val
                    } else {
                        val & (u64::MAX as u128)
                    };
                }
                Op::VecMovLane { rd, rn, imm5, sign } => {
                    let (size_bits, idx) = lane_of(imm5, true);
                    let shift = u32::from(idx) * u32::from(size_bits);
                    let mask: u128 = if size_bits == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << size_bits) - 1
                    };
                    let elem = (self.vregs[rn as usize] >> shift) & mask;
                    let value = if sign && size_bits < 64 {
                        let signed =
                            ((elem << (64 - size_bits)) as u64 as i64) >> (64 - size_bits);
                        signed as u64 as u32 as u64
                    } else {
                        elem as u64
                    };
                    st.wx(rd, value, size_bits == 64);
                }
                Op::VecInsGen { rd, rn, imm5 } => {
                    let (size_bits, idx) = lane_of(imm5, false);
                    let shift = u32::from(idx) * u32::from(size_bits);
                    let mask: u128 = if size_bits == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << size_bits) - 1
                    };
                    let elem = (st.rx(rn) as u128) & mask;
                    self.vregs[rd as usize] =
                        (self.vregs[rd as usize] & !(mask << shift)) | (elem << shift);
                }
                Op::VecInsElem {
                    rd,
                    rn,
                    imm5,
                    imm4,
                } => {
                    let (size_bits, dst_idx) = lane_of(imm5, true);
                    let src_idx = match size_bits {
                        8 => imm4,
                        16 => imm4 >> 1,
                        32 => imm4 >> 2,
                        _ => imm4 >> 3,
                    };
                    let mask: u128 = if size_bits == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << size_bits) - 1
                    };
                    let elem = (self.vregs[rn as usize]
                        >> (u32::from(src_idx) * u32::from(size_bits)))
                        & mask;
                    let dshift = u32::from(dst_idx) * u32::from(size_bits);
                    self.vregs[rd as usize] =
                        (self.vregs[rd as usize] & !(mask << dshift)) | (elem << dshift);
                }
                Op::VecDupGen { rd, rn, q, imm5 } => {
                    let (size_bits, _) = lane_of(imm5, true);
                    let mask: u128 = if size_bits == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << size_bits) - 1
                    };
                    let elem = (st.rx(rn) as u128) & mask;
                    self.vregs[rd as usize] = dup_lane(elem, size_bits, q);
                }
                Op::VecDupElem { rd, rn, q, imm5 } => {
                    let (size_bits, idx) = lane_of(imm5, true);
                    let mask: u128 = if size_bits == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << size_bits) - 1
                    };
                    let elem = (self.vregs[rn as usize]
                        >> (u32::from(idx) * u32::from(size_bits)))
                        & mask;
                    self.vregs[rd as usize] = dup_lane(elem, size_bits, q);
                }
                Op::Clrex => {
                    self.monitor = None;
                }
                Op::AtomicLoad { rt, rn, size, excl } => {
                    let addr = st.rx_sp(rn);
                    match mem.read(addr, size) {
                        Ok(v) => {
                            if excl {
                                self.monitor = Some(Monitor {
                                    addr,
                                    size,
                                    lo: v,
                                    hi: 0,
                                });
                            }
                            st.wx(rt, v, size == 8);
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::AtomicStore { rs, rt, rn, size, excl } => {
                    let addr = st.rx_sp(rn);
                    let val = st.rx(rt);
                    if excl {
                        // Monitor is consumed either way, as on
                        // hardware. Success requires the monitored
                        // bytes unchanged since LDXR (see Monitor).
                        let mon = self.monitor.take();
                        let held = mon.is_some_and(|m| {
                            m.addr == addr && m.size == size && m.hi == 0
                        });
                        if !held {
                            st.wx(rs, 1, false);
                        } else {
                            match mem.read(addr, size) {
                                Ok(cur) if cur == mon.unwrap().lo => {
                                    if let Err(e) = mem.write(addr, size, val) {
                                        st.pc = pc;
                                        exit!(e, i, i);
                                    }
                                    st.wx(rs, 0, false);
                                    if let Some(flow) = self.after_store(block, pc, mem) {
                                        st.pc = pc + 4;
                                        exit!(flow, i, i + 1);
                                    }
                                }
                                Ok(_) => st.wx(rs, 1, false),
                                Err(e) => {
                                    st.pc = pc;
                                    exit!(e, i, i);
                                }
                            }
                        }
                    } else {
                        if let Err(e) = mem.write(addr, size, val) {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                        if let Some(flow) = self.after_store(block, pc, mem) {
                            st.pc = pc + 4;
                            exit!(flow, i, i + 1);
                        }
                    }
                }
                Op::AtomicPairLoad { rt, rt2, rn, size } => {
                    let addr = st.rx_sp(rn);
                    let r = mem
                        .read(addr, size)
                        .and_then(|lo| {
                            mem.read(addr.wrapping_add(u64::from(size)), size)
                                .map(|hi| (lo, hi))
                        });
                    match r {
                        Ok((lo, hi)) => {
                            self.monitor = Some(Monitor {
                                addr,
                                size: size * 2,
                                lo,
                                hi,
                            });
                            st.wx(rt, lo, size == 8);
                            st.wx(rt2, hi, size == 8);
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::AtomicPairStore { rs, rt, rt2, rn, size } => {
                    let addr = st.rx_sp(rn);
                    let (vlo, vhi) = (st.rx(rt), st.rx(rt2));
                    let mon = self.monitor.take();
                    let held = mon.is_some_and(|m| m.addr == addr && m.size == size * 2);
                    if !held {
                        st.wx(rs, 1, false);
                    } else {
                        let r = mem.read(addr, size).and_then(|lo| {
                            mem.read(addr.wrapping_add(u64::from(size)), size)
                                .map(|hi| (lo, hi))
                        });
                        match r {
                            Ok((lo, hi)) if lo == mon.unwrap().lo && hi == mon.unwrap().hi => {
                                let w = mem.write(addr, size, vlo).and_then(|_| {
                                    mem.write(addr.wrapping_add(u64::from(size)), size, vhi)
                                });
                                if let Err(e) = w {
                                    st.pc = pc;
                                    exit!(e, i, i);
                                }
                                st.wx(rs, 0, false);
                                if let Some(flow) = self.after_store(block, pc, mem) {
                                    st.pc = pc + 4;
                                    exit!(flow, i, i + 1);
                                }
                            }
                            Ok(_) => st.wx(rs, 1, false),
                            Err(e) => {
                                st.pc = pc;
                                exit!(e, i, i);
                            }
                        }
                    }
                }
                Op::Cas { rs, rt, rn, size } => {
                    let addr = st.rx_sp(rn);
                    let mask = if size == 8 {
                        u64::MAX
                    } else {
                        (1u64 << (u32::from(size) * 8)) - 1
                    };
                    let expected = st.rx(rs) & mask;
                    let newv = st.rx(rt) & mask;
                    match mem.read(addr, size) {
                        Ok(old) => {
                            if old & mask == expected {
                                if let Err(e) = mem.write(addr, size, newv) {
                                    st.pc = pc;
                                    exit!(e, i, i);
                                }
                            }
                            // Interpreter parity: rs gets the old
                            // value zero-extended, even on success.
                            st.wx(rs, old & mask, true);
                            if let Some(flow) = self.after_store(block, pc, mem) {
                                st.pc = pc + 4;
                                exit!(flow, i, i + 1);
                            }
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::CasPair { rs, rt, rn, size } => {
                    let addr = st.rx_sp(rn);
                    let mask = if size == 8 { u64::MAX } else { 0xFFFF_FFFF };
                    let exp = (st.rx(rs) & mask, st.rx(rs.wrapping_add(1)) & mask);
                    let newv = (st.rx(rt) & mask, st.rx(rt.wrapping_add(1)) & mask);
                    let r = mem.read(addr, size).and_then(|lo| {
                        mem.read(addr.wrapping_add(u64::from(size)), size)
                            .map(|hi| (lo, hi))
                    });
                    match r {
                        Ok((lo, hi)) => {
                            if (lo & mask, hi & mask) == exp {
                                let w = mem.write(addr, size, newv.0).and_then(|_| {
                                    mem.write(addr.wrapping_add(u64::from(size)), size, newv.1)
                                });
                                if let Err(e) = w {
                                    st.pc = pc;
                                    exit!(e, i, i);
                                }
                            }
                            st.wx(rs, lo & mask, true);
                            st.wx(rs.wrapping_add(1), hi & mask, true);
                            if let Some(flow) = self.after_store(block, pc, mem) {
                                st.pc = pc + 4;
                                exit!(flow, i, i + 1);
                            }
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::AtomicRmw { rs, rt, rn, size, opc } => {
                    let addr = st.rx_sp(rn);
                    let bits = u32::from(size) * 8;
                    let mask = if bits == 64 {
                        u64::MAX
                    } else {
                        (1u64 << bits) - 1
                    };
                    let operand = st.rx(rs) & mask;
                    match mem.read(addr, size) {
                        Ok(old) => {
                            let sext = |v: u64| -> i64 {
                                if bits == 64 {
                                    v as i64
                                } else {
                                    ((v << (64 - bits)) as i64) >> (64 - bits)
                                }
                            };
                            let newv = match opc {
                                0 => old.wrapping_add(operand),
                                1 => old & !operand,
                                2 => old ^ operand,
                                3 => old | operand,
                                4 => {
                                    if sext(old) >= sext(operand) {
                                        old
                                    } else {
                                        operand
                                    }
                                }
                                5 => {
                                    if sext(old) <= sext(operand) {
                                        old
                                    } else {
                                        operand
                                    }
                                }
                                6 => {
                                    if old >= operand {
                                        old
                                    } else {
                                        operand
                                    }
                                }
                                7 => {
                                    if old <= operand {
                                        old
                                    } else {
                                        operand
                                    }
                                }
                                _ => operand, // SWP
                            } & mask;
                            if let Err(e) = mem.write(addr, size, newv) {
                                st.pc = pc;
                                exit!(e, i, i);
                            }
                            st.wx(rt, old & mask, size == 8);
                            if let Some(flow) = self.after_store(block, pc, mem) {
                                st.pc = pc + 4;
                                exit!(flow, i, i + 1);
                            }
                        }
                        Err(e) => {
                            st.pc = pc;
                            exit!(e, i, i);
                        }
                    }
                }
                Op::Fallback(insn) => {
                    self.stats.fallbacks += 1;
                    *self
                        .fallback_hist
                        .entry(insn & !0x001F_03FF)
                        .or_insert(0) += 1;
                    st.pc = pc;
                    exit!(Exit::Fallback { pc, insn }, i, i);
                }
            }
        }
        // Fell off the end (cap or page boundary): chain onward.
        st.pc = block.end_pc;
        Flow::Next
    }
}

enum Flow {
    Next,
    Exit(Exit),
}

fn shift_val(v: u64, shift: u8, amount: u8, is64: bool) -> u64 {
    let v = if is64 { v } else { u64::from(v as u32) };
    match shift {
        0 => v.wrapping_shl(u32::from(amount)),
        1 => v.wrapping_shr(u32::from(amount)),
        2 => {
            if is64 {
                (v as i64).wrapping_shr(u32::from(amount)) as u64
            } else {
                u64::from((v as u32 as i32).wrapping_shr(u32::from(amount)) as u32)
            }
        }
        _ => {
            if is64 {
                v.rotate_right(u32::from(amount))
            } else {
                u64::from((v as u32).rotate_right(u32::from(amount)))
            }
        }
    }
}

fn logic(a: u64, b: u64, opc: u8) -> u64 {
    match opc {
        0 | 3 => a & b,
        1 => a | b,
        _ => a ^ b,
    }
}

// ---- SIMD/FP execution helpers (batch 2) ----
// All semantics mirror cpu_ext.rs, including where it differs
// from the architecture in observable ways, so differential
// fuzz against the interpreter stays exact.

fn read_vec(mem: &mut impl GuestMem, addr: u64, size: u8) -> Result<u128, Exit> {
    match size {
        16 => {
            let lo = mem.read(addr, 8)?;
            let hi = mem.read(addr.wrapping_add(8), 8)?;
            Ok((lo as u128) | ((hi as u128) << 64))
        }
        s => Ok(mem.read(addr, s)? as u128),
    }
}

fn write_vec(mem: &mut impl GuestMem, addr: u64, size: u8, val: u128) -> Result<(), Exit> {
    match size {
        16 => {
            mem.write(addr, 8, val as u64)?;
            mem.write(addr.wrapping_add(8), 8, (val >> 64) as u64)
        }
        s => mem.write(addr, s, val as u64),
    }
}

fn fp_read(vregs: &[u128; 32], rn: u8, dbl: bool) -> f64 {
    if dbl {
        f64::from_bits(vregs[rn as usize] as u64)
    } else {
        f32::from_bits(vregs[rn as usize] as u32) as f64
    }
}

fn fp_bits(r: f64, dbl: bool) -> u128 {
    if dbl {
        r.to_bits() as u128
    } else {
        (r as f32).to_bits() as u128
    }
}

/// mode: 0=ties-even 1=ceil 2=floor 3=trunc 4=away.
fn fp_round(f: f64, mode: u8) -> f64 {
    match mode {
        0 => f.round_ties_even(),
        1 => f.ceil(),
        2 => f.floor(),
        3 => f.trunc(),
        _ => f.round(),
    }
}

fn sext128(v: u128, bits: u32) -> i128 {
    let shift = 128 - bits;
    ((v << shift) as i128) >> shift
}

/// imm5 lane decoding shared by UMOV/SMOV/INS/DUP: the lowest
/// set bit picks the element size, higher bits the lane index.
/// `d_from_bit3` distinguishes the forms where imm5 bit3 means
/// a 64-bit element (UMOV/DUP/INS-elem) from INS-general, where
/// the interpreter only accepts bit4 for D.
fn lane_of(imm5: u8, d_from_bit3: bool) -> (u8, u8) {
    if imm5 & 1 != 0 {
        (8, imm5 >> 1)
    } else if imm5 & 2 != 0 {
        (16, imm5 >> 2)
    } else if imm5 & 4 != 0 {
        (32, imm5 >> 3)
    } else if d_from_bit3 && imm5 & 8 != 0 {
        (64, imm5 >> 4)
    } else {
        (64, imm5 >> 4)
    }
}

fn dup_lane(elem: u128, size_bits: u8, q: bool) -> u128 {
    let lanes = (if q { 128 } else { 64 }) / u32::from(size_bits);
    let mut out: u128 = 0;
    for lane in 0..lanes {
        out |= elem << (lane * u32::from(size_bits));
    }
    out
}

fn vec_three(a: u128, b: u128, dest: u128, kind: u8, q: bool, size: u8, scalar: bool) -> u128 {
    // Bitwise kinds are whole-register.
    match kind {
        5 => return mask_q(a & b, q),
        6 => return mask_q(a & !b, q),
        7 => return mask_q(a | b, q),
        8 => return mask_q(a | !b, q),
        9 => return mask_q(a ^ b, q),
        10 => return mask_q((a & dest) | (b & !dest), q),
        11 => return mask_q((a & b) | (dest & !b), q),
        12 => return mask_q((a & !b) | (dest & b), q),
        _ => {}
    }
    let esize = 8u32 << size; // element bits
    let lanes = if scalar {
        1
    } else if q {
        128 / esize
    } else {
        64 / esize
    };
    let mask: u128 = if esize == 64 {
        u64::MAX as u128
    } else {
        (1u128 << esize) - 1
    };
    let mut out: u128 = if matches!(kind, 3 | 4) { dest } else { 0 };
    for lane in 0..lanes {
        let shift = lane * esize;
        let ea = (a >> shift) & mask;
        let eb = (b >> shift) & mask;
        let r = match kind {
            0 => ea.wrapping_add(eb) & mask,
            1 => ea.wrapping_sub(eb) & mask,
            2 => ea.wrapping_mul(eb) & mask,
            3 => ((dest >> shift) & mask).wrapping_add(ea.wrapping_mul(eb)) & mask,
            4 => ((dest >> shift) & mask).wrapping_sub(ea.wrapping_mul(eb)) & mask,
            13 => {
                if ea == eb {
                    mask
                } else {
                    0
                }
            }
            14 => {
                if sext128(ea, esize) > sext128(eb, esize) {
                    mask
                } else {
                    0
                }
            }
            15 => {
                if sext128(ea, esize) >= sext128(eb, esize) {
                    mask
                } else {
                    0
                }
            }
            16 => {
                if ea > eb {
                    mask
                } else {
                    0
                }
            }
            17 => {
                if ea >= eb {
                    mask
                } else {
                    0
                }
            }
            18 => {
                if ea & eb != 0 {
                    mask
                } else {
                    0
                }
            }
            19 => sext128(ea, esize).max(sext128(eb, esize)) as u128 & mask,
            20 => ea.max(eb),
            21 => sext128(ea, esize).min(sext128(eb, esize)) as u128 & mask,
            _ => ea.min(eb),
        };
        out = (out & !(mask << shift)) | (r << shift);
    }
    // Scalar and 64-bit-vector forms zero the upper half, as the
    // interpreter does (its q is forced false for scalar).
    if scalar || !q {
        out &= u64::MAX as u128;
    }
    out
}

fn mask_q(v: u128, q: bool) -> u128 {
    if q {
        v
    } else {
        v & (u64::MAX as u128)
    }
}

fn vec_cmp_zero(a: u128, kind: u8, q: bool, size: u8, scalar: bool) -> u128 {
    let esize = 8u32 << size;
    let lanes = if scalar {
        1
    } else if q {
        128 / esize
    } else {
        64 / esize
    };
    let mask: u128 = if esize == 64 {
        u64::MAX as u128
    } else {
        (1u128 << esize) - 1
    };
    let mut out = 0u128;
    for lane in 0..lanes {
        let e = (a >> (lane * esize)) & mask;
        let s = sext128(e, esize);
        let cond = match kind {
            0 => s > 0,
            1 => s >= 0,
            2 => s == 0,
            3 => s <= 0,
            _ => s < 0,
        };
        if cond {
            out |= mask << (lane * esize);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn vec_shift_imm(
    src: u128,
    dest: u128,
    opcode: u8,
    unsigned: bool,
    scalar: bool,
    q: bool,
    esize: u8,
    shift: u8,
) -> u128 {
    let esize = u32::from(esize);
    let shift = u32::from(shift);
    let accumulate = matches!(opcode, 2 | 6);
    let rounding = matches!(opcode, 4 | 6);
    let insert = matches!(opcode, 8 | 10) && unsigned;
    let left = opcode == 10;
    let lanes = if scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize
    };
    let lane_mask: u128 = if esize == 64 {
        u64::MAX as u128
    } else {
        (1u128 << esize) - 1
    };
    let mut out: u128 = if accumulate || insert { dest } else { 0 };
    for lane in 0..lanes {
        let at = lane * esize;
        let elem = (src >> at) & lane_mask;
        let old = (out >> at) & lane_mask;
        let shifted = if left {
            (elem << shift) & lane_mask
        } else if shift >= esize {
            if unsigned || opcode == 8 {
                0
            } else if (elem >> (esize - 1)) & 1 == 1 {
                lane_mask
            } else {
                0
            }
        } else {
            let round_bit = if rounding && shift > 0 {
                1u128 << (shift - 1)
            } else {
                0
            };
            if unsigned || opcode == 8 {
                (elem + round_bit) >> shift
            } else {
                let signed = sext128(elem, esize);
                ((signed + round_bit as i128) >> shift) as u128 & lane_mask
            }
        };
        let merged = if accumulate {
            (old + shifted) & lane_mask
        } else if insert {
            if left {
                shifted | (old & ((1u128 << shift) - 1))
            } else {
                shifted | (old & !(lane_mask >> shift))
            }
        } else {
            shifted
        };
        out = (out & !(lane_mask << at)) | (merged << at);
    }
    if !accumulate && !insert && !scalar && !q {
        out &= u64::MAX as u128;
    }
    out
}
