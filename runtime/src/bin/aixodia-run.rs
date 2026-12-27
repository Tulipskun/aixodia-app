use aixodia_runtime::runtime::{RunResult, Runtime};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: aixodia-run <rootfs> <guest_elf> [arg...]");
        std::process::exit(2);
    }
    let rootfs = PathBuf::from(&args[1]);
    let guest_elf = &args[2];
    let argv: Vec<&str> = args[2..].iter().map(|s| s.as_str()).collect();
    let mut rt = Runtime::new(rootfs);
    let host_elf = rt.proc.vfs.resolve(guest_elf);
    let data = std::fs::read(&host_elf).unwrap_or_else(|e| panic!("read {host_elf:?}: {e}"));
    rt.load_elf(
        &data,
        &argv,
        &["TERM=xterm-256color", "HOME=/root", "PATH=/usr/bin:/bin"],
    )
    .expect("load_elf");
    let steps = std::env::var("AIXODIA_STEPS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(2_000_000);
    let res = rt.run(steps);
    if !rt.proc.vfs.stdout_buf.is_empty() {
        print!("{}", String::from_utf8_lossy(&rt.proc.vfs.stdout_buf));
    }
    if !rt.proc.vfs.stderr_buf.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&rt.proc.vfs.stderr_buf));
    }
    eprintln!(
        "[aixodia-run] result={res:?} pc={:#x} x8(sys)={}",
        rt.proc.cpu.pc,
        rt.proc.cpu.rx(8)
    );
    if let RunResult::Exited(code) = res {
        std::process::exit(code);
    }
}
