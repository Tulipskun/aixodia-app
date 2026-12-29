//! Native backend tests: differential vs tier-1 DBT (which is
//! itself fuzz-verified against the interpreter), plus ignored
//! benchmarks vs interpreter and tier-1.
//!
//! `native.rs` is not yet declared in lib.rs (integration step),
//! so it is included by path here.

#[path = "../src/native.rs"]
mod native;

use aixodia_runtime::dbt::{Dbt, Exit as DExit, FlatMem, State};
use native::{Arena, Exit as NExit, NativeCache, NativeState};

const BASE: u64 = 0x1_0000;
const SIZE: usize = 0x1_0000;
const DATA: u64 = BASE + 0x4000;
const SVC0: u32 = 0xD400_0001;

fn movz(rd: u32, imm: u16) -> u32 {
    0xD280_0000 | ((imm as u32) << 5) | rd
}
fn movk(rd: u32, imm: u16, shift: u32) -> u32 {
    0xF280_0000 | ((shift / 16) << 21) | ((imm as u32) << 5) | rd
}
fn add_imm(rd: u32, rn: u32, imm: u16) -> u32 {
    0x9100_0000 | ((imm as u32) << 10) | (rn << 5) | rd
}
fn subs_imm(rd: u32, rn: u32, imm: u16) -> u32 {
    0xF100_0000 | ((imm as u32) << 10) | (rn << 5) | rd
}
fn add_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8B00_0000 | (rm << 16) | (rn << 5) | rd
}
fn b_ne(byte_off: i32) -> u32 {
    0x5400_0001 | (((byte_off >> 2) as u32 & 0x7FFFF) << 5)
}
fn supported() -> bool {
    cfg!(target_arch = "x86_64")
}

/// Run `words` at BASE under both engines from identical initial
/// state and assert identical architectural results + memory.
fn run_both(words: &[u32], init: &dyn Fn(&mut [u64; 31], &mut u32)) -> (NativeState, NExit) {
    assert!(supported(), "native emitter is x86_64-only for now");
    // Tier-1 reference.
    let mut fmem = FlatMem::new(BASE, SIZE);
    fmem.load_words(BASE, words);
    for i in 0..256u64 {
        fmem.load(DATA + i * 8, &(0xA5A5_0000_0000_0000 | i).to_le_bytes());
    }
    let mut st = State::new(BASE, BASE + 0x8000);
    let mut nzcv = 0u32;
    init(&mut st.x, &mut nzcv);
    st.n = nzcv >> 31 != 0;
    st.z = (nzcv >> 30) & 1 != 0;
    st.c = (nzcv >> 29) & 1 != 0;
    st.v = (nzcv >> 28) & 1 != 0;
    let mut dbt = Dbt::new();
    let dexit = dbt.run(&mut st, &mut fmem, 100_000_000);

    // Native.
    let mut buf = vec![0u8; SIZE];
    for (i, w) in words.iter().enumerate() {
        buf[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    for i in 0..256u64 {
        let off = (DATA - BASE + i * 8) as usize;
        buf[off..off + 8].copy_from_slice(&(0xA5A5_0000_0000_0000 | i).to_le_bytes());
    }
    let mut ns = NativeState::new(BASE, BASE + 0x8000);
    init(&mut ns.x, &mut ns.nzcv);
    let mut cache = NativeCache::new(1 << 20).unwrap();
    let nexit = loop {
        if !cache.contains(ns.pc) {
            let idx = ((ns.pc - BASE) / 4) as usize;
            cache.compile(ns.pc, &words[idx..], SIZE).unwrap();
        }
        let arena = Arena::from_slice(&mut buf, BASE);
        match cache.run(&mut ns, &arena, 100_000_000).unwrap() {
            NExit::Branch => continue,
            e => break e,
        }
    };

    assert_eq!(ns.x, st.x, "x regs differ; words={words:08x?}");
    assert_eq!(ns.sp, st.sp, "sp differs");
    assert_eq!(ns.pc, st.pc, "pc differs");
    assert_eq!(
        (ns.n(), ns.z(), ns.c(), ns.v()),
        (st.n, st.z, st.c, st.v),
        "NZCV differs; words={words:08x?}"
    );
    assert_eq!(buf, fmem.data, "memory differs");
    match (nexit, dexit) {
        (NExit::Syscall(a), DExit::Syscall(b)) => assert_eq!(a, b),
        (NExit::Brk(a), DExit::Brk(b)) => assert_eq!(a, b),
        (NExit::Fallback { pc, insn }, DExit::Fallback { pc: p2, insn: i2 }) => {
            assert_eq!((pc, insn), (p2, i2))
        }
        (NExit::Fault(a), DExit::Fault(b)) => assert_eq!(a, b),
        (n, d) => panic!("exit mismatch native={n:?} dbt={d:?}"),
    }
    (ns, nexit)
}

fn no_init(_x: &mut [u64; 31], _nzcv: &mut u32) {}

#[test]
fn alu_loop_and_cached_block_reuse() {
    if !supported() {
        return;
    }
    let words = [
        movz(0, 0),
        movz(1, 1000),
        add_reg(0, 0, 1),
        subs_imm(1, 1, 1),
        b_ne(-8),
        SVC0,
    ];
    let (ns, exit) = run_both(&words, &no_init);
    assert_eq!(exit, NExit::Syscall(0));
    assert_eq!(ns.x[0], 1000 * 1001 / 2);
}

#[test]
fn flags_conditions_csel_ccmp() {
    if !supported() {
        return;
    }
    // cmp x0, x1 ; csel x2, x3, x4, hi ; ccmp x0, #5, #0, cs ;
    // ands xzr, x0, #0xff ; b.eq skip ; movz x5, 1 ; skip: svc
    let cmp_reg = 0xEB01_001F; // cmp x0, x1
    let csel_hi = 0x9A81_8802; // csel x2, x0, x1, hi (cond 8)
    let ccmp = 0xFA40_0000 | (5 << 16) | (2 << 12) | (1 << 11); // ccmp x0, #5, #0, cs
    let ands = 0xF240_1C1F; // ands xzr, x0, #0xff
    let b_eq = 0x5400_0040; // b.eq +8
    let words = [cmp_reg, csel_hi, ccmp, ands, b_eq, movz(5, 1), SVC0];
    for (a, b) in [(10u64, 3u64), (3, 10), (7, 7), (0, 1), (u64::MAX, 1)] {
        run_both(&words, &move |x, _| {
            x[0] = a;
            x[1] = b;
        });
    }
    // Subtract borrow: C must be 0 after 3-10, 1 after 10-3.
    let (ns, _) = run_both(&[cmp_reg, SVC0], &|x, _| {
        x[0] = 3;
        x[1] = 10;
    });
    assert!(!ns.c() && ns.n());
    let (ns, _) = run_both(&[cmp_reg, SVC0], &|x, _| {
        x[0] = 10;
        x[1] = 3;
    });
    assert!(ns.c() && !ns.n());
}

#[test]
fn memory_forms_and_fault() {
    if !supported() {
        return;
    }
    let words = [
        movz(8, (DATA & 0xFFFF) as u16),
        movk(8, (DATA >> 16) as u16, 16),
        0xF940_0100, // ldr x0, [x8]
        0xF900_0500, // str x0, [x8, #8]
        0xB940_0101, // ldr w1, [x8]
        0x3940_0102, // ldrb w2, [x8]
        0x3980_0103, // ldrsb x3, [x8]
        0x79C0_0104, // ldrsh x4, [x8]
        0xB980_0105, // ldrsw x5, [x8]
        0xA941_1D06, // ldp x6, x7, [x8, #16]
        0xA9BF_1D06, // stp x6, x7, [x8, #-16]!
        0xA8C1_2909, // ldp x9, x10, [x8], #16
        0xF81F_8D0B, // str x11, [x8, #-8]!  (pre, imm9 -8)
        0xF841_850C, // ldr x12, [x8], #24 (post)
        SVC0,
    ];
    run_both(&words, &|x, _| {
        x[11] = 0xDEAD_BEEF_CAFE_F00D;
    });
    // Register-offset + scaled, and a fault outside the arena.
    let words = [
        movz(8, (DATA & 0xFFFF) as u16),
        movk(8, (DATA >> 16) as u16, 16),
        movz(9, 3),
        0xF869_7900, // ldr x0, [x8, x9, lsl #3]
        movz(10, 0xFFFF),
        0xF86A_6901, // ldr x1, [x8, x10] -> fault (huge addr)
        SVC0,
    ];
    let (_, exit) = run_both(&words, &no_init);
    assert!(matches!(exit, NExit::Fault(_)));
}

#[test]
fn call_ret_cbz_tbz_and_rotate_loop() {
    if !supported() {
        return;
    }
    // bl +8 ; svc ; movz x0, 42 ; ret
    let words = [0x9400_0002, SVC0, movz(0, 42), 0xD65F_03C0];
    let (ns, _) = run_both(&words, &no_init);
    assert_eq!(ns.x[0], 42);
    // md5-like: ror/add/eor/and loop
    let words = [
        movz(0, 0x1234),
        movz(1, 0x9E37),
        movk(1, 0x79B9, 16),
        movz(4, 500),
        0x93C0_1C00, // extr x0, x0, x0, #7  (ror 7)
        add_reg(0, 0, 1),
        0xCA01_0000, // eor x0, x0, x1
        0x8A01_0000, // and x0, x0, x1
        subs_imm(4, 4, 1),
        b_ne(-20),
        SVC0,
    ];
    run_both(&words, &no_init);
    // cbz / tbz skipping
    let words = [
        movz(0, 0),
        0xB400_0040, // cbz x0, +8
        movz(1, 1),
        movz(2, 8),
        0x3618_0042, // tbz w2, #3, +8  (bit set: not taken)
        movz(3, 3),
        SVC0,
    ];
    run_both(&words, &no_init);
}

#[test]
fn single_insn_table() {
    if !supported() {
        return;
    }
    // Each word + svc, preset regs incl. edge values. Encodings
    // cross-checked against tier-1 by construction of run_both.
    let cases: &[u32] = &[
        0x9AC9_0C00, // sdiv x0, x0, x9
        0x9AC9_0800, // udiv x0, x0, x9
        0x1AC9_0C00, // sdiv w0, w0, w9
        0x9B09_7C00, // madd x0, x0, x9, xzr
        0x9B09_FC00, // msub x0, x0, x9, xzr (ra=xzr: 0 - prod)
        0x9B29_2400, // smaddl x0, w0, w9, x9
        0x9BA9_2400, // umaddl x0, w0, w9, x9
        0x9B49_7C00, // smulh x0, x0, x9
        0x9BC9_7C00, // umulh x0, x0, x9
        0x9AC9_2000, // lslv x0, x0, x9
        0x9AC9_2400, // lsrv x0, x0, x9
        0x9AC9_2800, // asrv x0, x0, x9
        0x9AC9_2C00, // rorv x0, x0, x9
        0xDAC0_0400, // rev16 x0, x0
        0xDAC0_0C00, // rev x0, x0
        0xDAC0_0800, // rev32 x0, x0
        0xDAC0_1000, // clz x0, x0
        0xDAC0_1400, // cls x0, x0
        0x5AC0_0800, // rev w0, w0
        0xD340_1C00, // ubfm x0, x0, #0, #7 (uxtb-ish extract)
        0x9340_1C00, // sbfm x0, x0, #0, #7 (sxtb)
        0xB340_1C00, // bfm x0, x0, #0, #7
        0xD35F_7800, // ubfm x0, x0, #31, #30 (lsl-ish)
        0x93C0_1C00, // extr x0, x0, x0, #7
        0x1389_2400, // extr w0, w0, w9, #9
        0x8B29_C800, // add x0, x0, w9, sxtw #2
        0xCB29_4800, // sub x0, x0, w9, uxtw
        0xF280_0000, // movk x0, #0, lsl #0
        0x92A0_0000, // movn x0, #0, lsl #16
        0x9240_1C00, // and x0, x0, #0xff
        0xB240_1C00, // orr x0, x0, #0xff
        0xD240_1C00, // eor x0, x0, #0xff
        0xF240_1C00, // ands x0, x0, #0xff
        0x8B09_1400, // add x0, x0, x9, lsl #5
        0xCB89_1400, // sub x0, x0, x9, asr #5
        0xAAC9_1400, // orr x0, x0, x9, ror #5
        0xEA09_0000, // ands x0, x0, x9
        0x0B09_0000, // add w0, w0, w9
        0x6B09_0000, // subs w0, w0, w9
        0x9100_03FF, // add sp, sp, #0
        0xD100_43FF, // sub sp, sp, #16
        0xF100_03FF, // subs xzr, sp, #0 (cmp sp, 0)
    ];
    for &w in cases {
        for (a, b) in [
            (0x8000_0000_0000_0000u64, 0xFFFF_FFFF_FFFF_FFFFu64),
            (123_456_789, 97),
            (0, 0),
            (u64::MAX, 1),
            (0xDEAD_BEEF, 33),
        ] {
            run_both(&[w, SVC0], &move |x, nzcv| {
                x[0] = a;
                x[9] = b;
                *nzcv = 0xA000_0000;
            });
        }
    }
}

#[test]
fn budget_and_invalidate() {
    if !supported() {
        return;
    }
    let mut buf = vec![0u8; SIZE];
    let words = [0x1400_0000u32]; // b .
    buf[0..4].copy_from_slice(&words[0].to_le_bytes());
    let mut cache = NativeCache::new(1 << 16).unwrap();
    cache.compile(BASE, &words, SIZE).unwrap();
    let mut ns = NativeState::new(BASE, BASE + 0x8000);
    let arena = Arena::from_slice(&mut buf, BASE);
    assert_eq!(cache.run(&mut ns, &arena, 0), Some(NExit::Budget));
    assert_eq!(ns.pc, BASE);
    assert_eq!(cache.run(&mut ns, &arena, 1000), Some(NExit::Budget));
    assert_eq!(ns.pc, BASE);
    assert!(ns.budget_left <= 0);
    cache.invalidate_range(BASE, 4);
    assert!(!cache.contains(BASE));
    let arena = Arena::from_slice(&mut buf, BASE);
    assert_eq!(cache.run(&mut ns, &arena, 1000), None);
    cache.compile(BASE, &words, SIZE).unwrap();
    cache.clear();
    assert_eq!(cache.cached_blocks(), 0);
    // Fallback for an uncovered encoding (SIMD): exact pc/insn.
    let simd = [0x4E20_8400u32, SVC0]; // add v0.16b, v0.16b, v0.16b
    let (_, exit) = run_both(&simd, &no_init);
    assert_eq!(exit, NExit::Fallback { pc: BASE, insn: simd[0] });
}

#[test]
fn fuzz_sequences_vs_dbt() {
    if !supported() {
        return;
    }
    let mut seed = 0x243F_6A88_85A3_08D3u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let reg = |r: u64| (r % 8) as u32; // x0..x7 (x8 = data base)
    for prog in 0..600 {
        let mut words = Vec::new();
        let n = 8 + (rnd() % 24) as usize;
        for _ in 0..n {
            let (a, b, c) = (reg(rnd()), reg(rnd()), reg(rnd()));
            let w = match rnd() % 18 {
                0 => add_imm(a, b, (rnd() % 4096) as u16),
                1 => subs_imm(a, b, (rnd() % 256) as u16),
                2 => add_reg(a, b, c),
                3 => 0x8B00_0000 | (c << 16) | (((rnd() % 64) as u32) << 10) | (b << 5) | a,
                4 => 0xCA00_0000 | (c << 16) | (b << 5) | a, // eor
                5 => 0x8A00_0000 | (c << 16) | (b << 5) | a, // and
                6 => 0xAA00_0000 | (c << 16) | (b << 5) | a, // orr
                7 => 0x9B00_0000 | (c << 16) | (reg(rnd()) << 10) | (b << 5) | a, // madd
                8 => 0x93C0_0000 | (c << 16) | (((rnd() % 64) as u32) << 10) | (b << 5) | a, // extr
                9 => 0xF940_0100 | (((rnd() % 32) as u32) << 10) | a, // ldr xa, [x8, #off]
                10 => 0xF900_0100 | (((rnd() % 32) as u32) << 10) | a, // str xa, [x8, #off]
                11 => 0xB940_0100 | (((rnd() % 64) as u32) << 10) | a, // ldr wa
                12 => 0x9AC0_2000 | (c << 16) | (b << 5) | a, // shiftvar lslv-ish (kind bits vary)
                13 => 0x9A80_0000 | (c << 16) | (((rnd() % 16) as u32) << 12) | (b << 5) | a, // csel
                14 => movz(a, (rnd() % 65536) as u16),
                15 => 0xD340_0000 | (((rnd() % 64) as u32) << 16) | (((rnd() % 64) as u32) << 10) | (b << 5) | a, // ubfm
                16 => 0xA941_0100 | (c << 10) | a, // ldp xa, xc, [x8, #16]
                _ => 0x9240_1C00 | (b << 5) | a,  // and xa, xb, #0xff
            };
            words.push(w);
        }
        words.push(SVC0);
        let init_vals: Vec<u64> = (0..8).map(|_| rnd()).collect();
        let nz = ((rnd() % 16) as u32) << 28;
        run_both(&words, &move |x, nzcv| {
            for i in 0..8 {
                x[i] = init_vals[i];
            }
            x[8] = DATA;
            *nzcv = nz;
        });
        let _ = prog;
    }
}

// ------------------------------------------------------------------
// Benchmarks (ignored): interpreter vs tier-1 DBT vs native.
// Best of 5 reps; load average printed because the test machine
// is shared with parallel agents.
// ------------------------------------------------------------------

fn loadavg() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn bench_program(name: &str, words: &[u32], guest_insns: u64, mem_size: usize) {
    use aixodia_runtime::cpu::{Cpu, Step};
    use aixodia_runtime::memory::{GuestMemory, Prot};
    use std::time::{Duration, Instant};
    if !supported() {
        return;
    }
    let reps = 5;
    // Interpreter.
    let mut best_interp = Duration::MAX;
    let mut expect = [0u64; 31];
    for _ in 0..reps {
        let mut mem = GuestMemory::new();
        mem.map_fixed(BASE, mem_size as u64, Prot::RWX);
        for (i, w) in words.iter().enumerate() {
            mem.write_u32(BASE + (i as u64) * 4, *w).unwrap();
        }
        let mut cpu = Cpu::new(BASE, BASE + 0x8000);
        let t = Instant::now();
        loop {
            match cpu.step(&mut mem) {
                Step::Continue => {}
                Step::Syscall(_) => break,
                other => panic!("interpreter exit: {other:?}"),
            }
        }
        best_interp = best_interp.min(t.elapsed());
        expect = cpu.x;
    }
    // Tier-1 DBT, warm cache.
    let mut fmem = FlatMem::new(BASE, mem_size);
    fmem.load_words(BASE, words);
    let mut dbt = Dbt::new();
    let mut best_dbt = Duration::MAX;
    for _ in 0..reps {
        let mut st = State::new(BASE, BASE + 0x8000);
        let t = Instant::now();
        let exit = dbt.run(&mut st, &mut fmem, usize::MAX / 2);
        best_dbt = best_dbt.min(t.elapsed());
        assert_eq!(exit, DExit::Syscall(0));
        assert_eq!(st.x, expect, "dbt result differs in {name}");
    }
    // Native, warm cache (compile once, outside timing).
    let mut buf = vec![0u8; mem_size];
    for (i, w) in words.iter().enumerate() {
        buf[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut cache = NativeCache::new(1 << 20).unwrap();
    cache.compile(BASE, words, mem_size).unwrap();
    let mut best_native = Duration::MAX;
    for _ in 0..reps {
        let mut ns = NativeState::new(BASE, BASE + 0x8000);
        let arena = Arena::from_slice(&mut buf, BASE);
        let t = Instant::now();
        let exit = cache.run(&mut ns, &arena, i64::MAX / 2).unwrap();
        best_native = best_native.min(t.elapsed());
        assert_eq!(exit, NExit::Syscall(0));
        assert_eq!(ns.x, expect, "native result differs in {name}");
    }
    let rate = |d: Duration| guest_insns as f64 / d.as_secs_f64() / 1e6;
    println!(
        "{name}: {guest_insns} guest insns | interp {:.1}M/s ({best_interp:?}) | \
         dbt {:.1}M/s ({best_dbt:?}) | native {:.1}M/s ({best_native:?}) | \
         native/dbt {:.2}x native/interp {:.2}x | loadavg {}",
        rate(best_interp),
        rate(best_dbt),
        rate(best_native),
        best_dbt.as_secs_f64() / best_native.as_secs_f64(),
        best_interp.as_secs_f64() / best_native.as_secs_f64(),
        loadavg()
    );
}

fn bench_iters() -> u32 {
    std::env::var("NATIVE_BENCH_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000_000)
}

#[test]
#[ignore]
fn bench_alu_loop() {
    let iters = bench_iters();
    // loop: add x0,x0,x1 ; eor x0,x0,x2 ; subs x1,x1,#1 ; b.ne
    let words = [
        movz(0, 0),
        movz(1, (iters & 0xFFFF) as u16),
        movk(1, (iters >> 16) as u16, 16),
        movz(2, 0x9E37),
        add_reg(0, 0, 1),
        0xCA02_0000, // eor x0, x0, x2
        subs_imm(1, 1, 1),
        b_ne(-12),
        SVC0,
    ];
    bench_program("alu-loop", &words, u64::from(iters) * 4, SIZE);
}

#[test]
#[ignore]
fn bench_rotate_loop() {
    let iters = bench_iters();
    // md5-like: ror/add/eor/and/subs/b.ne (6 insns/iter)
    let words = [
        movz(0, 0x1234),
        movz(1, 0x9E37),
        movk(1, 0x79B9, 16),
        movz(4, (iters & 0xFFFF) as u16),
        movk(4, (iters >> 16) as u16, 16),
        0x93C0_1C00, // extr x0, x0, x0, #7
        add_reg(0, 0, 1),
        0xCA01_0000, // eor x0, x0, x1
        0x8A01_0000, // and x0, x0, x1
        subs_imm(4, 4, 1),
        b_ne(-20),
        SVC0,
    ];
    bench_program("rotate-loop", &words, u64::from(iters) * 6, SIZE);
}

#[test]
#[ignore]
fn bench_memcpy_loop() {
    let words_count: u32 = 200_000;
    let src = BASE + 0x1_0000;
    let dst = BASE + 0x20_0000;
    // loop: ldr x4,[x1],#8 ; str x4,[x2],#8 ; subs x3 ; b.ne
    let words = [
        movz(1, (src & 0xFFFF) as u16),
        movk(1, (src >> 16) as u16, 16),
        movz(2, (dst & 0xFFFF) as u16),
        movk(2, (dst >> 16) as u16, 16),
        movz(3, (words_count & 0xFFFF) as u16),
        movk(3, (words_count >> 16) as u16, 16),
        0xF840_8424, // ldr x4, [x1], #8
        0xF800_8444, // str x4, [x2], #8
        subs_imm(3, 3, 1),
        b_ne(-12),
        SVC0,
    ];
    bench_program("memcpy-loop", &words, u64::from(words_count) * 4, 0x40_0000);
}

#[test]
fn table_mode_regions_miss_insert_and_exec_store() {
    if !supported() {
        return;
    }
    use native::MemTable;
    // Two far-apart backed regions, like a real process layout.
    let code_base: u64 = 0x5555_5540_0000;
    let data_base: u64 = 0x70_0000_0000;
    let mut data = vec![0u8; 0x1000];
    for i in 0..16u64 {
        data[(i * 8) as usize..(i * 8 + 8) as usize]
            .copy_from_slice(&(i + 1).to_le_bytes());
    }
    // x0=sum, x1=ptr, x2=count; loop: ldr x3,[x1],#8; add x0,x0,x3;
    // subs x2,x2,#1; b.ne loop; str x0,[x1] (past the 16 words); svc
    let words = [
        movz(0, 0),
        movz(1, (data_base & 0xFFFF) as u16),
        movk(1, ((data_base >> 16) & 0xFFFF) as u16, 16),
        movk(1, ((data_base >> 32) & 0xFFFF) as u16, 32),
        movz(2, 16),
        0xF840_8423, // ldr x3, [x1], #8
        add_reg(0, 0, 3),
        subs_imm(2, 2, 1),
        b_ne(-12),
        0xF900_0020, // str x0, [x1]
        SVC0,
    ];
    let mut cache = NativeCache::new(1 << 20).unwrap();
    cache.compile_table(code_base, &words).unwrap();
    let mut table = MemTable::new();
    let mut st = NativeState::new(code_base, data_base + 0x800);
    // First run misses on the data region; insert and re-enter.
    let mut misses = 0;
    let exit = loop {
        match cache.run_table(&mut st, &mut table, 1_000_000).unwrap() {
            NExit::MemMiss { addr, write, .. } => {
                misses += 1;
                assert!(!write);
                assert!((data_base..data_base + 0x1000).contains(&addr));
                table.insert(addr, data_base, data_base + 0x1000, data.as_ptr() as usize, false);
                assert!(misses <= 4, "miss loop");
            }
            e => break e,
        }
    };
    assert_eq!(exit, NExit::Syscall(0));
    assert_eq!(st.x[0], 136); // 1+..+16
    assert_eq!(u64::from_le_bytes(data[128..136].try_into().unwrap()), 136);

    // Store to an exec region misses with write=true, uncommitted.
    let words2 = [movz(0, 7), 0xF900_0020, SVC0]; // str x0,[x1]
    cache.compile_table(code_base + 0x1000, &words2).unwrap();
    let mut st2 = NativeState::new(code_base + 0x1000, data_base + 0x800);
    st2.x[1] = data_base;
    table.insert(data_base, data_base, data_base + 0x1000, data.as_ptr() as usize, true);
    match cache.run_table(&mut st2, &mut table, 1000).unwrap() {
        NExit::MemMiss { write, addr, .. } => {
            assert!(write);
            assert_eq!(addr, data_base);
        }
        e => panic!("expected exec-store MemMiss, got {e:?}"),
    }
    assert_eq!(u64::from_le_bytes(data[0..8].try_into().unwrap()), 1);
}

// ------------------------------------------------------------------
// aarch64 emitter: encoding vectors + decline rule. These run on
// any host (the emitter is pure byte generation); executing the
// generated code needs an aarch64 device.
// ------------------------------------------------------------------

#[test]
fn arm64_encoding_vectors() {
    use native::arm64_enc as e;
    // Required known encodings.
    assert_eq!(e::add_imm(true, 0, 0, 1, false), 0x9100_0400); // add x0, x0, #1
    assert_eq!(e::sub_imm(true, 0, 0, 1, false), 0xD100_0400); // sub x0, x0, #1
    assert_eq!(e::movz(true, 0, 42, 0), 0xD280_0540); // movz x0, #42
    assert_eq!(e::ret(30), 0xD65F_03C0); // ret
    assert_eq!(e::svc(0), 0xD400_0001); // svc #0
    assert_eq!(e::ldr_x(0, 1, 0), 0xF940_0020); // ldr x0, [x1]
    assert_eq!(e::str_x(0, 1, 0), 0xF900_0020); // str x0, [x1]
    assert_eq!(e::b(0), 0x1400_0000); // b .
    assert_eq!(e::cbz(true, 0, 0), 0xB400_0000); // cbz x0, .
    assert_eq!(e::cmp_imm(true, 0, 0, false), 0xF100_001F); // cmp x0, #0
    assert_eq!(e::ldp_post(29, 30, 31, 2), 0xA8C1_7BFD); // ldp x29, x30, [sp], #16
    assert_eq!(e::stp_pre(29, 30, 31, -2), 0xA9BF_7BFD); // stp x29, x30, [sp, #-16]!
    // Cross-checked against clang's aarch64 assembler.
    assert_eq!(e::adds_imm(true, 0, 0, 1, false), 0xB100_0400); // adds x0, x0, #1
    assert_eq!(e::cmp_imm(true, 16, 1, true), 0xF140_061F); // cmp x16, #0x1000
    assert_eq!(e::mov_reg(true, 16, 5), 0xAA05_03F0); // mov x16, x5
    assert_eq!(e::mov_reg(false, 16, 5), 0x2A05_03F0); // mov w16, w5
    assert_eq!(e::mrs_nzcv(16), 0xD53B_4210);
    assert_eq!(e::msr_nzcv(16), 0xD51B_4210);
    assert_eq!(e::tbz(26, 63, 8), 0xB6F8_005A); // tbz x26, #63, .+8
    assert_eq!(e::cbnz(true, 26, 8), 0xB500_005A); // cbnz x26, .+8
    assert_eq!(e::b_cond(9, 8), 0x5400_0049); // b.ls .+8
    assert_eq!(e::b_cond(1, 8), 0x5400_0041); // b.ne .+8
    assert_eq!(e::stp_off(19, 20, 31, 4), 0xA902_53F3); // stp x19, x20, [sp, #32]
    assert_eq!(e::ldp_off(29, 30, 31, 14), 0xA947_7BFD); // ldp x29, x30, [sp, #112]
    assert_eq!(e::addsub_reg(true, false, false, 0, 1, 2, 0, 5), 0x8B02_1420); // add x0,x1,x2,lsl#5
    assert_eq!(e::logic_reg(true, 0, true, 0, 1, 2, 0, 0), 0x8A22_0020); // bic x0, x1, x2
    assert_eq!(e::logic_imm(true, 0, 0, 1, 1, 0, 7), 0x9240_1C20); // and x0, x1, #0xff
    assert_eq!(e::movn(true, 0, 0x1234, 1), 0x92A2_4680); // movn x0, #0x1234, lsl #16
    assert_eq!(e::movk(false, 0, 0x1234, 1), 0x72A2_4680); // movk w0, #0x1234, lsl #16
}

#[test]
fn arm64_decline_reserved_registers() {
    use native::compile_arm64::compile_words;
    use native::Error;
    // add x16, x0, #1 (rd reserved); add x0, x26, #1 (rn);
    // add x0, x0, x28 (rm); ldr x0, [x27]; cbz x17, .;
    // madd x0, x0, x0, x16 (ra); stp x0, x26, [sp]
    for w in [
        0x9100_0010u32, 0x9100_0340, 0x8B1C_0000, 0xF940_0360, 0xB400_0011,
        0x9B00_4000, 0xA900_6BE0,
    ] {
        assert_eq!(
            compile_words(BASE, &[w, SVC0], SIZE),
            Err(Error::Declined),
            "word {w:08x} must decline"
        );
    }
    // Guest x18 (platform, memory-backed), x19-x25, x29, x30, sp
    // are all fine: add x18, x18, #1; add x29, x30, x25;
    // add sp, sp, #16; svc
    let ok = [0x9100_0652u32, 0x8B19_03DD, 0x9100_43FF, SVC0];
    assert!(compile_words(BASE, &ok, SIZE).is_ok());
    // ccmp immediate field is not a register: ccmp x0, #16, #0, eq
    // must not decline even though imm5 == 16.
    assert!(compile_words(BASE, &[0xFA50_0800, SVC0], SIZE).is_ok());
}

#[test]
fn arm64_compile_loop_structure() {
    use native::compile_arm64::compile_words;
    // loop: add x0, x0, x1; subs x1, x1, #1; b.ne loop; svc
    let words = [add_reg(0, 0, 1), subs_imm(1, 1, 1), b_ne(-8), SVC0];
    let code = compile_words(BASE, &words, SIZE).unwrap();
    assert_eq!(code.len() % 4, 0);
    let ws: Vec<u32> = code
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    // Entry: sub sp, sp, #128; ... msr nzcv present; exit stubs
    // contain mrs nzcv and ret; guest add/subs re-encoded 1:1.
    assert_eq!(ws[0], 0xD102_03FF);
    assert!(ws.contains(&0xD51B_4210), "msr nzcv, x16 in entry");
    assert!(ws.contains(&0xD53B_4210), "mrs x16, nzcv in stubs");
    assert!(ws.contains(&0xD65F_03C0), "ret in stubs");
    assert!(ws.contains(&add_reg(0, 0, 1)), "guest add 1:1");
    assert!(ws.contains(&subs_imm(1, 1, 1)), "guest subs 1:1");
    // Budget charge is flag-free sub x26, x26, #3 (body length).
    assert!(ws.contains(&0xD100_0F5A), "sub x26, x26, #3");
    // Memory block compiles and contains the bounds-check cmp
    // against arena_len - 8 (SIZE - 8 = 0xFFF8, materialised).
    let mem = [0xF940_0100u32, SVC0]; // ldr x0, [x8]
    let code = compile_words(BASE, &mem, SIZE).unwrap();
    let ws: Vec<u32> = code
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    assert!(ws.contains(&0xD53B_4211), "mrs x17, nzcv around bounds check");
    assert!(ws.contains(&0xD51B_4211), "msr nzcv, x17 restore");
}

#[test]
fn table_mode_byte_store_from_pinned_rsi() {
    if !supported() {
        return;
    }
    use native::MemTable;
    // x1 is hottest -> pinned in host rsi; strb w1 must encode
    // sil (REX prefix), not ah. Regression: ld.so symbol lookup
    // corruption under AIXODIA_NATIVE=1.
    let code_base: u64 = 0x5555_5540_0000;
    let data_base: u64 = 0x70_0000_0000;
    let mut data = vec![0u8; 0x1000];
    let words = [
        movz(1, 0x41),
        add_imm(1, 1, 0),
        add_imm(1, 1, 0),
        add_imm(1, 1, 0),
        0x3900_0041, // strb w1, [x2]
        SVC0,
    ];
    let mut cache = NativeCache::new(1 << 20).unwrap();
    cache.compile_table(code_base, &words).unwrap();
    let mut table = MemTable::new();
    table.insert(data_base, data_base, data_base + 0x1000, data.as_ptr() as usize, false);
    let mut st = NativeState::new(code_base, data_base + 0x800);
    st.x[2] = data_base;
    assert_eq!(cache.run_table(&mut st, &mut table, 1000).unwrap(), NExit::Syscall(0));
    assert_eq!(data[0], 0x41);
}
