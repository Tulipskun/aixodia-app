use crate::cpu::{Cpu, Pstate, Step};
use crate::memory::GuestMemory;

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
                ((t + (1i128 << (se - 1))) >> se) as u128
            } else if sub {
                av.wrapping_sub(bv)
            } else {
                av.wrapping_add(bv)
            };
            res |= (lane & dmask) << (i * de);
        }
        cpu.v[rd] = res;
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
