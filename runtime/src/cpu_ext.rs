use crate::cpu::{Cpu, Pstate, Step};
use crate::memory::GuestMemory;

fn sign_extend_128(v: u128, bits: usize) -> i128 {
    let shift = 128 - bits;
    ((v << shift) as i128) >> shift
}

fn sext(v: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((v << shift) as i64) >> shift
}

/// Decodes ARM64 N:immr:imms logical immediate bitmask.
pub fn decode_bit_masks(n: u32, imms: u32, immr: u32, is64: bool) -> Option<u64> {
    let len_in = (n << 6) | (!imms & 0x3F);
    if len_in == 0 {
        return None;
    }
    let len = 31 - len_in.leading_zeros();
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
    let welem = if s + 1 == 64 {
        u64::MAX
    } else {
        (1u64 << (s + 1)) - 1
    };
    let rotated = if esize == 64 {
        welem.rotate_right(r)
    } else {
        let mask = (1u64 << esize) - 1;
        let rr = r & (esize - 1);
        ((welem >> rr) | (welem << (esize - rr))) & mask
    };
    let width = if is64 { 64 } else { 32 };
    let mut out = 0u64;
    let mut pos = 0u32;
    while pos < width {
        out |= rotated << pos;
        pos += esize;
    }
    if !is64 {
        out &= 0xFFFF_FFFF;
    }
    Some(out)
}

pub fn step_ext(cpu: &mut Cpu, mem: &mut GuestMemory, insn: u32, pc: u64) -> Option<Step> {
    // Prefetch hints (PRFM/PRFUM) do not change architectural state.
    if (insn & 0xFFC0_0000) == 0xF980_0000
        || (insn & 0xFFC0_0000) == 0xF9C0_0000
        || (insn & 0xFFE0_0C00) == 0xF880_0000
        || ((insn & 0xFFE0_FC00) == 0xF8A0_6800)
    {
        return Some(Step::Continue);
    }

    // DC ZVA, Xt (zero 64-byte cache line matching DCZID_EL0 = 4)
    if (insn & 0xFFFF_FFE0) == 0xD50B_7420 {
        let rt = insn & 31;
        let addr = cpu.rx(rt) & !63u64;
        if let Err(e) = mem.write_bytes(addr, &[0u8; 64]) {
            return Some(Step::Fault(e));
        }
        return Some(Step::Continue);
    }

    // Barriers & hints (DMB, DSB, ISB, CLREX, YIELD, WFE, WFI, SEV)
    if insn == 0xD503_251F
        || (insn & 0xFFFF_F01F) == 0xD503_301F
        || (insn & 0xFFFF_F000) == 0xD503_2000
    {
        return Some(Step::Continue);
    }
    // MRS CTR_EL0 / DCZID_EL0 / CNTFRQ_EL0 / CNTVCT_EL0
    match insn & 0xFFFF_FFE0 {
        0xD53B_0020 => {
            cpu.wx(insn & 31, 0x8444_C004, true);
            return Some(Step::Continue);
        }
        0xD53B_00E0 => {
            cpu.wx(insn & 31, 0x0000_0004, true);
            return Some(Step::Continue);
        }
        0xD53B_E000 => {
            cpu.wx(insn & 31, 1_000_000_000, true);
            return Some(Step::Continue);
        }
        0xD53B_E040 => {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            cpu.wx(insn & 31, t, true);
            return Some(Step::Continue);
        }
        _ => {}
    }

    // LDP/STP 32-bit & LDPSW (e.g. LDP W5, W2, [X3, #4] = 0x29408865)
    if (insn & 0x3E00_0000) == 0x2800_0000 && ((insn >> 31) == 0 || ((insn >> 30) & 3) == 1) {
        let opc = (insn >> 30) & 3; // 0=32-bit, 1=LDPSW
        let load = (insn >> 22) & 1 != 0;
        let mode = (insn >> 23) & 3; // 1=post, 2=signed, 3=pre
        if mode >= 1 {
            let imm7 = sext(((insn >> 15) & 0x7F) as u64, 7) << 2;
            let rt2 = (insn >> 10) & 31;
            let rn = (insn >> 5) & 31;
            let rt = insn & 31;
            let base = cpu.rx_sp(rn);
            let addr = if mode == 1 {
                base
            } else {
                base.wrapping_add(imm7 as u64)
            };
            let r = if load {
                match (mem.read_u32(addr), mem.read_u32(addr + 4)) {
                    (Ok(v1), Ok(v2)) => {
                        if opc == 1 {
                            cpu.wx(rt, v1 as i32 as i64 as u64, true);
                            cpu.wx(rt2, v2 as i32 as i64 as u64, true);
                        } else {
                            cpu.wx(rt, v1 as u64, false);
                            cpu.wx(rt2, v2 as u64, false);
                        }
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.write_u32(addr, cpu.rx(rt) as u32)
                    .and_then(|_| mem.write_u32(addr + 4, cpu.rx(rt2) as u32))
            };
            if let Err(e) = r {
                return Some(Step::Fault(e));
            }
            if mode == 1 || mode == 3 {
                cpu.wx_sp(rn, base.wrapping_add(imm7 as u64), true);
            }
            return Some(Step::Continue);
        }
    }

    // CCMP / CCMN (register & immediate, e.g. 0x7a4a1800)
    if (insn & 0x1FE0_0410) == 0x1A40_0000 {
        let is64 = (insn >> 31) != 0;
        let is_sub = (insn >> 30) & 1 != 0; // 1 = CCMP, 0 = CCMN
        let is_imm = (insn >> 11) & 1 != 0;
        let cond = (insn >> 12) & 0xF;
        let rn = (insn >> 5) & 31;
        let rm_or_imm = (insn >> 16) & 31;
        let nzcv = insn & 0xF;
        // Evaluate condition using cpu.pstate
        let p = cpu.pstate;
        let base = match (cond >> 1) & 7 {
            0 => p.z,
            1 => p.c,
            2 => p.n,
            3 => p.v,
            4 => p.c && !p.z,
            5 => p.n == p.v,
            6 => p.n == p.v && !p.z,
            _ => true,
        };
        let holds = if (cond & 1) == 1 && (cond & 0xE) != 0xE {
            !base
        } else {
            base
        };
        if holds {
            let a = if is64 {
                cpu.rx(rn)
            } else {
                cpu.rx(rn) as u32 as u64
            };
            let b = if is_imm {
                rm_or_imm as u64
            } else if is64 {
                cpu.rx(rm_or_imm)
            } else {
                cpu.rx(rm_or_imm) as u32 as u64
            };
            if is64 {
                let rhs = if is_sub { !b } else { b };
                let (r1, c1) = a.overflowing_add(rhs);
                let (res, c2) = r1.overflowing_add(if is_sub { 1 } else { 0 });
                let n = (res as i64) < 0;
                let z = res == 0;
                let v = ((a ^ res) & (rhs ^ res)) >> 63 != 0;
                cpu.pstate = Pstate {
                    n,
                    z,
                    c: c1 || c2,
                    v,
                };
            } else {
                let a32 = a as u32;
                let b32 = b as u32;
                let rhs = if is_sub { !b32 } else { b32 };
                let (r1, c1) = a32.overflowing_add(rhs);
                let (res, c2) = r1.overflowing_add(if is_sub { 1 } else { 0 });
                let n = (res as i32) < 0;
                let z = res == 0;
                let v = ((a32 ^ res) & (rhs ^ res)) >> 31 != 0;
                cpu.pstate = Pstate {
                    n,
                    z,
                    c: c1 || c2,
                    v,
                };
            }
        } else {
            cpu.pstate = Pstate {
                n: (nzcv >> 3) & 1 != 0,
                z: (nzcv >> 2) & 1 != 0,
                c: (nzcv >> 1) & 1 != 0,
                v: nzcv & 1 != 0,
            };
        }
        return Some(Step::Continue);
    }
    // EXTR (32/64)
    if (insn & 0x7FA0_0000) == 0x1380_0000 {
        let is64 = (insn >> 31) != 0;
        let rm = (insn >> 16) & 31;
        let lsb = (insn >> 10) & 63;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let res = if is64 {
            let concat = ((cpu.rx(rn) as u128) << 64) | (cpu.rx(rm) as u128);
            (concat >> lsb) as u64
        } else {
            let concat = ((cpu.rx(rn) as u32 as u64) << 32) | (cpu.rx(rm) as u32 as u64);
            (concat >> (lsb & 31)) as u32 as u64
        };
        cpu.wx(rd, res, is64);
        return Some(Step::Continue);
    }

    // LD1/ST1 1-reg (e.g. LD1 {V1.16B}, [X2] = 0x4c407041), incl. post-index
    // forms (LD1 {V1.16B}, [X2], #16 = 0x4cdf7041; Rm=31 means immediate).
    let ld1_post = (insn & 0xBFC0_F000) == 0x0CC0_7000;
    if ld1_post || (insn & 0xBFBF_F000) == 0x0C40_7000 || (insn & 0xBFBF_F000) == 0x0C00_7000 {
        let q = (insn >> 30) & 1 != 0;
        let load = (insn >> 22) & 1 != 0;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn);
        let r = if load {
            if q {
                match (mem.read_u64(addr), mem.read_u64(addr + 8)) {
                    (Ok(lo), Ok(hi)) => {
                        cpu.v[rt] = (lo as u128) | ((hi as u128) << 64);
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.read_u64(addr).map(|lo| cpu.v[rt] = lo as u128)
            }
        } else if q {
            mem.write_u64(addr, cpu.v[rt] as u64)
                .and_then(|_| mem.write_u64(addr + 8, (cpu.v[rt] >> 64) as u64))
        } else {
            mem.write_u64(addr, cpu.v[rt] as u64)
        };
        if r.is_ok() && ld1_post {
            let rm = (insn >> 16) & 31;
            let amt = if rm == 31 {
                if q {
                    16
                } else {
                    8
                }
            } else {
                cpu.rx(rm)
            };
            cpu.wx_sp(rn, addr.wrapping_add(amt), true);
        }
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }

    // AdvSIMD REV16 / REV32 / REV64 (reverse elements within each block)
    let revk = insn & 0xBF3F_FC00;
    if revk == 0x0E20_0800 || revk == 0x2E20_0800 || revk == 0x0E20_1800 {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 8usize << size;
        let lanes = if q { 128 / esize } else { 64 / esize };
        let elem_mask = (1u128 << esize) - 1;
        let src = cpu.v[rn];
        let mut out = 0u128;
        let block_bits: usize = match revk {
            0x0E20_1800 => 16,
            0x2E20_0800 => 32,
            _ => 64,
        };
        let per = (block_bits / esize).max(1);
        for b in 0..(lanes / per).max(1) {
            for i in 0..per {
                let src_i = b * per + (per - 1 - i);
                if src_i < lanes && i < per {
                    let e = (src >> (src_i * esize)) & elem_mask;
                    out |= e << ((b * per + i) * esize);
                }
            }
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD vector compare: CMGT/CMGE/CMEQ/CMLT/CMLE against #0 and
    // CMGT/CMHI/CMGE/CMHS/CMEQ register-register.
    let cmp_imm = insn & 0xBF3F_FC00;
    if matches!(
        cmp_imm,
        0x0E20_8800 | 0x0E20_9800 | 0x2E20_8800 | 0x2E20_9800 | 0x0E20_A800
    ) {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 8usize << size;
        let lanes = if q { 128 / esize } else { 64 / esize };
        let mask = (1u128 << esize) - 1;
        let src = cpu.v[rn];
        let mut out = 0u128;
        for lane in 0..lanes {
            let e = (src >> (lane * esize)) & mask;
            let s = sign_extend_128(e, esize);
            let cond = match cmp_imm {
                0x0E20_8800 => s > 0,
                0x2E20_8800 => s >= 0,
                0x0E20_9800 | 0x2E20_9800 => s == 0,
                _ => s < 0,
            };
            if cond {
                out |= mask << (lane * esize);
            }
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }
    let cmp_reg = insn & 0xBF20_FC00;
    if matches!(
        cmp_reg,
        0x2E20_8C00 | 0x0E20_8C00 | 0x0E20_3400 | 0x0E20_3C00 | 0x2E20_3400 | 0x2E20_3C00
    ) {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 8usize << size;
        let lanes = if q { 128 / esize } else { 64 / esize };
        let mask = (1u128 << esize) - 1;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut out = 0u128;
        for lane in 0..lanes {
            let ea = (a >> (lane * esize)) & mask;
            let eb = (b >> (lane * esize)) & mask;
            let cond = if cmp_reg == 0x2E20_8C00 {
                ea == eb
            } else if cmp_reg == 0x0E20_8C00 {
                (ea & eb) != 0
            } else if cmp_reg == 0x0E20_3400 || cmp_reg == 0x0E20_3C00 {
                let sa = sign_extend_128(ea, esize);
                let sb = sign_extend_128(eb, esize);
                if cmp_reg == 0x0E20_3400 { sa > sb } else { sa >= sb }
            } else if cmp_reg == 0x2E20_3400 {
                ea > eb
            } else {
                ea >= eb
            };
            if cond {
                out |= mask << (lane * esize);
            }
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD across-lane reductions: UMAXV/UMINV/SMAXV/SMINV,
    // UADDLV/SADDLV, ADDV.
    let red = insn & 0xBF3F_FC00;
    if red == 0x2E30_A800
        || red == 0x2E31_A800
        || red == 0x0E30_A800
        || red == 0x0E31_A800
        || red == 0x2E30_3800
        || red == 0x0E30_3800
        || red == 0x0E31_B800
    {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 8usize << size;
        let lanes = if q { 128 / esize } else { 64 / esize };
        let mask = (1u128 << esize) - 1;
        let v = cpu.v[rn];
        let signed = matches!(red, 0x0E30_A800 | 0x0E31_A800 | 0x0E30_3800);
        let is_min = matches!(red, 0x2E31_A800 | 0x0E31_A800);
        let is_add = matches!(red, 0x2E30_3800 | 0x0E30_3800 | 0x0E31_B800);
        let widen = matches!(red, 0x2E30_3800 | 0x0E30_3800);
        let mut acc: i128 = if is_add {
            0
        } else if is_min {
            i128::MAX
        } else {
            i128::MIN
        };
        for lane in 0..lanes {
            let e = (v >> (lane * esize)) & mask;
            let val: i128 = if signed && !is_add {
                sign_extend_128(e, esize)
            } else if signed {
                if esize == 64 { e as i64 as i128 } else { sign_extend_128(e, esize) }
            } else {
                e as i128
            };
            if is_add {
                acc += val;
            } else if is_min {
                if val < acc { acc = val; }
            } else if val > acc {
                acc = val;
            }
        }
        let out = if is_add {
            if widen { acc as u128 } else { (acc as u128) & mask }
        } else if is_min && acc == i128::MAX {
            0
        } else if !is_add && !is_min && !signed && acc == i128::MIN {
            0
        } else {
            acc as u128 & mask
        };
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD three-same MUL / MLA / MLS (vector integer multiply).
    let vmul = insn & 0xBF20_FC00;
    if vmul == 0x0E20_9C00 || vmul == 0x0E20_9400 || vmul == 0x2E20_9400 {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 1usize << size;
        let lanes = if q { 16 / esize } else { 8 / esize };
        let mask: u128 = (1u128 << (esize * 8)) - 1;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut dest = if vmul == 0x0E20_9C00 { 0 } else { cpu.v[rd] };
        for lane in 0..lanes {
            let sh = lane * esize * 8;
            let ea = (a >> sh) & mask;
            let eb = (b >> sh) & mask;
            let prod = (ea.wrapping_mul(eb)) & mask;
            let v = match vmul {
                0x0E20_9C00 => prod,
                0x0E20_9400 => ((dest >> sh) & mask).wrapping_add(prod) & mask,
                _ => ((dest >> sh) & mask).wrapping_sub(prod) & mask,
            };
            dest = (dest & !(mask << sh)) | ((v & mask) << sh);
        }
        cpu.v[rd] = if q { dest } else { dest & u64::MAX as u128 };
        return Some(Step::Continue);
    }

    // AdvSIMD long multiply (wide): UMULL/SMULL, UMLAL/SMLAL, UMLSL/SMLSL.
    let longmul = insn & 0xBF20_FC00;
    if matches!(
        longmul,
        0x0E20_8000
            | 0x0E20_A000
            | 0x0E20_C000
            | 0x2E20_8000
            | 0x2E20_A000
            | 0x2E20_C000
    ) {
        let hi = (insn >> 30) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src_bits = 8usize << size;
        let dst_bits = src_bits * 2;
        let count = 64 / src_bits;
        let op = (insn >> 12) & 0xF; // 8=MLA, A=MLS, C=MUL
        let src_off = if hi { 64 } else { 0 };
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut dest = if op == 0xC { 0u128 } else { cpu.v[rd] };
        if op == 0xC {
            dest = 0;
        }
        for lane in 0..count {
            let ea = (a >> (src_off + lane * src_bits)) & ((1u128 << src_bits) - 1);
            let eb = (b >> (src_off + lane * src_bits)) & ((1u128 << src_bits) - 1);
            let (va, vb) = if unsigned {
                (ea as i128, eb as i128)
            } else {
                (
                    sign_extend_128(ea, src_bits),
                    sign_extend_128(eb, src_bits),
                )
            };
            let prod = va * vb;
            let shift = lane * dst_bits;
            let mask = (1u128 << dst_bits) - 1;
            let old = (dest >> shift) & mask;
            let newv = match op {
                0x8 => (old as i128 + prod) as u128,
                0xA => (old as i128 - prod) as u128,
                _ => prod as u128,
            };
            dest = (dest & !(mask << shift)) | ((newv & mask) << shift);
        }
        cpu.v[rd] = dest;
        return Some(Step::Continue);
    }

    // AdvSIMD narrowing: XTN/XTN2, SQXTN/2, UQXTN/2, SQXTUN/2.
    // Bases after masking away Q (bit30), size (bits23-22), rn, rd:
    let narrow = insn & 0xBF3F_FC00;
    if narrow == 0x0E21_2800
        || narrow == 0x0E21_4800
        || narrow == 0x2E21_4800
        || narrow == 0x2E21_2800
    {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let dst_bits = 8usize << size; // 8, 16, 32
        let src_bits = dst_bits * 2; // 16, 32, 64
        let count = 64 / dst_bits; // narrowed elements from 128-bit source
        let src = cpu.v[rn];
        let mut result: u128 = 0;
        for lane in 0..count {
            let elem = (src >> (lane * src_bits)) & ((1u128 << src_bits) - 1);
            let out = match narrow {
                0x0E21_2800 => elem & ((1u128 << dst_bits) - 1), // XTN
                0x0E21_4800 => {
                    // SQXTN: signed src -> signed dst clamp
                    let v = sign_extend_128(elem, src_bits);
                    let lo = -(1i128 << (dst_bits - 1));
                    let hi = (1i128 << (dst_bits - 1)) - 1;
                    (v.clamp(lo, hi) as u128) & ((1u128 << dst_bits) - 1)
                }
                0x2E21_4800 => {
                    // UQXTN: unsigned src -> unsigned dst clamp
                    let max = (1u128 << dst_bits) - 1;
                    elem.min(max)
                }
                _ => {
                    // SQXTUN: signed src -> unsigned dst clamp
                    let v = sign_extend_128(elem, src_bits);
                    let max = (1i128 << dst_bits) - 1;
                    (v.clamp(0, max) as u128) & ((1u128 << dst_bits) - 1)
                }
            };
            let dst_lane = if q { count + lane } else { lane };
            result |= out << (dst_lane * dst_bits);
        }
        if q {
            let keep = (1u128 << (count * dst_bits)) - 1;
            cpu.v[rd] = (cpu.v[rd] & keep) | result;
        } else {
            cpu.v[rd] = result;
        }
        return Some(Step::Continue);
    }

    // AdvSIMD three-same ADD/SUB (e.g. ADD V30.2D, V31.2D, V30.2D = 0x4efe87fe)
    let three_same = insn & 0xBF20_FC00;
    if three_same == 0x0E20_8400 || three_same == 0x2E20_8400 {
        let is_sub = three_same == 0x2E20_8400;
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 1usize << size;
        let lanes = if q { 16 / esize } else { 8 / esize };
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut out = [0u8; 16];
        for lane in 0..lanes {
            let shift = lane * esize * 8;
            let mask: u128 = if esize == 8 { u128::MAX } else { (1u128 << (esize * 8)) - 1 };
            let av = (a >> shift) & mask;
            let bv = (b >> shift) & mask;
            let r = if is_sub {
                av.wrapping_sub(bv) & mask
            } else {
                av.wrapping_add(bv) & mask
            };
            let bytes = r.to_le_bytes();
            out[lane * esize..(lane + 1) * esize]
                .copy_from_slice(&bytes[..esize]);
        }
        cpu.v[rd] = if q { u128::from_le_bytes(out) } else { u64::from_le_bytes(out[..8].try_into().unwrap()) as u128 };
        return Some(Step::Continue);
    }

    // LD1-4 / ST1-4 (multiple structures): e.g. LD1 {V1.16B, V2.16B}, [X1]
    // = 0x4c40a021, the wide load glibc's memcpy opens with. bits15-12
    // pick structures x registers (1010:1x2, 0110:1x3, 0010:1x4, 1000:2x2,
    // 0100:3x3, 0000:4x4); bit22 load, bit23 post-index (Rm=31 immediate,
    // else register). LDn deinterleaves by n, STn interleaves.
    if (insn & 0xBF00_0000) == 0x0C00_0000 {
        let (structs, regs): (usize, usize) = match (insn >> 12) & 0xF {
            0b1010 => (1, 2),
            0b0110 => (1, 3),
            0b0010 => (1, 4),
            0b1000 => (2, 2),
            0b0100 => (3, 3),
            0b0000 => (4, 4),
            _ => (0, 0),
        };
        if regs > 0 {
            let q = (insn >> 30) & 1 != 0;
            let load = (insn >> 22) & 1 != 0;
            let post = (insn >> 23) & 1 != 0;
            let rm = (insn >> 16) & 31;
            let esize: usize = 8 << ((insn >> 10) & 3);
            let rn = (insn >> 5) & 31;
            let rt = (insn & 31) as usize;
            let vec_bytes: usize = if q { 16 } else { 8 };
            let lanes = vec_bytes * 8 / esize;
            let total = regs * vec_bytes;
            let addr = cpu.rx_sp(rn);
            // Gather the whole block first: destination registers may be
            // the sources of the deinterleave, and memory may alias Rn.
            let mut block = [0u8; 64];
            let r = if load {
                let mut at = 0usize;
                let mut res: Result<(), crate::memory::MemError> = Ok(());
                while at < total && res.is_ok() {
                    res = mem
                        .read_u64(addr + at as u64)
                        .map(|v| block[at..at + 8].copy_from_slice(&v.to_le_bytes()));
                    at += 8;
                }
                res
            } else {
                for s in 0..regs {
                    let src = cpu.v[(rt + s) % 32];
                    let bytes = src.to_le_bytes();
                    for lane in 0..lanes {
                        // LD1 packs whole registers back to back; LDn
                        // (n>1) interleaves its structs element-wise.
                        let pos = if structs == 1 {
                            s * lanes + lane
                        } else {
                            lane * structs + s
                        };
                        let dst = pos * esize / 8;
                        let src_at = lane * esize / 8;
                        let n = esize / 8;
                        block[dst..dst + n].copy_from_slice(&bytes[src_at..src_at + n]);
                    }
                }
                let mut at = 0usize;
                let mut res: Result<(), crate::memory::MemError> = Ok(());
                while at < total && res.is_ok() {
                    let v = u64::from_le_bytes(block[at..at + 8].try_into().unwrap());
                    res = mem.write_u64(addr + at as u64, v);
                    at += 8;
                }
                res
            };
            if let Err(e) = r {
                return Some(Step::Fault(e));
            }
            if load {
                for s in 0..regs {
                    let mut out = [0u8; 16];
                    for lane in 0..lanes {
                        let pos = if structs == 1 {
                            s * lanes + lane
                        } else {
                            lane * structs + s
                        };
                        let src_at = pos * esize / 8;
                        let dst_at = lane * esize / 8;
                        let n = esize / 8;
                        out[dst_at..dst_at + n].copy_from_slice(&block[src_at..src_at + n]);
                    }
                    cpu.v[(rt + s) % 32] = u128::from_le_bytes(out);
                }
            }
            if post {
                let amt = if rm == 31 { total as u64 } else { cpu.rx(rm) };
                cpu.wx_sp(rn, addr.wrapping_add(amt), true);
            }
            return Some(Step::Continue);
        }
    }

    // LD1R/LD2R/LD3R/LD4R (load one structure and replicate it): e.g.
    // LD1R {V31.2D}, [X0] = 0x4d40cc1f, which glibc reaches for in printf
    // paths. bits15-12 = 1100 is 1 or 2 registers (bit21 adds one),
    // 1110 is 3 or 4; bits11-10 pick the element size (B/H/S/D). Each
    // 8/16-byte piece is filled with its element replicated.
    let rep_form = insn & 0xBF00_F000;
    if (rep_form == 0x0D00_C000 || rep_form == 0x0D00_E000) && (insn >> 22) & 1 != 0 {
        let q = (insn >> 30) & 1 != 0;
        let post = (insn >> 23) & 1 != 0;
        let double = (insn >> 21) & 1 != 0;
        let base_regs = if (insn >> 13) & 1 != 0 { 3 } else { 1 };
        let nregs = base_regs + usize::from(double);
        let esize: usize = 1 << ((insn >> 10) & 3);
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let rm = (insn >> 16) & 31;
        let addr = cpu.rx_sp(rn);
        let total = nregs * esize;
        let elems = match mem.read_bytes(addr, total) {
            Ok(b) => b,
            Err(e) => return Some(Step::Fault(e)),
        };
        let vec_bytes = if q { 16 } else { 8 };
        for r in 0..nregs {
            let elem = &elems[r * esize..(r + 1) * esize];
            let mut out = [0u8; 16];
            let mut at = 0;
            while at < vec_bytes {
                out[at..at + esize].copy_from_slice(elem);
                at += esize;
            }
            cpu.v[(rt + r) % 32] = u128::from_le_bytes(out);
        }
        if post {
            let amt = if rm == 31 { total as u64 } else { cpu.rx(rm) };
            cpu.wx_sp(rn, addr.wrapping_add(amt), true);
        }
        return Some(Step::Continue);
    }

    // LD1/ST1 single .D[Q] (e.g. LD1 {V31.D}[1], [X2] = 0x4d40845f)
    if (insn & 0xBFFF_FC00) == 0x0D40_8400 {
        let idx = ((insn >> 30) & 1) as u32;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn);
        match mem.read_u64(addr) {
            Ok(v) => {
                if idx == 0 {
                    cpu.v[rt] = (cpu.v[rt] & !0xFFFF_FFFF_FFFF_FFFFu128) | (v as u128);
                } else {
                    cpu.v[rt] = (cpu.v[rt] & 0xFFFF_FFFF_FFFF_FFFFu128) | ((v as u128) << 64);
                }
                return Some(Step::Continue);
            }
            Err(e) => return Some(Step::Fault(e)),
        }
    }
    if (insn & 0xBFFF_FC00) == 0x0D00_8400 {
        let idx = ((insn >> 30) & 1) as u32;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn);
        let val = if idx == 0 {
            cpu.v[rt] as u64
        } else {
            (cpu.v[rt] >> 64) as u64
        };
        return Some(match mem.write_u64(addr, val) {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }

    // FCSEL (scalar FP conditional select).
    if insn & 0xFFA0_0C00 == 0x1E20_0C00 {
        let dbl = (insn >> 22) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let cond = (insn >> 12) & 0xF;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let pick = if cpu.cond_holds(cond) { rn } else { rm };
        if dbl {
            cpu.v[rd] = cpu.v[pick] & 0xFFFF_FFFF_FFFF_FFFF;
        } else {
            cpu.v[rd] = cpu.v[pick] & 0xFFFF_FFFF;
        }
        return Some(Step::Continue);
    }

    // FMOV (immediate): e.g. FMOV D31, #1.0 = 0x1e6e101f. The 8-bit
    // immediate is VFPExpandImm.
    if insn & 0xFFA0_1FE0 == 0x1E20_1000 {
        let dbl = (insn >> 22) & 1 != 0;
        let rd = (insn & 31) as usize;
        let imm8 = ((insn >> 13) & 0xFF) as u32;
        let sign = ((imm8 >> 7) & 1) as u64;
        let b = (imm8 >> 6) & 1;
        let cd = ((imm8 >> 4) & 3) as u64;
        let frac = (imm8 & 0xF) as u64;
        if dbl {
            let exp = (((b ^ 1) as u64) << 10)
                | (if b != 0 { 0xFFu64 << 2 } else { 0 })
                | cd;
            let bits = (sign << 63) | (exp << 52) | (frac << 48);
            cpu.v[rd] = bits as u128;
        } else {
            let exp = (((b ^ 1) as u64) << 7)
                | (if b != 0 { 0x1Fu64 << 2 } else { 0 })
                | cd;
            let bits = (sign << 31) | (exp << 23) | (frac << 19);
            cpu.v[rd] = bits as u128;
        }
        return Some(Step::Continue);
    }

    // Scalar FP fused multiply-add family: FMADD/FMSUB/FNMADD/FNMSUB.
    let fm = insn & 0x7F20_8000;
    if fm == 0x1F00_0000 || fm == 0x1F00_8000 || fm == 0x1F20_0000 || fm == 0x1F20_8000 {
        let dbl = (insn >> 22) & 1 != 0;
        let neg = (insn >> 21) & 1 != 0;
        let sub = (insn >> 15) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let ra = ((insn >> 10) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let (a, b, c) = if dbl {
            (
                f64::from_bits(cpu.v[ra] as u64),
                f64::from_bits(cpu.v[rn] as u64),
                f64::from_bits(cpu.v[rm] as u64),
            )
        } else {
            (
                f32::from_bits(cpu.v[ra] as u32) as f64,
                f32::from_bits(cpu.v[rn] as u32) as f64,
                f32::from_bits(cpu.v[rm] as u32) as f64,
            )
        };
        let prod = b * c;
        let mut r = if sub { a - prod } else { a + prod };
        if neg {
            r = -r;
        }
        cpu.v[rd] = if dbl {
            r.to_bits() as u128
        } else {
            (r as f32).to_bits() as u128
        };
        return Some(Step::Continue);
    }

    // SCALAR FP compare (FCMP/FCMPE): sets NZCV for the following
    // conditional branches/cselects.
    if insn & 0x7FA0_FC00 == 0x1E20_2000 {
        let dbl = (insn >> 22) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let (a, b) = if dbl {
            (
                f64::from_bits(cpu.v[rn] as u64),
                f64::from_bits(cpu.v[rm] as u64),
            )
        } else {
            (
                f32::from_bits(cpu.v[rn] as u32) as f64,
                f32::from_bits(cpu.v[rm] as u32) as f64,
            )
        };
        cpu.pstate = if a.is_nan() || b.is_nan() {
            crate::cpu::Pstate { n: false, z: false, c: true, v: true }
        } else if a == b {
            crate::cpu::Pstate { n: false, z: true, c: true, v: false }
        } else if a < b {
            crate::cpu::Pstate { n: true, z: false, c: false, v: false }
        } else {
            crate::cpu::Pstate { n: false, z: false, c: true, v: false }
        };
        return Some(Step::Continue);
    }

    // Scalar FP two-source arithmetic: FADD/FSUB/FMUL/FDIV/FMAX/FMIN.
    let fop = insn & 0x7FA0_FC00;
    let binop = match fop {
        0x1E20_2800 => Some(0),
        0x1E20_3800 => Some(1),
        0x1E20_0800 => Some(2),
        0x1E20_1800 => Some(3),
        0x1E20_4800 => Some(4),
        0x1E20_5800 => Some(5),
        _ => None,
    };
    if let Some(op) = binop {
        let dbl = (insn >> 22) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = if dbl {
            f64::from_bits(cpu.v[rn] as u64)
        } else {
            f32::from_bits(cpu.v[rn] as u32) as f64
        };
        let b = if dbl {
            f64::from_bits(cpu.v[rm] as u64)
        } else {
            f32::from_bits(cpu.v[rm] as u32) as f64
        };
        let r = match op {
            0 => a + b,
            1 => a - b,
            2 => a * b,
            3 => a / b,
            4 => a.max(b),
            _ => a.min(b),
        };
        cpu.v[rd] = if dbl {
            r.to_bits() as u128
        } else {
            (r as f32).to_bits() as u128
        };
        return Some(Step::Continue);
    }
    // Scalar FP one-source: FABS/FNEG/FSQRT/FCVT.
    match insn & 0x7FBF_FC00 {
        0x1E20_C000 | 0x1E21_4000 | 0x1E21_C000 => {
            let dbl = (insn >> 22) & 1 != 0;
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let r = if dbl {
                let v = f64::from_bits(cpu.v[rn] as u64);
                match insn & 0x7FBF_FC00 {
                    0x1E20_C000 => v.abs(),
                    0x1E21_4000 => -v,
                    _ => v.sqrt(),
                }
            } else {
                let v = f32::from_bits(cpu.v[rn] as u32);
                (match insn & 0x7FBF_FC00 {
                    0x1E20_C000 => v.abs(),
                    0x1E21_4000 => -v,
                    _ => v.sqrt(),
                }) as f64
            };
            cpu.v[rd] = if dbl {
                r.to_bits() as u128
            } else {
                (r as f32).to_bits() as u128
            };
            return Some(Step::Continue);
        }
        0x1E22_C000 => {
            // FCVT d, s
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let v = f32::from_bits(cpu.v[rn] as u32) as f64;
            cpu.v[rd] = v.to_bits() as u128;
            return Some(Step::Continue);
        }
        0x1E22_4000 => {
            // FCVT s, d
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let v = f64::from_bits(cpu.v[rn] as u64) as f32;
            cpu.v[rd] = v.to_bits() as u128;
            return Some(Step::Continue);
        }
        _ => {}
    }

    // Scalar FRINT* (round-to-integer codes, used by printf/sort in
    // glibc): N nearest-even, P +inf, M -inf, Z toward zero, A away.
    let frint = insn & 0xFFBF_FC00;
    if frint == 0x1E24_4000
        || frint == 0x1E24_C000
        || frint == 0x1E25_4000
        || frint == 0x1E25_C000
        || frint == 0x1E26_4000
        || frint == 0x1E27_4000
        || frint == 0x1E27_C000
    {
        let dbl = (insn >> 22) & 1 != 0;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let f = if dbl {
            f64::from_bits(cpu.v[rn] as u64)
        } else {
            f32::from_bits(cpu.v[rn] as u32) as f64
        };
        let r = match frint {
            0x1E24_4000 => f.round_ties_even(),
            0x1E24_C000 => f.ceil(),
            0x1E25_4000 => f.floor(),
            0x1E25_C000 => f.trunc(),
            0x1E26_4000 => f.round(),
            _ => f.round_ties_even(),
        };
        cpu.v[rd] = if dbl {
            r.to_bits() as u128
        } else {
            (r as f32).to_bits() as u128
        };
        return Some(Step::Continue);
    }

    // AdvSIMD scalar/vector integer <-> float conversions that take a
    // vector register source (e.g. UCVTF D0, D28 = 0x7e61db80 used by
    // coreutils sort and apt).
    let vcvt = insn & 0xEF3F_FC00;
    if vcvt == 0x6E21_D800
        || vcvt == 0x4E21_D800
        || vcvt == 0x4E21_B800
        || vcvt == 0x6E21_B800
    {
        let scalar = (insn >> 28) & 1 != 0;
        let is64 = (insn >> 22) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let to_int = vcvt == 0x4E21_B800 || vcvt == 0x6E21_B800;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let lanes = if scalar {
            1
        } else if is64 {
            2
        } else {
            4
        };
        let esize = if is64 { 64 } else { 32 };
        let mask: u128 = if is64 { u64::MAX as u128 } else { u32::MAX as u128 };
        let mut out: u128 = 0;
        for lane in 0..lanes {
            let shift = lane * esize;
            let elem = (cpu.v[rn] >> shift) & mask;
            let res_elem: u128 = if !to_int {
                let f: f64 = if is64 {
                    if unsigned { elem as u64 as f64 } else { elem as u64 as i64 as f64 }
                } else if unsigned {
                    elem as u32 as f64
                } else {
                    elem as u32 as i32 as f64
                };
                if is64 { f.to_bits() as u128 } else { (f as f32).to_bits() as u128 }
            } else {
                let f: f64 = if is64 {
                    f64::from_bits(elem as u64)
                } else {
                    f32::from_bits(elem as u32) as f64
                };
                let t = if f.is_nan() { 0.0 } else { f.trunc() };
                let v = if unsigned {
                    let max = if is64 { u64::MAX as f64 } else { u32::MAX as f64 };
                    if t <= 0.0 { 0u64 } else if t >= max { max as u64 } else { t as u64 }
                } else if is64 {
                    if t <= i64::MIN as f64 {
                        i64::MIN as u64
                    } else if t >= i64::MAX as f64 {
                        i64::MAX as u64
                    } else {
                        (t as i64) as u64
                    }
                } else if t <= i32::MIN as f64 {
                    (i32::MIN as u32) as u64
                } else if t >= i32::MAX as f64 {
                    (i32::MAX as u32) as u64
                } else {
                    (t as i32 as u32) as u64
                };
                v as u128 & mask
            };
            out |= (res_elem & mask) << shift;
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // Scalar integer <-> float conversions that glibc's string code
    // (grep, find) uses: UCvTF/SvTF (x/w -> s/d) and FCVTZS/FCVTZU (s/d -> w/x).
    let conv = insn & 0x7FBF_FC00;
    if conv == 0x1E22_0000 || conv == 0x1E23_0000 {
        let sf = (insn >> 31) & 1 != 0;
        let dest_d = (insn >> 22) & 1 != 0;
        let unsigned = conv == 0x1E23_0000;
        let rn = ((insn >> 5) & 31) as u32;
        let rd = insn & 31;
        let raw = cpu.rx(rn);
        let f: f64 = if sf {
            if unsigned { raw as f64 } else { (raw as i64) as f64 }
        } else if unsigned {
            (raw as u32) as f64
        } else {
            (raw as u32 as i32) as f64
        };
        cpu.v[rd as usize] = if dest_d {
            f.to_bits() as u128
        } else {
            (f as f32).to_bits() as u128
        };
        return Some(Step::Continue);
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
        let sf = (insn >> 31) & 1 != 0;
        let src_d = (insn >> 22) & 1 != 0;
        let unsigned = conv & 1 != 0;
        let rn = ((insn >> 5) & 31) as u32;
        let rd = insn & 31;
        let raw = cpu.v[rn as usize];
        let f: f64 = if src_d {
            f64::from_bits(raw as u64)
        } else {
            f32::from_bits(raw as u32) as f64
        };
        let val = if f.is_nan() {
            0u64
        } else {
            let t = match conv & !1 {
                0x1E20_0000 => f.round_ties_even(),
                0x1E28_0000 => f.ceil(),
                0x1E30_0000 => f.floor(),
                0x1E24_0000 => f.round(),
                _ => f.trunc(),
            };
            if unsigned {
                let max = if sf { u64::MAX as f64 } else { u32::MAX as f64 };
                if t <= 0.0 { 0 } else if t >= max { max as u64 } else { t as u64 }
            } else if sf {
                if t <= i64::MIN as f64 {
                    i64::MIN as u64
                } else if t >= i64::MAX as f64 {
                    i64::MAX as u64
                } else {
                    (t as i64) as u64
                }
            } else if t <= i32::MIN as f64 {
                (i32::MIN as u32) as u64
            } else if t >= i32::MAX as f64 {
                (i32::MAX as u32) as u64
            } else {
                (t as i32 as u32) as u64
            }
        };
        cpu.wx(rd, val, sf);
        return Some(Step::Continue);
    }

    // FMOV (register D/S, e.g. FMOV D31, D30 = 0x1e6043df)
    if (insn & 0xFFFF_FC00) == 0x1E60_4000 {
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        cpu.v[rd] = cpu.v[rn] as u64 as u128;
        return Some(Step::Continue);
    }
    if (insn & 0xFFFF_FC00) == 0x1E20_4000 {
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        cpu.v[rd] = cpu.v[rn] as u32 as u128;
        return Some(Step::Continue);
    }
    // FMOV (general <-> FP 32/64-bit)
    match insn & 0xFFFF_FC00 {
        0x9E67_0000 => {
            cpu.v[(insn & 31) as usize] = cpu.rx((insn >> 5) & 31) as u128;
            return Some(Step::Continue);
        }
        0x9E66_0000 => {
            cpu.wx(insn & 31, cpu.v[((insn >> 5) & 31) as usize] as u64, true);
            return Some(Step::Continue);
        }
        0x1E27_0000 => {
            cpu.v[(insn & 31) as usize] = cpu.rx((insn >> 5) & 31) as u32 as u128;
            return Some(Step::Continue);
        }
        0x1E26_0000 => {
            cpu.wx(
                insn & 31,
                cpu.v[((insn >> 5) & 31) as usize] as u32 as u64,
                false,
            );
            return Some(Step::Continue);
        }
        _ => {}
    }

    // UMOV / SMOV (SIMD lane -> general): e.g. MOV W1, V31.S[2] = 0x0e143fe1,
    // MOV X0, V0.D[1] = 0x4e183c00. imm5's lowest set bit picks the element
    // size (B/H/S/D), the remaining high bits are the lane index. U=1 sign-extends.
    if (insn & 0x9FE0_FC00) == 0x0E00_3C00 {
        let sign_extend = (insn >> 29) & 1 != 0;
        let imm5 = (insn >> 16) & 0x1F;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = insn & 31;
        let src = cpu.v[rn];
        let (size_bits, idx) = if imm5 & 1 != 0 {
            (8, imm5 >> 1)
        } else if imm5 & 2 != 0 {
            (16, imm5 >> 2)
        } else if imm5 & 4 != 0 {
            (32, imm5 >> 3)
        } else if imm5 & 8 != 0 {
            (64, imm5 >> 4)
        } else if imm5 & 16 != 0 {
            (64, imm5 >> 4)
        } else {
            return None;
        };
        let shift = idx * size_bits;
        let mask: u128 = if size_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << size_bits) - 1
        };
        let elem = (src >> shift) & mask;
        let value = if sign_extend && size_bits < 64 {
            let signed = (elem << (64 - size_bits)) as u64 as i64 >> (64 - size_bits);
            signed as u64 as u32 as u64
        } else {
            elem as u64
        };
        cpu.wx(rd, value, size_bits == 64);
        return Some(Step::Continue);
    }

    // INS (general -> SIMD lane): e.g. MOV V0.S[1], W1 = 0x4e0c1c20,
    // MOV V0.D[1], X1 = 0x4e181c20. Same imm5 size/index decoding as UMOV.
    if (insn & 0x9FE0_FC00) == 0x0E00_1C00 && (insn >> 29) & 1 == 0 {
        let imm5 = (insn >> 16) & 0x1F;
        let rn = (insn >> 5) & 31;
        let rd = (insn & 31) as usize;
        let src = cpu.rx(rn);
        let (size_bits, idx) = if imm5 & 1 != 0 {
            (8, imm5 >> 1)
        } else if imm5 & 2 != 0 {
            (16, imm5 >> 2)
        } else if imm5 & 4 != 0 {
            (32, imm5 >> 3)
        } else if imm5 & 16 != 0 {
            (64, imm5 >> 4)
        } else {
            return None;
        };
        let shift = idx * size_bits;
        let mask: u128 = if size_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << size_bits) - 1
        };
        let elem = (src as u128) & mask;
        cpu.v[rd] = (cpu.v[rd] & !(mask << shift)) | (elem << shift);
        return Some(Step::Continue);
    }

    // INS (element -> element): e.g. MOV V30.D[1], V27.D[0] = 0x6e18077e.
    // imm5 picks the size and the destination lane (the UMOV scheme);
    // imm4 (bits 14-11) picks the source lane in the same scheme.
    // U=1 distinguishes it from DUP (element), whose mask this shares.
    // bit21 is 0 in the copy class (three-same shifts like USHL have it
    // set and share this mask space otherwise).
    if (insn & 0xBF20_8400) == 0x2E00_0400 {
        let imm5 = (insn >> 16) & 0x1F;
        let imm4 = (insn >> 11) & 0xF;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let (size_bits, dst_idx, src_idx) = if imm5 & 1 != 0 {
            (8, imm5 >> 1, imm4)
        } else if imm5 & 2 != 0 {
            (16, imm5 >> 2, imm4 >> 1)
        } else if imm5 & 4 != 0 {
            (32, imm5 >> 3, imm4 >> 2)
        } else if imm5 & 8 != 0 {
            (64, imm5 >> 4, imm4 >> 3)
        } else {
            return None;
        };
        let mask: u128 = if size_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << size_bits) - 1
        };
        let elem = (cpu.v[rn] >> (src_idx * size_bits)) & mask;
        cpu.v[rd] =
            (cpu.v[rd] & !(mask << (dst_idx * size_bits))) | (elem << (dst_idx * size_bits));
        return Some(Step::Continue);
    }

    // DUP (general): e.g. DUP V0.16B, W1 = 0x4e010c20
    if (insn & 0xBFE0_FC00) == 0x0E00_0C00 {
        let q = (insn >> 30) & 1 != 0;
        let imm5 = (insn >> 16) & 0x1F;
        let rn = (insn >> 5) & 31;
        let rd = (insn & 31) as usize;
        let src = cpu.rx(rn);
        let bytes = if q { 16 } else { 8 };
        let mut out = [0u8; 16];
        if (imm5 & 1) != 0 {
            let b = src as u8;
            for i in 0..bytes {
                out[i] = b;
            }
        } else if (imm5 & 2) != 0 {
            let h = (src as u16).to_le_bytes();
            for i in (0..bytes).step_by(2) {
                out[i..i + 2].copy_from_slice(&h);
            }
        } else if (imm5 & 4) != 0 {
            let w = (src as u32).to_le_bytes();
            for i in (0..bytes).step_by(4) {
                out[i..i + 4].copy_from_slice(&w);
            }
        } else if (imm5 & 8) != 0 {
            let d = src.to_le_bytes();
            for i in (0..bytes).step_by(8) {
                out[i..i + 8].copy_from_slice(&d);
            }
        } else {
            return None;
        }
        cpu.v[rd] = u128::from_le_bytes(out);
        return Some(Step::Continue);
    }

    // DUP (element -> vector): e.g. DUP V29.2D, V26.D[0] = 0x4e08075d, the
    // broadcast glibc's SIMD memset opens with. Same imm5 size/index
    // decoding as UMOV; the chosen lane replicates across the
    // destination arrangement (16 bytes with Q, else 8).
    if (insn & 0x9FE0_FC00) == 0x0E00_0400 {
        let q = (insn >> 30) & 1 != 0;
        let imm5 = (insn >> 16) & 0x1F;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src = cpu.v[rn];
        let (size_bits, idx) = if imm5 & 1 != 0 {
            (8, imm5 >> 1)
        } else if imm5 & 2 != 0 {
            (16, imm5 >> 2)
        } else if imm5 & 4 != 0 {
            (32, imm5 >> 3)
        } else if imm5 & 8 != 0 {
            (64, imm5 >> 4)
        } else {
            return None;
        };
        let shift = idx * size_bits;
        let mask: u128 = if size_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << size_bits) - 1
        };
        let elem = (src >> shift) & mask;
        let lanes = (if q { 128 } else { 64 }) / size_bits;
        let mut out: u128 = 0;
        for lane in 0..lanes {
            out |= elem << (lane * size_bits);
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD shift left long by immediate: SSHLL/USHLL (and SSHLL2/USHLL2
    // share the Q bit, which selects the high half of the source).
    if (insn & 0xDF00_FC00) == 0x0F00_A400 {
        let q = (insn >> 30) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let imm7 = (insn >> 16) & 0x7F;
        let src_bits = if imm7 >= 32 {
            32usize
        } else if imm7 >= 16 {
            16
        } else {
            8
        };
        let shift = imm7 as usize - src_bits;
        let dst_bits = src_bits * 2;
        let lanes = 64 / src_bits;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src_off = if q { 64 } else { 0 };
        let src = cpu.v[rn];
        let mut out: u128 = 0;
        let src_mask = (1u128 << src_bits) - 1;
        for lane in 0..lanes {
            let elem = (src >> (src_off + lane * src_bits)) & src_mask;
            let wide: u128 = if unsigned {
                elem
            } else {
                sign_extend_128(elem, src_bits) as u128
            };
            let value = (wide << shift) & ((1u128 << dst_bits) - 1);
            out |= value << (lane * dst_bits);
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // SIMD shift right by immediate (SSHR/USHR and the accumulating
    // SSRA/USRA), vector and scalar forms: e.g. USHR D30, D27, #8 =
    // 0x7f78077e (the scalar form glibc's memset uses), USHR V30.4S,
    // V27.4S, #8 = 0x6f38077e. bit28 selects scalar, bit29 unsigned
    // (logical; clear is arithmetic), bit12 accumulate. immh:immb is
    // (2*esize - shift); immh's highest set bit picks the element size.
    // immh == 0 is not a shift at all: the same mask space holds MOVI
    // (handled below), so an immh of 0 must fall through, not return.
    if (insn & 0x8F80_FC00) == 0x0F00_0400 && (insn >> 19) & 0xF != 0 {
        let q = (insn >> 30) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let immh = (insn >> 19) & 0xF;
        let imm7 = (insn >> 16) & 0x7F;
        let accumulate = (insn >> 12) & 1 != 0;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize: u32 = if immh & 8 != 0 {
            64
        } else if immh & 4 != 0 {
            32
        } else if immh & 2 != 0 {
            16
        } else {
            8
        };
        let shift = 2 * esize - imm7;
        let src = cpu.v[rn];
        let lanes = if scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let lane_mask: u128 = (1u128 << esize) - 1;
        let mut out: u128 = if accumulate { cpu.v[rd] } else { 0 };
        for lane in 0..lanes {
            let at = lane * esize;
            let elem = (src >> at) & lane_mask;
            let shifted = if shift >= esize {
                // Shifting a lane by its full width: logical gives 0,
                // arithmetic gives the sign bit replicated.
                if unsigned {
                    0
                } else if (elem >> (esize - 1)) & 1 == 1 {
                    lane_mask
                } else {
                    0
                }
            } else if unsigned {
                elem >> shift
            } else {
                // Arithmetic shift within the lane: sign-extend first.
                let signed = match esize {
                    8 => elem as u8 as i8 as i64,
                    16 => elem as u16 as i16 as i64,
                    32 => elem as u32 as i32 as i64,
                    _ => elem as u64 as i64,
                };
                (signed >> shift) as u64 as u128 & lane_mask
            };
            let merged = if accumulate {
                (((out >> at) & lane_mask) + shifted) & lane_mask
            } else {
                shifted
            };
            out = (out & !(lane_mask << at)) | (merged << at);
        }
        if !accumulate && !scalar && !q {
            out &= u64::MAX as u128;
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // SIMD CMEQ (zero): e.g. cmeq v2.16b, v1.16b, #0 (0x4e209822)
    if (insn & 0xBF3F_FC00) == 0x0E20_9800 {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let mut res = 0u128;
        let bytes = if q { 16 } else { 8 };
        match size {
            0 => {
                for i in 0..bytes {
                    if ((a >> (i * 8)) as u8) == 0 {
                        res |= 0xFFu128 << (i * 8);
                    }
                }
            }
            1 => {
                for i in 0..(bytes / 2) {
                    if ((a >> (i * 16)) as u16) == 0 {
                        res |= 0xFFFFu128 << (i * 16);
                    }
                }
            }
            2 => {
                for i in 0..(bytes / 4) {
                    if ((a >> (i * 32)) as u32) == 0 {
                        res |= 0xFFFF_FFFFu128 << (i * 32);
                    }
                }
            }
            3 => {
                if !q {
                    return None;
                }
                for i in 0..2 {
                    if ((a >> (i * 64)) as u64) == 0 {
                        res |= (u64::MAX as u128) << (i * 64);
                    }
                }
            }
            _ => return None,
        }
        cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
        return Some(Step::Continue);
    }
    // SIMD CMEQ (register): e.g. cmeq v3.16b, v1.16b, v0.16b (0x6e208c23)
    if (insn & 0xBF20_FC00) == 0x2E20_8C00 {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut res = 0u128;
        let bytes = if q { 16 } else { 8 };
        match size {
            0 => {
                for i in 0..bytes {
                    if ((a >> (i * 8)) as u8) == ((b >> (i * 8)) as u8) {
                        res |= 0xFFu128 << (i * 8);
                    }
                }
            }
            1 => {
                for i in 0..(bytes / 2) {
                    if ((a >> (i * 16)) as u16) == ((b >> (i * 16)) as u16) {
                        res |= 0xFFFFu128 << (i * 16);
                    }
                }
            }
            2 => {
                for i in 0..(bytes / 4) {
                    if ((a >> (i * 32)) as u32) == ((b >> (i * 32)) as u32) {
                        res |= 0xFFFF_FFFFu128 << (i * 32);
                    }
                }
            }
            3 => {
                if !q {
                    return None;
                }
                for i in 0..2 {
                    if ((a >> (i * 64)) as u64) == ((b >> (i * 64)) as u64) {
                        res |= (u64::MAX as u128) << (i * 64);
                    }
                }
            }
            _ => return None,
        }
        cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
        return Some(Step::Continue);
    }
    // SIMD CMHS (register): e.g. cmhs v2.16b, v3.16b, v1.16b (0x6e213c62)
    if (insn & 0xBF20_FC00) == 0x2E20_3C00 {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut res = 0u128;
        let bytes = if q { 16 } else { 8 };
        match size {
            0 => {
                for i in 0..bytes {
                    if ((a >> (i * 8)) as u8) >= ((b >> (i * 8)) as u8) {
                        res |= 0xFFu128 << (i * 8);
                    }
                }
            }
            1 => {
                for i in 0..(bytes / 2) {
                    if ((a >> (i * 16)) as u16) >= ((b >> (i * 16)) as u16) {
                        res |= 0xFFFFu128 << (i * 16);
                    }
                }
            }
            2 => {
                for i in 0..(bytes / 4) {
                    if ((a >> (i * 32)) as u32) >= ((b >> (i * 32)) as u32) {
                        res |= 0xFFFF_FFFFu128 << (i * 32);
                    }
                }
            }
            3 => {
                if !q {
                    return None;
                }
                for i in 0..2 {
                    if ((a >> (i * 64)) as u64) >= ((b >> (i * 64)) as u64) {
                        res |= (u64::MAX as u128) << (i * 64);
                    }
                }
            }
            _ => return None,
        }
        cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
        return Some(Step::Continue);
    }
    // SIMD pairwise ADDP/SMAXP/UMAXP/SMINP/UMINP (register): low half of the
    // destination is the pairwise op over Rn pairs, high half over Rm pairs.
    // e.g. addp v5.16b, v2.16b, v2.16b (0x4e22bc45), umaxp (0x6e22a445).
    {
        let key = insn & 0xBF20_FC00;
        #[derive(Clone, Copy, PartialEq)]
        enum PairOp {
            Add,
            SMax,
            UMax,
            SMin,
            UMin,
        }
        let pair_op = match key {
            0x0E20_BC00 => Some(PairOp::Add),
            0x0E20_A400 => Some(PairOp::SMax),
            0x2E20_A400 => Some(PairOp::UMax),
            0x0E20_AC00 => Some(PairOp::SMin),
            0x2E20_AC00 => Some(PairOp::UMin),
            _ => None,
        };
        if let Some(op) = pair_op {
            let q = (insn >> 30) & 1 != 0;
            let size = (insn >> 22) & 3;
            let rm = ((insn >> 16) & 31) as usize;
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let a = cpu.v[rn];
            let b = cpu.v[rm];
            let ebits = 8u32 << size;
            let total = if q { 128 } else { 64 };
            let lanes = total / ebits;
            let half = lanes / 2;
            let emask: u128 = if ebits >= 128 {
                u128::MAX
            } else {
                (1u128 << ebits) - 1
            };
            let lane = |v: u128, i: u32| -> u128 { (v >> (i * ebits)) & emask };
            let sext = |x: u128| -> i128 { ((x << (128 - ebits)) as i128) >> (128 - ebits) };
            let apply = |x: u128, y: u128| -> u128 {
                match op {
                    PairOp::Add => x.wrapping_add(y) & emask,
                    PairOp::UMax => x.max(y),
                    PairOp::UMin => x.min(y),
                    PairOp::SMax => (sext(x).max(sext(y)) as u128) & emask,
                    PairOp::SMin => (sext(x).min(sext(y)) as u128) & emask,
                }
            };
            let mut res = 0u128;
            for i in 0..half {
                let lo = apply(lane(a, 2 * i), lane(a, 2 * i + 1));
                let hi = apply(lane(b, 2 * i), lane(b, 2 * i + 1));
                res |= lo << (i * ebits);
                res |= hi << ((half + i) * ebits);
            }
            cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
            return Some(Step::Continue);
        }
    }
    // SIMD EXT (extract): result bytes are a window over Rn||Rm concatenation.
    if (insn & 0xBF20_8000) == 0x2E00_0000 {
        let q = (insn >> 30) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let imm4 = ((insn >> 11) & 0xF) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let nbytes = if q { 16 } else { 8 };
        let mut res = 0u128;
        for i in 0..nbytes {
            let idx = imm4 + i;
            let byte = if idx < 16 {
                (cpu.v[rn] >> (idx * 8)) & 0xFF
            } else {
                (cpu.v[rm] >> ((idx - 16) * 8)) & 0xFF
            };
            res |= byte << (i * 8);
        }
        cpu.v[rd] = res;
        return Some(Step::Continue);
    }
    // SIMD SHRN / SHRN2: e.g. shrn v5.8b, v2.8h, #0x4 (0x0f0c8445)
    if (insn & 0xBF80_FC00) == 0x0F00_8400 {
        let q = (insn >> 30) & 1 != 0;
        let immh = (insn >> 19) & 0xF;
        let immhb = (insn >> 16) & 0x7F;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let mut lo = 0u64;
        if immh == 1 {
            let sh = 16 - immhb;
            for i in 0..8 {
                lo |= ((((a >> (i * 16)) as u16) >> sh) as u8 as u64) << (i * 8);
            }
        } else if (immh & 0xE) == 2 {
            let sh = 32 - immhb;
            for i in 0..4 {
                lo |= ((((a >> (i * 32)) as u32) >> sh) as u16 as u64) << (i * 16);
            }
        } else if (immh & 0xC) == 4 {
            let sh = 64 - immhb;
            for i in 0..2 {
                lo |= ((((a >> (i * 64)) as u64) >> sh) as u32 as u64) << (i * 32);
            }
        } else {
            return None;
        }
        cpu.v[rd] = if q {
            (cpu.v[rd] & (u64::MAX as u128)) | ((lo as u128) << 64)
        } else {
            lo as u128
        };
        return Some(Step::Continue);
    }

    // SIMD basics: MOVI (e.g. MOVI v31.16b, #0 = 0x4f00041f)
    if (insn & 0x9FF8_0400) == 0x0F00_0400 {
        let q = (insn >> 30) & 1 != 0;
        let op = (insn >> 29) & 1;
        let cmode = (insn >> 12) & 0xF;
        let abc = (insn >> 16) & 7;
        let defgh = (insn >> 5) & 0x1F;
        let imm8 = ((abc << 5) | defgh) as u8;
        let rd = (insn & 31) as usize;
        let val: u128 = if cmode == 0xE && op == 0 {
            u128::from_ne_bytes([imm8; 16])
        } else if cmode == 0xE && op == 1 {
            let mut v = 0u64;
            for i in 0..8 {
                if ((imm8 >> i) & 1) != 0 {
                    v |= 0xFFu64 << (i * 8);
                }
            }
            (v as u128) | ((v as u128) << 64)
        } else if (cmode & 0x9) == 0x0 && op == 0 {
            let shift = ((cmode >> 1) & 3) * 8;
            let w = (imm8 as u32) << shift;
            (w as u128) | ((w as u128) << 32) | ((w as u128) << 64) | ((w as u128) << 96)
        } else if (cmode & 0x9) == 0x0 && op == 1 {
            let shift = ((cmode >> 1) & 3) * 8;
            let w = !((imm8 as u32) << shift);
            (w as u128) | ((w as u128) << 32) | ((w as u128) << 64) | ((w as u128) << 96)
        } else {
            u128::from_ne_bytes([imm8; 16])
        };
        cpu.v[rd] = if q { val } else { val & (u64::MAX as u128) };
        return Some(Step::Continue);
    }
    // SIMD LDR / STR (unscaled / pre / post, imm9): Q/D/S/H/B
    // bit21 == 0 distinguishes imm9 from the register-offset form below.
    if (insn & 0x3F20_0000) == 0x3C00_0000 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm9 = sext(((insn >> 12) & 0x1FF) as u64, 9);
        let mode = (insn >> 10) & 3;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let base = cpu.rx_sp(rn);
        let addr = if mode == 1 {
            base
        } else {
            base.wrapping_add(imm9 as u64)
        };
        let r = if opc >= 2 {
            let load = opc == 3;
            if load {
                match (mem.read_u64(addr), mem.read_u64(addr + 8)) {
                    (Ok(lo), Ok(hi)) => {
                        cpu.v[rt] = (lo as u128) | ((hi as u128) << 64);
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.write_u64(addr, cpu.v[rt] as u64)
                    .and_then(|_| mem.write_u64(addr + 8, (cpu.v[rt] >> 64) as u64))
            }
        } else {
            let load = opc == 1;
            if load {
                match size {
                    0 => mem.read_u8(addr).map(|v| cpu.v[rt] = v as u128),
                    1 => mem.read_u16(addr).map(|v| cpu.v[rt] = v as u128),
                    2 => mem.read_u32(addr).map(|v| cpu.v[rt] = v as u128),
                    _ => mem.read_u64(addr).map(|v| cpu.v[rt] = v as u128),
                }
            } else {
                match size {
                    0 => mem.write_u8(addr, cpu.v[rt] as u8),
                    1 => mem.write_u16(addr, cpu.v[rt] as u16),
                    2 => mem.write_u32(addr, cpu.v[rt] as u32),
                    _ => mem.write_u64(addr, cpu.v[rt] as u64),
                }
            }
        };
        if let Err(e) = r {
            return Some(Step::Fault(e));
        }
        if mode == 1 || mode == 3 {
            cpu.wx_sp(rn, base.wrapping_add(imm9 as u64), true);
        }
        return Some(Step::Continue);
    }
    // SIMD LDR / STR register offset: Q/D/S/H/B
    if (insn & 0x3F20_0C00) == 0x3C20_0800 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let rm = (insn >> 16) & 31;
        let opt = (insn >> 13) & 7;
        let s_bit = (insn >> 12) & 1 != 0;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let mut idx = cpu.rx(rm);
        idx = match opt {
            2 => idx as u32 as u64,
            3 => idx,
            6 => idx as i32 as i64 as u64,
            _ => return None,
        };
        if s_bit {
            idx = idx.wrapping_shl(if opc >= 2 { 4 } else { size });
        }
        let addr = cpu.rx_sp(rn).wrapping_add(idx);
        let r = if opc >= 2 {
            let load = opc == 3;
            if load {
                match (mem.read_u64(addr), mem.read_u64(addr + 8)) {
                    (Ok(lo), Ok(hi)) => {
                        cpu.v[rt] = (lo as u128) | ((hi as u128) << 64);
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.write_u64(addr, cpu.v[rt] as u64)
                    .and_then(|_| mem.write_u64(addr + 8, (cpu.v[rt] >> 64) as u64))
            }
        } else {
            let load = opc == 1;
            if load {
                match size {
                    0 => mem.read_u8(addr).map(|v| cpu.v[rt] = v as u128),
                    1 => mem.read_u16(addr).map(|v| cpu.v[rt] = v as u128),
                    2 => mem.read_u32(addr).map(|v| cpu.v[rt] = v as u128),
                    _ => mem.read_u64(addr).map(|v| cpu.v[rt] = v as u128),
                }
            } else {
                match size {
                    0 => mem.write_u8(addr, cpu.v[rt] as u8),
                    1 => mem.write_u16(addr, cpu.v[rt] as u16),
                    2 => mem.write_u32(addr, cpu.v[rt] as u32),
                    _ => mem.write_u64(addr, cpu.v[rt] as u64),
                }
            }
        };
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }
    // SIMD LDR / STR Q (128-bit) and D (64-bit) unsigned imm
    if (insn & 0x3F00_0000) == 0x3D00_0000 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm12 = ((insn >> 10) & 0xFFF) as u64;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        if opc >= 2 {
            let load = opc == 3;
            let addr = cpu.rx_sp(rn).wrapping_add(imm12 << 4);
            let r = if load {
                match (mem.read_u64(addr), mem.read_u64(addr + 8)) {
                    (Ok(lo), Ok(hi)) => {
                        cpu.v[rt] = (lo as u128) | ((hi as u128) << 64);
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.write_u64(addr, cpu.v[rt] as u64)
                    .and_then(|_| mem.write_u64(addr + 8, (cpu.v[rt] >> 64) as u64))
            };
            return Some(match r {
                Ok(()) => Step::Continue,
                Err(e) => Step::Fault(e),
            });
        } else {
            let load = opc == 1;
            let addr = cpu.rx_sp(rn).wrapping_add(imm12 << size);
            let r = if load {
                match size {
                    0 => mem.read_u8(addr).map(|v| cpu.v[rt] = v as u128),
                    1 => mem.read_u16(addr).map(|v| cpu.v[rt] = v as u128),
                    2 => mem.read_u32(addr).map(|v| cpu.v[rt] = v as u128),
                    _ => mem.read_u64(addr).map(|v| cpu.v[rt] = v as u128),
                }
            } else {
                match size {
                    0 => mem.write_u8(addr, cpu.v[rt] as u8),
                    1 => mem.write_u16(addr, cpu.v[rt] as u16),
                    2 => mem.write_u32(addr, cpu.v[rt] as u32),
                    _ => mem.write_u64(addr, cpu.v[rt] as u64),
                }
            };
            return Some(match r {
                Ok(()) => Step::Continue,
                Err(e) => Step::Fault(e),
            });
        }
    }
    // SIMD STP/LDP D (64-bit: 0x6c../0x6d..) and S (32-bit: 0x2c../0x2d..)
    if (insn & 0x3E00_0000) == 0x2C00_0000 {
        let opc = (insn >> 30) & 3;
        let load = (insn >> 22) & 1 != 0;
        let mode = (insn >> 23) & 3;
        if opc <= 1 && mode >= 1 {
            let scale = if opc == 1 { 3 } else { 2 };
            let step = 1u64 << scale;
            let imm7 = sext(((insn >> 15) & 0x7F) as u64, 7) << scale;
            let rt2 = ((insn >> 10) & 31) as usize;
            let rn = (insn >> 5) & 31;
            let rt = (insn & 31) as usize;
            let base = cpu.rx_sp(rn);
            let addr = if mode == 1 {
                base
            } else {
                base.wrapping_add(imm7 as u64)
            };
            let r = if load {
                if opc == 1 {
                    match (mem.read_u64(addr), mem.read_u64(addr + step)) {
                        (Ok(a), Ok(b)) => {
                            cpu.v[rt] = a as u128;
                            cpu.v[rt2] = b as u128;
                            Ok(())
                        }
                        (Err(e), _) | (_, Err(e)) => Err(e),
                    }
                } else {
                    match (mem.read_u32(addr), mem.read_u32(addr + step)) {
                        (Ok(a), Ok(b)) => {
                            cpu.v[rt] = a as u128;
                            cpu.v[rt2] = b as u128;
                            Ok(())
                        }
                        (Err(e), _) | (_, Err(e)) => Err(e),
                    }
                }
            } else if opc == 1 {
                mem.write_u64(addr, cpu.v[rt] as u64)
                    .and_then(|_| mem.write_u64(addr + step, cpu.v[rt2] as u64))
            } else {
                mem.write_u32(addr, cpu.v[rt] as u32)
                    .and_then(|_| mem.write_u32(addr + step, cpu.v[rt2] as u32))
            };
            if let Err(e) = r {
                return Some(Step::Fault(e));
            }
            if mode == 1 || mode == 3 {
                cpu.wx_sp(rn, base.wrapping_add(imm7 as u64), true);
            }
            return Some(Step::Continue);
        }
    }

    // SIMD STP / LDP Q (128-bit)
    if (insn & 0xFE00_0000) == 0xAC00_0000 {
        let load = (insn >> 22) & 1 != 0;
        let mode = (insn >> 23) & 3;
        let imm7 = sext(((insn >> 15) & 0x7F) as u64, 7) << 4;
        let rt2 = ((insn >> 10) & 31) as usize;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let base = cpu.rx_sp(rn);
        let addr = if mode == 1 {
            base
        } else {
            base.wrapping_add(imm7 as u64)
        };
        let r = if load {
            match (
                mem.read_u64(addr),
                mem.read_u64(addr + 8),
                mem.read_u64(addr + 16),
                mem.read_u64(addr + 24),
            ) {
                (Ok(a), Ok(b), Ok(c), Ok(d)) => {
                    cpu.v[rt] = (a as u128) | ((b as u128) << 64);
                    cpu.v[rt2] = (c as u128) | ((d as u128) << 64);
                    Ok(())
                }
                _ => Err(crate::memory::MemError::Unmapped(addr)),
            }
        } else {
            mem.write_u64(addr, cpu.v[rt] as u64)
                .and_then(|_| mem.write_u64(addr + 8, (cpu.v[rt] >> 64) as u64))
                .and_then(|_| mem.write_u64(addr + 16, cpu.v[rt2] as u64))
                .and_then(|_| mem.write_u64(addr + 24, (cpu.v[rt2] >> 64) as u64))
        };
        if let Err(e) = r {
            return Some(Step::Fault(e));
        }
        if mode == 1 || mode == 3 {
            cpu.wx_sp(rn, base.wrapping_add(imm7 as u64), true);
        }
        return Some(Step::Continue);
    }
    // SIMD ADDHN/SUBHN/RADDHN/RSUBHN (narrowing, Q=0 forms emitted by compilers)
    if (insn & 0x1F20_DC00) == 0x0E20_4000 {
        let u = (insn >> 29) & 1 != 0;
        let sub = (insn >> 13) & 1 != 0;
        let rounding = u;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        if size == 3 || (insn >> 30) & 1 != 0 {
            return None;
        }
        let se = 16u32 << size; // source element bits
        let de = se / 2; // destination element bits
        let lanes = 64 / de;
        let smask: u128 = if se >= 128 {
            u128::MAX
        } else {
            (1u128 << se) - 1
        };
        let dmask: u128 = (1u128 << de) - 1;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let mut res: u128 = 0;
        for i in 0..lanes {
            let av = (a >> (i * se)) & smask;
            let bv = (b >> (i * se)) & smask;
            let lane: u128 = if rounding {
                let sext = |v: u128| -> i128 {
                    let s = v << (128 - se);
                    (s as i128) >> (128 - se)
                };
                let t = if sub {
                    sext(av) - sext(bv)
                } else {
                    sext(av) + sext(bv)
                };
                let shift = se - de;
                ((t + (1i128 << (shift - 1))) >> shift) as u128
            } else if sub {
                (av.wrapping_sub(bv)) >> (se - de)
            } else {
                (av.wrapping_add(bv)) >> (se - de)
            };
            res |= (lane & dmask) << (i * de);
        }
        cpu.v[rd] = res;
        return Some(Step::Continue);
    }
    // SIMD shift left by register (SSHL/USHL): e.g. USHL V29.2D, V29.2D,
    // V25.2D = 0x6ef947bd. Each lane's shift amount is the signed value
    // in the matching lane of the second operand: negative means shift
    // right (logical for USHL, arithmetic for SSHL).
    if (insn & 0x9F20_FC00) == 0x0E20_4400 {
        let q = (insn >> 30) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let size_bits: u32 = 8 << ((insn >> 22) & 3);
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let lanes = (if q { 128 } else { 64 }) / size_bits;
        let lane_mask: u128 = (1u128 << size_bits) - 1;
        let mut out: u128 = 0;
        for lane in 0..lanes {
            let at = lane * size_bits;
            let elem = (a >> at) & lane_mask;
            let raw = ((b >> at) & lane_mask) as u64;
            let amt = match size_bits {
                8 => raw as u8 as i8 as i32,
                16 => raw as u16 as i16 as i32,
                32 => raw as u32 as i32,
                _ => raw as i64 as i32,
            };
            let shifted = if amt >= 0 {
                if (amt as u32) < size_bits {
                    (elem << amt as u32) & lane_mask
                } else {
                    0
                }
            } else if unsigned {
                elem >> (-amt) as u32
            } else {
                let signed = match size_bits {
                    8 => elem as u8 as i8 as i64,
                    16 => elem as u16 as i16 as i64,
                    32 => elem as u32 as i32 as i64,
                    _ => elem as u64 as i64,
                };
                if -amt >= size_bits as i32 {
                    if signed < 0 {
                        lane_mask
                    } else {
                        0
                    }
                } else {
                    (signed >> (-amt)) as u64 as u128 & lane_mask
                }
            };
            out |= shifted << at;
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // SIMD permute (UZP1/2, TRN1/2, ZIP1/2): e.g. UZP1 V31.4S, V31.4S,
    // V29.4S = 0x4e9d1bff, emitted by glibc's SIMD memset. bits14-12
    // select the operation (1/5/2/6/3/7); the rest of the family space
    // with those bits falls through to later handlers.
    if (insn & 0x9F20_8C00) == 0x0E00_0800 && matches!((insn >> 12) & 7, 1 | 2 | 3 | 5 | 6 | 7) {
        let q = (insn >> 30) & 1 != 0;
        let size_bits: u32 = 8 << ((insn >> 22) & 3);
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let op = (insn >> 12) & 7;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let lanes = (if q { 128 } else { 64 }) / size_bits;
        let lane_mask: u128 = (1u128 << size_bits) - 1;
        let lane_of = |v: u128, i: u32| (v >> (i * size_bits)) & lane_mask;
        let mut out: u128 = 0;
        let mut put = |i: u32, val: u128| {
            out |= val << (i * size_bits);
        };
        let half = lanes / 2;
        match op {
            // UZP1: even lanes of each operand, concatenated.
            1 => {
                for i in 0..half {
                    put(i, lane_of(a, 2 * i));
                    put(half + i, lane_of(b, 2 * i));
                }
            }
            // UZP2: odd lanes.
            5 => {
                for i in 0..half {
                    put(i, lane_of(a, 2 * i + 1));
                    put(half + i, lane_of(b, 2 * i + 1));
                }
            }
            // ZIP1: interleave the low halves.
            3 => {
                for i in 0..half {
                    put(2 * i, lane_of(a, i));
                    put(2 * i + 1, lane_of(b, i));
                }
            }
            // ZIP2: interleave the high halves.
            7 => {
                for i in 0..half {
                    put(2 * i, lane_of(a, half + i));
                    put(2 * i + 1, lane_of(b, half + i));
                }
            }
            // TRN1: first lanes of each pair, interleaved.
            2 => {
                for i in 0..half {
                    put(2 * i, lane_of(a, 2 * i));
                    put(2 * i + 1, lane_of(b, 2 * i));
                }
            }
            // TRN2: second lanes of each pair, interleaved.
            _ => {
                for i in 0..half {
                    put(2 * i, lane_of(a, 2 * i + 1));
                    put(2 * i + 1, lane_of(b, 2 * i + 1));
                }
            }
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // SIMD bitwise ORR/AND/EOR/BIC 8B/16B
    if (insn & 0x9F20_FC00) == 0x0E20_1C00 {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a = cpu.v[rn];
        let b = cpu.v[rm];
        let res = match (u, size) {
            (0, 0) => a & b,
            (0, 1) => a & !b,
            (0, 2) => a | b,
            (0, 3) => a | !b,
            (1, 0) => a ^ b,
            (1, 1) => (a & cpu.v[rd]) | (b & !cpu.v[rd]), // BSL
            (1, 2) => (a & b) | (cpu.v[rd] & !b),         // BIT
            (1, 3) => (a & !b) | (cpu.v[rd] & b),         // BIF
            _ => return None,
        };
        cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
        return Some(Step::Continue);
    }

    // Add/sub extended register (e.g. ADD X0, X3, W0, UXTW #3 = 0x8b204c60)
    if (insn & 0x1F20_0000) == 0x0B20_0000 {
        let is64 = (insn >> 31) != 0;
        let sub = (insn >> 30) & 1 != 0;
        let set_flags = (insn >> 29) & 1 != 0;
        let rm = (insn >> 16) & 31;
        let option = (insn >> 13) & 7;
        let imm3 = (insn >> 10) & 7;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let raw_m = cpu.rx(rm);
        let ext = match option {
            0 => raw_m as u8 as u64,
            1 => raw_m as u16 as u64,
            2 => raw_m as u32 as u64,
            3 => raw_m,
            4 => raw_m as i8 as i64 as u64,
            5 => raw_m as i16 as i64 as u64,
            6 => raw_m as i32 as i64 as u64,
            _ => raw_m,
        }
        .wrapping_shl(imm3);
        let a = cpu.rx_sp(rn);
        let res = if sub {
            a.wrapping_sub(ext)
        } else {
            a.wrapping_add(ext)
        };
        if set_flags {
            let rhs = if sub { !ext } else { ext };
            let (r1, c1) = if is64 {
                a.overflowing_add(rhs)
            } else {
                let (x, c) = (a as u32).overflowing_add(rhs as u32);
                (x as u64, c)
            };
            let (rr, c2) = if is64 {
                r1.overflowing_add(if sub { 1 } else { 0 })
            } else {
                let (x, c) = (r1 as u32).overflowing_add(if sub { 1 } else { 0 });
                (x as u64, c)
            };
            let n = if is64 {
                (rr as i64) < 0
            } else {
                (rr as i32) < 0
            };
            let z = if is64 { rr == 0 } else { (rr as u32) == 0 };
            let v = if is64 {
                ((a ^ rr) & (rhs ^ rr)) >> 63 != 0
            } else {
                (((a as u32) ^ (rr as u32)) & ((rhs as u32) ^ (rr as u32))) >> 31 != 0
            };
            cpu.pstate = Pstate {
                n,
                z,
                c: c1 || c2,
                v,
            };
            cpu.wx(rd, rr, is64);
        } else {
            cpu.wx_sp(rd, res, is64);
        }
        return Some(Step::Continue);
    }

    // Logical immediate (AND/ORR/EOR/ANDS)
    if (insn & 0x1F80_0000) == 0x1200_0000 {
        let is64 = (insn >> 31) != 0;
        let opc = (insn >> 29) & 3;
        let n = (insn >> 22) & 1;
        let immr = (insn >> 16) & 63;
        let imms = (insn >> 10) & 63;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let imm = decode_bit_masks(n, imms, immr, is64)?;
        let a = cpu.rx(rn);
        let res = match opc {
            0 | 3 => a & imm,
            1 => a | imm,
            2 => a ^ imm,
            _ => unreachable!(),
        };
        if opc == 3 {
            let n_f = if is64 {
                (res as i64) < 0
            } else {
                (res as i32) < 0
            };
            let z_f = if is64 { res == 0 } else { (res as u32) == 0 };
            cpu.pstate = Pstate {
                n: n_f,
                z: z_f,
                c: false,
                v: false,
            };
            cpu.wx(rd, res, is64);
        } else {
            cpu.wx_sp(rd, res, is64);
        }
        return Some(Step::Continue);
    }

    // Bitfield (SBFM / BFM / UBFM)
    if (insn & 0x1F80_0000) == 0x1300_0000 {
        let is64 = (insn >> 31) != 0;
        let opc = (insn >> 29) & 3;
        let immr = (insn >> 16) & 63;
        let imms = (insn >> 10) & 63;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let width = if is64 { 64u32 } else { 32u32 };
        let src = if is64 {
            cpu.rx(rn)
        } else {
            cpu.rx(rn) as u32 as u64
        };
        let dst = if opc == 1 {
            if is64 {
                cpu.rx(rd)
            } else {
                cpu.rx(rd) as u32 as u64
            }
        } else {
            0
        };
        let res = if imms >= immr {
            let len = imms - immr + 1;
            let mask = if len == 64 {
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
            let shift = width - immr;
            let len = imms + 1;
            let mask = if len == 64 {
                u64::MAX
            } else {
                (1u64 << len) - 1
            };
            let mut val = (src & mask) << shift;
            if opc == 0 {
                let top = ((src >> imms) & 1) != 0;
                if top {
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
                val |= dst & !(mask << shift);
            }
            val
        };
        cpu.wx(rd, res, is64);
        return Some(Step::Continue);
    }

    // Data-processing 2-source (UDIV, SDIV, LSLV, LSRV, ASRV, RORV)
    if (insn & 0x5FE0_0000) == 0x1AC0_0000 {
        let is64 = (insn >> 31) != 0;
        let op = (insn >> 10) & 0x3F;
        let rm = (insn >> 16) & 31;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let a = cpu.rx(rn);
        let b = cpu.rx(rm);
        let res = match op {
            2 => {
                if is64 {
                    a.checked_div(b).unwrap_or(0)
                } else {
                    (a as u32).checked_div(b as u32).unwrap_or(0) as u64
                }
            }
            3 => {
                if is64 {
                    if b == 0 {
                        0
                    } else {
                        (a as i64).wrapping_div(b as i64) as u64
                    }
                } else {
                    let b32 = b as i32;
                    if b32 == 0 {
                        0
                    } else {
                        (a as i32).wrapping_div(b32) as u32 as u64
                    }
                }
            }
            8 => {
                if is64 {
                    a.wrapping_shl((b & 63) as u32)
                } else {
                    (a as u32).wrapping_shl((b & 31) as u32) as u64
                }
            }
            9 => {
                if is64 {
                    a.wrapping_shr((b & 63) as u32)
                } else {
                    (a as u32).wrapping_shr((b & 31) as u32) as u64
                }
            }
            10 => {
                if is64 {
                    (a as i64).wrapping_shr((b & 63) as u32) as u64
                } else {
                    (a as i32).wrapping_shr((b & 31) as u32) as u32 as u64
                }
            }
            11 => {
                if is64 {
                    a.rotate_right((b & 63) as u32)
                } else {
                    (a as u32).rotate_right((b & 31) as u32) as u64
                }
            }
            _ => return None,
        };
        cpu.wx(rd, res, is64);
        return Some(Step::Continue);
    }

    // SMADDL/UMADDL/SMSUBL/UMSUBL (e.g. UMULL X1, W1, W8 = 0x9ba87c21) & SMULH/UMULH
    if (insn & 0xFF00_0000) == 0x9B00_0000 && ((insn >> 21) & 7) != 0 {
        let op = (insn >> 21) & 7;
        let sub = (insn >> 15) & 1 != 0;
        let rm = (insn >> 16) & 31;
        let ra = (insn >> 10) & 31;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let a = cpu.rx(rn);
        let b = cpu.rx(rm);
        let acc = cpu.rx(ra);
        let res = match op {
            1 => {
                // SMADDL / SMSUBL
                let prod = (a as i32 as i64).wrapping_mul(b as i32 as i64) as u64;
                if sub {
                    acc.wrapping_sub(prod)
                } else {
                    acc.wrapping_add(prod)
                }
            }
            2 => (((a as i64) as i128).wrapping_mul((b as i64) as i128) >> 64) as u64, // SMULH
            5 => {
                // UMADDL / UMSUBL
                let prod = (a as u32 as u64).wrapping_mul(b as u32 as u64);
                if sub {
                    acc.wrapping_sub(prod)
                } else {
                    acc.wrapping_add(prod)
                }
            }
            6 => (((a as u128).wrapping_mul(b as u128)) >> 64) as u64, // UMULH
            _ => return None,
        };
        cpu.wx(rd, res, true);
        return Some(Step::Continue);
    }

    // MADD / MSUB (32/64)
    if (insn & 0x7FE0_0000) == 0x1B00_0000 {
        let is64 = (insn >> 31) != 0;
        let sub = (insn >> 15) & 1 != 0;
        let rm = (insn >> 16) & 31;
        let ra = (insn >> 10) & 31;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let prod = cpu.rx(rn).wrapping_mul(cpu.rx(rm));
        let acc = cpu.rx(ra);
        let res = if sub {
            acc.wrapping_sub(prod)
        } else {
            acc.wrapping_add(prod)
        };
        cpu.wx(rd, res, is64);
        return Some(Step::Continue);
    }

    // Data-processing 1-source: RBIT / REV16 / REV32 / REV / CLZ / CLS
    if (insn & 0x5FFF_E000) == 0x5AC0_0000 {
        let is64 = (insn >> 31) != 0;
        let op = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 31;
        let rd = insn & 31;
        let a = cpu.rx(rn);
        let res = match op {
            0 => {
                if is64 {
                    a.reverse_bits()
                } else {
                    (a as u32).reverse_bits() as u64
                }
            }
            1 => {
                if is64 {
                    ((a & 0x00FF_00FF_00FF_00FF) << 8) | ((a & 0xFF00_FF00_FF00_FF00) >> 8)
                } else {
                    let v = a as u32;
                    (((v & 0x00FF_00FF) << 8) | ((v & 0xFF00_FF00) >> 8)) as u64
                }
            }
            2 if !is64 => (a as u32).swap_bytes() as u64,
            2 if is64 => {
                ((a as u32).swap_bytes() as u64) | ((((a >> 32) as u32).swap_bytes() as u64) << 32)
            }
            3 if is64 => a.swap_bytes(),
            4 => {
                if is64 {
                    a.leading_zeros() as u64
                } else {
                    (a as u32).leading_zeros() as u64
                }
            }
            5 => {
                if is64 {
                    let sg = ((a as i64) >> 63) as u64;
                    (a ^ sg).leading_zeros().saturating_sub(1) as u64
                } else {
                    let v = a as u32;
                    let sg = ((v as i32) >> 31) as u32;
                    (v ^ sg).leading_zeros().saturating_sub(1) as u64
                }
            }
            _ => return None,
        };
        cpu.wx(rd, res, is64);
        return Some(Step::Continue);
    }

    // LDR literal (32/64)
    if (insn & 0xBF00_0000) == 0x1800_0000 {
        let is64 = (insn >> 30) & 1 != 0;
        let off = sext(((insn >> 5) & 0x7FFFF) as u64, 19) << 2;
        let rt = insn & 31;
        let addr = pc.wrapping_add(off as u64);
        let r = if is64 {
            mem.read_u64(addr).map(|v| cpu.wx(rt, v, true))
        } else {
            mem.read_u32(addr).map(|v| cpu.wx(rt, v as u64, false))
        };
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }

    // LDR / STR unscaled / pre / post (imm9) for B/H/W/X
    if (insn & 0x3B20_0000) == 0x3800_0000 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let mode = (insn >> 10) & 3;
        if mode == 2 {
            return None;
        }
        let imm9 = sext(((insn >> 12) & 0x1FF) as u64, 9);
        let rn = (insn >> 5) & 31;
        let rt = insn & 31;
        let base = cpu.rx_sp(rn);
        let addr = if mode == 1 {
            base
        } else {
            base.wrapping_add(imm9 as u64)
        };
        let r = if opc == 0 {
            match size {
                0 => mem.write_u8(addr, cpu.rx(rt) as u8),
                1 => mem.write_u16(addr, cpu.rx(rt) as u16),
                2 => mem.write_u32(addr, cpu.rx(rt) as u32),
                _ => mem.write_u64(addr, cpu.rx(rt)),
            }
        } else {
            let signed = opc >= 2;
            let dst64 = if signed { opc == 2 } else { size == 3 };
            match size {
                0 => mem.read_u8(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i8 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                1 => mem.read_u16(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i16 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                2 => mem.read_u32(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i32 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                _ => mem.read_u64(addr).map(|v| cpu.wx(rt, v, true)),
            }
        };
        if let Err(e) = r {
            return Some(Step::Fault(e));
        }
        if mode == 1 || mode == 3 {
            cpu.wx_sp(rn, base.wrapping_add(imm9 as u64), true);
        }
        return Some(Step::Continue);
    }

    // LDR / STR register offset (B/H/W/X)
    if (insn & 0x3B20_0C00) == 0x3820_0800 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let rm = (insn >> 16) & 31;
        let opt = (insn >> 13) & 7;
        let s_bit = (insn >> 12) & 1 != 0;
        let rn = (insn >> 5) & 31;
        let rt = insn & 31;
        let mut idx = cpu.rx(rm);
        idx = match opt {
            2 => idx as u32 as u64,
            3 => idx,
            6 => idx as i32 as i64 as u64,
            _ => return None,
        };
        if s_bit {
            idx = idx.wrapping_shl(size);
        }
        let addr = cpu.rx_sp(rn).wrapping_add(idx);
        let r = if opc == 0 {
            match size {
                0 => mem.write_u8(addr, cpu.rx(rt) as u8),
                1 => mem.write_u16(addr, cpu.rx(rt) as u16),
                2 => mem.write_u32(addr, cpu.rx(rt) as u32),
                _ => mem.write_u64(addr, cpu.rx(rt)),
            }
        } else {
            let signed = opc >= 2;
            let dst64 = if signed { opc == 2 } else { size == 3 };
            match size {
                0 => mem.read_u8(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i8 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                1 => mem.read_u16(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i16 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                2 => mem.read_u32(addr).map(|v| {
                    cpu.wx(
                        rt,
                        if signed {
                            v as i32 as i64 as u64
                        } else {
                            v as u64
                        },
                        dst64,
                    )
                }),
                _ => mem.read_u64(addr).map(|v| cpu.wx(rt, v, true)),
            }
        };
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }

    // LSE atomics used by OpenSSL and glibc once compiled with +lse:
    // CAS/CASA/CASAL/CASL and LDADD/SWP/LDCLR/LDEOR/LDSET/LDSMAX/LDSMIN/
    // LDUMAX/LDUMIN (plus byte/half variants).
    if (insn & 0x3FA0_7C00) == 0x08A0_7C00 {
        // CAS Rs, Rt, [Rn]
        let size = (insn >> 30) & 3;
        let rs = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn as u32);
        let old = match size {
            0 => mem.read_u8(addr).map(|v| v as u64),
            1 => mem.read_u16(addr).map(|v| v as u64),
            2 => mem.read_u32(addr).map(|v| v as u64),
            _ => mem.read_u64(addr),
        };
        match old {
            Ok(oldv) => {
                let mask = if size == 3 { u64::MAX } else { (1u64 << ((1 << size) * 8)) - 1 };
                let cur = if rs == 31 { 0 } else { cpu.x[rs] } & mask;
                if oldv & mask == cur {
                    let newv = if rt == 31 { 0 } else { cpu.x[rt] } & mask;
                    let wr = match size {
                        0 => mem.write_u8(addr, newv as u8),
                        1 => mem.write_u16(addr, newv as u16),
                        2 => mem.write_u32(addr, newv as u32),
                        _ => mem.write_u64(addr, newv),
                    };
                    if let Err(e) = wr {
                        return Some(Step::Fault(e));
                    }
                }
                if rs != 31 {
                    cpu.x[rs] = oldv & mask;
                }
                return Some(Step::Continue);
            }
            Err(e) => return Some(Step::Fault(e)),
        }
    }
    if (insn & 0x3F20_0C00) == 0x3820_0000 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 12) & 0xF;
        let rs_idx = ((insn >> 16) & 31) as usize;
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn);
        let old = match size {
            0 => mem.read_u8(addr).map(|v| v as u64),
            1 => mem.read_u16(addr).map(|v| v as u64),
            2 => mem.read_u32(addr).map(|v| v as u64),
            _ => mem.read_u64(addr),
        };
        let oldv = match old {
            Ok(v) => v,
            Err(e) => return Some(Step::Fault(e)),
        };
        let bits = (1u32 << size) * 8;
        let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
        let operand = if rs_idx == 31 { 0 } else { cpu.x[rs_idx] } & mask;
        let sext = |v: u64| -> i64 {
            if bits == 64 { v as i64 } else { ((v << (64 - bits)) as i64) >> (64 - bits) }
        };
        let newv = match opc {
            0 => oldv.wrapping_add(operand),
            1 => oldv & !operand,
            2 => oldv ^ operand,
            3 => oldv | operand,
            4 => if sext(oldv) >= sext(operand) { oldv } else { operand },
            5 => if sext(oldv) <= sext(operand) { oldv } else { operand },
            6 => if oldv >= operand { oldv } else { operand },
            7 => if oldv <= operand { oldv } else { operand },
            8 => operand, // SWP
            _ => oldv,
        } & mask;
        let wr = match size {
            0 => mem.write_u8(addr, newv as u8),
            1 => mem.write_u16(addr, newv as u16),
            2 => mem.write_u32(addr, newv as u32),
            _ => mem.write_u64(addr, newv),
        };
        if let Err(e) = wr {
            return Some(Step::Fault(e));
        }
        if rt != 31 {
            cpu.x[rt] = if size == 3 { oldv } else { oldv & mask };
        }
        return Some(Step::Continue);
    }

    // Load/Store acquire/release (LDAR/STLR/LDAXR/STLXR - single-thread semantics)
    if (insn & 0x3F00_0000) == 0x0800_0000 {
        let size = (insn >> 30) & 3;
        let load = (insn >> 22) & 1 != 0;
        let excl = (insn >> 23) & 1 == 0;
        let rs = (insn >> 16) & 31;
        let rn = (insn >> 5) & 31;
        let rt = insn & 31;
        let addr = cpu.rx_sp(rn);
        let r = if load {
            match size {
                0 => mem.read_u8(addr).map(|v| cpu.wx(rt, v as u64, false)),
                1 => mem.read_u16(addr).map(|v| cpu.wx(rt, v as u64, false)),
                2 => mem.read_u32(addr).map(|v| cpu.wx(rt, v as u64, false)),
                _ => mem.read_u64(addr).map(|v| cpu.wx(rt, v, true)),
            }
        } else {
            let wr = match size {
                0 => mem.write_u8(addr, cpu.rx(rt) as u8),
                1 => mem.write_u16(addr, cpu.rx(rt) as u16),
                2 => mem.write_u32(addr, cpu.rx(rt) as u32),
                _ => mem.write_u64(addr, cpu.rx(rt)),
            };
            if excl && wr.is_ok() {
                cpu.wx(rs, 0, false);
            }
            wr
        };
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
    }
    None
}
