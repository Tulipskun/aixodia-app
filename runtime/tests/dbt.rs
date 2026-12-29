//! Tier-1 DBT tests against the integrated `dbt` module.

use aixodia_runtime::dbt::{Dbt, Exit, FlatMem, GuestMem, State};

const BASE: u64 = 0x40_0000;
const SVC0: u32 = 0xD400_0001;

fn movz(rd: u32, imm: u16) -> u32 {
    0xD280_0000 | (u32::from(imm) << 5) | rd
}
fn movk(rd: u32, imm: u16, shift: u32) -> u32 {
    0xF280_0000 | ((shift / 16) << 21) | (u32::from(imm) << 5) | rd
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
    let imm19 = ((byte_off / 4) as u32) & 0x7FFFF;
    0x5400_0001 | (imm19 << 5)
}
fn bl(byte_off: i32) -> u32 {
    0x9400_0000 | (((byte_off / 4) as u32) & 0x03FF_FFFF)
}
const RET: u32 = 0xD65F_03C0;
fn str_x(rt: u32, rn: u32, off: u32) -> u32 {
    0xF900_0000 | ((off / 8) << 10) | (rn << 5) | rt
}
fn ldr_x(rt: u32, rn: u32, off: u32) -> u32 {
    0xF940_0000 | ((off / 8) << 10) | (rn << 5) | rt
}


/// NaN payloads are not bit-stable between the interpreter and
/// DBT code paths (compiler may pick f32 vs f64 instruction
/// sequences; A64 payload propagation is FPCR-dependent anyway).
/// Canonicalise NaN lanes before comparing v register files.
fn canon_vregs(v: &[u128; 32]) -> [u128; 32] {
    let mut out = *v;
    for r in out.iter_mut() {
        let lo32 = *r as u32;
        if lo32 & 0x7F80_0000 == 0x7F80_0000 && lo32 & 0x007F_FFFF != 0 {
            *r = (*r & !0xFFFF_FFFFu128) | 0x7FC0_0000;
        }
        let lo64 = *r as u64;
        if lo64 & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000
            && lo64 & 0x000F_FFFF_FFFF_FFFF != 0
        {
            *r = (*r & !0xFFFF_FFFF_FFFF_FFFFu128) | 0x7FF8_0000_0000_0000;
        }
    }
    out
}

fn run(words: &[u32]) -> (State, FlatMem, Dbt, Exit) {
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, words);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    let exit = dbt.run(&mut st, &mut mem, 10_000_000);
    (st, mem, dbt, exit)
}

#[test]
fn arithmetic_loop_sums_and_reuses_cached_block() {
    // x0 = 100 + 99 + ... + 1 = 5050
    let words = [
        movz(0, 0),
        movz(1, 100),
        add_reg(0, 0, 1),    // loop:
        subs_imm(1, 1, 1),
        b_ne(-8),
        SVC0,
    ];
    let (st, _mem, dbt, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 5050);
    assert_eq!(st.x[1], 0);
    assert!(st.z, "subs to zero must set Z");
    // The loop block must be served from cache, not retranslated.
    assert!(dbt.stats.cache_hits >= 98, "stats: {:?}", dbt.stats);
    assert_eq!(dbt.stats.fallbacks, 0);
}

#[test]
fn memory_copy_loop_and_pair_and_sign_loads() {
    let src = BASE + 0x1000;
    let dst = BASE + 0x2000;
    let words = vec![
        movz(9, 0),
        movk(9, (BASE >> 16) as u16, 16),
        movz(1, 0x1000),
        movk(1, (BASE >> 16) as u16, 16),
        movz(2, 0x2000),
        movk(2, (BASE >> 16) as u16, 16),
        movz(3, 8),
        ldr_x(4, 1, 0), // loop:
        str_x(4, 2, 0),
        add_imm(1, 1, 8),
        add_imm(2, 2, 8),
        subs_imm(3, 3, 1),
        b_ne(-20),
        movz(10, 0x2000),
        movk(10, (BASE >> 16) as u16, 16),
        // LDP x5,x6,[x10] then STP x5,x6,[x11] where x11 = dst+0x800
        0xA940_0000 | (6 << 10) | (10 << 5) | 5,
        add_imm(11, 10, 0x800),
        0xA900_0000 | (6 << 10) | (11 << 5) | 5,
        // LDRSB x7,[x10] of the copied 0x80 byte must sign-extend.
        0x3980_0000 | (10 << 5) | 7,
        SVC0,
    ];
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &words);
    for i in 0..8u64 {
        mem.load(src + i * 8, &(0xA000 + i).to_le_bytes());
    }
    mem.load(src, &[0x80]);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    let exit = dbt.run(&mut st, &mut mem, 1_000_000);
    assert_eq!(exit, Exit::Syscall(0));
    for i in 0..8u64 {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&mem.data[(dst - BASE + i * 8) as usize..][..8]);
        let want = if i == 0 {
            0xA000 & !0xFF | 0x80
        } else {
            0xA000 + i
        };
        assert_eq!(u64::from_le_bytes(buf), want, "word {i}");
    }
    assert_eq!(st.x[5], 0xA080);
    assert_eq!(st.x[6], 0xA001);
    assert_eq!(st.x[7], 0xFFFF_FFFF_FFFF_FF80, "ldrsb sign extension");
}

#[test]
fn call_return_cbz_tbz_csel() {
    let words = [
        movz(0, 21),
        bl(16), // call func at BASE+20 (index 5)
        // after return: x0 = 42; cbz x1(not taken), tbz, csel
        movz(1, 1),
        0xB400_0000 | (2 << 5) | 1, // cbz x1, +8 (not taken)
        SVC0,
        // func:
        add_reg(0, 0, 0),
        RET,
    ];
    let (st, _m, _d, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 42);
    assert_eq!(st.x[30], BASE + 8, "bl link register");

    // csel x0, x1, x2, eq with Z set by subs; tbz skipping a movz.
    let words = [
        movz(1, 111),
        movz(2, 222),
        subs_imm(31, 1, 111),        // cmp x1,#111 -> Z=1
        0x9A82_0000 | (1 << 5) | 0,  // csel x0,x1,x2,eq
        0x3600_0000 | (0 << 19) | (2 << 5) | 1, // tbz x1,#0,+8 (bit set: no branch)
        movz(3, 7),
        SVC0,
    ];
    let (st, _m, _d, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 111);
    assert_eq!(st.x[3], 7);
}

#[test]
fn logic_immediate_madd_div_shifts() {
    let words = [
        movz(1, 0x1234),
        0x9240_1C20, // and x0, x1, #0xff
        movz(2, 6),
        movz(3, 7),
        0x9B03_7C44, // madd x4, x2, x3, xzr  (= mul x4,x2,x3)
        0x9AC3_0845, // udiv x5, x2, x3 -> 0
        0x9AC2_0C66, // sdiv x6, x3, x2 -> 1
        movz(7, 1),
        movz(8, 40),
        0x9AC8_20E7, // lslv x7, x7, x8
        SVC0,
    ];
    let (st, _m, _d, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 0x34);
    assert_eq!(st.x[4], 42);
    assert_eq!(st.x[5], 0);
    assert_eq!(st.x[6], 1);
    assert_eq!(st.x[7], 1u64 << 40);
}

#[test]
fn fallback_and_budget_and_fault_exits() {
    // Untranslated encoding exits for one interpreter step.
    let (st, _m, dbt, exit) = run(&[movz(0, 5), 0x0000_0000, SVC0]);
    assert_eq!(
        exit,
        Exit::Fallback {
            pc: BASE + 4,
            insn: 0
        }
    );
    assert_eq!(st.pc, BASE + 4);
    assert_eq!(dbt.stats.fallbacks, 1);

    // Budget exhaustion is resumable mid-block.
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &[movz(0, 1), add_imm(0, 0, 1), add_imm(0, 0, 1), SVC0]);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    assert_eq!(dbt.run(&mut st, &mut mem, 2), Exit::Budget);
    assert_eq!(st.x[0], 2);
    assert_eq!(dbt.run(&mut st, &mut mem, 100), Exit::Syscall(0));
    assert_eq!(st.x[0], 3);

    // UMULL must translate as a long multiply, not as MADD:
    // the loose mask once made ld.so compute a 91 TB mmap from
    // the un-truncated 64-bit product. w1=0xFFFFFFFF, w8=2 ->
    // x1 = 0x1_FFFFFFFE (zero-extended inputs), not 64-bit -2.
    let (st, _m, _d, exit) = run(&[
        movz(1, 0xFFFF),
        movk(1, 0xFFFF, 16),
        movz(8, 2),
        0x9BA8_7C21, // umull x1, w1, w8
        SVC0,
    ]);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[1], 0x1_FFFF_FFFE);

    // Load from unmapped address faults with pc at the load.
    let words = [movz(1, 0), ldr_x(0, 1, 0), SVC0];
    let (st, _m, _d, exit) = run(&words);
    assert_eq!(exit, Exit::Fault(0));
    assert_eq!(st.pc, BASE + 4);
}

#[test]
fn smc_invalidation_and_validation() {
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &[movz(0, 1), SVC0]);
    let mut dbt = Dbt::new();

    let mut st = State::new(BASE, BASE + 0xF000);
    assert_eq!(dbt.run(&mut st, &mut mem, 100), Exit::Syscall(0));
    assert_eq!(st.x[0], 1);

    // Guest rewrites its own code. Without invalidation the stale
    // block still runs (documented contract: runtime must call
    // invalidate_range on writes to executable pages).
    mem.load_words(BASE, &[movz(0, 2), SVC0]);
    let mut st = State::new(BASE, BASE + 0xF000);
    dbt.run(&mut st, &mut mem, 100);
    assert_eq!(st.x[0], 1, "stale block until invalidated");

    dbt.invalidate_range(BASE, 8);
    let mut st = State::new(BASE, BASE + 0xF000);
    dbt.run(&mut st, &mut mem, 100);
    assert_eq!(st.x[0], 2, "retranslated after invalidation");

    // validate_on_entry catches SMC without write tracking.
    dbt.validate_on_entry = true;
    mem.load_words(BASE, &[movz(0, 3), SVC0]);
    let mut st = State::new(BASE, BASE + 0xF000);
    dbt.run(&mut st, &mut mem, 100);
    assert_eq!(st.x[0], 3);
}

/// Adapter prototype: DBT over the real `GuestMemory`. This is the
/// shape integration will use (plus protection checks GuestMemory
/// does not yet enforce on scalar accesses).
struct RealMem<'a>(&'a mut aixodia_runtime::memory::GuestMemory);

impl GuestMem for RealMem<'_> {
    fn read(&mut self, addr: u64, size: u8) -> Result<u64, Exit> {
        let r = match size {
            1 => self.0.read_u8(addr).map(u64::from),
            2 => self.0.read_u16(addr).map(u64::from),
            4 => self.0.read_u32(addr).map(u64::from),
            _ => self.0.read_u64(addr),
        };
        r.map_err(|_| Exit::Fault(addr))
    }
    fn write(&mut self, addr: u64, size: u8, val: u64) -> Result<(), Exit> {
        let r = match size {
            1 => self.0.write_u8(addr, val as u8),
            2 => self.0.write_u16(addr, val as u16),
            4 => self.0.write_u32(addr, val as u32),
            _ => self.0.write_u64(addr, val),
        };
        r.map_err(|_| Exit::Fault(addr))
    }
}

#[test]
fn differential_against_interpreter() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};

    // Mixed program: loop with madd, logic imm, memory, csel.
    let words = [
        movz(0, 0),          // acc
        movz(1, 50),         // i
        movz(2, 3),
        // loop:
        0x9B02_7C20,         // madd x0, x1, x2, xzr -> x0 = i*3 (overwrites acc each iter)
        add_reg(0, 0, 1),    // x0 += i
        0x9240_1C00,         // and x0, x0, #0xff
        subs_imm(1, 1, 1),
        b_ne(-16),
        SVC0,
    ];

    // Interpreter reference.
    let mut mem = GuestMemory::new();
    mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
    for (i, w) in words.iter().enumerate() {
        mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
    }
    let mut cpu = Cpu::new(BASE, BASE + 0xF000);
    loop {
        match cpu.step(&mut mem) {
            Step::Continue => {}
            Step::Syscall(_) => break,
            other => panic!("interpreter exit: {other:?}"),
        }
    }

    // DBT over the same GuestMemory model.
    let mut mem2 = GuestMemory::new();
    mem2.map_fixed(BASE, 0x1_0000, Prot::RWX);
    for (i, w) in words.iter().enumerate() {
        mem2.write_u32(BASE + (i as u64) * 4, *w).unwrap();
    }
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    let exit = dbt.run(&mut st, &mut RealMem(&mut mem2), 1_000_000);
    assert_eq!(exit, Exit::Syscall(0));

    assert_eq!(st.x, cpu.x, "register file must match interpreter");
    assert_eq!(st.sp, cpu.sp);
    assert_eq!(st.pc, cpu.pc);
    assert_eq!(
        (st.n, st.z, st.c, st.v),
        (cpu.pstate.n, cpu.pstate.z, cpu.pstate.c, cpu.pstate.v),
        "NZCV must match interpreter"
    );
}

/// Micro-benchmark: translated vs interpreted steps/sec on a tight
/// arithmetic loop. Ignored by default (timing); run with
/// `cargo test --release --test dbt bench -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_translated_vs_interpreted() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};
    use std::time::Instant;

    let iters: u32 = std::env::var("DBT_BENCH_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000_000);
    // x0 += x1; x1 -= 1; b.ne  (3 insns/iter)
    let words = [
        movz(0, 0),
        movz(1, (iters & 0xFFFF) as u16),
        movk(1, (iters >> 16) as u16, 16),
        add_reg(0, 0, 1),
        subs_imm(1, 1, 1),
        b_ne(-8),
        SVC0,
    ];
    let guest_insns = u64::from(iters) * 3;

    // Interpreter.
    let mut mem = GuestMemory::new();
    mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
    for (i, w) in words.iter().enumerate() {
        mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
    }
    let mut cpu = Cpu::new(BASE, BASE + 0xF000);
    let t = Instant::now();
    loop {
        match cpu.step(&mut mem) {
            Step::Continue => {}
            Step::Syscall(_) => break,
            other => panic!("{other:?}"),
        }
    }
    let interp = t.elapsed();

    // DBT, cold cache (translation cost included; it is one block).
    let mut fmem = FlatMem::new(BASE, 0x1_0000);
    fmem.load_words(BASE, &words);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    let t = Instant::now();
    let exit = dbt.run(&mut st, &mut fmem, usize::MAX / 2);
    let trans = t.elapsed();
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], cpu.x[0]);

    let rate = |d: std::time::Duration| guest_insns as f64 / d.as_secs_f64() / 1e6;
    println!(
        "loop {iters} iters ({guest_insns} guest insns): \
         interpreter {:.1}M insns/s ({interp:?}), \
         dbt {:.1}M insns/s ({trans:?}), speedup {:.2}x, stats {:?}",
        rate(interp),
        rate(trans),
        interp.as_secs_f64() / trans.as_secs_f64(),
        dbt.stats
    );
}

/// Memory-loop variant: 6 guest insns per 8-byte word copied.
/// Same invocation as the ALU bench.
#[test]
#[ignore]
fn bench_memory_loop() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};
    use std::time::Instant;

    let words_count: u32 = 200_000;
    let src = BASE + 0x1_0000;
    let dst = BASE + 0x20_0000;
    let prog = [
        movz(1, (src & 0xFFFF) as u16),
        movk(1, (src >> 16) as u16, 16),
        movz(2, (dst & 0xFFFF) as u16),
        movk(2, (dst >> 16) as u16, 16),
        movz(3, (words_count & 0xFFFF) as u16),
        movk(3, (words_count >> 16) as u16, 16),
        ldr_x(4, 1, 0),
        str_x(4, 2, 0),
        add_imm(1, 1, 8),
        add_imm(2, 2, 8),
        subs_imm(3, 3, 1),
        b_ne(-20),
        SVC0,
    ];
    let guest_insns = u64::from(words_count) * 6;

    let mut mem = GuestMemory::new();
    mem.map_fixed(BASE, 0x40_0000, Prot::RWX);
    for (i, w) in prog.iter().enumerate() {
        mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
    }
    let mut cpu = Cpu::new(BASE, BASE + 0xF000);
    let t = Instant::now();
    loop {
        match cpu.step(&mut mem) {
            Step::Continue => {}
            Step::Syscall(_) => break,
            other => panic!("{other:?}"),
        }
    }
    let interp = t.elapsed();

    let mut fmem = FlatMem::new(BASE, 0x40_0000);
    fmem.load_words(BASE, &prog);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    let t = Instant::now();
    let exit = dbt.run(&mut st, &mut fmem, usize::MAX / 2);
    let trans = t.elapsed();
    assert_eq!(exit, Exit::Syscall(0));

    let rate = |d: std::time::Duration| guest_insns as f64 / d.as_secs_f64() / 1e6;
    println!(
        "memcpy loop {words_count} words ({guest_insns} guest insns): \
         interpreter {:.1}M insns/s ({interp:?}), \
         dbt {:.1}M insns/s ({trans:?}), speedup {:.2}x",
        rate(interp),
        rate(trans),
        interp.as_secs_f64() / trans.as_secs_f64()
    );
}

/// Differential fuzz: random valid encodings from every translated
/// class, one instruction + svc, DBT vs interpreter register/flag/
/// memory state. Ignored by default; run on the test machine:
/// cargo test --release --test dbt fuzz -- --ignored --nocapture
#[test]
#[ignore]
fn fuzz_differential() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};
    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let cases: u32 = std::env::var("DBT_FUZZ_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000);
    for case in 0..cases {
        let r64 = rnd();
        let r = r64 as u32;
        let rd = r & 31;
        let rn = (r >> 5) & 31;
        let rm = (r >> 10) & 31;
        let sf = ((r >> 15) & 1) << 31;
        let insn: u32 = match case % 35 {
            0 => sf | (((r >> 16) & 3) << 29) | 0x1100_0000 | (((r >> 18) & 0xFFF) << 10) | (rn << 5) | rd, // add/sub imm
            1 => sf | (((r >> 16) & 3) << 29) | 0x0B00_0000 | (((r >> 18) & 3) << 22) | (rm << 16) | (((r >> 20) & 63) << 10) | (rn << 5) | rd, // add/sub reg
            2 => sf | (((r >> 16) & 3) << 29) | 0x0A00_0000 | (((r >> 18) & 3) << 22) | (((r >> 20) & 1) << 21) | (rm << 16) | (((r >> 21) & 63) << 10) | (rn << 5) | rd, // logic reg
            3 => sf | (((r >> 16) & 3) << 29) | 0x1200_0000 | (((r >> 18) & 1) << 22) | (((r >> 19) & 63) << 16) | (((r >> 25) & 63) << 10) | (rn << 5) | rd, // logic imm
            4 => sf | ([0u32, 2, 3][((r >> 16) % 3) as usize] << 29) | 0x1280_0000 | (((r >> 18) & 3) << 21) | (((r >> 20) & 0xFFFF) << 5) | rd, // mov wide
            5 => sf | 0x1B00_0000 | (rm << 16) | (((r >> 16) & 1) << 15) | (((r >> 17) & 31) << 10) | (rn << 5) | rd, // madd/msub
            6 => sf | 0x1AC0_0000 | (rm << 16) | ([2u32, 3, 8, 9, 10, 11][((r >> 16) % 6) as usize] << 10) | (rn << 5) | rd, // div/shift var
            7 => sf | (((r >> 16) & 1) << 30) | 0x1A80_0000 | (rm << 16) | (((r >> 17) & 15) << 12) | (((r >> 21) & 1) << 10) | (rn << 5) | rd, // csel
            8 => (((r >> 16) & 3) << 30) | 0x3900_0000 | (((r >> 18) & 3) << 22) | (((r >> 20) & 0x3F) << 10) | (rn << 5) | rd, // ldr/str uimm
            9 => [0xA900_0000u32, 0xA940_0000, 0xA980_0000, 0xA9C0_0000, 0xA880_0000, 0xA8C0_0000][((r >> 16) % 6) as usize]
                | (((r >> 19) & 0x7F) << 15) | (rm << 10) | (rn << 5) | rd, // pair
            10 => sf | 0x1000_0000 | (((r >> 16) & 3) << 29) | (((r >> 18) & 0x7FFFF) << 5) | rd, // adr/adrp
            11 => sf | 0x3400_0000 | (((r >> 16) & 1) << 24) | (2 << 5) | rd, // cbz/cbnz +8
            12 => 0x5400_0000 | (2 << 5) | ((r >> 16) & 15), // b.cond +8
            13 => sf | 0x3600_0000 | (((r >> 16) & 1) << 24) | (((r >> 17) & 31) << 19) | (2 << 5) | rd, // tbz/tbnz +8 (bit<32)
            14 => (((r >> 16) & 3) << 30) | 0x3800_0000 | (((r >> 18) & 3) << 22)
                | (((r >> 20) & 0x1FF) << 12) | ([0u32, 1, 3][((r >> 29) % 3) as usize] << 10)
                | (rn << 5) | rd, // ldur/stur + pre/post imm9
            15 => (((r >> 16) & 3) << 30) | 0x3820_0800 | (((r >> 18) & 3) << 22)
                | (rm << 16) | ([2u32, 3, 6][((r >> 20) % 3) as usize] << 13)
                | (((r >> 22) & 1) << 12) | (rn << 5) | rd, // ldr/str register offset
            // ---- SIMD/FP batch 2 classes ----
            16 => (((r >> 16) & 3) << 30) | 0x3D00_0000 | (((r >> 18) & 3) << 22)
                | (((r >> 20) & 0x3F) << 10) | (rn << 5) | rd, // simd ldr/str uimm
            17 => (((r >> 16) & 3) << 30) | 0x3C00_0000 | (((r >> 18) & 3) << 22)
                | ((((r >> 20) & 0x7F) as i32 - 64) as u32 & 0x1FF) << 12
                | ([0u32, 1, 3][((r >> 27) % 3) as usize] << 10)
                | (rn << 5) | rd, // simd ldur/stur + pre/post
            18 => (((r >> 16) & 3) << 30) | 0x3C20_0800 | (((r >> 18) & 3) << 22)
                | (rm << 16) | ([2u32, 3, 6][((r >> 20) % 3) as usize] << 13)
                | (((r >> 22) & 1) << 12) | (rn << 5) | rd, // simd ldr/str reg offset
            19 => {
                let opc = (r >> 16) % 3; // 0=S 1=D 2=Q
                let base = if opc == 2 { 0xAC00_0000 } else { opc << 30 | 0x2C00_0000 };
                base | ([1u32, 2, 3][((r >> 18) % 3) as usize] << 23)
                    | (((r >> 20) & 1) << 22)
                    | ((((r >> 21) & 0x1F) as i32 - 16) as u32 & 0x7F) << 15
                    | (rm << 10) | (rn << 5) | rd
            } // simd ldp/stp
            20 => {
                // LD1/ST1 single, multi-structure, or LDnR; post-index
                // immediate form (rm field = 31) half the time.
                let q = ((r >> 16) & 1) << 30;
                let load = ((r >> 17) & 1) << 22;
                match (r >> 18) % 3 {
                    0 => q | 0x0C40_7000 | load | (rn << 5) | rd,
                    1 => q | 0x0C00_0000 | (((r >> 19) & 1) << 23) | load
                        | (31 << 16)
                        | ([0xA000u32, 0x6000, 0x2000, 0x8000, 0x4000, 0x0000][((r >> 20) % 6) as usize])
                        | (((r >> 23) & 3) << 10) | (rn << 5) | rd,
                    _ => q | 0x0D00_C000 | (((r >> 19) & 1) << 23) | (1 << 22)
                        | (((r >> 20) & 1) << 21) | (31 << 16)
                        | (((r >> 21) & 3) << 10) | (rn << 5) | rd,
                }
            }
            21 => {
                let dbl = ((r >> 16) & 1) << 22;
                match (r >> 17) % 6 {
                    0 => 0x1E20_0000 | dbl | ([0x2800u32, 0x3800, 0x0800, 0x1800, 0x4800, 0x5800][((r >> 18) % 6) as usize]) | (rm << 16) | (rn << 5) | rd, // fp binop
                    1 => 0x1E20_2000 | dbl | (rm << 16) | (rn << 5) | (((r >> 18) & 1) << 3), // fcmp
                    2 => 0x1E20_0C00 | dbl | (rm << 16) | (((r >> 18) & 15) << 12) | (rn << 5) | rd, // fcsel
                    3 => [0x1E20_C000u32, 0x1E21_4000, 0x1E21_C000][((r >> 18) % 3) as usize] | dbl | (rn << 5) | rd, // fabs/fneg/fsqrt
                    4 => [0x1E22_C000u32, 0x1E22_4000][((r >> 18) & 1) as usize] | (rn << 5) | rd, // fcvt
                    _ => 0x1E20_1000 | dbl | (((r >> 18) & 0xFF) << 13) | rd, // fmov imm
                }
            }
            22 => {
                let dbl = ((r >> 16) & 1) << 22;
                let sf = ((r >> 17) & 1) << 31;
                match (r >> 18) % 5 {
                    0 => 0x1F00_0000 | dbl | (((r >> 19) & 1) << 21) | (rm << 16) | (((r >> 20) & 1) << 15) | (((r >> 21) & 31) << 10) | (rn << 5) | rd, // fmadd family
                    1 => [0x1E24_4000u32, 0x1E24_C000, 0x1E25_4000, 0x1E25_C000, 0x1E26_4000][((r >> 19) % 5) as usize] | dbl | (rn << 5) | rd, // frint
                    2 => sf | [0x1E22_0000u32, 0x1E23_0000][((r >> 19) & 1) as usize] | dbl | (rn << 5) | rd, // scvtf/ucvtf
                    3 => sf | [0x1E20_0000u32, 0x1E21_0000, 0x1E24_0000, 0x1E25_0000, 0x1E28_0000, 0x1E29_0000, 0x1E30_0000, 0x1E31_0000, 0x1E38_0000, 0x1E39_0000][((r >> 19) % 10) as usize] | dbl | (rn << 5) | rd, // fcvtz*
                    _ => [0x9E67_0000u32, 0x9E66_0000, 0x1E27_0000, 0x1E26_0000, 0x1E60_4000, 0x1E20_4000][((r >> 19) % 6) as usize] | (rn << 5) | rd, // fmov gen/reg
                }
            }
            23 => {
                let q = ((r >> 16) & 1) << 30;
                let size = ((r >> 17) & 3) << 22;
                let base = [
                    0x0E20_8400u32, 0x2E20_8400, 0x0E20_9C00, 0x0E20_9400, 0x2E20_9400,
                    0x0E20_6400, 0x2E20_6400, 0x0E20_6C00, 0x2E20_6C00,
                    0x2E20_8C00, 0x0E20_3400, 0x0E20_3C00, 0x2E20_3400, 0x2E20_3C00, 0x0E20_8C00,
                ][((r >> 19) % 15) as usize];
                // Min/max and mul have no scalar form in either
                // implementation; add/sub/cmp scalar D is class 24.
                q | base | size | (rm << 16) | (rn << 5) | rd
            }
            24 => {
                let q = ((r >> 16) & 1) << 30;
                let size = ((r >> 17) & 3) << 22;
                match (r >> 19) % 3 {
                    0 => q | [0x0E20_8800u32, 0x0E20_9800, 0x2E20_8800, 0x2E20_9800, 0x0E20_A800][((r >> 20) % 5) as usize] | size | (rn << 5) | rd, // cmp zero
                    1 => 0x5E20_8400 | (((r >> 20) & 1) << 29) | (3 << 22) | (rm << 16) | (rn << 5) | rd, // scalar add/sub d
                    _ => q | 0x0E20_1C00 | (((r >> 20) & 1) << 29) | (((r >> 21) & 3) << 22) | (rm << 16) | (rn << 5) | rd, // bitwise
                }
            }
            25 => {
                // Shift by immediate with a valid immh:immb.
                let esize = [8u32, 16, 32, 64][((r >> 16) % 4) as usize];
                let opcode = [0u32, 2, 4, 6, 8, 10][((r >> 18) % 6) as usize];
                let shift = 1 + ((r >> 21) % (esize - 1));
                let imm7 = if opcode == 10 { esize + shift } else { 2 * esize - shift };
                (((r >> 24) & 1) << 30) | (((r >> 25) & 1) << 29) | (((r >> 26) & 1) << 28)
                    | 0x0F00_0400 | (imm7 << 16) | (opcode << 11) | (rn << 5) | rd
            }
            26 => {
                let q = ((r >> 16) & 1) << 30;
                let imm5 = [1u32, 3, 5, 9, 17, 2, 6, 10, 18, 4, 12, 20, 8, 24, 16][((r >> 17) % 15) as usize];
                match (r >> 21) % 5 {
                    0 => 0x0E00_3C00 | (((r >> 22) & 1) << 29) | (imm5 << 16) | (rn << 5) | rd, // umov/smov
                    1 => 0x0E00_1C00 | (imm5 << 16) | (rn << 5) | rd, // ins gen (imm5 bit3-only patterns fall back in both)
                    2 => 0x2E00_0400 | (imm5 << 16) | (((r >> 22) & 15) << 11) | (rn << 5) | rd, // ins elem
                    3 => q | 0x0E00_0C00 | (imm5 << 16) | (rn << 5) | rd, // dup gen
                    _ => q | 0x0E00_0400 | (imm5 << 16) | (rn << 5) | rd, // dup elem
                }
            }
            27 => {
                let q = ((r >> 16) & 1) << 30;
                match (r >> 17) % 2 {
                    0 => q | 0x0F00_0400 | (((r >> 18) & 1) << 29) | (((r >> 19) & 7) << 16)
                        | (((r >> 22) % 15) << 12) | (((r >> 26) & 31) << 5) | rd, // movi/mvn/orr/bic imm
                    // fccmp cond<8 only: cond>=8 is misdecoded by the
                    // interpreter as scalar ADD D (its three-same mask
                    // overlaps); DBT decodes it correctly, covered by
                    // a unit test instead of differential fuzz.
                    _ => 0x1E20_0400 | (((r >> 18) & 1) << 22) | (rm << 16)
                        | (((r >> 19) & 7) << 12) | (rn << 5) | ((r >> 23) & 15), // fccmp
                }
            }
            28 => sf | 0x1380_0000 | (rm << 16) | (((r >> 18) & 63) << 10) | (rn << 5) | rd, // extr
            29 => sf | 0x5AC0_0000 | (((r >> 16) % 6) << 10) | (rn << 5) | rd, // rbit/rev/clz/cls
            30 => {
                let opc = (r >> 16) % 2; // 0=32-bit pair, 1=ldpsw
                (opc << 30) | 0x2800_0000
                    | ([1u32, 2, 3][((r >> 17) % 3) as usize] << 23)
                    | (((r >> 19) & 1) << 22)
                    | ((((r >> 20) & 0x1F) as i32 - 16) as u32 & 0x7F) << 15
                    | (rm << 10) | (rn << 5) | rd
            }
            31 => {
                let width = if sf != 0 { 64 } else { 32 };
                sf | (((r >> 16) % 3) << 29) | 0x1300_0000
                    | ((((r >> 18) % width) & 63) << 16)
                    | ((((r >> 24) % width) & 63) << 10)
                    | (rn << 5) | rd // sbfm/bfm/ubfm
            }
            32 => 0x9B00_0000 | ([1u32, 2, 5, 6][((r >> 16) % 4) as usize] << 21)
                | (rm << 16) | (((r >> 18) & 1) << 15) | (((r >> 19) & 31) << 10)
                | (rn << 5) | rd, // madd long / mulh
            33 => sf | (((r >> 16) & 1) << 30) | 0x1A40_0000
                | (rm << 16) | (((r >> 17) & 15) << 12) | (((r >> 21) & 1) << 11)
                | (rn << 5) | ((r >> 22) & 15), // ccmp/ccmn
            _ => sf | (((r >> 16) & 3) << 29) | 0x0B20_0000
                | (rm << 16) | (((r >> 18) & 7) << 13) | (((r >> 21) & 7) << 10)
                | (rn << 5) | rd, // add/sub extended
        };
        // Initial state, identical both sides.
        let mut regs = [0u64; 31];
        for v in regs.iter_mut() {
            *v = rnd();
        }
        // Load/store/pair base points into the arena.
        if rn != 31 {
            regs[rn as usize] = BASE + 0x4000;
        }
        if matches!(case % 35, 15 | 18) && rm != 31 && rm != rn {
            // Small signed/unsigned index: exercises UXTW/SXTW/LSL
            // extension and scaling inside the arena.
            regs[rm as usize] = [0x40u64, 0xFFFF_FFFF_FFFF_FFC0, 0x1_0000_0040]
                [((r >> 24) % 3) as usize];
        }
        let sp = BASE + 0x8000;
        let flags = (
            (r64 >> 40) & 1 != 0,
            (r64 >> 41) & 1 != 0,
            (r64 >> 42) & 1 != 0,
            (r64 >> 43) & 1 != 0,
        );
        let words = [insn, movz(0, 99), SVC0];
        // Interpreter (two steps max: insn may branch over movz).
        let mut mem = GuestMemory::new();
        mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        for i in 0..0x100u64 {
            mem.write_u64(BASE + 0x4000 + i * 8, rnd()).unwrap();
        }
        let mem_snapshot = mem.read_bytes(BASE + 0x4000, 0x800).unwrap();
        let mut vregs = [0u128; 32];
        for v in vregs.iter_mut() {
            *v = (u128::from(rnd()) << 64) | u128::from(rnd());
        }
        let mut cpu = Cpu::new(BASE, sp);
        cpu.x = regs;
        cpu.v = vregs;
        cpu.pstate.n = flags.0;
        cpu.pstate.z = flags.1;
        cpu.pstate.c = flags.2;
        cpu.pstate.v = flags.3;
        let mut interp_exit = None;
        for _ in 0..3 {
            match cpu.step(&mut mem) {
                Step::Continue => {}
                Step::Syscall(_) => {
                    interp_exit = Some("syscall");
                    break;
                }
                Step::Fault(_) => {
                    interp_exit = Some("fault");
                    break;
                }
                Step::Undefined(_, _) => {
                    interp_exit = Some("undefined");
                    break;
                }
                other => panic!("case {case} insn {insn:#010x}: interpreter {other:?}"),
            }
        }
        // DBT over an identical arena.
        let mut mem2 = GuestMemory::new();
        mem2.map_fixed(BASE, 0x1_0000, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem2.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        mem2.write_bytes(BASE + 0x4000, &mem_snapshot).unwrap();
        let mut st = State::new(BASE, sp);
        st.x = regs;
        st.n = flags.0;
        st.z = flags.1;
        st.c = flags.2;
        st.v = flags.3;
        let mut dbt = Dbt::new();
        dbt.simd_enabled = true;
        dbt.vregs = vregs;
        let exit = dbt.run(&mut st, &mut RealMem(&mut mem2), 100);
        if matches!(exit, Exit::Fallback { .. }) {
            continue; // reserved encoding (e.g. bad bitmask): fallback is correct
        }
        if interp_exit == Some("undefined")
            && matches!(
                insn & 0xBF20_FC00,
                0x0E20_6400 | 0x2E20_6400 | 0x0E20_6C00 | 0x2E20_6C00
            )
        {
            // SMAX/UMAX/SMIN/UMIN: translated by DBT, not yet
            // implemented in the interpreter (gzip SIGILL gap).
            continue;
        }
        let dbt_exit = match exit {
            Exit::Syscall(_) => "syscall",
            Exit::Fault(_) | Exit::FetchFault(_) => "fault",
            other => panic!("case {case} insn {insn:#010x}: dbt {other:?}"),
        };
        assert_eq!(dbt_exit, interp_exit.unwrap(), "case {case} insn {insn:#010x}");
        assert_eq!(st.x, cpu.x, "case {case} insn {insn:#010x} regs {regs:x?} flags {flags:?}");
        assert_eq!(canon_vregs(&dbt.vregs), canon_vregs(&cpu.v), "case {case} insn {insn:#010x} vregs");
        assert_eq!(st.sp, cpu.sp, "case {case} insn {insn:#010x} sp");
        assert_eq!(
            (st.n, st.z, st.c, st.v),
            (cpu.pstate.n, cpu.pstate.z, cpu.pstate.c, cpu.pstate.v),
            "case {case} insn {insn:#010x} flags"
        );
        assert_eq!(
            mem2.read_bytes(BASE + 0x4000, 0x800).unwrap(),
            mem.read_bytes(BASE + 0x4000, 0x800).unwrap(),
            "case {case} insn {insn:#010x} memory"
        );
    }
    println!("fuzz differential: {cases} cases ok");
}

/// Sequence fuzz: 64-instruction straight-line/forward-branch
/// programs mixing translated and fallback instructions, DBT vs
/// interpreter final state. Same invocation as fuzz_differential.
#[test]
#[ignore]
fn fuzz_sequence_differential() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};
    let mut seed = 0x0F0F_0F0F_1234_5678u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for case in 0..20_000u32 {
        let mut words = Vec::new();
        for i in 0..64 {
            let r = rnd() as u32;
            let rd = r % 27;
            let rn = (r >> 5) % 27;
            let rm = (r >> 10) % 27;
            let sf = ((r >> 15) & 1) << 31;
            let insn = match r % 16 {
                0 => sf | (((r >> 16) & 3) << 29) | 0x1100_0000 | (((r >> 18) & 0xFFF) << 10) | (rn << 5) | rd,
                1 => sf | (((r >> 16) & 3) << 29) | 0x0B00_0000 | (((r >> 18) % 3) << 22) | (rm << 16) | (((r >> 20) & 31) << 10) | (rn << 5) | rd,
                2 => sf | (((r >> 16) & 3) << 29) | 0x0A00_0000 | (rm << 16) | (rn << 5) | rd,
                3 => 0x4E08_075D, // dup v29.2d, v26.d[0] fallback
                4 => (((r >> 16) & 3) << 30) | 0x3900_0000 | (((r >> 18) & 1) << 22) | (((r >> 20) & 0x3F) << 10) | (28 << 5) | rd,
                5 => sf | 0x1B00_0000 | (rm << 16) | (((r >> 17) & 31) << 10) | (rn << 5) | rd,
                6 => 0x5400_0000 | (2 << 5) | ((r >> 16) & 15), // b.cond +8
                7 => sf | 0x3400_0000 | (((r >> 16) & 1) << 24) | (2 << 5) | rd, // cbz/cbnz +8
                8 => [0xA900_0000u32, 0xA940_0000][((r >> 16) & 1) as usize]
                    | (((r >> 19) & 0x3F) << 15) | (rm << 10) | (28 << 5) | rd, // pair [x28]
                9 => movz(rd, (r >> 16) as u16),
                10 => (((r >> 16) & 3) << 30) | 0x3800_0000 | (((r >> 18) & 1) << 22)
                    | (((r >> 20) & 0x3F) << 12) | (28 << 5) | rd, // ldur/stur [x28, imm9]
                11 => (((r >> 16) & 3) << 30) | 0x3820_0800 | (((r >> 18) & 1) << 22)
                    | (29 << 16) | (3 << 13) | (((r >> 22) & 1) << 12)
                    | (28 << 5) | rd, // ldr/str [x28, x29, lsl #size]
                // SIMD/FP batch 2, v regs limited to 0..26 like x.
                12 => (((r >> 16) & 1) << 30)
                    | [0x0E20_8400u32, 0x2E20_8400, 0x0E20_9C00, 0x0E20_9400, 0x2E20_8C00, 0x0E20_1C00][((r >> 17) % 6) as usize]
                    | (((r >> 20) & 3) << 22) | (rm << 16) | (rn << 5) | rd, // vec three-same
                13 => (((r >> 16) & 3) << 30) | 0x3D00_0000 | (((r >> 18) & 3) << 22)
                    | (((r >> 20) & 0x1F) << 10) | (28 << 5) | rd, // simd ldr/str [x28, uimm]
                14 => 0x1E20_0000 | (((r >> 16) & 1) << 22)
                    | [0x2800u32, 0x3800, 0x0800, 0x1800][((r >> 17) % 4) as usize]
                    | (rm << 16) | (rn << 5) | rd, // fp binop
                _ => (((r >> 16) & 1) << 30) | 0x0F00_0400 | (((r >> 17) & 1) << 29)
                    | (((r >> 18) & 7) << 16) | (((r >> 21) % 15) << 12)
                    | (((r >> 25) & 31) << 5) | rd, // movi/mvn/orr/bic imm
            };
            // Forward branches near the end would jump past svc.
            let insn = if i >= 62 && matches!(r % 16, 6 | 7) {
                0xD503_201F
            } else {
                insn
            };
            words.push(insn);
        }
        words.push(SVC0);
        let mut regs = [0u64; 31];
        for v in regs.iter_mut() {
            *v = rnd();
        }
        regs[28] = BASE + 0x4000;
        regs[29] = 64;
        let run_interp = |words: &[u32], regs: [u64; 31]| {
            let mut mem = GuestMemory::new();
            mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
            for (i, w) in words.iter().enumerate() {
                mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
            }
            let mut cpu = Cpu::new(BASE, BASE + 0x8000);
            cpu.x = regs;
            for i in 0..32 {
                cpu.v[i] = 0x0101_0101_0101_0101_0101_0101_0101_0101u128
                    .wrapping_mul(i as u128 + 1);
            }
            cpu.v[26] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00;
            for _ in 0..1000 {
                match cpu.step(&mut mem) {
                    Step::Continue => {}
                    Step::Syscall(_) => break,
                    other => panic!("case {case}: interp {other:?} words {words:08x?}"),
                }
            }
            (cpu, mem.read_bytes(BASE + 0x4000, 0x800).unwrap())
        };
        let (cpu, mem_bytes) = run_interp(&words, regs);
        // DBT with fallback steps through the interpreter, as runtime does.
        let mut mem2 = GuestMemory::new();
        mem2.map_fixed(BASE, 0x1_0000, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem2.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        let mut st = State::new(BASE, BASE + 0x8000);
        st.x = regs;
        let mut dbt = Dbt::new();
        dbt.simd_enabled = true;
        let mut cpu2 = Cpu::new(BASE, BASE + 0x8000);
        for i in 0..32 {
            cpu2.v[i] = 0x0101_0101_0101_0101_0101_0101_0101_0101u128
                .wrapping_mul(i as u128 + 1);
        }
        cpu2.v[26] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00;
        dbt.vregs = cpu2.v;
        loop {
            match dbt.run(&mut st, &mut RealMem(&mut mem2), 100_000) {
                Exit::Syscall(_) => break,
                Exit::Fallback { .. } => {
                    cpu2.v = dbt.vregs;
                    cpu2.x = st.x;
                    cpu2.sp = st.sp;
                    cpu2.pc = st.pc;
                    cpu2.pstate.n = st.n;
                    cpu2.pstate.z = st.z;
                    cpu2.pstate.c = st.c;
                    cpu2.pstate.v = st.v;
                    assert_eq!(cpu2.step(&mut mem2), Step::Continue, "case {case}");
                    st.x = cpu2.x;
                    st.sp = cpu2.sp;
                    st.pc = cpu2.pc;
                    st.n = cpu2.pstate.n;
                    st.z = cpu2.pstate.z;
                    st.c = cpu2.pstate.c;
                    st.v = cpu2.pstate.v;
                    dbt.vregs = cpu2.v;
                }
                other => panic!("case {case}: dbt {other:?} words {words:08x?}"),
            }
        }
        assert_eq!(st.x, cpu.x, "case {case} words {words:08x?} regs {regs:x?}");
        assert_eq!(st.sp, cpu.sp, "case {case}");
        assert_eq!(
            (st.n, st.z, st.c, st.v),
            (cpu.pstate.n, cpu.pstate.z, cpu.pstate.c, cpu.pstate.v),
            "case {case} words {words:08x?}"
        );
        if canon_vregs(&dbt.vregs) != canon_vregs(&cpu.v) {
            // Diagnostic rerun, one instruction at a time, to find
            // the first pc where v state diverges.
            let mut mem_a = GuestMemory::new();
            mem_a.map_fixed(BASE, 0x1_0000, Prot::RWX);
            let mut mem_b = GuestMemory::new();
            mem_b.map_fixed(BASE, 0x1_0000, Prot::RWX);
            for (i, w) in words.iter().enumerate() {
                mem_a.write_u32(BASE + (i as u64) * 4, *w).unwrap();
                mem_b.write_u32(BASE + (i as u64) * 4, *w).unwrap();
            }
            let mut ca = Cpu::new(BASE, BASE + 0x8000);
            ca.x = regs;
            let mut cb = Cpu::new(BASE, BASE + 0x8000);
            cb.x = regs;
            for i in 0..32 {
                let v = 0x0101_0101_0101_0101_0101_0101_0101_0101u128
                    .wrapping_mul(i as u128 + 1);
                ca.v[i] = v;
                cb.v[i] = v;
            }
            ca.v[26] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00;
            cb.v[26] = ca.v[26];
            let mut st_b = State::new(BASE, BASE + 0x8000);
            st_b.x = regs;
            let mut dbt_b = Dbt::new();
            dbt_b.simd_enabled = true;
            dbt_b.vregs = cb.v;
            for step in 0..1000 {
                let pc = ca.pc;
                let insn = words[((pc - BASE) / 4) as usize];
                let ra = ca.step(&mut mem_a);
                // DBT one guest instruction: budget 1, or fallback.
                loop {
                    match dbt_b.run(&mut st_b, &mut RealMem(&mut mem_b), 1) {
                        Exit::Fallback { .. } => {
                            cb.v = dbt_b.vregs;
                            cb.x = st_b.x;
                            cb.sp = st_b.sp;
                            cb.pc = st_b.pc;
                            cb.pstate.n = st_b.n;
                            cb.pstate.z = st_b.z;
                            cb.pstate.c = st_b.c;
                            cb.pstate.v = st_b.v;
                            let rb = cb.step(&mut mem_b);
                            st_b.x = cb.x;
                            st_b.sp = cb.sp;
                            st_b.pc = cb.pc;
                            st_b.n = cb.pstate.n;
                            st_b.z = cb.pstate.z;
                            st_b.c = cb.pstate.c;
                            st_b.v = cb.pstate.v;
                            dbt_b.vregs = cb.v;
                            assert_eq!(format!("{rb:?}"), format!("{ra:?}"), "step {step} pc {pc:#x}");
                            break;
                        }
                        Exit::Budget => break,
                        Exit::Syscall(_) => break,
                        other => panic!("diag dbt {other:?} at {pc:#x}"),
                    }
                }
                if canon_vregs(&dbt_b.vregs) != canon_vregs(&ca.v) || st_b.x != ca.x {
                    panic!(
                        "case {case} first divergence step {step} pc {pc:#x} insn {insn:#010x} \
                         vdiff {:?} xdiff {:?}",
                        (0..32)
                            .filter(|&i| dbt_b.vregs[i] != ca.v[i])
                            .map(|i| (i, dbt_b.vregs[i], ca.v[i]))
                            .collect::<Vec<_>>(),
                        (0..31)
                            .filter(|&i| st_b.x[i] != ca.x[i])
                            .map(|i| (i, st_b.x[i], ca.x[i]))
                            .collect::<Vec<_>>()
                    );
                }
                if matches!(ra, Step::Syscall(_)) {
                    break;
                }
            }
            panic!("case {case} vregs diverge but diagnostic rerun did not");
        }
        assert_eq!(
            mem2.read_bytes(BASE + 0x4000, 0x800).unwrap(),
            mem_bytes,
            "case {case} memory words {words:08x?}"
        );
    }
    println!("sequence fuzz: 20000 cases ok");
}

#[test]
fn unscaled_pre_post_and_register_offset_load_store() {
    // Encoders for the single load/store forms widened after the
    // unsigned-immediate batch.
    fn imm9(size: u32, opc: u32, imm: i32, mode: u32, rn: u32, rt: u32) -> u32 {
        (size << 30)
            | 0x3800_0000
            | (opc << 22)
            | (((imm as u32) & 0x1FF) << 12)
            | (mode << 10)
            | (rn << 5)
            | rt
    }
    fn reg_off(size: u32, opc: u32, rm: u32, opt: u32, scaled: u32, rn: u32, rt: u32) -> u32 {
        (size << 30)
            | 0x3820_0800
            | (opc << 22)
            | (rm << 16)
            | (opt << 13)
            | (scaled << 12)
            | (rn << 5)
            | rt
    }
    let words = [
        movz(1, 0x1000),
        movk(1, (BASE >> 16) as u16, 16), // x1 = BASE+0x1000
        movz(4, 0x7788),
        movk(4, 0x5566, 16),
        movk(4, 0x3344, 32),
        movk(4, 0x1122, 48), // x4 = 0x1122334455667788
        imm9(3, 0, 16, 0, 1, 4),  // stur x4, [x1, #16]
        imm9(3, 1, 16, 0, 1, 5),  // ldur x5, [x1, #16]
        movz(7, 16),
        reg_off(3, 1, 7, 3, 0, 1, 6), // ldr x6, [x1, x7]
        imm9(3, 0, -8, 3, 1, 4),      // str x4, [x1, #-8]!  (x1 -= 8)
        imm9(3, 1, 8, 1, 1, 8),       // ldr x8, [x1], #8    (x1 += 8)
        imm9(0, 2, 16, 0, 1, 9),      // ldursb x9, [x1, #16] (0x88 -> -120)
        movz(7, 24),
        reg_off(0, 0, 7, 2, 0, 1, 4), // strb w4, [x1, w7, uxtw]
        reg_off(0, 1, 7, 6, 0, 1, 10), // ldrb w10, [x1, w7, sxtw]
        movz(7, 3),
        reg_off(3, 1, 7, 3, 1, 1, 11), // ldr x11, [x1, x7, lsl #3] = [x1+24]
        SVC0,
    ];
    let (st, _mem, dbt, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[5], 0x1122_3344_5566_7788);
    assert_eq!(st.x[6], 0x1122_3344_5566_7788);
    assert_eq!(st.x[8], 0x1122_3344_5566_7788);
    assert_eq!(st.x[1], BASE + 0x1000, "pre/post writeback must cancel");
    assert_eq!(st.x[9], (-120i64) as u64);
    assert_eq!(st.x[10], 0x88);
    assert_eq!(st.x[11], 0x88);
    assert_eq!(dbt.stats.fallbacks, 0, "new forms must translate");
}

#[test]
fn simd_gated_off_by_default_then_translates_when_enabled() {
    // LDR Q0, [X1] ; ADD V0.16B, V0.16B, V1.16B ; UMAX V2.8H, V2.8H, V0.8H ; SVC
    // (UMAX is the gzip SIGILL encoding class, 0x6e7f67de shape.)
    let words = [
        movz(1, 0x1000),
        movk(1, (BASE >> 16) as u16, 16),
        0x3DC0_0020, // ldr q0, [x1]
        0x4E21_8400, // add v0.16b, v0.16b, v1.16b
        0x6E20_6402, // umax v2.8h, v0.8h, v0.8h  (rn=0, rm=0, rd=2)
        SVC0,
    ];
    // Default: SIMD falls back, vregs untouched.
    let (st, _m, dbt, exit) = run(&words);
    assert_eq!(
        exit,
        Exit::Fallback {
            pc: BASE + 8,
            insn: 0x3DC0_0020
        }
    );
    assert_eq!(st.x[1], BASE + 0x1000);
    assert_eq!(dbt.vregs, [0; 32]);
    assert_eq!(dbt.top_fallbacks(1)[0].1, 1);

    // Enabled with vregs synced in: all three translate.
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &words);
    mem.load(BASE + 0x1000, &0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10u128.to_le_bytes());
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    dbt.simd_enabled = true;
    dbt.vregs[1] = 0x1010_1010_1010_1010_1010_1010_1010_1010;
    let exit = dbt.run(&mut st, &mut mem, 1_000_000);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(dbt.stats.fallbacks, 0);
    let loaded = 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10u128;
    let added = loaded.wrapping_add(0x1010_1010_1010_1010_1010_1010_1010_1010);
    // Byte-wise add has no carries between lanes here (all < 0x20).
    assert_eq!(dbt.vregs[0], added);
    assert_eq!(dbt.vregs[2], added, "umax with itself is identity");
}

#[test]
fn fp_scalar_ops() {
    // FMOV D0, #1.5 ; FMOV D1, #2.5 ; FADD D2, D0, D1 ;
    // FCMP D2, #0.0 ; SCVTF D3, X4 (x4=7) ; FCVTZS X5, D2 ; SVC
    // VFPExpandImm imm8: 1.5 = 0x78, 2.5 = 0x04.
    let fmov_imm = |rd: u32, imm8: u32| 0x1E60_1000 | (imm8 << 13) | rd;
    let words = [
        fmov_imm(0, 0x78),                    // d0 = 1.5
        fmov_imm(1, 0x04),                    // d1 = 2.5
        0x1E61_2802,                          // fadd d2, d0, d1
        0x1E60_2048,                          // fcmp d2, #0.0
        movz(4, 7),
        0x9E62_0083,                          // scvtf d3, x4
        0x9E78_0045,                          // fcvtzs x5, d2 (trunc 4.0)
        SVC0,
    ];
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &words);
    let mut st = State::new(BASE, BASE + 0xF000);
    let mut dbt = Dbt::new();
    dbt.simd_enabled = true;
    let exit = dbt.run(&mut st, &mut mem, 1_000_000);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(dbt.stats.fallbacks, 0);
    assert_eq!(f64::from_bits(dbt.vregs[2] as u64), 4.0);
    assert_eq!(f64::from_bits(dbt.vregs[3] as u64), 7.0);
    assert_eq!(st.x[5], 4);
    assert!(!st.n && !st.z && st.c && !st.v, "fcmp 4.0 > 0.0 flags");
}

#[test]
fn fccmp_high_condition_not_scalar_add() {
    // FCCMP S4, S3, #1, HI = 0x1e238481. The interpreter
    // misdecodes cond>=8 FCCMP as scalar ADD D (three-same mask
    // overlap in cpu_ext.rs); DBT must decode the FP compare.
    // With C=1,Z=0 (HI holds) and s4 > s3, NZCV = 0010.
    let words = [0x1E23_8481, SVC0];
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, &words);
    let mut st = State::new(BASE, BASE + 0xF000);
    st.c = true;
    st.z = false;
    let mut dbt = Dbt::new();
    dbt.simd_enabled = true;
    dbt.vregs[4] = 2.0f32.to_bits() as u128;
    dbt.vregs[3] = 1.0f32.to_bits() as u128;
    let exit = dbt.run(&mut st, &mut mem, 100);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(dbt.stats.fallbacks, 0);
    assert!(!st.n && !st.z && st.c && !st.v);
    assert_eq!(dbt.vregs[1], 0, "fccmp writes no register");
}

#[test]
fn shared_pool_adoption_across_fresh_caches() {
    // Spawn path: execve drops the per-process cache, so the next
    // process must adopt validated blocks from the shared pool
    // instead of re-translating ld.so/libc every time.
    aixodia_runtime::dbt::clear_shared_cache();
    let words = [movz(0, 40), add_imm(0, 0, 2), SVC0];
    let (st, _mem, dbt, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 42);
    assert!(dbt.stats.blocks_translated >= 1);
    assert_eq!(dbt.stats.adoptions, 0);

    // Fresh Dbt + fresh memory, same bytes at same PC: adopt.
    let (st, _mem, dbt, exit) = run(&words);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 42);
    assert_eq!(dbt.stats.blocks_translated, 0, "stats: {:?}", dbt.stats);
    assert!(dbt.stats.adoptions >= 1, "stats: {:?}", dbt.stats);
}

#[test]
fn shared_pool_declines_on_word_mismatch() {
    // Different binary at the same PC must never run stale ops:
    // adoption validates every source word.
    aixodia_runtime::dbt::clear_shared_cache();
    let words_a = [movz(0, 40), add_imm(0, 0, 2), SVC0];
    let (st, _mem, _dbt, _exit) = run(&words_a);
    assert_eq!(st.x[0], 42);

    let words_b = [movz(0, 7), add_imm(0, 0, 1), SVC0];
    let (st, _mem, dbt, exit) = run(&words_b);
    assert_eq!(exit, Exit::Syscall(0));
    assert_eq!(st.x[0], 8, "stale adopted block would give 42");
    assert!(dbt.stats.blocks_translated >= 1);
    assert_eq!(dbt.stats.adoptions, 0);
}

// ---- Atomics/exclusives (Go fallback class) ----
// Encodings verified against clang --target=aarch64 +lse.

fn ldar(size: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x08DF_FC00 | (rn << 5) | rt
}
fn stlr(size: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x089F_FC00 | (rn << 5) | rt
}
fn ldxr(size: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x085F_7C00 | (rn << 5) | rt
}
fn stxr(size: u32, rs: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x0800_7C00 | (rs << 16) | (rn << 5) | rt
}
fn cas(size: u32, rs: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x08A0_7C00 | (rs << 16) | (rn << 5) | rt
}
fn ldadd(size: u32, opc: u32, rs: u32, rn: u32, rt: u32) -> u32 {
    (size << 30) | 0x3820_0000 | (rs << 16) | (opc << 12) | (rn << 5) | rt
}
const CLREX: u32 = 0xD503_3F5F;

fn atomic_mem(words: &[u32]) -> (FlatMem, State, Dbt) {
    let mut mem = FlatMem::new(BASE, 0x1_0000);
    mem.load_words(BASE, words);
    mem.load(BASE + 0x1000, &0x1122_3344_5566_7788u64.to_le_bytes());
    mem.load(BASE + 0x1008, &0x99AA_BBCC_DDEE_FF00u64.to_le_bytes());
    let mut st = State::new(BASE, BASE + 0xF000);
    st.x[9] = BASE + 0x1000; // data pointer
    (mem, st, Dbt::new())
}

fn mem64(mem: &FlatMem, off: usize) -> u64 {
    u64::from_le_bytes(mem.data[off..off + 8].try_into().unwrap())
}

#[test]
fn atomics_ldar_stlr_ldxr_stxr_and_monitor() {
    // LDAR/STLR round trip, LDXR/STXR success.
    let words = [
        ldar(3, 9, 0),       // x0 = [x9]
        add_imm(0, 0, 1),
        stlr(3, 9, 0),       // [x9] = x0
        ldxr(3, 9, 1),       // x1 = [x9], arm monitor
        add_imm(1, 1, 1),
        stxr(3, 2, 9, 1),    // w2 = status
        SVC0,
    ];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 0, "stxr must succeed with monitor held");
    assert_eq!(mem64(&mem, 0x1000), 0x1122_3344_5566_7788 + 2);
    assert_eq!(dbt.stats.fallbacks, 0);

    // Intervening store between LDXR and STXR (another guest
    // thread ran while this one was descheduled): STXR must
    // fail and not overwrite. The interpreter always succeeds
    // here; this is the lost-update window the monitor closes.
    let words = [ldxr(3, 9, 1), SVC0, add_imm(1, 1, 1), stxr(3, 2, 9, 1), SVC0];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    mem.load(BASE + 0x1000, &0xDEADu64.to_le_bytes()); // other thread
    st.pc = BASE + 8;
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 1, "stxr must fail after intervening store");
    assert_eq!(mem64(&mem, 0x1000), 0xDEAD, "failed stxr must not store");

    // CLREX disarms; STXR with no monitor fails without storing.
    let words = [ldxr(3, 9, 1), CLREX, stxr(3, 2, 9, 1), SVC0];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 1, "stxr after clrex must fail");
    assert_eq!(mem64(&mem, 0x1000), 0x1122_3344_5566_7788);

    // Byte/half/word sizes: value masked, monitor size-checked.
    let words = [
        ldxr(0, 9, 1),       // w1 = byte 0x88
        movz(1, 0x5A),
        stxr(0, 2, 9, 1),
        ldar(1, 9, 3),       // w3 = half 0x775A
        stlr(2, 9, 3),       // word store of w3
        SVC0,
    ];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 0);
    assert_eq!(st.x[3], 0x775A);
    assert_eq!(mem64(&mem, 0x1000) & 0xFFFF_FFFF, 0x0000_775A);
    assert_eq!(dbt.stats.fallbacks, 0);
}

#[test]
fn atomics_pair_and_casp() {
    // LDXP/STXP x pair success; intervening change to hi fails.
    let ldxp = 0xC87F_0000 | (1 << 10) | (9 << 5) | 0; // ldxp x0,x1,[x9]
    let stxp = 0xC820_0000 | (2 << 16) | (1 << 10) | (9 << 5) | 0; // stxp w2,x0,x1,[x9]
    let words = [ldxp, add_imm(0, 0, 1), add_imm(1, 1, 1), stxp, SVC0];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 0);
    assert_eq!(mem64(&mem, 0x1000), 0x1122_3344_5566_7788 + 1);
    assert_eq!(mem64(&mem, 0x1008), 0x99AA_BBCC_DDEE_FF00 + 1);
    assert_eq!(dbt.stats.fallbacks, 0);

    let words = [ldxp, SVC0, stxp, SVC0];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    mem.load(BASE + 0x1008, &7u64.to_le_bytes());
    st.pc = BASE + 8;
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[2], 1, "pair stxp must fail when hi changed");
    assert_eq!(mem64(&mem, 0x1008), 7);

    // CASP x: expected pair in x0/x1, new pair x2/x3.
    let casp = 0x4820_7C00 | (0 << 16) | (9 << 5) | 2; // casp x0,x1,x2,x3,[x9]
    let words = [movz(2, 0x1111), movz(3, 0x2222), casp, SVC0];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    st.x[0] = 0x1122_3344_5566_7788;
    st.x[1] = 0x99AA_BBCC_DDEE_FF00;
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(mem64(&mem, 0x1000), 0x1111);
    assert_eq!(mem64(&mem, 0x1008), 0x2222);
    assert_eq!(st.x[0], 0x1122_3344_5566_7788, "casp returns old pair");
    assert_eq!(dbt.stats.fallbacks, 0);

    // CASP mismatch: no store, old pair returned.
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    st.x[0] = 1;
    st.x[1] = 2;
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(mem64(&mem, 0x1000), 0x1122_3344_5566_7788);
    assert_eq!(st.x[0], 0x1122_3344_5566_7788);
    assert_eq!(st.x[1], 0x99AA_BBCC_DDEE_FF00);
}

#[test]
fn atomics_cas_and_lse_rmw() {
    // CAS success + failure, LDADD/SWP/LDSET/LDSMAX, STADD alias.
    let words = [
        ldar(3, 9, 0),            // x0 = old
        movz(1, 0x4242),
        cas(3, 0, 9, 1),          // cas x0,x1,[x9] succeeds
        movz(2, 0x9999),
        cas(3, 2, 9, 1),          // expected wrong: fails, x2 = 0x4242
        movz(3, 8),
        ldadd(3, 0, 3, 9, 4),     // x4 = old 0x4242, [x9] += 8
        movz(5, 0x7777),
        ldadd(3, 8, 5, 9, 6),     // swp: x6 = 0x424A, [x9] = 0x7777
        movz(7, 0x000F),
        ldadd(3, 3, 7, 9, 31),    // stset alias: [x9] |= 0xF
        SVC0,
    ];
    let (mut mem, mut st, mut dbt) = atomic_mem(&words);
    // Start from a known small value for readable arithmetic.
    mem.load(BASE + 0x1000, &0x1122_3344_5566_7788u64.to_le_bytes());
    assert_eq!(dbt.run(&mut st, &mut mem, 1000), Exit::Syscall(0));
    assert_eq!(st.x[0], 0x1122_3344_5566_7788, "cas returns old");
    assert_eq!(st.x[2], 0x4242, "failed cas returns current");
    assert_eq!(st.x[4], 0x4242);
    assert_eq!(st.x[6], 0x424A);
    assert_eq!(mem64(&mem, 0x1000), 0x777F);
    assert_eq!(dbt.stats.fallbacks, 0);
}

/// Differential fuzz: random atomic sequences (single exclusives
/// always paired LDXR->STXR, LDAR/STLR, CAS, LSE RMW) against
/// the interpreter. Pair/CASP have their own test above.
#[test]
fn atomics_fuzz_differential() {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};

    let mut seed = 0xA701C5u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for case in 0..300 {
        let mut words = Vec::new();
        for _ in 0..24 {
            let size = (rnd() % 4) as u32;
            let rt = (rnd() % 8) as u32;
            let rs = (rnd() % 8) as u32;
            match rnd() % 6 {
                0 => words.push(ldar(size, 9, rt)),
                1 => words.push(stlr(size, 9, rt)),
                2 => {
                    words.push(ldxr(size, 9, rt));
                    words.push(add_imm(rt, rt, (rnd() % 16) as u16));
                    words.push(stxr(size, 10, 9, rt));
                }
                3 => words.push(cas(size, rs, 9, rt)),
                4 => words.push(ldadd(size, (rnd() % 9) as u32, rs, 9, rt)),
                _ => words.push(movz(rt, (rnd() & 0xFFFF) as u16)),
            }
        }
        words.push(SVC0);

        let init: Vec<u64> = (0..8).map(|_| rnd()).collect();
        let data = rnd();

        // Interpreter.
        let mut mem = GuestMemory::new();
        mem.map_fixed(BASE, 0x1_0000, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        mem.write_u64(BASE + 0x1000, data).unwrap();
        let mut cpu = Cpu::new(BASE, BASE + 0xF000);
        cpu.x[9] = BASE + 0x1000;
        cpu.x[..8].copy_from_slice(&init);
        loop {
            match cpu.step(&mut mem) {
                Step::Continue => {}
                Step::Syscall(_) => break,
                other => panic!("case {case} interpreter exit: {other:?}"),
            }
        }

        // DBT.
        let mut mem2 = GuestMemory::new();
        mem2.map_fixed(BASE, 0x1_0000, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem2.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        mem2.write_u64(BASE + 0x1000, data).unwrap();
        let mut st = State::new(BASE, BASE + 0xF000);
        st.x[9] = BASE + 0x1000;
        st.x[..8].copy_from_slice(&init);
        let mut dbt = Dbt::new();
        let exit = dbt.run(&mut st, &mut RealMem(&mut mem2), 1_000_000);
        assert_eq!(exit, Exit::Syscall(0), "case {case}");
        assert_eq!(dbt.stats.fallbacks, 0, "case {case}: atomics must not fall back");
        assert_eq!(st.x, cpu.x, "case {case} registers");
        assert_eq!(
            mem2.read_u64(BASE + 0x1000).unwrap(),
            mem.read_u64(BASE + 0x1000).unwrap(),
            "case {case} memory"
        );
    }
}
