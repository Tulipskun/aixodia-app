use std::path::PathBuf;

use crate::cpu::{Cpu, Step};
use crate::elf::{build_stack, load_elf64, ElfError};
use crate::memory::GuestMemory;
use crate::syscall::{dispatch, SysOutcome};
use crate::vfs::Vfs;

#[derive(Debug, PartialEq, Eq)]
pub enum RunResult {
    Exited(i32),
    StepLimit,
    Fault(String),
}

pub struct Runtime {
    pub mem: GuestMemory,
    pub cpu: Cpu,
    pub vfs: Vfs,
}

impl Runtime {
    pub fn new(rootfs: PathBuf) -> Self {
        Self {
            mem: GuestMemory::new(),
            cpu: Cpu::default(),
            vfs: Vfs::new(rootfs),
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

    pub fn run(&mut self, max_steps: usize) -> RunResult {
        let mut recent = [0u64; 16];
        let mut idx = 0usize;
        for step in 0..max_steps {
            let cur_pc = self.cpu.pc;
            recent[idx & 15] = cur_pc;
            idx += 1;
            match self.cpu.step(&mut self.mem) {
                Step::Continue => {}
                Step::Syscall(_) => {
                    let nr = self.cpu.rx(8);
                    let res = dispatch(&self.cpu, &mut self.mem, &mut self.vfs);
                    if let SysOutcome::Continue(ret) = res {
                        eprintln!(
                            "[sys step={step}] nr={nr} a0={:#x} a1={:#x} -> {ret}",
                            self.cpu.rx(0),
                            self.cpu.rx(1)
                        );
                        self.cpu.wx(0, ret as u64, true);
                    } else if let SysOutcome::Exit(code) = res {
                        return RunResult::Exited(code);
                    }
                }
                Step::Brk(imm) => {
                    return RunResult::Fault(format!("brk #{imm} at {:#x}", self.cpu.pc))
                }
                Step::Fault(e) => {
                    let trace: Vec<String> = (0..16)
                        .map(|i| format!("{:#x}", recent[(idx + i) & 15]))
                        .collect();
                    eprintln!("[trace] {}", trace.join(" -> "));
                    eprintln!(
                        "[regs] lr={:#x} sp={:#x} x0={:#x} x1={:#x}",
                        self.cpu.rx(30),
                        self.cpu.sp,
                        self.cpu.rx(0),
                        self.cpu.rx(1)
                    );
                    return RunResult::Fault(format!(
                        "mem fault {e:?} at {:#x} (step={step})",
                        self.cpu.pc
                    ));
                }
                Step::Undefined(i, pc) => {
                    return RunResult::Fault(format!(
                        "undefined {i:#010x} at {pc:#x} (step={step})"
                    ))
                }
            }
        }
        RunResult::StepLimit
    }
}
