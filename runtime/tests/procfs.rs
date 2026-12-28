//! Tests for the virtual /proc, /sys and mount-table layer.
//!
//! Written against the public API of `aixodia_runtime::procfs` and the
//! guest-filesystem integration points on `aixodia_runtime::vfs::Vfs`.

use aixodia_runtime::procfs::{
    normalize_guest_path, render_cmdline, render_stat, render_status, MountTable, ProcInfo,
    GUEST_SMOKE_COMMANDS,
};
use aixodia_runtime::vfs::Vfs;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// ---------------------------------------------------------------------------
// MountTable
// ---------------------------------------------------------------------------

#[test]
fn mount_table_defaults() {
    let table = MountTable::new();
    let mounts = table.mounts();
    assert!(mounts.len() >= 5, "expected at least the default mounts");

    for (target, fstype) in [
        ("/", "rootfs"),
        ("/proc", "proc"),
        ("/sys", "sysfs"),
        ("/dev", "devtmpfs"),
        ("/dev/pts", "devpts"),
    ] {
        assert!(
            mounts
                .iter()
                .any(|m| m.target == target && m.fstype == fstype),
            "missing default mount {target} ({fstype})"
        );
    }
}

#[test]
fn mount_table_resolve_longest_prefix() {
    let table = MountTable::new();

    let (mount, rel) = table.resolve("/proc/self/status").expect("resolves");
    assert_eq!(mount.target, "/proc");
    assert_eq!(mount.fstype, "proc");
    assert_eq!(rel, "self/status");

    let (mount, rel) = table.resolve("/usr/bin").expect("resolves");
    assert_eq!(mount.target, "/");
    assert_eq!(rel, "usr/bin");

    // Exactly at a mount root: empty relative path.
    let (mount, rel) = table.resolve("/proc").expect("resolves");
    assert_eq!(mount.target, "/proc");
    assert_eq!(rel, "");

    // Prefix must match on a path-component boundary: /procx is not /proc.
    let (mount, rel) = table.resolve("/procx").expect("resolves");
    assert_eq!(mount.target, "/");
    assert_eq!(rel, "procx");

    // Nested mount wins over its parent.
    let (mount, rel) = table.resolve("/dev/pts/0").expect("resolves");
    assert_eq!(mount.target, "/dev/pts");
    assert_eq!(mount.fstype, "devpts");
    assert_eq!(rel, "0");

    let (mount, rel) = table.resolve("/sys/devices/system/cpu/online").expect("resolves");
    assert_eq!(mount.target, "/sys");
    assert_eq!(rel, "devices/system/cpu/online");
}

#[test]
fn mount_and_umount_proc() {
    let mut table = MountTable::new();

    table
        .mount("proc", "/mnt/proc", "proc", 0, "")
        .expect("mounting proc should succeed");

    let (mount, rel) = table.resolve("/mnt/proc/cpuinfo").expect("resolves");
    assert_eq!(mount.target, "/mnt/proc");
    assert_eq!(mount.fstype, "proc");
    assert_eq!(rel, "cpuinfo");

    table
        .umount("/mnt/proc", 0)
        .expect("umounting proc should succeed");

    // After umount the path falls back to the root mount.
    let (mount, rel) = table.resolve("/mnt/proc/cpuinfo").expect("resolves");
    assert_eq!(mount.target, "/");
    assert_eq!(rel, "mnt/proc/cpuinfo");
}

#[test]
fn mount_and_umount_errors() {
    let mut table = MountTable::new();

    // Unsupported filesystem type: ENODEV.
    assert_eq!(table.mount("/dev/sda1", "/mnt", "ext4", 0, ""), Err(-19));

    // Umounting something that is not a mountpoint: EINVAL.
    assert_eq!(table.umount("/usr", 0), Err(-22));
    assert_eq!(table.umount("/mnt/proc", 0), Err(-22));

    // The root mount cannot be unmounted: EBUSY.
    assert_eq!(table.umount("/", 0), Err(-16));
}

#[test]
fn render_mounts_and_mountinfo() {
    let table = MountTable::new();

    let mounts = table.render_mounts();
    assert!(
        mounts.contains("proc /proc proc"),
        "/proc/mounts should list the proc mount, got:\n{mounts}"
    );
    assert!(mounts.contains("/sys sysfs"), "got:\n{mounts}");
    assert!(mounts.contains("/dev devtmpfs"), "got:\n{mounts}");

    let mountinfo = table.render_mountinfo();
    assert!(mountinfo.contains("/proc"), "got:\n{mountinfo}");
    assert!(mountinfo.contains("- proc proc"), "got:\n{mountinfo}");
}

// ---------------------------------------------------------------------------
// Path normalization
// ---------------------------------------------------------------------------

#[test]
fn normalize_guest_path_cases() {
    // Relative paths resolve against the cwd.
    assert_eq!(normalize_guest_path("/root", "file"), "/root/file");
    assert_eq!(normalize_guest_path("/", "proc/self"), "/proc/self");
    assert_eq!(normalize_guest_path("/root", "."), "/root");
    assert_eq!(normalize_guest_path("/root", "./file"), "/root/file");

    // `..` walks up, and clamps at the root.
    assert_eq!(normalize_guest_path("/root/sub", "../file"), "/root/file");
    assert_eq!(normalize_guest_path("/a/b", "../.."), "/");
    assert_eq!(normalize_guest_path("/", "../etc"), "/etc");
    assert_eq!(normalize_guest_path("/a", "../../../etc/passwd"), "/etc/passwd");

    // Absolute paths ignore the cwd; redundant separators collapse.
    assert_eq!(normalize_guest_path("/root", "/etc/passwd"), "/etc/passwd");
    assert_eq!(normalize_guest_path("/root", "/etc//passwd"), "/etc/passwd");
    assert_eq!(normalize_guest_path("/root", "/proc/./self/../cpuinfo"), "/proc/cpuinfo");
}

// ---------------------------------------------------------------------------
// /proc/<pid> rendering
// ---------------------------------------------------------------------------

fn sample_proc() -> ProcInfo {
    let mut p = ProcInfo::new(42, "/usr/bin/apt-get");
    p.ppid = 1;
    p.ns_ppid = 1;
    p.uid = 1000;
    p.euid = 1000;
    p.gid = 1000;
    p.egid = 1000;
    p.argv = vec!["apt-get".to_string(), "update".to_string()];
    p.cwd = "/root".to_string();
    p.state = 'R';
    p
}

#[test]
fn render_status_fields() {
    let status = render_status(&sample_proc(), &aixodia_runtime::namespace::UserNs::initial(), 4026531836);
    assert!(status.contains("Name:"), "got:\n{status}");
    assert!(status.contains("apt-get"), "got:\n{status}");
    assert!(status.contains("Pid:\t42"), "got:\n{status}");
    assert!(status.contains("PPid:\t1"), "got:\n{status}");

    let uid_line = status
        .lines()
        .find(|l| l.starts_with("Uid:"))
        .expect("Uid line present");
    assert!(uid_line.contains("1000"), "Uid line: {uid_line:?}");

    let gid_line = status
        .lines()
        .find(|l| l.starts_with("Gid:"))
        .expect("Gid line present");
    assert!(gid_line.contains("1000"), "Gid line: {gid_line:?}");
}

#[test]
fn render_stat_fields() {
    let stat = render_stat(&sample_proc(), 4026531836);
    // pid (comm) state ppid ...
    assert!(
        stat.starts_with("42 (apt-get) R 1 "),
        "unexpected stat line: {stat:?}"
    );
}

#[test]
fn render_cmdline_bytes() {
    assert_eq!(render_cmdline(&sample_proc()), b"apt-get\0update\0");
}

#[test]
fn guest_smoke_commands_present() {
    assert!(!GUEST_SMOKE_COMMANDS.is_empty());
}

// ---------------------------------------------------------------------------
// Vfs integration
// ---------------------------------------------------------------------------

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fresh Vfs over a temp rootfs with proc/ and sys/ mountpoint dirs,
/// identity set to pid 7 running /bin/dash.
fn make_vfs() -> (Vfs, TempRoot) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = format!(
        "aixodia-procfs-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let root = std::env::temp_dir().join(unique);
    fs::create_dir_all(root.join("proc")).expect("create proc/");
    fs::create_dir_all(root.join("sys")).expect("create sys/");

    let mut vfs = Vfs::new(root.clone());
    let mut info = ProcInfo::new(7, "/bin/dash");
    info.ppid = 1;
    info.argv = vec!["-sh".to_string()];
    info.cwd = "/root".to_string();
    vfs.set_current_process(info);

    (vfs, TempRoot(root))
}

/// Open `path`, read to EOF (proc files may return short reads), close.
fn read_all_bytes(vfs: &mut Vfs, path: &str) -> Vec<u8> {
    let fd = vfs.openat(path, 0);
    assert!(fd >= 0, "openat({path}) failed with {fd}");
    let mut out = Vec::new();
    loop {
        let chunk = vfs
            .read(fd as i32, 4096)
            .unwrap_or_else(|e| panic!("read({path}) failed with {e}"));
        if chunk.is_empty() {
            break;
        }
        out.extend_from_slice(&chunk);
    }
    vfs.close(fd as i32);
    out
}

fn read_all(vfs: &mut Vfs, path: &str) -> String {
    String::from_utf8_lossy(&read_all_bytes(vfs, path)).into_owned()
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn vfs_default_identity() {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "aixodia-procfs-default-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(root.join("proc")).expect("create proc/");
    fs::create_dir_all(root.join("sys")).expect("create sys/");
    let _guard = TempRoot(root.clone());

    let mut vfs = Vfs::new(root);
    let status = read_all(&mut vfs, "/proc/self/status");
    assert!(status.contains("Pid:\t1"), "got:\n{status}");
    assert_eq!(
        vfs.readlink_guest("/proc/self/exe").expect("readlink exe"),
        "/bin/sh"
    );
}

#[test]
fn vfs_proc_self() {
    let (mut vfs, _root) = make_vfs();

    let status = read_all(&mut vfs, "/proc/self/status");
    assert!(status.contains("Pid:\t7"), "got:\n{status}");
    assert!(status.contains("dash"), "got:\n{status}");

    assert_eq!(read_all_bytes(&mut vfs, "/proc/self/cmdline"), b"-sh\0");

    assert_eq!(
        vfs.readlink_guest("/proc/self/exe").expect("readlink exe"),
        "/bin/dash"
    );
    assert_eq!(
        vfs.readlink_guest("/proc/self/cwd").expect("readlink cwd"),
        "/root"
    );
}

#[test]
fn vfs_proc_global_files() {
    let (mut vfs, _root) = make_vfs();

    let cpuinfo = read_all(&mut vfs, "/proc/cpuinfo");
    assert!(cpuinfo.contains("processor"), "got:\n{cpuinfo}");

    let meminfo = read_all(&mut vfs, "/proc/meminfo");
    assert!(meminfo.contains("MemTotal:"), "got:\n{meminfo}");

    let mounts = read_all(&mut vfs, "/proc/mounts");
    assert!(mounts.contains("/proc"), "got:\n{mounts}");
    assert!(mounts.contains("proc /proc proc"), "got:\n{mounts}");

    let version = read_all(&mut vfs, "/proc/version");
    assert!(version.contains("Linux"), "got:\n{version}");
}

#[test]
fn vfs_sys_cpu_online() {
    let (mut vfs, _root) = make_vfs();
    let online = read_all(&mut vfs, "/sys/devices/system/cpu/online");
    assert_eq!(online.trim(), "0");
}

#[test]
fn vfs_proc_stat_and_readdir() {
    let (mut vfs, _root) = make_vfs();

    let (mode, _size, _dev, _ino) = vfs
        .stat_guest("/proc/self/status")
        .expect("stat /proc/self/status");
    assert_eq!(mode & 0o170000, 0o100000, "status should be a regular file");

    let (mode, _size, _dev, _ino) = vfs.stat_guest("/proc").expect("stat /proc");
    assert_eq!(mode & 0o170000, 0o040000, "/proc should be a directory");

    let fd = vfs.openat("/proc", 0);
    assert!(fd >= 0, "openat(/proc) failed with {fd}");
    let dents = vfs.getdents(fd as i32, 8192).expect("getdents /proc");
    vfs.close(fd as i32);
    assert!(contains_bytes(&dents, b"self"), "getdents missing \"self\"");
    assert!(
        contains_bytes(&dents, b"cpuinfo"),
        "getdents missing \"cpuinfo\""
    );
}

#[test]
fn vfs_proc_errors_and_readonly() {
    let (mut vfs, _root) = make_vfs();

    let fd = vfs.openat("/proc/nonexistent", 0);
    assert!(fd < 0, "opening /proc/nonexistent should fail, got fd {fd}");

    // /proc files are read-only: either the O_WRONLY open or the write
    // itself fails with EROFS (-30) or EACCES (-13).
    let fd = vfs.openat("/proc/cpuinfo", 1); // O_WRONLY
    if fd < 0 {
        assert!(fd == -30 || fd == -13, "unexpected errno {fd}");
    } else {
        let rc = vfs.write(fd as i32, b"nope");
        assert!(rc == -30 || rc == -13, "write should fail, got {rc}");
        vfs.close(fd as i32);
    }
}

#[test]
fn vfs_proc_pid_dirs() {
    let (mut vfs, _root) = make_vfs();

    let mut info = ProcInfo::new(7, "/bin/dash");
    info.ppid = 1;
    info.argv = vec!["-sh".to_string()];
    info.cwd = "/root".to_string();
    vfs.set_processes(vec![info]);

    let status = read_all(&mut vfs, "/proc/7/status");
    assert!(status.contains("Pid:\t7"), "got:\n{status}");

    let fd = vfs.openat("/proc/999/status", 0);
    assert!(fd < 0, "opening /proc/999/status should fail, got fd {fd}");
}

#[test]
fn vfs_tmpfs_shm_roundtrip() {
    let (mut vfs, _root) = make_vfs();
    let fd = vfs.openat("/dev/shm/hello.txt", 0o100 | 2); // O_CREAT|O_RDWR
    assert!(fd >= 0, "create tmpfs file failed {fd}");
    assert_eq!(vfs.write(fd as i32, b"shm-data"), 8);
    assert_eq!(vfs.lseek(fd as i32, 0, 0), 0);
    let data = vfs.read(fd as i32, 64).expect("read tmpfs");
    assert_eq!(data, b"shm-data");
    vfs.close(fd as i32);
    assert_eq!(read_all(&mut vfs, "/dev/shm/hello.txt"), "shm-data");
    let (mode, size, _, _) = vfs.stat_guest("/dev/shm/hello.txt").expect("stat tmpfs");
    assert_eq!(mode & 0o170000, 0o100000);
    assert_eq!(size, 8);
    assert_eq!(vfs.unlinkat(-100, "/dev/shm/hello.txt", 0), 0);
    assert!(vfs.openat("/dev/shm/hello.txt", 0) < 0);
}

#[test]
fn vfs_hostname_write_and_unshare() {
    let (mut vfs, _root) = make_vfs();
    assert_eq!(read_all(&mut vfs, "/proc/sys/kernel/hostname").trim(), "aixodia");
    let fd = vfs.openat("/proc/sys/kernel/hostname", 1);
    assert!(fd >= 0, "open hostname O_WRONLY {fd}");
    assert!(vfs.write(fd as i32, b"guestbox\n") > 0);
    vfs.close(fd as i32);
    assert_eq!(vfs.hostname(), "guestbox");
    assert_eq!(read_all(&mut vfs, "/sys/kernel/hostname").trim(), "guestbox");

    // unshare(NEWNS|NEWUTS) diverges mount table + hostname.
    assert_eq!(vfs.unshare(0x0002_0000 | 0x0400_0000), 0);
    assert_eq!(vfs.set_hostname("isolated"), 0);
    assert_eq!(vfs.hostname(), "isolated");
    // IPC namespace unshares for real now; an unknown flag is
    // still an error, not fake success.
    assert_eq!(vfs.unshare(0x0800_0000), 0); // CLONE_NEWIPC
    assert!(vfs.unshare(0x0001_0000) < 0); // CLONE_THREAD via unshare
}

#[test]
fn vfs_bind_mount_and_umount() {
    let (mut vfs, _root) = make_vfs();
    // Bind /proc/self onto /mnt (temp root has no mnt; create via host).
    // make_vfs root is unknown here, so bind onto /sys/kernel instead:
    // /sys/kernel/hostname must then read through the proc bind.
    let rc = vfs.mount_guest("/proc/sys/kernel", "/sys/kernel", "", 4096, "");
    assert_eq!(rc, 0, "bind mount failed {rc}");
    assert_eq!(read_all(&mut vfs, "/sys/kernel/hostname").trim(), "aixodia");
    let mounts = read_all(&mut vfs, "/proc/mounts");
    assert!(mounts.contains("/sys/kernel"), "mounts:\n{mounts}");
    assert_eq!(vfs.umount_guest("/sys/kernel", 0), 0);
    // After umount the sysfs node is back.
    assert_eq!(read_all(&mut vfs, "/sys/kernel/ostype").trim(), "Linux");
}

#[test]
fn vfs_mount_proc_elsewhere_and_errors() {
    let (mut vfs, _root) = make_vfs();
    // Mountpoint must exist.
    assert!(vfs.mount_guest("proc", "/nonexistent-dir", "proc", 0, "") < 0);
    // Unsupported fstype: ENODEV.
    assert_eq!(vfs.mount_guest("/dev/sda1", "/sys", "ext4", 0, ""), -19);
    // umount /proc reveals the (empty) rootfs proc dir: cpuinfo gone.
    assert_eq!(vfs.umount_guest("/proc", 0), 0);
    assert!(vfs.openat("/proc/cpuinfo", 0) < 0);
    // Remount proc restores it.
    assert_eq!(vfs.mount_guest("proc", "/proc", "proc", 0, ""), 0);
    assert!(read_all(&mut vfs, "/proc/cpuinfo").contains("processor"));
}

#[test]
fn vfs_proc_self_fd_listing() {
    let (mut vfs, _root) = make_vfs();
    let fd = vfs.openat("/proc/self/fd", 0);
    assert!(fd >= 0);
    let dents = vfs.getdents(fd as i32, 8192).expect("getdents fd dir");
    vfs.close(fd as i32);
    for name in [b"0".as_slice(), b"1".as_slice(), b"2".as_slice()] {
        assert!(contains_bytes(&dents, name));
    }
    assert_eq!(
        vfs.readlink_guest("/proc/self/fd/1").expect("fd/1 link"),
        "/dev/tty"
    );
    // Opening /proc/self/fd/1 dups stdout.
    let dup = vfs.openat("/proc/self/fd/1", 1);
    assert!(dup >= 0, "open fd/1 {dup}");
    vfs.close(dup as i32);
}

#[test]
fn vfs_chdir_into_proc() {
    let (mut vfs, _root) = make_vfs();
    assert_eq!(vfs.chdir("/proc/self"), 0);
    assert_eq!(vfs.getcwd(), "/proc/self");
    let status = read_all(&mut vfs, "status");
    assert!(status.contains("Pid:\t7"), "got:\n{status}");
    assert_eq!(vfs.chdir("/proc/cpuinfo"), -20); // ENOTDIR
    assert_eq!(vfs.chdir("/"), 0);
    assert_eq!(vfs.getcwd(), "/");
}

#[test]
fn vfs_mount_proc_at_other_path() {
    let (mut vfs, _root) = make_vfs();
    // /sys/kernel exists as a virtual dir; mount proc over it.
    assert_eq!(vfs.mount_guest("proc", "/sys/kernel", "proc", 0, ""), 0);
    assert!(read_all(&mut vfs, "/sys/kernel/cpuinfo").contains("processor"));
    assert!(read_all(&mut vfs, "/sys/kernel/self/status").contains("Pid:\t7"));
    assert_eq!(vfs.umount_guest("/sys/kernel", 0), 0);
    assert_eq!(read_all(&mut vfs, "/sys/kernel/ostype").trim(), "Linux");
}
