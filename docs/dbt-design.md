# DBT design: closing the performance gap

Clean-room design for a dynamic binary translation tier in
`runtime/`, written from the ARM64 architecture and this codebase
only. Companion code: `runtime/src/dbt.rs` (tier-1 prototype,
self-contained), tests/benchmarks in `runtime/tests/dbt.rs`.

## Why

The interpreter (`cpu.rs` + `cpu_ext.rs`) pays, per guest
instruction, every time: a checked fetch through `GuestMemory`
(region-cache lookup + bounds check), then a long chain of
mask/compare decode tests, then execution. Hot loops re-pay all of
it. Measured on this VM (x86_64, release): ~60–68M guest insns/s
on a tight ALU loop, ~59M on a word-copy loop. The benchmark we
are chasing publishes 0.9–2.8x *native* speed; an interpreter is
one to two orders of magnitude off native on compute, so
translation is not optional for parity. Syscall/process/filesystem
heavy work is already comparatively cheap here because it exits to
host code — DBT is about the compute between syscalls.

## Host split (the decision everything hangs on)

Two hosts matter:

- **Android device: aarch64.** Guest and host ISA match, so the
  endgame is native code generation: translate a guest block into
  host ARM64 code, run it in-process, exit to the runtime on
  syscall/fault. This is the only route to near-native compute.
  Constraints to design around, verified against Android rules at
  integration time: generated code must live in memory the app may
  execute (no W+X at once on modern Android; the usual pattern is
  write-then-flip-to-RX per code-cache page, or a dual mapping),
  and Play policy treats downloaded-code execution strictly —
  translated code is generated from guest binaries the user
  installed inside the environment, which is the same category as
  a JIT/interpreter the policy contemplates, but this needs a
  deliberate policy check before shipping, not an assumption.
- **This VM and the test machine: x86_64.** No aarch64 codegen is
  possible or useful here. Options were (a) interpreter fallback
  only, (b) x86_64 native codegen, (c) portable IR + threaded-code
  dispatch. **Chosen: (c) now, structured for (native) later.**
  The IR (`Op`) is the seam: the dispatch loop is one backend, an
  aarch64 emitter is another, and x86_64 codegen can be added if
  desktop performance ever matters. (a) alone would leave the
  prototype untestable for speed where we develop; (b) spends the
  budget on a host that is not the product.

Tier-1 result of that choice, measured (release, this VM, 2M-iter
ALU loop, 3 runs): interpreter 63–68M insns/s, translated dispatch
140–146M insns/s, **2.1–2.3x**. Word-copy loop: 59M vs 158M,
2.7x — with the caveat that translated loads/stores there go
through `FlatMem` bounds checks while the interpreter goes
through `GuestMemory`'s region model, so that number flatters
translation until the memory models match. Dispatch is a floor,
not the goal: it removes fetch+decode, but every guest instruction
is still a host match arm. Native emission is what removes that.

## Translation unit and block discovery

- Basic blocks: decode from an entry PC until a control-flow
  instruction (branch, conditional branch, cbz/tbz, indirect
  branch), `svc`, `brk`, an untranslated instruction, a 256-insn
  cap, or a 4 KiB page boundary, whichever comes first. Page
  boundary stops keep invalidation per-page and guarantee a block
  never spans two mappings with different protections.
- Discovery is purely demand-driven (translate on first entry).
  No static scanning: indirect branches, jump tables, and
  dynamically loaded code make static discovery unreliable, and
  demand translation only pays for code that runs.
- Branch targets, ADR/ADRP results, logical-immediate bitmasks,
  and load/store offsets are resolved at translation time; the IR
  carries no encoding left to unpack.
- Chaining: block exit sets `state.pc` and the run loop looks up
  the next block — direct-mapped slot cache first
  (`(pc>>2) & 8191`, tag = start PC), HashMap behind it. The slot
  cache exists because the first benchmark showed a HashMap lookup
  per loop iteration eating the win (1.08x -> 2.1x after). Native
  backend replaces chaining with patched direct jumps between
  emitted blocks plus a lookup stub for indirect targets.

## Instruction coverage (tier 1)

Translated: NOP; MOVN/MOVZ/MOVK; ADD/SUB immediate and shifted
register (with/without flags); AND/ORR/EOR/ANDS shifted register
and immediate; ADR/ADRP; MADD/MSUB; UDIV/SDIV; variable shifts;
CSEL family; LDR/STR unsigned-offset B/H/W/X incl. sign-extending
loads; LDR literal W/X; LDP/STP 64-bit (signed/pre/post); B/BL,
B.cond, CBZ/CBNZ, TBZ/TBNZ, BR/BLR/RET; SVC/BRK as exits.
Roughly 45 instruction forms — the integer core that shell,
coreutils, and compiler inner loops are made of.

Everything else — SIMD/FP (most of `cpu_ext.rs`), atomics,
exclusive loads/stores, system instructions, unscaled/register-
offset load/store forms — decodes to `Op::Fallback` and exits to
the interpreter for exactly one step. Coverage grows by adding
decode arms + IR ops; the fallback contract means partial coverage
is always correct, just slower at the seams. Next tiers by
expected payoff: (1) unscaled/pre/post and register-offset
load/store (stack frames, struct access), (2) extended-register
ADD/SUB and ADC/SBC, (3) scalar FP, (4) AdvSIMD integer ops used
by glibc string/memory routines, (5) atomics/LSE and exclusives
(needed before translated code can run threaded workloads without
constant fallback).

## Memory-check strategy

Translated code never touches host memory directly in tier 1:
every load/store goes through the `GuestMem` trait, so mapping
and protection semantics stay owned by `GuestMemory`. That is
correct and simple, and it is also the dispatch tier's ceiling —
a trait call plus region lookup per access.

For the native backend the plan is a guest arena: reserve one
large host virtual range, map guest regions inside it at their
guest offsets, and let translated accesses be base+offset with
either (a) an explicit range check against the current region
bounds kept in host registers, branching to a slow path, or
(b) guard pages + host fault handling where the platform allows
it. (a) is portable and predictable; start there. Note
`GuestMemory` currently does not enforce read/write/exec
protection on scalar accesses at all (only mapping presence) —
DBT integration is the right moment to add protection bits to
the check, since translated code must not become a way around
them. Instruction fetch for translation likewise goes through
the checked path today; the arena makes fetch a plain read.

## Exits: syscall, fault, fallback, budget

Translated execution stops, with architectural state exact, on:

- `svc` — pc already advanced past it, matching `Cpu::step`'s
  `Step::Syscall` contract; the runtime's existing dispatch
  (clone/execve/wait4/signal handling in `runtime.rs`) runs
  unchanged.
- `brk`, memory fault (pc = faulting instruction), fallback
  (pc = untranslated instruction, raw word included).
- Budget exhaustion — accounting is per guest instruction, same
  units as the interpreter's step budget, so scheduler slices
  (`SLICE_STEPS`, blocked-wait charging) keep their meaning. A
  block that fits the remaining budget is charged once; the
  per-instruction path only runs near slice end so the resumable
  pc is exact.

Signals need no DBT-specific machinery if exits are exact: the
runtime delivers signals between slices at a guest pc, and the
signal frame it builds from `Cpu` state is valid regardless of
which tier produced that state. The one new obligation: a signal
handler address, sigreturn magic pc, or any pc the runtime
invents must simply miss the block cache and fall back/translate
like any other pc — true by construction.

## Cache invalidation and self-modifying code

Three mechanisms, in order of preference:

1. **Write tracking (integration default).** The runtime calls
   `invalidate_range(addr, len)` on guest writes to executable
   pages, `munmap`/`mprotect`, and `clear()` on `execve`. Today
   writes are not tracked by page, so integration adds a
   dirty-page check on the store slow path (or on syscall entry:
   any `write`/`pwrite`/`mmap` family call invalidates its target
   range). JITs inside the guest (V8, HotSpot) write code then
   execute it constantly; invalidation must be cheap and precise
   or those workloads thrash.
2. **Validation on entry** (`validate_on_entry`, implemented):
   re-fetch and compare source words on cache entry. SMC-safe
   with zero runtime cooperation, costs a fetch per block entry.
   Right for correctness testing and for mappings whose writes
   cannot be tracked; wrong as the hot default.
3. **Generation counters** per address space, bumped on exec and
   bulk mapping changes, as a cheap whole-cache flush.

Fork: child gets a deep-copied address space today, so its block
cache must start empty (or be copied with the understanding that
either side's writes invalidate only its own cache — copying is
safe because blocks are immutable and keyed by pc, but the
child's memory diverges; simplest correct choice is empty cache,
retranslate on demand). CLONE_VM threads share memory, so they
must share invalidation: one cache per address space, not per
process, once threading is wired.

## Threading

The runtime is cooperatively scheduled on one host thread today
(`Proc` tree, slice switching), so tier 1 needs no locks: one
`Dbt` per process, used from that process's slices. If guest
threads ever run on real host threads, the block cache becomes
shared mutable state: translation and invalidation need
synchronisation, emitted code needs safe publication (icache
flush on aarch64 after writing code, before executing it), and
guest atomics/futex semantics — currently interpreter/syscall
level — become correctness-critical. That is a deliberate later
step, gated on atomics coverage above.

## Integration (done, tier-1 wiring)

1. `pub mod dbt;` in `lib.rs`; `State` <-> `Cpu` copied in/out per
   DBT segment in `Proc::step_dbt`; `GuestMem` adapter over
   `GuestMemory` in `runtime.rs`. `AIXODIA_NO_DBT=1` forces the
   pure interpreter; `Runtime::set_dbt_enabled` for tests/bench.
2. `Proc::step_self` runs `Dbt::run_counted` for the remaining
   slice budget and charges exactly the instructions executed
   (mid-block exits refund the unexecuted tail; the fallback
   instruction is charged to the one interpreter step that runs
   it). Syscall/brk/fault exits map onto the existing `Step`
   handling, including blocking-syscall pc rewind.
3. Invalidation: execve/load_elf -> replace cache (see below); munmap/mprotect/
   mmap/mremap/brk -> `invalidate_range` on the affected range;
   guest writes to executable pages are recorded by
   `GuestMemory` (exec-range table + dirty-page list, fed by
   translated stores, interpreter stores, and syscall copy-ins)
   and drained into `invalidate_range` — translated stores drain
   immediately, so SMC within the executing block exits to one
   interpreter step and retranslates. Fork -> fresh cache;
   CLONE_VM (threads, vfork) -> shared cache (`Rc<RefCell<Dbt>>`),
   matching the shared address space. `validate_on_entry` remains
   available but off: write tracking made it unnecessary.
4. Differential tests: `runtime/tests/dbt_runtime.rs` (loop
   on/off, fallback-heavy SIMD loop, SMC retranslation, fork).
   Real-rootfs smoke + timings measured on the test machine.
5. Next: widen coverage (unscaled/register-offset load/store
   first), then the aarch64 native backend behind the same IR,
   with code-cache page management and icache maintenance,
   measured against the dispatch tier on-device.

## Risks

- **Correctness drift** between two execution engines. Mitigated
  by the fallback contract (unknown = interpreter), differential
  tests, and keeping NZCV/sp/pc semantics bit-identical; the
  long tail is flag subtleties and sp-vs-xzr encodings, which is
  where review should concentrate.
- **SMC/JIT guests** invalidating faster than translation pays
  back. Mitigation: precise invalidation, block-size caps, and
  eventually a hotness threshold (interpret cold blocks, translate
  only blocks seen N times) if measurements demand it.
- **Android codegen constraints** (W^X, Play policy) could cap
  the native tier; the dispatch tier is the guaranteed floor and
  already buys ~2x on compute loops.
- **Memory-model mismatch**: until arena + protection checks
  land, translated loads/stores pay trait+lookup costs and the
  memcpy-style numbers above overstate the gain.

## Wiring acceptance (2026-12-28, test machine, fresh Debian 13 rootfs)

- `cargo test --release`: 70 passed, 4 ignored (2 bench, 2
  differential fuzz). Fuzz: 200k single-instruction cases across
  every translated class + 20k mixed sequences, DBT vs
  interpreter registers/sp/NZCV/memory identical.
- `rootfs-smoke.sh --basic-only` PASS with DBT on (default).
- Guest timings, same rootfs/binary, DBT off -> on: md5sum 8 MiB
  8.01s -> 4.63s (1.73x, fallback rate 12%); sha256sum 8 MiB
  28.44s -> 25.26s (1.13x, fallback rate 17%, NEON-heavy);
  100x /bin/true spawn 0.07s -> 0.06s. Hashes identical on/off.
  gzip dies with Illegal instruction in both modes (pre-existing
  interpreter gap, not DBT).
- Three wiring bugs found by smoke/fuzz and fixed, each now
  covered: MADD mask swallowed SMADDL/UMADDL (ld.so computed a
  91 TB mmap); logical-immediate rn=31 read as SP instead of XZR
  (bitmask MOV picked up stack bits, symbol lookup failed);
  vfork-shared cache survived execve in place, so the parent
  shell resumed executing the child's blocks at the same PIE
  base (execve now replaces the cache Rc instead of clearing).
  Signal-handler return also needed a stop-PC so dispatch never
  translates the sigreturn magic address.
- Default: ON, `AIXODIA_NO_DBT=1` opts out. Debug envs:
  `AIXODIA_DBT_STATS=1` (aixodia-run prints cache stats),
  `AIXODIA_DBT_LIMIT=<insns>` (disable after N executed, for
  divergence bisection), `AIXODIA_DBT_VALIDATE=1`
  (validate_on_entry), `AIXODIA_DUMP=1` (regs + memory hashes).
