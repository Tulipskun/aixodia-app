//! Namespace foundation tests: user/pid/net/ipc/cgroup/uts
//! unshare, uid/gid mapping rules, credential/capability rules,
//! net namespace loopback isolation, setns via ns fds, and
//! pivot_root/chroot mount preservation.

use std::net::SocketAddr;
use std::path::PathBuf;

use aixodia_runtime::cpu::Cpu;
use aixodia_runtime::memory::GuestMemory;
use aixodia_runtime::namespace::{
    UserNs, CLONE_NEWCGROUP, CLONE_NEWIPC, CLONE_NEWNET, CLONE_NEWNS, CLONE_NEWPID,
    CLONE_NEWUSER, CLONE_NEWUTS, OVERFLOW_ID,
};
use aixodia_runtime::syscall::{dispatch, SigState, SysOutcome};
use aixodia_runtime::vfs::Vfs;

fn make_vfs() -> (Vfs, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "aixodia-ns-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for d in ["proc", "sys", "dev", "etc", "root", "tmp", "mnt", "newroot/oldroot", "newroot/proc"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("etc/hostname"), "guest\n").unwrap();
    (Vfs::new(root.clone()), root)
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
        (
            Guest {
                vfs,
                mem,
                sigs: SigState::default(),
                base,
            },
            root,
        )
    }
    fn call(&mut self, nr: u64, args: [u64; 6]) -> i64 {
        let mut cpu = Cpu::new(self.base, self.base + 65536);
        cpu.wx(8, nr, true);
        for (i, a) in args.iter().enumerate() {
            cpu.wx(i as u32, *a, true);
        }
        // Keep the Vfs identity snapshot in step, as the runtime
        // does before path-facing syscalls.
        let mut info = aixodia_runtime::procfs::ProcInfo::new(1, "/bin/sh");
        info.ns_ids = self.vfs.ns.ids(self.vfs.mnt_ns_id());
        info.user_ns = std::rc::Rc::clone(&self.vfs.ns.user);
        info.uid = self.sigs.uid;
        info.euid = self.sigs.euid;
        info.gid = self.sigs.gid;
        info.egid = self.sigs.egid;
        info.cap_eff = self.sigs.cap_eff;
        info.net_initial = self.vfs.ns.net.initial;
        info.lo_up = self.vfs.ns.net.lo_up.get();
        self.vfs.set_current_process(info);
        match dispatch(&cpu, &mut self.mem, &mut self.vfs, &mut self.sigs, 1, 1) {
            SysOutcome::Continue(r) => r,
            SysOutcome::Exit(c) => panic!("exit {c}"),
            SysOutcome::Kill(sig) => panic!("seccomp kill {sig}"),
            SysOutcome::Trap => panic!("seccomp trap"),
        }
    }
    fn write_str(&mut self, off: u64, s: &str) -> u64 {
        let at = self.base + off;
        self.mem.write_bytes(at, s.as_bytes()).unwrap();
        self.mem.write_bytes(at + s.len() as u64, &[0]).unwrap();
        at
    }
    fn open_write(&mut self, path: &str, data: &str) -> i64 {
        let p = self.write_str(0x1000, path);
        let fd = self.call(56, [(-100i64) as u64, p, 1, 0, 0, 0]); // openat O_WRONLY
        if fd < 0 {
            return fd;
        }
        let d = self.write_str(0x2000, data);
        let r = self.call(64, [fd as u64, d, data.len() as u64, 0, 0, 0]);
        self.call(57, [fd as u64, 0, 0, 0, 0, 0]);
        r
    }
    fn read_file(&mut self, path: &str) -> String {
        let p = self.write_str(0x1000, path);
        let fd = self.call(56, [(-100i64) as u64, p, 0, 0, 0, 0]);
        assert!(fd >= 0, "open {path} -> {fd}");
        let buf = self.base + 0x3000;
        let n = self.call(63, [fd as u64, buf, 4096, 0, 0, 0]);
        assert!(n >= 0, "read {path} -> {n}");
        let data = self.mem.read_bytes(buf, n as usize).unwrap();
        self.call(57, [fd as u64, 0, 0, 0, 0, 0]);
        String::from_utf8_lossy(&data).into_owned()
    }
}

#[test]
fn user_ns_mapping_rules() {
    let parent = UserNs::initial();
    let child = UserNs::new_child(&parent, 1000);
    // Nothing mapped yet: creator shows as overflow.
    assert_eq!(child.uid_out(1000), OVERFLOW_ID);
    // Unprivileged writer maps exactly its own id.
    assert_eq!(child.write_map(true, "0 1000 1\n", false, Some(1000)), 0);
    assert_eq!(child.uid_out(1000), 0);
    assert_eq!(child.uid_in(0), Some(1000));
    assert_eq!(child.uid_in(1), None);
    // Write-once.
    assert!(child.write_map(true, "0 1000 1\n", true, None) < 0);
    // gid_map needs setgroups=deny for unprivileged writers.
    assert!(child.write_map(false, "0 1000 1\n", false, Some(1000)) < 0);
    assert_eq!(child.write_setgroups("deny"), 0);
    assert_eq!(child.write_map(false, "0 1000 1\n", false, Some(1000)), 0);
    assert_eq!(child.gid_out(1000), 0);
    // Overlapping extents are rejected.
    let child2 = UserNs::new_child(&parent, 0);
    assert!(child2.write_map(true, "0 0 10\n5 20 10\n", true, None) < 0);
    assert_eq!(child2.write_map(true, "0 0 10\n10 20 10\n", true, None), 0);
    assert_eq!(child2.uid_out(25), 15);
}

#[test]
fn unshare_user_mount_uts_net_and_map_root() {
    let (mut g, _root) = Guest::new();
    let flags = CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWNET | CLONE_NEWIPC
        | CLONE_NEWCGROUP;
    assert_eq!(g.call(97, [flags, 0, 0, 0, 0, 0]), 0);
    // Before mapping, getuid is overflow; caps are full inside.
    assert_eq!(g.call(174, [0; 6]), OVERFLOW_ID as i64);
    assert_eq!(g.open_write("/proc/self/setgroups", "deny"), 4);
    assert_eq!(g.open_write("/proc/self/uid_map", "0 0 1\n"), 6);
    assert_eq!(g.open_write("/proc/self/gid_map", "0 0 1\n"), 6);
    assert_eq!(g.call(174, [0; 6]), 0); // getuid root inside
    assert_eq!(g.call(175, [0; 6]), 0);
    let status = g.read_file("/proc/self/status");
    assert!(status.contains("Uid:\t0\t0"), "status:\n{status}");
    assert!(status.contains("CapEff:\t000001ffffffffff"), "status:\n{status}");
    // Hostname is ours to change in the new uts namespace.
    let name = g.write_str(0x4000, "box");
    assert_eq!(g.call(161, [name, 3, 0, 0, 0, 0]), 0);
    assert_eq!(g.vfs.hostname(), "box");
    // Mount tmpfs in the new mount namespace.
    let src = g.write_str(0x4100, "tmpfs");
    let tgt = g.write_str(0x4200, "/tmp");
    assert_eq!(g.call(40, [src, tgt, src, 0, 0, 0]), 0);
    assert_eq!(g.open_write("/tmp/hello", "x"), -2); // no O_CREAT: ENOENT
    let p = g.write_str(0x4300, "/tmp/hello");
    let fd = g.call(56, [(-100i64) as u64, p, 0o100 | 2, 0o644, 0, 0]);
    assert!(fd >= 0, "tmpfs create {fd}");
    // /proc/net/dev shows loopback only in the new net namespace.
    let dev = g.read_file("/proc/net/dev");
    assert!(dev.contains("lo:"), "{dev}");
    assert!(!dev.contains("eth0"), "{dev}");
    // ns links differ from the initial namespace ids.
    let p = g.write_str(0x4400, "/proc/self/ns/user");
    let buf = g.base + 0x4500;
    let n = g.call(78, [(-100i64) as u64, p, buf, 128, 0, 0]);
    assert!(n > 0);
    let target = String::from_utf8_lossy(&g.mem.read_bytes(buf, n as usize).unwrap()).into_owned();
    assert!(target.starts_with("user:["), "{target}");
    assert!(!target.contains("4026531837"), "still initial user ns: {target}");
}

#[test]
fn credential_rules_and_cap_drop() {
    let (mut g, _root) = Guest::new();
    // Root may setuid anywhere in the initial namespace.
    assert_eq!(g.call(146, [1000, 0, 0, 0, 0, 0]), 0);
    assert_eq!(g.call(174, [0; 6]), 1000);
    // Capabilities dropped with the setuid away from root.
    assert_eq!(g.sigs.cap_eff, 0);
    // No longer privileged: mount and setuid(0) are EPERM.
    let src = g.write_str(0x1000, "tmpfs");
    let tgt = g.write_str(0x1100, "/tmp");
    assert_eq!(g.call(40, [src, tgt, src, 0, 0, 0]), -1);
    assert_eq!(g.call(146, [0, 0, 0, 0, 0, 0]), -1);
    // Unshare user+mount as nobody works and grants caps inside.
    assert_eq!(g.call(97, [CLONE_NEWUSER | CLONE_NEWNS, 0, 0, 0, 0, 0]), 0);
    assert!(g.sigs.cap_eff != 0);
    assert_eq!(g.open_write("/proc/self/uid_map", "0 1000 1\n"), 9);
    assert_eq!(g.call(174, [0; 6]), 0);
    // setgroups is denied by default state? No: allow until deny
    // is written; gid_map write must fail first.
    // gid is still 0 in the parent namespace (only uid changed).
    assert!(g.open_write("/proc/self/gid_map", "0 0 1\n") < 0);
    assert_eq!(g.open_write("/proc/self/setgroups", "deny"), 4);
    assert_eq!(g.open_write("/proc/self/gid_map", "0 0 1\n"), 6);
    // setgroups(2) now EPERM because of the deny.
    assert_eq!(g.call(159, [0, 0, 0, 0, 0, 0]), -1);
}

#[test]
fn prctl_and_capset() {
    let (mut g, _root) = Guest::new();
    assert_eq!(g.call(167, [39, 0, 0, 0, 0, 0]), 0); // GET_NO_NEW_PRIVS
    assert_eq!(g.call(167, [38, 1, 0, 0, 0, 0]), 0); // SET_NO_NEW_PRIVS
    assert_eq!(g.call(167, [39, 0, 0, 0, 0, 0]), 1);
    assert_eq!(g.call(167, [38, 0, 0, 0, 0, 0]), -22); // cannot clear
    // Bounding set drop is real and readable back.
    assert_eq!(g.call(167, [23, 21, 0, 0, 0, 0]), 1); // CAPBSET_READ SYS_ADMIN
    assert_eq!(g.call(167, [24, 21, 0, 0, 0, 0]), 0); // CAPBSET_DROP
    assert_eq!(g.call(167, [23, 21, 0, 0, 0, 0]), 0);
    // Unknown prctl option is EINVAL; seccomp is implemented:
    // PR_GET_SECCOMP reports mode 0 before any filter.
    assert_eq!(g.call(167, [9999, 0, 0, 0, 0, 0]), -22);
    assert_eq!(g.call(167, [21, 0, 0, 0, 0, 0]), 0); // PR_GET_SECCOMP
    assert_eq!(g.call(277, [99, 0, 0, 0, 0, 0]), -22); // bad operation
}

#[test]
fn net_ns_loopback_isolation() {
    let (mut g, _root) = Guest::new();
    // Parent-namespace listener on a host loopback port.
    let parent_listener = g.vfs.open_socket(2, 1);
    assert!(parent_listener >= 0);
    let addr: SocketAddr = "127.0.0.1:18123".parse().unwrap();
    assert_eq!(g.vfs.socket_bind(parent_listener as i32, addr), 0);
    assert_eq!(g.vfs.socket_listen(parent_listener as i32), 0);

    // Enter an isolated net namespace (socket created before the
    // unshare stays in the parent namespace).
    assert_eq!(g.call(97, [CLONE_NEWUSER | CLONE_NEWNET, 0, 0, 0, 0, 0]), 0);
    // Same port binds fine inside: no collision with the parent.
    let listener = g.vfs.open_socket(2, 1);
    assert_eq!(g.vfs.socket_bind(listener as i32, addr), 0);
    assert_eq!(g.vfs.socket_listen(listener as i32), 0);
    // Loopback is down: connect is ENETUNREACH until lo is up.
    let client = g.vfs.open_socket(2, 1);
    assert_eq!(g.vfs.socket_connect(client as i32, addr), -101);
    g.vfs.ns.net.lo_up.set(true);
    assert_eq!(g.vfs.socket_connect(client as i32, addr), 0);
    // Accept inside, exchange bytes.
    let (server, peer) = g.vfs.socket_accept(listener as i32, 0).unwrap();
    assert!(peer.is_some());
    assert_eq!(g.vfs.write(client as i32, b"ping"), 4);
    assert_eq!(g.vfs.read(server, 16).unwrap(), b"ping");
    assert_eq!(g.vfs.write(server, b"pong"), 4);
    assert_eq!(g.vfs.read(client as i32, 16).unwrap(), b"pong");
    // External addresses are unreachable from inside.
    let ext = g.vfs.open_socket(2, 1);
    let ext_addr: SocketAddr = "8.8.8.8:53".parse().unwrap();
    assert_eq!(g.vfs.socket_connect(ext as i32, ext_addr), -101);
    // A port with no listener inside refuses, even though the
    // parent namespace might have one.
    let refused = g.vfs.open_socket(2, 1);
    let no_addr: SocketAddr = "127.0.0.1:18124".parse().unwrap();
    assert_eq!(g.vfs.socket_connect(refused as i32, no_addr), -111);
}

#[test]
fn setns_via_ns_fd() {
    let (mut g, _root) = Guest::new();
    // Save the initial uts namespace, unshare a new one, change
    // hostname, then setns back.
    let p = g.write_str(0x1000, "/proc/self/ns/uts");
    let ns_fd = g.call(56, [(-100i64) as u64, p, 0, 0, 0, 0]);
    assert!(ns_fd >= 0, "open ns fd {ns_fd}");
    assert_eq!(g.call(97, [CLONE_NEWUTS, 0, 0, 0, 0, 0]), 0);
    assert_eq!(g.vfs.set_hostname("isolated"), 0);
    assert_eq!(g.vfs.hostname(), "isolated");
    assert_eq!(g.call(268, [ns_fd as u64, CLONE_NEWUTS, 0, 0, 0, 0]), 0);
    assert_eq!(g.vfs.hostname(), "aixodia");
    // Wrong nstype is EINVAL; a regular fd is EINVAL.
    assert_eq!(g.call(268, [ns_fd as u64, CLONE_NEWNET, 0, 0, 0, 0]), -22);
    assert_eq!(g.call(268, [1, 0, 0, 0, 0, 0]), -22);
}

#[test]
fn pivot_root_and_chroot_keep_mounts() {
    let (mut g, root) = Guest::new();
    // Bind newroot onto itself (pivot_root requirement), mount
    // proc inside it, pivot, and check proc survived.
    assert_eq!(g.call(97, [CLONE_NEWUSER | CLONE_NEWNS, 0, 0, 0, 0, 0]), 0);
    let src = g.write_str(0x1000, "/newroot");
    assert_eq!(g.call(40, [src, src, 0, 4096, 0, 0]), 0); // MS_BIND
    let proc_src = g.write_str(0x1100, "proc");
    let proc_tgt = g.write_str(0x1200, "/newroot/proc");
    assert_eq!(g.call(40, [proc_src, proc_tgt, proc_src, 0, 0, 0]), 0);
    let put_old = g.write_str(0x1300, "/newroot/oldroot");
    assert_eq!(g.call(41, [src, put_old, 0, 0, 0, 0]), 0);
    let status = g.read_file("/proc/self/status");
    assert!(status.contains("Name:"), "{status}");
    // Old root is visible under /oldroot until unmounted.
    let mounts = g.read_file("/proc/mounts");
    assert!(mounts.contains("/oldroot"), "mounts:\n{mounts}");
    let old = g.write_str(0x1400, "/oldroot");
    assert_eq!(g.call(39, [old, 2, 0, 0, 0, 0]), 0); // umount2 MNT_DETACH-ish
    let _ = root;
}

#[test]
fn pid_ns_unshare_children_only() {
    let (mut g, _root) = Guest::new();
    // unshare(NEWPID) does not move the caller.
    assert_eq!(g.call(97, [CLONE_NEWUSER | CLONE_NEWPID, 0, 0, 0, 0, 0]), 0);
    assert_eq!(g.vfs.ns.pid.id, 4026531836);
    assert_ne!(g.vfs.ns.pid_children.id, 4026531836);
}
