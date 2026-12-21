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
}
