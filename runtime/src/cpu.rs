use crate::memory::{GuestMemory, MemError};

#[derive(Debug, Default, Clone, Copy)]
pub struct Pstate {
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
}

#[derive(Debug, Clone)]
pub struct Cpu {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: Pstate,
    pub tpidr_el0: u64,
    pub v: [u128; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Continue,
    Syscall(u16),
    Brk(u16),
    Fault(MemError),
    Undefined(u32, u64),
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

fn sext(v: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((v << shift) as i64) >> shift
}

impl Cpu {
    pub fn new(entry: u64, sp: u64) -> Self {
        Self {
            x: [0; 31],
            sp,
            pc: entry,
            pstate: Pstate::default(),
            tpidr_el0: 0,
            v: [0; 32],
        }
    }

    #[inline]
    pub fn rx(&self, r: u32) -> u64 {
        if r == 31 {
            0
        } else {
            self.x[r as usize]
        }
    }

    #[inline]
    pub fn rx_sp(&self, r: u32) -> u64 {
        if r == 31 {
            self.sp
        } else {
            self.x[r as usize]
        }
    }

    #[inline]
    pub fn wx(&mut self, r: u32, v: u64, is64: bool) {
        if r != 31 {
            self.x[r as usize] = if is64 { v } else { v as u32 as u64 };
        }
    }

    #[inline]
    pub fn wx_sp(&mut self, r: u32, v: u64, is64: bool) {
        let val = if is64 { v } else { v as u32 as u64 };
        if r == 31 {
            self.sp = val;
        } else {
            self.x[r as usize] = val;
        }
    }

    pub(crate) fn cond_holds(&self, cond: u32) -> bool {
        let p = self.pstate;
        let base = match (cond >> 1) & 0x7 {
            0 => p.z,                // EQ / NE
            1 => p.c,                // CS / CC
            2 => p.n,                // MI / PL
            3 => p.v,                // VS / VC
            4 => p.c && !p.z,        // HI / LS
            5 => p.n == p.v,         // GE / LT
            6 => p.n == p.v && !p.z, // GT / LE
            _ => true,               // AL
        };
        if (cond & 1) == 1 && (cond & 0xE) != 0xE {
            !base
        } else {
            base
        }
    }

    fn add_flags(&mut self, a: u64, b: u64, is64: bool, sub: bool) -> u64 {
        if is64 {
            let rhs = if sub { !b } else { b };
            let (r1, c1) = a.overflowing_add(rhs);
            let (res, c2) = r1.overflowing_add(if sub { 1 } else { 0 });
            let n = (res as i64) < 0;
            let z = res == 0;
            let v = ((a ^ res) & (rhs ^ res)) >> 63 != 0;
            self.pstate = Pstate {
                n,
                z,
                c: c1 || c2,
                v,
            };
            res
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let rhs = if sub { !b32 } else { b32 };
            let (r1, c1) = a32.overflowing_add(rhs);
            let (res, c2) = r1.overflowing_add(if sub { 1 } else { 0 });
            let n = (res as i32) < 0;
            let z = res == 0;
            let v = ((a32 ^ res) & (rhs ^ res)) >> 31 != 0;
            self.pstate = Pstate {
                n,
                z,
                c: c1 || c2,
                v,
            };
            res as u64
        }
    }

    pub fn step(&mut self, mem: &mut GuestMemory) -> Step {
        let pc = self.pc;
        let insn = match mem.read_u32(pc) {
            Ok(w) => w,
            Err(e) => return Step::Fault(e),
        };
        self.pc = pc + 4;

        // NOP
        if insn == 0xD503_201F {
            return Step::Continue;
        }
        // SVC #imm16
        if (insn & 0xFFE0_001F) == 0xD400_0001 {
            return Step::Syscall(((insn >> 5) & 0xFFFF) as u16);
        }
        // BRK #imm16
        if (insn & 0xFFE0_001F) == 0xD420_0000 {
            return Step::Brk(((insn >> 5) & 0xFFFF) as u16);
        }
        // B / BL
        if (insn & 0x7C00_0000) == 0x1400_0000 {
            let link = (insn >> 31) != 0;
            let off = sext((insn & 0x03FF_FFFF) as u64, 26) << 2;
            if link {
                self.x[30] = self.pc;
            }
            let target = pc.wrapping_add(off as u64);
            self.pc = target;
            return Step::Continue;
        }
        // BR / BLR / RET
        if (insn & 0xFE1F_FC1F) == 0xD61F_0000
            || (insn & 0xFE1F_FC1F) == 0xD63F_0000
            || (insn & 0xFFFF_FC1F) == 0xD65F_0000
        {
            let op = (insn >> 21) & 3;
            let rn = (insn >> 5) & 31;
            let target = self.rx(rn);
            if op == 1 {
                self.x[30] = self.pc;
            }
            self.pc = target;
            return Step::Continue;
        }
        // B.cond
        if (insn & 0xFF00_0010) == 0x5400_0000 {
            if self.cond_holds(insn & 0xF) {
                let off = sext(((insn >> 5) & 0x7FFFF) as u64, 19) << 2;
                self.pc = pc.wrapping_add(off as u64);
            }
            return Step::Continue;
        }
        // CBZ / CBNZ
        if (insn & 0x7E00_0000) == 0x3400_0000 {
            let is64 = (insn >> 31) != 0;
            let nz = (insn >> 24) & 1 != 0;
            let rt = insn & 31;
            let val = if is64 {
                self.rx(rt)
            } else {
                self.rx(rt) as u32 as u64
            };
            if (val != 0) == nz {
                let off = sext(((insn >> 5) & 0x7FFFF) as u64, 19) << 2;
                self.pc = pc.wrapping_add(off as u64);
            }
            return Step::Continue;
        }
        // TBZ / TBNZ
        if (insn & 0x7E00_0000) == 0x3600_0000 {
            let bit = (((insn >> 31) & 1) << 5) | ((insn >> 19) & 31);
            let nz = (insn >> 24) & 1 != 0;
            let rt = insn & 31;
            let set = ((self.rx(rt) >> bit) & 1) != 0;
            if set == nz {
                let off = sext(((insn >> 5) & 0x3FFF) as u64, 14) << 2;
                self.pc = pc.wrapping_add(off as u64);
            }
            return Step::Continue;
        }
        // ADR / ADRP
        if (insn & 0x1F00_0000) == 0x1000_0000 {
            let is_page = (insn >> 31) != 0;
            let immlo = ((insn >> 29) & 3) as u64;
            let immhi = ((insn >> 5) & 0x7FFFF) as u64;
            let imm = sext((immhi << 2) | immlo, 21);
            let rd = insn & 31;
            let res = if is_page {
                (pc & !0xFFF).wrapping_add((imm << 12) as u64)
            } else {
                pc.wrapping_add(imm as u64)
            };
            self.wx(rd, res, true);
            return Step::Continue;
        }
        // MOVN / MOVZ / MOVK
        if (insn & 0x1F80_0000) == 0x1280_0000 {
            let is64 = (insn >> 31) != 0;
            let opc = (insn >> 29) & 3;
            let hw = ((insn >> 21) & 3) * 16;
            let imm = ((insn >> 5) & 0xFFFF) as u64;
            let rd = insn & 31;
            let res = match opc {
                0 => !(imm << hw),
                2 => imm << hw,
                3 => {
                    let cur = self.rx(rd);
                    let mask = !(0xFFFFu64 << hw);
                    (cur & mask) | (imm << hw)
                }
                _ => return Step::Undefined(insn, pc),
            };
            self.wx(rd, res, is64);
            return Step::Continue;
        }
        // ADD / ADDS / SUB / SUBS (immediate)
        if (insn & 0x1F00_0000) == 0x1100_0000 {
            let is64 = (insn >> 31) != 0;
            let sub = (insn >> 30) & 1 != 0;
            let set_flags = (insn >> 29) & 1 != 0;
            let sh = (insn >> 22) & 1;
            let imm12 = ((insn >> 10) & 0xFFF) as u64;
            let imm = if sh != 0 { imm12 << 12 } else { imm12 };
            let rn = (insn >> 5) & 31;
            let rd = insn & 31;
            let a = self.rx_sp(rn);
            let res = if set_flags {
                self.add_flags(a, imm, is64, sub)
            } else if sub {
                a.wrapping_sub(imm)
            } else {
                a.wrapping_add(imm)
            };
            if set_flags {
                self.wx(rd, res, is64);
            } else {
                self.wx_sp(rd, res, is64);
            }
            return Step::Continue;
        }
        // ADC / ADCS / SBC / SBCS (add/subtract with carry)
        let adc_op = insn & 0x7FE0_FC00;
        if adc_op == 0x1A00_0000
            || adc_op == 0x3A00_0000
            || adc_op == 0x5A00_0000
            || adc_op == 0x7A00_0000
        {
            let is64 = (insn >> 31) != 0;
            let sub = (insn >> 30) & 1 != 0;
            let set_flags = (insn >> 29) & 1 != 0;
            let rm = (insn >> 16) & 31;
            let rn = (insn >> 5) & 31;
            let rd = insn & 31;
            let a = if is64 { self.rx(rn) } else { self.rx(rn) as u32 as u64 };
            let b = if is64 { self.rx(rm) } else { self.rx(rm) as u32 as u64 };
            let carry_in = self.pstate.c as u64;
            if is64 {
                let rhs = if sub { !b } else { b };
                let (r1, c1) = a.overflowing_add(rhs);
                let (res, c2) = r1.overflowing_add(carry_in);
                if set_flags {
                    let n = (res as i64) < 0;
                    let z = res == 0;
                    let v = ((a ^ res) & (rhs ^ res)) >> 63 != 0;
                    self.pstate = Pstate { n, z, c: c1 || c2, v };
                }
                self.wx(rd, res, true);
            } else {
                let a = a as u32;
                let b = b as u32;
                let rhs = if sub { !b } else { b };
                let (r1, c1) = a.overflowing_add(rhs);
                let (res, c2) = r1.overflowing_add(carry_in as u32);
                if set_flags {
                    let n = (res as i32) < 0;
                    let z = res == 0;
                    let v = ((a ^ res) & (rhs ^ res)) >> 31 != 0;
                    self.pstate = Pstate { n, z, c: c1 || c2, v };
                }
                self.wx(rd, res as u64, false);
            }
            return Step::Continue;
        }
        // ADD / ADDS / SUB / SUBS (shifted register)
        if (insn & 0x1F20_0000) == 0x0B00_0000 {
            let is64 = (insn >> 31) != 0;
            let sub = (insn >> 30) & 1 != 0;
            let set_flags = (insn >> 29) & 1 != 0;
            let shift_ty = (insn >> 22) & 3;
            let rm = (insn >> 16) & 31;
            let imm6 = (insn >> 10) & 63;
            let rn = (insn >> 5) & 31;
            let rd = insn & 31;
            let mut b = if is64 {
                self.rx(rm)
            } else {
                self.rx(rm) as u32 as u64
            };
            b = match shift_ty {
                0 => b.wrapping_shl(imm6),
                1 => b.wrapping_shr(imm6),
                2 => {
                    if is64 {
                        (b as i64).wrapping_shr(imm6) as u64
                    } else {
                        (b as u32 as i32).wrapping_shr(imm6) as u32 as u64
                    }
                }
                _ => return Step::Undefined(insn, pc),
            };
            let a = self.rx(rn);
            let res = if set_flags {
                self.add_flags(a, b, is64, sub)
            } else if sub {
                a.wrapping_sub(b)
            } else {
                a.wrapping_add(b)
            };
            self.wx(rd, res, is64);
            return Step::Continue;
        }
        // Logical shifted register (AND/ORR/EOR/ANDS, incl. MOV alias)
        if (insn & 0x1F00_0000) == 0x0A00_0000 {
            let is64 = (insn >> 31) != 0;
            let opc = (insn >> 29) & 3;
            let shift_ty = (insn >> 22) & 3;
            let n_bit = (insn >> 21) & 1 != 0;
            let rm = (insn >> 16) & 31;
            let imm6 = (insn >> 10) & 63;
            let rn = (insn >> 5) & 31;
            let rd = insn & 31;
            let mut b = if is64 {
                self.rx(rm)
            } else {
                self.rx(rm) as u32 as u64
            };
            b = match shift_ty {
                0 => b.wrapping_shl(imm6),
                1 => b.wrapping_shr(imm6),
                2 => {
                    if is64 {
                        (b as i64).wrapping_shr(imm6) as u64
                    } else {
                        (b as u32 as i32).wrapping_shr(imm6) as u32 as u64
                    }
                }
                3 => {
                    if is64 {
                        b.rotate_right(imm6)
                    } else {
                        (b as u32).rotate_right(imm6) as u64
                    }
                }
                _ => unreachable!(),
            };
            if n_bit {
                b = !b;
            }
            let a = self.rx(rn);
            let res = match opc {
                0 | 3 => a & b,
                1 => a | b,
                2 => a ^ b,
                _ => unreachable!(),
            };
            if opc == 3 {
                let n = if is64 {
                    (res as i64) < 0
                } else {
                    (res as i32) < 0
                };
                let z = if is64 { res == 0 } else { (res as u32) == 0 };
                self.pstate = Pstate {
                    n,
                    z,
                    c: false,
                    v: false,
                };
            }
            self.wx(rd, res, is64);
            return Step::Continue;
        }
        // LDP / STP (64-bit signed offset / pre / post)
        if (insn & 0xFFC0_0000) == 0xA900_0000
            || (insn & 0xFFC0_0000) == 0xA940_0000
            || (insn & 0xFFC0_0000) == 0xA980_0000
            || (insn & 0xFFC0_0000) == 0xA9C0_0000
            || (insn & 0xFFC0_0000) == 0xA880_0000
            || (insn & 0xFFC0_0000) == 0xA8C0_0000
        {
            let load = (insn >> 22) & 1 != 0;
            let mode = (insn >> 23) & 3; // 1=post, 2=signed, 3=pre
            let imm7 = sext(((insn >> 15) & 0x7F) as u64, 7) << 3;
            let rt2 = (insn >> 10) & 31;
            let rn = (insn >> 5) & 31;
            let rt = insn & 31;
            let base = self.rx_sp(rn);
            let addr = if mode == 1 {
                base
            } else {
                base.wrapping_add(imm7 as u64)
            };
            let r = if load {
                match (mem.read_u64(addr), mem.read_u64(addr + 8)) {
                    (Ok(v1), Ok(v2)) => {
                        self.wx(rt, v1, true);
                        self.wx(rt2, v2, true);
                        Ok(())
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                mem.write_u64(addr, self.rx(rt))
                    .and_then(|_| mem.write_u64(addr + 8, self.rx(rt2)))
            };
            if let Err(e) = r {
                return Step::Fault(e);
            }
            if mode == 1 || mode == 3 {
                self.wx_sp(rn, base.wrapping_add(imm7 as u64), true);
            }
            return Step::Continue;
        }
        // LDR / STR (unsigned immediate offset) for B/H/W/X.
        // opc (bits 23-22) is the operation: 0=STR, 1=LDR, 2=LDRS to a
        // 64-bit register, 3=LDRS to a 32-bit register. Reading bit 22
        // alone as "load" executed LDRSW (opc=2) as a store — GNU ls
        // died the first time it sign-loaded an index. The imm9 and
        // register-offset forms in cpu_ext already decode opc this way.
        if (insn & 0x3F00_0000) == 0x3900_0000 {
            let size = (insn >> 30) & 3; // 0=B,1=H,2=W,3=X
            let opc = (insn >> 22) & 3;
            let imm12 = ((insn >> 10) & 0xFFF) as u64;
            let rn = (insn >> 5) & 31;
            let rt = insn & 31;
            let addr = self.rx_sp(rn).wrapping_add(imm12 << size);
            // size=3 with opc=2 in this space is PRFM (prefetch), a hint.
            if opc >= 2 && size == 3 {
                return Step::Continue;
            }
            let r = if opc == 0 {
                match size {
                    0 => mem.write_u8(addr, self.rx(rt) as u8),
                    1 => mem.write_u16(addr, self.rx(rt) as u16),
                    2 => mem.write_u32(addr, self.rx(rt) as u32),
                    _ => mem.write_u64(addr, self.rx(rt)),
                }
            } else {
                let signed = opc >= 2;
                let dst64 = if signed { opc == 2 } else { size == 3 };
                match size {
                    0 => mem.read_u8(addr).map(|v| {
                        self.wx(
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
                        self.wx(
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
                        self.wx(
                            rt,
                            if signed {
                                v as i32 as i64 as u64
                            } else {
                                v as u64
                            },
                            dst64,
                        )
                    }),
                    _ => mem.read_u64(addr).map(|v| self.wx(rt, v, true)),
                }
            };
            return match r {
                Ok(()) => Step::Continue,
                Err(e) => Step::Fault(e),
            };
        }
        // MRS/MSR TPIDR_EL0
        // MRS FPCR / FPSR: the runtime does no FP exception tracking,
        // so both read as zero.
        if insn & 0xFFFF_FFE0 == 0xD53B_4400 || insn & 0xFFFF_FFE0 == 0xD53B_4420 {
            self.wx(insn & 31, 0, true);
            return Step::Continue;
        }
        if insn & 0xFFFF_FFE0 == 0xD53B_D040 {
            self.wx(insn & 31, self.tpidr_el0, true);
            return Step::Continue;
        }
        if insn & 0xFFFF_FFE0 == 0xD51B_D040 {
            self.tpidr_el0 = self.rx(insn & 31);
            return Step::Continue;
        }
        // CSEL / CSINC
        if (insn & 0x1FE0_0800) == 0x1A80_0000 {
            let is64 = (insn >> 31) != 0;
            let op = (insn >> 30) & 1;
            let o2 = (insn >> 10) & 1;
            let cond = (insn >> 12) & 0xF;
            let rm = (insn >> 16) & 31;
            let rn = (insn >> 5) & 31;
            let rd = insn & 31;
            let v = if self.cond_holds(cond) {
                self.rx(rn)
            } else {
                let mut m = self.rx(rm);
                if op != 0 {
                    m = !m;
                }
                if o2 != 0 {
                    m = m.wrapping_add(1);
                }
                m
            };
            self.wx(rd, v, is64);
            return Step::Continue;
        }

        if let Some(s) = crate::cpu_ext::step_ext(self, mem, insn, pc) {
            return s;
        }
        Step::Undefined(insn, pc)
    }
}
