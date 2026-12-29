pub mod cpu;
pub mod cpu_ext;
pub mod dbt;
pub mod elf;
#[cfg(target_os = "android")]
pub mod jni;
pub mod memory;
pub mod namespace;
pub mod native;
pub mod procfs;
pub mod runtime;
pub mod seccomp;
pub mod syscall;
pub mod tty;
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
        rt.proc.mem.map_fixed(code_base, 4096, Prot::RWX);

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
            rt.proc
                .mem
                .write_u32(code_base + (i as u64) * 4, *w)
                .unwrap();
        }
        // pc of adr is code_base + 4, +28 = code_base + 32
        rt.proc.mem.write_bytes(code_base + 32, b"hi!\n").unwrap();

        rt.proc.cpu = crate::cpu::Cpu::new(code_base, 0x007f_ffff_0000);
        assert_eq!(rt.run(100), RunResult::Exited(42));
        assert_eq!(&rt.proc.vfs.stdout_buf, b"hi!\n");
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
    fn simd_modified_immediate_bic_and_orr_are_read_modify_write() {
        // glibc strrchr clears bits of its 0x33 match pattern with
        // `bic v4.8h, #0xf0` between scan blocks; decoding BIC as a
        // plain MOVI made strrchr return the end of the first aligned
        // block and dpkg open '/var/lib/dpkg/st'.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), crate::cpu::Step::Continue);
        };
        // movi v4.16b, #0x33
        run(&mut cpu, &mut mem, 0x4F01_E664);
        assert_eq!(cpu.v[4], u128::from_ne_bytes([0x33; 16]));
        // bic v4.8h, #0xf0  -> 0x3333 & !0x00f0 = 0x3303 per halfword
        run(&mut cpu, &mut mem, 0x6F07_9604);
        assert_eq!(cpu.v[4], 0x3303_3303_3303_3303_3303_3303_3303_3303);
        // orr v4.8h, #0xf0, lsl #8 -> 0x3303 | 0xf000 = 0xf303
        run(&mut cpu, &mut mem, 0x4F07_B604);
        assert_eq!(cpu.v[4], 0xF303_F303_F303_F303_F303_F303_F303_F303);
        // mvn v5.4s, #0x0f -> !0x0000000f per word
        run(&mut cpu, &mut mem, 0x6F00_05E5);
        assert_eq!(cpu.v[5] as u64, 0xFFFF_FFF0_FFFF_FFF0);
        // movi v0.8h, #4, lsl #8 -> 0x0400 per halfword (the
        // probability-table initialiser in liblzma; decoding it as
        // zero made every LZMA probability 0 and decode fail).
        run(&mut cpu, &mut mem, 0x4F00_A480);
        assert_eq!(cpu.v[0], 0x0400_0400_0400_0400_0400_0400_0400_0400);
    }

    #[test]
    fn simd_three_different_saddw_widens_the_narrow_source() {
        // saddw v31.2d, v31.2d, v30.2s (0x0ebe13ff) is in glibc's
        // word-at-a-time string code; missing it killed tar/getent.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        cpu.v[31] = (10u128) | (20u128 << 64);
        // v30.2s low half: -3, 7 (high half must be ignored, Q=0)
        cpu.v[30] = 0x0000_0007_FFFF_FFFD | (0x1234_5678_9ABC_DEF0u128 << 64);
        mem.write_u32(base, 0x0EBE_13FF).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[31], 7 | (27u128 << 64));
        // saddw2 (Q=1) takes the high narrow half: 0x9abcdef0 sign-
        // extended, 0x12345678.
        mem.write_u32(base + 4, 0x4EBE_13FF).unwrap();
        cpu.pc = base + 4;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        let lo = (7i128 + (0x9ABC_DEF0u32 as i32 as i128)) as u128 as u64;
        assert_eq!(cpu.v[31] as u64, lo);
        assert_eq!((cpu.v[31] >> 64) as u64, 27 + 0x1234_5678);
    }

    #[test]
    fn simd_cnt_and_scalar_compare_against_zero() {
        // cnt v31.8b, v31.8b counts affinity-mask bits in glibc
        // after sched_getaffinity; cmeq d31, d31, #0 is in perl.
        // Both faulted as undefined and killed dpkg's helpers.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        cpu.v[31] = 0xFF0F_3333_0102_0408;
        mem.write_u32(base, 0x0E20_5BFF).unwrap(); // cnt v31.8b, v31.8b
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[31] as u64, 0x0804_0404_0101_0101);
        // cmeq d31, d31, #0 with a nonzero lane -> 0, upper half zero
        mem.write_u32(base + 4, 0x5EE0_9BFF).unwrap();
        cpu.pc = base + 4;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[31], 0);
        // and with zero -> all ones in the low lane only
        mem.write_u32(base + 8, 0x5EE0_9BFF).unwrap();
        cpu.pc = base + 8;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[31], u64::MAX as u128);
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

    #[test]
    fn simd_umov_ins_lane_copy() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, pc: &mut u64, insn: u32| {
            mem.write_u32(*pc, insn).unwrap();
            cpu.pc = *pc;
            *pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        // UMOV W1, V31.S[2] = 0x0e143fe1 (the tcgetattr encoding in glibc)
        cpu.v[31] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        run(&mut cpu, &mut mem, &mut pc, 0x0E14_3FE1);
        assert_eq!(cpu.rx(1), 0x5566_7788);
        // UMOV X0, V0.D[1] = 0x4e183c00
        cpu.v[0] = 0x0000_0000_0000_0001_8234_5678_9ABC_DEF0u128;
        run(&mut cpu, &mut mem, &mut pc, 0x4E18_3C00);
        assert_eq!(cpu.rx(0), 1);
        // INS V0.S[1], W1 = 0x4e0c1c20: only lane 1 changes
        cpu.wx(1, 0xCAFE_BABE, false);
        run(&mut cpu, &mut mem, &mut pc, 0x4E0C_1C20);
        assert_eq!(cpu.v[0], 0x0000_0000_0000_0001_CAFE_BABE9ABC_DEF0);
        // INS V2.B[3], W5 = 0x4e071ca2
        cpu.v[2] = 0;
        cpu.wx(5, 0x1FF, false);
        run(&mut cpu, &mut mem, &mut pc, 0x4E07_1CA2);
        assert_eq!(cpu.v[2], 0xFFu128 << 24);
    }

    #[test]
    fn tty_line_discipline_echo_canonical_and_isig() {
        let mut vfs = crate::vfs::Vfs::new(PathBuf::from("/tmp"));
        // "ls\r" echoes as "ls\r\n" and reads back as one canonical line.
        assert_eq!(vfs.write_stdin(b"ls\r"), None);
        assert_eq!(&vfs.stdout_buf, b"ls\r\n");
        assert_eq!(vfs.read(0, 100).unwrap(), b"ls\n");
        // Incomplete canonical line is not readable yet.
        vfs.write_stdin(b"ab");
        assert!(vfs.read(0, 100).unwrap().is_empty());
        vfs.write_stdin(b"\r");
        assert_eq!(vfs.read(0, 100).unwrap(), b"ab\n");
        // ^C generates SIGINT, echoes nothing, and drops queued input.
        let mut vfs2 = crate::vfs::Vfs::new(PathBuf::from("/tmp"));
        assert_eq!(vfs2.write_stdin(b"\x03"), Some(2));
        assert!(vfs2.stdout_buf.is_empty());
        assert!(vfs2.read(0, 100).unwrap().is_empty());
        assert_eq!(vfs2.pending_signals.front(), Some(&2));
        // Raw mode: bytes are readable immediately.
        let mut vfs3 = crate::vfs::Vfs::new(PathBuf::from("/tmp"));
        vfs3.tty.lflag &= !crate::tty::ICANON;
        vfs3.write_stdin(b"x");
        assert_eq!(vfs3.read(0, 100).unwrap(), b"x");
    }

    #[test]
    fn ioctl_termios_and_winsize_roundtrip() {
        use crate::syscall::{dispatch, SigState, SysOutcome};
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut vfs = crate::vfs::Vfs::new(PathBuf::from("/tmp"));
        let mut sigs = SigState::default();
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let ioctl = |cpu: &mut crate::cpu::Cpu,
                     mem: &mut GuestMemory,
                     vfs: &mut crate::vfs::Vfs,
                     sigs: &mut SigState,
                     req: u64,
                     ptr: u64| {
            cpu.wx(8, 29, true);
            cpu.wx(0, 0, true);
            cpu.wx(1, req, true);
            cpu.wx(2, ptr, true);
            match dispatch(cpu, mem, vfs, sigs, 1, 1) {
                SysOutcome::Continue(r) => r,
                SysOutcome::Exit(_) => panic!("unexpected exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
            }
        };
        // TIOCGWINSZ default 80x24
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5413, base),
            0
        );
        assert_eq!(mem.read_u64(base).unwrap(), 24 | (80 << 16));
        // TIOCSWINSZ 132x40, then read back; SIGWINCH queued
        mem.write_u64(base, 40 | (132 << 16)).unwrap();
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5414, base),
            0
        );
        assert_eq!(vfs.pending_signals.front(), Some(&crate::tty::SIGWINCH));
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5413, base + 16),
            0
        );
        assert_eq!(mem.read_u64(base + 16).unwrap(), 40 | (132 << 16));
        // TCGETS: the kernel writes 36 bytes, lflag at offset 12. Bytes
        // past 36 are the caller's own stack: a 60-byte write here smashed
        // dash's canary the moment interactive mode asked for its termios.
        mem.write_bytes(base + 32 + 36, &[0xAA; 24]).unwrap();
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5401, base + 32),
            0
        );
        assert_eq!(
            mem.read_bytes(base + 32 + 36, 24).unwrap(),
            vec![0xAA; 24],
            "TCGETS must not write past the 36-byte kernel termios"
        );
        let lflag = |mem: &GuestMemory, at: u64| {
            u32::from_le_bytes(mem.read_bytes(at + 12, 4).unwrap().try_into().unwrap())
        };
        assert_eq!(lflag(&mem, base + 32), 0x1B);
        // TCSETS clears lflag (raw mode), TCGETS reads it back
        mem.write_u64(base + 32 + 12, 0).unwrap();
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5402, base + 32),
            0
        );
        assert_eq!(
            ioctl(&mut cpu, &mut mem, &mut vfs, &mut sigs, 0x5401, base + 128),
            0
        );
        assert_eq!(lflag(&mem, base + 128), 0);
    }

    #[test]
    fn signal_delivery_to_handler_and_default_kill() {
        use crate::syscall::SigAction;
        let base = 0x0040_0000u64;
        let setup_mem = |rt: &mut Runtime| {
            rt.proc.mem.map_fixed(base, 16384, Prot::RWX);
            // handler at +0x100: add x0, x0, #100; ret
            rt.proc.mem.write_u32(base + 0x100, 0x9101_9000).unwrap();
            rt.proc.mem.write_u32(base + 0x104, 0xD65F_03C0).unwrap();
            // infinite loop at +0x200: b .
            rt.proc.mem.write_u32(base + 0x200, 0x1400_0000).unwrap();
            rt.proc.cpu = crate::cpu::Cpu::new(base + 0x200, base + 0x3800);
        };
        // With a handler: ^C delivers signum in x0, the handler
        // clobbers it, and sigreturn restores the interrupted context
        // whole. (The old delivery left the signum in x0, destroying
        // e.g. wait4's return value when SIGCHLD landed after it.)
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        setup_mem(&mut rt);
        rt.proc.cpu.wx(0, 42, true);
        rt.proc.sigs.handlers.insert(
            2,
            SigAction {
                handler: base + 0x100,
                ..Default::default()
            },
        );
        rt.proc.vfs.write_stdin(b"\x03");
        assert_eq!(rt.run(10), RunResult::StepLimit);
        assert_eq!(rt.proc.cpu.rx(0), 42, "interrupted x0 restored");
        assert_eq!(rt.proc.cpu.pc, base + 0x200);
        // Default disposition: SIGINT terminates with 128+2.
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        setup_mem(&mut rt);
        rt.proc.vfs.write_stdin(b"\x03");
        assert_eq!(rt.run(10), RunResult::Exited(130));
    }

    #[test]
    fn fork_clone_wait4_reaps_child_status() {
        let base = 0x0040_0000u64;
        // Encodings verified with clang aarch64 assembler.
        let insns: [u32; 15] = [
            0xD280_1B88, // mov x8, #220 (clone)
            0xD400_0001, // svc #0
            0xB400_0120, // cbz x0, child (+0x2c)
            0x9280_0000, // movn x0, #0  (wait4 pid = -1)
            0x1000_0141, // adr x1, status (+0x38)
            0xD280_2088, // mov x8, #260 (wait4)
            0xD400_0001, // svc #0
            0xF900_0420, // str x0, [x1, #8]  (store child pid)
            0xD280_0000, // mov x0, #0
            0xD280_0BA8, // mov x8, #93 (exit)
            0xD400_0001, // svc #0
            0xD280_00E0, // child: mov x0, #7
            0xD280_0BA8, // mov x8, #93
            0xD400_0001, // svc #0
            0x0000_0000, // padding (status follows at +0x38 via adr)
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 4096, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            rt.proc.mem.write_u32(base + (i as u64) * 4, *w).unwrap();
        }
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x800);
        assert_eq!(rt.run(1000), RunResult::Exited(0));
        // wait4 wrote exit status 7 << 8 at status, pid at status+8
        assert_eq!(rt.proc.mem.read_u64(base + 0x38).unwrap(), 7 << 8);
        let child_pid = rt.proc.mem.read_u64(base + 0x40).unwrap();
        assert!(child_pid > 1, "child pid stored, got {child_pid}");
        assert!(rt.proc.children.is_empty());
    }

    #[test]
    fn sigsuspend_wakes_on_sigchld_like_dash_wait() {
        // dash's `wait` builtin: block SIGCHLD, rt_sigsuspend with
        // the old mask, reap in the handler. rt_sigsuspend used to
        // return -ENOSYS, so dash busy-looped on it forever and
        // every `cmd & wait` hung.
        use crate::syscall::SigAction;
        let base = 0x0040_0000u64;
        let insns: [u32; 23] = [
            movz(8, 220),       // clone
            SVC0,
            0xB400_0240,        // cbz x0, child (+18)
            movz(0, 0),         // SIG_BLOCK
            adr(1, 0x1F0),      // mask = {SIGCHLD} at +0x200
            adr(2, 0x1F4),      // oldmask at +0x208
            movz(3, 8),
            movz(8, 135),       // rt_sigprocmask
            SVC0,
            adr(0, 0x1E4),      // oldmask
            movz(1, 8),
            movz(8, 133),       // rt_sigsuspend
            SVC0,
            0xB100_101F,        // cmn x0, #4  (x0 == -EINTR?)
            0x5400_0060,        // b.eq +3
            movz(0, 1),
            0x1400_0002,        // b +2
            movz(0, 0),
            movz(8, 93),        // exit
            SVC0,
            movz(0, 7),         // child: exit 7
            movz(8, 93),
            SVC0,
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 16384, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            rt.proc.mem.write_u32(base + (i as u64) * 4, *w).unwrap();
        }
        rt.proc.mem.write_u64(base + 0x200, 1 << 16).unwrap();
        // SIGCHLD handler at +0x100: just ret.
        rt.proc.mem.write_u32(base + 0x100, 0xD65F_03C0).unwrap();
        rt.proc.sigs.handlers.insert(
            17,
            SigAction {
                handler: base + 0x100,
                ..Default::default()
            },
        );
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x3800);
        assert_eq!(rt.run(1_000_000), RunResult::Exited(0));
        // sigsuspend restored the pre-suspend mask (SIGCHLD blocked).
        assert_eq!(rt.proc.sigs.blocked, 1 << 16);
    }

    #[test]
    fn nanosleep_waits_and_is_interrupted_by_a_handler() {
        use crate::syscall::SigAction;
        let base = 0x0040_0000u64;
        // Plain sleep: nanosleep({0, 50ms}) returns 0 after ~50ms,
        // not instantly.
        let insns: [u32; 6] = [
            adr(0, 0x200 - 0),
            adr(1, 0x210 - 4),
            movz(8, 101),
            SVC0,
            movz(8, 93),
            SVC0,
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 4096, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            rt.proc.mem.write_u32(base + (i as u64) * 4, *w).unwrap();
        }
        rt.proc.mem.write_u64(base + 0x200, 0).unwrap();
        rt.proc.mem.write_u64(base + 0x208, 50_000_000).unwrap();
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x800);
        let start = std::time::Instant::now();
        assert_eq!(rt.run(10_000_000), RunResult::Exited(0));
        assert!(
            start.elapsed() >= std::time::Duration::from_millis(45),
            "nanosleep returned after {:?}",
            start.elapsed()
        );

        // Interrupted sleep: child kills parent with SIGINT during
        // a 5s nanosleep; parent must get -EINTR and a rem > 0.
        let insns: [u32; 20] = [
            movz(8, 220),       // clone
            SVC0,
            0xB400_02A0,        // cbz x0, child (+21 -> patched below)
            adr(0, 0x200 - 12), // req {5, 0}
            adr(1, 0x210 - 16), // rem
            movz(8, 101),
            SVC0,
            0xB100_101F,        // cmn x0, #4
            0x5400_0060,        // b.eq +3
            movz(0, 1),
            0x1400_0002,        // b +2
            movz(0, 0),
            movz(8, 93),
            SVC0,
            movz(0, 1),         // child: kill(1, SIGINT)
            movz(1, 2),
            movz(8, 129),
            SVC0,
            movz(0, 0),
            movz(8, 93),
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 16384, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            // child starts at index 14; cbz at index 2.
            let w = if i == 2 { 0xB400_0000 | (12 << 5) } else { *w };
            rt.proc.mem.write_u32(base + (i as u64) * 4, w).unwrap();
        }
        rt.proc.mem.write_u32(base + 80, SVC0).unwrap(); // child exit svc
        rt.proc.mem.write_u64(base + 0x200, 5).unwrap();
        rt.proc.mem.write_u64(base + 0x208, 0).unwrap();
        rt.proc.mem.write_u32(base + 0x100, 0xD65F_03C0).unwrap();
        rt.proc.sigs.handlers.insert(
            2,
            SigAction {
                handler: base + 0x100,
                ..Default::default()
            },
        );
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x3800);
        let start = std::time::Instant::now();
        assert_eq!(rt.run(10_000_000), RunResult::Exited(0));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert!(rt.proc.mem.read_u64(base + 0x210).unwrap() > 0, "rem written");
    }

    #[test]
    fn stop_cont_and_wuntraced_wait() {
        let base = 0x0040_0000u64;
        // Parent: clone; kill(child, SIGSTOP); wait4(-1, &st,
        // WUNTRACED); kill(child, SIGCONT); kill(child, SIGKILL);
        // wait4(-1, &st2, 0); exit 0. Child spins.
        let insns: [u32; 30] = [
            movz(8, 220), SVC0,          // clone
            0xB400_0360,                 // cbz x0, child (+27)
            0xAA00_03F3,                 // mov x19, x0
            0xAA13_03E0,                 // mov x0, x19
            movz(1, 19),                 // SIGSTOP
            movz(8, 129), SVC0,          // kill
            0x9280_0000,                 // movn x0, #0
            adr(1, 0x200 - 36),          // &status
            movz(2, 2),                  // WUNTRACED
            movz(8, 260), SVC0,          // wait4
            0xAA13_03E0,                 // mov x0, x19
            movz(1, 18),                 // SIGCONT
            movz(8, 129), SVC0,
            0xAA13_03E0,
            movz(1, 9),                  // SIGKILL
            movz(8, 129), SVC0,
            0x9280_0000,
            adr(1, 0x208 - 88),          // &status2
            movz(2, 0),
            movz(8, 260), SVC0,
            movz(0, 0),
            movz(8, 93), SVC0,           // exit 0
            0x1400_0000,                 // child: b .
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 4096, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            rt.proc.mem.write_u32(base + (i as u64) * 4, *w).unwrap();
        }
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x800);
        assert_eq!(rt.run(10_000_000), RunResult::Exited(0));
        assert_eq!(
            rt.proc.mem.read_u32(base + 0x200).unwrap(),
            (19 << 8) | 0x7f,
            "WUNTRACED stop status"
        );
        assert_eq!(rt.proc.mem.read_u32(base + 0x208).unwrap(), 9);
    }

    #[test]
    fn fccmp_conditional_fp_compare() {
        // fccmp d0, d15, #0, eq = 0x1e6f0400: the word coreutils
        // sleep faulted on inside glibc strtod.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        cpu.v[0] = 1.0f64.to_bits() as u128;
        cpu.v[15] = 2.0f64.to_bits() as u128;
        mem.write_u32(base, 0x1E6F_0400).unwrap();
        mem.write_u32(base + 4, 0x1E6F_040A).unwrap(); // nzcv = 1010
        cpu.pc = base;
        cpu.pstate.z = true; // eq holds: compare 1.0 < 2.0
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert!(cpu.pstate.n && !cpu.pstate.z && !cpu.pstate.c);
        cpu.pstate.z = false; // eq fails: NZCV = immediate 1010
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert!(cpu.pstate.n && !cpu.pstate.z && cpu.pstate.c && !cpu.pstate.v);
    }

    #[test]
    fn stdin_read_blocks_until_a_line_arrives() {
        let base = 0x0040_0000u64;
        // read(0, buf, 16); exit_group(x0) — the exit code is the byte count.
        let insns: [u32; 7] = [
            movz(8, 63),
            movz(0, 0),
            adr(1, 32),
            movz(2, 16),
            SVC0,
            movz(8, 93),
            SVC0,
        ];
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        rt.proc.mem.map_fixed(base, 4096, Prot::RWX);
        for (i, w) in insns.iter().enumerate() {
            rt.proc.mem.write_u32(base + (i as u64) * 4, *w).unwrap();
        }
        rt.proc.cpu = crate::cpu::Cpu::new(base, base + 0x800);
        // No input yet: the read suspends the slice at the svc instead of
        // returning 0, which the guest would take for EOF and exit on.
        assert_eq!(rt.run(100), RunResult::StepLimit);
        assert_eq!(rt.proc.cpu.pc, base + 16, "pc rewound to the read svc");
        // A canonical line arrives; the same read now returns it.
        rt.proc.vfs.write_stdin(b"hi\r");
        assert_eq!(rt.run(100), RunResult::Exited(3));
        assert_eq!(rt.proc.mem.read_bytes(base + 40, 3).unwrap(), b"hi\n");
    }

    #[test]
    fn veof_on_an_empty_line_yields_one_eof() {
        let mut vfs = crate::vfs::Vfs::new(PathBuf::from("/tmp"));
        vfs.write_stdin(b"\x04");
        assert!(vfs.tty.stdin_eof_pending());
        assert!(vfs.read(0, 100).unwrap().is_empty());
        assert!(
            !vfs.tty.stdin_eof_pending(),
            "the EOF is delivered once; later reads block until input"
        );
    }

    #[test]
    fn simd_dup_element_replicates_a_lane() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        // The exact word glibc's SIMD memset faulted on in GNU ls:
        // DUP V29.2D, V26.D[0] broadcasts lane 0 into both halves.
        cpu.v[26] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        mem.write_u32(base, 0x4E08_075D).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[29], 0x99AA_BBCC_DDEE_FF00_99AA_BBCC_DDEE_FF00u128);
        // DUP V0.16B, V1.B[1]: imm5 = index<<1 | 1 = 3, Q=1.
        cpu.v[1] = 0x5A00u128; // lane 1 (the dup source) holds 0x5A
        let insn = 0x4E00_0400 | (3 << 16) | (1 << 5);
        mem.write_u32(base, insn).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[0], u128::from_le_bytes([0x5A; 16]));
    }

    #[test]
    fn simd_shift_right_immediate_logical_and_arithmetic() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        // USHR D30, D27, #8 (scalar, the glibc memset word): logical.
        cpu.v[27] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        mem.write_u32(base, 0x7F78_077E).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[30], 0x99AA_BBCC_DDEE_FF00u128 >> 8);
        // USHR V30.4S, V27.4S, #8 = 0x6f38077e (vector form).
        mem.write_u32(base, 0x6F38_077E).unwrap();
        cpu.pc = base;
        cpu.v[27] = 0x8000_0001_0000_0100_0100_0000_FF00_00FFu128;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[30], 0x0080_0000_0000_0001_0001_0000_00FF_0000u128);
        // SSHR D30, D27, #8 (U=0): arithmetic fills with the sign bit.
        cpu.v[27] = 0x8000_0000_0000_0000u128;
        mem.write_u32(base, 0x5F78_077E).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[30], 0xFF80_0000_0000_0000u128);
    }

    #[test]
    fn simd_shll_zero_extends_and_shifts_by_element_size() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        // The exact word clang's frontend faulted on:
        // SHLL V2.2D, V3.2S, #32 = 0x2ea13862 (assembler-verified).
        cpu.v[3] = 0xFFFF_FFFF_0000_0001_8000_0000_DEAD_BEEFu128;
        mem.write_u32(base, 0x2EA1_3862).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(
            cpu.v[2],
            (0x8000_0000u128 << 96) | (0xDEAD_BEEFu128 << 32)
        );
        // SHLL2 V2.2D, V3.4S, #32 = 0x6ea13862: high half source.
        mem.write_u32(base, 0x6EA1_3862).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(
            cpu.v[2],
            (0xFFFF_FFFFu128 << 96) | (0x0000_0001u128 << 32)
        );
        // SHLL V2.8H, V3.8B, #8 = 0x2e213862.
        cpu.v[3] = 0x0807_0605_0403_0201u128;
        mem.write_u32(base, 0x2E21_3862).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[2], 0x0800_0700_0600_0500_0400_0300_0200_0100u128);
    }

    #[test]
    fn simd_scalar_neg_abs_d_lane() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        // NEG D31, D31 = 0x7ee0bbff, the word cc1 faulted on
        // compiling a plain mmap test program.
        cpu.v[31] = 5;
        mem.write_u32(base, 0x7EE0_BBFF).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[31], (-5i64) as u64 as u128);
        // ABS D31, D31 = 0x5ee0bbff (assembler form, U clear).
        mem.write_u32(base, 0x5EE0_BBFF).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[31], 5);
    }

    #[test]
    fn simd_ushl_ins_element_and_uzp1() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(base, insn).unwrap();
            cpu.pc = base;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        // USHL V29.2D, V29.2D, V25.2D = 0x6ef947bd: lane0 <<4, lane1 >>8.
        cpu.v[29] = (0x0001_0000_0000_0000u128 << 64) | 0x10;
        cpu.v[25] = (0xFFFF_FFFF_FFFF_FFF8u128 << 64) | 4;
        run(&mut cpu, &mut mem, 0x6EF9_47BD);
        assert_eq!(cpu.v[29], (0x0000_0100_0000_0000u128 << 64) | 0x100);
        // MOV V30.D[1], V27.D[0] = 0x6e18077e: lane copy, other lane kept.
        cpu.v[27] = 0x1122_3344_5566_7788u128;
        cpu.v[30] = (0xBB << 64) | 0xAA;
        run(&mut cpu, &mut mem, 0x6E18_077E);
        assert_eq!(cpu.v[30], (0x1122_3344_5566_7788u128 << 64) | 0xAA);
        // UZP1 V31.4S = evens of each operand concatenated.
        let pack = |lanes: [u32; 4]| -> u128 {
            lanes
                .iter()
                .enumerate()
                .fold(0u128, |acc, (i, v)| acc | ((*v as u128) << (32 * i)))
        };
        cpu.v[31] = pack([10, 11, 12, 13]);
        cpu.v[29] = pack([20, 21, 22, 23]);
        run(&mut cpu, &mut mem, 0x4E9D_1BFF);
        assert_eq!(cpu.v[31], pack([10, 12, 20, 22]));
    }

    #[test]
    fn simd_ld1_st1_multiple_structures() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let pattern: Vec<u8> = (0..64u8).collect();
        mem.write_bytes(base + 0x100, &pattern).unwrap();
        cpu.wx(1, base + 0x100, true);
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(base, insn).unwrap();
            cpu.pc = base;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        // LD1 {V1.16B, V2.16B}, [X1]: two whole vectors, back to back.
        run(&mut cpu, &mut mem, 0x4C40_A021);
        let expect =
            |v: u128, at: usize| u128::from_le_bytes(pattern[at..at + 16].try_into().unwrap()) == v;
        assert!(expect(cpu.v[1], 0), "v1 = {:#x}", cpu.v[1]);
        assert!(expect(cpu.v[2], 16), "v2 = {:#x}", cpu.v[2]);
        assert_eq!(cpu.rx(1), base + 0x100, "no post-index without bit23");
        // ST1 {V1.16B, V2.16B}, [X1] writes them back out.
        mem.write_bytes(base + 0x100, &[0xEE; 64]).unwrap();
        run(&mut cpu, &mut mem, 0x4C00_A021);
        assert_eq!(&mem.read_bytes(base + 0x100, 32).unwrap(), &pattern[..32]);
        // Post-indexed immediate form advances Rn by the block size.
        run(&mut cpu, &mut mem, 0x4CDF_A021);
        assert_eq!(cpu.rx(1), base + 0x100 + 32);
        // LD2 deinterleaves: even bytes to V1, odd bytes to V2.
        cpu.wx(1, base + 0x100, true);
        run(&mut cpu, &mut mem, 0x4C40_8021);
        let evens: Vec<u8> = pattern[..32].iter().step_by(2).copied().collect();
        let odds: Vec<u8> = pattern[..32].iter().skip(1).step_by(2).copied().collect();
        assert_eq!(cpu.v[1].to_le_bytes()[..16], evens[..]);
        assert_eq!(cpu.v[2].to_le_bytes()[..16], odds[..]);
    }

    #[test]
    fn simd_ld1r_replicates_the_loaded_element() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let value: u64 = 0x0123_4567_89AB_CDEF;
        mem.write_bytes(base + 0x100, &value.to_le_bytes()).unwrap();
        cpu.wx(0, base + 0x100, true);
        // LD1R {V31.2D}, [X0] = 0x4d40cc1f: the loaded D fills both lanes.
        mem.write_u32(base, 0x4D40_CC1F).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[31], ((value as u128) << 64) | value as u128);

        // LD2R {V3.16B, V4.16B}, [X0]: two bytes, each broadcast across
        // its own register.
        mem.write_bytes(base + 0x100, &[0xAB, 0xCD]).unwrap();
        cpu.wx(0, base + 0x100, true);
        // ld2r {v3.16b, v4.16b}, [x0] (rt=3, rn=0, Q=1, size=B, R=1)
        let ld2r = 0x4D60_C003u32;
        mem.write_u32(base, ld2r).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[3], u128::from_le_bytes([0xAB; 16]));
        assert_eq!(cpu.v[4], u128::from_le_bytes([0xCD; 16]));
    }

    #[test]
    fn statx_reports_directory_mode_and_faccessat2_uses_syscall_439() {
        use crate::syscall::{dispatch, SigState, SysOutcome};
        use crate::vfs::Vfs;
        let root = std::env::temp_dir().join(format!("aixodia-statx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let mut vfs = Vfs::new(root);
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        mem.write_bytes(base, b"/sub\0").unwrap();
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut sigs = SigState {
            handlers: std::collections::BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            ..Default::default()
        };
        // statx(AT_FDCWD, "/sub", 0, 0, buf)
        cpu.wx(8, 291, true);
        cpu.wx(0, (-100i64) as u64, true);
        cpu.wx(1, base, true);
        cpu.wx(4, base + 256, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs, 1, 1) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
        }
        let st = mem.read_bytes(base + 256, 64).unwrap();
        let mode = u16::from_le_bytes(st[28..30].try_into().unwrap());
        assert_eq!(mode, 0o040755, "stx_mode must mark a directory");
        // faccessat2 is 439 on aarch64, not 291.
        cpu.wx(8, 439, true);
        cpu.wx(1, base, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs, 1, 1) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
        }
        let _ = std::fs::remove_dir_all(vfs.root());
    }

    #[test]
    fn copy_file_range_null_offsets_advance_positions() {
        use crate::syscall::{dispatch, SigState, SysOutcome};
        use crate::vfs::Vfs;
        let root = std::env::temp_dir().join(format!("aixodia-cfr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("src"), vec![9u8; 781]).unwrap();
        let mut vfs = Vfs::new(root.clone());
        let src = vfs.openat("/src", 0) as i32;
        let dst = vfs.openat("/dst", 0o101) as i32; // O_WRONLY|O_CREAT
        assert!(src >= 0 && dst >= 0);
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut sigs = SigState {
            handlers: std::collections::BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            poll_wait: None,
            poll_saved_mask: None,
            poll_interrupted: false,
            ..Default::default()
        };
        let call = |cpu: &mut crate::cpu::Cpu,
                        mem: &mut GuestMemory,
                        vfs: &mut Vfs,
                        sigs: &mut SigState|
         -> i64 {
            cpu.wx(8, 285, true);
            cpu.wx(0, src as u64, true);
            cpu.wx(1, 0, true); // NULL in offset: file position
            cpu.wx(2, dst as u64, true);
            cpu.wx(3, 0, true); // NULL out offset
            cpu.wx(4, 1 << 20, true);
            cpu.wx(5, 0, true);
            match dispatch(cpu, mem, vfs, sigs, 1, 1) {
                SysOutcome::Continue(r) => r,
                SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
            }
        };
        // coreutils cp loops until 0; NULL-as-0 never reached it.
        assert_eq!(call(&mut cpu, &mut mem, &mut vfs, &mut sigs), 781);
        assert_eq!(call(&mut cpu, &mut mem, &mut vfs, &mut sigs), 0);
        assert_eq!(std::fs::metadata(root.join("dst")).unwrap().len(), 781);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn futex_wait_timeout_expires() {
        use crate::syscall::{dispatch, SigState, SysOutcome, WOULD_BLOCK};
        use crate::vfs::Vfs;
        let root = std::env::temp_dir().join(format!("aixodia-futex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut vfs = Vfs::new(root.clone());
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        mem.write_u32(base, 0).unwrap();
        // timespec {0, 0} at base+64: already expired.
        mem.write_bytes(base + 64, &[0u8; 16]).unwrap();
        // timespec {60, 0} at base+128.
        let mut ts = [0u8; 16];
        ts[0..8].copy_from_slice(&60i64.to_le_bytes());
        mem.write_bytes(base + 128, &ts).unwrap();
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut sigs = SigState {
            handlers: std::collections::BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            poll_wait: None,
            poll_saved_mask: None,
            poll_interrupted: false,
            ..Default::default()
        };
        let call = |cpu: &mut crate::cpu::Cpu,
                        mem: &mut GuestMemory,
                        vfs: &mut Vfs,
                        sigs: &mut SigState,
                        timeout: u64|
         -> i64 {
            cpu.wx(8, 98, true);
            cpu.wx(0, base, true);
            cpu.wx(1, 0, true); // FUTEX_WAIT
            cpu.wx(2, 0, true);
            cpu.wx(3, timeout, true);
            match dispatch(cpu, mem, vfs, sigs, 1, 1) {
                SysOutcome::Continue(r) => r,
                SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
            }
        };
        assert_eq!(call(&mut cpu, &mut mem, &mut vfs, &mut sigs, base + 128), WOULD_BLOCK);
        assert_eq!(call(&mut cpu, &mut mem, &mut vfs, &mut sigs, base + 64), -110);
        // FUTEX_WAIT_BITSET (9): timeout is an absolute
        // CLOCK_MONOTONIC deadline (Go's note sleep). A deadline
        // in the past expires at once; treating it as a relative
        // duration parked Go threads for the host's uptime.
        let mono = crate::syscall::host_clock_duration(1);
        let write_ts = |mem: &mut GuestMemory, at: u64, d: std::time::Duration| {
            let mut ts = [0u8; 16];
            ts[0..8].copy_from_slice(&(d.as_secs() as i64).to_le_bytes());
            ts[8..16].copy_from_slice(&(d.subsec_nanos() as i64).to_le_bytes());
            mem.write_bytes(at, &ts).unwrap();
        };
        write_ts(&mut mem, base + 192, std::time::Duration::from_secs(1));
        write_ts(
            &mut mem,
            base + 256,
            mono + std::time::Duration::from_secs(60),
        );
        let call_bitset = |cpu: &mut crate::cpu::Cpu,
                           mem: &mut GuestMemory,
                           vfs: &mut Vfs,
                           sigs: &mut SigState,
                           timeout: u64|
         -> i64 {
            cpu.wx(8, 98, true);
            cpu.wx(0, base, true);
            cpu.wx(1, 9, true); // FUTEX_WAIT_BITSET, monotonic
            cpu.wx(2, 0, true);
            cpu.wx(3, timeout, true);
            cpu.wx(5, u64::MAX, true);
            match dispatch(cpu, mem, vfs, sigs, 1, 1) {
                SysOutcome::Continue(r) => r,
                SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
            }
        };
        assert_eq!(
            call_bitset(&mut cpu, &mut mem, &mut vfs, &mut sigs, base + 256),
            WOULD_BLOCK
        );
        assert_eq!(
            call_bitset(&mut cpu, &mut mem, &mut vfs, &mut sigs, base + 192),
            -110
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stat_at_follow_resolves_absolute_symlink_in_guest() {
        use crate::vfs::Vfs;
        let root =
            std::env::temp_dir().join(format!("aixodia-statfollow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("var/cache/apt/archives")).unwrap();
        std::fs::create_dir_all(root.join("tmp/stage")).unwrap();
        std::fs::write(
            root.join("var/cache/apt/archives/pkg.deb"),
            vec![3u8; 12345],
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "/var/cache/apt/archives/pkg.deb",
            root.join("tmp/stage/00-pkg.deb"),
        )
        .unwrap();
        let mut vfs = Vfs::new(root.clone());
        // dpkg stats apt's staged absolute symlinks following.
        let st = vfs.stat_at(-100, "/tmp/stage/00-pkg.deb", true).unwrap();
        assert_eq!(st.size, 12345);
        assert_eq!(st.mode & 0o170000, 0o100000);
        let lst = vfs.stat_at(-100, "/tmp/stage/00-pkg.deb", false).unwrap();
        assert_eq!(lst.mode & 0o170000, 0o120000);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn statx_at_empty_path_stats_the_fd() {
        use crate::syscall::{dispatch, SigState, SysOutcome};
        use crate::vfs::Vfs;
        let root =
            std::env::temp_dir().join(format!("aixodia-statxfd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("lib.rlib"), vec![7u8; 949_818]).unwrap();
        let mut vfs = Vfs::new(root.clone());
        let fd = vfs.openat("/lib.rlib", 0);
        assert!(fd >= 0);
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        mem.write_bytes(base, b"\0").unwrap();
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut sigs = SigState {
            handlers: std::collections::BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            poll_wait: None,
            poll_saved_mask: None,
            poll_interrupted: false,
            ..Default::default()
        };
        // statx(fd, "", AT_EMPTY_PATH, STATX_ALL, buf): rustc
        // mmaps rlibs at exactly this size.
        cpu.wx(8, 291, true);
        cpu.wx(0, fd as u64, true);
        cpu.wx(1, base, true);
        cpu.wx(2, 0x1000, true);
        cpu.wx(3, 0xfff, true);
        cpu.wx(4, base + 256, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs, 1, 1) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
        }
        let st = mem.read_bytes(base + 256, 64).unwrap();
        let size = i64::from_le_bytes(st[40..48].try_into().unwrap());
        assert_eq!(size, 949_818, "stx_size must be the file's, not the cwd's");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn linkat_via_proc_self_fd_and_real_errno() {
        use crate::vfs::Vfs;
        let root =
            std::env::temp_dir().join(format!("aixodia-linkat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("pkg.deb"), b"deb-bytes").unwrap();
        let mut vfs = Vfs::new(root.clone());
        // apt stages .debs into its dpkg temp dir by linking the
        // open archive through /proc/self/fd/<n>.
        let fd = vfs.openat("/pkg.deb", 0) as i32;
        assert!(fd >= 0, "openat failed: {fd}");
        let r = vfs.linkat(-100, &format!("/proc/self/fd/{fd}"), -100, "/staged.deb", 0);
        assert_eq!(r, 0, "linkat via /proc/self/fd failed");
        assert_eq!(
            std::fs::read(root.join("staged.deb")).unwrap(),
            b"deb-bytes"
        );
        // Real errno, not a blanket ENOENT: relinking onto an
        // existing name is EEXIST, a missing source is ENOENT.
        assert_eq!(vfs.linkat(-100, "/pkg.deb", -100, "/staged.deb", 0), -17);
        assert_eq!(vfs.linkat(-100, "/missing.deb", -100, "/x.deb", 0), -2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scalar_fp_and_vector_add_operations() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(base, insn).unwrap();
            cpu.pc = base;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        // FMOV D31, #1.0 = 0x1e6e101f
        run(&mut cpu, &mut mem, 0x1E6E_101F);
        assert_eq!(cpu.v[31], 1.0f64.to_bits() as u128);
        // UCvTF S31, X0 = 0x9e23001f with x0 = 42 -> 42.0f32
        cpu.wx(0, 42, true);
        run(&mut cpu, &mut mem, 0x9E23_001F);
        assert_eq!(cpu.v[31] as u32, 42.0f32.to_bits());
        // FCVTZS X0, D0 = 0x9e780000 with d0 = 7.9 -> 7
        cpu.v[0] = 7.9f64.to_bits() as u128;
        run(&mut cpu, &mut mem, 0x9E78_0000);
        assert_eq!(cpu.rx(0), 7);
        // FADD D0, D0, D0 with 7.0 -> 14.0
        cpu.v[0] = 7.0f64.to_bits() as u128;
        run(&mut cpu, &mut mem, 0x1E60_2800);
        assert_eq!(f64::from_bits(cpu.v[0] as u64), 14.0);
        // FCSEL S0, S0, S1, EQ after FCMP equal (FCMP sets Z=1)
        cpu.v[0] = 1.0f32.to_bits() as u128;
        cpu.v[1] = 2.0f32.to_bits() as u128;
        cpu.v[2] = 3.0f32.to_bits() as u128;
        // FCMP S0, S1 = 0x1e212000 (s0 == s1? no -> Z=0) use same regs:
        cpu.v[1] = cpu.v[0];
        run(&mut cpu, &mut mem, 0x1E21_2000);
        // FCSEL S0, S0, S2, EQ = 0x1e220c00 | (rn=0)<<5 | rd=0? use table
        // fcsel s0, s0, s2, eq: rm=2, cond=0, rn=0, rd=0
        let fcsel = 0x1E22_0C00 | (2 << 16);
        run(&mut cpu, &mut mem, fcsel);
        assert_eq!(cpu.v[0] as u32, 1.0f32.to_bits());
        // Vector add: ADD V30.2D, V31.2D, V30.2D = 0x4efe87fe
        cpu.v[31] = 5;
        cpu.v[30] = 7;
        run(&mut cpu, &mut mem, 0x4EFE_87FE);
        assert_eq!(cpu.v[30] as u64, 12);
    }

    #[test]
    fn simd_xtn_narrows_and_zero_extends_the_low_half() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        // XTN V26.2S, V27.2D = 0x0ea12b7a: two 64-bit lanes -> two 32-bit.
        cpu.v[27] = 0x0000_0001_FFFF_FFFFu128 | ((0x0000_0002_0000_0003u128) << 64);
        mem.write_u32(base, 0x0EA1_2B7A).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        let out = cpu.v[26] as u64;
        assert_eq!(out & 0xFFFF_FFFF, 0xFFFF_FFFF);
        assert_eq!(out >> 32, 0x0000_0003);
        assert_eq!(cpu.v[26] >> 64, 0);
        // XTN2 V26.2S, V27.2D = 0x4ea12b7a keeps the low half of the dest.
        cpu.v[26] = 0xAAAA_AAAA_BBBB_BBBBu128;
        cpu.v[27] = 0x0000_0003_0000_0002u128 << 64 | 0x0000_0007_0000_0001u128;
        mem.write_u32(base, 0x4EA1_2B7A).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.v[26] & 0xFFFF_FFFF_FFFF_FFFF, 0xAAAA_AAAA_BBBB_BBBB);
        assert_eq!((cpu.v[26] >> 64) as u64 & 0xFFFF_FFFF, 1);
        assert_eq!((cpu.v[26] >> 96) as u64, 2);
    }

    #[test]
    fn vector_register_conversions_and_rounding_modes() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(base, insn).unwrap();
            cpu.pc = base;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        // UCVTF D0, D2 = 0x7e61d840: integer 3 in lane 0 -> 3.0.
        cpu.v[2] = 3;
        run(&mut cpu, &mut mem, 0x7E61_D840);
        assert_eq!(f64::from_bits(cpu.v[0] as u64), 3.0);
        // FRINTM D31, D31 = 0x1e6543ff: floor(2.7) = 2.0.
        cpu.v[31] = 2.7f64.to_bits() as u128;
        run(&mut cpu, &mut mem, 0x1E65_43FF);
        assert_eq!(f64::from_bits(cpu.v[31] as u64), 2.0);
        // FCVTMU X1, D28 = 0x9e710381: floor(3.7) -> 3 (unsigned).
        cpu.v[28] = 3.7f64.to_bits() as u128;
        run(&mut cpu, &mut mem, 0x9E71_0381);
        assert_eq!(cpu.rx(1), 3);
    }

    #[test]
    fn pipes_share_a_buffer_and_dirfd_resolution_works() {
        use crate::vfs::Vfs;
        let root = std::env::temp_dir().join(format!("aixodia-pipes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/hello"), b"hi").unwrap();
        let mut vfs = Vfs::new(root.clone());
        let (rd, wr) = vfs.pipe();
        assert_eq!(vfs.write(wr, b"abc"), 3);
        assert_eq!(vfs.read(rd, 2).unwrap(), b"ab");
        assert_eq!(vfs.read(rd, 2).unwrap(), b"c");
        // A relative openat under an open directory fd sees that dir.
        let dfd = vfs.openat_in(-100, "/sub", 0) as i32;
        let host = vfs.resolve_at(dfd, "hello");
        assert_eq!(std::fs::read(host).unwrap(), b"hi");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mincore_fails_on_unmapped_ranges() {
        use crate::syscall::{dispatch, SigState, SysOutcome};
        use crate::vfs::Vfs;
        let mut vfs = Vfs::new(std::env::temp_dir());
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(8192, Prot::RW);
        let mut cpu = crate::cpu::Cpu::new(base, base + 8192);
        let mut sigs = SigState {
            handlers: std::collections::BTreeMap::new(),
            blocked: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            ..Default::default()
        };
        // Mapped page -> 0 with vec set.
        cpu.wx(8, 232, true);
        cpu.wx(0, base, true);
        cpu.wx(1, 4096, true);
        cpu.wx(2, base + 0x1000, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs, 1, 1) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
        }
        assert_eq!(mem.read_u8(base + 0x1000).unwrap(), 1);
        // Unmapped page -> ENOMEM (-12), so grep's address scan terminates.
        cpu.wx(0, 0x1234_0000_0000, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs, 1, 1) {
            SysOutcome::Continue(r) => assert_eq!(r, -12),
            SysOutcome::Exit(_) => panic!("exit"),
                SysOutcome::Kill(_) | SysOutcome::Trap => panic!("seccomp kill/trap"),
        }
    }

    #[test]
    fn unsigned_imm_sign_extending_loads_sign_extend() {
        use crate::cpu::Step;
        use crate::memory::GuestMemory;
        let base = 0x0040_0000u64;
        let mut mem = GuestMemory::new();
        mem.map_fixed(base, 4096, Prot::RWX);
        mem.write_u32(base + 0x100, 0x8000_0080).unwrap();
        let mut cpu = crate::cpu::Cpu::new(base, base + 0x800);
        cpu.wx(0, base + 0x100, true);
        // LDRSW x1, [x0] (opc=2): sign-extends into the full register.
        // Regression: bit 22 alone read as "not load", so this stored.
        mem.write_u32(base, 0xB980_0001).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.rx(1), 0xFFFF_FFFF_8000_0080);
        assert_eq!(
            mem.read_u32(base + 0x100).unwrap(),
            0x8000_0080,
            "a load must not write"
        );
        // LDRSW w2, [x0] (opc=3): sign-extends to 32 bits, top zeroed.
        mem.write_u32(base, 0xB9C0_0002).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.rx(2), 0x8000_0080);
        // LDRSB x3, [x0] (opc=2, size=0): 0x80 sign-extends to all-ones high bits.
        mem.write_u32(base, 0x3980_0003).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), Step::Continue);
        assert_eq!(cpu.rx(3), 0xFFFF_FFFF_FFFF_FF80);
    }

    #[test]
    fn remapped_pages_are_zeroed_and_partial_unmap_trims() {
        let mut mem = GuestMemory::new();
        let base = 0x0040_0000u64;
        mem.map_fixed(base, 8192, Prot::RW);
        mem.write_bytes(base, &[0xAA; 8192]).unwrap();
        // munmap + mmap at the same address must yield zero pages,
        // not the previous arena's contents.
        mem.unmap(base, 8192);
        mem.map_fixed(base, 8192, Prot::RW);
        assert_eq!(mem.read_bytes(base, 8192).unwrap(), vec![0u8; 8192]);
        // A partial unmap removes only its range; the surviving
        // halves keep their bytes and the hole faults.
        mem.write_bytes(base, &[0xBB; 8192]).unwrap();
        mem.unmap(base + 4096, 4096);
        assert_eq!(mem.read_bytes(base, 4096).unwrap(), vec![0xBBu8; 4096]);
        assert!(mem.read_bytes(base + 4096, 1).is_err());
        // MAP_FIXED over part of a region zeroes that part and
        // preserves the rest (ELF segments share boundary pages).
        mem.map_fixed(base, 4096, Prot::RW);
        assert_eq!(mem.read_bytes(base, 4096).unwrap(), vec![0u8; 4096]);
    }

    #[test]
    fn tmpfile_survives_fork_child_close_and_links_into_place() {
        use crate::vfs::Vfs;
        let root = std::env::temp_dir().join(format!("aixodia-tmpfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lists/partial")).unwrap();
        let mut vfs = Vfs::new(root.clone());
        // O_TMPFILE | O_RDWR | O_CLOEXEC, as apt creates its downloads.
        let fd = vfs.openat("/lists/partial", 0x400000 | 2 | 0x80000) as i32;
        assert!(fd >= 3, "tmpfile fd: {fd}");
        assert_eq!(vfs.write(fd, b"release-data"), 12);
        // The method child inherits the fd and its exec closes the
        // CLOEXEC copy; that close must not unlink the parent's file.
        let mut child = vfs.fork_child();
        child.close_cloexec();
        drop(child);
        assert_eq!(
            vfs.linkat(-100, &format!("/proc/self/fd/{fd}"), -100, "/lists/InRelease", 0),
            0,
            "parent links the tmpfile into place after the child closed its copy"
        );
        assert_eq!(
            std::fs::read(root.join("lists/InRelease")).unwrap(),
            b"release-data"
        );
        // Closing the parent's fd afterwards must not delete the
        // file under its new name.
        assert_eq!(vfs.close(fd), 0);
        assert!(root.join("lists/InRelease").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dup3_overwriting_a_pipe_writer_releases_it() {
        use crate::vfs::Vfs;
        let mut vfs = Vfs::new(PathBuf::from("/tmp"));
        let (rd1, wr1) = vfs.pipe();
        let (_rd2, wr2) = vfs.pipe();
        // dup2(wr2, wr1) closes the old wr1: pipe1 then has no
        // writers, so its reader sees EOF instead of blocking forever.
        assert_eq!(vfs.dup3(wr2, wr1), wr1 as i64);
        assert_eq!(vfs.pipe_writers(rd1), 0);
        assert!(vfs.read(rd1, 1).unwrap().is_empty(), "EOF on pipe1");
    }

    #[test]
    fn pty_master_and_slave_exchange_bytes() {
        use crate::vfs::Vfs;
        let mut vfs = Vfs::new(PathBuf::from("/tmp"));
        let master = vfs.openat("/dev/ptmx", 2) as i32;
        assert!(master >= 3, "ptmx fd: {master}");
        let id = vfs.pty_id(master).expect("master has a pty id");
        let slave = vfs.openat(&format!("/dev/pts/{id}"), 2) as i32;
        assert!(slave >= 3 && slave != master);
        // Slave output is master input and vice versa.
        assert_eq!(vfs.write(slave, b"dpkg output\n"), 12);
        assert_eq!(vfs.read(master, 64).unwrap(), b"dpkg output\n");
        assert_eq!(vfs.write(master, b"y\n"), 2);
        assert_eq!(vfs.read(slave, 64).unwrap(), b"y\n");
        // Closing the slave hangs up the master.
        assert_eq!(vfs.close(slave), 0);
        assert!(vfs.fd_hangup(master));
        assert!(vfs.read(master, 64).unwrap().is_empty());
        // /dev/null and /dev/zero behave as devices, not rootfs files.
        let null = vfs.openat("/dev/null", 2) as i32;
        assert!(vfs.read(null, 8).unwrap().is_empty());
        assert_eq!(vfs.write(null, b"gone"), 4);
        let zero = vfs.openat("/dev/zero", 0) as i32;
        assert_eq!(vfs.read(zero, 4).unwrap(), vec![0u8; 4]);
    }

    #[test]
    fn getdents64_walks_a_directory_by_cookie() {
        use crate::vfs::Vfs;

        let root = std::env::temp_dir().join(format!("aixodia-getdents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub/adir")).unwrap();
        std::fs::write(root.join("sub/file1"), b"one").unwrap();
        std::fs::write(root.join("sub/file2"), b"two").unwrap();

        let mut vfs = Vfs::new(root.clone());
        let fd = vfs.openat("/sub", 0);
        assert!(fd >= 3, "openat dir fd: {fd}");

        fn names(bytes: &[u8]) -> Vec<String> {
            let mut out = Vec::new();
            let mut at = 0;
            while at < bytes.len() {
                let reclen =
                    u16::from_le_bytes(bytes[at + 16..at + 18].try_into().unwrap()) as usize;
                assert!(
                    reclen >= 20 && at + reclen <= bytes.len(),
                    "bad reclen {reclen}"
                );
                let name = &bytes[at + 19..at + reclen];
                let end = name.iter().position(|&b| b == 0).unwrap();
                out.push(String::from_utf8_lossy(&name[..end]).into_owned());
                at += reclen;
            }
            out
        }

        // A 40-byte buffer forces several calls; the cookie carries the
        // walk across them, and an empty batch ends it.
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..20 {
            let batch = vfs.getdents(fd as i32, 40).unwrap();
            if batch.is_empty() {
                break;
            }
            seen.extend(names(&batch));
        }
        assert_eq!(seen, [".", "..", "adir", "file1", "file2"]);
        assert!(
            vfs.getdents(fd as i32, 40).unwrap().is_empty(),
            "an exhausted walk stays at the end"
        );
        // lseek SEEK_SET 0 rewinds the walk, as rewinddir does.
        assert_eq!(vfs.lseek(fd as i32, 0, 0), 0);
        assert_eq!(names(&vfs.getdents(fd as i32, 4096).unwrap()).len(), 5);

        let file_fd = vfs.openat("/sub/file1", 0);
        assert_eq!(vfs.getdents(file_fd as i32, 4096), Err(-20)); // ENOTDIR
        assert_eq!(vfs.getdents(99, 4096), Err(-9)); // EBADF
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_cache_sees_create_delete_rename_and_dirfd_fast_path() {
        use crate::vfs::Vfs;

        let root = std::env::temp_dir().join(format!("aixodia-dircache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/keep"), b"k").unwrap();
        // Absolute symlink: following it must stay in the rootfs
        // even on the dirfd fast path (which must fall back).
        std::os::unix::fs::symlink("/sub/keep", root.join("sub/link")).unwrap();

        let mut vfs = Vfs::new(root.clone());
        let list = |vfs: &mut Vfs| -> Vec<String> {
            let fd = vfs.openat("/sub", 0) as i32;
            let bytes = vfs.getdents(fd, 8192).unwrap();
            vfs.close(fd);
            let mut out = Vec::new();
            let mut at = 0;
            while at < bytes.len() {
                let reclen =
                    u16::from_le_bytes(bytes[at + 16..at + 18].try_into().unwrap()) as usize;
                let name = &bytes[at + 19..at + reclen];
                let end = name.iter().position(|&b| b == 0).unwrap();
                out.push(String::from_utf8_lossy(&name[..end]).into_owned());
                at += reclen;
            }
            out
        };
        assert_eq!(list(&mut vfs), [".", "..", "keep", "link"]);
        // Second listing is served from the cache; a guest
        // mutation clears it (syscall layer), a host mutation is
        // caught by the mtime validation.
        std::fs::write(root.join("sub/new"), b"n").unwrap();
        vfs.clear_dir_cache();
        assert_eq!(list(&mut vfs), [".", "..", "keep", "link", "new"]);
        std::fs::rename(root.join("sub/new"), root.join("sub/renamed")).unwrap();
        assert!(list(&mut vfs).contains(&"renamed".to_string()));
        std::fs::remove_file(root.join("sub/renamed")).unwrap();
        vfs.clear_dir_cache();
        assert_eq!(list(&mut vfs), [".", "..", "keep", "link"]);

        // Dirfd-relative stat/open of a plain file (fast path)
        // and of the absolute symlink (fallback) agree.
        let dirfd = vfs.openat("/sub", 0) as i32;
        let st = vfs.stat_at(dirfd, "keep", true).unwrap();
        assert_eq!(st.size, 1);
        let st = vfs.stat_at(dirfd, "link", true).unwrap();
        assert_eq!(st.size, 1, "followed link stats the guest target");
        let st = vfs.stat_at(dirfd, "link", false).unwrap();
        assert_eq!(st.mode & 0o170000, 0o120000, "lstat sees the link");
        let fd = vfs.openat_in(dirfd, "link", 0) as i32;
        assert!(fd >= 3);
        assert_eq!(vfs.read(fd, 4).unwrap(), b"k");
        assert!(vfs.stat_at(dirfd, "missing", true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_cache_sees_symlink_retarget_after_clear() {
        use crate::vfs::Vfs;

        let root = std::env::temp_dir().join(format!("aixodia-rescache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/f"), b"a").unwrap();
        std::fs::write(root.join("b/f"), b"bb").unwrap();
        std::os::unix::fs::symlink("/a", root.join("link")).unwrap();

        let mut vfs = Vfs::new(root.clone());
        // First resolve populates the cache; second is served
        // from it and must agree.
        assert_eq!(vfs.resolve_follow(-100, "/link/f"), root.join("a/f"));
        assert_eq!(vfs.resolve_follow(-100, "/link/f"), root.join("a/f"));
        // Retarget the link; the syscall layer clears the cache
        // on symlink/unlink, so the new target is seen.
        std::fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink("/b", root.join("link")).unwrap();
        vfs.clear_dir_cache();
        assert_eq!(vfs.resolve_follow(-100, "/link/f"), root.join("b/f"));
        let fd = vfs.openat("/link/f", 0) as i32;
        assert_eq!(vfs.read(fd, 4).unwrap(), b"bb");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn vfork_suspends_parent_until_child_exits() {
        // dash spawns external commands with vfork
        // (CLONE_VM|CLONE_VFORK|SIGCHLD = 0x4111): the child shares
        // the parent's address space and the kernel suspends the
        // parent until the child execs or exits. Running the
        // parent first let it reuse the stack/heap under the
        // child, faulting the child and smashing the parent's
        // stack canary (`sh -c 'ls /'` died, direct ls worked).
        //
        // Guest: child stores 1 to a shared word and exits; the
        // parent then loads the word, adds 10, stores it back,
        // wait4s and exits with the word. Suspended parent sees
        // 1 and exits 11; a parent that ran first would store 10,
        // block in wait4, and the child would overwrite with 1.
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        let code_base = 0x0040_0000u64;
        rt.proc.mem.map_fixed(code_base, 4096, Prot::RWX);
        // MOVZ X1, #0x40, LSL #16 ; ADD X1, X1, #0x800 -> marker
        let marker_hi = 0xD2A0_0000 | (0x40 << 5) | 1;
        let insns: [u32; 31] = [
            movz(0, 0x4111), // clone flags: VM|VFORK|SIGCHLD
            movz(1, 0),      // child stack = 0 (share parent's)
            movz(2, 0),
            movz(3, 0),
            movz(4, 0),
            movz(8, 220), // SYS_clone
            SVC0,
            0xB400_0000 | (17 << 5), // CBZ X0, child (index 24)
            // parent
            marker_hi,
            add_imm(1, 1, 0x800),
            0xF940_0022, // LDR X2, [X1]
            add_imm(2, 2, 10),
            0xF900_0022, // STR X2, [X1]
            0x9280_0000, // MOVN X0, #0  (wait4 pid = -1)
            movz(1, 0),
            movz(2, 0),
            movz(3, 0),
            movz(8, 260), // SYS_wait4
            SVC0,
            marker_hi,
            add_imm(1, 1, 0x800),
            0xF940_0020, // LDR X0, [X1]
            movz(8, 94), // SYS_exit_group
            SVC0,
            // child (index 24)
            marker_hi,
            add_imm(1, 1, 0x800),
            movz(2, 1),
            0xF900_0022, // STR X2, [X1]
            movz(0, 7),
            movz(8, 94),
            SVC0,
        ];
        for (i, w) in insns.iter().enumerate() {
            rt.proc
                .mem
                .write_u32(code_base + (i as u64) * 4, *w)
                .unwrap();
        }
        rt.proc.cpu = crate::cpu::Cpu::new(code_base, 0x007f_ffff_0000);
        assert_eq!(rt.run(100_000), RunResult::Exited(11));
    }

    #[test]
    fn socket_poll_readiness_is_reachable() {
        // fd_readable/fd_writable had a catch-all arm before the
        // Socket arm, so poll never reported a socket ready and
        // guest DNS hung in ppoll forever (glibc polls for
        // POLLOUT before sending the query).
        use crate::vfs::Vfs;
        let mut vfs = Vfs::new(PathBuf::from("/tmp"));
        let rx = vfs.open_socket(2, 2) as i32;
        let tx = vfs.open_socket(2, 2) as i32;
        assert!(rx >= 3 && tx >= 3, "socket fds: {rx} {tx}");
        assert_eq!(vfs.fd_writable(tx), Some(true));
        assert_eq!(vfs.fd_readable(rx), Some(false));
        let addr = vfs.socket_local_addr(rx).expect("udp local addr");
        assert_eq!(vfs.socket_connect(tx, addr), 0);
        assert_eq!(vfs.socket_send(tx, b"hi", None), Ok(2));
        assert_eq!(vfs.fd_readable(rx), Some(true));
        let (data, _src) = vfs.socket_recv(rx, 16, true).unwrap();
        assert_eq!(data, b"hi");
    }

    #[test]
    fn utimensat_symlinkat_mknodat_work() {
        // tar/dpkg stamp every extracted file with utimensat;
        // ENOSYS failed the whole .deb unpack ("Cannot utime").
        use crate::vfs::Vfs;
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("aixodia-utime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("f.txt"), b"x").unwrap();
        let mut vfs = Vfs::new(root.clone());
        let when = [(1_700_000_000i64, 0i64), (1_700_000_100, 500_000_000)];
        assert_eq!(vfs.utimensat(-100, Some("/f.txt"), Some(when), 0), 0);
        let md = std::fs::metadata(root.join("f.txt")).unwrap();
        assert_eq!(md.atime(), 1_700_000_000);
        assert_eq!(md.mtime(), 1_700_000_100);
        assert_eq!(vfs.symlinkat("f.txt", -100, "/link.txt"), 0);
        assert_eq!(
            std::fs::read_link(root.join("link.txt")).unwrap(),
            PathBuf::from("f.txt")
        );
        assert_eq!(vfs.symlinkat("f.txt", -100, "/link.txt"), -17); // EEXIST
        assert_eq!(vfs.mknodat(-100, "/newdir", 0o040755), 0);
        assert!(root.join("newdir").is_dir());
        assert_eq!(vfs.mknodat(-100, "/fifo", 0o010644), 0);
        assert_eq!(
            std::fs::metadata(root.join("fifo")).unwrap().mode() & 0o170000,
            0o010000
        );
        // O_CREAT|O_EXCL on an existing file must fail EEXIST:
        // tar relies on it to unlink and retry, and ignoring it
        // left stale tails in dpkg's tmp.ci/control.
        let excl = 1 | 0o100 | 0o200; // O_WRONLY|O_CREAT|O_EXCL
        assert_eq!(vfs.openat("/f.txt", excl), -17);
        let fd = vfs.openat("/fresh.txt", excl);
        assert!(fd >= 3, "excl create fd: {fd}");
        assert_eq!(vfs.openat("/missing.txt", 0), -2); // ENOENT
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn simd_element_moves_scalar_dup_smov_ins() {
        // mov s15, v31.s[3] (0x5e1c07ef) is the first instruction
        // python3 faulted on; the scalar DUP form must zero-extend
        // the lane, not broadcast it. SMOV was not decoded at all,
        // and MOV Vd.D[0], Xn returned undefined.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        cpu.v[31] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        cpu.v[15] = u128::MAX;
        run(&mut cpu, &mut mem, 0x5E1C_07EF); // mov s15, v31.s[3]
        assert_eq!(cpu.v[15], 0x1122_3344u128);
        // dup d0, v1.d[1] (scalar) vs dup v0.4s, v1.s[2] (vector)
        cpu.v[1] = 0xAABB_CCDD_EEFF_0011_2233_4455_6677_8899u128;
        run(&mut cpu, &mut mem, 0x5E18_0420);
        assert_eq!(cpu.v[0], 0xAABB_CCDD_EEFF_0011u128);
        run(&mut cpu, &mut mem, 0x4E14_0420);
        assert_eq!(cpu.v[0], 0xEEFF_0011_EEFF_0011_EEFF_0011_EEFF_0011u128);
        // smov x0, v1.s[1]: sign-extend 32 -> 64
        cpu.v[1] = 0x8000_0001u128 << 32;
        run(&mut cpu, &mut mem, 0x4E0C_2C20);
        assert_eq!(cpu.rx(0), 0xFFFF_FFFF_8000_0001);
        // smov w0, v1.b[1]: sign-extend 8 -> 32, upper half zero
        cpu.v[1] = 0x8000u128;
        run(&mut cpu, &mut mem, 0x0E03_2C20);
        assert_eq!(cpu.rx(0), 0xFFFF_FF80);
        // mov v0.d[0], x1: only the low lane changes
        cpu.v[0] = u128::MAX;
        cpu.wx(1, 0x0123_4567_89AB_CDEF, true);
        run(&mut cpu, &mut mem, 0x4E08_1C20);
        assert_eq!(cpu.v[0], 0xFFFF_FFFF_FFFF_FFFF_0123_4567_89AB_CDEFu128);
    }

    #[test]
    fn simd_by_element_fp_and_integer() {
        // fmul v30.2s, v30.2s, v31.s[0] (0x0f9f93de) is where
        // node faulted; the whole by-element class was missing.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        let s = |v: f32| v.to_bits() as u128;
        // v30.2s = [2.0, 3.0], v31.s[0] = 4.0 -> [8.0, 12.0]
        cpu.v[30] = s(2.0) | (s(3.0) << 32) | (u128::MAX << 64);
        cpu.v[31] = s(4.0);
        run(&mut cpu, &mut mem, 0x0F9F_93DE);
        assert_eq!(cpu.v[30], s(8.0) | (s(12.0) << 32));
        // fmla v0.4s, v1.4s, v2.s[1]: dest += a * elem
        cpu.v[0] = s(1.0) | (s(1.0) << 32) | (s(1.0) << 64) | (s(1.0) << 96);
        cpu.v[1] = s(2.0) | (s(3.0) << 32) | (s(4.0) << 64) | (s(5.0) << 96);
        cpu.v[2] = s(10.0) | (s(0.5) << 32);
        run(&mut cpu, &mut mem, 0x4FA2_1020);
        assert_eq!(
            cpu.v[0],
            s(2.0) | (s(2.5) << 32) | (s(3.0) << 64) | (s(3.5) << 96)
        );
        // fmls v0.2d, v1.2d, v2.d[1]: dest -= a * elem
        let d = |v: f64| v.to_bits() as u128;
        cpu.v[0] = d(10.0) | (d(10.0) << 64);
        cpu.v[1] = d(2.0) | (d(3.0) << 64);
        cpu.v[2] = d(99.0) | (d(0.25) << 64);
        run(&mut cpu, &mut mem, 0x4FC2_5820);
        assert_eq!(cpu.v[0], d(9.5) | (d(9.25) << 64));
        // fmul d0, d1, v2.d[1] (scalar)
        cpu.v[1] = d(6.0);
        run(&mut cpu, &mut mem, 0x5FC2_9820);
        assert_eq!(cpu.v[0], d(1.5));
        // mul v0.4s, v1.4s, v2.s[1]
        cpu.v[1] = 1 | (2 << 32) | (3 << 64) | (4 << 96);
        cpu.v[2] = 100 | (7 << 32);
        run(&mut cpu, &mut mem, 0x4FA2_8020);
        assert_eq!(cpu.v[0], 7 | (14 << 32) | (21 << 64) | (28 << 96));
        // mla v0.8h, v1.8h, v2.h[7]: dest += a * elem, H index
        // uses all three index bits and Rm is V0-V15 only.
        cpu.v[0] = 0x0001_0001_0001_0001_0001_0001_0001_0001u128;
        cpu.v[1] = 0x0002_0002_0002_0002_0002_0002_0002_0002u128;
        cpu.v[2] = 3u128 << (7 * 16);
        run(&mut cpu, &mut mem, 0x6F72_0820);
        assert_eq!(cpu.v[0], 0x0007_0007_0007_0007_0007_0007_0007_0007u128);
        // sqdmulh v0.4s, v1.4s, v2.s[1]: sat((2*a*b) >> 32),
        // including the INT_MIN * INT_MIN saturation corner.
        cpu.v[1] = (0x4000_0000u128)
            | (0x8000_0000u128 << 32)
            | (0xC000_0000u128 << 64)
            | (1u128 << 96);
        cpu.v[2] = 0x4000_0000u128 << 32;
        run(&mut cpu, &mut mem, 0x4FA2_C020);
        assert_eq!(
            cpu.v[0],
            0x2000_0000u128
                | (0xC000_0000u128 << 32)
                | (0xE000_0000u128 << 64)
                | (0u128 << 96)
        );
        // smull v0.2d, v1.2s, v2.s[1] and umull2 (high source)
        cpu.v[1] = 0xFFFF_FFFEu128 | (3u128 << 32) | (5u128 << 64) | (7u128 << 96);
        cpu.v[2] = 10u128 << 32;
        run(&mut cpu, &mut mem, 0x0FA2_A020);
        assert_eq!(cpu.v[0], (-20i128 as u128 as u64) as u128 | (30u128 << 64));
        run(&mut cpu, &mut mem, 0x6FA2_A020); // umull2 v0.2d, v1.4s, v2.s[1]
        assert_eq!(cpu.v[0], 50u128 | (70u128 << 64));
        // sqdmlal d0, s1, v2.s[1] (scalar long): dest += 2*a*b
        cpu.v[0] = 100;
        cpu.v[1] = 3;
        cpu.v[2] = 4u128 << 32;
        run(&mut cpu, &mut mem, 0x5FA2_3020);
        assert_eq!(cpu.v[0], 124);
    }

    #[test]
    fn simd_vector_fp_three_same_and_two_reg_misc() {
        // Vector FP arithmetic and two-register misc were not
        // decoded at all before this round.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        let s = |v: f32| v.to_bits() as u128;
        let d = |v: f64| v.to_bits() as u128;
        cpu.v[1] = s(1.5) | (s(-2.0) << 32) | (s(3.0) << 64) | (s(0.25) << 96);
        cpu.v[2] = s(0.5) | (s(2.0) << 32) | (s(-3.0) << 64) | (s(4.0) << 96);
        run(&mut cpu, &mut mem, 0x4E22_D420); // fadd v0.4s
        assert_eq!(
            cpu.v[0],
            s(2.0) | (s(0.0) << 32) | (s(0.0) << 64) | (s(4.25) << 96)
        );
        run(&mut cpu, &mut mem, 0x6E22_DC20); // fmul v0.4s
        assert_eq!(
            cpu.v[0],
            s(0.75) | (s(-4.0) << 32) | (s(-9.0) << 64) | (s(1.0) << 96)
        );
        run(&mut cpu, &mut mem, 0x6E22_FC20); // fdiv v0.4s
        assert_eq!(
            cpu.v[0],
            s(3.0) | (s(-1.0) << 32) | (s(-1.0) << 64) | (s(0.0625) << 96)
        );
        run(&mut cpu, &mut mem, 0x4E22_F420); // fmax v0.4s
        assert_eq!(
            cpu.v[0],
            s(1.5) | (s(2.0) << 32) | (s(3.0) << 64) | (s(4.0) << 96)
        );
        cpu.v[0] = s(1.0) | (s(1.0) << 32) | (s(1.0) << 64) | (s(1.0) << 96);
        run(&mut cpu, &mut mem, 0x4E22_CC20); // fmla v0.4s
        assert_eq!(
            cpu.v[0],
            s(1.75) | (s(-3.0) << 32) | (s(-8.0) << 64) | (s(2.0) << 96)
        );
        run(&mut cpu, &mut mem, 0x4E22_E420); // fcmeq v0.4s
        assert_eq!(cpu.v[0], 0);
        run(&mut cpu, &mut mem, 0x6E22_D420); // faddp v0.4s
        assert_eq!(
            cpu.v[0],
            s(-0.5) | (s(3.25) << 32) | (s(2.5) << 64) | (s(1.0) << 96)
        );
        // fsub v0.2d
        cpu.v[1] = d(5.0) | (d(1.0) << 64);
        cpu.v[2] = d(2.0) | (d(4.0) << 64);
        run(&mut cpu, &mut mem, 0x4EE2_D420);
        assert_eq!(cpu.v[0], d(3.0) | (d(-3.0) << 64));
        // fabd s0, s1, s2 and frecps s0, s1, s2 (scalar forms)
        cpu.v[1] = s(1.0);
        cpu.v[2] = s(3.5);
        run(&mut cpu, &mut mem, 0x7EA2_D420);
        assert_eq!(cpu.v[0], s(2.5));
        cpu.v[1] = s(0.5);
        cpu.v[2] = s(2.0);
        run(&mut cpu, &mut mem, 0x5E22_FC20);
        assert_eq!(cpu.v[0], s(1.0)); // 2 - 0.5*2
        // Two-register misc: fabs/fneg/fsqrt/frint/fcvt/cmp-zero
        cpu.v[1] = s(-1.5) | (s(2.5) << 32) | (s(-0.0) << 64) | (s(4.0) << 96);
        run(&mut cpu, &mut mem, 0x4EA0_F820); // fabs v0.4s
        assert_eq!(
            cpu.v[0],
            s(1.5) | (s(2.5) << 32) | (s(0.0) << 64) | (s(4.0) << 96)
        );
        cpu.v[1] = d(1.5) | (d(-2.5) << 64);
        run(&mut cpu, &mut mem, 0x6EE0_F820); // fneg v0.2d
        assert_eq!(cpu.v[0], d(-1.5) | (d(2.5) << 64));
        cpu.v[1] = s(4.0) | (s(2.0) << 32) | (s(0.25) << 64) | (s(1.0) << 96);
        run(&mut cpu, &mut mem, 0x6EA1_F820); // fsqrt v0.4s
        assert_eq!(
            cpu.v[0],
            s(2.0) | (s(2.0f32.sqrt()) << 32) | (s(0.5) << 64) | (s(1.0) << 96)
        );
        cpu.v[1] = s(1.5) | (s(2.5) << 32) | (s(-1.5) << 64) | (s(0.4) << 96);
        run(&mut cpu, &mut mem, 0x4E21_8820); // frintn v0.4s (ties to even)
        assert_eq!(
            cpu.v[0],
            s(2.0) | (s(2.0) << 32) | (s(-2.0) << 64) | (s(0.0) << 96)
        );
        cpu.v[1] = d(1.9) | (d(-1.9) << 64);
        run(&mut cpu, &mut mem, 0x4EE1_9820); // frintz v0.2d
        assert_eq!(cpu.v[0], d(1.0) | (d(-1.0) << 64));
        cpu.v[1] = d(1.5) | (d(-2.5) << 64);
        run(&mut cpu, &mut mem, 0x0E61_6820); // fcvtn v0.2s, v1.2d
        assert_eq!(cpu.v[0], s(1.5) | (s(-2.5) << 32));
        cpu.v[1] = s(1.0) | (s(2.0) << 32) | (s(3.0) << 64) | (s(4.0) << 96);
        run(&mut cpu, &mut mem, 0x4E61_7820); // fcvtl2 v0.2d, v1.4s
        assert_eq!(cpu.v[0], d(3.0) | (d(4.0) << 64));
        cpu.v[1] = s(0.0) | (s(1.0) << 32) | (s(-1.0) << 64) | (s(-0.0) << 96);
        run(&mut cpu, &mut mem, 0x4EA0_D820); // fcmeq v0.4s, #0
        assert_eq!(
            cpu.v[0],
            0xFFFF_FFFFu128 | (0xFFFF_FFFFu128 << 96)
        );
        cpu.v[1] = d(1.0) | (d(-1.0) << 64);
        run(&mut cpu, &mut mem, 0x4EE0_C820); // fcmgt v0.2d, #0
        assert_eq!(cpu.v[0], u64::MAX as u128);
        cpu.v[1] = s(2.0) | (s(4.0) << 32) | (s(1.0) << 64) | (s(0.5) << 96);
        run(&mut cpu, &mut mem, 0x4EA1_D820); // frecpe v0.4s
        assert_eq!(
            cpu.v[0],
            s(0.5) | (s(0.25) << 32) | (s(1.0) << 64) | (s(2.0) << 96)
        );
        // Scalar pairwise and reductions
        cpu.v[1] = s(1.5) | (s(2.5) << 32);
        run(&mut cpu, &mut mem, 0x7E30_D820); // faddp s0, v1.2s
        assert_eq!(cpu.v[0], s(4.0));
        cpu.v[1] = s(1.0) | (s(9.0) << 32) | (s(3.0) << 64) | (s(-2.0) << 96);
        run(&mut cpu, &mut mem, 0x6E30_F820); // fmaxv s0, v1.4s
        assert_eq!(cpu.v[0], s(9.0));
        run(&mut cpu, &mut mem, 0x6EB0_F820); // fminv s0, v1.4s
        assert_eq!(cpu.v[0], s(-2.0));
        // FMOV vector immediate
        run(&mut cpu, &mut mem, 0x4F03_F600); // fmov v0.4s, #1.0
        assert_eq!(
            cpu.v[0],
            s(1.0) | (s(1.0) << 32) | (s(1.0) << 64) | (s(1.0) << 96)
        );
        run(&mut cpu, &mut mem, 0x6F00_F400); // fmov v0.2d, #2.0
        assert_eq!(cpu.v[0], d(2.0) | (d(2.0) << 64));
    }

    #[test]
    fn simd_single_structure_ld_st() {
        // ld1 {v28.s}[1], [x5] (0x0d4090bc) faulted git add;
        // only the .D lane form existed before.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        let data = base + 512;
        mem.write_u32(data, 0xDEAD_BEEF).unwrap();
        cpu.wx(5, data, true);
        cpu.v[28] = u128::MAX;
        run(&mut cpu, &mut mem, 0x0D40_90BC); // ld1 {v28.s}[1], [x5]
        assert_eq!(
            cpu.v[28],
            0xFFFF_FFFF_FFFF_FFFF_DEAD_BEEF_FFFF_FFFFu128
        );
        // st1 {v0.s}[1], [x1] stores just that lane
        cpu.v[0] = 0x1111_1111_2222_2222_3333_3333_4444_4444u128;
        cpu.wx(1, data + 16, true);
        run(&mut cpu, &mut mem, 0x0D00_9020);
        assert_eq!(mem.read_u32(data + 16).unwrap(), 0x3333_3333);
        // ld1 {v0.b}[15], [x1], #1: top lane plus post-index
        mem.write_u8(data + 32, 0xAB).unwrap();
        cpu.wx(1, data + 32, true);
        cpu.v[0] = 0;
        run(&mut cpu, &mut mem, 0x4DDF_1C20);
        assert_eq!(cpu.v[0], 0xABu128 << 120);
        assert_eq!(cpu.rx(1), data + 33);
        // ld2 {v0.h, v1.h}[3], [x2]: two lanes from memory
        mem.write_u16(data + 64, 0x1234).unwrap();
        mem.write_u16(data + 66, 0x5678).unwrap();
        cpu.wx(2, data + 64, true);
        cpu.v[0] = 0;
        cpu.v[1] = 0;
        run(&mut cpu, &mut mem, 0x0D60_5840);
        assert_eq!(cpu.v[0], 0x1234u128 << 48);
        assert_eq!(cpu.v[1], 0x5678u128 << 48);
        // ld4 {v0.b..v3.b}[1], [x2], #4
        mem.write_bytes(data + 96, &[10, 20, 30, 40]).unwrap();
        cpu.wx(2, data + 96, true);
        for r in 0..4 {
            cpu.v[r] = 0;
        }
        run(&mut cpu, &mut mem, 0x0DFF_2440);
        assert_eq!(cpu.v[0], 10u128 << 8);
        assert_eq!(cpu.v[1], 20u128 << 8);
        assert_eq!(cpu.v[2], 30u128 << 8);
        assert_eq!(cpu.v[3], 40u128 << 8);
        assert_eq!(cpu.rx(2), data + 100);
        // st2 {v0.d, v1.d}[1], [x2]
        cpu.v[0] = 0xAAAA_AAAA_AAAA_AAAA_1111_1111_1111_1111u128;
        cpu.v[1] = 0xBBBB_BBBB_BBBB_BBBB_2222_2222_2222_2222u128;
        cpu.wx(2, data + 128, true);
        run(&mut cpu, &mut mem, 0x4D20_8440);
        assert_eq!(mem.read_u64(data + 128).unwrap(), 0xAAAA_AAAA_AAAA_AAAA);
        assert_eq!(mem.read_u64(data + 136).unwrap(), 0xBBBB_BBBB_BBBB_BBBB);
    }

    #[test]
    fn simd_integer_three_same_and_shift_immediate_gaps() {
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        let w = |a: u32, b: u32, c: u32, d: u32| -> u128 {
            a as u128 | ((b as u128) << 32) | ((c as u128) << 64) | ((d as u128) << 96)
        };
        cpu.v[1] = w(10, 0xFFFF_FFF6, 0x7FFF_FFFF, 5); // 10, -10, INT_MAX, 5
        cpu.v[2] = w(4, 4, 1, 0xFFFF_FFFB); // 4, 4, 1, -5
        run(&mut cpu, &mut mem, 0x4EA2_0420); // shadd v0.4s
        assert_eq!(cpu.v[0], w(7, 0xFFFF_FFFD, 0x4000_0000, 0));
        run(&mut cpu, &mut mem, 0x4EA2_0C20); // sqadd v0.4s (saturates)
        assert_eq!(cpu.v[0], w(14, 0xFFFF_FFFA, 0x7FFF_FFFF, 0));
        cpu.v[1] = w(3, 0, 0xFFFF_FFFF, 10);
        cpu.v[2] = w(5, 1, 1, 3);
        run(&mut cpu, &mut mem, 0x6EA2_2C20); // uqsub v0.4s
        assert_eq!(cpu.v[0], w(0, 0, 0xFFFF_FFFE, 7));
        cpu.v[1] = w(10, 0xFFFF_FFF6, 3, 3);
        cpu.v[2] = w(4, 4, 9, 3);
        run(&mut cpu, &mut mem, 0x4EA2_6420); // smax v0.4s
        assert_eq!(cpu.v[0], w(10, 4, 9, 3));
        run(&mut cpu, &mut mem, 0x6EA2_7420); // uabd v0.4s
        assert_eq!(cpu.v[0], w(6, 0xFFFF_FFF2, 6, 0));
        cpu.v[0] = w(100, 100, 100, 100);
        run(&mut cpu, &mut mem, 0x4EA2_7C20); // saba v0.4s
        assert_eq!(cpu.v[0], w(106, 114, 106, 100));
        // sqdmulh v0.4s, v1.4s, v2.4s
        cpu.v[1] = w(0x4000_0000, 0x8000_0000, 2, 0xFFFF_FFFF);
        cpu.v[2] = w(0x4000_0000, 0x8000_0000, 3, 0xFFFF_FFFF);
        run(&mut cpu, &mut mem, 0x4EA2_B420);
        assert_eq!(cpu.v[0], w(0x2000_0000, 0x7FFF_FFFF, 0, 0));
        // sqshl register: shift amounts are signed lanes of v2
        cpu.v[1] = w(1, 0x4000_0000, 0xFFFF_FFF0, 8);
        cpu.v[2] = w(4, 2, 0xFFFF_FFFE, 0xFFFF_FFFD); // +4, +2, -2, -3
        run(&mut cpu, &mut mem, 0x4EA2_4C20); // sqshl v0.4s
        assert_eq!(cpu.v[0], w(16, 0x7FFF_FFFF, 0xFFFF_FFFC, 1));
        run(&mut cpu, &mut mem, 0x4EA2_5420); // srshl v0.4s (rounding)
        assert_eq!(cpu.v[0], w(16, 0, 0xFFFF_FFFC, 1));
        // Two-register misc integer: suqadd/usqadd/sqabs/saddlp/rbit
        cpu.v[0] = w(0x7FFF_FFFF, 10, 0x8000_0000, 0);
        cpu.v[1] = w(1, 5, 1, 0xFFFF_FFFF);
        run(&mut cpu, &mut mem, 0x4EA0_3820); // suqadd v0.4s
        assert_eq!(cpu.v[0], w(0x7FFF_FFFF, 15, 0x8000_0001, 0x7FFF_FFFF));
        cpu.v[0] = w(0, 10, 0xFFFF_FFFF, 5);
        cpu.v[1] = w(0xFFFF_FFFF, 5, 1, 0xFFFF_FFFB);
        run(&mut cpu, &mut mem, 0x6EA0_3820); // usqadd v0.4s
        assert_eq!(cpu.v[0], w(0, 15, 0xFFFF_FFFF, 0));
        cpu.v[1] = w(0x8000_0000, 0xFFFF_FFFB, 5, 0);
        run(&mut cpu, &mut mem, 0x4EA0_7820); // sqabs v0.4s
        assert_eq!(cpu.v[0], w(0x7FFF_FFFF, 5, 5, 0));
        cpu.v[1] = 0x0002_0001_0004_0003_0006_0005_0008_0007u128;
        run(&mut cpu, &mut mem, 0x4E60_2820); // saddlp v0.4s, v1.8h
        assert_eq!(cpu.v[0], w(15, 11, 7, 3));
        cpu.v[1] = 0x80u128 | (0x01u128 << 8);
        run(&mut cpu, &mut mem, 0x6E60_5820); // rbit v0.16b
        assert_eq!(cpu.v[0], 0x01u128 | (0x80u128 << 8));
        cpu.v[1] = 5 | (7u128 << 64);
        run(&mut cpu, &mut mem, 0x5EF1_B820); // addp d0, v1.2d
        assert_eq!(cpu.v[0], 12);
        // Shift-immediate saturating/narrowing/fixed-point
        cpu.v[1] = w(1, 0x0100_0000, 0xFFFF_FFFF, 0x4000_0000);
        run(&mut cpu, &mut mem, 0x4F28_7420); // sqshl v0.4s, #8
        assert_eq!(cpu.v[0], w(256, 0x7FFF_FFFF, 0xFFFF_FF00, 0x7FFF_FFFF));
        run(&mut cpu, &mut mem, 0x6F28_7420); // uqshl v0.4s, #8
        assert_eq!(cpu.v[0], w(256, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF));
        run(&mut cpu, &mut mem, 0x6F28_6420); // sqshlu v0.4s, #8
        assert_eq!(cpu.v[0], w(256, 0xFFFF_FFFF, 0, 0xFFFF_FFFF));
        cpu.v[1] = w(0x0001_0000, 0x7FFF_FFFF, 0x8000_0000, 0x0000_8000);
        run(&mut cpu, &mut mem, 0x0F18_9420); // sqshrn v0.4h, v1.4s, #8
        assert_eq!(cpu.v[0], 0x0080_8000_7FFF_0100u128);
        cpu.v[0] = u128::MAX;
        run(&mut cpu, &mut mem, 0x6F18_9420); // uqshrn2 v0.8h, v1.4s, #8
        assert_eq!(
            cpu.v[0],
            0x0080_FFFF_FFFF_0100_FFFF_FFFF_FFFF_FFFFu128
        );
        cpu.v[1] = w(0x0000_0180, 0x0000_017F, 0xFFFF_FF80, 0);
        run(&mut cpu, &mut mem, 0x0F18_8C20); // rshrn v0.4h, v1.4s, #8
        assert_eq!(cpu.v[0], 0x0000_0000_0001_0002u128);
        // Fixed-point conversions, fbits=8
        cpu.v[1] = w(256, 0xFFFF_FF00, 128, 0);
        run(&mut cpu, &mut mem, 0x4F38_E420); // scvtf v0.4s, #8
        let s = |v: f32| v.to_bits() as u128;
        assert_eq!(
            cpu.v[0],
            s(1.0) | (s(-1.0) << 32) | (s(0.5) << 64) | (s(0.0) << 96)
        );
        cpu.v[1] = s(1.5) | (s(-1.5) << 32) | (s(0.5) << 64) | (s(1000.0) << 96);
        run(&mut cpu, &mut mem, 0x4F38_FC20); // fcvtzs v0.4s, #8
        assert_eq!(cpu.v[0], w(384, 0xFFFF_FE80, 128, 256_000));
        cpu.v[1] = 512 | (256u128 << 64);
        run(&mut cpu, &mut mem, 0x6F78_E420); // ucvtf v0.2d, #8
        let d = |v: f64| v.to_bits() as u128;
        assert_eq!(cpu.v[0], d(2.0) | (d(1.0) << 64));
    }


    #[test]
    fn simd_crypto_encodings_stay_undefined() {
        // AES/SHA crypto extensions are not implemented and are
        // not advertised in /proc/cpuinfo or AT_HWCAP; they must
        // fault as undefined, never be silently claimed by a
        // neighbouring AdvSIMD handler.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        for (i, insn) in [0x4E28_4820u32, 0x4E28_5820, 0x5E02_4020]
            .iter()
            .enumerate()
        {
            let pc = base + (i as u64) * 4;
            mem.write_u32(pc, *insn).unwrap();
            cpu.pc = pc;
            assert_eq!(cpu.step(&mut mem), Step::Undefined(*insn, pc));
        }
    }


    #[test]
    fn simd_fmov_top_half_and_fcvt_rounding_modes() {
        // fmov x4, v27.d[1] (0x9eae0364) faulted python3's
        // hashlib path; fcvtzs v30.2s (0x0ea1bbde, Q clear)
        // faulted node -- the vcvt mask had Q in it, so only
        // the 128-bit vector forms decoded.
        use crate::cpu::Step;
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), Step::Continue, "{insn:#010x}");
        };
        cpu.v[27] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        run(&mut cpu, &mut mem, 0x9EAE_0364); // fmov x4, v27.d[1]
        assert_eq!(cpu.rx(4), 0x1122_3344_5566_7788);
        cpu.wx(4, 0xAABB_CCDD_EEFF_0011, true);
        run(&mut cpu, &mut mem, 0x9EAF_009B); // fmov v27.d[1], x4
        assert_eq!(
            cpu.v[27],
            0xAABB_CCDD_EEFF_0011_99AA_BBCC_DDEE_FF00u128
        );
        let s = |v: f32| v.to_bits() as u128;
        cpu.v[30] = s(1.9) | (s(-1.9) << 32) | (u128::MAX << 64);
        run(&mut cpu, &mut mem, 0x0EA1_BBDE); // fcvtzs v30.2s, v30.2s
        assert_eq!(cpu.v[30], 1 | (0xFFFF_FFFFu128 << 32));
        // fcvtns v0.4s, v1.4s: ties to even
        cpu.v[1] = s(0.5) | (s(1.5) << 32) | (s(2.5) << 64) | (s(-0.5) << 96);
        run(&mut cpu, &mut mem, 0x4E21_A820);
        assert_eq!(cpu.v[0], 0 | (2u128 << 32) | (2u128 << 64));
        // fcvtas v0.2d, v1.2d: ties away from zero
        let d = |v: f64| v.to_bits() as u128;
        cpu.v[1] = d(0.5) | (d(-0.5) << 64);
        run(&mut cpu, &mut mem, 0x4E61_C820);
        assert_eq!(cpu.v[0], 1 | (u64::MAX as u128) << 64);
    }

    #[test]
    fn simd_smax_umax_smin_umin_vector() {
        // gzip died in the interpreter on UMAX V30.8H (0x6e7f67de)
        // while the DBT already translated it; pin all four
        // signed/unsigned max/min three-same forms (opc 12/13).
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let lanes = |vals: [i16; 8]| -> u128 {
            let mut out = 0u128;
            for (i, v) in vals.iter().enumerate() {
                out |= ((*v as u16) as u128) << (i * 16);
            }
            out
        };
        cpu.v[1] = lanes([-5, 10, -1, 0, 300, -300, 7, -7]);
        cpu.v[2] = lanes([3, -10, -2, 0, 200, -200, 7, 8]);
        // smax/umax/smin/umin v0.8h, v1.8h, v2.8h
        for (insn, want) in [
            (0x4E62_6420u32, lanes([3, 10, -1, 0, 300, -200, 7, 8])),
            (0x6E62_6420, lanes([-5, -10, -1, 0, 300, -200, 7, -7])),
            (0x4E62_6C20, lanes([-5, -10, -2, 0, 200, -300, 7, -7])),
            (0x6E62_6C20, lanes([3, 10, -2, 0, 200, -300, 7, 8])),
        ] {
            mem.write_u32(base, insn).unwrap();
            cpu.pc = base;
            assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue, "{insn:#010x}");
            assert_eq!(cpu.v[0], want, "{insn:#010x}");
        }
        // The exact gzip encoding: umax v30.8h, v31.8h, v31.8h.
        cpu.v[31] = lanes([1, -2, 3, -4, 5, -6, 7, -8]);
        mem.write_u32(base, 0x6E7F_67DE).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[30], cpu.v[31]);
    }

    #[test]
    fn fccmp_high_condition_not_scalar_add() {
        // FCCMP S4, S3, #1, HI = 0x1e238481. The three-same ADD
        // mask used to ignore bit 30, so cond=8 FCCMP decoded as
        // scalar ADD D and clobbered V1 instead of setting NZCV.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        cpu.v[4] = 2.0f32.to_bits() as u128;
        cpu.v[3] = 1.0f32.to_bits() as u128;
        cpu.v[1] = 0xDEAD;
        cpu.pstate.c = true; // HI holds (C=1, Z=0)
        cpu.pstate.z = false;
        mem.write_u32(base, 0x1E23_8481).unwrap();
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert!(!cpu.pstate.n && !cpu.pstate.z && cpu.pstate.c && !cpu.pstate.v);
        assert_eq!(cpu.v[1], 0xDEAD, "fccmp writes no register");
        // Scalar ADD D31, D31, D30 (0x5efe87ff) still decodes.
        cpu.v[31] = 40;
        cpu.v[30] = 2;
        mem.write_u32(base, 0x5EFE_87FF).unwrap();
        cpu.pc = base;
        assert_eq!(cpu.step(&mut mem), crate::cpu::Step::Continue);
        assert_eq!(cpu.v[31], 42);
    }

    #[test]
    fn epoll_pipe_level_and_edge_triggered() {
        use crate::vfs::{Vfs, EPOLLET, EPOLLIN, EPOLLONESHOT, EPOLLRDHUP};
        let mut vfs = Vfs::new(PathBuf::from("/tmp"));
        let (rd, wr) = vfs.pipe();
        let ep = vfs.epoll_create(0) as i32;
        assert!(ep >= 0);
        // ADD/MOD/DEL errors follow the kernel.
        assert_eq!(vfs.epoll_ctl(ep, 3, rd, EPOLLIN, 7), -2); // ENOENT
        assert_eq!(vfs.epoll_ctl(ep, 1, rd, EPOLLIN, 0xABCD), 0);
        assert_eq!(vfs.epoll_ctl(ep, 1, rd, EPOLLIN, 7), -17); // EEXIST
        assert_eq!(vfs.epoll_ctl(ep, 1, 999, EPOLLIN, 7), -9); // EBADF
        assert_eq!(vfs.epoll_ctl(rd, 1, wr, EPOLLIN, 7), -22); // EINVAL
        // Level-triggered: ready while data remains.
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        vfs.write(wr, b"hello");
        let ready = vfs.epoll_collect(ep, 4).unwrap();
        assert_eq!(ready, vec![(EPOLLIN, 0xABCD)]);
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap().len(), 1);
        assert_eq!(vfs.read(rd, 2).unwrap(), b"he");
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap().len(), 1);
        assert_eq!(vfs.read(rd, 8).unwrap(), b"llo");
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        // Edge-triggered via MOD: one report per arrival, and a
        // drain+refill between waits is a new edge.
        assert_eq!(vfs.epoll_ctl(ep, 3, rd, EPOLLIN | EPOLLET, 9), 0);
        vfs.write(wr, b"x");
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap(), vec![(EPOLLIN, 9)]);
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        assert_eq!(vfs.read(rd, 1).unwrap(), b"x");
        vfs.write(wr, b"y");
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap(), vec![(EPOLLIN, 9)]);
        // ONESHOT: disarms after one report until MOD re-arms.
        assert_eq!(vfs.epoll_ctl(ep, 3, rd, EPOLLIN | EPOLLONESHOT, 11), 0);
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap(), vec![(EPOLLIN, 11)]);
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        assert_eq!(vfs.epoll_ctl(ep, 3, rd, EPOLLIN | EPOLLONESHOT | EPOLLRDHUP, 11), 0);
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap().len(), 1);
        // DEL then close: no stale interest on the reused number.
        assert_eq!(vfs.epoll_ctl(ep, 2, rd, 0, 0), 0);
        assert_eq!(vfs.epoll_ctl(ep, 2, rd, 0, 0), -2);
        assert_eq!(vfs.epoll_ctl(ep, 1, rd, EPOLLIN | EPOLLRDHUP, 13), 0);
        vfs.close(wr);
        let ready = vfs.epoll_collect(ep, 4).unwrap();
        assert_eq!(ready.len(), 1);
        assert!(ready[0].0 & EPOLLRDHUP != 0);
        vfs.close(rd);
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
    }

    #[test]
    fn epoll_wait_timeout_and_eventfd_timerfd() {
        use crate::syscall::SigState;
        use crate::vfs::{Vfs, EPOLLIN};
        // poll_block deadline expiry is what epoll_pwait returns 0 on.
        let mut sigs = SigState::default();
        let key = 42u64;
        assert_eq!(
            sigs.poll_block(key, Some(std::time::Duration::from_millis(5))),
            crate::syscall::WOULD_BLOCK
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert_eq!(sigs.poll_block(key, Some(std::time::Duration::from_millis(5))), 0);

        let mut vfs = Vfs::new(PathBuf::from("/tmp"));
        // eventfd counter + semaphore modes.
        let efd = vfs.eventfd(0, 0) as i32;
        assert_eq!(vfs.read(efd, 8), Err(-11));
        assert_eq!(vfs.write(efd, &5u64.to_le_bytes()), 8);
        assert_eq!(vfs.write(efd, &3u64.to_le_bytes()), 8);
        assert_eq!(vfs.read(efd, 8).unwrap(), 8u64.to_le_bytes());
        assert_eq!(vfs.read(efd, 8), Err(-11));
        let sem = vfs.eventfd(2, 1) as i32;
        assert_eq!(vfs.read(sem, 8).unwrap(), 1u64.to_le_bytes());
        assert_eq!(vfs.read(sem, 8).unwrap(), 1u64.to_le_bytes());
        assert_eq!(vfs.read(sem, 8), Err(-11));
        // timerfd expiry through epoll.
        let tfd = vfs.timerfd_create(1, 0) as i32;
        assert!(tfd >= 0);
        let ep = vfs.epoll_create(0) as i32;
        assert_eq!(vfs.epoll_ctl(ep, 1, tfd, EPOLLIN, 77), 0);
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        vfs.timerfd_settime(tfd, 0, (0, 0), (0, 5_000_000)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap(), vec![(EPOLLIN, 77)]);
        assert_eq!(vfs.read(tfd, 8).unwrap(), 1u64.to_le_bytes());
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
    }

    #[test]
    fn socketpair_and_inotify_readiness() {
        use crate::vfs::{Vfs, EPOLLIN, EPOLLRDHUP};
        let dir = std::env::temp_dir().join(format!("aixodia-epoll-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut vfs = Vfs::new(dir.clone());
        let (a, b) = vfs.socketpair(0);
        let ep = vfs.epoll_create(0) as i32;
        assert_eq!(vfs.epoll_ctl(ep, 1, a, EPOLLIN | EPOLLRDHUP, 5), 0);
        assert!(vfs.epoll_collect(ep, 4).unwrap().is_empty());
        vfs.write(b, b"ping");
        assert_eq!(vfs.epoll_collect(ep, 4).unwrap(), vec![(EPOLLIN, 5)]);
        assert_eq!(vfs.read(a, 4).unwrap(), b"ping");
        vfs.close(b);
        let ready = vfs.epoll_collect(ep, 4).unwrap();
        assert_eq!(ready.len(), 1);
        assert!(ready[0].0 & EPOLLRDHUP != 0);
        // inotify modify event.
        std::fs::write(dir.join("watched.txt"), b"one").unwrap();
        let ifd = vfs.inotify_init(0) as i32;
        let wd = vfs.inotify_add_watch(ifd, "/watched.txt", 0x2);
        assert!(wd >= 1);
        assert_eq!(vfs.read(ifd, 4096), Err(-11));
        std::fs::write(dir.join("watched.txt"), b"two-two").unwrap();
        let ev = vfs.read(ifd, 4096).unwrap();
        assert!(ev.len() >= 16);
        assert_eq!(i32::from_le_bytes(ev[0..4].try_into().unwrap()), wd as i32);
        assert!(u32::from_le_bytes(ev[4..8].try_into().unwrap()) & 0x2 != 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pair_exclusives_and_casp_not_single_access() {
        // LDXP/STXP/CASP must not fall into the broad
        // acquire/release mask as single loads/stores.
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(4096, Prot::RWX);
        let mut cpu = crate::cpu::Cpu::new(base, base + 4096);
        let data = base + 2048;
        mem.write_u64(data, 0x1122_3344_5566_7788).unwrap();
        mem.write_u64(data + 8, 0x99AA_BBCC_DDEE_FF00).unwrap();
        cpu.wx(9, data, true);
        let mut pc = base;
        let mut run = |cpu: &mut crate::cpu::Cpu, mem: &mut GuestMemory, insn: u32| {
            mem.write_u32(pc, insn).unwrap();
            cpu.pc = pc;
            pc += 4;
            assert_eq!(cpu.step(mem), crate::cpu::Step::Continue);
        };
        // ldxp x0, x1, [x9]
        run(&mut cpu, &mut mem, 0xC87F_0000 | (1 << 10) | (9 << 5));
        assert_eq!(cpu.rx(0), 0x1122_3344_5566_7788);
        assert_eq!(cpu.rx(1), 0x99AA_BBCC_DDEE_FF00);
        // stxp w2, x0, x1, [x9] after bumping both halves
        cpu.wx(0, 0xAAAA, true);
        cpu.wx(1, 0xBBBB, true);
        cpu.wx(2, 7, true);
        run(&mut cpu, &mut mem, 0xC820_0000 | (2 << 16) | (1 << 10) | (9 << 5));
        assert_eq!(cpu.rx(2), 0);
        assert_eq!(mem.read_u64(data).unwrap(), 0xAAAA);
        assert_eq!(mem.read_u64(data + 8).unwrap(), 0xBBBB);
        // casp x0, x1, x2, x3, [x9]: match stores, returns old
        cpu.wx(0, 0xAAAA, true);
        cpu.wx(1, 0xBBBB, true);
        cpu.wx(2, 0x1111, true);
        cpu.wx(3, 0x2222, true);
        run(&mut cpu, &mut mem, 0x4820_7C00 | (9 << 5) | 2);
        assert_eq!(mem.read_u64(data).unwrap(), 0x1111);
        assert_eq!(mem.read_u64(data + 8).unwrap(), 0x2222);
        assert_eq!(cpu.rx(0), 0xAAAA);
        assert_eq!(cpu.rx(1), 0xBBBB);
        // casp mismatch: no store, old pair returned
        cpu.wx(0, 0xDEAD, true);
        cpu.wx(1, 0xBEEF, true);
        run(&mut cpu, &mut mem, 0x4820_7C00 | (9 << 5) | 2);
        assert_eq!(mem.read_u64(data).unwrap(), 0x1111);
        assert_eq!(cpu.rx(0), 0x1111);
        assert_eq!(cpu.rx(1), 0x2222);
    }
}
