# Native DBT backend (tier-2): design + x86_64 prototype

Clean-room design and measured prototype for translating guest
ARM64 blocks to host machine code, replacing tier-1's
threaded-code dispatch (`dbt.rs`) on hot paths. Code:
`runtime/src/native.rs` (self-contained, zero Cargo deps, raw
Linux syscalls for mmap/mprotect — no libc declarations),
tests/benchmarks in `runtime/tests/native.rs`. Companion to
`docs/dbt-design.md`, whose IR/exit/invalidation contracts this
backend keeps.

## Measured result (prototype, integer core)

Differential-tested against tier-1 (itself fuzz-verified against
the interpreter): 7 tests pass, including 600 random programs
(8–32 insns from 18 encoding families) with identical
registers/SP/PC/NZCV/memory/exit, a single-instruction table
(~40 forms × 5 edge-value sets), fault/fallback/budget exits.

Benchmarks, best of 5, warm cache, compile outside timing:

| loop | interp | tier-1 DBT | native | native/tier-1 |
|---|---|---|---|---|
| ALU (add/eor/subs/b.ne), quiet VM | 96M/s | 154M/s | **1871M/s** | 12.2× |
| rotate (extr/add/eor/and/subs/b.ne), quiet VM | 83M/s | 176M/s | **2229M/s** | 12.6× |
| memcpy (ldr/str post/subs/b.ne), quiet VM | 31M/s | 132M/s | **1812M/s** | 13.7× |
| ALU, test machine loadavg ~137 | 21M/s | 36M/s | **687M/s** | 19.1× |
| rotate, test machine loadavg ~137 | 19M/s | 39M/s | **637M/s** | 16.6× |
| memcpy, test machine loadavg ~137 | 6M/s | 19M/s | **209M/s** | 11.0× |

Caveats: micro-loops with all hot registers pinned are the best
case; absolute rates on the test machine are load-depressed
(~24 runnable tasks per core). Ratios are the signal. Guest
insns/s near 2B on a quiet x86_64 core means ~1–2 host
instructions per guest instruction in these loops — the
dispatch tier's per-insn match arm is simply gone.

What this does **not** fix by itself: spawn/find ratios
(10.8×/24.3× host under load) are dominated by ELF loading,
ld.so relocation, syscall emulation and fork copying, not the
compute between syscalls. Native blocks shrink the compute
share; process/syscall costs need their own work (block
chaining across branches, cheaper fork, syscall fast paths).

## Translation unit

Same discovery as tier-1 (demand-driven, stop at control flow /
page boundary / cap), with one change: the profitable unit is a
block *including its back-edge*. Branches to PCs inside the
compiled range become native jumps, so loops run without
leaving generated code; branches out exit to the dispatcher.
Prototype API takes the word slice from the caller; integration
feeds it tier-1 blocks (extended to include the loop back-edge
where the target is the block start) or `dbt::Op` directly,
dropping the prototype's duplicate decoder.

Budget: charged at taken back-edges by static loop-body
length, exit `Budget` with PC at the loop head; the final
partial pass is charged by the caller from the exit PC (same
refund contract as tier-1). General CFGs (multiple back-edges,
forward skips inside a loop) over/under-charge by the skipped
count — acceptable for slice scheduling, and exact accounting
can be restored with per-edge counters if it ever matters.

## Register allocation

Prototype (x86_64): static frequency count per block; the six
hottest guest registers pin to caller-saved rsi/rdi/r8–r11 for
the block's duration, loaded on entry, stored back on *every*
exit stub, so architectural state is exact whenever Rust
regains control. Temps rax/rcx/rdx; pinned infrastructure:
rbx = &state, r12 = arena host base, r13 = arena guest base,
rbp = budget, r15 = flags (below). SP and cold registers are
memory-backed in the state struct. In-place forms
(`add x0, x0, #1` on a pinned register) emit a single host ALU
op — this is where most of the loop speed comes from.

aarch64 (device) plan, strictly easier: guest and host ISA
match. Pin hot guest registers in callee-saved x19–x27 (9
registers, saved once per segment), state pointer x28, arena
bias x29 (or frame-pointer-free x29 = state, x28 = bias),
temps x9–x15. Guest NZCV *is* host NZCV: condition codes,
carry semantics and flag-setting forms map 1:1, saved/restored
with `mrs/msr nzcv` on segment entry/exit. Most guest integer
instructions emit exactly one host instruction with register
renaming. SIMD/FP: guest v0–v31 map to host v0–v31; load/store
the used subset around a segment, or keep them resident across
segments with a dirty mask (v8–v15 low halves are callee-saved
in AAPCS, the rest must be spilled around any host call — exits
already spill everything).

## Flags (x86_64)

NZCV lives in r15 in x86 layout: SF/ZF/CF from `lahf`, OF from
`seto`, plus an invert bit recording that ARM C = NOT-borrow
after subtract (x86 CF = borrow). Capture is 5 host insns
after each flag-setting op; `b.cond`/`csel`/`ccmp` evaluate
from r15 with `bt`/`setc` combinations; conversion to/from
architectural NZCV happens only on entry/exit. Next
optimisation is lazy flags: when `subs` is immediately followed
by `b.cond` (the loop idiom), emit one host `cmp` + `jcc` and
materialise flags only on the cold exit paths. That removes
~8 host insns per loop iteration in the ALU benchmark. On
aarch64 none of this exists (native NZCV).

## Memory model

Flat arena: one host mapping; guest access =
`host_base + (guest_addr - guest_base)` with an unsigned range
check (`cmp offset, arena_len - size; ja fault`) before every
access. Fault exit reports PC + address with destination
uncommitted and writeback not performed, matching tier-1
(including pair accesses checked as one 2×size range, so no
partial pair stores). Arena length is baked into the block at
compile time; production keeps the limit in a register or uses
guard pages around a reserved multi-GB arena (guest address
space is 48-bit; reserving e.g. 256 GiB of VA and mapping
regions at guest offsets makes the check a single compare
against the reservation, or unnecessary with `PROT_NONE`
guards + a SIGSEGV handler that converts to a guest fault —
the handler route needs care to distinguish guest faults from
runtime bugs, so start with the explicit check).

Protection bits: the arena must eventually enforce guest
R/W/X per region (tier-1 notes `GuestMemory` doesn't on scalar
accesses). With regions mapped inside the arena, host page
protections can mirror guest protections directly — a guest
store to a read-only page faults on the host and converts to a
guest fault. That is both faster and more correct than checks,
once the arena owns the mappings.

## Exits

Per-site stubs, all storing pinned registers + flags + PC +
exit kind/info + remaining budget before `ret`: fallthrough /
branch-out, budget, `svc`, `brk`, fallback (uncovered encoding:
run one interpreter/tier-1 step, re-enter), fault. Signals
need no native-specific machinery for the same reason as
tier-1: exits are architecturally exact, delivery happens
between segments at a guest PC. The one new hazard is a host
signal arriving *during* generated code (e.g. SIGSEGV from a
guard-page fault, or SIGALRM): the handler must not try to
resume generated code with clobbered pinned registers; it
either converts to a guest fault via a pre-registered
exit trampoline (rewrite the signal frame's PC to the stub) or
is blocked during native segments. Prototype blocks host
signals implicitly by not installing handlers; integration
must choose explicitly.

## Code cache, W^X, Android

Prototype: one anonymous mmap, flipped RW to append a block,
icache-flushed, flipped RX to run — never RWX. Safe only
because scheduling is cooperative on one host thread.
Production options, in order: (1) per-page flip with the
executing page never writable; (2) dual mapping of the same
memfd (RW view + RX view), the ART JIT pattern, no flips at
all; (3) W^X with `mprotect` per block batch. Invalidation
(SMC, munmap, mprotect, execve) drops block-table entries
immediately; code bytes are reclaimed on cache clear/reset
(generational reset when full, like tier-1's clear on execve).

Android specifics, **to verify on device before shipping**
(stated from platform knowledge, not measured here): executing
from anonymous mmap flipped to RX is what ART/V8 JITs do and
is generally permitted; executing *files* in app data has been
blocked since Android 10, and Android 14 tightened dynamic
code loading for dlopen'd files — neither should affect
anonymous JIT mappings, but targetSdk/SELinux behaviour must
be confirmed on a real device. Play policy on downloaded-code
execution needs a deliberate check: translated code is
generated in-process from guest binaries the user installed
inside the environment (the JIT category), not downloaded
host code, but that classification is a policy judgement, not
an assumption to ship on. aarch64 code publication needs
`dc cvau` + `dsb ish` + `ic ivau` + `dsb ish` + `isb` per
cache line range; the plumbing is already in `native.rs`
(`flush_icache`), unused until the emitter lands.

## Coverage

Prototype translates the integer core: MOV wide, ADD/SUB
imm/reg/extended (flags or not, sp semantics), logical
imm/reg, ADR/ADRP, MADD/MSUB + long forms (SMADDL/UMADDL/
SMULH/UMULH), UDIV/SDIV (zero and INT_MIN/-1 guarded),
variable shifts, CSEL family, CCMP/CCMN, EXTR, REV/CLZ/CLS,
bitfield (SBFM/BFM/UBFM), single load/store all sizes/signs
(unsigned-imm, unscaled/pre/post imm9, register-offset),
LDP/STP 32/64 + LDPSW, LDR literal, B/BL/B.cond/CBZ/CBNZ/
TBZ/TBNZ/BR/BLR/RET, SVC/BRK exits, hint space as NOP.
Fallback: SIMD/FP (tier-1 already covers; native emission is
mostly 1:1 on aarch64, SSE/AVX mapping work on x86_64),
atomics/exclusives (host lock-prefixed / LSE mapping; needed
before threaded guests run native), RBIT (no single x86 insn),
system instructions. Fallback is per-instruction and exact, so
coverage can grow form by form behind differential tests.

## Integration into `step_dbt` (landed, opt-in)

`AIXODIA_NATIVE=1` enables tier-2 in `Proc::try_native`
(default OFF until Android device W^X verification;
`AIXODIA_NATIVE_HOT` tunes the hotness threshold, default 8
entries). The flat-arena model above cannot cover a real
process (guest addresses span ~2^47: PIE, ld.so, brk, mmap,
stack), so production blocks use **table mode**: a 256-entry
direct-mapped region table (`MemTable`) over the existing
sparse `GuestMemory` regions. Generated code hashes the
address, validates [base, backed_end), computes
host = addr + bias; a miss exits `MemMiss` to Rust, which
inserts the region and re-enters, or falls through to tier-1
for unmapped / sparse-zero-tail / exec-store (SMC) so fault
and invalidation semantics stay exact. Table entries hold raw
host pointers, so the table clears whenever the memory
generation changes (mapping change or backing-store move;
`GuestMemory::generation`). The code cache + hotness counts
are thread-local shared like the tier-1 pool, so blocks
survive fork/exec for spawn reuse and are adopted only after
every source word validates against the current address
space (re-validated when memory id/generation changes).
Invalidation hooks (dirty exec pages, munmap/mprotect/mmap/
mremap/brk) forward to the native cache alongside tier-1.
Blocks starting with an uncovered instruction are declined
permanently; mid-block fallback exits to tier-1 with exact
state. Budget: back-edge charges exact, final partial pass
estimated from exit PC (slice scheduling magnitude).

Still required before default-on: Android device W^X/policy
verification, aarch64 differential fuzz on device, SIMD/FP
and atomics coverage (currently fallback).

## Original integration plan into `step_dbt`

1. Declare `pub mod native;` in `lib.rs`; delete the prototype
   decoder, consume `dbt::Op` (one decode, three backends:
   interpreter, dispatch, native).
2. Arena: reserve the guest address space once per process;
   map ELF/brk/mmap regions inside it at guest offsets;
   `GuestMemory` becomes the bookkeeping layer over arena
   mappings (protections mirrored to host pages).
3. `Proc::step_dbt`: if a native block exists for PC and the
   arena matches, run it; on `Branch` look up/translate the
   next block (chain: patch the exit stub to jump directly to
   the next block's entry once known, with a lookup stub for
   indirect targets); on `Fallback` run one tier-1/interpreter
   step; `Syscall`/`Brk`/`Fault`/`Budget` map onto existing
   `Step` handling unchanged. `AIXODIA_NO_NATIVE=1` gate,
   default off until device-verified, then on with tier-1 as
   the guaranteed floor.
4. Invalidation hooks already exist (dirty exec pages,
   munmap/mprotect/mmap/mremap/brk, execve clear): forward
   them to `NativeCache::invalidate_range` alongside tier-1.
   Fork: fresh cache (or copy block table; code is immutable
   and PC-keyed, but arena differs — fresh is simplest).
   CLONE_VM: shared cache, matching the shared address space.
5. Hotness threshold: interpret/dispatch cold blocks, compile
   native only after N entries, so short-lived code (ld.so
   init, shell builtins) doesn't pay emission cost. Measure N
   on apt/python/node workloads.
6. aarch64 emitter behind the same `Op` seam; differential
   fuzz on device vs interpreter; only then default-on.

## Honest assessment

- Ceiling: ALU/rotate/memcpy loops at 12–19× tier-1 measured;
  on aarch64 with 1:1 emission and native NZCV, compute loops
  should approach 0.3–1× native guest speed (register
  pressure and bounds checks are the tax). Syscall/process/IO
  bound work gains little; overall workload speedup will be
  far below the micro-loop ratios (Amdahl: apt is xz +
  syscalls + process spawn).
- Hardest parts, in order: (1) arena + protection semantics
  replacing `GuestMemory` without breaking fork/mmap/shared
  mappings; (2) Android W^X/policy verification on device;
  (3) SMC/JIT guests (V8) invalidating faster than emission
  pays — needs the hotness threshold and precise invalidation;
  (4) atomics/memory ordering once guest threads run on real
  host threads (today cooperative, so ordering is free);
  (5) FP/SIMD exactness (NaN payloads, rounding modes, FPCR)
  on x86_64 — mostly moot on aarch64 where it is 1:1.
- The prototype proves the mechanism and the speed on x86_64.
  The product host is aarch64, where every hard part of this
  prototype (flags, register pressure, SIMD) gets easier and
  the remaining risks are platform/policy, not translation.
