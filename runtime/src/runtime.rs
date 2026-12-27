use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::cpu::{Cpu, Step};
use crate::elf::{build_stack, load_elf64, ElfError};
use crate::memory::GuestMemory;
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
const SYS_CLONE: u64 = 220;
const SYS_EXECVE: u64 = 221;
const SYS_WAIT4: u64 = 260;
const SYS_KILL: u64 = 129;

const ECHILD: i64 = -10;
const WAIT_BLOCK: i64 = i64::MIN + 1;
const ENOENT: i64 = -2;
const ENOEXEC: i64 = -8;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

static NEXT_PID: AtomicI32 = AtomicI32::new(2);

/// One guest process: cpu + memory + vfs + signal state + its children.
pub struct Proc {
    pub pid: i32,
    pub cpu: Cpu,
    pub mem: GuestMemory,
    pub vfs: Vfs,
    pub sigs: SigState,
    pub pending_signals: VecDeque<i32>,
    pub children: Vec<Proc>,
    /// Encoded wait status once exited (exit code << 8, or killing signal).
    pub wait_status: Option<i32>,
}

impl Proc {
    pub fn new(rootfs: PathBuf) -> Self {
        Self {
            pid: 1,
            cpu: Cpu::default(),
            mem: GuestMemory::new(),
            vfs: Vfs::new(rootfs),
            sigs: SigState::default(),
            pending_signals: VecDeque::new(),
            children: Vec::new(),
            wait_status: None,
        }
    }

    pub fn load_elf(&mut self, data: &[u8], argv: &[&str], envp: &[&str]) -> Result<(), ElfError> {
        let pie_base = 0x0055_5555_5540_0000;
        let mut img = load_elf64(&mut self.mem, data, pie_base)?;
        let mut start_pc = img.entry;
        if let Some(interp_path) = img.interp.clone() {
            let host = self.vfs.resolve(&interp_path);
            if let Ok(interp_bytes) = std::fs::read(&host) {
                let interp_base = 0x0040_0080_0000;
                let interp_img = load_elf64(&mut self.mem, &interp_bytes, interp_base)?;
                img.interp_base = interp_base;
                start_pc = interp_img.entry;
            }
        }
        let sp = build_stack(&mut self.mem, &img, argv, envp, &[0x42; 16]);
        self.cpu = Cpu::new(start_pc, sp);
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
        let pos = self
            .pending_signals
            .iter()
            .position(|&s| !self.sigs.is_blocked(s))?;
        let sig = self.pending_signals.remove(pos)?;
        let handler = self.sigs.handler_of(sig);
        match handler {
            SIG_IGN => None,
            SIG_DFL => match sig {
                // Default-ignore signals
                17 | 23 | 28 => None,
                _ => {
                    self.wait_status = Some(sig);
                    Some(RunResult::Exited(128 + sig))
                }
            },
            h => {
                // Simplified delivery: signum in x0 (where the kernel puts
                // it) and the interrupted pc in x30, so a plain `ret`
                // resumes the guest. sp is left exactly as it was: the
                // interrupted function's epilogue pops its saved x29/x30
                // from slots relative to sp, and shifting sp by a fake
                // frame (the old sp-16 write) made it pop the wrong slots
                // on return — dash's wait4 epilogue loaded a stack-data
                // pointer as its return address and jumped into the argv
                // strings. (A real kernel frame + sigreturn trampoline,
                // which SA_SIGINFO handlers receive in x1/x2, is out of
                // scope.)
                self.cpu.wx(0, sig as u64, true);
                self.cpu.x[30] = self.cpu.pc;
                self.cpu.pc = h;
                None
            }
        }
    }

    fn do_clone(&mut self) -> i64 {
        let flags = self.cpu.rx(0);
        let child_stack = self.cpu.rx(1);
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[clone] pid={} flags={:#x} stack={:#x} pc={:#x}", self.pid, flags, child_stack, self.cpu.pc);
        }
        let mut child_cpu = self.cpu.clone();
        child_cpu.wx(0, 0, true);
        if child_stack != 0 {
            child_cpu.sp = child_stack;
        }
        if flags & 0x0008_0000 != 0 {
            // CLONE_SETTLS: tls argument is x4 on aarch64 clone
            child_cpu.tpidr_el0 = self.cpu.rx(4);
        }
        let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);
        let child = Proc {
            pid,
            cpu: child_cpu,
            mem: self.mem.clone(),
            vfs: self.vfs.fork_child(),
            sigs: SigState {
                handlers: self.sigs.handlers.clone(),
                blocked: self.sigs.blocked,
                uid: self.sigs.uid,
                euid: self.sigs.euid,
                gid: self.sigs.gid,
                egid: self.sigs.egid,
            },
            pending_signals: VecDeque::new(),
            children: Vec::new(),
            wait_status: None,
        };
        self.children.push(child);
        pid as i64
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
        let argv = self.read_strv(argv_ptr);
        let envp = self.read_strv(envp_ptr);
        let host = self.vfs.resolve(&path);
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[execve] pid={} path={} argv={:?}", self.pid, path, argv);
            if path.contains("sqv") {
                for a in argv.iter().skip(1) {
                    if a.starts_with("/tmp/") {
                        let hp = self.vfs.resolve(a);
                        eprintln!("[execve-sqv] {} size={:?}", a, std::fs::metadata(&hp).map(|m| m.len()));
                    }
                }
            }
        }
        let data = match std::fs::read(&host) {
            Ok(d) => d,
            Err(_) => return ENOENT,
        };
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
            let ihost = self.vfs.resolve(&interp_path);
            match std::fs::read(&ihost).and_then(|b| {
                load_elf64(&mut fresh, &b, 0x0040_0080_0000).map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e:?}"))
                })
            }) {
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
        self.mem = fresh;
        self.cpu = Cpu::new(start_pc, sp);
        self.sigs.on_exec();
        self.vfs.close_cloexec();
        self.pending_signals.clear();
        0 // unreachable on success: the new image runs from its entry
    }

    fn do_wait4(&mut self) -> i64 {
        let want_pid = self.cpu.rx(0) as i32;
        let status_ptr = self.cpu.rx(1);
        let options = self.cpu.rx(2) as i32;
        let idx = self
            .children
            .iter()
            .position(|c| want_pid == -1 || c.pid == want_pid);
        let Some(idx) = idx else {
            return ECHILD;
        };
        // WNOHANG and non-ready children both report 0 without reaping.
        if options & 1 != 0 && self.children[idx].wait_status.is_none() {
            return 0;
        }
        if self.children[idx].wait_status.is_none() {
            // Cooperative scheduler: let the runtime run the children and
            // suspend the parent at its wait4 svc.
            return WAIT_BLOCK;
        }
        let child = self.children.remove(idx);
        let status = child.wait_status.unwrap_or(0);
        self.vfs.stdout_buf.extend_from_slice(&child.vfs.stdout_buf);
        self.vfs.stderr_buf.extend_from_slice(&child.vfs.stderr_buf);
        self.pending_signals.push_back(SIGCHLD);
        // wait4's status is an int (4 bytes), not a long: writing 8
        // overwrote the 4 bytes after the caller's local and smashed
        // apt's stack canary.
        if status_ptr != 0
            && self.mem.write_u32(status_ptr, status as u32).is_err()
        {
            return -14;
        }
        child.pid as i64
    }

    /// Run this process alone for up to `budget` steps. A blocking syscall
    /// rewinds pc and returns Slice::Blocked so the runtime can switch to
    /// another process; Exited/Fault end the whole runtime.
    fn step_self(&mut self, budget: &mut usize) -> Slice {
        let mut recent = [0u64; 64];
        let mut idx = 0usize;
        let mut step = 0usize;
        while *budget > 0 {
            *budget -= 1;
            step += 1;
            if let Some(r) = self.deliver_signal() {
                return Slice::Done(r);
            }
            let cur_pc = self.cpu.pc;
            recent[idx & 63] = cur_pc;
            idx += 1;
            match self.cpu.step(&mut self.mem) {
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
                    match nr {
                        SYS_CLONE => {
                            let pid = self.do_clone();
                            self.cpu.wx(0, pid as u64, true);
                        }
                        SYS_EXECVE => {
                            let ret = self.do_execve();
                            self.cpu.wx(0, ret as u64, true);
                        }
                        SYS_KILL => {
                            let pid = self.cpu.rx(0) as i32;
                            let sig = self.cpu.rx(1) as i32;
                            let mut ret = -3i64; // ESRCH
                            for child in self.children.iter_mut() {
                                if child.pid == pid {
                                    if sig == 0 {
                                        ret = 0;
                                    } else {
                                        child.wait_status = Some(sig & 0x7f);
                                        child.vfs.close_all_fds();
                                        ret = 0;
                                    }
                                }
                            }
                            if ret != 0 && (pid == 1 || pid == 0 || pid < 0) {
                                ret = 0;
                            }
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
                            let res =
                                dispatch(&self.cpu, &mut self.mem, &mut self.vfs, &mut self.sigs);
                            if let SysOutcome::Continue(ret) = res {
                                if ret == WOULD_BLOCK {
                                    self.cpu.pc = cur_pc;
                                    return Slice::Blocked;
                                }
                                if std::env::var_os("AIXODIA_TRACE").is_some() {
                                    eprintln!(
                                        "[sys pid={} step={step}] nr={nr} a0={:#x} a1={:#x} -> {ret}",
                                        self.pid,
                                        self.cpu.rx(0),
                                        self.cpu.rx(1)
                                    );
                                }
                                self.cpu.wx(0, ret as u64, true);
                            } else if let SysOutcome::Exit(code) = res {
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
                            "[fault] pid={} pc={:#x} prev_insn={:#010x} lr={:#x} sp={:#x} x0={:#x} x1={:#x} x2={:#x} x3={:#x} x8={}",
                            self.pid, self.cpu.pc, w, self.cpu.rx(30), self.cpu.sp,
                            self.cpu.rx(0), self.cpu.rx(1), self.cpu.rx(2), self.cpu.rx(3), self.cpu.rx(8)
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
        for child in self.children.iter_mut() {
            if child.wait_status.is_some() {
                // Zombie waiting to be reaped: its fds are already closed.
                continue;
            }
            // One terminal serves parent and child alike.
            child.vfs.tty = self.vfs.tty.clone();
            let before = *budget;
            let outcome = child.step_self(budget);
            self.vfs.tty = child.vfs.tty.clone();
            self.vfs
                .pending_signals
                .append(&mut child.vfs.pending_signals);
            let sunk = *budget < before;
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
                    child.vfs.close_all_fds();
                    progress = true;
                }
                Slice::Budget => progress = true,
                Slice::Blocked => {
                    if sunk {
                        progress = true;
                    }
                }
            }
            if child.step_children(budget) {
                progress = true;
            }
            // Stream child output to the parent as it is produced.
            self.vfs.stdout_buf.extend_from_slice(&child.vfs.stdout_buf);
            child.vfs.stdout_buf.clear();
            self.vfs.stderr_buf.extend_from_slice(&child.vfs.stderr_buf);
            child.vfs.stderr_buf.clear();
            if *budget == 0 {
                return progress;
            }
        }
        progress
    }

    pub fn run(&mut self, max_steps: usize) -> RunResult {
        let mut budget = max_steps;
        loop {
            if budget == 0 {
                return RunResult::StepLimit;
            }
            let outcome = self.step_self(&mut budget);
            match outcome {
                Slice::Done(r) => return r,
                Slice::Blocked | Slice::Budget => {}
            }
            let child_progress = self.step_children(&mut budget);
            if matches!(outcome, Slice::Blocked) && !child_progress {
                return RunResult::StepLimit;
            }
            if budget == 0 {
                return RunResult::StepLimit;
            }
            if matches!(outcome, Slice::Budget) && !child_progress {
                return RunResult::StepLimit;
            }
        }
    }
}

enum Slice {
    Done(RunResult),
    Blocked,
    Budget,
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
}
