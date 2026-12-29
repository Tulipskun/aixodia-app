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

    // AdvSIMD two-register miscellaneous: CNT, NOT (MVN), ABS, NEG,
    // CLZ, CLS. CNT is how glibc counts affinity-mask bits after
    // sched_getaffinity; missing it killed dpkg-deb's decompressor.
    {
        // Scalar forms (bit 28 set, size=11, one 64-bit lane):
        // ABS/NEG/CLZ/CLS Dd, Dn -- cc1 faulted on `neg d31, d31`
        // (0x7ee0bbff). Normalise onto the vector keys.
        let scalar = insn & 0xDF00_0000 == 0x5E00_0000;
        let key = if scalar {
            (insn & 0xBF3F_FC00) & !0x1000_0000
        } else {
            insn & 0xBF3F_FC00
        };
        if matches!(
            key,
            0x0E20_5800 | 0x2E20_5800 | 0x0E20_B800 | 0x2E20_B800 | 0x0E20_4800 | 0x2E20_4800
        ) && !(matches!(key, 0x0E20_5800 | 0x2E20_5800) && (insn >> 22) & 3 != 0)
            && !(scalar && (insn >> 22) & 3 != 3)
        {
            // CNT/NOT are size=00 only; size=01 with the NOT key
            // is RBIT, handled by the two-register misc block.
            let q = (insn >> 30) & 1 != 0;
            let size = (insn >> 22) & 3;
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let esize = if key == 0x0E20_5800 || key == 0x2E20_5800 {
                8usize
            } else {
                8usize << size
            };
            let lanes = if scalar {
                1
            } else if q {
                128 / esize
            } else {
                64 / esize
            };
            let mask: u128 = if esize == 128 {
                u128::MAX
            } else {
                (1u128 << esize) - 1
            };
            let src = cpu.v[rn];
            let mut out = 0u128;
            for lane in 0..lanes {
                let e = (src >> (lane * esize)) & mask;
                let v = match key {
                    0x0E20_5800 => (e as u8).count_ones() as u128,
                    0x2E20_5800 => !e & mask,
                    0x0E20_B800 => {
                        let s = sign_extend_128(e, esize);
                        (s.unsigned_abs() as u128) & mask
                    }
                    0x2E20_B800 => (0u128).wrapping_sub(e) & mask,
                    0x0E20_4800 => {
                        // CLS: count leading sign bits minus one.
                        let s = sign_extend_128(e, esize);
                        let x = if s < 0 { !e & mask } else { e };
                        let lz = (x as u64).leading_zeros() as usize;
                        (lz - (64 - esize) - 1) as u128
                    }
                    _ => {
                        let lz = (e as u64).leading_zeros() as usize;
                        (lz - (64 - esize)) as u128
                    }
                };
                out |= (v & mask) << (lane * esize);
            }
            cpu.v[rd] = if q && !scalar {
                out
            } else {
                out & (u64::MAX as u128)
            };
            return Some(Step::Continue);
        }
    }

    // AdvSIMD vector compare: CMGT/CMGE/CMEQ/CMLT/CMLE against #0 and
    // CMGT/CMHI/CMGE/CMHS/CMEQ register-register.
    // Scalar forms (cmeq d31, d31, #0 in perl) share the encoding
    // with bit 28 set and size=3; normalise them onto the vector
    // keys and run a single 64-bit lane. CMLE is the U=1 form of
    // the 0x9800 opcode, distinct from CMEQ (U=0).
    let scalar_cmp = insn & 0xDF00_0000 == 0x5E00_0000;
    let cmp_imm = if scalar_cmp {
        (insn & 0xBF3F_FC00) & !0x1000_0000
    } else {
        insn & 0xBF3F_FC00
    };
    if matches!(
        cmp_imm,
        0x0E20_8800 | 0x0E20_9800 | 0x2E20_8800 | 0x2E20_9800 | 0x0E20_A800
    ) {
        let q = (insn >> 30) & 1 != 0;
        let size = (insn >> 22) & 3;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 8usize << size;
        let lanes = if scalar_cmp {
            1
        } else if q {
            128 / esize
        } else {
            64 / esize
        };
        let mask = (1u128 << esize) - 1;
        let src = cpu.v[rn];
        let mut out = 0u128;
        for lane in 0..lanes {
            let e = (src >> (lane * esize)) & mask;
            let s = sign_extend_128(e, esize);
            let cond = match cmp_imm {
                0x0E20_8800 => s > 0,
                0x2E20_8800 => s >= 0,
                0x0E20_9800 => s == 0,
                0x2E20_9800 => s <= 0,
                _ => s < 0,
            };
            if cond {
                out |= mask << (lane * esize);
            }
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }
    let cmp_reg = if scalar_cmp {
        (insn & 0xBF20_FC00) & !0x1000_0000
    } else {
        insn & 0xBF20_FC00
    };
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
        let lanes = if scalar_cmp {
            1
        } else if q {
            128 / esize
        } else {
            64 / esize
        };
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

    // AdvSIMD three-different long/wide/narrow arithmetic:
    // SADDL/UADDL, SADDW/UADDW, SSUBL/USUBL, SSUBW/USUBW,
    // ADDHN/RADDHN, SUBHN/RSUBHN, SABAL/UABAL, SABDL/UABDL,
    // SQDMLAL/SQDMLSL/SQDMULL. Q selects the high half of the
    // narrow source(s) (or of the destination for the narrowing
    // forms). Missing SADDW faulted tar (and getent) with
    // `saddw v31.2d, v31.2d, v30.2s` in glibc's word-at-a-time
    // string code, which is what killed dpkg-deb's tar subprocess.
    {
        let key = insn & 0xBF20_FC00;
        let opcode = (insn >> 12) & 0xF;
        let unsigned = (insn >> 29) & 1 != 0;
        if (key & 0x9F20_0000) == 0x0E20_0000
            && (insn >> 10) & 3 == 0
            && matches!(opcode, 0x0 | 0x1 | 0x2 | 0x3 | 0x4 | 0x5 | 0x6 | 0x7 | 0x9 | 0xB | 0xD)
            && !(unsigned && matches!(opcode, 0x9 | 0xB | 0xD))
        {
            let hi = (insn >> 30) & 1 != 0;
            let size = (insn >> 22) & 3;
            let rm = ((insn >> 16) & 31) as usize;
            let rn = ((insn >> 5) & 31) as usize;
            let rd = (insn & 31) as usize;
            let src_bits = 8usize << size;
            let dst_bits = src_bits * 2;
            let count = 64 / src_bits;
            let src_off = if hi { 64 } else { 0 };
            let a = cpu.v[rn];
            let b = cpu.v[rm];
            let narrow = |v: u128, lane: usize| -> i128 {
                let e = (v >> (src_off + lane * src_bits)) & ((1u128 << src_bits) - 1);
                if unsigned {
                    e as i128
                } else {
                    sign_extend_128(e, src_bits)
                }
            };
            let wide = |v: u128, lane: usize| -> i128 {
                let e = (v >> (lane * dst_bits)) & ((1u128 << dst_bits) - 1);
                if unsigned && !matches!(opcode, 0x4 | 0x6) {
                    e as i128
                } else {
                    sign_extend_128(e, dst_bits)
                }
            };
            let dst_mask: u128 = (1u128 << dst_bits) - 1;
            let sat = |v: i128| -> i128 {
                let lo = -(1i128 << (dst_bits - 1));
                let hi_v = (1i128 << (dst_bits - 1)) - 1;
                v.clamp(lo, hi_v)
            };
            match opcode {
                // Narrowing: ADDHN/RADDHN/SUBHN/RSUBHN.
                0x4 | 0x6 => {
                    let src_mask: u128 = (1u128 << src_bits) - 1;
                    let mut result: u128 = 0;
                    for lane in 0..count {
                        let av = (a >> (lane * dst_bits)) & dst_mask;
                        let bv = (b >> (lane * dst_bits)) & dst_mask;
                        let sum = if opcode == 0x4 {
                            av.wrapping_add(bv)
                        } else {
                            av.wrapping_sub(bv)
                        } & dst_mask;
                        let rounded = if unsigned {
                            sum.wrapping_add(1u128 << (src_bits - 1)) & dst_mask
                        } else {
                            sum
                        };
                        let out = (rounded >> src_bits) & src_mask;
                        result |= out << (lane * src_bits);
                    }
                    cpu.v[rd] = if hi {
                        (cpu.v[rd] & (u64::MAX as u128)) | (result << 64)
                    } else {
                        result
                    };
                }
                _ => {
                    let mut dest = cpu.v[rd];
                    for lane in 0..count {
                        let old = sign_extend_128(
                            (dest >> (lane * dst_bits)) & dst_mask,
                            dst_bits,
                        );
                        let val: i128 = match opcode {
                            0x0 => narrow(a, lane) + narrow(b, lane), // ADDL
                            0x1 => wide(a, lane) + narrow(b, lane),   // ADDW
                            0x2 => narrow(a, lane) - narrow(b, lane), // SUBL
                            0x3 => wide(a, lane) - narrow(b, lane),   // SUBW
                            0x5 => old + (narrow(a, lane) - narrow(b, lane)).abs(), // ABAL
                            0x7 => (narrow(a, lane) - narrow(b, lane)).abs(),       // ABDL
                            0x9 => sat(old + 2 * narrow(a, lane) * narrow(b, lane)), // SQDMLAL
                            0xB => sat(old - 2 * narrow(a, lane) * narrow(b, lane)), // SQDMLSL
                            _ => sat(2 * narrow(a, lane) * narrow(b, lane)),         // SQDMULL
                        };
                        let shift = lane * dst_bits;
                        dest = (dest & !(dst_mask << shift))
                            | (((val as u128) & dst_mask) << shift);
                    }
                    cpu.v[rd] = dest;
                }
            }
            return Some(Step::Continue);
        }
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

    // AdvSIMD three-same ADD/SUB (e.g. ADD V30.2D, V31.2D, V30.2D =
    // 0x4efe87fe), including the scalar forms (ADD D31, D31, D30 =
    // 0x5efe87ff, bits31-30 = 01, one lane). The mask must keep
    // bit 30: scalar three-same is 01U11110 while FCCMP is
    // 00011110, and masking bit 30 out (0xBF20_FC00) made FCCMP
    // with cond=8 (HI, e.g. 0x1e238481) decode as scalar ADD D,
    // clobbering a vector register instead of setting NZCV.
    let three_same = insn & 0xFF20_FC00;
    if matches!(
        three_same,
        0x0E20_8400
            | 0x2E20_8400
            | 0x4E20_8400
            | 0x6E20_8400
            | 0x5E20_8400
            | 0x7E20_8400
    ) {
        let is_sub = three_same & 0x2000_0000 != 0;
        let scalar = three_same & 0x1000_0000 != 0;
        let q = (insn >> 30) & 1 != 0 && !scalar;
        let size = (insn >> 22) & 3;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize = 1usize << size;
        let lanes = if scalar {
            1
        } else if q {
            16 / esize
        } else {
            8 / esize
        };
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

    // LD1-4/ST1-4 single structure: one element lane of 1-4
    // consecutive registers, e.g. LD1 {V28.S}[1], [X5] =
    // 0x0d4090bc, which git's SHA1 path faulted on in `git add`.
    // Only the .D lane form was decoded before. Layout:
    // 0 Q 001101 post L R Rm field(15-10) Rn Rt, where R plus
    // field bit 3 give the register count (1+R+2*bit3) and the
    // rest of the field encodes size/index: field<8 is B with
    // index Q*8+field, 16..24 even is H, 32/36 is S, 33 is D.
    // The replicate forms (field 50/58) are handled above.
    if (insn & 0xBF00_0000) == 0x0D00_0000 {
        let q = (insn >> 30) & 1 != 0;
        let post = (insn >> 23) & 1 != 0;
        let load = (insn >> 22) & 1 != 0;
        let r_bit = (insn >> 21) & 1;
        let rm = (insn >> 16) & 31;
        let field = (insn >> 10) & 0x3F;
        let nregs = 1 + r_bit as usize + 2 * ((field >> 3) & 1) as usize;
        let f = field & !8;
        let (esize, idx): (u32, u32) = if f < 8 {
            (8, (if q { 8 } else { 0 }) + f)
        } else if (16..24).contains(&f) && f % 2 == 0 {
            (16, (if q { 4 } else { 0 }) + (f - 16) / 2)
        } else if f == 32 || f == 36 {
            (32, (if q { 2 } else { 0 }) + (f - 32) / 4)
        } else if f == 33 {
            (64, if q { 1 } else { 0 })
        } else {
            return None;
        };
        let rn = (insn >> 5) & 31;
        let rt = (insn & 31) as usize;
        let addr = cpu.rx_sp(rn);
        let ebytes = (esize / 8) as usize;
        let total = nregs * ebytes;
        let emask: u128 = if esize == 64 {
            u64::MAX as u128
        } else {
            (1u128 << esize) - 1
        };
        let r = if load {
            match mem.read_bytes(addr, total) {
                Ok(bytes) => {
                    for i in 0..nregs {
                        let mut elem: u128 = 0;
                        for (j, b) in bytes[i * ebytes..(i + 1) * ebytes].iter().enumerate() {
                            elem |= (*b as u128) << (j * 8);
                        }
                        let reg = (rt + i) % 32;
                        cpu.v[reg] = (cpu.v[reg] & !(emask << (idx * esize)))
                            | (elem << (idx * esize));
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            }
        } else {
            let mut bytes = [0u8; 32];
            for i in 0..nregs {
                let elem = (cpu.v[(rt + i) % 32] >> (idx * esize)) & emask;
                bytes[i * ebytes..(i + 1) * ebytes]
                    .copy_from_slice(&elem.to_le_bytes()[..ebytes]);
            }
            mem.write_bytes(addr, &bytes[..total])
        };
        if let Err(e) = r {
            return Some(Step::Fault(e));
        }
        if post {
            let amt = if rm == 31 { total as u64 } else { cpu.rx(rm) };
            cpu.wx_sp(rn, addr.wrapping_add(amt), true);
        }
        return Some(Step::Continue);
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
    // conditional branches/cselects. Bit 3 selects the #0.0 form
    // (Rm field is then zero); comparing against V0 instead made
    // tar's `fcmp d31, #0.0` volume-length check depend on whatever
    // V0 happened to hold, so any short option failed with
    // "Volume length cannot be less than record size".
    if insn & 0x7FA0_FC00 == 0x1E20_2000 {
        let dbl = (insn >> 22) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let vs_zero = (insn >> 3) & 1 != 0;
        let (a, b) = if dbl {
            (
                f64::from_bits(cpu.v[rn] as u64),
                if vs_zero {
                    0.0
                } else {
                    f64::from_bits(cpu.v[rm] as u64)
                },
            )
        } else {
            (
                f32::from_bits(cpu.v[rn] as u32) as f64,
                if vs_zero {
                    0.0
                } else {
                    f32::from_bits(cpu.v[rm] as u32) as f64
                },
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

    // FCCMP/FCCMPE: conditional FP compare. If the condition
    // holds, NZCV comes from comparing Rn with Rm; otherwise NZCV
    // is the immediate nzcv field. glibc's strtod (coreutils sleep
    // parsing "0.2") faults without it: fccmp d0, d15, #0, eq is
    // 0x1e6f0400.
    if insn & 0xFFA0_0C00 == 0x1E20_0400 {
        let dbl = (insn >> 22) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let cond = (insn >> 12) & 15;
        let rn = ((insn >> 5) & 31) as usize;
        if cpu.cond_holds(cond) {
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
                Pstate { n: false, z: false, c: true, v: true }
            } else if a == b {
                Pstate { n: false, z: true, c: true, v: false }
            } else if a < b {
                Pstate { n: true, z: false, c: false, v: false }
            } else {
                Pstate { n: false, z: false, c: true, v: false }
            };
        } else {
            let nzcv = insn & 15;
            cpu.pstate = Pstate {
                n: nzcv & 8 != 0,
                z: nzcv & 4 != 0,
                c: nzcv & 2 != 0,
                v: nzcv & 1 != 0,
            };
        }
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
    // Q (bit 30) is masked out: the 64-bit vector forms
    // (FCVTZS V30.2S, 0x0ea1bbde, where node faulted) share
    // this encoding with Q clear.
    let vcvt = insn & 0xAF3F_FC00;
    // Size bit 23 separates FCVTZ (1) from SCVTF (0); the mask
    // leaves it free, so without this pairing FRECPE/FRSQRTE
    // (size 10/11, opcode 11011) would be claimed as SCVTF.
    if (vcvt == 0x2E21_D800
        || vcvt == 0x0E21_D800
        || vcvt == 0x0E21_B800
        || vcvt == 0x2E21_B800)
        && ((insn >> 23) & 1 != 0) == (vcvt == 0x0E21_B800 || vcvt == 0x2E21_B800)
    {
        let scalar = (insn >> 28) & 1 != 0;
        let is64 = (insn >> 22) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let to_int = vcvt == 0x0E21_B800 || vcvt == 0x2E21_B800;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let q = (insn >> 30) & 1 != 0;
        if !scalar && is64 && !q {
            return None; // no 64-bit vector D form
        }
        let lanes = if scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / if is64 { 64 } else { 32 }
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
    // FMOV (general <-> FP 32/64-bit, plus the top-half forms
    // FMOV Xd, Vn.D[1] / FMOV Vd.D[1], Xn that compilers emit
    // to move a 128-bit pair through general registers --
    // python3 faulted on 0x9eae0364 in its hashlib path).
    match insn & 0xFFFF_FC00 {
        0x9EAE_0000 => {
            cpu.wx(
                insn & 31,
                (cpu.v[((insn >> 5) & 31) as usize] >> 64) as u64,
                true,
            );
            return Some(Step::Continue);
        }
        0x9EAF_0000 => {
            let rd = (insn & 31) as usize;
            let lo = cpu.v[rd] as u64 as u128;
            cpu.v[rd] = lo | ((cpu.rx((insn >> 5) & 31) as u128) << 64);
            return Some(Step::Continue);
        }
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

    // AdvSIMD by-element arithmetic (vector and scalar): the
    // 0 Q U 0/1 1111 size L M Rm opcode H Rn Rd class. This is
    // what node faulted on (FMUL V30.2S, V30.2S, V31.S[0] =
    // 0x0f9f93de) and what compilers emit for scalar-broadcast
    // multiplies everywhere. size picks the element (01=H,
    // 10=S, 11=D); the index is H:L:M for H (Rm is then only
    // V0-V15), H:L for S and H for D (M is Rm's top bit there).
    // Bit 28 is the scalar form, bit 10 is 0 (the shift-by-
    // immediate and modified-immediate classes sharing 1111 in
    // bits 27-24 have it set).
    if (insn & 0x8F00_0400) == 0x0F00_0000 && (insn >> 22) & 3 != 0 {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let size = (insn >> 22) & 3;
        let esize: u32 = 16 << (size - 1); // 16, 32, 64
        let l = (insn >> 21) & 1;
        let m = (insn >> 20) & 1;
        let h = (insn >> 11) & 1;
        let (idx, rm) = match size {
            1 => ((h << 2) | (l << 1) | m, ((insn >> 16) & 0xF) as usize),
            2 => ((h << 1) | l, (((m << 4) | ((insn >> 16) & 0xF)) as usize)),
            _ => (h, (((m << 4) | ((insn >> 16) & 0xF)) as usize)),
        };
        let opc = (insn >> 12) & 0xF;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let emask: u128 = if esize == 64 {
            u64::MAX as u128
        } else {
            (1u128 << esize) - 1
        };
        let elem_b = (cpu.v[rm] >> (idx * esize)) & emask;
        let a_reg = cpu.v[rn];
        let d_reg = cpu.v[rd];
        // FP by-element: FMLA/FMLS/FMULX (U=0), FMUL (U=1), S/D only.
        if size >= 2 && matches!((u, opc), (false, 1) | (false, 5) | (false, 9) | (true, 9)) {
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let at = lane * esize;
                let av = (a_reg >> at) & emask;
                let dv = (d_reg >> at) & emask;
                let bits: u128 = if esize == 32 {
                    let a = f32::from_bits(av as u32);
                    let b = f32::from_bits(elem_b as u32);
                    let d = f32::from_bits(dv as u32);
                    let r = match (u, opc) {
                        (false, 1) => a.mul_add(b, d),
                        (false, 5) => (-a).mul_add(b, d),
                        (false, 9) => {
                            if (a.is_infinite() && b == 0.0) || (b.is_infinite() && a == 0.0) {
                                2.0f32.copysign(a * b)
                            } else {
                                a * b
                            }
                        }
                        _ => a * b,
                    };
                    r.to_bits() as u128
                } else {
                    let a = f64::from_bits(av as u64);
                    let b = f64::from_bits(elem_b as u64);
                    let d = f64::from_bits(dv as u64);
                    let r = match (u, opc) {
                        (false, 1) => a.mul_add(b, d),
                        (false, 5) => (-a).mul_add(b, d),
                        (false, 9) => {
                            if (a.is_infinite() && b == 0.0) || (b.is_infinite() && a == 0.0) {
                                2.0f64.copysign(a * b)
                            } else {
                                a * b
                            }
                        }
                        _ => a * b,
                    };
                    r.to_bits() as u128
                };
                out |= (bits & emask) << at;
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // Integer by-element, non-long: MLA/MLS (U=1), MUL,
        // SQDMULH, SQRDMULH (U=0), H/S only.
        if size <= 2 && matches!((u, opc), (true, 0) | (true, 4) | (false, 8) | (false, 12) | (false, 13)) {
            if scalar && opc != 12 && opc != 13 {
                return None; // no scalar MLA/MLS/MUL by element
            }
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let sb = sign_extend_128(elem_b, esize as usize);
            let sat = |v: i128| -> u128 {
                let lo = -(1i128 << (esize - 1));
                let hi = (1i128 << (esize - 1)) - 1;
                (v.clamp(lo, hi) as u128) & emask
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let at = lane * esize;
                let av = (a_reg >> at) & emask;
                let dv = (d_reg >> at) & emask;
                let v = match opc {
                    0 => dv.wrapping_add(av.wrapping_mul(elem_b)) & emask,
                    4 => dv.wrapping_sub(av.wrapping_mul(elem_b)) & emask,
                    8 => av.wrapping_mul(elem_b) & emask,
                    12 => sat((2 * sign_extend_128(av, esize as usize) * sb) >> esize),
                    _ => sat(
                        (2 * sign_extend_128(av, esize as usize) * sb + (1i128 << (esize - 1)))
                            >> esize,
                    ),
                };
                out |= (v & emask) << at;
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // Integer by-element, long: SMLAL/UMLAL, SMLSL/UMLSL,
        // SMULL/UMULL, SQDMLAL, SQDMLSL, SQDMULL. Q picks the
        // high half of the narrow source (the "2" forms); the
        // scalar form widens one lane.
        if size <= 2 && matches!(opc, 2 | 3 | 6 | 7 | 10 | 11) && !(u && matches!(opc, 3 | 7 | 11)) {
            let dst_bits = esize * 2;
            let lanes = if scalar { 1 } else { 128 / dst_bits };
            let src_off = if q && !scalar { 64 } else { 0 };
            let dmask: u128 = if dst_bits == 64 {
                u64::MAX as u128
            } else {
                (1u128 << dst_bits) - 1
            };
            let sb = sign_extend_128(elem_b, esize as usize);
            let ub = elem_b as i128;
            let sat = |v: i128| -> u128 {
                let lo = -(1i128 << (dst_bits - 1));
                let hi = (1i128 << (dst_bits - 1)) - 1;
                (v.clamp(lo, hi) as u128) & dmask
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let av = (a_reg >> (src_off + lane * esize)) & emask;
                let sa = sign_extend_128(av, esize as usize);
                let ua = av as i128;
                let dv = (d_reg >> (lane * dst_bits)) & dmask;
                let old = sign_extend_128(dv, dst_bits as usize);
                let v = match (u, opc) {
                    (false, 2) => (old + sa * sb) as u128 & dmask,
                    (true, 2) => (dv + (ua * ub) as u128) & dmask,
                    (false, 6) => (old - sa * sb) as u128 & dmask,
                    (true, 6) => dv.wrapping_sub((ua * ub) as u128) & dmask,
                    (false, 10) => (sa * sb) as u128 & dmask,
                    (true, 10) => (ua * ub) as u128 & dmask,
                    (false, 3) => sat(old + 2 * sa * sb),
                    (false, 7) => sat(old - 2 * sa * sb),
                    _ => sat(2 * sa * sb),
                };
                out |= (v & dmask) << (lane * dst_bits);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        return None;
    }

    // AdvSIMD FP three-same (vector and scalar): FADD/FSUB/FABD/
    // FADDP, FMUL/FMULX, FMLA/FMLS, FMAX/FMIN/FMAXP/FMINP,
    // FMAXNM/FMINNM, FCMEQ/FCMGE/FCMGT, FACGE/FACGT, FRECPS/
    // FRSQRTS, FDIV. None of these were decoded before, so any
    // vectorised float code (node's V8, python's math) faulted.
    // Layout: 0 Q U 0/1 1110 b23 sz 1 Rm opc(24-31) 1 Rn Rd;
    // bit 28 is the scalar form.
    if (insn & 0x8F20_0400) == 0x0E20_0400 && (insn >> 11) & 0x1F >= 24 {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let b23 = (insn >> 23) & 1 != 0;
        let dbl = (insn >> 22) & 1 != 0;
        let opc = (insn >> 11) & 0x1F;
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let esize: u32 = if dbl { 64 } else { 32 };
        let emask: u128 = if dbl {
            u64::MAX as u128
        } else {
            u32::MAX as u128
        };
        let pairwise = u && !b23 && matches!(opc, 26 | 30);
        if scalar && pairwise {
            return None; // scalar pairwise has its own encoding
        }
        let known = matches!(
            (u, b23, opc),
            (false, _, 24)
                | (false, _, 25)
                | (false, _, 26)
                | (true, _, 26)
                | (false, false, 27)
                | (true, false, 27)
                | (false, false, 28)
                | (true, _, 28)
                | (true, _, 29)
                | (false, _, 30)
                | (true, _, 30)
                | (false, _, 31)
                | (true, false, 31)
        );
        if !known {
            return None;
        }
        let a_reg = cpu.v[rn];
        let b_reg = cpu.v[rm];
        let d_reg = cpu.v[rd];
        let lanes = if scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let get = |v: u128, lane: u32| -> f64 {
            let bits = (v >> (lane * esize)) & emask;
            if dbl {
                f64::from_bits(bits as u64)
            } else {
                f32::from_bits(bits as u32) as f64
            }
        };
        let fmax = |a: f64, b: f64| -> f64 {
            if a.is_nan() {
                b
            } else if b.is_nan() {
                a
            } else if a == b {
                if a.is_sign_negative() && !b.is_sign_negative() {
                    b
                } else {
                    a
                }
            } else {
                a.max(b)
            }
        };
        let fmin = |a: f64, b: f64| -> f64 {
            if a.is_nan() {
                b
            } else if b.is_nan() {
                a
            } else if a == b {
                if a.is_sign_positive() && b.is_sign_negative() {
                    b
                } else {
                    a
                }
            } else {
                a.min(b)
            }
        };
        let apply = |a: f64, b: f64, d: f64| -> f64 {
            match (u, b23, opc) {
                (false, false, 26) | (true, false, 26) => a + b,
                (false, true, 26) => a - b,
                (true, true, 26) => (a - b).abs(),
                (false, false, 27) => {
                    if (a.is_infinite() && b == 0.0) || (b.is_infinite() && a == 0.0) {
                        2.0f64.copysign(a * b)
                    } else {
                        a * b
                    }
                }
                (true, false, 27) => a * b,
                (false, false, 25) => a.mul_add(b, d),
                (false, true, 25) => (-a).mul_add(b, d),
                (false, false, 24) => {
                    if a.is_nan() || b.is_nan() {
                        f64::NAN
                    } else {
                        fmax(a, b)
                    }
                }
                (false, true, 24) => {
                    if a.is_nan() || b.is_nan() {
                        f64::NAN
                    } else {
                        fmin(a, b)
                    }
                }
                (false, false, 30) | (true, false, 30) => fmax(a, b),
                (false, true, 30) | (true, true, 30) => fmin(a, b),
                (true, false, 31) => a / b,
                (false, false, 31) => (-a).mul_add(b, 2.0),
                (false, true, 31) => (-a).mul_add(b, 3.0) * 0.5,
                _ => f64::NAN,
            }
        };
        let mut out: u128 = 0;
        for lane in 0..lanes {
            let (a, b) = if pairwise {
                let half = lanes / 2;
                if lane < half {
                    (get(a_reg, 2 * lane), get(a_reg, 2 * lane + 1))
                } else {
                    (
                        get(b_reg, 2 * (lane - half)),
                        get(b_reg, 2 * (lane - half) + 1),
                    )
                }
            } else {
                (get(a_reg, lane), get(b_reg, lane))
            };
            let d = get(d_reg, lane);
            let bits: u128 = if matches!(opc, 28 | 29) {
                let cond = match (u, b23, opc) {
                    (false, false, 28) => a == b,
                    (true, false, 28) => a >= b,
                    (true, true, 28) => a > b,
                    (true, false, 29) => a.abs() >= b.abs(),
                    _ => a.abs() > b.abs(),
                };
                if cond {
                    emask
                } else {
                    0
                }
            } else if dbl {
                apply(a, b, d).to_bits() as u128
            } else if opc == 25 {
                // FMLA/FMLS in f32: single rounding, not via f64.
                let (a32, b32, d32) = (a as f32, b as f32, d as f32);
                let r = if b23 {
                    (-a32).mul_add(b32, d32)
                } else {
                    a32.mul_add(b32, d32)
                };
                r.to_bits() as u128
            } else {
                (apply(a, b, d) as f32).to_bits() as u128
            };
            out |= (bits & emask) << (lane * esize);
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD integer three-same forms not covered elsewhere:
    // SHADD/UHADD, SRHADD/URHADD, SHSUB/UHSUB, SQADD/UQADD,
    // SQSUB/UQSUB, SMAX/UMAX, SMIN/UMIN, SABD/UABD, SABA/UABA,
    // SQDMULH/SQRDMULH, and the saturating/rounding register
    // shifts SQSHL/UQSHL, SRSHL/URSHL, SQRSHL/UQRSHL (SSHL/USHL
    // live in their own handler below). Same layout as FP
    // three-same but opc < 24 and size is the element size.
    if (insn & 0x8F20_0400) == 0x0E20_0400
        && matches!((insn >> 11) & 0x1F, 0 | 1 | 2 | 4 | 5 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | 22 | 23)
    {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let size = (insn >> 22) & 3;
        let opc = (insn >> 11) & 0x1F;
        if opc == 23 {
            // ADDP (vector pairwise add). The scalar D form
            // has bit 10 clear and is handled with the
            // two-register miscellaneous group below.
            if u || scalar {
                return None;
            }
            let esize: u32 = 8 << size;
            let lanes = (if q { 128 } else { 64 }) / esize;
            let emask: u128 = if esize == 64 {
                u64::MAX as u128
            } else {
                (1u128 << esize) - 1
            };
            let a_reg = cpu.v[((insn >> 5) & 31) as usize];
            let b_reg = cpu.v[((insn >> 16) & 31) as usize];
            let mut result: u128 = 0;
            for i in 0..lanes {
                let src = if i < lanes / 2 { a_reg } else { b_reg };
                let j = (i % (lanes / 2)) * 2;
                let lo = (src >> (j * esize)) & emask;
                let hi = (src >> ((j + 1) * esize)) & emask;
                result |= ((lo + hi) & emask) << (i * esize);
            }
            cpu.v[(insn & 31) as usize] = result;
            return Some(Step::Continue);
        }
        if scalar && !matches!(opc, 1 | 5 | 9 | 10 | 11 | 22) {
            return None;
        }
        // Halving/max/min/absolute-difference forms stop at S;
        // SQDMULH is H/S only. Anything else is not this family.
        if (size == 3 && matches!(opc, 0 | 2 | 4 | 12 | 13 | 14 | 15 | 22))
            || (size == 0 && opc == 22)
        {
            return None;
        }
        let esize: u32 = 8 << size;
        let emask: u128 = if esize == 64 {
            u64::MAX as u128
        } else {
            (1u128 << esize) - 1
        };
        let rm = ((insn >> 16) & 31) as usize;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let a_reg = cpu.v[rn];
        let b_reg = cpu.v[rm];
        let d_reg = cpu.v[rd];
        let lanes = if scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let sat_s = |v: i128| -> u128 {
            let lo = -(1i128 << (esize - 1));
            let hi = (1i128 << (esize - 1)) - 1;
            (v.clamp(lo, hi) as u128) & emask
        };
        let sat_u = |v: i128| -> u128 {
            let hi = (1i128 << esize) - 1;
            (v.clamp(0, hi) as u128) & emask
        };
        let mut out: u128 = 0;
        for lane in 0..lanes {
            let at = lane * esize;
            let av = (a_reg >> at) & emask;
            let bv = (b_reg >> at) & emask;
            let dv = (d_reg >> at) & emask;
            let sa = sign_extend_128(av, esize as usize);
            let sb = sign_extend_128(bv, esize as usize);
            let ua = av as i128;
            let ub = bv as i128;
            let v: u128 = match opc {
                0 => {
                    if u {
                        ((ua + ub) >> 1) as u128
                    } else {
                        ((sa + sb) >> 1) as u128
                    }
                }
                2 => {
                    if u {
                        ((ua + ub + 1) >> 1) as u128
                    } else {
                        ((sa + sb + 1) >> 1) as u128
                    }
                }
                4 => {
                    if u {
                        ((ua - ub) >> 1) as u128
                    } else {
                        ((sa - sb) >> 1) as u128
                    }
                }
                1 => {
                    if u {
                        sat_u(ua + ub)
                    } else {
                        sat_s(sa + sb)
                    }
                }
                5 => {
                    if u {
                        sat_u(ua - ub)
                    } else {
                        sat_s(sa - sb)
                    }
                }
                12 => {
                    if u {
                        ua.max(ub) as u128
                    } else {
                        sa.max(sb) as u128
                    }
                }
                13 => {
                    if u {
                        ua.min(ub) as u128
                    } else {
                        sa.min(sb) as u128
                    }
                }
                14 => {
                    if u {
                        (ua - ub).abs() as u128
                    } else {
                        (sa - sb).abs() as u128
                    }
                }
                15 => {
                    let diff = if u { (ua - ub).abs() } else { (sa - sb).abs() };
                    dv.wrapping_add(diff as u128)
                }
                22 => {
                    if u {
                        sat_s((2 * sa * sb + (1i128 << (esize - 1))) >> esize)
                    } else {
                        sat_s((2 * sa * sb) >> esize)
                    }
                }
                // Register shifts: the shift amount is the signed
                // value in the matching lane of Rm.
                9 | 10 | 11 => {
                    let shift = sb as i64;
                    let rounding = opc != 9;
                    let saturating = opc != 10;
                    if shift >= 0 {
                        if shift >= esize as i64 {
                            // Shifting by the full lane width or
                            // more: saturate to the rail (or zero
                            // for the non-saturating rounding form).
                            if !saturating {
                                0
                            } else if u {
                                if ua == 0 { 0 } else { emask }
                            } else if sa > 0 {
                                (1u128 << (esize - 1)) - 1
                            } else if sa < 0 {
                                1u128 << (esize - 1)
                            } else {
                                0
                            }
                        } else if u {
                            let wide = ua << shift;
                            if saturating {
                                sat_u(wide)
                            } else {
                                (wide as u128) & emask
                            }
                        } else {
                            let wide = sa << shift;
                            if saturating {
                                sat_s(wide)
                            } else {
                                (wide as u128) & emask
                            }
                        }
                    } else {
                        let s = (-shift) as u32;
                        let round_bit: i128 = if rounding && s >= 1 && s < 127 {
                            1i128 << (s - 1)
                        } else {
                            0
                        };
                        if u {
                            let r = if s >= 128 {
                                0
                            } else {
                                (ua + round_bit) >> s
                            };
                            if saturating {
                                sat_u(r)
                            } else {
                                (r as u128) & emask
                            }
                        } else {
                            let r = if s >= 127 {
                                if sa < 0 {
                                    -1
                                } else {
                                    0
                                }
                            } else {
                                (sa + round_bit) >> s
                            };
                            if saturating {
                                sat_s(r)
                            } else {
                                (r as u128) & emask
                            }
                        }
                    }
                }
                _ => unreachable!(),
            };
            out |= (v & emask) << at;
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD SHLL/SHLL2: zero-extend the narrow lanes (Q selects
    // the high half of the source) and shift left by the narrow
    // element size into double-width lanes. Distinct encoding from
    // SSHLL/USHLL, whose shift field cannot express shift == esize;
    // clang's frontend faulted on `shll v2.2d, v3.2s, #32`
    // (0x2ea13862). size (bits23-22) is the narrow element size
    // 8/16/32; size == 3 is not SHLL. Must precede the
    // two-register miscellaneous block below, whose mask also
    // matches this encoding and would return None for it.
    if (insn & 0xBF3F_FC00) == 0x2E21_3800 && (insn >> 22) & 3 != 3 {
        let q = (insn >> 30) & 1 != 0;
        let src_bits = 8usize << ((insn >> 22) & 3);
        let dst_bits = src_bits * 2;
        let lanes = 64 / src_bits;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src_off = if q { 64 } else { 0 };
        let src = cpu.v[rn];
        let src_mask = (1u128 << src_bits) - 1;
        let mut out: u128 = 0;
        for lane in 0..lanes {
            let elem = (src >> (src_off + lane * src_bits)) & src_mask;
            out |= (elem << src_bits) << (lane * dst_bits);
        }
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD two-register miscellaneous, FP and integer forms
    // not covered elsewhere, plus scalar pairwise and FP
    // reductions. Layout: 0 Q U 0/1 1110 size 10000 opcode 10
    // Rn Rd (bits 21-17 = 10000); scalar pairwise / FMAXV /
    // FMINV use bits 21-17 = 11000 instead. Vector FABS/FNEG/
    // FSQRT/FRINT*/FCVTN/FCVTL/FRECPE/FRSQRTE and FP
    // compare-against-zero were all missing, as were SUQADD/
    // USQADD, SQABS/SQNEG, SADDLP/UADDLP/SADALP/UADALP and RBIT.
    if (insn & 0x8F00_0C00) == 0x0E00_0800
        && matches!((insn >> 17) & 0x1F, 0b10000 | 0b11000)
    {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let size = (insn >> 22) & 3;
        let opc = (insn >> 12) & 0x1F;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src = cpu.v[rn];
        let dst = cpu.v[rd];
        if (insn >> 17) & 0x1F == 0b11000 {
            // Scalar pairwise FADDP/FMAXP/FMINP (bit 28 set) and
            // FMAXV/FMINV/FMAXNMV/FMINNMV reductions (bit 28
            // clear, U=1, .4S source).
            if scalar {
                // ADDP (scalar integer): U=0, size=11,
                // opcode 11011 in this same space.
                if !u && opc == 27 && size == 3 {
                    cpu.v[rd] = (src as u64).wrapping_add((src >> 64) as u64) as u128;
                    return Some(Step::Continue);
                }
                if !u || !matches!(opc, 13 | 15) {
                    return None;
                }
                let dbl = size & 1 != 0;
                let esize: u32 = if dbl { 64 } else { 32 };
                let emask: u128 = if dbl {
                    u64::MAX as u128
                } else {
                    u32::MAX as u128
                };
                let get = |lane: u32| -> f64 {
                    let bits = (src >> (lane * esize)) & emask;
                    if dbl {
                        f64::from_bits(bits as u64)
                    } else {
                        f32::from_bits(bits as u32) as f64
                    }
                };
                let (a, b) = (get(0), get(1));
                let r = if opc == 13 {
                    a + b
                } else if size & 2 != 0 {
                    if a.is_nan() {
                        b
                    } else if b.is_nan() {
                        a
                    } else {
                        a.min(b)
                    }
                } else if a.is_nan() {
                    b
                } else if b.is_nan() {
                    a
                } else {
                    a.max(b)
                };
                cpu.v[rd] = if dbl {
                    r.to_bits() as u128
                } else {
                    (r as f32).to_bits() as u128
                };
                return Some(Step::Continue);
            }
            if !u || !q || !matches!(opc, 12 | 15) || !matches!(size, 0 | 2) {
                return None;
            }
            let mut acc = f32::from_bits(src as u32) as f64;
            for lane in 1..4 {
                let v = f32::from_bits((src >> (lane * 32)) as u32) as f64;
                acc = if opc == 12 {
                    // FMAXNMV/FMINNMV: NaN propagates.
                    if acc.is_nan() || v.is_nan() {
                        f64::NAN
                    } else if size == 2 {
                        acc.min(v)
                    } else {
                        acc.max(v)
                    }
                } else if acc.is_nan() {
                    v
                } else if v.is_nan() {
                    acc
                } else if size == 2 {
                    acc.min(v)
                } else {
                    acc.max(v)
                };
            }
            cpu.v[rd] = (acc as f32).to_bits() as u128;
            return Some(Step::Continue);
        }
        // FCVTN/FCVTN2/FCVTL/FCVTL2: size=01, opcode 10110/10111.
        // Q selects the high half (source for FCVTN2, destination
        // for FCVTL2).
        if !u && !scalar && size == 1 && matches!(opc, 22 | 23) {
            if opc == 22 {
                let mut out: u128 = if q { dst & (u64::MAX as u128) } else { 0 };
                for lane in 0..2 {
                    let v = f64::from_bits((src >> (lane * 64)) as u64) as f32;
                    let at = if q { 64 + lane * 32 } else { lane * 32 };
                    out |= (v.to_bits() as u128) << at;
                }
                cpu.v[rd] = out;
            } else {
                let src_off = if q { 64 } else { 0 };
                let mut out: u128 = 0;
                for lane in 0..2 {
                    let v = f32::from_bits((src >> (src_off + lane * 32)) as u32) as f64;
                    out |= (v.to_bits() as u128) << (lane * 64);
                }
                cpu.v[rd] = out;
            }
            return Some(Step::Continue);
        }
        // SADDLP/UADDLP/SADALP/UADALP: pairwise add widening.
        // size is the source element size; destination lanes
        // are twice as wide and fill the Q-selected width.
        if !scalar && matches!(opc, 2 | 6) && size != 3 {
            let src_bits: u32 = 8 << size;
            let dst_bits = src_bits * 2;
            let lanes = (if q { 128 } else { 64 }) / dst_bits;
            let smask: u128 = (1u128 << src_bits) - 1;
            let dmask: u128 = if dst_bits == 64 {
                u64::MAX as u128
            } else {
                (1u128 << dst_bits) - 1
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let e0 = (src >> ((2 * lane) * src_bits)) & smask;
                let e1 = (src >> ((2 * lane + 1) * src_bits)) & smask;
                let sum = if u {
                    (e0 + e1) as i128
                } else {
                    sign_extend_128(e0, src_bits as usize)
                        + sign_extend_128(e1, src_bits as usize)
                };
                let old = if opc == 6 {
                    sign_extend_128((dst >> (lane * dst_bits)) & dmask, dst_bits as usize)
                } else {
                    0
                };
                out |= (((old + sum) as u128) & dmask) << (lane * dst_bits);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // RBIT (byte reverse bits): size=01, opcode 00101, U=1.
        if u && !scalar && size == 1 && opc == 5 {
            let bytes = if q { 16 } else { 8 };
            let mut out: u128 = 0;
            for i in 0..bytes {
                let b = (src >> (i * 8)) as u8;
                out |= (b.reverse_bits() as u128) << (i * 8);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // SUQADD/USQADD (opc 3) and SQABS/SQNEG (opc 7): integer
        // saturating forms, every element size, scalar allowed.
        if matches!(opc, 3 | 7) {
            let esize: u32 = 8 << size;
            let emask: u128 = if esize == 64 {
                u64::MAX as u128
            } else {
                (1u128 << esize) - 1
            };
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let sat_s = |v: i128| -> u128 {
                let lo = -(1i128 << (esize - 1));
                let hi = (1i128 << (esize - 1)) - 1;
                (v.clamp(lo, hi) as u128) & emask
            };
            let sat_u = |v: i128| -> u128 {
                let hi = (1i128 << esize) - 1;
                (v.clamp(0, hi) as u128) & emask
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let at = lane * esize;
                let sv = (src >> at) & emask;
                let dv = (dst >> at) & emask;
                let ss = sign_extend_128(sv, esize as usize);
                let ds = sign_extend_128(dv, esize as usize);
                let v = match (opc, u) {
                    // SUQADD: signed dest + unsigned source.
                    (3, false) => sat_s(ds + sv as i128),
                    // USQADD: unsigned dest + signed source.
                    (3, true) => sat_u(dv as i128 + ss),
                    // SQABS / SQNEG.
                    (7, false) => sat_s(ss.abs()),
                    _ => sat_s(-ss),
                };
                out |= (v & emask) << at;
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // FCVTNS/FCVTMS/FCVTPS/FCVTAS and unsigned forms.
        // size bit 0 is sz (0=S, 1=D); size bit 1 separates
        // FCVTNS (opc 26, bit clear) from FCVTPS (set) and
        // FCVTMS (opc 27, clear) from FCVTZS (set, handled
        // by the vcvt handler above, as is SCVTF opc 29).
        if matches!(opc, 26 | 27 | 28) && !(opc == 27 && size >= 2) {
            let dbl = size & 1 != 0;
            let esize: u32 = if dbl { 64 } else { 32 };
            if !scalar && dbl && !q {
                return None;
            }
            let emask: u128 = if dbl {
                u64::MAX as u128
            } else {
                u32::MAX as u128
            };
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let bits = (src >> (lane * esize)) & emask;
                let a = if dbl {
                    f64::from_bits(bits as u64)
                } else {
                    f32::from_bits(bits as u32) as f64
                };
                let r = if a.is_nan() {
                    0.0
                } else {
                    match (opc, size >= 2) {
                        (26, false) => a.round_ties_even(),
                        (26, true) => a.ceil(),
                        (27, _) => a.floor(),
                        _ => a.round(), // FCVTAS: ties away
                    }
                };
                let v: u128 = if u {
                    let max = if dbl { u64::MAX as f64 } else { u32::MAX as f64 };
                    if r <= 0.0 {
                        0
                    } else if r >= max {
                        max as u64 as u128
                    } else {
                        r as u64 as u128
                    }
                } else if dbl {
                    if r <= i64::MIN as f64 {
                        i64::MIN as u64 as u128
                    } else if r >= i64::MAX as f64 {
                        i64::MAX as u128
                    } else {
                        (r as i64) as u64 as u128
                    }
                } else if r <= i32::MIN as f64 {
                    (i32::MIN as u32) as u128
                } else if r >= i32::MAX as f64 {
                    (i32::MAX as u32) as u128
                } else {
                    (r as i32 as u32) as u128
                };
                out |= (v & emask) << (lane * esize);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // FP two-register misc. size bit 1 is set for the
        // fabs/fneg/fsqrt/compare/estimate group (size 10=S,
        // 11=D); FRINT uses size bit 0 as sz and bit 1 as part
        // of the rounding mode.
        let fp_kind = match (u, opc) {
            (false, 15) => Some(0), // FABS
            (true, 15) => Some(1),  // FNEG
            (true, 31) => Some(2),  // FSQRT
            (false, 29) => Some(3), // FRECPE
            (true, 29) => Some(4),  // FRSQRTE
            (false, 13) => Some(5), // FCMEQ #0
            (true, 13) => Some(6),  // FCMLE #0
            (false, 12) => Some(7), // FCMGT #0
            (true, 12) => Some(8),  // FCMGE #0
            (false, 14) => Some(9), // FCMLT #0
            _ => None,
        };
        if let Some(kind) = fp_kind {
            if size < 2 {
                return None;
            }
            let dbl = size == 3;
            let esize: u32 = if dbl { 64 } else { 32 };
            let emask: u128 = if dbl {
                u64::MAX as u128
            } else {
                u32::MAX as u128
            };
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let bits = (src >> (lane * esize)) & emask;
                let a = if dbl {
                    f64::from_bits(bits as u64)
                } else {
                    f32::from_bits(bits as u32) as f64
                };
                let out_bits: u128 = if kind >= 5 {
                    let cond = match kind {
                        5 => a == 0.0,
                        6 => a <= 0.0,
                        7 => a > 0.0,
                        8 => a >= 0.0,
                        _ => a < 0.0,
                    };
                    if cond {
                        emask
                    } else {
                        0
                    }
                } else {
                    // FRECPE/FRSQRTE are architecturally defined
                    // estimates; 1/x and 1/sqrt(x) in higher
                    // precision land within a few ulp of the
                    // table estimate, and the Newton steps that
                    // always follow converge to the same result.
                    let r = match kind {
                        0 => a.abs(),
                        1 => -a,
                        2 => a.sqrt(),
                        3 => 1.0 / a,
                        _ => 1.0 / a.sqrt(),
                    };
                    if dbl {
                        r.to_bits() as u128
                    } else {
                        (r as f32).to_bits() as u128
                    }
                };
                out |= (out_bits & emask) << (lane * esize);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // Vector FRINTN/P/M/Z/A/X/I (scalar forms are the
        // 0x1E24xxxx encodings handled above).
        if !scalar && matches!(opc, 24 | 25) {
            let dbl = size & 1 != 0;
            let esize: u32 = if dbl { 64 } else { 32 };
            let emask: u128 = if dbl {
                u64::MAX as u128
            } else {
                u32::MAX as u128
            };
            let lanes = (if q { 128 } else { 64 }) / esize;
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let bits = (src >> (lane * esize)) & emask;
                let a = if dbl {
                    f64::from_bits(bits as u64)
                } else {
                    f32::from_bits(bits as u32) as f64
                };
                let r = match (u, size & 2 != 0, opc) {
                    (false, false, 24) => a.round_ties_even(), // N
                    (false, true, 24) => a.ceil(),             // P
                    (false, false, 25) => a.floor(),           // M
                    (false, true, 25) => a.trunc(),            // Z
                    (true, false, 24) => a.round(),            // A
                    _ => a.round_ties_even(),                  // X/I
                };
                let out_bits = if dbl {
                    r.to_bits() as u128
                } else {
                    (r as f32).to_bits() as u128
                };
                out |= (out_bits & emask) << (lane * esize);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        return None;
    }

    // UMOV / SMOV (SIMD lane -> general): e.g. MOV W1, V31.S[2] = 0x0e143fe1,
    // MOV X0, V0.D[1] = 0x4e183c00, SMOV X0, V1.S[1] = 0x4e0c2c20.
    // imm5's lowest set bit picks the element size (B/H/S/D), the
    // remaining high bits are the lane index. imm4 distinguishes
    // SMOV (0101, sign-extend to the destination width) from UMOV
    // (0111, zero-extend); Q selects a 64-bit destination. SMOV was
    // not decoded at all before (only the UMOV imm4 was matched).
    if (insn & 0x9FE0_8400) == 0x0E00_0400 && matches!((insn >> 11) & 0xF, 5 | 7) {
        let sign_extend = (insn >> 11) & 0xF == 5;
        let dest64 = (insn >> 30) & 1 != 0;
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
            sign_extend_128(elem, size_bits as usize) as u64
        } else {
            elem as u64
        };
        cpu.wx(rd, value, dest64);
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
        } else if imm5 & 8 != 0 {
            // D[0] has imm5 = 01000; only checking bit 4 (D[1])
            // left MOV Vd.D[0], Xn undefined.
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

    // DUP (element -> vector) and DUP/MOV (element -> scalar):
    // e.g. DUP V29.2D, V26.D[0] = 0x4e08075d, the broadcast glibc's
    // SIMD memset opens with, and MOV S15, V31.S[3] = 0x5e1c07ef,
    // the first instruction python3 faulted on. Same imm5
    // size/index decoding as UMOV. Bit 28 is the scalar form: the
    // destination is just the element, zero-extended -- decoding
    // it as a vector broadcast (Q=1) replicated the lane across
    // the whole register instead. Vector form replicates across
    // the destination arrangement (16 bytes with Q, else 8).
    if (insn & 0x8FE0_FC00) == 0x0E00_0400 {
        let q = (insn >> 30) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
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
        if scalar {
            cpu.v[rd] = elem;
            return Some(Step::Continue);
        }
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
    // immh == 0 is the modified-immediate class instead: movi
    // v0.8h, #4, lsl #8 shares this mask, and decoding it as SSHLL
    // zeroed liblzma's probability table (every probability became
    // 0, so LZMA decode failed with "compressed data is corrupt").
    if (insn & 0x9F00_FC00) == 0x0F00_A400 && (insn >> 19) & 0xF != 0 {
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

    // SIMD shift by immediate, vector and scalar forms: SSHR/USHR,
    // SSRA/USRA (accumulating), SRSHR/URSHR and SRSRA/URSRA
    // (rounding), SRI, SHL, SLI. e.g. USHR D30, D27, #8 =
    // 0x7f78077e (the scalar form glibc's memset uses), USRA
    // V20.4S, V23.4S, #1 = 0x6f3f16f4. bit28 selects scalar, bit29
    // unsigned (logical; clear is arithmetic), opcode bits15-11
    // pick the variant. For right shifts immh:immb is
    // (2*esize - shift); for left shifts it is (esize + shift);
    // immh's highest set bit picks the element size either way.
    // immh == 0 is not a shift at all: the same mask space holds MOVI
    // (handled below), so an immh of 0 must fall through, not return.
    if (insn & 0x8F80_0400) == 0x0F00_0400
        && (insn >> 19) & 0xF != 0
        && matches!((insn >> 11) & 0x1F, 0 | 2 | 4 | 6 | 8 | 10)
    {
        let q = (insn >> 30) & 1 != 0;
        let unsigned = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let immh = (insn >> 19) & 0xF;
        let imm7 = (insn >> 16) & 0x7F;
        let opcode = (insn >> 11) & 0x1F;
        let accumulate = matches!(opcode, 2 | 6);
        let rounding = matches!(opcode, 4 | 6);
        let insert = matches!(opcode, 8 | 10) && unsigned;
        let left = opcode == 10;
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
        let shift = if left {
            imm7 - esize
        } else {
            2 * esize - imm7
        };
        let src = cpu.v[rn];
        let lanes = if scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let lane_mask: u128 = if esize == 128 {
            u128::MAX
        } else {
            (1u128 << esize) - 1
        };
        let mut out: u128 = if accumulate || insert { cpu.v[rd] } else { 0 };
        for lane in 0..lanes {
            let at = lane * esize;
            let elem = (src >> at) & lane_mask;
            let old = (out >> at) & lane_mask;
            let shifted = if left {
                (elem << shift) & lane_mask
            } else if shift >= esize {
                // Shifting a lane by its full width: logical gives 0,
                // arithmetic gives the sign bit replicated.
                if unsigned || opcode == 8 {
                    0
                } else if (elem >> (esize - 1)) & 1 == 1 {
                    lane_mask
                } else {
                    0
                }
            } else {
                // Rounding forms add 1 << (shift-1) before shifting.
                let round_bit = if rounding && shift > 0 {
                    1u128 << (shift - 1)
                } else {
                    0
                };
                if unsigned || opcode == 8 {
                    (elem + round_bit) >> shift
                } else {
                    // Arithmetic shift within the lane: sign-extend first.
                    let signed = sign_extend_128(elem, esize as usize);
                    ((signed + round_bit as i128) >> shift) as u128 & lane_mask
                }
            };
            let merged = if accumulate {
                (old + shifted) & lane_mask
            } else if insert {
                // SRI keeps the top `shift` bits of the destination;
                // SLI keeps the bottom `shift` bits.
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
        cpu.v[rd] = out;
        return Some(Step::Continue);
    }

    // AdvSIMD shift-by-immediate forms the handler above does
    // not cover: SQSHLU, SQSHL/UQSHL (saturating left shift),
    // the narrowing shifts SHRN/RSHRN/SQSHRN/UQSHRN/SQSHRUN and
    // rounding variants (only plain SHRN was decoded, in its
    // own handler below), and fixed-point SCVTF/UCVTF/FCVTZS/
    // FCVTZU. Same class layout: immh:immb encodes the element
    // size and shift; opcode is bits 15-11.
    if (insn & 0x8F80_0400) == 0x0F00_0400
        && (insn >> 19) & 0xF != 0
        && matches!((insn >> 11) & 0x1F, 12 | 14 | 16 | 17 | 18 | 19 | 28 | 31)
    {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let scalar = (insn >> 28) & 1 != 0;
        let immh = (insn >> 19) & 0xF;
        let imm7 = (insn >> 16) & 0x7F;
        let opc = (insn >> 11) & 0x1F;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let src = cpu.v[rn];
        // Fixed-point conversions: sz is bit 22,
        // fbits = 2*esize - imm7 (imm7 is 64-fbits for S,
        // 128-fbits for D).
        if opc == 28 || opc == 31 {
            let dbl = (insn >> 22) & 1 != 0;
            let esize: u32 = if dbl { 64 } else { 32 };
            let fbits = 2 * esize as i32 - imm7 as i32;
            if !(1..=64).contains(&fbits) {
                return None;
            }
            let emask: u128 = if dbl {
                u64::MAX as u128
            } else {
                u32::MAX as u128
            };
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let bits = (src >> (lane * esize)) & emask;
                let v: u128 = if opc == 28 {
                    // SCVTF/UCVTF fixed-point: value / 2^fbits.
                    let f = if u {
                        bits as f64
                    } else {
                        sign_extend_128(bits, esize as usize) as f64
                    } / (1u64 << fbits.min(63)) as f64
                        / if fbits == 64 { 2.0 } else { 1.0 };
                    if dbl {
                        f.to_bits() as u128
                    } else {
                        (f as f32).to_bits() as u128
                    }
                } else {
                    // FCVTZS/FCVTZU fixed-point: trunc(value * 2^fbits),
                    // saturating to the destination integer range.
                    let f = if dbl {
                        f64::from_bits(bits as u64)
                    } else {
                        f32::from_bits(bits as u32) as f64
                    };
                    let scaled = f * (1u64 << fbits.min(63)) as f64
                        * if fbits == 64 { 2.0 } else { 1.0 };
                    if scaled.is_nan() {
                        0
                    } else if u {
                        let max = if dbl { u64::MAX as f64 } else { u32::MAX as f64 };
                        let t = scaled.trunc();
                        if t <= 0.0 {
                            0
                        } else if t >= max {
                            max as u64 as u128
                        } else {
                            t as u64 as u128
                        }
                    } else if dbl {
                        let t = scaled.trunc();
                        if t <= i64::MIN as f64 {
                            i64::MIN as u64 as u128
                        } else if t >= i64::MAX as f64 {
                            i64::MAX as u128
                        } else {
                            (t as i64) as u64 as u128
                        }
                    } else {
                        let t = scaled.trunc();
                        if t <= i32::MIN as f64 {
                            (i32::MIN as u32) as u128
                        } else if t >= i32::MAX as f64 {
                            (i32::MAX as u32) as u128
                        } else {
                            (t as i32 as u32) as u128
                        }
                    }
                };
                out |= (v & emask) << (lane * esize);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        let esize: u32 = if immh & 8 != 0 {
            64
        } else if immh & 4 != 0 {
            32
        } else if immh & 2 != 0 {
            16
        } else {
            8
        };
        if opc == 12 || opc == 14 {
            // SQSHLU (opc 12, U=1): signed source, unsigned
            // saturating destination. SQSHL/UQSHL (opc 14).
            if opc == 12 && !u {
                return None;
            }
            let shift = imm7 - esize;
            let emask: u128 = if esize == 64 {
                u64::MAX as u128
            } else {
                (1u128 << esize) - 1
            };
            let lanes = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / esize
            };
            let mut out: u128 = 0;
            for lane in 0..lanes {
                let av = (src >> (lane * esize)) & emask;
                let v = if opc == 12 {
                    let sa = sign_extend_128(av, esize as usize);
                    let wide = sa << shift;
                    let hi = (1i128 << esize) - 1;
                    (wide.clamp(0, hi) as u128) & emask
                } else if u {
                    let wide = (av as i128) << shift;
                    let hi = (1i128 << esize) - 1;
                    (wide.clamp(0, hi) as u128) & emask
                } else {
                    let sa = sign_extend_128(av, esize as usize);
                    let wide = sa << shift;
                    let lo = -(1i128 << (esize - 1));
                    let hi = (1i128 << (esize - 1)) - 1;
                    (wide.clamp(lo, hi) as u128) & emask
                };
                out |= (v & emask) << (lane * esize);
            }
            cpu.v[rd] = out;
            return Some(Step::Continue);
        }
        // Narrowing shifts: esize is the destination element
        // size, source lanes are twice as wide, shift is
        // 2*esize-imm7, Q writes the high half of the dest.
        if scalar {
            return None;
        }
        let dst_bits = esize;
        let src_bits = esize * 2;
        if src_bits > 64 {
            return None;
        }
        let shift = 2 * dst_bits - imm7;
        // The source is always the full 128-bit register; the
        // narrowed result fills one 64-bit half of the dest.
        let lanes = 64 / dst_bits;
        let smask: u128 = if src_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << src_bits) - 1
        };
        let dmask: u128 = (1u128 << dst_bits) - 1;
        let rounding = opc == 17 || opc == 19;
        let round_bit: i128 = if rounding && shift > 0 {
            1i128 << (shift - 1)
        } else {
            0
        };
        let mut result: u128 = 0;
        for lane in 0..lanes {
            let av = (src >> (lane * src_bits)) & smask;
            let sa = sign_extend_128(av, src_bits as usize);
            let v: u128 = match (u, opc) {
                // SHRN/RSHRN: arithmetic shift, truncate.
                (false, 16) | (false, 17) => {
                    (((sa + round_bit) >> shift) as u128) & dmask
                }
                // SQSHRUN/SQRSHRUN: arithmetic shift, saturate unsigned.
                (true, 16) | (true, 17) => {
                    let r = (sa + round_bit) >> shift;
                    let hi = (1i128 << dst_bits) - 1;
                    (r.clamp(0, hi) as u128) & dmask
                }
                // SQSHRN/SQRSHRN: arithmetic shift, saturate signed.
                (false, 18) | (false, 19) => {
                    let r = (sa + round_bit) >> shift;
                    let lo = -(1i128 << (dst_bits - 1));
                    let hi = (1i128 << (dst_bits - 1)) - 1;
                    (r.clamp(lo, hi) as u128) & dmask
                }
                // UQSHRN/UQRSHRN: logical shift, saturate unsigned.
                _ => {
                    let r = (av as i128 + round_bit) >> shift;
                    let hi = (1i128 << dst_bits) - 1;
                    (r.clamp(0, hi) as u128) & dmask
                }
            };
            result |= (v & dmask) << (lane * dst_bits);
        }
        cpu.v[rd] = if q {
            (cpu.v[rd] & (u64::MAX as u128)) | (result << 64)
        } else {
            result
        };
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
    // SIMD TBL/TBX: byte table lookup over 1-4 consecutive registers
    // starting at Rn, indexed by Rm bytes; out-of-range indices give
    // 0 (TBL) or keep the old destination byte (TBX). Compilers emit
    // it for byte shuffles (e.g. tbl v20.16b, {v25..v28}, v7.16b).
    if (insn & 0xBF20_8C00) == 0x0E00_0000 {
        let q = (insn >> 30) & 1 != 0;
        let rm = ((insn >> 16) & 31) as usize;
        let len = ((insn >> 13) & 3) as usize;
        let tbx = (insn >> 12) & 1 != 0;
        let rn = ((insn >> 5) & 31) as usize;
        let rd = (insn & 31) as usize;
        let nbytes = if q { 16 } else { 8 };
        let table_len = (len + 1) * 16;
        let idx = cpu.v[rm];
        let mut res = if tbx { cpu.v[rd] } else { 0 };
        for i in 0..nbytes {
            let index = ((idx >> (i * 8)) & 0xFF) as usize;
            if index < table_len {
                let reg = cpu.v[(rn + index / 16) & 31];
                let byte = (reg >> ((index % 16) * 8)) & 0xFF;
                res = (res & !(0xFFu128 << (i * 8))) | (byte << (i * 8));
            } else if !tbx {
                res &= !(0xFFu128 << (i * 8));
            }
        }
        cpu.v[rd] = if q { res } else { res & (u64::MAX as u128) };
        return Some(Step::Continue);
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
    // SIMD SHRN / SHRN2: e.g. shrn v5.8b, v2.8h, #0x4 (0x0f0c8445).
    // immh == 0 is the modified-immediate class instead (movi
    // v1.8h, #16 shares this mask), so fall through to it below.
    if (insn & 0xBF80_FC00) == 0x0F00_8400 && (insn >> 19) & 0xF != 0 {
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

    // AdvSIMD modified immediate: MOVI/MVN/ORR/BIC (e.g. MOVI
    // v31.16b, #0 = 0x4f00041f). cmode picks the element size and
    // shift; cmode bit 0 (outside the 8/64-bit forms) makes it a
    // read-modify-write ORR (op=0) or BIC (op=1) against the old
    // destination instead of a plain move. Treating BIC as a move
    // broke glibc strrchr, which clears bits of its 0x33 match
    // pattern with `bic v4.8h, #0xf0` between scan blocks — every
    // result came back as the end of the first aligned block, which
    // is how dpkg ended up opening '/var/lib/dpkg/st'.
    if (insn & 0x9FF8_0400) == 0x0F00_0400 {
        let q = (insn >> 30) & 1 != 0;
        let op = (insn >> 29) & 1;
        let cmode = (insn >> 12) & 0xF;
        let abc = (insn >> 16) & 7;
        let defgh = (insn >> 5) & 0x1F;
        let imm8 = ((abc << 5) | defgh) as u128;
        let rd = (insn & 31) as usize;
        let rep32 = |w: u128| w | (w << 32) | (w << 64) | (w << 96);
        let rep16 = |h: u128| {
            let mut v = 0u128;
            for i in 0..8 {
                v |= h << (i * 16);
            }
            v
        };
        // (expanded immediate, is read-modify-write)
        let (imm, rmw) = match cmode {
            0x0..=0x7 => {
                let shift = ((cmode >> 1) & 3) * 8;
                (rep32(imm8 << shift), cmode & 1 != 0)
            }
            0x8..=0xB => {
                let shift = ((cmode >> 1) & 1) * 8;
                (rep16(imm8 << shift), cmode & 1 != 0)
            }
            0xC => (rep32((imm8 << 8) | 0xFF), false),
            0xD => (rep32((imm8 << 16) | 0xFFFF), false),
            0xE if op == 0 => (u128::from_ne_bytes([imm8 as u8; 16]), false),
            0xE => {
                let mut v = 0u64;
                for i in 0..8 {
                    if ((imm8 >> i) & 1) != 0 {
                        v |= 0xFFu64 << (i * 8);
                    }
                }
                ((v as u128) | ((v as u128) << 64), false)
            }
            // cmode 0xF is FMOV (vector, immediate): op=0 is
            // .4S/.2S, op=1 is .2D, imm8 is VFPExpandImm.
            0xF => {
                let imm8 = imm8 as u64;
                let sign = (imm8 >> 7) & 1;
                let b = (imm8 >> 6) & 1;
                let cd = (imm8 >> 4) & 3;
                let frac = imm8 & 0xF;
                if op == 1 {
                    let exp = ((b ^ 1) << 10) | (if b != 0 { 0xFF << 2 } else { 0 }) | cd;
                    let bits = (sign << 63) | (exp << 52) | (frac << 48);
                    ((bits as u128) | ((bits as u128) << 64), false)
                } else {
                    let exp = ((b ^ 1) << 7) | (if b != 0 { 0x1F << 2 } else { 0 }) | cd;
                    let bits = (sign << 31) | (exp << 23) | (frac << 19);
                    (rep32(bits as u128), false)
                }
            }
            _ => return None,
        };
        let val = if rmw {
            if op == 0 {
                cpu.v[rd] | imm // ORR
            } else {
                cpu.v[rd] & !imm // BIC
            }
        } else if op == 1 && cmode < 0xE {
            !imm // MVN
        } else {
            imm // MOVI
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

    // Pair exclusives + CASP. These must be claimed before the
    // broad acquire/release mask below, whose bits29-24 pattern
    // also matches them and would decode them as single
    // loads/stores (LDXP as LDAXR of Rt only, STXP/CASP as a
    // single store). Encodings mirror dbt.rs exactly.
    // LDXP/LDAXP: sf 0 001000 0 1 1 11111 o0 Rt2 Rn Rt
    // CASP: sz 001000 0 A 1 Rs R 11111 Rn Rt (bit30: 0=W pair, 1=X pair)
    // STXP/STLXP: sf 0 001000 0 0 1 Rs o0 Rt2 Rn Rt
    // Single-thread semantics as below: STXP always succeeds.
    if (insn & 0x3FFF_0000) == 0x087F_0000
        || (insn & 0xBFA0_7C00) == 0x0820_7C00
        || (insn & 0x3FE0_0000) == 0x0820_0000
    {
        let is_casp = (insn & 0xBFA0_7C00) == 0x0820_7C00;
        let is_load = (insn & 0x3FFF_0000) == 0x087F_0000;
        let size64 = if is_casp {
            (insn >> 30) & 1 != 0
        } else {
            (insn >> 31) & 1 != 0
        };
        let half: u64 = if size64 { 8 } else { 4 };
        let rs = (insn >> 16) & 31;
        let rt2 = (insn >> 10) & 31;
        let rn = (insn >> 5) & 31;
        let rt = insn & 31;
        let addr = cpu.rx_sp(rn);
        let read_half = |mem: &GuestMemory, a: u64| -> Result<u64, crate::memory::MemError> {
            if size64 {
                mem.read_u64(a)
            } else {
                mem.read_u32(a).map(u64::from)
            }
        };
        let write_half = |mem: &mut GuestMemory, a: u64, v: u64| -> Result<(), crate::memory::MemError> {
            if size64 {
                mem.write_u64(a, v)
            } else {
                mem.write_u32(a, v as u32)
            }
        };
        let r = if is_load {
            read_half(mem, addr).and_then(|lo| {
                read_half(mem, addr.wrapping_add(half)).map(|hi| {
                    cpu.wx(rt, lo, size64);
                    cpu.wx(rt2, hi, size64);
                })
            })
        } else if is_casp {
            // Rs/Rt name even register pairs; compare memory with
            // Rs pair, store Rt pair on match, Rs pair gets old.
            read_half(mem, addr).and_then(|lo| {
                read_half(mem, addr.wrapping_add(half)).and_then(|hi| {
                    let mask = if size64 { u64::MAX } else { 0xFFFF_FFFF };
                    if lo == cpu.rx(rs) & mask && hi == cpu.rx(rs + 1) & mask {
                        let (nlo, nhi) = (cpu.rx(rt), cpu.rx(rt + 1));
                        write_half(mem, addr, nlo)
                            .and_then(|()| write_half(mem, addr.wrapping_add(half), nhi))?;
                    }
                    cpu.wx(rs, lo, size64);
                    cpu.wx(rs + 1, hi, size64);
                    Ok(())
                })
            })
        } else {
            let (lo, hi) = (cpu.rx(rt), cpu.rx(rt2));
            write_half(mem, addr, lo)
                .and_then(|()| write_half(mem, addr.wrapping_add(half), hi))
                .map(|()| cpu.wx(rs, 0, false))
        };
        return Some(match r {
            Ok(()) => Step::Continue,
            Err(e) => Step::Fault(e),
        });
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
