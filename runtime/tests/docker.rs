//! Docker-grade isolation: overlayfs copy-up/whiteout/merged
//! readdir, SysV IPC per namespace, cgroup2 limits, netlink dump
//! packing. Seccomp BPF unit tests live in src/seccomp.rs.

use std::path::PathBuf;

use aixodia_runtime::cpu::Cpu;
use aixodia_runtime::memory::GuestMemory;
use aixodia_runtime::syscall::{dispatch, SigState, SysOutcome};
use aixodia_runtime::vfs::Vfs;

fn make_vfs() -> (Vfs, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "aixodia-docker-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for d in [
        "proc", "sys", "dev", "etc", "root", "tmp", "mnt", "lower/sub", "upper", "work",
        "merged",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("lower/a.txt"), "lower-a").unwrap();
    std::fs::write(root.join("lower/b.txt"), "lower-b").unwrap();
    std::fs::write(root.join("lower/sub/c.txt"), "lower-c").unwrap();
    (Vfs::new(root.clone()), root)
}

fn read_fd(vfs: &mut Vfs, fd: i64) -> String {
    let data = vfs.read(fd as i32, 4096).unwrap();
    String::from_utf8_lossy(&data).into_owned()
}

#[test]
fn overlay_merged_copyup_whiteout() {
    let (mut vfs, root) = make_vfs();
    let r = vfs.mount_guest(
        "overlay",
        "/merged",
        "overlay",
        0,
        "lowerdir=/lower,upperdir=/upper,workdir=/work",
    );
    assert_eq!(r, 0);
    // Merged listing + read from lower.
    let fd = vfs.openat("/merged", 0);
    assert!(fd >= 0, "open merged dir {fd}");
    let dents = vfs.getdents(fd as i32, 8192).unwrap();
    let listing = String::from_utf8_lossy(&dents).into_owned();
    assert!(listing.contains("a.txt") && listing.contains("b.txt") && listing.contains("sub"));
    let fd = vfs.openat("/merged/a.txt", 0);
    assert_eq!(read_fd(&mut vfs, fd), "lower-a");
    // Write copies up; lower unchanged.
    let fd = vfs.openat("/merged/a.txt", 1);
    assert!(fd >= 0);
    assert_eq!(vfs.write(fd as i32, b"upper-a"), 7);
    vfs.close(fd as i32);
    assert_eq!(std::fs::read_to_string(root.join("upper/a.txt")).unwrap(), "upper-a");
    assert_eq!(std::fs::read_to_string(root.join("lower/a.txt")).unwrap(), "lower-a");
    // Delete creates a whiteout; merged view hides it, lower intact.
    assert_eq!(vfs.unlinkat(-100, "/merged/b.txt", 0), 0);
    assert!(root.join("upper/.wh.b.txt").exists());
    assert!(vfs.openat("/merged/b.txt", 0) < 0);
    assert_eq!(std::fs::read_to_string(root.join("lower/b.txt")).unwrap(), "lower-b");
    // Create lands in upper; mkdir too.
    let fd = vfs.openat("/merged/new.txt", 0o101);
    assert!(fd >= 0, "create new {fd}");
    vfs.write(fd as i32, b"new");
    vfs.close(fd as i32);
    assert_eq!(std::fs::read_to_string(root.join("upper/new.txt")).unwrap(), "new");
    assert_eq!(vfs.overlay_mkdir("/merged/newdir"), Some(0));
    assert!(root.join("upper/newdir").is_dir());
    // Recreate a whiteouted name clears the whiteout.
    let fd = vfs.openat("/merged/b.txt", 0o101);
    assert!(fd >= 0);
    vfs.write(fd as i32, b"back");
    vfs.close(fd as i32);
    assert!(!root.join("upper/.wh.b.txt").exists());
    assert_eq!(std::fs::read_to_string(root.join("upper/b.txt")).unwrap(), "back");
}

struct Guest {
    vfs: Vfs,
    mem: GuestMemory,
    sigs: SigState,
    base: u64,
}

impl Guest {
    fn new() -> (Guest, PathBuf) {
        let (vfs, root) = make_vfs();
        let mut mem = GuestMemory::new();
        let base = mem.map_anon(65536, aixodia_runtime::memory::Prot::RW);
        (Guest { vfs, mem, sigs: SigState::default(), base }, root)
    }
    fn call(&mut self, nr: u64, args: [u64; 6]) -> i64 {
        let mut cpu = Cpu::new(self.base, self.base + 65536);
        cpu.wx(8, nr, true);
        for (i, a) in args.iter().enumerate() {
            cpu.wx(i as u32, *a, true);
        }
        let mut info = aixodia_runtime::procfs::ProcInfo::new(1, "/bin/sh");
        info.ns_ids = self.vfs.ns.ids(self.vfs.mnt_ns_id());
        info.user_ns = std::rc::Rc::clone(&self.vfs.ns.user);
        info.ns_state = Some(self.vfs.ns.clone());
        self.vfs.set_current_process(info);
        match dispatch(&cpu, &mut self.mem, &mut self.vfs, &mut self.sigs, 1, 1) {
            SysOutcome::Continue(r) => r,
            SysOutcome::Exit(c) => panic!("exit {c}"),
            SysOutcome::Kill(sig) => panic!("seccomp kill {sig}"),
            SysOutcome::Trap => panic!("seccomp trap"),
        }
    }
}

#[test]
fn sysv_shm_sem_msg_roundtrip() {
    let (mut g, _root) = Guest::new();
    let base = g.base;
    // shmget(IPC_PRIVATE, 4096, IPC_CREAT|0600)
    let shmid = g.call(194, [0, 4096, 0o1000 | 0o600, 0, 0, 0]);
    assert!(shmid >= 0, "shmget {shmid}");
    let addr = g.call(196, [shmid as u64, 0, 0, 0, 0, 0]);
    assert!(addr > 0, "shmat {addr}");
    g.mem.write_bytes(addr as u64, b"hello-shm").unwrap();
    assert_eq!(g.mem.read_bytes(addr as u64, 9).unwrap(), b"hello-shm");
    assert_eq!(g.call(197, [addr as u64, 0, 0, 0, 0, 0]), 0);
    assert_eq!(g.call(195, [shmid as u64, 0, 0, 0, 0, 0]), 0);
    // semget + SETVAL/GETVAL + semop
    let semid = g.call(190, [0, 1, 0o1000 | 0o600, 0, 0, 0]);
    assert!(semid >= 0);
    assert_eq!(g.call(191, [semid as u64, 0, 16, 1, 0, 0]), 0); // SETVAL 1
    assert_eq!(g.call(191, [semid as u64, 0, 12, 0, 0, 0]), 1); // GETVAL
    g.mem.write_bytes(base, &[0, 0, 0xff, 0xff, 0, 0]).unwrap(); // sembuf{0,-1,0}
    assert_eq!(g.call(193, [semid as u64, base, 1, 0, 0, 0]), 0);
    assert_eq!(g.call(191, [semid as u64, 0, 12, 0, 0, 0]), 0);
    // Blocking semop with IPC_NOWAIT -> EAGAIN
    g.mem.write_bytes(base, &[0, 0, 0xff, 0xff, 0, 0o4000u16 as u8]).unwrap();
    let mut sb = [0u8; 6];
    sb[2..4].copy_from_slice(&(-1i16).to_le_bytes());
    sb[4..6].copy_from_slice(&(0o4000i16).to_le_bytes());
    g.mem.write_bytes(base, &sb).unwrap();
    assert_eq!(g.call(193, [semid as u64, base, 1, 0, 0, 0]), -11);
    assert_eq!(g.call(191, [semid as u64, 0, 0, 0, 0, 0]), 0); // IPC_RMID
    // msgget/msgsnd/msgrcv
    let msgid = g.call(186, [0, 0o1000 | 0o600, 0, 0, 0, 0]);
    assert!(msgid >= 0);
    g.mem.write_u64(base, 7).unwrap();
    g.mem.write_bytes(base + 8, b"ping").unwrap();
    assert_eq!(g.call(189, [msgid as u64, base, 4, 0, 0, 0]), 0);
    let n = g.call(188, [msgid as u64, base + 64, 32, 7, 0, 0]);
    assert_eq!(n, 4);
    assert_eq!(g.mem.read_bytes(base + 72, 4).unwrap(), b"ping");
    assert_eq!(g.call(187, [msgid as u64, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn netlink_dump_is_one_datagram_with_done() {
    let (mut g, _root) = Guest::new();
    let base = g.base;
    // socket(AF_NETLINK=16, SOCK_RAW=3, NETLINK_ROUTE=0)
    let fd = g.call(198, [16, 3, 0, 0, 0, 0]);
    assert!(fd >= 0, "socket {fd}");
    // bind sockaddr_nl port 0 -> assigned ns_pid (1)
    g.mem.write_u16(base + 2048, 16).unwrap();
    assert_eq!(g.call(200, [fd as u64, base + 2048, 12, 0, 0, 0]), 0);
    // RTM_GETLINK dump request: nlmsghdr + ifinfomsg
    let mut req = vec![0u8; 32];
    req[0..4].copy_from_slice(&32u32.to_le_bytes());
    req[4..6].copy_from_slice(&18u16.to_le_bytes()); // RTM_GETLINK
    req[6..8].copy_from_slice(&0x301u16.to_le_bytes()); // NLM_F_REQUEST|DUMP
    req[8..12].copy_from_slice(&42u32.to_le_bytes()); // seq
    g.mem.write_bytes(base, &req).unwrap();
    assert_eq!(g.call(206, [fd as u64, base, 32, 0, 0, 0]), 32); // sendto
    // recvfrom into base+1024, addr at base+4096
    let n = g.call(207, [fd as u64, base + 1024, 4096, 0, base + 4096, base + 4112]);
    assert!(n > 16, "recvfrom {n}");
    let data = g.mem.read_bytes(base + 1024, n as usize).unwrap();
    // Walk messages: lo, eth0, NLMSG_DONE — all in this datagram.
    let mut types = Vec::new();
    let mut off = 0;
    while off + 16 <= data.len() {
        let len = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        let ty = u16::from_le_bytes(data[off + 4..off + 6].try_into().unwrap());
        let seq = u32::from_le_bytes(data[off + 8..off + 12].try_into().unwrap());
        assert_eq!(seq, 42);
        // nlmsg_pid must be the recipient portid or libmnl drops it.
        assert_eq!(u32::from_le_bytes(data[off + 12..off + 16].try_into().unwrap()), 1);
        types.push(ty);
        off += (len + 3) & !3;
    }
    assert_eq!(types, vec![16, 16, 3], "NEWLINK,NEWLINK,DONE in one datagram");
    // Source sockaddr_nl: family 16, port 0.
    let src = g.mem.read_bytes(base + 4096, 12).unwrap();
    assert_eq!(u16::from_le_bytes(src[0..2].try_into().unwrap()), 16);
    assert_eq!(u32::from_le_bytes(src[4..8].try_into().unwrap()), 0);
}

#[test]
fn cgroup_limits_write_read() {
    let (mut vfs, _root) = make_vfs();
    assert_eq!(vfs.mount_guest("cgroup2", "/mnt", "cgroup2", 0, ""), 0);
    let mut info = aixodia_runtime::procfs::ProcInfo::new(1, "/bin/sh");
    info.ns_state = Some(vfs.ns.clone());
    info.ns_ids = vfs.ns.ids(vfs.mnt_ns_id());
    vfs.set_current_process(info);
    let fd = vfs.openat("/mnt/pids.max", 1);
    assert!(fd >= 0, "open pids.max {fd}");
    assert!(vfs.write(fd as i32, b"5\n") > 0);
    vfs.close(fd as i32);
    assert_eq!(vfs.ns.cgroup.limits.borrow().pids_max, Some(5));
    let fd = vfs.openat("/mnt/pids.max", 0);
    assert_eq!(read_fd(&mut vfs, fd), "5\n");
    let fd = vfs.openat("/mnt/memory.max", 1);
    assert!(vfs.write(fd as i32, b"max\n") > 0);
    assert_eq!(vfs.ns.cgroup.limits.borrow().memory_max, None);
    let fd = vfs.openat("/mnt/cpu.max", 1);
    assert!(vfs.write(fd as i32, b"50000 100000\n") > 0);
    assert_eq!(vfs.ns.cgroup.limits.borrow().cpu_max, "50000 100000");
}
