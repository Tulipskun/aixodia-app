use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::cpu::{Cpu, Step};
use crate::dbt::{Dbt, Exit as DbtExit, GuestMem, State as DbtState, Stats as DbtStats};
use crate::elf::{build_stack, load_elf64, ElfError};
use crate::memory::GuestMemory;
use crate::native::{Exit as NativeExit, MemTable, NativeCache, NativeState};
use crate::procfs::ProcInfo;
use crate::syscall::{dispatch, SigState, SysOutcome, WOULD_BLOCK};
use crate::tty::SIGCHLD;
use crate::vfs::Vfs;

#[derive(Debug, PartialEq, Eq)]
pub enum RunResult {
    Exited(i32),
    StepLimit,
    Fault(String),
}

// aarch64 syscall numbers handled by the process loop itself
const SYS_READ: u64 = 63;
const SYS_RT_SIGRETURN: u64 = 139;
const SYS_CLONE: u64 = 220;
const SYS_EXECVE: u64 = 221;
const SYS_WAIT4: u64 = 260;
const SYS_KILL: u64 = 129;
const SYS_TKILL: u64 = 130;
const SYS_TGKILL: u64 = 131;
const SYS_RT_SIGSUSPEND: u64 = 133;
const SYS_NANOSLEEP: u64 = 101;
const SYS_CLOCK_NANOSLEEP: u64 = 115;
const SYS_SETPGID: u64 = 154;
const SYS_GETPGID: u64 = 155;
const SYS_GETITIMER: u64 = 102;
const SYS_SETITIMER: u64 = 103;
const SYS_TIMER_CREATE: u64 = 107;
const SYS_TIMER_GETTIME: u64 = 108;
const SYS_TIMER_GETOVERRUN: u64 = 109;
const SYS_TIMER_SETTIME: u64 = 110;
const SYS_TIMER_DELETE: u64 = 111;
const SYS_CLONE3: u64 = 435;
const SYS_GETPPID: u64 = 173;
const SYS_SETSID: u64 = 157;
const SYS_GETSID: u64 = 156;

const SIGKILL: i32 = 9;
const SIGCONT: i32 = 18;
const SIGSTOP: i32 = 19;
/// Signals whose default action stops the process (SIGSTOP, SIGTSTP,
/// SIGTTIN, SIGTTOU) instead of terminating it.
fn is_stop_signal(sig: i32) -> bool {
    matches!(sig, 19 | 20 | 21 | 22)
}

/// Return address planted in x30 when the guest installed no SA_RESTORER
/// trampoline: a plain `ret` from the handler lands here and the loop
/// restores the interrupted context from the signal frame instead of
/// fetching an instruction. Never a mapped guest address.
const SIGRETURN_MAGIC: u64 = 0x0000_5349_4752_4554;

/// aarch64 rt_sigframe layout: siginfo_t (128) + ucontext_t, whose
/// sigcontext holds fault_address, regs[31], sp, pc, pstate and the
/// 4096-byte FPSIMD reserved area; then the kernel's fp/lr pair.
const SIGFRAME_SIZE: u64 = 4688;
const SIGFRAME_UC: u64 = 128;
const SIGFRAME_SIGMASK: u64 = SIGFRAME_UC + 40;
const SIGFRAME_REGS: u64 = SIGFRAME_UC + 176;
const SIGFRAME_SP: u64 = SIGFRAME_UC + 424;
const SIGFRAME_PC: u64 = SIGFRAME_UC + 432;
const SIGFRAME_PSTATE: u64 = SIGFRAME_UC + 440;

/// Instructions one process may run before the scheduler switches. A
/// parent busy-polling (ppoll with a zero timeout, a spin on a pipe)
/// must not starve the child it is waiting for.
const SLICE_STEPS: usize = 100_000;

/// Scheduler slice in guest instructions, overridable for
/// measurement (AIXODIA_SLICE). Smaller slices cut wakeup latency
/// between cooperatively scheduled processes; larger slices cut
/// per-slice scheduler/segment overhead. Go builds (many threads
/// and compile subprocesses) are the workload that cares.
fn slice_steps() -> usize {
    static SLICE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SLICE.get_or_init(|| {
        std::env::var("AIXODIA_SLICE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v >= 1_000)
            .unwrap_or(SLICE_STEPS)
    })
}
/// Budget charged for one 1 ms host wait when every process is blocked
/// (network data or a poll timeout still in flight). Bounds how long a
/// single run() call sleeps: a 200k-step Android slice waits at most
/// 2 ms, while a multi-billion-step CLI run waits for real I/O.
const BLOCKED_WAIT_CHARGE: usize = 100_000;

const ECHILD: i64 = -10;
const WAIT_BLOCK: i64 = i64::MIN + 1;
const ENOENT: i64 = -2;
const ENOEXEC: i64 = -8;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

static NEXT_PID: AtomicI32 = AtomicI32::new(2);

/// Host-side half of a delivered signal frame: the FPSIMD registers and
/// blocked mask the guest frame layout has no room we model for.
struct SavedSignal {
    v: [u128; 32],
    blocked: u64,
    frame_sp: u64,
    on_altstack: bool,
}

struct PosixTimer {
    id: i32,
    sig: i32,
    deadline: Option<std::time::Instant>,
    interval: std::time::Duration,
}

/// GuestMem adapter over the real address space. Faults report the
/// access address; mapping/protection semantics stay GuestMemory's
/// (which, like the interpreter path, checks mapping presence).
struct DbtMem<'a>(&'a mut GuestMemory);

impl GuestMem for DbtMem<'_> {
    fn read(&mut self, addr: u64, size: u8) -> Result<u64, DbtExit> {
        let r = match size {
            1 => self.0.read_u8(addr).map(u64::from),
            2 => self.0.read_u16(addr).map(u64::from),
            4 => self.0.read_u32(addr).map(u64::from),
            _ => self.0.read_u64(addr),
        };
        r.map_err(|_| DbtExit::Fault(addr))
    }
    fn write(&mut self, addr: u64, size: u8, val: u64) -> Result<(), DbtExit> {
        let r = match size {
            1 => self.0.write_u8(addr, val as u8),
            2 => self.0.write_u16(addr, val as u16),
            4 => self.0.write_u32(addr, val as u32),
            _ => self.0.write_u64(addr, val),
        };
        r.map_err(|_| DbtExit::Fault(addr))
    }
    fn words_match(&mut self, addr: u64, words: &[u32]) -> Result<bool, DbtExit> {
        self.0
            .words_equal(addr, words)
            .map_err(|_| DbtExit::FetchFault(addr))
    }
    fn drain_code_writes(&mut self) -> Vec<(u64, u64)> {
        self.0
            .take_dirty_exec_pages()
            .into_iter()
            .map(|page| (page, crate::memory::PAGE_SIZE))
            .collect()
    }
}

/// AIXODIA_PROFILE=1 wall-time accounting for the spawn path:
/// where host time goes across execve / clone / syscall dispatch /
/// DBT segments (translation is accounted in dbt::Stats). Off by
/// default; counters are thread-local like the shared DBT pool.
#[derive(Default, Clone, Copy, Debug)]
pub struct Profile {
    pub execve_n: u64,
    pub execve_ns: u64,
    pub clone_n: u64,
    pub clone_ns: u64,
    pub syscall_n: u64,
    pub syscall_ns: u64,
    pub dbt_segment_n: u64,
    pub dbt_segment_ns: u64,
    pub dbt_insns: u64,
    pub slices: u64,
    pub blocked_slices: u64,
    pub budget_slices: u64,
    pub skipped_slices: u64,
    pub host_sleep_n: u64,
}

thread_local! {
    static PROFILE: RefCell<Profile> = const { RefCell::new(Profile {
        execve_n: 0, execve_ns: 0, clone_n: 0, clone_ns: 0,
        syscall_n: 0, syscall_ns: 0, dbt_segment_n: 0,
        dbt_segment_ns: 0, dbt_insns: 0, slices: 0,
        blocked_slices: 0, budget_slices: 0, skipped_slices: 0, host_sleep_n: 0,
    }) };
}

pub fn profile() -> Profile {
    PROFILE.with(|p| *p.borrow())
}

thread_local! {
    static SYSCALL_PROFILE: RefCell<[(u64, u64); 512]> =
        const { RefCell::new([(0, 0); 512]) };
}

/// Top dispatched syscalls by wall time: (nr, count, ns).
pub fn syscall_profile_top(n: usize) -> Vec<(u64, u64, u64)> {
    SYSCALL_PROFILE.with(|p| {
        let p = p.borrow();
        let mut v: Vec<(u64, u64, u64)> = p
            .iter()
            .enumerate()
            .filter(|(_, (count, _))| *count > 0)
            .map(|(nr, (count, ns))| (nr as u64, *count, *ns))
            .collect();
        v.sort_by_key(|(_, _, ns)| std::cmp::Reverse(*ns));
        v.truncate(n);
        v
    })
}

fn profile_add(f: impl FnOnce(&mut Profile)) {
    if crate::dbt::profiling_enabled() {
        PROFILE.with(|p| f(&mut p.borrow_mut()));
    }
}

/// Cache of execve target / ELF interpreter bytes, validated by
/// (mtime, size) on every use. Spawning /bin/true re-read the
/// same 68 KiB binary and ~200 KiB ld.so from the host page
/// cache on every exec; the bytes are immutable between package
/// updates, and an update changes mtime/size. Thread-local like
/// the shared DBT pool. Scripts are not cached (small, and the
/// #! loop re-reads through this same path only for binaries
/// once the interpreter is resolved -- caching them too is
/// still correct under mtime validation, so no special case).
fn read_exec_file(host: &std::path::Path) -> Option<Rc<Vec<u8>>> {
    use std::os::unix::fs::MetadataExt;
    thread_local! {
        static CACHE: RefCell<std::collections::HashMap<
            std::path::PathBuf,
            (i64, i64, u64, Rc<Vec<u8>>),
        >> = RefCell::new(std::collections::HashMap::new());
    }
    let meta = std::fs::metadata(host).ok()?;
    let key = (meta.mtime(), meta.mtime_nsec(), meta.size());
    if let Some(hit) = CACHE.with(|c| {
        c.borrow()
            .get(host)
            .filter(|(m, n, sz, _)| (*m, *n, *sz) == key)
            .map(|(_, _, _, d)| Rc::clone(d))
    }) {
        return Some(hit);
    }
    let data = Rc::new(std::fs::read(host).ok()?);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 64 {
            c.clear();
        }
        c.insert(host.to_path_buf(), (key.0, key.1, key.2, Rc::clone(&data)));
    });
    Some(data)
}

/// Native DBT (tier-2) gate: opt-in only until Android device
/// W^X is verified. AIXODIA_NATIVE=1 enables; default OFF.
fn native_enabled_by_env() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(std::env::var("AIXODIA_NATIVE").as_deref(), Ok("1") | Ok("true"))
    })
}

fn native_hot_threshold() -> u32 {
    static HOT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *HOT.get_or_init(|| {
        std::env::var("AIXODIA_NATIVE_HOT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8)
    })
}

/// Shared native code cache + hotness counts, thread-local like
/// the tier-1 shared pool: blocks survive fork/exec (spawn reuse)
/// and are adopted only after every source word validates
/// against the current address space. `validated` records the
/// (memory id, generation) a block was last validated for, so
/// steady-state entry skips re-validation until mappings change.
struct NativeShared {
    cache: NativeCache,
    hot: std::collections::HashMap<u64, u32>,
    declined: std::collections::HashSet<u64>,
    validated: std::collections::HashMap<u64, u64>,
    pub segments: u64,
    pub insns: u64,
    pub misses: u64,
    pub fallbacks: u64,
}

thread_local! {
    static NATIVE: RefCell<Option<NativeShared>> = const { RefCell::new(None) };
    /// Set when the native code cache allocation failed (e.g. W^X
    /// denied at 4 MiB despite a passing probe): native tier stays
    /// disabled for this thread and tier-1 DBT keeps running.
    static NATIVE_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn native_invalidate(addr: u64, len: u64) {
    if !native_enabled_by_env() {
        return;
    }
    NATIVE.with(|n| {
        if let Some(sh) = n.borrow_mut().as_mut() {
            sh.cache.invalidate_range(addr, len);
            sh.validated.retain(|&pc, _| pc < addr || pc >= addr.saturating_add(len));
        }
    });
}

/// (segments, insns, mem misses, fallbacks, compiled blocks)
pub fn native_stats() -> (u64, u64, u64, u64, usize) {
    NATIVE.with(|n| match &*n.borrow() {
        Some(sh) => (sh.segments, sh.insns, sh.misses, sh.fallbacks, sh.cache.cached_blocks()),
        None => (0, 0, 0, 0, 0),
    })
}

fn dbt_enabled_by_env() -> bool {
    // AIXODIA_NO_DBT=1 (any value except 0/false) forces the pure
    // interpreter, for differential debugging and benchmarking.
    match std::env::var("AIXODIA_NO_DBT") {
        Ok(v) => v == "0" || v.eq_ignore_ascii_case("false"),
        Err(_) => true,
    }
}

/// One guest process: cpu + memory + vfs + signal state + its children.
/// Registry entry for kill/wait translation across pid namespaces.
#[derive(Clone)]
pub struct KnownProc {
    /// Process group as internal leader pid.
    pub pgid: i32,
    pub sid: i32,
    /// (pid namespace id, pid there) initial..own.
    pub chain: Vec<(u64, i32)>,
    pub kuid: u32,
    pub euid: u32,
    pub ns_tid: i32,
    pub pid_ns_id: u64,
}

pub struct Proc {
    /// Internal unique id (tree identity), not a guest pid.
    pub pid: i32,
    pub ppid: i32,
    /// Guest-visible ids in this process's pid namespace.
    pub ns_pid: i32,
    pub ns_tid: i32,
    pub ns_ppid: i32,
    pub pid_chain: Vec<(u64, i32)>,
    /// Session id as internal leader pid.
    pub sid: i32,
    pub exe: String,
    pub argv: Vec<String>,
    pub environ: Vec<String>,
    pub start_ticks: u64,
    pub cpu: Cpu,
    pub mem: GuestMemory,
    /// Tier-1 translation cache for this address space. Shared
    /// (Rc) across CLONE_VM threads/vfork, which share the memory
    /// the blocks were translated from; a forked child gets a
    /// fresh cache because its deep-copied memory diverges.
    dbt: Rc<RefCell<Dbt>>,
    dbt_enabled: bool,
    /// Native DBT region table for this address space; cleared
    /// whenever (mem id, generation) changes.
    native_table: MemTable,
    native_table_key: (u64, u64),
    native_last_miss: Option<(u64, u64, bool)>,
    pub vfs: Vfs,
    pub sigs: SigState,
    pub pending_signals: VecDeque<i32>,
    pub children: Vec<Proc>,
    /// Encoded wait status once exited (exit code << 8, or killing signal).
    pub wait_status: Option<i32>,
    sig_frames: Vec<SavedSignal>,
    /// CLONE_CHILD_CLEARTID address: zeroed on exit so a joining
    /// thread's futex wait on the tid word can complete.
    clear_tid: Option<u64>,
    /// CLONE_THREAD thread: dies with its thread group, unlike a
    /// forked child which is orphaned and keeps running.
    is_thread: bool,
    /// Process group id: clone inherits, setpgid moves. kill(-pgid)
    /// and wait4(-pgid) match on it.
    pub pgid: i32,
    /// Stopped by SIGSTOP/SIGTSTP/SIGTTIN/SIGTTOU: the scheduler
    /// skips it until SIGCONT (or SIGKILL). stop_sig is what
    /// wait4(WUNTRACED) reports; stop_notified tracks that the
    /// parent already got its SIGCHLD for this stop, stop_reported
    /// that a WUNTRACED wait already consumed the status.
    stopped: bool,
    stop_sig: i32,
    stop_notified: bool,
    stop_reported: bool,
    /// rt_sigsuspend state: the blocked mask to restore when the
    /// suspend returns, and whether a handler/terminating signal
    /// was delivered while suspended (the return is then -EINTR
    /// after the handler completes). dash's `wait` builtin is
    /// exactly this loop: block SIGCHLD, sigsuspend with it
    /// unblocked, reap in the SIGCHLD handler.
    sigsuspend_restore: Option<u64>,
    sigsuspend_woken: bool,
    /// nanosleep/clock_nanosleep state: host deadline, guest rem
    /// pointer for the remaining time on interruption, and whether
    /// a handler ran during the sleep (return -EINTR).
    sleep_until: Option<std::time::Instant>,
    sleep_rem_ptr: u64,
    sleep_interrupted: bool,
    /// Signals addressed outside this process's subtree (a child
    /// killing its parent or a sibling): the tree is owned by the
    /// root, so kill() drops them here and the root drains the
    /// mailbox into the matching process. known_pids is the
    /// shared registry kill() checks for ESRCH.
    signal_mailbox:
        std::rc::Rc<std::cell::RefCell<VecDeque<(i32, i32, i32, u64)>>>,
    known_pids:
        std::rc::Rc<std::cell::RefCell<std::collections::HashMap<i32, KnownProc>>>,
    /// Interval timers (ITIMER_REAL/VIRTUAL/PROF): deadline and
    /// repeat interval. Expiry queues SIGALRM/SIGVTALRM/SIGPROF.
    /// coreutils timeout and alarm() live on ITIMER_REAL.
    itimers: [Option<(std::time::Instant, std::time::Duration)>; 3],
    /// POSIX timers from timer_create: signal on expiry.
    posix_timers: Vec<PosixTimer>,
    /// CLONE_VFORK child that has not exec'd or exited yet. It
    /// shares the parent's address space, so the kernel suspends
    /// the parent until the child execs or exits; dash spawns
    /// every external command this way. Running the parent first
    /// let it reuse the stack and heap the child was still
    /// standing on, faulting the child and smashing the parent's
    /// stack canary when it resumed.
    vfork_pending: bool,
    /// Blocked-retry backoff: consecutive Blocked slices and how
    /// many scheduler rounds to skip before retrying. Go build
    /// had 158k blocked slices in 45s (futex/wait4/nanosleep/
    /// epoll retries) against 6.5k budget slices; retrying every
    /// blocked thread every round starved the compile workers.
    /// Capped at 4 ms: at the old 16 ms cap a futex wakeup sat
    /// unread for up to 16 ms, which Go's note-based scheduler
    /// pays on every goroutine handoff.
    blocked_streak: u32,
    blocked_until: Option<std::time::Instant>,
}

struct CloneArgs {
    flags: u64,
    stack: u64,
    parent_tid: u64,
    tls: u64,
    child_tid: u64,
    set_tid: Vec<i32>,
}

impl Proc {
    pub fn new(rootfs: PathBuf) -> Self {
        Self {
            pid: 1,
            ppid: 0,
            ns_pid: 1,
            ns_tid: 1,
            ns_ppid: 0,
            pid_chain: vec![(4026531836, 1)],
            sid: 1,
            exe: "/bin/sh".to_string(),
            argv: Vec::new(),
            environ: Vec::new(),
            start_ticks: 0,
            cpu: Cpu::default(),
            mem: GuestMemory::new(),
            dbt: Rc::new(RefCell::new(Dbt::new())),
            dbt_enabled: dbt_enabled_by_env(),
            native_table: MemTable::new(),
            native_table_key: (0, 0),
            native_last_miss: None,
            vfs: Vfs::new(rootfs),
            sigs: SigState::default(),
            pending_signals: VecDeque::new(),
            children: Vec::new(),
            wait_status: None,
            sig_frames: Vec::new(),
            clear_tid: None,
            is_thread: false,
            vfork_pending: false,
            blocked_streak: 0,
            blocked_until: None,
            pgid: 1,
            stopped: false,
            stop_sig: 0,
            stop_notified: false,
            stop_reported: false,
            sigsuspend_restore: None,
            sigsuspend_woken: false,
            sleep_until: None,
            sleep_rem_ptr: 0,
            sleep_interrupted: false,
            signal_mailbox: std::rc::Rc::new(std::cell::RefCell::new(VecDeque::new())),
            known_pids: std::rc::Rc::new(std::cell::RefCell::new(
                [(
                    1,
                    KnownProc {
                        pgid: 1,
                        sid: 1,
                        chain: vec![(4026531836, 1)],
                        kuid: 0,
                        euid: 0,
                        ns_tid: 1,
                        pid_ns_id: 4026531836,
                    },
                )]
                .into_iter()
                .collect(),
            )),
            itimers: [None, None, None],
            posix_timers: Vec::new(),
        }
    }

    pub fn load_elf(&mut self, data: &[u8], argv: &[&str], envp: &[&str]) -> Result<(), ElfError> {
        self.dbt = Rc::new(RefCell::new(Dbt::new()));
        let pie_base = 0x0055_5555_5540_0000;
        let mut img = load_elf64(&mut self.mem, data, pie_base)?;
        let mut start_pc = img.entry;
        if let Some(interp_path) = img.interp.clone() {
            let host = self.vfs.resolve_follow(-100, &interp_path);
            if let Ok(interp_bytes) = std::fs::read(&host) {
                let interp_base = 0x0040_0080_0000;
                let interp_img = load_elf64(&mut self.mem, &interp_bytes, interp_base)?;
                img.interp_base = interp_base;
                start_pc = interp_img.entry;
            }
        }
        let sp = build_stack(&mut self.mem, &img, argv, envp, &[0x42; 16]);
        self.cpu = Cpu::new(start_pc, sp);
        self.argv = argv.iter().map(|a| a.to_string()).collect();
        self.environ = envp.iter().map(|e| e.to_string()).collect();
        if let Some(a0) = argv.first() {
            if a0.starts_with('/') {
                self.exe = a0.to_string();
            }
        }
        Ok(())
    }

    pub fn queue_signal(&mut self, sig: i32) {
        self.pending_signals.push_back(sig);
    }

    pub fn set_winsize(&mut self, cols: u16, rows: u16) {
        if self.vfs.tty.winsize_cols != cols || self.vfs.tty.winsize_rows != rows {
            self.vfs.tty.winsize_cols = cols;
            self.vfs.tty.winsize_rows = rows;
            self.pending_signals.push_back(crate::tty::SIGWINCH);
        }
    }

    fn drain_vfs_signals(&mut self) {
        while let Some(sig) = self.vfs.pending_signals.pop_front() {
            self.pending_signals.push_back(sig);
        }
    }

    /// Deliver the first unblocked pending signal. Returns Some(result)
    /// when the default action terminates the process.
    fn deliver_signal(&mut self) -> Option<RunResult> {
        self.drain_vfs_signals();
        // Blocked signals covered by a signalfd mask are dequeued
        // by reading the fd, not delivered: move them to the
        // signalfd queue (libuv's uv_signal path). Unblocked
        // signals keep normal delivery even if a signalfd exists.
        let sf_mask = self.vfs.signalfd_masks();
        if sf_mask != 0 {
            let mut i = 0;
            while i < self.pending_signals.len() {
                let sig = self.pending_signals[i];
                if sig >= 1
                    && sig <= 64
                    && (sf_mask >> (sig - 1)) & 1 == 1
                    && self.sigs.is_blocked(sig)
                    && sig != SIGKILL
                    && sig != SIGSTOP
                {
                    self.pending_signals.remove(i);
                    self.vfs.queue_signalfd(sig);
                } else {
                    i += 1;
                }
            }
        }
        // SIGKILL/SIGSTOP cannot be blocked. A stopped process only
        // takes SIGKILL/SIGCONT; everything else stays pending
        // until it is continued, as in the kernel.
        let pos = self.pending_signals.iter().position(|&s| {
            (s == SIGKILL || s == SIGSTOP || !self.sigs.is_blocked(s))
                && (!self.stopped || s == SIGKILL || s == SIGCONT)
        })?;
        let sig = self.pending_signals.remove(pos)?;
        // SIGKILL/SIGSTOP cannot be caught or ignored either.
        let handler = if sig == SIGKILL || sig == SIGSTOP {
            SIG_DFL
        } else {
            self.sigs.handler_of(sig)
        };
        // A signal that runs a handler, stops, or terminates wakes
        // rt_sigsuspend (-EINTR after the handler) and interrupts
        // nanosleep. Ignored and default-ignore signals do neither:
        // the kernel discards them without waking the sleeper.
        let wakes = handler != SIG_IGN
            && !(handler == SIG_DFL && matches!(sig, 17 | 23 | 28))
            && !(handler == SIG_DFL && sig == SIGCONT && !self.stopped);
        if wakes {
            if self.sigsuspend_restore.is_some() {
                self.sigsuspend_woken = true;
            }
            if self.sleep_until.is_some() {
                self.sleep_interrupted = true;
            }
            if self.sigs.poll_wait.is_some() {
                self.sigs.poll_interrupted = true;
            }
        }
        if sig == SIGCONT {
            // Continued before any handler runs, stopped or not.
            self.stopped = false;
            self.stop_notified = false;
            self.stop_reported = false;
        }
        match handler {
            SIG_IGN => None,
            SIG_DFL => match sig {
                // Default-ignore signals (SIGCHLD/SIGURG/SIGWINCH)
                // and SIGCONT on a running process.
                17 | 23 | 28 | SIGCONT => None,
                s if is_stop_signal(s) => {
                    self.stopped = true;
                    self.stop_sig = s;
                    self.stop_notified = false;
                    self.stop_reported = false;
                    None
                }
                _ => {
                    self.wait_status = Some(sig);
                    Some(RunResult::Exited(128 + sig))
                }
            },
            h => {
                // Kernel-style delivery: the whole interrupted context
                // goes into an rt_sigframe on the guest stack and
                // sigreturn restores it. Anything less corrupts the
                // interrupted code — the old delivery overwrote x0 with
                // the signum, so a SIGCHLD arriving just after wait4
                // destroyed wait4's return value and dash/apt read every
                // child exit status as 255.
                let action = self.sigs.handlers.get(&sig).copied().unwrap_or_default();
                // SA_ONSTACK: run the handler on the thread's
                // alternate signal stack (Go's gsignal stack)
                // unless already on it.
                const SA_ONSTACK: u64 = 0x0800_0000;
                let use_altstack = action.flags & SA_ONSTACK != 0
                    && !self.sigs.on_altstack
                    && self.sigs.altstack.is_some();
                let stack_top = if use_altstack {
                    let (base, size) = self.sigs.altstack.unwrap();
                    base + size
                } else {
                    self.cpu.sp
                };
                let frame_sp = (stack_top.wrapping_sub(SIGFRAME_SIZE)) & !15;
                let pstate = ((self.cpu.pstate.n as u64) << 31)
                    | ((self.cpu.pstate.z as u64) << 30)
                    | ((self.cpu.pstate.c as u64) << 29)
                    | ((self.cpu.pstate.v as u64) << 28);
                let mut frame = vec![0u8; SIGFRAME_SIZE as usize];
                let put = |frame: &mut [u8], off: u64, v: u64| {
                    frame[off as usize..off as usize + 8].copy_from_slice(&v.to_le_bytes());
                };
                // siginfo_t: si_signo, si_errno, si_code.
                frame[0..4].copy_from_slice(&sig.to_le_bytes());
                // ucontext uc_stack: the alternate stack in use,
                // or SS_DISABLE when there is none.
                if let Some((base, size)) = self.sigs.altstack {
                    put(&mut frame, SIGFRAME_UC + 16, base);
                    let ss_flags: i32 = if use_altstack { 1 } else { 0 };
                    frame[(SIGFRAME_UC + 24) as usize..(SIGFRAME_UC + 28) as usize]
                        .copy_from_slice(&ss_flags.to_le_bytes());
                    put(&mut frame, SIGFRAME_UC + 32, size);
                } else {
                    frame[(SIGFRAME_UC + 24) as usize..(SIGFRAME_UC + 28) as usize]
                        .copy_from_slice(&2i32.to_le_bytes());
                }
                put(&mut frame, SIGFRAME_SIGMASK, self.sigs.blocked);
                for (i, x) in self.cpu.x.iter().enumerate() {
                    put(&mut frame, SIGFRAME_REGS + (i as u64) * 8, *x);
                }
                put(&mut frame, SIGFRAME_SP, self.cpu.sp);
                put(&mut frame, SIGFRAME_PC, self.cpu.pc);
                put(&mut frame, SIGFRAME_PSTATE, pstate);
                if self.mem.write_bytes(frame_sp, &frame).is_err() {
                    // No stack to deliver on: the kernel kills the
                    // process with SIGSEGV in this situation.
                    self.wait_status = Some(11);
                    return Some(RunResult::Exited(128 + 11));
                }
                self.sig_frames.push(SavedSignal {
                    v: self.cpu.v,
                    blocked: self.sigs.blocked,
                    frame_sp,
                    on_altstack: self.sigs.on_altstack,
                });
                if use_altstack {
                    self.sigs.on_altstack = true;
                }
                // The signal (and the handler's sa_mask) stay blocked
                // for the handler's duration unless SA_NODEFER.
                const SA_NODEFER: u64 = 0x4000_0000;
                self.sigs.blocked |= action.mask;
                if action.flags & SA_NODEFER == 0 && (1..=64).contains(&sig) {
                    self.sigs.blocked |= 1u64 << (sig - 1);
                }
                if std::env::var_os("AIXODIA_TRACE").is_some() {
                    eprintln!(
                        "[signal] pid={} sig={sig} handler={h:#x} restorer={:#x} interrupted_pc={:#x} frame_sp={frame_sp:#x}",
                        self.pid, action.restorer, self.cpu.pc
                    );
                }
                self.cpu.wx(0, sig as u64, true);
                self.cpu.wx(1, frame_sp, true);
                self.cpu.wx(2, frame_sp + SIGFRAME_UC, true);
                // arm64 has no SA_RESTORER requirement — the kernel
                // plants its VDSO sigreturn trampoline in lr — so
                // glibc leaves the restorer field uninitialised. Only
                // honour it when SA_RESTORER is actually set; otherwise
                // the handler's `ret` lands on our magic address.
                const SA_RESTORER: u64 = 0x0400_0000;
                self.cpu.x[30] = if action.flags & SA_RESTORER != 0 && action.restorer != 0 {
                    action.restorer
                } else {
                    SIGRETURN_MAGIC
                };
                self.cpu.sp = frame_sp;
                self.cpu.pc = h;
                None
            }
        }
    }

    /// rt_sigreturn: restore the context deliver_signal framed. The
    /// guest frame is authoritative for the integer registers, sp and
    /// pc (a handler may legitimately rewrite them); the FPSIMD
    /// registers and blocked mask come from the host-side half.
    fn restore_signal_frame(&mut self) -> bool {
        let Some(saved) = self.sig_frames.pop() else {
            return false;
        };
        let frame_sp = saved.frame_sp;
        let get = |mem: &GuestMemory, off: u64| mem.read_u64(frame_sp + off).unwrap_or(0);
        for i in 0..31 {
            self.cpu.x[i] = get(&self.mem, SIGFRAME_REGS + (i as u64) * 8);
        }
        self.cpu.sp = get(&self.mem, SIGFRAME_SP);
        self.cpu.pc = get(&self.mem, SIGFRAME_PC);
        let pstate = get(&self.mem, SIGFRAME_PSTATE);
        self.cpu.pstate.n = pstate & (1 << 31) != 0;
        self.cpu.pstate.z = pstate & (1 << 30) != 0;
        self.cpu.pstate.c = pstate & (1 << 29) != 0;
        self.cpu.pstate.v = pstate & (1 << 28) != 0;
        self.cpu.v = saved.v;
        self.sigs.blocked = saved.blocked;
        self.sigs.on_altstack = saved.on_altstack;
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!(
                "[sigreturn] pid={} resume_pc={:#x} sp={:#x} x0={:#x}",
                self.pid, self.cpu.pc, self.cpu.sp, self.cpu.x[0]
            );
        }
        true
    }

    fn do_clone(&mut self) -> i64 {
        // aarch64 clone(flags, stack, parent_tid, tls, child_tid)
        let args = CloneArgs {
            flags: self.cpu.rx(0),
            stack: self.cpu.rx(1),
            parent_tid: self.cpu.rx(2),
            tls: self.cpu.rx(3),
            child_tid: self.cpu.rx(4),
            set_tid: Vec::new(),
        };
        self.clone_with(args)
    }

    /// clone3(struct clone_args*, size): the modern spelling
    /// container runtimes use, including set_tid for choosing the
    /// pid in a new pid namespace.
    fn do_clone3(&mut self) -> i64 {
        let ptr = self.cpu.rx(0);
        let size = self.cpu.rx(1);
        if size < 64 {
            return -22; // EINVAL
        }
        let rd = |off: u64| self.mem.read_u64(ptr + off).unwrap_or(0);
        // struct clone_args: flags, pidfd, child_tid, parent_tid,
        // exit_signal, stack, stack_size, tls, set_tid,
        // set_tid_size, cgroup
        let flags = rd(0);
        let child_tid = rd(16);
        let parent_tid = rd(24);
        let stack = rd(40);
        let stack_size = rd(48);
        let tls = rd(56);
        let mut set_tid = Vec::new();
        if size >= 80 {
            let set_tid_ptr = rd(64);
            let set_tid_size = rd(72);
            for i in 0..set_tid_size.min(8) {
                if let Ok(v) = self.mem.read_u32(set_tid_ptr + i * 4) {
                    set_tid.push(v as i32);
                }
            }
        }
        // clone3 stack is the base; the child sp is base+size.
        let child_stack = if stack != 0 { stack + stack_size } else { 0 };
        // Translate to clone flag conventions clone_with expects:
        // SETTLS is implied by a nonzero tls in clone3.
        let flags = if tls != 0 { flags | 0x0008_0000 } else { flags };
        self.clone_with(CloneArgs {
            flags,
            stack: child_stack,
            parent_tid,
            tls,
            child_tid,
            set_tid,
        })
    }

    fn clone_with(&mut self, args: CloneArgs) -> i64 {
        use crate::namespace::{
            CgroupNs, IpcNs, NetNs, PidNs, UserNs, CLONE_FS, CLONE_NEWCGROUP, CLONE_NEWIPC,
            CLONE_NEWNET, CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWTIME, CLONE_NEWUSER,
            CLONE_NEWUTS, CLONE_THREAD, NS_FLAGS,
        };
        let flags = args.flags;
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[clone] pid={} ns_pid={} flags={:#x} stack={:#x} pc={:#x}", self.pid, self.ns_pid, flags, args.stack, self.cpu.pc);
        }
        // Namespace flag combinations Linux rejects.
        if flags & CLONE_NEWUSER != 0 && flags & (CLONE_THREAD | CLONE_FS) != 0 {
            return -22;
        }
        if flags & CLONE_NEWPID != 0 && flags & CLONE_THREAD != 0 {
            return -22;
        }
        if flags & CLONE_NEWNS != 0 && flags & CLONE_FS != 0 {
            return -22;
        }
        // Creating namespaces (other than user, which is
        // unprivileged and grants the caps for the rest) needs
        // CAP_SYS_ADMIN in the current user namespace.
        if flags & NS_FLAGS & !CLONE_NEWUSER != 0
            && flags & CLONE_NEWUSER == 0
            && !self.sigs.has_cap(crate::namespace::CAP_SYS_ADMIN)
        {
            return -1; // EPERM
        }
        // cgroup pids.max: clone fails EAGAIN at the limit.
        if let Some(max) = self.vfs.ns.cgroup.limits.borrow().pids_max {
            if self.known_pids.borrow().len() as u64 >= max {
                return -11; // EAGAIN
            }
        }
        let is_thread = flags & CLONE_THREAD != 0;
        let mut child_cpu = self.cpu.clone();
        child_cpu.wx(0, 0, true);
        if args.stack != 0 {
            child_cpu.sp = args.stack;
        }
        if flags & 0x0008_0000 != 0 {
            // aarch64 clone argument order is flags, stack,
            // parent_tid, tls, child_tid -- tls is x3 and
            // child_tid x4, the reverse of x86_64. Taking tls
            // from x4 pointed TPIDR at the tid field, so every
            // pthread TLS access read garbage and clear_tid
            // zeroed the TLS base instead of waking the joiner.
            child_cpu.tpidr_el0 = args.tls;
        }
        let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);

        // Child namespace bundle: inherit, then replace per flag.
        let mut child_vfs = self.vfs.fork_child();
        let mut child_sigs = self.sigs.fork_clone();
        if is_thread {
            // A new thread starts with no alternate stack (Go sets
            // one per thread); fork inherits it via fork_clone.
            child_sigs.altstack = None;
            child_sigs.on_altstack = false;
        }
        if flags & CLONE_NEWUSER != 0 {
            child_vfs.ns.user = UserNs::new_child(&self.vfs.ns.user, self.sigs.uid);
            child_sigs.enter_user_ns();
        }
        if flags & CLONE_NEWNS != 0 {
            let cloned = child_vfs.kernel.borrow().unshare_clone();
            child_vfs.kernel = Rc::new(RefCell::new(cloned));
        }
        if flags & CLONE_NEWUTS != 0 {
            child_vfs.ns.uts = child_vfs.ns.uts.new_child();
        }
        if flags & CLONE_NEWIPC != 0 {
            child_vfs.ns.ipc = IpcNs::new_isolated();
        }
        if flags & CLONE_NEWNET != 0 {
            child_vfs.ns.net = NetNs::new_isolated();
        }
        if flags & CLONE_NEWCGROUP != 0 {
            child_vfs.ns.cgroup = CgroupNs::new_isolated();
        }
        if flags & CLONE_NEWTIME != 0 {
            child_vfs.ns.time = self.vfs.ns.time_children.new_child();
            child_vfs.ns.time_children = Rc::clone(&child_vfs.ns.time);
        } else {
            child_vfs.ns.time = Rc::clone(&self.vfs.ns.time_children);
            child_vfs.ns.time_children = Rc::clone(&child_vfs.ns.time);
        }

        // Pid allocation: a pid in every ancestor namespace of the
        // child's pid namespace. clone3 set_tid may pin the
        // innermost levels (set_tid[0] is the pid in the new
        // namespace when CLONE_NEWPID, levels counted outward).
        let child_pid_ns = if flags & CLONE_NEWPID != 0 {
            PidNs::new_child(&self.vfs.ns.pid_children)
        } else {
            Rc::clone(&self.vfs.ns.pid_children)
        };
        child_vfs.ns.pid = Rc::clone(&child_pid_ns);
        child_vfs.ns.pid_children = Rc::clone(&child_pid_ns);
        let ancestry = child_pid_ns.ancestry();
        let mut chain: Vec<(u64, i32)> = Vec::new();
        for (level, ns) in ancestry.iter().enumerate() {
            // set_tid is ordered innermost-first.
            let from_inside = ancestry.len() - 1 - level;
            let allocated = if is_thread && level == ancestry.len() - 1 {
                // Thread: tgid stays the leader's ns pid; the tid
                // is allocated separately below.
                self.ns_pid
            } else if let Some(&wanted) = args.set_tid.get(from_inside) {
                if wanted > 0 {
                    wanted
                } else {
                    ns.alloc()
                }
            } else {
                ns.alloc()
            };
            chain.push((ns.id, allocated));
        }
        let child_ns_pid = chain.last().map(|(_, p)| *p).unwrap_or(pid);
        let child_ns_tid = if is_thread {
            child_pid_ns.alloc()
        } else {
            child_ns_pid
        };
        // Pid the parent sees: the child's pid in the parent's
        // namespace (present in the chain as an ancestor level).
        let parent_view_pid = chain
            .iter()
            .find(|(id, _)| *id == self.vfs.ns.pid.id)
            .map(|(_, p)| *p)
            .unwrap_or(child_ns_pid);
        let child_ns_ppid = if flags & CLONE_NEWPID != 0 {
            0 // parent is outside the new namespace
        } else {
            self.ns_pid
        };

        let mut child = Proc {
            pid,
            ppid: self.pid,
            ns_pid: child_ns_pid,
            ns_tid: child_ns_tid,
            ns_ppid: child_ns_ppid,
            pid_chain: chain.clone(),
            sid: self.sid,
            exe: self.exe.clone(),
            argv: self.argv.clone(),
            environ: self.environ.clone(),
            start_ticks: self.vfs.uptime_ticks(),
            cpu: child_cpu,
            // CLONE_VM threads share the address space; plain fork
            // gets a deep copy.
            mem: if flags & 0x0000_0100 != 0 {
                self.mem.share()
            } else {
                self.mem.clone()
            },
            dbt: if flags & 0x0000_0100 != 0 {
                Rc::clone(&self.dbt)
            } else {
                Rc::new(RefCell::new(Dbt::new()))
            },
            dbt_enabled: self.dbt_enabled,
            native_table: MemTable::new(),
            native_table_key: (0, 0),
            native_last_miss: None,
            vfs: child_vfs,
            sigs: child_sigs,
            pending_signals: VecDeque::new(),
            children: Vec::new(),
            wait_status: None,
            sig_frames: Vec::new(),
            clear_tid: if flags & 0x0020_0000 != 0 && args.child_tid != 0 {
                Some(args.child_tid)
            } else {
                None
            },
            // CLONE_THREAD, not CLONE_VM: vfork shares the address
            // space too but is a child process, not a thread, and
            // must not be group-killed or reaped as one.
            is_thread,
            vfork_pending: flags & 0x0000_4000 != 0,
            blocked_streak: 0,
            blocked_until: None,
            pgid: self.pgid,
            stopped: false,
            stop_sig: 0,
            stop_notified: false,
            stop_reported: false,
            sigsuspend_restore: None,
            sigsuspend_woken: false,
            sleep_until: None,
            sleep_rem_ptr: 0,
            sleep_interrupted: false,
            signal_mailbox: self.signal_mailbox.clone(),
            known_pids: self.known_pids.clone(),
            // Interval/POSIX timers are not inherited across fork.
            itimers: [None, None, None],
            posix_timers: Vec::new(),
        };
        self.known_pids.borrow_mut().insert(
            pid,
            KnownProc {
                pgid: self.pgid,
                sid: self.sid,
                chain,
                kuid: child.sigs.uid,
                euid: child.sigs.euid,
                ns_tid: child_ns_tid,
                pid_ns_id: child_pid_ns.id,
            },
        );
        if flags & 0x0010_0000 != 0 && args.parent_tid != 0 {
            let _ = self.mem.write_u32(args.parent_tid, parent_view_pid as u32);
        }
        if flags & 0x0100_0000 != 0 && args.child_tid != 0 {
            let _ = child.mem.write_u32(args.child_tid, child_ns_tid as u32);
        }
        self.children.push(child);
        parent_view_pid as i64
    }

    fn read_strv(&self, ptr: u64) -> Vec<String> {
        let mut out = Vec::new();
        if ptr == 0 {
            return out;
        }
        for i in 0..256u64 {
            match self.mem.read_u64(ptr + i * 8) {
                Ok(0) | Err(_) => break,
                Ok(p) => match self.mem.read_cstring(p, 4096) {
                    Ok(b) => out.push(String::from_utf8_lossy(&b).into_owned()),
                    Err(_) => break,
                },
            }
        }
        out
    }

    fn do_execve(&mut self) -> i64 {
        let path_ptr = self.cpu.rx(0);
        let argv_ptr = self.cpu.rx(1);
        let envp_ptr = self.cpu.rx(2);
        let path = match self.mem.read_cstring(path_ptr, 4096) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(_) => return -14, // EFAULT
        };
        let mut argv = self.read_strv(argv_ptr);
        let envp = self.read_strv(envp_ptr);
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!(
                "[execve] pid={} path={} argv={:?} envp={:?}",
                self.pid, path, argv, envp
            );
        }
        // Relative paths resolve against the process cwd, and a
        // #! script re-execs through its interpreter (dpkg runs
        // maintainer scripts exactly this way); the kernel passes
        // [interpreter, optional-arg, script-path, original args...].
        let mut path = path;
        let mut data = Rc::new(Vec::new());
        for _ in 0..4 {
            let host = self.vfs.resolve_follow(-100, &path);
            data = match read_exec_file(&host) {
                Some(d) => d,
                None => return ENOENT,
            };
            if !data.starts_with(b"#!") {
                break;
            }
            let line_end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
            let line = String::from_utf8_lossy(&data[2..line_end]).into_owned();
            let mut parts = line.splitn(2, |c: char| c.is_whitespace());
            let interp = parts.next().unwrap_or("").trim().to_string();
            if interp.is_empty() {
                return ENOEXEC;
            }
            let mut new_argv = vec![interp.clone()];
            if let Some(arg) = parts.next().map(str::trim).filter(|a| !a.is_empty()) {
                new_argv.push(arg.to_string());
            }
            new_argv.push(path.clone());
            new_argv.extend(argv.iter().skip(1).cloned());
            argv = new_argv;
            path = interp;
        }
        if data.starts_with(b"#!") {
            return ENOEXEC; // interpreter loop
        }
        // execve replaces the address space; pid, fds and children survive.
        let mut fresh = GuestMemory::new();
        let pie_base = 0x0055_5555_5540_0000;
        let img = match load_elf64(&mut fresh, &data, pie_base) {
            Ok(i) => i,
            Err(_) => return ENOEXEC,
        };
        let mut img = img;
        let mut start_pc = img.entry;
        if let Some(interp_path) = img.interp.clone() {
            let ihost = self.vfs.resolve_follow(-100, &interp_path);
            match read_exec_file(&ihost)
                .ok_or(())
                .and_then(|b| load_elf64(&mut fresh, &b, 0x0040_0080_0000).map_err(|_| ()))
            {
                Ok(interp_img) => {
                    img.interp_base = 0x0040_0080_0000;
                    start_pc = interp_img.entry;
                }
                Err(_) => return ENOENT,
            }
        }
        let argv_refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        let envp_refs: Vec<&str> = envp.iter().map(|s| s.as_str()).collect();
        let sp = build_stack(&mut fresh, &img, &argv_refs, &envp_refs, &[0x42; 16]);
        self.exe = if path.starts_with('/') {
            path.clone()
        } else {
            crate::procfs::normalize_guest_path(&self.vfs.getcwd(), &path)
        };
        self.argv = argv.clone();
        self.environ = envp.clone();
        // Exec drops the old address space: flush MAP_SHARED
        // file mappings before replacing it.
        self.mem.flush_all_shared();
        self.mem = fresh;
        // New image, new code at the same addresses: replace the
        // cache, do not clear it in place. A vfork child shares
        // the cache with its suspended parent; clearing in place
        // and then translating the child's image (ls at the same
        // PIE base as dash) left the parent executing the child's
        // blocks at dash PCs when it resumed.
        self.dbt = Rc::new(RefCell::new(Dbt::new()));
        self.cpu = Cpu::new(start_pc, sp);
        self.sigs.on_exec();
        // Credential/capability transition on exec: setuid/setgid
        // file bits apply unless no_new_privs or a nosuid mount;
        // permitted becomes (inheritable & bounding) | ambient,
        // with the root special case (euid or ruid namespace-root
        // gets the bounding set, effective if euid is root).
        // Ambient is cleared by a privileged exec.
        {
            use std::os::unix::fs::MetadataExt;
            let host = self.vfs.resolve_follow(-100, &path);
            let meta = std::fs::metadata(&host).ok();
            let nosuid = self
                .vfs
                .kernel
                .borrow()
                .mounts
                .resolve(&self.exe)
                .is_some_and(|(m, _)| m.flags & crate::procfs::MS_NOSUID != 0);
            let mut privileged = false;
            if !self.sigs.no_new_privs && !nosuid {
                if let Some(m) = &meta {
                    if m.mode() & 0o4000 != 0 {
                        self.sigs.euid = m.uid();
                        self.sigs.suid = m.uid();
                        self.sigs.fsuid = m.uid();
                        privileged = true;
                    }
                    if m.mode() & 0o2000 != 0 {
                        self.sigs.egid = m.gid();
                        self.sigs.sgid = m.gid();
                        self.sigs.fsgid = m.gid();
                        privileged = true;
                    }
                }
            }
            if privileged {
                self.sigs.cap_amb = 0;
            }
            let euid_root = self.vfs.ns.user.uid_out(self.sigs.euid) == 0;
            let ruid_root = self.vfs.ns.user.uid_out(self.sigs.uid) == 0;
            let mut permitted = (self.sigs.cap_inh & self.sigs.cap_bnd) | self.sigs.cap_amb;
            if euid_root || ruid_root {
                permitted |= self.sigs.cap_bnd;
            }
            self.sigs.cap_prm = permitted & crate::namespace::CAP_FULL;
            self.sigs.cap_eff = if euid_root {
                self.sigs.cap_prm
            } else {
                self.sigs.cap_amb
            };
            if let Some(k) = self.known_pids.borrow_mut().get_mut(&self.pid) {
                k.kuid = self.sigs.uid;
                k.euid = self.sigs.euid;
            }
        }
        self.vfs.close_cloexec();
        self.pending_signals.clear();
        self.sig_frames.clear();
        self.sigsuspend_restore = None;
        self.sigsuspend_woken = false;
        self.sleep_until = None;
        self.sleep_interrupted = false;
        self.itimers = [None, None, None];
        self.posix_timers.clear();
        // The new image has its own address space now: release a
        // vfork parent suspended on this child.
        self.vfork_pending = false;
        0 // unreachable on success: the new image runs from its entry
    }

    /// This process's pgid/sid in its own pid namespace: the
    /// leader's pid there, or its own pid when the leader lives
    /// outside the namespace.
    fn ns_pgid(&self) -> i32 {
        self.known_pids
            .borrow()
            .get(&self.pgid)
            .and_then(|k| {
                k.chain
                    .iter()
                    .find(|(id, _)| *id == self.vfs.ns.pid.id)
                    .map(|(_, p)| *p)
            })
            .unwrap_or(self.ns_pid)
    }
    fn ns_sid(&self) -> i32 {
        self.known_pids
            .borrow()
            .get(&self.sid)
            .and_then(|k| {
                k.chain
                    .iter()
                    .find(|(id, _)| *id == self.vfs.ns.pid.id)
                    .map(|(_, p)| *p)
            })
            .unwrap_or(self.ns_pid)
    }
    fn pid_in_my_ns(&self, chain: &[(u64, i32)]) -> Option<i32> {
        chain
            .iter()
            .find(|(id, _)| *id == self.vfs.ns.pid.id)
            .map(|(_, p)| *p)
    }
    fn internal_for_ns_pid(&self, ns_pid: i32) -> Option<i32> {
        if ns_pid == self.ns_pid {
            return Some(self.pid);
        }
        self.known_pids
            .borrow()
            .iter()
            .find(|(_, k)| {
                self.pid_in_my_ns(&k.chain) == Some(ns_pid)
                    || (k.pid_ns_id == self.vfs.ns.pid.id && k.ns_tid == ns_pid)
            })
            .map(|(internal, _)| *internal)
    }

    fn do_wait4(&mut self) -> i64 {
        let want_pid = self.cpu.rx(0) as i32;
        let status_ptr = self.cpu.rx(1);
        let options = self.cpu.rx(2) as i32;
        const WNOHANG: i32 = 1;
        const WUNTRACED: i32 = 2;
        // want_pid is in our pid namespace: >0 that child, -1 any
        // child, 0 any child in our process group, <-1 any child
        // in group -want_pid (group named by its leader's pid in
        // our namespace).
        let my_ns = self.vfs.ns.pid.id;
        let want_pgid_internal = if want_pid < -1 {
            self.internal_for_ns_pid(-want_pid)
        } else {
            None
        };
        let matches = |c: &Proc| match want_pid {
            -1 => true,
            0 => c.pgid == self.pgid,
            p if p < -1 => Some(c.pgid) == want_pgid_internal,
            p => c
                .pid_chain
                .iter()
                .any(|(id, pid)| *id == my_ns && *pid == p),
        };
        if !self.children.iter().any(&matches) {
            return ECHILD;
        }
        // A stopped child is reported once per stop to a WUNTRACED
        // wait, without reaping it: status (stopsig << 8) | 0x7f.
        if options & WUNTRACED != 0 {
            if let Some(child) = self
                .children
                .iter_mut()
                .find(|c| matches(c) && c.stopped && !c.stop_reported)
            {
                child.stop_reported = true;
                let status = (child.stop_sig << 8) | 0x7f;
                if status_ptr != 0
                    && self.mem.write_u32(status_ptr, status as u32).is_err()
                {
                    return -14;
                }
                let view = child
                    .pid_chain
                    .iter()
                    .find(|(id, _)| *id == my_ns)
                    .map(|(_, p)| *p)
                    .unwrap_or(child.ns_pid);
                return view as i64;
            }
        }
        // Reap any exited matching child, not just the first: the
        // old first-match pick blocked forever when an earlier
        // sibling was still running and a later one had exited.
        let Some(idx) = self
            .children
            .iter()
            .position(|c| matches(c) && c.wait_status.is_some())
        else {
            if options & WNOHANG != 0 {
                return 0;
            }
            // Cooperative scheduler: let the runtime run the children and
            // suspend the parent at its wait4 svc.
            return WAIT_BLOCK;
        };
        let child = self.children.remove(idx);
        self.known_pids.borrow_mut().remove(&child.pid);
        self.vfs.forget_process(child.pid);
        let status = child.wait_status.unwrap_or(0);
        self.vfs.stdout_buf.extend_from_slice(&child.vfs.stdout_buf);
        self.vfs.stderr_buf.extend_from_slice(&child.vfs.stderr_buf);
        // SIGCHLD was queued when the child exited, not here: queueing
        // it after the reap delivered it on top of wait4's return.
        // wait4's status is an int (4 bytes), not a long: writing 8
        // overwrote the 4 bytes after the caller's local and smashed
        // apt's stack canary.
        if status_ptr != 0
            && self.mem.write_u32(status_ptr, status as u32).is_err()
        {
            return -14;
        }
        self.pid_in_my_ns(&child.pid_chain).unwrap_or(child.ns_pid) as i64
    }

    /// Queue a signal for delivery at the top of the next slice.
    /// Delivery (handler frame, stop, terminate, ignore) is
    /// deliver_signal's job; queueing here instead of killing
    /// outright is what lets a child's SIGTERM trap run.
    fn send_signal(&mut self, sig: i32) {
        if sig != 0 {
            self.pending_signals.push_back(sig);
        }
    }

    /// kill(2) over the process tree rooted here. target >0: that
    /// pid; 0: our process group; -1: every process we may signal;
    /// <-1: group -target. Returns 0 if anything matched, -ESRCH
    /// otherwise. Threads share their leader's pid namespace here:
    /// a tid target matches the thread child with that pid.
    fn do_kill(&mut self, target: i32, sig: i32) -> i64 {
        if !(0..=64).contains(&sig) {
            return -22; // EINVAL
        }
        // Translate the target from our pid namespace to internal
        // ids: >0 a pid, <-1 a process group named by its
        // leader's pid here, 0 our group, -1 everyone visible.
        let (internal_target, internal_pgid) = if target > 0 {
            match self.internal_for_ns_pid(target) {
                Some(internal) => (internal, 0),
                None => return -3, // ESRCH: not visible from here
            }
        } else if target < -1 {
            match self.internal_for_ns_pid(-target) {
                Some(leader) => (target, leader),
                None => return -3,
            }
        } else {
            (target, self.pgid)
        };
        // Permission: sender euid/uid must match target uid/euid,
        // or CAP_KILL in the target's user namespace (approximated
        // by effective CAP_KILL here). Group/everyone kills skip
        // processes we may not signal, as on Linux.
        if target > 0 {
            let target_creds = self
                .known_pids
                .borrow()
                .get(&internal_target)
                .map(|k| (k.kuid, k.euid));
            if let Some((kuid, euid)) = target_creds {
                let allowed = self.sigs.has_cap(crate::namespace::CAP_KILL)
                    || self.sigs.euid == kuid
                    || self.sigs.euid == euid
                    || self.sigs.uid == kuid
                    || self.sigs.uid == euid;
                if !allowed {
                    return -1; // EPERM
                }
            }
        }
        fn walk(proc: &mut Proc, target: i32, sig: i32, self_pgid: i32) -> bool {
            let hit = match target {
                -1 => true,
                0 => proc.pgid == self_pgid,
                p if p < -1 => proc.pgid == self_pgid,
                p => proc.pid == p,
            };
            let mut found = hit;
            if hit && proc.wait_status.is_none() && sig != 0 {
                // Pid namespace init is protected: signals from
                // inside its namespace are only delivered when it
                // installed a handler (SIGKILL/SIGSTOP included).
                let is_ns_init = proc.ns_pid == 1 && !proc.vfs.ns.pid.is_initial();
                if !is_ns_init || proc.sigs.handler_of(sig) != 0 {
                    proc.send_signal(sig);
                }
            }
            for child in proc.children.iter_mut() {
                if walk(child, target, sig, self_pgid) {
                    found = true;
                }
            }
            found
        }
        if target > 0 && walk(self, internal_target, sig, self.pgid) {
            return 0;
        }
        if target < -1
            && !self
                .known_pids
                .borrow()
                .values()
                .any(|k| k.pgid == internal_pgid)
        {
            return -3; // ESRCH
        }
        // Outside our subtree (parent, sibling, group, everyone):
        // the root routes it from the mailbox. Targets are
        // internal ids by now.
        let mailbox_target = if target > 0 { internal_target } else { target };
        self.signal_mailbox
            .borrow_mut()
            .push_back((mailbox_target, sig, internal_pgid, self.vfs.ns.pid.id));
        0
    }

    /// Route mailbox signals into this tree. Called at slice top;
    /// only the root's walk covers every process, other processes
    /// leave unmatched entries for it.
    fn drain_signal_mailbox(&mut self) {
        if self.signal_mailbox.borrow().is_empty() {
            return;
        }
        let entries: Vec<(i32, i32, i32, u64)> =
            self.signal_mailbox.borrow_mut().drain(..).collect();
        fn walk(
            proc: &mut Proc,
            target: i32,
            sig: i32,
            root_pgid: i32,
            sender_ns: u64,
        ) -> bool {
            let hit = match target {
                // kill(-1) reaches only processes visible from the
                // sender's pid namespace.
                -1 => proc.pid_chain.iter().any(|(id, _)| *id == sender_ns),
                0 => proc.pgid == root_pgid,
                p if p < -1 => proc.pgid == -p,
                p => proc.pid == p,
            };
            let mut found = hit;
            if hit && proc.wait_status.is_none() && sig != 0 {
                let is_ns_init = proc.ns_pid == 1 && !proc.vfs.ns.pid.is_initial();
                if !is_ns_init || proc.sigs.handler_of(sig) != 0 {
                    proc.send_signal(sig);
                }
            }
            for child in proc.children.iter_mut() {
                if walk(child, target, sig, root_pgid, sender_ns) {
                    found = true;
                }
            }
            found
        }
        for (target, sig, sender_pgid, sender_ns) in entries {
            if !walk(self, target, sig, sender_pgid, sender_ns) {
                self.signal_mailbox
                    .borrow_mut()
                    .push_back((target, sig, sender_pgid, sender_ns));
            }
        }
    }

    /// rt_sigsuspend(mask, sigsetsize): atomically install mask and
    /// suspend until a handler/terminating signal is delivered,
    /// then restore the old mask and return -EINTR. Returns
    /// Sched::Block to yield, Sched::Redeliver when a deliverable
    /// signal is already pending (loop top delivers it, handler
    /// runs, sigreturn lands back on the svc, and the woken flag
    /// turns the re-entry into the -EINTR return), or
    /// Sched::Return(ret) to complete the syscall.
    fn do_sigsuspend(&mut self) -> Sched {
        if self.sigsuspend_restore.is_some() {
            if self.sigsuspend_woken {
                self.sigs.blocked = self.sigsuspend_restore.take().unwrap();
                self.sigsuspend_woken = false;
                return Sched::Return(-4); // EINTR
            }
            // Still suspended; a deliverable pending signal gets
            // delivered by the loop top on the next pass.
            if self.has_deliverable_signal() {
                return Sched::Redeliver;
            }
            return Sched::Block;
        }
        let mask_ptr = self.cpu.rx(0);
        let size = self.cpu.rx(1);
        if size != 8 {
            return Sched::Return(-22); // EINVAL: kernel sigset is 8 bytes
        }
        let Ok(mask) = self.mem.read_u64(mask_ptr) else {
            return Sched::Return(-14); // EFAULT
        };
        self.sigsuspend_restore = Some(self.sigs.blocked);
        self.sigsuspend_woken = false;
        // SIGKILL/SIGSTOP bits in the mask are ignored by the kernel.
        self.sigs.blocked = mask & !((1u64 << (SIGKILL - 1)) | (1u64 << (SIGSTOP - 1)));
        if self.has_deliverable_signal() {
            Sched::Redeliver
        } else {
            Sched::Block
        }
    }

    fn has_deliverable_signal(&self) -> bool {
        self.pending_signals.iter().any(|&s| {
            (s == SIGKILL || s == SIGSTOP || !self.sigs.is_blocked(s))
                && (!self.stopped || s == SIGKILL || s == SIGCONT)
        }) || !self.vfs.pending_signals.is_empty()
    }

    /// nanosleep(req, rem) / clock_nanosleep(clockid, flags, req,
    /// rem): really wait on the host clock. The old dispatch
    /// returned 0 instantly, so `sleep 0.2` never slept (and the
    /// binary faulted on FCCMP before even reaching here). A
    /// handler delivered during the sleep returns -EINTR with the
    /// remaining time in rem, as POSIX requires.
    fn do_nanosleep(&mut self, clock_nanosleep: bool) -> Sched {
        if let Some(until) = self.sleep_until {
            let now = std::time::Instant::now();
            if self.sleep_interrupted {
                let rem = until.saturating_duration_since(now);
                if self.sleep_rem_ptr != 0 {
                    let _ = self.mem.write_u64(self.sleep_rem_ptr, rem.as_secs());
                    let _ = self
                        .mem
                        .write_u64(self.sleep_rem_ptr + 8, rem.subsec_nanos() as u64);
                }
                self.sleep_until = None;
                self.sleep_interrupted = false;
                return Sched::Return(-4); // EINTR
            }
            if now >= until {
                self.sleep_until = None;
                return Sched::Return(0);
            }
            if self.has_deliverable_signal() {
                return Sched::Redeliver;
            }
            return Sched::Block;
        }
        let (req_ptr, rem_ptr, abstime, clockid) = if clock_nanosleep {
            (
                self.cpu.rx(2),
                self.cpu.rx(3),
                self.cpu.rx(1) & 1 != 0, // TIMER_ABSTIME
                self.cpu.rx(0) as i32,
            )
        } else {
            (self.cpu.rx(0), self.cpu.rx(1), false, 1)
        };
        let (Ok(sec), Ok(nsec)) = (
            self.mem.read_u64(req_ptr).map(|v| v as i64),
            self.mem.read_u64(req_ptr + 8).map(|v| v as i64),
        ) else {
            return Sched::Return(-14); // EFAULT
        };
        if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
            return Sched::Return(-22); // EINVAL
        }
        let req = std::time::Duration::new(sec as u64, nsec as u32);
        let dur = if abstime {
            // Absolute deadline on the named clock; guest
            // clock_gettime reads the same host clocks.
            req.saturating_sub(crate::syscall::host_clock_duration(clockid))
        } else {
            req
        };
        if dur.is_zero() {
            return Sched::Return(0);
        }
        self.sleep_until = Some(std::time::Instant::now() + dur);
        self.sleep_rem_ptr = rem_ptr;
        self.sleep_interrupted = false;
        Sched::Block
    }

    /// Queue signals for expired interval/POSIX timers. Checked
    /// from the slice loop, so a process blocked in wait4,
    /// sigsuspend, nanosleep or ppoll still gets its SIGALRM.
    fn check_timers(&mut self) {
        let now = std::time::Instant::now();
        const ITIMER_SIGS: [i32; 3] = [14, 26, 27]; // ALRM/VTALRM/PROF
        for (i, slot) in self.itimers.iter_mut().enumerate() {
            if let Some((deadline, interval)) = *slot {
                if now >= deadline {
                    self.pending_signals.push_back(ITIMER_SIGS[i]);
                    *slot = if interval.is_zero() {
                        None
                    } else {
                        Some((now + interval, interval))
                    };
                }
            }
        }
        for timer in self.posix_timers.iter_mut() {
            if let Some(deadline) = timer.deadline {
                if now >= deadline {
                    if timer.sig != 0 {
                        self.pending_signals.push_back(timer.sig);
                    }
                    timer.deadline = if timer.interval.is_zero() {
                        None
                    } else {
                        Some(now + timer.interval)
                    };
                }
            }
        }
    }

    fn read_itimerval(&self, ptr: u64) -> Option<(std::time::Duration, std::time::Duration)> {
        let isec = self.mem.read_u64(ptr).ok()? as i64;
        let iusec = self.mem.read_u64(ptr + 8).ok()? as i64;
        let vsec = self.mem.read_u64(ptr + 16).ok()? as i64;
        let vusec = self.mem.read_u64(ptr + 24).ok()? as i64;
        if isec < 0 || vsec < 0 || !(0..1_000_000).contains(&iusec)
            || !(0..1_000_000).contains(&vusec)
        {
            return None;
        }
        Some((
            std::time::Duration::new(isec as u64, (iusec * 1000) as u32),
            std::time::Duration::new(vsec as u64, (vusec * 1000) as u32),
        ))
    }

    fn write_itimerval(&mut self, ptr: u64, which: usize) {
        let (interval, remaining) = match self.itimers[which] {
            Some((deadline, interval)) => (
                interval,
                deadline.saturating_duration_since(std::time::Instant::now()),
            ),
            None => (std::time::Duration::ZERO, std::time::Duration::ZERO),
        };
        let _ = self.mem.write_u64(ptr, interval.as_secs());
        let _ = self.mem.write_u64(ptr + 8, interval.subsec_micros() as u64);
        let _ = self.mem.write_u64(ptr + 16, remaining.as_secs());
        let _ = self.mem.write_u64(ptr + 24, remaining.subsec_micros() as u64);
    }

    /// getitimer/setitimer. Virtual/prof timers are approximated
    /// with wall time; ITIMER_REAL is exact.
    fn do_itimer(&mut self, set: bool) -> i64 {
        let which = self.cpu.rx(0) as usize;
        if which > 2 {
            return -22; // EINVAL
        }
        if set {
            let new_ptr = self.cpu.rx(1);
            let old_ptr = self.cpu.rx(2);
            if old_ptr != 0 {
                self.write_itimerval(old_ptr, which);
            }
            if new_ptr == 0 {
                return -14; // EFAULT
            }
            let Some((interval, value)) = self.read_itimerval(new_ptr) else {
                return -22;
            };
            self.itimers[which] = if value.is_zero() {
                None
            } else {
                Some((std::time::Instant::now() + value, interval))
            };
            0
        } else {
            let ptr = self.cpu.rx(1);
            if ptr == 0 {
                return -14;
            }
            self.write_itimerval(ptr, which);
            0
        }
    }

    fn write_itimerspec(
        &mut self,
        ptr: u64,
        interval: std::time::Duration,
        remaining: std::time::Duration,
    ) {
        let _ = self.mem.write_u64(ptr, interval.as_secs());
        let _ = self.mem.write_u64(ptr + 8, interval.subsec_nanos() as u64);
        let _ = self.mem.write_u64(ptr + 16, remaining.as_secs());
        let _ = self.mem.write_u64(ptr + 24, remaining.subsec_nanos() as u64);
    }

    /// timer_create/gettime/getoverrun/settime/delete with
    /// SIGEV_SIGNAL delivery (the default is SIGALRM).
    fn do_posix_timer(&mut self, nr: u64) -> i64 {
        match nr {
            SYS_TIMER_CREATE => {
                let sevp = self.cpu.rx(1);
                let id_ptr = self.cpu.rx(2);
                let sig = if sevp == 0 {
                    14 // SIGALRM default
                } else {
                    let signo = self.mem.read_u32(sevp + 8).unwrap_or(14) as i32;
                    let notify = self.mem.read_u32(sevp + 12).unwrap_or(0) as i32;
                    if notify == 1 {
                        0 // SIGEV_NONE
                    } else {
                        signo
                    }
                };
                let id = self.posix_timers.iter().map(|t| t.id).max().unwrap_or(0) + 1;
                self.posix_timers.push(PosixTimer {
                    id,
                    sig,
                    deadline: None,
                    interval: std::time::Duration::ZERO,
                });
                if id_ptr != 0 && self.mem.write_u32(id_ptr, id as u32).is_err() {
                    return -14;
                }
                0
            }
            SYS_TIMER_SETTIME => {
                let id = self.cpu.rx(0) as i32;
                let flags = self.cpu.rx(1);
                let new_ptr = self.cpu.rx(2);
                let old_ptr = self.cpu.rx(3);
                let Some(idx) = self.posix_timers.iter().position(|t| t.id == id)
                else {
                    return -22;
                };
                if old_ptr != 0 {
                    let t = &self.posix_timers[idx];
                    let remaining = t
                        .deadline
                        .map(|d| d.saturating_duration_since(std::time::Instant::now()))
                        .unwrap_or_default();
                    let interval = t.interval;
                    self.write_itimerspec(old_ptr, interval, remaining);
                }
                if new_ptr == 0 {
                    return -14;
                }
                let (Ok(isec), Ok(insec), Ok(vsec), Ok(vnsec)) = (
                    self.mem.read_u64(new_ptr).map(|v| v as i64),
                    self.mem.read_u64(new_ptr + 8).map(|v| v as i64),
                    self.mem.read_u64(new_ptr + 16).map(|v| v as i64),
                    self.mem.read_u64(new_ptr + 24).map(|v| v as i64),
                ) else {
                    return -14;
                };
                if isec < 0 || vsec < 0 || !(0..1_000_000_000).contains(&insec)
                    || !(0..1_000_000_000).contains(&vnsec)
                {
                    return -22;
                }
                let interval = std::time::Duration::new(isec as u64, insec as u32);
                let value = std::time::Duration::new(vsec as u64, vnsec as u32);
                let dur = if flags & 1 != 0 && !value.is_zero() {
                    // TIMER_ABSTIME against the guest's realtime view.
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default();
                    value.saturating_sub(now)
                } else {
                    value
                };
                let t = &mut self.posix_timers[idx];
                t.interval = interval;
                t.deadline = if value.is_zero() {
                    None
                } else {
                    Some(std::time::Instant::now() + dur)
                };
                0
            }
            SYS_TIMER_GETTIME => {
                let id = self.cpu.rx(0) as i32;
                let ptr = self.cpu.rx(1);
                let Some(t) = self.posix_timers.iter().find(|t| t.id == id) else {
                    return -22;
                };
                if ptr == 0 {
                    return -14;
                }
                let remaining = t
                    .deadline
                    .map(|d| d.saturating_duration_since(std::time::Instant::now()))
                    .unwrap_or_default();
                let interval = t.interval;
                self.write_itimerspec(ptr, interval, remaining);
                0
            }
            SYS_TIMER_GETOVERRUN => {
                let id = self.cpu.rx(0) as i32;
                if self.posix_timers.iter().any(|t| t.id == id) {
                    0
                } else {
                    -22
                }
            }
            SYS_TIMER_DELETE => {
                let id = self.cpu.rx(0) as i32;
                let before = self.posix_timers.len();
                self.posix_timers.retain(|t| t.id != id);
                if self.posix_timers.len() != before {
                    0
                } else {
                    -22
                }
            }
            _ => -38,
        }
    }

    /// Identity snapshot for /proc generation (procfs.rs).
    fn proc_info(&self) -> ProcInfo {
        ProcInfo {
            pid: self.pid,
            ppid: self.ppid,
            ns_pid: self.ns_pid,
            ns_tid: self.ns_tid,
            ns_ppid: self.ns_ppid,
            ns_pgid: self.ns_pgid(),
            ns_sid: self.ns_sid(),
            pid_chain: self.pid_chain.clone(),
            uid: self.sigs.uid,
            euid: self.sigs.euid,
            gid: self.sigs.gid,
            egid: self.sigs.egid,
            groups: self.sigs.groups.clone(),
            cap_eff: self.sigs.cap_eff,
            cap_prm: self.sigs.cap_prm,
            cap_inh: self.sigs.cap_inh,
            cap_bnd: self.sigs.cap_bnd,
            cap_amb: self.sigs.cap_amb,
            no_new_privs: self.sigs.no_new_privs,
            seccomp: self.sigs.seccomp_mode,
            ns_ids: self.vfs.ns.ids(self.vfs.kernel.borrow().mnt_ns),
            user_ns: Rc::clone(&self.vfs.ns.user),
            ns_state: Some(self.vfs.ns.clone()),
            kernel: Some(self.vfs.kernel_rc()),
            net_initial: self.vfs.ns.net.initial,
            lo_up: self.vfs.ns.net.lo_up.get(),
            exe: self.exe.clone(),
            argv: self.argv.clone(),
            environ: self.environ.clone(),
            cwd: self.vfs.getcwd(),
            state: if self.wait_status.is_some() { 'Z' } else { 'R' },
            start_ticks: self.start_ticks,
            fds: Vec::new(),
        }
    }

    fn collect_processes(&self, out: &mut Vec<ProcInfo>) {
        out.push(self.proc_info());
        for child in &self.children {
            child.collect_processes(out);
        }
    }

    /// Refresh the Vfs identity/process snapshot. Only path-facing
    /// syscalls need it, so the hot loop does not clone argv on
    /// every svc.
    fn sync_procfs(&mut self) {
        let mut list = Vec::new();
        self.collect_processes(&mut list);
        // fd lists for children come from their own tables.
        fn fill_fds(proc: &Proc, list: &mut [ProcInfo]) {
            if let Some(info) = list.iter_mut().find(|i| i.pid == proc.pid) {
                info.fds = proc.vfs.fd_numbers();
            }
            for child in &proc.children {
                fill_fds(child, list);
            }
        }
        fill_fds(self, &mut list);
        self.vfs.set_processes(list);
        let mut me = self.proc_info();
        me.fds = self.vfs.fd_numbers();
        self.vfs.set_current_process(me);
    }

    pub fn set_dbt_enabled(&mut self, enabled: bool) {
        self.dbt_enabled = enabled;
        for child in self.children.iter_mut() {
            child.set_dbt_enabled(enabled);
        }
    }

    /// Aggregated DBT stats over this process tree (shared caches
    /// counted once per process referencing them; good enough for
    /// coverage reporting, not accounting).
    pub fn dbt_stats(&self) -> DbtStats {
        let mut total = self.dbt.borrow().stats;
        for child in &self.children {
            let c = child.dbt_stats();
            total.blocks_translated += c.blocks_translated;
            total.insns_translated += c.insns_translated;
            total.cache_hits += c.cache_hits;
            total.cache_misses += c.cache_misses;
            total.insns_executed += c.insns_executed;
            total.fallbacks += c.fallbacks;
            total.invalidations += c.invalidations;
            total.adoptions += c.adoptions;
            total.translate_ns += c.translate_ns;
            total.adopt_ns += c.adopt_ns;
        }
        total
    }

    /// Aggregated fallback histogram over the process tree:
    /// (masked encoding, count), hottest first.
    pub fn top_fallbacks(&self, n: usize) -> Vec<(u32, u64)> {
        fn collect(
            proc: &Proc,
            acc: &mut std::collections::HashMap<u32, u64>,
        ) {
            for (k, c) in proc.dbt.borrow().top_fallbacks(usize::MAX) {
                *acc.entry(k).or_insert(0) += c;
            }
            for child in &proc.children {
                collect(child, acc);
            }
        }
        let mut acc = std::collections::HashMap::new();
        collect(self, &mut acc);
        let mut v: Vec<(u32, u64)> = acc.into_iter().collect();
        v.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        v.truncate(n);
        v
    }

    /// Invalidate DBT blocks overlapping executable pages written
    /// outside translated code (syscall copy-ins, interpreter
    /// stores, signal frames, wait4 status, ...). GuestMemory
    /// records those writes; draining is a Vec-empty check when
    /// nothing was written.
    fn drain_code_writes(&mut self) {
        let pages = self.mem.take_dirty_exec_pages();
        if !pages.is_empty() {
            let mut dbt = self.dbt.borrow_mut();
            for page in pages {
                dbt.invalidate_range(page, crate::memory::PAGE_SIZE);
                native_invalidate(page, crate::memory::PAGE_SIZE);
            }
        }
    }

    /// Run translated code for up to `budget` guest instructions.
    /// Returns the interpreter-equivalent Step for syscall/brk/
    /// fault exits (charging `budget` exactly the instructions
    /// executed), or None when the budget ran out mid-computation.
    /// A Fallback exit runs exactly one interpreter step here.
    /// Native tier-2 segment loop. Returns Some(outcome) when
    /// native handled the slice (outcome None = budget spent),
    /// or None to fall through to tier-1 from the current exact
    /// cpu state (cold block, fallback instruction, unresolved
    /// memory miss). Only runs behind AIXODIA_NATIVE=1.
    fn try_native(&mut self, budget: &mut usize) -> Option<Option<Step>> {
        if !native_enabled_by_env() || self.cpu.pc == SIGRETURN_MAGIC {
            return None;
        }
        let mut exits = 0u32;
        loop {
            if *budget == 0 {
                return Some(None);
            }
            let pc = self.cpu.pc;
            if pc == SIGRETURN_MAGIC {
                return None;
            }
            exits += 1;
            if exits > 100_000 {
                return None;
            }
            // Ensure a compiled, validated block at pc.
            if NATIVE_FAILED.with(|f| f.get()) {
                return None;
            }
            let ready = NATIVE.with(|n| {
                let mut slot = n.borrow_mut();
                if slot.is_none() {
                    match NativeCache::new(4 << 20) {
                        Ok(cache) => {
                            *slot = Some(NativeShared {
                                cache,
                                hot: Default::default(),
                                declined: Default::default(),
                                validated: Default::default(),
                                segments: 0,
                                insns: 0,
                                misses: 0,
                                fallbacks: 0,
                            });
                        }
                        Err(_) => {
                            NATIVE_FAILED.with(|f| f.set(true));
                            return false;
                        }
                    }
                }
                let sh = slot.as_mut().unwrap();
                if sh.declined.contains(&pc) {
                    return false;
                }
                // Validate once per address space; SMC/mapping
                // changes invalidate precisely via hooks, so a
                // generation change alone does not revalidate.
                let key = self.mem.id();
                if let Some(start) = sh.cache.entry_block(pc) {
                    if sh.validated.get(&start) == Some(&key) {
                        return true;
                    }
                    let words = sh.cache.block_words(start).unwrap().to_vec();
                    match self.mem.words_equal(start, &words) {
                        Ok(true) => {
                            sh.validated.insert(start, key);
                            return true;
                        }
                        _ => {
                            let len = (words.len() as u64) * 4;
                            sh.cache.invalidate_range(start, len);
                            sh.validated.remove(&start);
                        }
                    }
                }
                let count = sh.hot.entry(pc).or_insert(0);
                *count += 1;
                if *count < native_hot_threshold() {
                    return false;
                }
                // Fetch a block: up to 64 insns, page boundary,
                // stop after control flow / svc / brk.
                let mut words = Vec::new();
                let mut has_back_edge = false;
                let mut cur = pc;
                loop {
                    if cur != pc && cur & 0xFFF == 0 {
                        break;
                    }
                    match self.mem.read_u32(cur) {
                        Ok(w) => words.push(w),
                        Err(_) => break,
                    }
                    let w = *words.last().unwrap();
                    // Conditional branch back into the block?
                    let cond_off = if (w & 0xFF00_0010) == 0x5400_0000
                        || (w & 0x7E00_0000) == 0x3400_0000
                    {
                        Some((((w >> 5) & 0x7FFFF) as i64) << 45 >> 43)
                    } else if (w & 0x7E00_0000) == 0x3600_0000 {
                        Some((((w >> 5) & 0x3FFF) as i64) << 50 >> 48)
                    } else {
                        None
                    };
                    if let Some(off) = cond_off {
                        let target = (cur as i64 + off) as u64;
                        if target >= pc && target <= cur {
                            has_back_edge = true;
                        }
                    }
                    cur += 4;
                    // Superblock: conditional branches do not end
                    // the block (fallthrough continues in native
                    // code; taken targets inside the range are
                    // native jumps). Only unconditional control
                    // flow / svc / brk end it. Short basic blocks
                    // averaged ~3 insns per native segment on the
                    // spawn path, drowning in entry/exit overhead.
                    let ctrl = (w & 0x7C00_0000) == 0x1400_0000 // b/bl
                        || (w & 0xFE1F_FC1F) == 0xD61F_0000 // br
                        || (w & 0xFE1F_FC1F) == 0xD63F_0000 // blr
                        || (w & 0xFFFF_FC1F) == 0xD65F_0000 // ret
                        || (w & 0xFFE0_001F) == 0xD400_0001 // svc
                        || (w & 0xFFE0_001F) == 0xD420_0000; // brk
                    if ctrl || words.len() >= 64 {
                        break;
                    }
                }
                if words.is_empty() {
                    return false;
                }
                // Selectivity: straight-line short blocks lose to
                // tier-1 (native entry/exit + table checks per
                // segment); loops and long blocks win. Decline
                // the rest permanently for this pc.
                if !has_back_edge && words.len() < 24 {
                    sh.declined.insert(pc);
                    return false;
                }
                match sh.cache.compile_table(pc, &words) {
                    Ok(()) => {
                        sh.validated.insert(pc, key);
                        true
                    }
                    Err(crate::native::Error::CacheFull) => {
                        sh.cache.clear();
                        sh.validated.clear();
                        sh.cache.compile_table(pc, &words).is_ok()
                    }
                    Err(_) => {
                        sh.declined.insert(pc);
                        false
                    }
                }
            });
            if !ready {
                return None;
            }
            let key = (self.mem.id(), self.mem.generation());
            if self.native_table_key != key {
                self.native_table.clear();
                self.native_table_key = key;
                self.native_last_miss = None;
            }
            let mut st = NativeState::new(pc, self.cpu.sp);
            st.x = self.cpu.x;
            st.set_nzcv(self.cpu.pstate.n, self.cpu.pstate.z, self.cpu.pstate.c, self.cpu.pstate.v);
            let budget_before = *budget;
            let block_len = NATIVE.with(|n| {
                n.borrow()
                    .as_ref()
                    .and_then(|sh| {
                        sh.cache
                            .entry_block(pc)
                            .and_then(|start| sh.cache.block_words(start).map(|w| w.len()))
                    })
                    .unwrap_or(1)
            });
            let exit = NATIVE.with(|n| {
                let mut slot = n.borrow_mut();
                let sh = slot.as_mut().unwrap();
                sh.segments += 1;
                sh.cache.run_table(&mut st, &mut self.native_table, budget_before as i64)
            });
            let Some(exit) = exit else {
                return None;
            };
            // Budget accounting: back-edge charges are exact in
            // budget_left; the final partial pass is estimated
            // from the exit PC (slice scheduling only needs the
            // right magnitude; back-edges bound total work).
            let charged = (budget_before as i64 - st.budget_left).max(0) as usize;
            let partial = match exit {
                NativeExit::MemMiss { pc: mpc, .. } | NativeExit::Fallback { pc: mpc, .. } => {
                    if mpc >= pc && mpc < pc + (block_len as u64) * 4 {
                        ((mpc - pc) / 4) as usize
                    } else {
                        block_len
                    }
                }
                NativeExit::Fault(_) => {
                    if st.pc >= pc && st.pc < pc + (block_len as u64) * 4 {
                        ((st.pc - pc) / 4) as usize
                    } else {
                        block_len
                    }
                }
                NativeExit::Syscall(_) | NativeExit::Brk(_) => {
                    if st.pc > pc && st.pc <= pc + (block_len as u64) * 4 {
                        ((st.pc - pc) / 4) as usize
                    } else {
                        block_len
                    }
                }
                NativeExit::Branch => block_len,
                NativeExit::Budget => 0,
            };
            let consumed = (charged + partial).min(budget_before);
            *budget -= consumed;
            NATIVE.with(|n| {
                if let Some(sh) = n.borrow_mut().as_mut() {
                    sh.insns += consumed as u64;
                }
            });
            self.cpu.x = st.x;
            self.cpu.sp = st.sp;
            self.cpu.pc = st.pc;
            self.cpu.pstate.n = st.n();
            self.cpu.pstate.z = st.z();
            self.cpu.pstate.c = st.c();
            self.cpu.pstate.v = st.v();
            match exit {
                NativeExit::Branch => {
                    self.native_last_miss = None;
                    if consumed == 0 {
                        // Branch to self with no charge: charge 1
                        // so the slice always terminates.
                        if *budget == 0 {
                            return Some(None);
                        }
                        *budget -= 1;
                    }
                    continue;
                }
                NativeExit::Budget => return Some(None),
                NativeExit::Syscall(imm) => return Some(Some(Step::Syscall(imm))),
                NativeExit::Brk(imm) => return Some(Some(Step::Brk(imm))),
                NativeExit::Fault(addr) => {
                    self.cpu.pc = st.pc + 4;
                    return Some(Some(Step::Fault(crate::memory::MemError::Unmapped(addr))));
                }
                NativeExit::Fallback { pc: fpc, .. } => {
                    NATIVE.with(|n| {
                        if let Some(sh) = n.borrow_mut().as_mut() {
                            sh.fallbacks += 1;
                            if fpc == pc {
                                // Block starts with an uncovered
                                // insn: never compile it again.
                                sh.declined.insert(pc);
                            }
                        }
                    });
                    return None;
                }
                NativeExit::MemMiss { pc: mpc, addr, write } => {
                    NATIVE.with(|n| {
                        if let Some(sh) = n.borrow_mut().as_mut() {
                            sh.misses += 1;
                        }
                    });
                    if self.native_last_miss == Some((mpc, addr, write)) {
                        // Inserted already and still missing:
                        // crossing backed end / zero tail. Tier-1
                        // gives exact semantics for this insn.
                        self.native_last_miss = None;
                        return None;
                    }
                    match self.mem.region_info(addr) {
                        Some((base, end, ptr, exec)) if !(write && exec) => {
                            self.native_table.insert(addr, base, end, ptr, exec);
                            self.native_last_miss = Some((mpc, addr, write));
                            continue;
                        }
                        _ => return None,
                    }
                }
            }
        }
    }

    fn step_dbt(&mut self, budget: &mut usize, recent: &mut [u64; 64], idx: &mut usize) -> Option<Step> {
        // Differential-debug bisect: AIXODIA_DBT_LIMIT=<insns>
        // disables translation after that many executed guest
        // instructions, so a divergence can be localized by
        // binary search against the pure interpreter.
        static LIMIT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("AIXODIA_DBT_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
        });
        if let Some(limit) = limit {
            if self.dbt.borrow().stats.insns_executed >= limit {
                self.dbt_enabled = false;
                *budget -= 1;
                return Some(self.cpu.step(&mut self.mem));
            }
        }
        if let Some(outcome) = self.try_native(budget) {
            recent[*idx & 63] = self.cpu.pc;
            *idx += 1;
            return outcome;
        }
        if *budget == 0 {
            return None;
        }
        // Fallback exits (atomics/exclusives and other forms the
        // translator does not cover yet -- Go's runtime hits
        // LDAR/STLR/LDXR/STXR constantly, ~1% of its instructions)
        // used to return to the scheduler loop, which re-drained
        // signals/timers/code-writes and re-copied the vector
        // register file for every single one: 1.39M DBT segments
        // for 30k syscalls in a go-build profile. Instead the
        // interpreter step runs here and translation resumes in
        // the same segment; budget still bounds the total, and
        // signal delivery latency is unchanged (a segment already
        // runs up to a full slice without checking).
        loop {
            let mut st = DbtState {
                x: self.cpu.x,
                sp: self.cpu.sp,
                pc: self.cpu.pc,
                n: self.cpu.pstate.n,
                z: self.cpu.pstate.z,
                c: self.cpu.pstate.c,
                v: self.cpu.pstate.v,
            };
            let (exit, consumed) = {
                let mut dbt = self.dbt.borrow_mut();
                dbt.stop_pc = Some(SIGRETURN_MAGIC);
                static VALIDATE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *VALIDATE.get_or_init(|| std::env::var_os("AIXODIA_DBT_VALIDATE").is_some()) {
                    dbt.validate_on_entry = true;
                }
                // SIMD hook (dbt.rs `vregs` docs): hand the DBT the
                // vector register file and opt into SIMD/FP
                // translation before run_counted, so the very first
                // translation already embeds real SIMD ops instead of
                // Fallback ops that would stay cached. Copy back
                // after dispatch; the interpreter fallback below then
                // sees the updated vregs.
                dbt.vregs = self.cpu.v;
                dbt.simd_enabled = true;
                let t0 = crate::dbt::profiling_enabled().then(std::time::Instant::now);
                let out = dbt.run_counted(&mut st, &mut DbtMem(&mut self.mem), *budget);
                self.cpu.v = dbt.vregs;
                if let Some(t0) = t0 {
                    let ns = t0.elapsed().as_nanos() as u64;
                    let insns = out.1 as u64;
                    profile_add(|p| {
                        p.dbt_segment_n += 1;
                        p.dbt_segment_ns += ns;
                        p.dbt_insns += insns;
                    });
                }
                out
            };
            *budget -= consumed;
            self.cpu.x = st.x;
            self.cpu.sp = st.sp;
            self.cpu.pc = st.pc;
            self.cpu.pstate.n = st.n;
            self.cpu.pstate.z = st.z;
            self.cpu.pstate.c = st.c;
            self.cpu.pstate.v = st.v;
            recent[*idx & 63] = st.pc;
            *idx += 1;
            match exit {
                DbtExit::Budget => return None,
                // Sigreturn magic: loop head restores the frame.
                DbtExit::StopPc => return Some(Step::Continue),
                DbtExit::Syscall(imm) => return Some(Step::Syscall(imm)),
                DbtExit::Brk(imm) => return Some(Step::Brk(imm)),
                DbtExit::Fault(addr) => {
                    // Interpreter loads fault with pc already advanced;
                    // match that so fault reports read the same.
                    self.cpu.pc = st.pc + 4;
                    return Some(Step::Fault(crate::memory::MemError::Unmapped(addr)));
                }
                DbtExit::FetchFault(addr) => {
                    return Some(Step::Fault(crate::memory::MemError::Unmapped(addr)));
                }
                DbtExit::Fallback { .. } => {
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    match self.cpu.step(&mut self.mem) {
                        Step::Continue if *budget > 0 && self.cpu.pc != SIGRETURN_MAGIC => {
                            // The interpreter step may have written
                            // executable pages (SMC); invalidate
                            // before translated code runs again.
                            self.drain_code_writes();
                            continue;
                        }
                        other => return Some(other),
                    }
                }
            }
        }
    }

    /// Run this process alone for up to `budget` steps. A blocking syscall
    /// rewinds pc and returns Slice::Blocked so the runtime can switch to
    /// another process; Exited/Fault end the whole runtime.
    fn step_self(&mut self, budget: &mut usize) -> Slice {
        profile_add(|p| p.slices += 1);
        let mut recent = [0u64; 64];
        let mut idx = 0usize;
        let mut step = 0usize;
        while *budget > 0 {
            // vfork: the parent stays suspended, signals included,
            // until the child execs (vfork_pending cleared) or
            // exits (wait_status set). The scheduler runs the
            // child while this process reports Blocked.
            if self
                .children
                .iter()
                .any(|c| c.vfork_pending && c.wait_status.is_none())
            {
                return Slice::Blocked;
            }
            step += 1;
            self.drain_signal_mailbox();
            // Timers are checked at segment boundaries: a DBT
            // segment runs at most SLICE_STEPS guest instructions,
            // so expiry latency stays in the millisecond range.
            self.check_timers();
            if self.cpu.pc == SIGRETURN_MAGIC {
                if !self.restore_signal_frame() {
                    self.wait_status = Some(11);
                    return Slice::Done(RunResult::Fault(
                        "signal handler returned with no frame".into(),
                    ));
                }
                continue;
            }
            if !self.pending_signals.is_empty() || !self.vfs.pending_signals.is_empty() {
                if let Some(r) = self.deliver_signal() {
                    return Slice::Done(r);
                }
            }
            if self.stopped {
                // Stopped by a job-control signal: only SIGCONT /
                // SIGKILL delivery above can change that.
                return Slice::Blocked;
            }
            self.drain_code_writes();
            // SysV shm: another process may have written the
            // shared file while this one was descheduled.
            if !self.sigs.shm_attachments.is_empty() {
                self.mem.sync_shared();
            }
            let cur_pc = self.cpu.pc;
            recent[idx & 63] = cur_pc;
            idx += 1;
            // Translated execution for the whole remaining slice;
            // it exits back here for every syscall/brk/fault and
            // for one interpreter step per untranslated instruction,
            // so all handling below is shared with the interpreter.
            // Signal delivery is checked between segments (a slice
            // is at most SLICE_STEPS guest instructions).
            let outcome = if self.dbt_enabled {
                match self.step_dbt(budget, &mut recent, &mut idx) {
                    Some(step_outcome) => step_outcome,
                    None => return Slice::Budget,
                }
            } else {
                *budget -= 1;
                self.cpu.step(&mut self.mem)
            };
            // cur_pc for blocking-syscall rewind: the svc itself.
            let cur_pc = if matches!(outcome, Step::Syscall(_)) {
                self.cpu.pc - 4
            } else {
                cur_pc
            };
            match outcome {
                Step::Continue => {}
                Step::Syscall(_) => {
                    let nr = self.cpu.rx(8);
                    if nr == SYS_READ
                        && self.cpu.rx(2) > 0
                        && self.vfs.is_stdin(self.cpu.rx(0) as i32)
                        && self.vfs.tty.readable_len() == 0
                        && !self.vfs.tty.stdin_eof_pending()
                    {
                        self.cpu.pc = cur_pc;
                        return Slice::Blocked;
                    }
                    if nr == SYS_READ && self.vfs.read_would_block(self.cpu.rx(0) as i32) {
                        let fd = self.cpu.rx(0) as i32;
                        if self.vfs.is_nonblock(fd) {
                            // Non-blocking read: tell the guest EAGAIN immediately.
                            self.cpu.wx(0, (-11i64) as u64, true);
                            continue;
                        }
                        self.cpu.pc = cur_pc;
                        return Slice::Blocked;
                    }
                    // seccomp gate for runtime-handled syscalls
                    // (clone/execve/wait4/kill/... bypass dispatch).
                    // Dispatch-handled numbers are checked again in
                    // dispatch() — evaluating twice is harmless.
                    if self.sigs.seccomp_mode != 0
                        && !matches!(nr, 277)
                    {
                        let action = if self.sigs.seccomp_mode == 1 {
                            crate::seccomp::strict_action(nr)
                        } else {
                            crate::seccomp::evaluate(
                                &self.sigs.seccomp_filters,
                                nr,
                                cur_pc,
                                [
                                    self.cpu.rx(0),
                                    self.cpu.rx(1),
                                    self.cpu.rx(2),
                                    self.cpu.rx(3),
                                    self.cpu.rx(4),
                                    self.cpu.rx(5),
                                ],
                            )
                        };
                        use crate::seccomp::SeccompAction;
                        match action {
                            SeccompAction::Allow => {}
                            SeccompAction::Errno(e) => {
                                self.cpu.wx(0, (-(e as i64)) as u64, true);
                                continue;
                            }
                            SeccompAction::Trap => {
                                self.cpu.wx(0, (-38i64) as u64, true);
                                self.pending_signals.push_back(31);
                                continue;
                            }
                            SeccompAction::KillThread
                            | SeccompAction::KillProcess => {
                                self.mem.flush_all_shared();
                                self.wait_status = Some(31);
                                return Slice::Done(RunResult::Exited(128 + 31));
                            }
                        }
                    }
                    match nr {
                        SYS_RT_SIGRETURN => {
                            if !self.restore_signal_frame() {
                                self.wait_status = Some(11);
                                return Slice::Done(RunResult::Fault(
                                    "rt_sigreturn with no signal frame".into(),
                                ));
                            }
                        }
                        SYS_CLONE => {
                            let t0 = crate::dbt::profiling_enabled().then(std::time::Instant::now);
                            let pid = self.do_clone();
                            if let Some(t0) = t0 { profile_add(|p| { p.clone_n += 1; p.clone_ns += t0.elapsed().as_nanos() as u64; }); }
                            self.cpu.wx(0, pid as u64, true);
                        }
                        SYS_CLONE3 => {
                            let t0 = crate::dbt::profiling_enabled().then(std::time::Instant::now);
                            let pid = self.do_clone3();
                            if let Some(t0) = t0 { profile_add(|p| { p.clone_n += 1; p.clone_ns += t0.elapsed().as_nanos() as u64; }); }
                            self.cpu.wx(0, pid as u64, true);
                        }
                        SYS_GETPPID => {
                            self.cpu.wx(0, self.ns_ppid as u64, true);
                        }
                        SYS_SETSID => {
                            // setsid fails for a process group leader.
                            let ret = if self.pgid == self.pid {
                                -1i64
                            } else {
                                self.sid = self.pid;
                                self.pgid = self.pid;
                                if let Some(k) =
                                    self.known_pids.borrow_mut().get_mut(&self.pid)
                                {
                                    k.pgid = self.pgid;
                                    k.sid = self.sid;
                                }
                                self.ns_pid as i64
                            };
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_GETSID => {
                            let target = self.cpu.rx(0) as i32;
                            let ret = if target == 0 || target == self.ns_pid {
                                self.ns_sid() as i64
                            } else if let Some(internal) =
                                self.internal_for_ns_pid(target)
                            {
                                self.known_pids
                                    .borrow()
                                    .get(&internal)
                                    .and_then(|k| {
                                        self.known_pids
                                            .borrow()
                                            .get(&k.sid)
                                            .and_then(|leader| {
                                                self.pid_in_my_ns(&leader.chain)
                                            })
                                    })
                                    .map(|p| p as i64)
                                    .unwrap_or(-3)
                            } else {
                                -3
                            };
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_EXECVE => {
                            let t0 = crate::dbt::profiling_enabled().then(std::time::Instant::now);
                            let ret = self.do_execve();
                            if let Some(t0) = t0 { profile_add(|p| { p.execve_n += 1; p.execve_ns += t0.elapsed().as_nanos() as u64; }); }
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_KILL => {
                            // Queue, don't kill outright: a child
                            // with a SIGTERM trap must run it, and
                            // SIGCHLD is queued by step_children
                            // when the child actually exits.
                            let ret = self.do_kill(
                                self.cpu.rx(0) as i32,
                                self.cpu.rx(1) as i32,
                            );
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_TKILL | SYS_TGKILL => {
                            // tkill(tid, sig) / tgkill(tgid, tid, sig):
                            // glibc raise() lands here. The tid is a
                            // pid in our process table.
                            let (tid, sig) = if nr == SYS_TKILL {
                                (self.cpu.rx(0) as i32, self.cpu.rx(1) as i32)
                            } else {
                                (self.cpu.rx(1) as i32, self.cpu.rx(2) as i32)
                            };
                            let ret = self.do_kill(tid, sig);
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_RT_SIGSUSPEND => match self.do_sigsuspend() {
                            Sched::Block => {
                                self.cpu.pc = cur_pc;
                                return Slice::Blocked;
                            }
                            Sched::Redeliver => {
                                self.cpu.pc = cur_pc;
                                continue;
                            }
                            Sched::Return(ret) => {
                                self.cpu.wx(0, ret as u64, true);
                            }
                        },
                        SYS_NANOSLEEP | SYS_CLOCK_NANOSLEEP => {
                            match self.do_nanosleep(nr == SYS_CLOCK_NANOSLEEP) {
                                Sched::Block => {
                                    self.cpu.pc = cur_pc;
                                    return Slice::Blocked;
                                }
                                Sched::Redeliver => {
                                    self.cpu.pc = cur_pc;
                                    continue;
                                }
                                Sched::Return(ret) => {
                                    self.cpu.wx(0, ret as u64, true);
                                }
                            }
                        }
                        SYS_SETPGID => {
                            // Args are pids in our namespace.
                            let target = self.cpu.rx(0) as i32;
                            let pgid = self.cpu.rx(1) as i32;
                            let target_internal = if target == 0 {
                                Some(self.pid)
                            } else {
                                self.internal_for_ns_pid(target)
                            };
                            let pgid_internal = if pgid == 0 {
                                target_internal
                            } else {
                                self.internal_for_ns_pid(pgid)
                            };
                            let ret = match (target_internal, pgid_internal) {
                                (Some(t), Some(g)) if t == self.pid => {
                                    self.pgid = g;
                                    if let Some(k) =
                                        self.known_pids.borrow_mut().get_mut(&self.pid)
                                    {
                                        k.pgid = g;
                                    }
                                    0
                                }
                                (Some(t), Some(g)) => {
                                    if let Some(child) =
                                        self.children.iter_mut().find(|c| c.pid == t)
                                    {
                                        child.pgid = g;
                                        if let Some(k) =
                                            self.known_pids.borrow_mut().get_mut(&t)
                                        {
                                            k.pgid = g;
                                        }
                                        0
                                    } else {
                                        -3 // ESRCH
                                    }
                                }
                                _ => -3,
                            };
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_GETPGID => {
                            let target = self.cpu.rx(0) as i32;
                            let ret = if target == 0 || target == self.ns_pid {
                                self.ns_pgid() as i64
                            } else if let Some(internal) =
                                self.internal_for_ns_pid(target)
                            {
                                let leader = self
                                    .known_pids
                                    .borrow()
                                    .get(&internal)
                                    .map(|k| k.pgid);
                                match leader.and_then(|leader| {
                                    self.known_pids
                                        .borrow()
                                        .get(&leader)
                                        .and_then(|k| self.pid_in_my_ns(&k.chain))
                                }) {
                                    Some(p) => p as i64,
                                    None => target as i64,
                                }
                            } else {
                                -3 // ESRCH
                            };
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_GETITIMER | SYS_SETITIMER => {
                            let ret = self.do_itimer(nr == SYS_SETITIMER);
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_TIMER_CREATE | SYS_TIMER_GETTIME
                        | SYS_TIMER_GETOVERRUN | SYS_TIMER_SETTIME
                        | SYS_TIMER_DELETE => {
                            let ret = self.do_posix_timer(nr);
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_WAIT4 => {
                            let ret = self.do_wait4();
                            if ret == WAIT_BLOCK {
                                self.cpu.pc = cur_pc;
                                return Slice::Blocked;
                            }
                            self.cpu.wx(0, ret as u64, true);
                        }
                        _ => {
                            // openat/stat/readlink/access/getdents/
                            // chdir/mount family: /proc generation
                            // needs a fresh process snapshot.
                            if matches!(
                                nr,
                                56 | 79 | 291 | 78 | 48 | 439 | 61 | 49 | 40 | 39 | 51
                                    | 41 | 97 | 268
                            ) {
                                self.sync_procfs();
                            }
                            let (a0, a1, a2) = (self.cpu.rx(0), self.cpu.rx(1), self.cpu.rx(2));
                            let t0 = crate::dbt::profiling_enabled().then(std::time::Instant::now);
                            let res = dispatch(
                                &self.cpu,
                                &mut self.mem,
                                &mut self.vfs,
                                &mut self.sigs,
                                self.ns_pid,
                                self.ns_tid,
                            );
                            if let Some(t0) = t0 { let ns = t0.elapsed().as_nanos() as u64; profile_add(|p| { p.syscall_n += 1; p.syscall_ns += ns; }); if (nr as usize) < 512 { SYSCALL_PROFILE.with(|p| { let mut p = p.borrow_mut(); p[nr as usize].0 += 1; p[nr as usize].1 += ns; }); } }
                            // Mapping changes replace the code at an
                            // address without writing through a
                            // tracked store: invalidate precisely.
                            // (Copy-ins through write_bytes are
                            // caught by drain_code_writes at the
                            // loop head.)
                            match nr {
                                215 | 226 => {
                                    // munmap / mprotect
                                    self.dbt.borrow_mut().invalidate_range(a0, a1);
                                    native_invalidate(a0, a1);
                                }
                                222 => {
                                    // mmap: result address, length a1
                                    if let SysOutcome::Continue(addr) = res {
                                        if addr > 0 {
                                            self.dbt
                                                .borrow_mut()
                                                .invalidate_range(addr as u64, a1);
                                            native_invalidate(addr as u64, a1);
                                        }
                                    }
                                }
                                216 => {
                                    // mremap: old range a0/a1 goes away,
                                    // and the result range may reuse
                                    // addresses that held translated
                                    // code before.
                                    let mut dbt = self.dbt.borrow_mut();
                                    dbt.invalidate_range(a0, a1);
                                    native_invalidate(a0, a1);
                                    if let SysOutcome::Continue(addr) = res {
                                        if addr > 0 {
                                            dbt.invalidate_range(addr as u64, a2);
                                            native_invalidate(addr as u64, a2);
                                        }
                                    }
                                }
                                214 => {
                                    // brk: heap growth over old pages
                                    self.dbt.borrow_mut().invalidate_range(a0, 4096);
                                    native_invalidate(a0, 4096);
                                }
                                _ => {}
                            }
                            if let SysOutcome::Continue(ret) = res {
                                if ret == WOULD_BLOCK {
                                    self.cpu.pc = cur_pc;
                                    return Slice::Blocked;
                                }
                                if std::env::var_os("AIXODIA_TRACE").is_some() {
                                    eprintln!(
                                        "[sys pid={} step={step}] nr={nr} a0={:#x} a1={:#x} a2={:#x} a3={:#x} -> {ret}",
                                        self.pid,
                                        self.cpu.rx(0),
                                        self.cpu.rx(1),
                                        self.cpu.rx(2),
                                        self.cpu.rx(3)
                                    );
                                }
                                self.cpu.wx(0, ret as u64, true);
                                if nr == 124
                                    || (nr == 22 && ret == 0 && self.cpu.rx(3) == 0)
                                {
                                    // sched_yield, and Go netpoll's
                                    // epoll_pwait(timeout=0) spin
                                    // check with no events, end the
                                    // slice:
                                    // Go's procyield spin loops
                                    // (53k yields in 60s of go
                                    // build) otherwise burn the
                                    // whole slice they meant to
                                    // give up.
                                    return Slice::Budget;
                                }
                            } else if let SysOutcome::Kill(sig) = res {
                                self.mem.flush_all_shared();
                                self.wait_status = Some(sig);
                                return Slice::Done(RunResult::Exited(128 + sig));
                            } else if let SysOutcome::Trap = res {
                                self.cpu.wx(0, (-38i64) as u64, true);
                                self.pending_signals.push_back(31);
                            } else if let SysOutcome::Exit(code) = res {
                                // Process exit unmaps everything:
                                // MAP_SHARED file writes (apt's
                                // pkgcache) must land on disk.
                                self.mem.flush_all_shared();
                                self.wait_status = Some(code << 8);
                                return Slice::Done(RunResult::Exited(code));
                            }
                        }
                    }
                }
                Step::Brk(imm) => {
                    self.wait_status = Some(5);
                    if std::env::var_os("AIXODIA_TRACE").is_some() {
                        let trace: Vec<String> = (0..64)
                            .map(|i| format!("{:#x}", recent[(idx + i) & 63]))
                            .collect();
                        eprintln!("[brk-trace] {}", trace.join(" -> "));
                    }
                    return Slice::Done(RunResult::Fault(format!(
                        "brk #{imm} at {:#x}",
                        self.cpu.pc
                    )));
                }
                Step::Fault(e) => {
                    self.wait_status = Some(11);
                    if std::env::var_os("AIXODIA_TRACE").is_some() {
                        let w = self.mem.read_u32(self.cpu.pc.wrapping_sub(4)).unwrap_or(0);
                        eprintln!(
                            "[fault] pid={} pc={:#x} prev_insn={:#010x} lr={:#x} sp={:#x} x0={:#x} x1={:#x} x2={:#x} x3={:#x} x8={} x19={:#x} x20={:#x} x21={:#x} x22={:#x}",
                            self.pid, self.cpu.pc, w, self.cpu.rx(30), self.cpu.sp,
                            self.cpu.rx(0), self.cpu.rx(1), self.cpu.rx(2), self.cpu.rx(3), self.cpu.rx(8),
                            self.cpu.rx(19), self.cpu.rx(20), self.cpu.rx(21), self.cpu.rx(22)
                        );
                    }
                    let trace: Vec<String> = (0..64)
                        .map(|i| format!("{:#x}", recent[(idx + i) & 63]))
                        .collect();
                    eprintln!("[trace] {}", trace.join(" -> "));
                    return Slice::Done(RunResult::Fault(format!(
                        "mem fault {e:?} at {:#x} (step={step})",
                        self.cpu.pc
                    )));
                }
                Step::Undefined(i, pc)
                    if (i & 0xFFFF_F000) == 0xD50B_7000
                        || (i & 0xFFFF_FFE0) == 0xD508_7500 =>
                {
                    // DC/IC cache maintenance (DC CIVAC/CVAU/CVAC,
                    // IC IVAU/IALLU, ...): V8's JIT flushes its
                    // code cache with these before executing
                    // generated code. Guest memory here is one
                    // coherent interpreter view with no real
                    // icache to clean, so they are no-ops. (DC ZVA
                    // is decoded in the interpreter proper because
                    // it writes memory.)
                    let _ = pc;
                }
                Step::Undefined(i, pc) => {
                    self.wait_status = Some(4);
                    return Slice::Done(RunResult::Fault(format!(
                        "undefined {i:#010x} at {pc:#x} (step={step})"
                    )));
                }
            }
        }
        Slice::Budget
    }

    /// Advance every child (and grandchild) by a slice. Returns whether any
    /// child made real progress (not merely blocked).
    fn step_children(&mut self, budget: &mut usize) -> bool {
        let mut progress = false;
        let mut child_died = false;
        // Orphan adoption: children of an exited process are
        // reparented to the nearest living ancestor here (the pid
        // namespace init when this process is it), so they keep
        // being scheduled and reaped instead of freezing under a
        // zombie. PR_SET_PDEATHSIG fires at the same moment.
        let mut orphans: Vec<Proc> = Vec::new();
        for child in self.children.iter_mut() {
            if child.wait_status.is_some() && !child.children.is_empty() {
                let taken: Vec<Proc> = child
                    .children
                    .drain(..)
                    .filter(|c| !c.is_thread)
                    .collect();
                orphans.extend(taken);
            }
        }
        for mut orphan in orphans {
            if orphan.sigs.pdeathsig != 0 && orphan.wait_status.is_none() {
                orphan.send_signal(orphan.sigs.pdeathsig);
            }
            orphan.ppid = self.pid;
            orphan.ns_ppid = orphan
                .pid_chain
                .iter()
                .find(|(id, _)| *id == self.vfs.ns.pid.id)
                .map(|_| self.ns_pid)
                .unwrap_or(1);
            if orphan.wait_status.is_some() {
                child_died = true;
            }
            self.children.push(orphan);
            progress = true;
        }
        for child in self.children.iter_mut() {
            if child.wait_status.is_some() {
                // Zombie waiting to be reaped: its fds are already closed.
                continue;
            }
            // One terminal serves parent and child alike.
            child.vfs.tty = self.vfs.tty.clone();
            // CLONE_THREAD shares the fd table (CLONE_FILES):
            // move the leader's table into the thread for its
            // slice, back after its own children have stepped.
            if child.is_thread {
                self.vfs.move_thread_state_to(&mut child.vfs);
            }
            let mut slice = (*budget).min(slice_steps());
            // Small budgets (Android slices, unit tests) must
            // retry immediately: backoff would burn the whole
            // budget on host waits before input is rechecked.
            let skipped = *budget > slice_steps()
                && child
                .blocked_until
                .is_some_and(|t| std::time::Instant::now() < t)
                && child.pending_signals.is_empty()
                && child.vfs.pending_signals.is_empty();
            let outcome = if skipped {
                Slice::Blocked
            } else {
                child.step_self(&mut slice)
            };
            *budget -= (*budget).min(slice_steps()) - slice;
            self.vfs.tty = child.vfs.tty.clone();
            self.vfs
                .pending_signals
                .append(&mut child.vfs.pending_signals);
            if std::env::var_os("AIXODIA_TRACE").is_some() {
                eprintln!(
                    "[child-slice] pid={} outcome={} pc={:#x} lr={:#x} x8={} sp={:#x} budget_left={}",
                    child.pid,
                    match &outcome { Slice::Done(r) => format!("done {r:?}"), Slice::Blocked => "blocked".into(), Slice::Budget => "budget".into() },
                    child.cpu.pc, child.cpu.rx(30), child.cpu.rx(8), child.cpu.sp, *budget
                );
            }
            match &outcome {
                Slice::Done(_) => {
                    if let Some(addr) = child.clear_tid {
                        let _ = child.mem.write_u32(addr, 0);
                    }
                    // Exit terminates the whole thread group: a
                    // worker thread left blocked in futex would keep
                    // its copies of the group's pipe fds open forever,
                    // so tar reading dpkg-deb's decompressor output
                    // never saw EOF.
                    fn kill_threads(proc: &mut Proc) {
                        for t in proc.children.iter_mut() {
                            if t.is_thread && t.wait_status.is_none() {
                                if let Some(addr) = t.clear_tid {
                                    let _ = t.mem.write_u32(addr, 0);
                                }
                                t.wait_status = Some(0);
                                t.vfs.close_all_fds();
                            }
                            kill_threads(t);
                        }
                    }
                    kill_threads(child);
                    // Pid namespace init exiting kills every
                    // process in the namespace (Linux sends
                    // SIGKILL to all of them).
                    if child.ns_pid == 1 && !child.vfs.ns.pid.is_initial() {
                        fn kill_ns(proc: &mut Proc, ns_id: u64) {
                            for c in proc.children.iter_mut() {
                                if c.vfs.ns.pid.id == ns_id
                                    && c.wait_status.is_none()
                                {
                                    c.wait_status = Some(9);
                                    c.vfs.close_all_fds();
                                }
                                kill_ns(c, ns_id);
                            }
                        }
                        let ns_id = child.vfs.ns.pid.id;
                        kill_ns(child, ns_id);
                    }
                    // A thread's exit does not close the shared
                    // fd table; it moves back to the leader below.
                    if !child.is_thread {
                        child.vfs.close_all_fds();
                    }
                    child_died = true;
                    progress = true;
                }
                Slice::Budget => {
                    profile_add(|p| p.budget_slices += 1);
                    progress = true;
                    child.blocked_streak = 0;
                    child.blocked_until = None;
                }
                // Blocked is not progress, however many steps the
                // blocking svc itself consumed: counting it made the
                // scheduler spin millions of ppoll retries a minute
                // while apt's http method waited for the network.
                Slice::Blocked => {
                    profile_add(|p| {
                        p.blocked_slices += 1;
                        if skipped { p.skipped_slices += 1; }
                    });
                    if !skipped {
                        child.blocked_streak =
                            (child.blocked_streak + 1).min(4);
                        child.blocked_until = Some(
                            std::time::Instant::now()
                                + std::time::Duration::from_millis(
                                    child.blocked_streak as u64,
                                ),
                        );
                    }
                }
            }
            if child.stopped && !child.stop_notified {
                // Job-control stop: parent gets SIGCHLD so its
                // sigsuspend/wait(WUNTRACED) can report the job.
                child.stop_notified = true;
                child_died = true;
                progress = true;
            }
            if child.step_children(budget) {
                progress = true;
            }
            if child.is_thread {
                child.vfs.move_thread_state_to(&mut self.vfs);
            }
            // Stream child output to the parent as it is produced.
            self.vfs.stdout_buf.extend_from_slice(&child.vfs.stdout_buf);
            child.vfs.stdout_buf.clear();
            self.vfs.stderr_buf.extend_from_slice(&child.vfs.stderr_buf);
            child.vfs.stderr_buf.clear();
            if *budget == 0 {
                break;
            }
        }
        if child_died {
            self.pending_signals.push_back(SIGCHLD);
        }
        progress
    }

    pub fn run(&mut self, max_steps: usize) -> RunResult {
        let mut budget = max_steps;
        let mut last_blocked_pc = (0u64, 0u64, 0u64);
        loop {
            if budget == 0 {
                return RunResult::StepLimit;
            }
            let mut slice = budget.min(slice_steps());
            let skipped = budget > slice_steps()
                && self
                .blocked_until
                .is_some_and(|t| std::time::Instant::now() < t)
                && self.pending_signals.is_empty()
                && self.vfs.pending_signals.is_empty();
            let outcome = if skipped {
                Slice::Blocked
            } else {
                self.step_self(&mut slice)
            };
            if matches!(outcome, Slice::Blocked)
                && (self.cpu.pc, self.cpu.rx(0), self.cpu.rx(2)) != last_blocked_pc
                && std::env::var_os("AIXODIA_TRACE").is_some()
            {
                last_blocked_pc = (self.cpu.pc, self.cpu.rx(0), self.cpu.rx(2));
                eprintln!(
                    "[main-blocked] pid={} pc={:#x} lr={:#x} x8={} x0={:#x} x1={:#x} x2={:#x} x3={:#x}",
                    self.pid,
                    self.cpu.pc,
                    self.cpu.rx(30),
                    self.cpu.rx(8),
                    self.cpu.rx(0),
                    self.cpu.rx(1),
                    self.cpu.rx(2),
                    self.cpu.rx(3)
                );
            }
            budget -= budget.min(slice_steps()) - slice;
            match outcome {
                Slice::Done(r) => return r,
                Slice::Budget => {
                    profile_add(|p| p.budget_slices += 1);
                    self.blocked_streak = 0;
                    self.blocked_until = None;
                }
                Slice::Blocked => {
                    profile_add(|p| {
                        p.blocked_slices += 1;
                        if skipped { p.skipped_slices += 1; }
                    });
                    if !skipped {
                        self.blocked_streak = (self.blocked_streak + 1).min(4);
                        self.blocked_until = Some(
                            std::time::Instant::now()
                                + std::time::Duration::from_millis(
                                    self.blocked_streak as u64,
                                ),
                        );
                    }
                }
            }
            let child_progress = self.step_children(&mut budget);
            if budget == 0 {
                return RunResult::StepLimit;
            }
            if matches!(outcome, Slice::Blocked) && !child_progress {
                // Every process is blocked: the wakeup is host-side
                // (socket data, a poll timeout expiring, terminal
                // input from another thread). Wait briefly instead of
                // declaring StepLimit or spinning, charged against the
                // budget so small slices stay responsive.
                if budget <= BLOCKED_WAIT_CHARGE {
                    return RunResult::StepLimit;
                }
                budget -= BLOCKED_WAIT_CHARGE;
                profile_add(|p| p.host_sleep_n += 1);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

enum Slice {
    Done(RunResult),
    Blocked,
    Budget,
}

/// Outcome of a suspending syscall handled by the process loop
/// (rt_sigsuspend, nanosleep): yield to the scheduler, go back to
/// the loop top so a pending signal is delivered before the svc
/// re-executes, or complete with a return value.
enum Sched {
    Block,
    Redeliver,
    Return(i64),
}

pub struct Runtime {
    pub proc: Proc,
}

impl Runtime {
    pub fn new(rootfs: PathBuf) -> Self {
        Self {
            proc: Proc::new(rootfs),
        }
    }

    pub fn load_elf(&mut self, data: &[u8], argv: &[&str], envp: &[&str]) -> Result<(), ElfError> {
        self.proc.load_elf(data, argv, envp)
    }

    pub fn run(&mut self, max_steps: usize) -> RunResult {
        self.proc.run(max_steps)
    }

    pub fn set_dbt_enabled(&mut self, enabled: bool) {
        self.proc.set_dbt_enabled(enabled);
    }

    pub fn dbt_stats(&self) -> DbtStats {
        self.proc.dbt_stats()
    }
}
