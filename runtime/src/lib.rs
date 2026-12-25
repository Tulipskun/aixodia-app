pub mod cpu;
pub mod cpu_ext;
pub mod elf;
#[cfg(target_os = "android")]
pub mod jni;
pub mod memory;
pub mod runtime;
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
            match dispatch(cpu, mem, vfs, sigs) {
                SysOutcome::Continue(r) => r,
                SysOutcome::Exit(_) => panic!("unexpected exit"),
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
            rt.proc.mem.map_fixed(base, 4096, Prot::RWX);
            // handler at +0x100: add x0, x0, #100; ret
            rt.proc.mem.write_u32(base + 0x100, 0x9101_9000).unwrap();
            rt.proc.mem.write_u32(base + 0x104, 0xD65F_03C0).unwrap();
            // infinite loop at +0x200: b .
            rt.proc.mem.write_u32(base + 0x200, 0x1400_0000).unwrap();
            rt.proc.cpu = crate::cpu::Cpu::new(base + 0x200, base + 0x800);
        };
        // With a handler: ^C delivers signum in x0, handler runs and returns.
        let mut rt = Runtime::new(PathBuf::from("/tmp"));
        setup_mem(&mut rt);
        rt.proc.sigs.handlers.insert(
            2,
            SigAction {
                handler: base + 0x100,
                ..Default::default()
            },
        );
        rt.proc.vfs.write_stdin(b"\x03");
        assert_eq!(rt.run(10), RunResult::StepLimit);
        assert_eq!(rt.proc.cpu.rx(0), 102);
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
        };
        // statx(AT_FDCWD, "/sub", 0, 0, buf)
        cpu.wx(8, 291, true);
        cpu.wx(0, (-100i64) as u64, true);
        cpu.wx(1, base, true);
        cpu.wx(4, base + 256, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
        }
        let st = mem.read_bytes(base + 256, 64).unwrap();
        let mode = u16::from_le_bytes(st[28..30].try_into().unwrap());
        assert_eq!(mode, 0o040755, "stx_mode must mark a directory");
        // faccessat2 is 439 on aarch64, not 291.
        cpu.wx(8, 439, true);
        cpu.wx(1, base, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
        }
        let _ = std::fs::remove_dir_all(vfs.root());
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
        };
        // Mapped page -> 0 with vec set.
        cpu.wx(8, 232, true);
        cpu.wx(0, base, true);
        cpu.wx(1, 4096, true);
        cpu.wx(2, base + 0x1000, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs) {
            SysOutcome::Continue(r) => assert_eq!(r, 0),
            SysOutcome::Exit(_) => panic!("exit"),
        }
        assert_eq!(mem.read_u8(base + 0x1000).unwrap(), 1);
        // Unmapped page -> ENOMEM (-12), so grep's address scan terminates.
        cpu.wx(0, 0x1234_0000_0000, true);
        match dispatch(&cpu, &mut mem, &mut vfs, &mut sigs) {
            SysOutcome::Continue(r) => assert_eq!(r, -12),
            SysOutcome::Exit(_) => panic!("exit"),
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
}
