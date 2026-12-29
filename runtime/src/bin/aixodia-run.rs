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
        &[
            "TERM=xterm-256color",
            "HOME=/root",
            // sbin included: dpkg maintainer scripts call
            // start-stop-daemon/update-alternatives from /usr/sbin,
            // and a PATH without it fails installs outright.
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ],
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
    if std::env::var_os("AIXODIA_DUMP").is_some() {
        eprintln!("[dump] pc={:#x} sp={:#x} nzcv={:?}", rt.proc.cpu.pc, rt.proc.cpu.sp, rt.proc.cpu.pstate);
        for (i, x) in rt.proc.cpu.x.iter().enumerate() {
            eprintln!("[dump] x{i}={x:#x}");
        }
        for (base, len) in [
            (0x0040_0000_0000u64, 0x10_0000u64),
            (0x5555_5555_4000_0000, 0x10_0000),
            (0x0070_0000_0000, 0x40_0000),
            (0x007f_fff0_0000, 0x10_0000),
        ] {
            let mut hash = 0xcbf29ce484222325u64;
            let mut page = base;
            while page < base + len {
                if let Ok(bytes) = rt.proc.mem.read_bytes(page, 4096) {
                    for b in bytes {
                        hash ^= u64::from(b);
                        hash = hash.wrapping_mul(0x100000001b3);
                    }
                }
                page += 4096;
            }
            eprintln!("[dump] mem {base:#x} hash {hash:#x}");
        }
    }
    if std::env::var_os("AIXODIA_NATIVE_STATS").is_some() {
        eprintln!("[native] (segments,insns,misses,fallbacks,blocks)={:?}", aixodia_runtime::runtime::native_stats());
    }
    if std::env::var_os("AIXODIA_DBT_STATS").is_some() {
        eprintln!("[dbt] {:?}", rt.dbt_stats());
    }
    if std::env::var_os("AIXODIA_PROFILE").is_some() {
        eprintln!(
            "[profile] {:?} shared_dbt_blocks={} shared_totals(translations,adoptions,translate_ns,adopt_ns)={:?}",
            aixodia_runtime::runtime::profile(),
            aixodia_runtime::dbt::shared_cache_len(),
            aixodia_runtime::dbt::shared_totals()
        );
        eprintln!(
            "[profile] top syscalls (nr,count,ns): {:?}",
            aixodia_runtime::runtime::syscall_profile_top(10)
        );
        eprintln!(
            "[profile] top fallbacks (masked_encoding,count): {:?}",
            rt.proc
                .top_fallbacks(10)
                .iter()
                .map(|(k, c)| (format!("{k:#010x}"), c))
                .collect::<Vec<_>>()
        );
    }
    if let RunResult::Exited(code) = res {
        std::process::exit(code);
    }
}
