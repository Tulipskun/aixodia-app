//! DBT wired into Runtime: differential on/off, fallback-heavy
//! code, self-modifying code through the real store path, and
//! fork (fresh cache) / clone semantics.

use aixodia_runtime::cpu::Cpu;
use aixodia_runtime::memory::Prot;
use aixodia_runtime::runtime::{RunResult, Runtime};
use std::path::PathBuf;

const BASE: u64 = 0x40_0000;
const SVC0: u32 = 0xD400_0001;

fn movz(rd: u32, imm: u16) -> u32 {
    0xD280_0000 | (u32::from(imm) << 5) | rd
}
fn add_imm(rd: u32, rn: u32, imm: u16) -> u32 {
    0x9100_0000 | (u32::from(imm) << 10) | (rn << 5) | rd
}
fn subs_imm(rd: u32, rn: u32, imm: u16) -> u32 {
    0xF100_0000 | (u32::from(imm) << 10) | (rn << 5) | rd
}
fn add_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8B00_0000 | (rm << 16) | (rn << 5) | rd
}
fn b_ne(byte_off: i32) -> u32 {
    0x5400_0001 | ((((byte_off / 4) as u32) & 0x7FFFF) << 5)
}
fn bl(byte_off: i32) -> u32 {
    0x9400_0000 | (((byte_off / 4) as u32) & 0x03FF_FFFF)
}
const RET: u32 = 0xD65F_03C0;
/// exit_group(x0)
fn exit_tail() -> [u32; 2] {
    [movz(8, 94), SVC0]
}

fn runtime_with(words: &[u32], dbt: bool) -> Runtime {
    let mut rt = Runtime::new(PathBuf::from("/tmp"));
    rt.set_dbt_enabled(dbt);
    rt.proc.mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
    for (i, w) in words.iter().enumerate() {
        rt.proc.mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
    }
    rt.proc.cpu = Cpu::new(BASE, BASE + 0xF000);
    rt
}

#[test]
fn guest_loop_dbt_on_matches_off() {
    // x0 = sum 1..=1000, exit with x0 & 0xff... exit code is the
    // low byte the kernel reports; keep the full sum in x19 and
    // compare registers, exit with 42.
    let mut words = vec![
        movz(19, 0),
        movz(1, 1000),
        add_reg(19, 19, 1), // loop
        subs_imm(1, 1, 1),
        b_ne(-8),
        movz(0, 42),
    ];
    words.extend(exit_tail());
    let mut results = Vec::new();
    for dbt in [false, true] {
        let mut rt = runtime_with(&words, dbt);
        assert_eq!(rt.run(1_000_000), RunResult::Exited(42), "dbt={dbt}");
        assert_eq!(rt.proc.cpu.rx(19), 500_500, "dbt={dbt}");
        results.push((rt.proc.cpu.x, rt.proc.cpu.sp, rt.proc.cpu.pc));
        if dbt {
            let stats = rt.dbt_stats();
            assert!(stats.cache_hits > 900, "loop block cached: {stats:?}");
            assert_eq!(stats.fallbacks, 0);
        }
    }
    assert_eq!(results[0], results[1], "DBT on/off register state");
}

#[test]
fn fallback_heavy_simd_loop() {
    // Every iteration executes an untranslated SIMD instruction
    // (CNT V29.16B, V26.16B -- DUP translated in batch 2, CNT
    // still falls back) between translated ones: the runtime
    // must fall back for exactly that step and re-enter.
    let mut words = vec![
        movz(1, 200),
        movz(0, 0),
        0x4E20_5B5D, // loop: cnt v29.16b, v26.16b  (fallback)
        add_imm(0, 0, 1),
        subs_imm(1, 1, 1),
        b_ne(-12),
    ];
    words.extend(exit_tail());
    for dbt in [false, true] {
        let mut rt = runtime_with(&words, dbt);
        rt.proc.cpu.v[26] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00;
        assert_eq!(rt.run(1_000_000), RunResult::Exited(200), "dbt={dbt}");
        assert_eq!(
            rt.proc.cpu.v[29],
            u128::from_le_bytes([0, 8, 6, 6, 4, 6, 4, 4, 2, 6, 4, 4, 2, 4, 2, 2]),
            "dbt={dbt}"
        );
        if dbt {
            assert_eq!(rt.dbt_stats().fallbacks, 200);
        }
    }
}

#[test]
fn self_modifying_code_retranslates() {
    // Call target (movz x0,#1; ret), patch it to movz x0,#7 via a
    // translated store, call again, exit with x0. Without exec-page
    // write invalidation the second call runs the stale block and
    // exits 1.
    let target_off = 14 * 4; // index 14
    let mut words = vec![
        bl(target_off),                    // 0: x0 = 1
        add_reg(19, 0, 31),                // 1: x19 = x0
        movz(1, (BASE & 0xFFFF) as u16),   // 2
        0xF280_0000 | (1 << 21) | (((BASE >> 16) as u32 & 0xFFFF) << 5) | 1, // movk x1, BASE>>16, lsl16
        add_imm(1, 1, target_off as u16),  // 4: x1 = &target
        movz(2, 0),                        // 5: build movz x0,#7 = 0xD28000E0
        0xF280_0000 | (1 << 21) | (0xD280 << 5) | 2, // movk x2, #0xd280, lsl16
        add_imm(2, 2, 0xE0),               // 7
        0xB900_0022,                       // 8: str w2, [x1] (32-bit: keep the ret)
        bl(target_off - 9 * 4),            // 9: x0 = 7 if retranslated
        add_reg(0, 0, 19),                 // 10: x0 = 7 + 1 = 8
        0x1400_0000 | 2,                   // 11: b +8 -> exit tail at 13
        movz(0, 99),                       // 12: skipped
    ];
    words.extend(exit_tail()); // 13,14 -- wait, target must be 14
    // Fix layout: exit tail occupies 13,14; put target after it.
    let words = {
        let mut w = words;
        w.push(movz(0, 1)); // 15: target
        w.push(RET); // 16
        // Recompute call offsets to index 15.
        w[0] = bl(15 * 4);
        w[4] = add_imm(1, 1, 15 * 4);
        w[9] = bl((15 - 9) * 4);
        w
    };
    for dbt in [false, true] {
        let mut rt = runtime_with(&words, dbt);
        assert_eq!(rt.run(1_000_000), RunResult::Exited(8), "dbt={dbt}");
        if dbt {
            assert!(rt.dbt_stats().invalidations >= 1, "{:?}", rt.dbt_stats());
        }
    }
}

#[test]
fn fork_child_gets_fresh_cache_and_runs() {
    // Parent clones (plain fork), child sums a loop and exits 7,
    // parent wait4s and exits with the child's status >> 8.
    let mut words = vec![
        movz(0, 0),       // clone flags = 0 (fork)
        movz(1, 0),
        movz(2, 0),
        movz(3, 0),
        movz(4, 0),
        movz(8, 220),     // clone
        SVC0,             // 6
        0xB400_0000 | (9 << 5), // cbz x0, child (index 16)
        // parent: wait4(-1, &status, 0, 0); exit(status >> 8)
        0x9280_0000,      // movn x0, #0
        0x1000_0000 | (0x200 << 3) | 1, // adr x1, +0x1000-ish (immlo/immhi) -- replaced below
        movz(2, 0),
        movz(3, 0),
        movz(8, 260),     // wait4
        SVC0,             // 13
        0xF940_0020,      // ldr x0, [x1] -- x1 clobbered? no: wait4 returns pid in x0, x1 kept
        0xD340_1C00,      // lsr x0, x0, #8 -- replaced below if encoding differs
    ];
    // adr x1, pc+0x800: imm21 = 0x800, immlo=0, immhi=0x200
    words[9] = 0x1000_0000 | (0x200 << 5) | 1;
    // lsr x0, x0, #8 = ubfm x0, x0, #8, #63
    words[15] = 0xD348_FC00;
    words.extend(exit_tail()); // 16,17 -- child must start after; shift child to 18
    let mut words = words;
    words[7] = 0xB400_0000 | (11 << 5); // cbz x0, index 18
    words.extend([
        movz(1, 100),     // child: x0 = sum 1..=100 = 5050; exit 7
        movz(0, 0),
        add_reg(0, 0, 1),
        subs_imm(1, 1, 1),
        b_ne(-8),
        movz(0, 7),
    ]);
    words.extend(exit_tail());
    for dbt in [false, true] {
        let mut rt = runtime_with(&words, dbt);
        assert_eq!(rt.run(10_000_000), RunResult::Exited(7), "dbt={dbt}");
    }
}
