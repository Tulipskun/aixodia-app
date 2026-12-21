pub mod cpu;
pub mod cpu_ext;
pub mod elf;
#[cfg(target_os = "android")]
pub mod jni;
pub mod memory;
pub mod runtime;
pub mod syscall;
pub mod vfs;

#[cfg(test)]
mod tests {
    use crate::memory::{GuestMemory, Prot};
    use crate::runtime::{RunResult, Runtime};
    use std::path::PathBuf;

    // Encodes MOVZ Xd, #imm16
    fn movz(rd: u32, imm16: u16) -> u32 {
        0xD280_0000 | ((imm16 as u32) << 5) | rd
    }
    // Encodes ADD Xd, Xn, #imm12
    fn add_imm(rd: u32, rn: u32, imm12: u16) -> u32 {
        0x9100_0000 | ((imm12 as u32) << 10) | (rn << 5) | rd
    }
    // Encodes ADR Xd, #offset (small positive byte offset)
    fn adr(rd: u32, off: u32) -> u32 {
        let immlo = off & 3;
        let immhi = (off >> 2) & 0x7FFFF;
        0x1000_0000 | (immlo << 29) | (immhi << 5) | rd
    }
    const SVC0: u32 = 0xD400_0001;

    #[test]
    fn executes_write_and_exit_group_syscalls() {
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        let code_base = 0x0040_0000u64;
        rt.mem.map_fixed(code_base, 4096, Prot::RWX);

        let insns = [
            movz(0, 1),  // fd = 1 (stdout)
            adr(1, 28),  // buf = pc + 28 ("hi!\n")
            movz(2, 4),  // len = 4
            movz(8, 64), // SYS_write
            SVC0,
            movz(0, 42), // exit code = 42
            movz(8, 94), // SYS_exit_group
            SVC0,
        ];
        for (i, w) in insns.iter().enumerate() {
            rt.mem.write_u32(code_base + (i as u64) * 4, *w).unwrap();
        }
        // pc of adr is code_base + 4, +28 = code_base + 32
        rt.mem.write_bytes(code_base + 32, b"hi!\n").unwrap();

        rt.cpu = crate::cpu::Cpu::new(code_base, 0x007f_ffff_0000);
        assert_eq!(rt.run(100), RunResult::Exited(42));
        assert_eq!(&rt.vfs.stdout_buf, b"hi!\n");
    }

    #[test]
    fn vfs_blocks_parent_dir_escape() {
        let vfs = crate::vfs::Vfs::new(PathBuf::from("/data/debian"));
        assert_eq!(
            vfs.resolve("/etc/../../shadow"),
            PathBuf::from("/data/debian/shadow")
        );
    }

    #[test]
    fn add_and_brk_memory_roundtrip() {
        let mut mem = GuestMemory::new();
        let p = mem.map_anon(4096, Prot::RW);
        mem.write_u64(p, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(mem.read_u64(p).unwrap(), 0x1122_3344_5566_7788);
        let mut cpu = crate::cpu::Cpu::new(p, p + 4096);
        mem.write_u32(p + 16, movz(1, 10)).unwrap();
        mem.write_u32(p + 20, add_imm(2, 1, 32)).unwrap();
        cpu.pc = p + 16;
        cpu.step(&mut mem);
        cpu.step(&mut mem);
        assert_eq!(cpu.rx(2), 42);
    }

    #[test]
    fn test_cpu_ext_instructions() {
        use crate::cpu_ext::decode_bit_masks;
        assert_eq!(decode_bit_masks(1, 0, 0, true), Some(1));
        assert_eq!(decode_bit_masks(1, 3, 0, true), Some(0xF));
        assert_eq!(decode_bit_masks(0, 7, 0, false), Some(0xFF));

        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        cpu.wx(1, 100, true);
        cpu.wx(2, 7, true);
        // UDIV X3, X1, X2  (0x9AC20823)
        mem.write_u32(base, 0x9AC2_0823).unwrap();
        // MADD X4, X3, X2, X1  (0x9B020464) -> 100 + 14*7 = 198
        mem.write_u32(base + 4, 0x9B02_0464).unwrap();
        // CLZ X5, X2 (0xDAC01045) -> 61
        mem.write_u32(base + 8, 0xDAC0_1045).unwrap();
        // DMB SY (0xD5033FBF)
        mem.write_u32(base + 12, 0xD503_3FBF).unwrap();
        for _ in 0..4 {
            assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        }
        assert_eq!(cpu.rx(3), 14);
        assert_eq!(cpu.rx(4), 198);
        assert_eq!(cpu.rx(5), 61);
    }

    #[test]
    fn simd_ldr_str_imm9_and_register_offset() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, pc: &mut u64, insn: u32| {
            mem.write_u32(*pc, insn).unwrap();
            cpu.pc = *pc;
            *pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        let mut pc = base;

        // stur d0, [x0, #-8]  (0xFC1F8000): imm9, no writeback
        cpu.wx(0, base + 64, true);
        cpu.v[0] = 0xAABB_CCDD_EEFF_0011u128;
        run(&mut cpu, &mut mem, &mut pc, 0xFC1F_8000);
        assert_eq!(mem.read_u64(base + 56).unwrap(), 0xAABB_CCDD_EEFF_0011);
        assert_eq!(mem.read_u64(base + 64).unwrap(), 0);
        assert_eq!(cpu.rx(0), base + 64);

        // ldur q6, [x8, #-16]  (0x3CDF0106): 128-bit load, zero-seeds whole reg
        cpu.wx(8, base + 64, true);
        mem.write_u64(base + 48, 0x0123_4567_89AB_CDEF).unwrap();
        mem.write_u64(base + 56, 0xFEDC_BA98_7654_3210).unwrap();
        cpu.v[6] = u128::MAX;
        run(&mut cpu, &mut mem, &mut pc, 0x3CDF_0106);
        assert_eq!(cpu.v[6], 0xFEDC_BA98_7654_3210_0123_4567_89AB_CDEFu128);

        // str q0, [x0, #-16]!  (0x3C9F0C00): pre-index writes base back
        cpu.wx(0, base + 64, true);
        cpu.v[0] = 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFFu128;
        run(&mut cpu, &mut mem, &mut pc, 0x3C9F_0C00);
        assert_eq!(cpu.rx(0), base + 48);
        assert_eq!(mem.read_u64(base + 48).unwrap(), 0x8899_AABB_CCDD_EEFF);
        assert_eq!(mem.read_u64(base + 56).unwrap(), 0x0011_2233_4455_6677);

        // ldr q1, [x2], #16  (0x3CC10441): post-index writes base back
        cpu.wx(2, base + 48, true);
        run(&mut cpu, &mut mem, &mut pc, 0x3CC1_0441);
        assert_eq!(cpu.rx(2), base + 64);
        assert_eq!(cpu.v[1], cpu.v[0]);

        // ldur h2, [x3, #-2]  (0x7C5FE062): sub-64 load zeroes upper bits
        cpu.wx(3, base + 52, true);
        cpu.v[2] = u128::MAX;
        run(&mut cpu, &mut mem, &mut pc, 0x7C5F_E062);
        assert_eq!(cpu.v[2], 0xCCDDu128);

        // str q0, [x0, x1]  (0x3CA16800): register offset must not decode as imm9
        cpu.wx(0, base + 128, true);
        cpu.wx(1, 32, true);
        cpu.v[0] = 0xDEAD_BEEF_CAFE_F00Du128;
        run(&mut cpu, &mut mem, &mut pc, 0x3CA1_6800);
        assert_eq!(mem.read_u64(base + 160).unwrap(), 0xDEAD_BEEF_CAFE_F00D);

        // ldr d0, [x0, x1, lsl #3]  (0xFC617800)
        cpu.wx(0, base + 128, true);
        cpu.wx(1, 4, true);
        cpu.v[0] = u128::MAX;
        run(&mut cpu, &mut mem, &mut pc, 0xFC61_7800);
        assert_eq!(cpu.v[0], 0xDEAD_BEEF_CAFE_F00Du128);

        // ldr s7, [x0, w1, uxtw #2]  (0xBC615807): W-index, scaled by 4
        cpu.wx(0, base + 128, true);
        cpu.wx(1, 0x1_0000_0008, true); // upper half ignored under UXTW
        cpu.v[7] = u128::MAX;
        run(&mut cpu, &mut mem, &mut pc, 0xBC61_5807);
        // addr = base+128 + (8 << 2) = base+160; low 32 bits there already
        // hold 0xCAFEF00D's low word from the str q0 above.
        assert_eq!(cpu.v[7], 0xCAFE_F00Du128);
    }
}
