//! Kernel virtual filesystems: mount table, procfs, sysfs, devtmpfs
//! and a minimal tmpfs, implemented from documented Linux behaviour.
//!
//! The guest rootfs is a host directory, but `/proc`, `/sys` and
//! `/dev` cannot be host directories: their contents are generated
//! from guest kernel state (process table, mount table, identity).
//! This module owns that state and generation. `vfs.rs` keeps the fd
//! table and host-backed files; it consults the mount table here for
//! every guest path and materialises virtual nodes as
//! `Fd::Virtual`/`Fd::VirtualDir` entries.
//!
//! Honesty rules: a path we do not model answers ENOENT, a mount we
//! cannot back answers ENODEV/EPERM, and generated values come from
//! real process state where that state exists (pid, ppid, uid/gid,
//! exe, argv, cwd, fd list, mount list, hostname, boot time).
//! Placeholders that remain: CPU count is 1 (matching the
//! sched_getaffinity mask the syscall layer reports), memory totals
//! match the sysinfo answer (4 GiB), per-process RSS/vsize in
//! stat/statm are estimates because GuestMemory exposes no region
//! accounting, and /proc/<pid>/maps is empty for the same reason.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::namespace::{
    NsIds, NsKind, UserNs, CLONE_NEWCGROUP, CLONE_NEWIPC, CLONE_NEWNET, CLONE_NEWNS,
    CLONE_NEWPID, CLONE_NEWTIME, CLONE_NEWUSER, CLONE_NEWUTS,
};
use crate::vfs::{Fd, Vfs};

// Negative errnos, as the syscall layer returns them.
pub const EPERM: i64 = -1;
pub const ENOENT: i64 = -2;
pub const EIO: i64 = -5;
pub const EBADF: i64 = -9;
pub const EACCES: i64 = -13;
pub const EBUSY: i64 = -16;
pub const ENODEV: i64 = -19;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;
pub const ENOSPC: i64 = -28;
pub const EROFS: i64 = -30;
pub const ENAMETOOLONG: i64 = -36;
pub const ELOOP: i64 = -40;

// mount(2) flags (MS_*).
pub const MS_RDONLY: u64 = 1;
pub const MS_NOSUID: u64 = 2;
pub const MS_NODEV: u64 = 4;
pub const MS_NOEXEC: u64 = 8;
pub const MS_REMOUNT: u64 = 32;
pub const MS_BIND: u64 = 4096;
pub const MS_MOVE: u64 = 8192;
pub const MS_REC: u64 = 16384;
pub const MS_PRIVATE: u64 = 1 << 18;
pub const MS_SHARED: u64 = 1 << 20;
pub const MS_SLAVE: u64 = 1 << 19;
pub const MS_UNBINDABLE: u64 = 1 << 17;

// unshare(2) flags live in namespace.rs; re-exported for callers
// that grew up against this module.
pub use crate::namespace::{CLONE_NEWNS as CLONE_NEWNS_FLAG, CLONE_NEWUTS as CLONE_NEWUTS_FLAG};

pub const HOSTNAME_DEFAULT: &str = "aixodia";
pub const OSRELEASE: &str = "6.1.0-aixodia";
/// One guest CPU, matching sched_getaffinity/sysinfo in syscall.rs.
pub const NCPU: usize = 1;
/// Matches the sysinfo totalram answer in syscall.rs.
pub const MEM_TOTAL_KB: u64 = 4 * 1024 * 1024;
pub const MEM_FREE_KB: u64 = 2 * 1024 * 1024;

/// Shell commands for the real-rootfs smoke harness: each must exit 0
/// and print something recognisable once proc/sys are mounted.
pub const GUEST_SMOKE_COMMANDS: &[&str] = &[
    "cat /proc/self/status",
    "cat /proc/self/cmdline | tr '\\0' ' '; echo",
    "readlink /proc/self/exe",
    "readlink /proc/self/cwd",
    "cat /proc/mounts",
    "cat /proc/self/mountinfo",
    "cat /proc/cpuinfo",
    "cat /proc/meminfo",
    "cat /proc/stat",
    "cat /proc/uptime",
    "cat /proc/version",
    "cat /proc/filesystems",
    "cat /proc/loadavg",
    "ls /proc",
    "ls /proc/self",
    "ls /proc/self/fd",
    "cat /proc/sys/kernel/hostname",
    "cat /proc/sys/kernel/osrelease",
    "cat /sys/devices/system/cpu/online",
    "ls /sys/devices/system/cpu",
    "cat /sys/kernel/hostname",
    "mount -t proc proc /proc && cat /proc/self/status",
    "cat /proc/1/status",
];

/// Normalise a guest path to an absolute, lexically resolved form:
/// `.` drops, `..` pops but clamps at `/`, duplicate slashes merge.
/// Relative paths resolve against `cwd` (a guest absolute path).
pub fn normalize_guest_path(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !path.starts_with('/') {
        for p in cwd.split('/') {
            if !p.is_empty() && p != "." {
                parts.push(p);
            }
        }
    }
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(p),
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn join_guest(base: &str, rel: &str) -> String {
    if rel.is_empty() {
        base.to_string()
    } else if base == "/" {
        format!("/{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

/// Stable pseudo-inode for a virtual path. Deterministic across
/// calls so stat/getdents agree within a listing.
pub fn ino_for(path: &str) -> u64 {
    // FNV-1a.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    0x7000_0000 + (h % 0x0fff_ffff)
}

// ---------------------------------------------------------------------
// Mount table
// ---------------------------------------------------------------------

/// Overlayfs directories (guest-absolute paths). Lower layers
/// are read-only, writes copy up to upper, deletes create
/// `.wh.<name>` whiteouts in upper (kernel uses char devices;
/// files are our on-disk representation, hidden from readdir).
#[derive(Debug, Clone)]
pub struct OverlaySpec {
    pub lower: Vec<String>,
    pub upper: Option<String>,
    pub work: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Mount {
    pub id: u64,
    pub parent_id: u64,
    pub source: String,
    pub target: String,
    pub fstype: String,
    pub flags: u64,
    pub options: String,
    /// For bind mounts: the guest path whose subtree is re-exposed at
    /// `target`. `None` for fstype mounts (proc, sysfs, tmpfs, ...)
    /// and for the root mount.
    pub backing: Option<String>,
    pub overlay: Option<OverlaySpec>,
}

impl Mount {
    pub fn read_only(&self) -> bool {
        self.flags & MS_RDONLY != 0
    }
    /// Filesystems whose nodes this module generates.
    pub fn is_virtual(&self) -> bool {
        matches!(
            self.fstype.as_str(),
            "proc" | "sysfs" | "devtmpfs" | "devpts" | "tmpfs" | "cgroup2" | "mqueue"
        )
    }
    fn options_with_rw(&self) -> String {
        let mut parts = vec![if self.read_only() { "ro" } else { "rw" }.to_string()];
        if self.flags & MS_NOSUID != 0 {
            parts.push("nosuid".into());
        }
        if self.flags & MS_NODEV != 0 {
            parts.push("nodev".into());
        }
        if self.flags & MS_NOEXEC != 0 {
            parts.push("noexec".into());
        }
        if !self.options.is_empty() {
            parts.push(self.options.clone());
        }
        parts.join(",")
    }
}

#[derive(Debug, Clone)]
pub struct MountTable {
    mounts: Vec<Mount>,
    next_id: u64,
}

impl Default for MountTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MountTable {
    /// The mounts a fresh guest starts with, as a booted Linux would
    /// present them: rootfs at /, proc, sysfs, devtmpfs, devpts and a
    /// tmpfs on /dev/shm.
    pub fn new() -> Self {
        let mk = |id, parent_id, source: &str, target: &str, fstype: &str, options: &str| Mount {
            id,
            parent_id,
            source: source.to_string(),
            target: target.to_string(),
            fstype: fstype.to_string(),
            flags: MS_NOSUID | MS_NODEV | MS_NOEXEC,
            options: options.to_string(),
            backing: None,
            overlay: None,
        };
        let mut root = mk(1, 1, "rootfs", "/", "rootfs", "relatime");
        root.flags = 0;
        let mut dev = mk(
            4,
            1,
            "devtmpfs",
            "/dev",
            "devtmpfs",
            "relatime,size=2097152k,nr_inodes=524288,mode=755",
        );
        dev.flags = MS_NOSUID;
        let mounts = vec![
            root,
            mk(2, 1, "proc", "/proc", "proc", "relatime"),
            mk(3, 1, "sysfs", "/sys", "sysfs", "relatime"),
            dev,
            mk(
                5,
                4,
                "devpts",
                "/dev/pts",
                "devpts",
                "relatime,gid=5,mode=620,ptmxmode=000",
            ),
            mk(6, 4, "tmpfs", "/dev/shm", "tmpfs", "relatime"),
        ];
        Self {
            mounts,
            next_id: 7,
        }
    }

    pub fn mounts(&self) -> &[Mount] {
        &self.mounts
    }

    /// Longest component-prefix mount for a normalised guest path,
    /// plus the path relative to that mount ("" at its root).
    pub fn resolve<'a>(&'a self, guest_path: &str) -> Option<(&'a Mount, String)> {
        // Hot path: every openat/stat resolves mounts several
        // times. Most callers pass an already-normalised absolute
        // path (guest_abs output); only pay for normalisation
        // when the path actually contains a dot component or a
        // doubled slash, and allocate the relative path once for
        // the winning mount instead of once per mount.
        let normalized;
        let path: &str = if guest_path.starts_with('/')
            && !guest_path.contains("//")
            && !guest_path.split('/').any(|p| p == "." || p == "..")
        {
            guest_path
        } else {
            normalized = normalize_guest_path("/", guest_path);
            &normalized
        };
        let mut best: Option<(&Mount, &str)> = None;
        for m in &self.mounts {
            let rel = if m.target == "/" {
                Some(path.trim_start_matches('/'))
            } else if path == m.target {
                Some("")
            } else {
                path.strip_prefix(m.target.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if let Some(rel) = rel {
                let longer = best
                    .as_ref()
                    .is_none_or(|(b, _)| m.target.len() >= b.target.len());
                if longer {
                    best = Some((m, rel));
                }
            }
        }
        best.map(|(m, rel)| (m, rel.to_string()))
    }

    fn parent_id_for(&self, target: &str) -> u64 {
        // The mount that currently covers the target's parent dir.
        let parent = match target.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(i) => target[..i].to_string(),
        };
        self.resolve(&parent).map(|(m, _)| m.id).unwrap_or(1)
    }

    /// mount(2). Supports the virtual fstypes this module generates
    /// (proc, sysfs, devtmpfs, devpts, tmpfs), bind mounts of any
    /// guest subtree, remount (ro/rw toggle) and propagation changes
    /// (accepted, recorded in flags; there is one mount namespace
    /// tree so far, so private/shared have no peers to affect).
    /// Anything else is ENODEV rather than fake success. Mounting
    /// over an existing mountpoint replaces it in the table (no
    /// mount stacking yet).
    pub fn mount(
        &mut self,
        source: &str,
        target: &str,
        fstype: &str,
        flags: u64,
        data: &str,
    ) -> Result<(), i64> {
        if !target.starts_with('/') {
            return Err(EINVAL);
        }
        // Strip the legacy MS_MGC_VAL magic (bwrap passes it).
        let flags = if flags & 0xffff_0000 == 0xc0ed_0000 {
            flags & 0xffff
        } else {
            flags
        };
        let target = normalize_guest_path("/", target);
        if flags & MS_REMOUNT != 0 {
            let m = self
                .mounts
                .iter_mut()
                .find(|m| m.target == target)
                .ok_or(EINVAL)?;
            m.flags = (m.flags & !(MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC))
                | (flags & (MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC));
            return Ok(());
        }
        if flags & (MS_PRIVATE | MS_SHARED | MS_SLAVE | MS_UNBINDABLE) != 0
            && fstype.is_empty()
        {
            // Propagation change on an existing mount.
            let m = self
                .mounts
                .iter_mut()
                .find(|m| m.target == target)
                .ok_or(EINVAL)?;
            m.flags = (m.flags
                & !(MS_PRIVATE | MS_SHARED | MS_SLAVE | MS_UNBINDABLE))
                | (flags & (MS_PRIVATE | MS_SHARED | MS_SLAVE | MS_UNBINDABLE));
            return Ok(());
        }
        if flags & MS_MOVE != 0 {
            return Err(EPERM);
        }
        let mut overlay_spec: Option<OverlaySpec> = None;
        let (source_s, fstype_s, backing) = if flags & MS_BIND != 0 {
            if !source.starts_with('/') {
                return Err(EINVAL);
            }
            let src = normalize_guest_path("/", source);
            let (src_mount, _) = self.resolve(&src).ok_or(ENOENT)?;
            // Bind of / onto / (bwrap): the source is the old
            // rootfs even though the top mount at / is the new
            // tmpfs root.
            let fstype = if src == "/" && target == "/" {
                "rootfs".to_string()
            } else {
                src_mount.fstype.clone()
            };
            (src.clone(), fstype, Some(src))
        } else {
            match fstype {
                "overlay" => {
                    // data: lowerdir=a:b,upperdir=u,workdir=w
                    let mut lower: Vec<String> = Vec::new();
                    let mut upper: Option<String> = None;
                    let mut work: Option<String> = None;
                    for opt in data.split(',').filter(|o| !o.is_empty()) {
                        if let Some(v) = opt.strip_prefix("lowerdir=") {
                            lower = v
                                .split(':')
                                .filter(|p| !p.is_empty())
                                .map(|p| normalize_guest_path("/", p))
                                .collect();
                        } else if let Some(v) = opt.strip_prefix("upperdir=") {
                            upper = Some(normalize_guest_path("/", v));
                        } else if let Some(v) = opt.strip_prefix("workdir=") {
                            work = Some(normalize_guest_path("/", v));
                        } else if matches!(
                            opt,
                            "userxattr" | "index=on" | "index=off" | "metacopy=on"
                                | "metacopy=off" | "redirect_dir=on" | "redirect_dir=off"
                                | "redirect_dir=follow" | "redirect_dir=nofollow"
                                | "nfs_export=on" | "nfs_export=off" | "xino=on"
                                | "xino=off" | "xino=auto" | "volatile" | "uuid=on"
                                | "uuid=off" | "uuid=null" | "verity=on" | "verity=off"
                        ) {
                            // Accepted, no semantic effect in subset.
                        } else {
                            return Err(EINVAL);
                        }
                    }
                    if lower.is_empty() || (upper.is_some() != work.is_some()) {
                        return Err(EINVAL);
                    }
                    overlay_spec = Some(OverlaySpec { lower, upper, work });
                    (
                        if source.is_empty() {
                            "overlay".to_string()
                        } else {
                            source.to_string()
                        },
                        "overlay".to_string(),
                        None,
                    )
                }
                "proc" | "sysfs" | "devtmpfs" | "devpts" | "tmpfs" | "cgroup2" | "mqueue" => (
                    if source.is_empty() {
                        fstype.to_string()
                    } else {
                        source.to_string()
                    },
                    fstype.to_string(),
                    None,
                ),
                _ => return Err(ENODEV),
            }
        };
        let parent_id = self.parent_id_for(&target);
        self.mounts.retain(|m| m.target != target);
        let id = self.next_id;
        self.next_id += 1;
        self.mounts.push(Mount {
            id,
            parent_id,
            source: source_s,
            target,
            fstype: fstype_s,
            flags: flags
                & (MS_RDONLY
                    | MS_NOSUID
                    | MS_NODEV
                    | MS_NOEXEC
                    | MS_PRIVATE
                    | MS_SHARED
                    | MS_SLAVE
                    | MS_UNBINDABLE),
            options: if data.is_empty() {
                "relatime".to_string()
            } else {
                format!("relatime,{data}")
            },
            backing,
            overlay: overlay_spec,
        });
        Ok(())
    }

    /// umount2(2). Refuses the root mount and mounts with child
    /// mounts still attached (EBUSY), and non-mountpoints (EINVAL).
    pub fn umount(&mut self, target: &str, flags: u64) -> Result<(), i64> {
        if !target.starts_with('/') {
            return Err(EINVAL);
        }
        let target = normalize_guest_path("/", target);
        if target == "/" {
            return Err(EBUSY);
        }
        if !self.mounts.iter().any(|m| m.target == target) {
            return Err(EINVAL);
        }
        if flags & 2 != 0 {
            // MNT_DETACH: the whole subtree goes (this is how the
            // old root is dropped after pivot_root).
            self.mounts
                .retain(|m| m.target != target && !m.target.starts_with(&format!("{target}/")));
            return Ok(());
        }
        if self
            .mounts
            .iter()
            .any(|m| m.target.starts_with(&format!("{target}/")))
        {
            return Err(EBUSY);
        }
        self.mounts.retain(|m| m.target != target);
        Ok(())
    }

    pub fn is_mountpoint(&self, target: &str) -> bool {
        let target = normalize_guest_path("/", target);
        self.mounts.iter().any(|m| m.target == target)
    }

    fn strip_prefix_path(path: &str, prefix: &str) -> Option<String> {
        if prefix == "/" {
            return Some(path.to_string());
        }
        if path == prefix {
            Some("/".to_string())
        } else {
            path.strip_prefix(&format!("{prefix}/"))
                .map(|rest| format!("/{rest}"))
        }
    }

    /// chroot(new_root): the mount namespace itself does not
    /// change on Linux, but paths outside the new root become
    /// unreachable. Our guest paths are root-relative, so the
    /// table is re-rooted: mounts at/under new_root keep working
    /// with stripped targets (a proc mounted at new_root/proc is
    /// still /proc after the chroot, which is what bwrap's
    /// --chroot mode relies on), mounts elsewhere drop out of
    /// view, and the root mount becomes new_root itself.
    pub fn reroot_chroot(&mut self, new_root: &str) {
        let new_root = normalize_guest_path("/", new_root);
        let mut kept: Vec<Mount> = Vec::new();
        for mut m in self.mounts.drain(..) {
            if m.target == "/" {
                m.target = "/".to_string();
                m.parent_id = 1;
                kept.push(m);
                continue;
            }
            if let Some(stripped) = Self::strip_prefix_path(&m.target, &new_root) {
                if stripped == "/" {
                    // The mount covering new_root itself becomes
                    // the root mount.
                    kept.retain(|k| k.target != "/");
                    m.parent_id = m.id;
                }
                m.target = stripped;
                if let Some(backing) = &m.backing {
                    m.backing = Self::strip_prefix_path(backing, &new_root)
                        .or_else(|| Some(backing.clone()));
                }
                kept.push(m);
            }
        }
        // Parent ids: recompute from target nesting.
        let ids: Vec<(u64, String)> = kept.iter().map(|m| (m.id, m.target.clone())).collect();
        for m in kept.iter_mut() {
            if m.target == "/" {
                m.parent_id = m.id;
                continue;
            }
            let parent = match m.target.rfind('/') {
                Some(0) | None => "/".to_string(),
                Some(i) => m.target[..i].to_string(),
            };
            m.parent_id = ids
                .iter()
                .filter(|(_, t)| {
                    t == &parent
                        || parent.starts_with(&format!("{t}/"))
                        || t == "/"
                })
                .max_by_key(|(_, t)| t.len())
                .map(|(id, _)| *id)
                .unwrap_or(1);
        }
        self.mounts = kept;
    }

    /// pivot_root(new_root, put_old): new_root must be a mountpoint
    /// (bwrap bind-mounts it onto itself first); the old root mount
    /// tree moves under put_old (a path inside new_root, given in
    /// pre-pivot numbering) so it can be unmounted lazily, exactly
    /// as on Linux. Mounts under new_root are re-rooted like
    /// chroot; mounts elsewhere move under put_old with their
    /// relative targets preserved.
    pub fn pivot(&mut self, new_root: &str, put_old: &str) -> Result<(), i64> {
        let new_root = normalize_guest_path("/", new_root);
        let put_old = normalize_guest_path("/", put_old);
        if new_root == "/" || !self.is_mountpoint(&new_root) {
            return Err(EINVAL);
        }
        let put_old_inside = Self::strip_prefix_path(&put_old, &new_root)
            .filter(|p| p != "/")
            .ok_or(EINVAL)?;
        let old_mounts: Vec<Mount> = self.mounts.drain(..).collect();
        let mut kept: Vec<Mount> = Vec::new();
        for mut m in old_mounts {
            if let Some(stripped) = Self::strip_prefix_path(&m.target, &new_root) {
                if stripped == "/" {
                    m.parent_id = m.id;
                }
                m.target = stripped;
                kept.push(m);
            } else {
                // Old tree: visible under put_old until unmounted.
                m.target = if m.target == "/" {
                    put_old_inside.clone()
                } else {
                    format!("{put_old_inside}{}", m.target)
                };
                kept.push(m);
            }
        }
        if !kept.iter().any(|m| m.target == "/") {
            return Err(EINVAL);
        }
        self.mounts = kept;
        Ok(())
    }

    /// /proc/mounts format: source target fstype options 0 0.
    pub fn render_mounts(&self) -> String {
        let mut out = String::new();
        for m in &self.mounts {
            out.push_str(&format!(
                "{} {} {} {} 0 0\n",
                escape_mount_field(&m.source),
                escape_mount_field(&m.target),
                m.fstype,
                m.options_with_rw()
            ));
        }
        out
    }

    /// /proc/self/mountinfo format (fields through the optional
    /// separator, then fstype source options).
    pub fn render_mountinfo(&self) -> String {
        let mut out = String::new();
        for m in &self.mounts {
            let root = m.backing.as_deref().unwrap_or("/");
            out.push_str(&format!(
                "{} {} 0:{} {} {} {} - {} {} {}\n",
                m.id,
                m.parent_id,
                m.id,
                escape_mount_field(root),
                escape_mount_field(&m.target),
                m.options_with_rw(),
                m.fstype,
                escape_mount_field(&m.source),
                m.options_with_rw()
            ));
        }
        out
    }
}

fn escape_mount_field(s: &str) -> String {
    s.replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012")
}

// ---------------------------------------------------------------------
// Process identity / proc generation
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct ProcInfo {
    /// Internal unique id (the runtime's process-tree identity).
    pub pid: i32,
    pub ppid: i32,
    /// Pid/tid/ppid/pgid/sid as the process itself sees them (in
    /// its own pid namespace).
    pub ns_pid: i32,
    pub ns_tid: i32,
    pub ns_ppid: i32,
    pub ns_pgid: i32,
    pub ns_sid: i32,
    /// (pid namespace id, pid in that namespace) from the initial
    /// namespace down to the process's own. A reader in namespace X
    /// sees this process iff X is in the chain, under that pid.
    pub pid_chain: Vec<(u64, i32)>,
    /// Credentials as kuid/kgid (initial user namespace numbering);
    /// readers map them through their own user namespace.
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
    pub groups: Vec<u32>,
    pub cap_eff: u64,
    pub cap_prm: u64,
    pub cap_inh: u64,
    pub cap_bnd: u64,
    pub cap_amb: u64,
    pub no_new_privs: bool,
    pub seccomp: u8,
    pub ns_ids: NsIds,
    pub user_ns: Rc<UserNs>,
    /// Full namespace bundle + mount namespace object, so
    /// /proc/<other>/ns/* can hand out the real objects for
    /// nsenter. None in synthetic test entries.
    pub ns_state: Option<crate::namespace::NsState>,
    pub kernel: Option<Rc<RefCell<KernelFs>>>,
    pub net_initial: bool,
    pub lo_up: bool,
    pub exe: String,
    pub argv: Vec<String>,
    pub environ: Vec<String>,
    pub cwd: String,
    pub state: char,
    pub start_ticks: u64,
    pub fds: Vec<i32>,
}

impl std::fmt::Debug for ProcInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProcInfo(pid={} ns_pid={})", self.pid, self.ns_pid)
    }
}

impl ProcInfo {
    pub fn new(pid: i32, exe: &str) -> Self {
        Self {
            pid,
            ppid: 0,
            ns_pid: pid,
            ns_tid: pid,
            ns_ppid: 0,
            ns_pgid: pid,
            ns_sid: pid,
            pid_chain: vec![(4026531836, pid)],
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            groups: Vec::new(),
            cap_eff: crate::namespace::CAP_FULL,
            cap_prm: crate::namespace::CAP_FULL,
            cap_inh: 0,
            cap_bnd: crate::namespace::CAP_FULL,
            cap_amb: 0,
            no_new_privs: false,
            seccomp: 0,
            ns_ids: NsIds {
                mnt: 4026531840,
                uts: 4026531838,
                ipc: 4026531839,
                user: 4026531837,
                pid: 4026531836,
                net: 4026531992,
                cgroup: 4026531835,
                time: 4026531834,
            },
            user_ns: UserNs::initial(),
            ns_state: None,
            kernel: None,
            net_initial: true,
            lo_up: true,
            exe: exe.to_string(),
            argv: vec![exe.to_string()],
            environ: Vec::new(),
            cwd: "/root".to_string(),
            state: 'R',
            start_ticks: 0,
            fds: vec![0, 1, 2],
        }
    }

    /// Pid as a reader in pid namespace `reader_ns` sees it, or
    /// None if the process is not visible from there (it lives in
    /// an ancestor namespace the reader cannot see into).
    pub fn pid_in(&self, reader_ns: u64) -> Option<i32> {
        self.pid_chain
            .iter()
            .find(|(id, _)| *id == reader_ns)
            .map(|(_, pid)| *pid)
    }

    pub fn comm(&self) -> String {
        // comm is the exec filename's basename, not argv[0] (a login
        // shell's argv[0] is "-sh" but its comm is "dash").
        let base = self
            .exe
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                self.argv
                    .first()
                    .map(|a| a.rsplit('/').next().unwrap_or(a).to_string())
                    .unwrap_or_default()
            });
        // comm is truncated to 15 visible chars in the kernel.
        base.chars().take(15).collect()
    }
}

fn state_name(state: char) -> &'static str {
    match state {
        'R' => "R (running)",
        'S' => "S (sleeping)",
        'D' => "D (disk sleep)",
        'Z' => "Z (zombie)",
        'T' => "T (stopped)",
        _ => "R (running)",
    }
}

/// /proc/<pid>/status as a reader in `reader_user_ns` /
/// `reader_pid_ns` sees it: ids are mapped into the reader's user
/// namespace and pids into its pid namespace, as on Linux.
pub fn render_status(p: &ProcInfo, reader_user_ns: &UserNs, reader_pid_ns: u64) -> String {
    let pid = p.pid_in(reader_pid_ns).unwrap_or(0);
    let ppid = if p.ns_ppid == 0 {
        0
    } else if reader_pid_ns == p.ns_ids.pid {
        p.ns_ppid
    } else {
        // Parent pid in an ancestor reader namespace is not
        // tracked per-level; the chain gives our own pid there and
        // Linux reports the parent's pid in that namespace, which
        // for a direct child of the reader namespace is the
        // process that created the namespace. Report 0 rather
        // than a wrong number when we cannot know it.
        0
    };
    let groups: Vec<String> = p
        .groups
        .iter()
        .map(|g| reader_user_ns.gid_out(*g).to_string())
        .collect();
    let nspid: Vec<String> = p.pid_chain.iter().map(|(_, pid)| pid.to_string()).collect();
    format!(
        "Name:\t{comm}\n\
         Umask:\t0022\n\
         State:\t{state}\n\
         Tgid:\t{pid}\n\
         Ngid:\t0\n\
         Pid:\t{pid}\n\
         PPid:\t{ppid}\n\
         TracerPid:\t0\n\
         Uid:\t{uid}\t{euid}\t{euid}\t{euid}\n\
         Gid:\t{gid}\t{egid}\t{egid}\t{egid}\n\
         FDSize:\t64\n\
         Groups:\t{groups}\n\
         NStgid:\t{nspid}\n\
         NSpid:\t{nspid}\n\
         NSpgid:\t{nspid}\n\
         NSsid:\t{nspid}\n\
         VmPeak:\t   65536 kB\n\
         VmSize:\t   65536 kB\n\
         VmRSS:\t   16384 kB\n\
         Threads:\t1\n\
         SigQ:\t0/8192\n\
         SigPnd:\t0000000000000000\n\
         ShdPnd:\t0000000000000000\n\
         SigBlk:\t0000000000000000\n\
         SigIgn:\t0000000000000000\n\
         SigCgt:\t0000000000000000\n\
         CapInh:\t{cap_inh:016x}\n\
         CapPrm:\t{cap_prm:016x}\n\
         CapEff:\t{cap_eff:016x}\n\
         CapBnd:\t{cap_bnd:016x}\n\
         CapAmb:\t{cap_amb:016x}\n\
         NoNewPrivs:\t{no_new_privs}\n\
         Seccomp:\t{seccomp}\n\
         Speculation_Store_Bypass:\tthread vulnerable\n\
         Cpus_allowed:\t1\n\
         Cpus_allowed_list:\t0\n\
         Mems_allowed:\t00000000,00000001\n\
         Mems_allowed_list:\t0\n\
         voluntary_ctxt_switches:\t0\n\
         nonvoluntary_ctxt_switches:\t0\n",
        comm = p.comm(),
        state = state_name(p.state),
        pid = pid,
        ppid = ppid,
        uid = reader_user_ns.uid_out(p.uid),
        euid = reader_user_ns.uid_out(p.euid),
        gid = reader_user_ns.gid_out(p.gid),
        egid = reader_user_ns.gid_out(p.egid),
        groups = groups.join(" "),
        nspid = nspid.join("\t"),
        cap_inh = p.cap_inh,
        cap_prm = p.cap_prm,
        cap_eff = p.cap_eff,
        cap_bnd = p.cap_bnd,
        cap_amb = p.cap_amb,
        no_new_privs = if p.no_new_privs { 1 } else { 0 },
        seccomp = p.seccomp,
    )
}

/// /proc/<pid>/stat: 52 space-separated fields, comm in parens.
/// vsize/rss are estimates (see module docs); identity fields are
/// real and in the reader's pid namespace.
pub fn render_stat(p: &ProcInfo, reader_pid_ns: u64) -> String {
    let pid = p.pid_in(reader_pid_ns).unwrap_or(0);
    let ppid = if reader_pid_ns == p.ns_ids.pid { p.ns_ppid } else { 0 };
    format!(
        "{pid} ({comm}) {state} {ppid} {pgid} {sid} 0 -1 4194304 \
         0 0 0 0 0 0 0 0 20 0 1 0 {start} 67108864 4096 \
         18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 \
         0 0 0 0 0 0 0 0\n",
        pid = pid,
        comm = p.comm(),
        state = p.state,
        ppid = ppid,
        pgid = if reader_pid_ns == p.ns_ids.pid { p.ns_pgid } else { pid },
        sid = if reader_pid_ns == p.ns_ids.pid { p.ns_sid } else { pid },
        start = p.start_ticks,
    )
}

pub fn render_cmdline(p: &ProcInfo) -> Vec<u8> {
    let mut out = Vec::new();
    for a in &p.argv {
        out.extend_from_slice(a.as_bytes());
        out.push(0);
    }
    out
}

pub fn render_environ(p: &ProcInfo) -> Vec<u8> {
    let mut out = Vec::new();
    for e in &p.environ {
        out.extend_from_slice(e.as_bytes());
        out.push(0);
    }
    out
}

fn render_cpuinfo() -> String {
    let mut out = String::new();
    for i in 0..NCPU {
        out.push_str(&format!(
            "processor\t: {i}\n\
             BogoMIPS\t: 50.00\n\
             Features\t: fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc dcpop asimddp\n\
             CPU implementer\t: 0x41\n\
             CPU architecture: 8\n\
             CPU variant\t: 0x0\n\
             CPU part\t: 0xd03\n\
             CPU revision\t: 4\n\n"
        ));
    }
    out
}

fn render_meminfo() -> String {
    format!(
        "MemTotal:       {MEM_TOTAL_KB} kB\n\
         MemFree:        {MEM_FREE_KB} kB\n\
         MemAvailable:   {} kB\n\
         Buffers:               0 kB\n\
         Cached:                0 kB\n\
         SwapCached:            0 kB\n\
         Active:                0 kB\n\
         Inactive:              0 kB\n\
         SwapTotal:             0 kB\n\
         SwapFree:              0 kB\n\
         Dirty:                 0 kB\n\
         Writeback:             0 kB\n\
         AnonPages:             0 kB\n\
         Mapped:                0 kB\n\
         Shmem:                 0 kB\n\
         Slab:                  0 kB\n\
         PageTables:            0 kB\n\
         CommitLimit:     {MEM_TOTAL_KB} kB\n\
         Committed_AS:          0 kB\n\
         VmallocTotal:   263061440 kB\n\
         Percpu:                0 kB\n\
         HugePages_Total:       0\n\
         HugePages_Free:        0\n\
         Hugepagesize:       2048 kB\n\
         DirectMap4k:           0 kB\n",
        MEM_FREE_KB + MEM_TOTAL_KB / 4
    )
}

// ---------------------------------------------------------------------
// Kernel state shared by every process in the mount namespace
// ---------------------------------------------------------------------

#[derive(Default)]
pub struct TmpFs {
    pub files: BTreeMap<String, Rc<RefCell<Vec<u8>>>>,
    pub dirs: BTreeSet<String>,
    pub links: BTreeMap<String, String>,
}

/// The mount namespace object: mount table + tmpfs stores.
/// Hostname lives in the uts namespace and the process registry is
/// global (namespace.rs / Vfs), so unsharing one namespace never
/// accidentally diverges another.
pub struct KernelFs {
    pub mounts: MountTable,
    pub boot_unix: u64,
    boot: Instant,
    /// tmpfs stores by mount id, shared across fork like the mount.
    pub tmpfs: BTreeMap<u64, Rc<RefCell<TmpFs>>>,
    pub mnt_ns: u64,
}

impl KernelFs {
    pub fn new() -> Self {
        let mounts = MountTable::new();
        let mut tmpfs = BTreeMap::new();
        for m in mounts.mounts() {
            if m.fstype == "tmpfs" {
                tmpfs.insert(m.id, Rc::new(RefCell::new(TmpFs::default())));
            }
        }
        Self {
            mounts,
            boot_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            boot: Instant::now(),
            tmpfs,
            mnt_ns: 4026531840,
        }
    }

    pub fn uptime_secs(&self) -> f64 {
        self.boot.elapsed().as_secs_f64()
    }

    pub fn uptime_ticks(&self) -> u64 {
        // USER_HZ = 100.
        (self.uptime_secs() * 100.0) as u64
    }

    fn tmpfs_store(&mut self, mount_id: u64) -> Rc<RefCell<TmpFs>> {
        self.tmpfs
            .entry(mount_id)
            .or_insert_with(|| Rc::new(RefCell::new(TmpFs::default())))
            .clone()
    }

    /// Clone for unshare(CLONE_NEWNS): the mount table diverges
    /// from here, tmpfs contents stay shared (same superblock),
    /// boot time is the machine's, not the namespace's.
    pub fn unshare_clone(&self) -> KernelFs {
        KernelFs {
            mounts: self.mounts.clone(),
            boot_unix: self.boot_unix,
            boot: self.boot,
            tmpfs: self.tmpfs.clone(),
            mnt_ns: crate::namespace::next_ns_id(),
        }
    }

    fn render_proc_stat(&self, processes: &[ProcInfo]) -> String {
        let mut out = String::new();
        out.push_str("cpu  0 0 0 0 0 0 0 0 0 0\n");
        for i in 0..NCPU {
            out.push_str(&format!("cpu{i} 0 0 0 0 0 0 0 0 0 0\n"));
        }
        out.push_str(&format!(
            "intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\nsoftirq 0 0 0 0 0 0 0 0 0 0 0\n",
            self.boot_unix,
            processes.len().max(1)
        ));
        out
    }
}

impl Default for KernelFs {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------
// Virtual nodes
// ---------------------------------------------------------------------

pub const DT_UNKNOWN: u8 = 0;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;
pub const DT_CHR: u8 = 2;

#[derive(Debug, Clone)]
pub struct VEntry {
    pub name: String,
    pub ino: u64,
    pub dtype: u8,
}

#[derive(Debug, Clone)]
pub enum VNode {
    Dir {
        mode: u32,
        ino: u64,
        entries: Vec<VEntry>,
    },
    File {
        mode: u32,
        ino: u64,
        data: Rc<RefCell<Vec<u8>>>,
        writable: bool,
    },
    Symlink {
        ino: u64,
        target: String,
    },
    /// Character device the Vfs materialises itself (/dev/null etc.).
    CharDev {
        mode: u32,
        ino: u64,
        rdev: u64,
    },
}

impl VNode {
    pub fn mode(&self) -> u32 {
        match self {
            VNode::Dir { mode, .. } => *mode,
            VNode::File { mode, .. } => *mode,
            VNode::Symlink { .. } => 0o120777,
            VNode::CharDev { mode, .. } => *mode,
        }
    }
    pub fn ino(&self) -> u64 {
        match self {
            VNode::Dir { ino, .. }
            | VNode::File { ino, .. }
            | VNode::Symlink { ino, .. }
            | VNode::CharDev { ino, .. } => *ino,
        }
    }
    pub fn size(&self) -> i64 {
        match self {
            VNode::File { data, .. } => data.borrow().len() as i64,
            // proc files report size 0 and generate on read; ours are
            // materialised, so report the real length except keep 0
            // for the classic proc behaviour tools expect.
            _ => 0,
        }
    }
}

fn dir_node(path: &str, mode: u32, mut names: Vec<(&str, u8)>) -> VNode {
    names.sort();
    names.dedup();
    let mut entries = vec![
        VEntry {
            name: ".".into(),
            ino: ino_for(path),
            dtype: DT_DIR,
        },
        VEntry {
            name: "..".into(),
            ino: ino_for("/"),
            dtype: DT_DIR,
        },
    ];
    for (name, dtype) in names {
        entries.push(VEntry {
            ino: ino_for(&join_guest(path, name)),
            name: name.to_string(),
            dtype,
        });
    }
    VNode::Dir {
        mode,
        ino: ino_for(path),
        entries,
    }
}

fn file_node(path: &str, mode: u32, data: impl Into<Vec<u8>>, writable: bool) -> VNode {
    VNode::File {
        mode,
        ino: ino_for(path),
        data: Rc::new(RefCell::new(data.into())),
        writable,
    }
}

fn link_node(path: &str, target: String) -> VNode {
    VNode::Symlink {
        ino: ino_for(path),
        target,
    }
}

/// Everything lookup needs to know about the caller and the guest.
pub struct LookupCtx<'a> {
    pub current: &'a ProcInfo,
    pub processes: &'a [ProcInfo],
    /// fd number -> readlink target for the current process.
    pub fd_targets: &'a BTreeMap<i32, String>,
    pub pty_ids: &'a [u32],
    pub hostname: String,
    pub domainname: String,
}

impl<'a> LookupCtx<'a> {
    /// Process visible as `pid` in the reader's pid namespace.
    fn process(&self, pid: i32) -> Option<&ProcInfo> {
        if pid == self.current.ns_pid {
            Some(self.current)
        } else {
            self.processes
                .iter()
                .find(|p| p.pid_in(self.current.ns_ids.pid) == Some(pid))
        }
    }
    fn visible_pids(&self) -> Vec<i32> {
        let mut pids: Vec<i32> = self
            .processes
            .iter()
            .filter_map(|p| p.pid_in(self.current.ns_ids.pid))
            .collect();
        if !pids.contains(&self.current.ns_pid) {
            pids.push(self.current.ns_pid);
        }
        pids.sort_unstable();
        pids.dedup();
        pids
    }
}

/// Resolve a normalised guest path that lands on a virtual mount.
/// Returns Err(ENOENT) for unmodelled paths. Host-backed (rootfs /
/// bind-of-rootfs) paths are the caller's business and also answer
/// ENOENT here.
pub fn lookup(
    kernel: &mut KernelFs,
    ctx: &LookupCtx,
    guest_path: &str,
) -> Result<VNode, i64> {
    let path = normalize_guest_path("/", guest_path);
    let (mount, rel) = kernel.mounts.resolve(&path).ok_or(ENOENT)?;
    let mount = mount.clone();
    if !mount.is_virtual() {
        return Err(ENOENT);
    }
    // Effective path inside the filesystem: bind mounts re-root at
    // their backing subtree.
    let effective = match &mount.backing {
        Some(backing) => join_guest(backing, &rel),
        None => path.clone(),
    };
    // Without backing, the mount-relative path is already the
    // in-filesystem path (proc mounted at /tmp/mnt: rel is
    // "cpuinfo", not "tmp/mnt/cpuinfo"). With backing, strip the
    // filesystem root from the effective backing path.
    let eff_rel = if mount.backing.is_none() {
        rel.clone()
    } else {
        match mount.fstype.as_str() {
            "proc" => strip_mount_root(&effective, "/proc"),
            "sysfs" => strip_mount_root(&effective, "/sys"),
            "devtmpfs" => strip_mount_root(&effective, "/dev"),
            "devpts" => strip_mount_root(&effective, "/dev/pts"),
            _ => rel.clone(),
        }
    };
    match mount.fstype.as_str() {
        "proc" => proc_lookup(kernel, ctx, &path, &eff_rel),
        "sysfs" => sys_lookup(kernel, ctx, &path, &eff_rel),
        "devtmpfs" => dev_lookup(ctx, &path, &eff_rel),
        "devpts" => devpts_lookup(ctx, &path, &eff_rel),
        "tmpfs" | "mqueue" => tmpfs_lookup(kernel, &mount, &path, &rel),
        "cgroup2" => cgroup_lookup(ctx, &path, &rel),
        _ => Err(ENOENT),
    }
}

fn strip_mount_root(effective: &str, root: &str) -> String {
    if effective == root {
        String::new()
    } else if let Some(rest) = effective.strip_prefix(&format!("{root}/")) {
        rest.to_string()
    } else if effective.ends_with(root) {
        // Bind through the old root after pivot_root
        // (/oldroot/proc bound at /proc).
        String::new()
    } else if let Some(pos) = effective.find(&format!("{root}/")) {
        effective[pos + root.len() + 1..].to_string()
    } else {
        effective.trim_start_matches('/').to_string()
    }
}

const PROC_GLOBAL_FILES: &[&str] = &[
    "cpuinfo",
    "meminfo",
    "stat",
    "uptime",
    "version",
    "filesystems",
    "loadavg",
    "cmdline",
    "mounts",
    "mountinfo",
];

fn proc_lookup(
    kernel: &mut KernelFs,
    ctx: &LookupCtx,
    path: &str,
    rel: &str,
) -> Result<VNode, i64> {
    let mut owned_comps: Vec<String> =
        rel.split('/').filter(|c| !c.is_empty()).map(|c| c.to_string()).collect();
    // Bind mounts of /proc/self (or a path through it) arrive with
    // "self" as a non-final component; resolve it to the pid.
    if owned_comps.len() > 1 && owned_comps[0] == "self" {
        owned_comps[0] = ctx.current.ns_pid.to_string();
    }
    if owned_comps.len() > 1 && owned_comps[0] == "thread-self" {
        owned_comps.splice(
            0..1,
            [
                ctx.current.ns_pid.to_string(),
                "task".to_string(),
                ctx.current.ns_tid.to_string(),
            ],
        );
    }
    let comps: Vec<&str> = owned_comps.iter().map(|c| c.as_str()).collect();
    match comps.as_slice() {
        [] => {
            let mut names: Vec<(&str, u8)> = vec![
                ("self", DT_LNK),
                ("thread-self", DT_LNK),
                ("sys", DT_DIR),
                ("net", DT_DIR),
                ("fs", DT_DIR),
                ("tty", DT_DIR),
            ];
            for f in PROC_GLOBAL_FILES {
                names.push((f, if *f == "mounts" || *f == "mountinfo" { DT_LNK } else { DT_REG }));
            }
            let mut owned: Vec<String> = Vec::new();
            for pid in ctx.visible_pids() {
                owned.push(pid.to_string());
            }
            let mut entries: Vec<(&str, u8)> = names;
            for o in &owned {
                entries.push((o.as_str(), DT_DIR));
            }
            Ok(dir_node(path, 0o040555, entries))
        }
        ["self"] => Ok(link_node(path, ctx.current.ns_pid.to_string())),
        ["thread-self"] => Ok(link_node(
            path,
            format!("{}/task/{}", ctx.current.ns_pid, ctx.current.ns_tid),
        )),
        ["mounts"] => Ok(link_node(path, "self/mounts".into())),
        ["mountinfo"] => Ok(link_node(path, "self/mountinfo".into())),
        ["cpuinfo"] => Ok(file_node(path, 0o100444, render_cpuinfo(), false)),
        ["meminfo"] => Ok(file_node(path, 0o100444, render_meminfo(), false)),
        ["stat"] => Ok(file_node(
            path,
            0o100444,
            kernel.render_proc_stat(ctx.processes),
            false,
        )),
        ["uptime"] => Ok(file_node(
            path,
            0o100444,
            format!("{:.2} {:.2}\n", kernel.uptime_secs(), kernel.uptime_secs()),
            false,
        )),
        ["version"] => Ok(file_node(
            path,
            0o100444,
            format!("Linux version {OSRELEASE} (aixodia) #1 SMP PREEMPT\n"),
            false,
        )),
        ["filesystems"] => Ok(file_node(
            path,
            0o100444,
            "nodev\tsysfs\nnodev\ttmpfs\nnodev\tproc\nnodev\tdevtmpfs\nnodev\tdevpts\nnodev\trootfs\nnodev\toverlay\nnodev\tcgroup2\n",
            false,
        )),
        ["loadavg"] => Ok(file_node(
            path,
            0o100444,
            format!(
                "0.00 0.00 0.00 1/{} {}\n",
                ctx.visible_pids().len().max(1),
                ctx.current.ns_pid
            ),
            false,
        )),
        ["cmdline"] => Ok(file_node(path, 0o100444, "aixodia\n", false)),
        ["net"] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("dev", DT_REG),
                ("route", DT_REG),
                ("tcp", DT_REG),
                ("tcp6", DT_REG),
                ("udp", DT_REG),
                ("udp6", DT_REG),
                ("unix", DT_REG),
                ("arp", DT_REG),
                ("if_inet6", DT_REG),
            ],
        )),
        ["net", "dev"] => Ok(file_node(path, 0o100444, render_net_dev(ctx.current), false)),
        ["net", "route"] => Ok(file_node(
            path,
            0o100444,
            if ctx.current.net_initial {
                "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                 eth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
            } else {
                // Isolated namespace: loopback only, no routes.
                "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n"
            },
            false,
        )),
        ["net", "tcp"] | ["net", "tcp6"] | ["net", "udp"] | ["net", "udp6"] => Ok(file_node(
            path,
            0o100444,
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
            false,
        )),
        ["net", "unix"] => Ok(file_node(
            path,
            0o100444,
            "Num       RefCount Protocol Flags    Type St Inode Path\n",
            false,
        )),
        ["net", "arp"] => Ok(file_node(
            path,
            0o100444,
            "IP address       HW type     Flags       HW address            Mask     Device\n",
            false,
        )),
        ["net", "if_inet6"] => Ok(file_node(
            path,
            0o100444,
            if ctx.current.net_initial {
                "00000000000000000000000000000001 01 80 10 80       lo\n"
            } else {
                ""
            },
            false,
        )),
        ["fs"] => Ok(dir_node(path, 0o040555, vec![])),
        ["tty"] => Ok(dir_node(
            path,
            0o040555,
            vec![("drivers", DT_REG), ("ldiscs", DT_REG)],
        )),
        ["tty", "drivers"] => Ok(file_node(
            path,
            0o100444,
            "/dev/tty             /dev/tty        5       0 system:/dev/tty\n\
             /dev/console         /dev/console    5       1 system:console\n\
             /dev/ptmx            /dev/ptmx       5       2 system\n\
             pty_slave            /dev/pts      136 0-1048575 pty:slave\n",
            false,
        )),
        ["tty", "ldiscs"] => Ok(file_node(path, 0o100444, "n_tty\t1\n", false)),
        ["sys"] => Ok(dir_node(
            path,
            0o040555,
            vec![("kernel", DT_DIR), ("fs", DT_DIR), ("vm", DT_DIR), ("net", DT_DIR)],
        )),
        ["sys", "kernel"] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("hostname", DT_REG),
                ("osrelease", DT_REG),
                ("ostype", DT_REG),
                ("version", DT_REG),
                ("domainname", DT_REG),
                ("overflowuid", DT_REG),
                ("overflowgid", DT_REG),
                ("cap_last_cap", DT_REG),
                ("unprivileged_userns_clone", DT_REG),
                ("threads-max", DT_REG),
                ("pid_max", DT_REG),
                ("ngroups_max", DT_REG),
                ("sched_rt_runtime_us", DT_REG),
            ],
        )),
        ["sys", "kernel", "overflowuid"] => {
            Ok(file_node(path, 0o100644, "65534\n", true))
        }
        ["sys", "kernel", "overflowgid"] => {
            Ok(file_node(path, 0o100644, "65534\n", true))
        }
        ["sys", "kernel", "cap_last_cap"] => {
            Ok(file_node(path, 0o100444, "40\n", false))
        }
        ["sys", "kernel", "unprivileged_userns_clone"] => {
            Ok(file_node(path, 0o100644, "1\n", true))
        }
        ["sys", "kernel", "threads-max"] => {
            Ok(file_node(path, 0o100644, "32768\n", true))
        }
        ["sys", "kernel", "pid_max"] => {
            Ok(file_node(path, 0o100644, "4194304\n", true))
        }
        ["sys", "kernel", "ngroups_max"] => {
            Ok(file_node(path, 0o100444, "65536\n", false))
        }
        ["sys", "kernel", "sched_rt_runtime_us"] => {
            Ok(file_node(path, 0o100644, "950000\n", true))
        }
        ["sys", "kernel", "hostname"] => Ok(file_node(
            path,
            0o100644,
            format!("{}\n", ctx.hostname),
            true,
        )),
        ["sys", "kernel", "osrelease"] => {
            Ok(file_node(path, 0o100444, format!("{OSRELEASE}\n"), false))
        }
        ["sys", "kernel", "ostype"] => Ok(file_node(path, 0o100444, "Linux\n", false)),
        ["sys", "kernel", "version"] => {
            Ok(file_node(path, 0o100444, "#1 SMP PREEMPT\n", false))
        }
        ["sys", "kernel", "domainname"] => Ok(file_node(
            path,
            0o100644,
            format!("{}\n", ctx.domainname),
            true,
        )),
        ["sys", "fs"] => Ok(dir_node(
            path,
            0o040555,
            vec![("file-max", DT_REG), ("file-nr", DT_REG), ("nr_open", DT_REG)],
        )),
        ["sys", "fs", "file-max"] => Ok(file_node(path, 0o100644, "1048576\n", true)),
        ["sys", "fs", "file-nr"] => Ok(file_node(path, 0o100444, "0\t0\t1048576\n", false)),
        ["sys", "fs", "nr_open"] => Ok(file_node(path, 0o100644, "1048576\n", true)),
        ["sys", "vm"] => Ok(dir_node(
            path,
            0o040555,
            vec![("overcommit_memory", DT_REG), ("swappiness", DT_REG)],
        )),
        ["sys", "vm", "overcommit_memory"] => Ok(file_node(path, 0o100644, "0\n", true)),
        ["sys", "vm", "swappiness"] => Ok(file_node(path, 0o100644, "60\n", true)),
        ["sys", "net"] => Ok(dir_node(path, 0o040555, vec![("core", DT_DIR)])),
        ["sys", "net", "core"] => Ok(dir_node(
            path,
            0o040555,
            vec![("somaxconn", DT_REG), ("rmem_max", DT_REG), ("wmem_max", DT_REG)],
        )),
        ["sys", "net", "core", "somaxconn"] => Ok(file_node(path, 0o100644, "4096\n", true)),
        ["sys", "net", "core", "rmem_max"] => {
            Ok(file_node(path, 0o100644, "212992\n", true))
        }
        ["sys", "net", "core", "wmem_max"] => {
            Ok(file_node(path, 0o100644, "212992\n", true))
        }
        [pid_str, rest @ ..] => {
            let pid: i32 = pid_str.parse().map_err(|_| ENOENT)?;
            let proc = ctx.process(pid).ok_or(ENOENT)?.clone();
            proc_pid_lookup(kernel, ctx, path, &proc, rest)
        }
    }
}

fn proc_pid_lookup(
    kernel: &mut KernelFs,
    ctx: &LookupCtx,
    path: &str,
    proc: &ProcInfo,
    rest: &[&str],
) -> Result<VNode, i64> {
    let is_current = proc.pid == ctx.current.pid;
    match rest {
        [] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("attr", DT_DIR),
                ("auxv", DT_REG),
                ("cgroup", DT_REG),
                ("cmdline", DT_REG),
                ("comm", DT_REG),
                ("cwd", DT_LNK),
                ("environ", DT_REG),
                ("exe", DT_LNK),
                ("fd", DT_DIR),
                ("fdinfo", DT_DIR),
                ("io", DT_REG),
                ("limits", DT_REG),
                ("loginuid", DT_REG),
                ("maps", DT_REG),
                ("mountinfo", DT_REG),
                ("mounts", DT_REG),
                ("ns", DT_DIR),
                ("root", DT_LNK),
                ("sessionid", DT_REG),
                ("smaps", DT_REG),
                ("stat", DT_REG),
                ("statm", DT_REG),
                ("status", DT_REG),
                ("syscall", DT_REG),
                ("task", DT_DIR),
                ("uid_map", DT_REG),
                ("gid_map", DT_REG),
                ("setgroups", DT_REG),
                ("oom_score", DT_REG),
                ("oom_score_adj", DT_REG),
                ("wchan", DT_REG),
            ],
        )),
        ["exe"] => Ok(link_node(path, proc.exe.clone())),
        ["cwd"] => Ok(link_node(path, proc.cwd.clone())),
        ["root"] => Ok(link_node(path, "/".into())),
        ["cmdline"] => Ok(file_node(path, 0o100444, render_cmdline(proc), false)),
        ["environ"] => Ok(file_node(path, 0o100600, render_environ(proc), false)),
        ["comm"] => Ok(file_node(path, 0o100644, format!("{}\n", proc.comm()), true)),
        ["status"] => Ok(file_node(
            path,
            0o100444,
            render_status(proc, &ctx.current.user_ns, ctx.current.ns_ids.pid),
            false,
        )),
        ["stat"] => Ok(file_node(
            path,
            0o100444,
            render_stat(proc, ctx.current.ns_ids.pid),
            false,
        )),
        ["uid_map"] => Ok(file_node(path, 0o100644, proc.user_ns.render_uid_map(), true)),
        ["gid_map"] => Ok(file_node(path, 0o100644, proc.user_ns.render_gid_map(), true)),
        ["setgroups"] => Ok(file_node(
            path,
            0o100644,
            if proc.user_ns.setgroups_allow() { "allow\n" } else { "deny\n" },
            true,
        )),
        ["oom_score"] => Ok(file_node(path, 0o100444, "0\n", false)),
        ["oom_score_adj"] => Ok(file_node(path, 0o100644, "0\n", true)),
        ["statm"] => Ok(file_node(path, 0o100444, "16384 4096 1024 1024 0 8192 0\n", false)),
        ["maps"] | ["smaps"] => Ok(file_node(path, 0o100444, Vec::new(), false)),
        ["auxv"] => Ok(file_node(path, 0o100600, vec![0u8; 16], false)),
        ["mounts"] => Ok(file_node(path, 0o100444, kernel.mounts.render_mounts(), false)),
        ["mountinfo"] => Ok(file_node(
            path,
            0o100444,
            kernel.mounts.render_mountinfo(),
            false,
        )),
        ["cgroup"] => Ok(file_node(path, 0o100444, "0::/\n", false)),
        ["loginuid"] => Ok(file_node(
            path,
            0o100644,
            format!("{}", ctx.current.user_ns.uid_out(proc.uid)),
            true,
        )),
        ["sessionid"] => Ok(file_node(
            path,
            0o100444,
            format!("{}", proc.ns_sid),
            false,
        )),
        ["wchan"] => Ok(file_node(path, 0o100444, "0", false)),
        ["syscall"] => Ok(file_node(path, 0o100600, "running\n", false)),
        ["io"] => Ok(file_node(
            path,
            0o100600,
            "rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n",
            false,
        )),
        ["limits"] => Ok(file_node(path, 0o100444, render_limits(), false)),
        ["attr"] => Ok(dir_node(path, 0o040555, vec![("current", DT_REG)])),
        ["attr", "current"] => Ok(file_node(path, 0o100666, "unconfined\0", true)),
        ["fd"] => {
            let fds: Vec<i32> = if is_current {
                ctx.fd_targets.keys().copied().collect()
            } else {
                proc.fds.clone()
            };
            let owned: Vec<String> = fds.iter().map(|f| f.to_string()).collect();
            let entries: Vec<(&str, u8)> =
                owned.iter().map(|s| (s.as_str(), DT_LNK)).collect();
            Ok(dir_node(path, 0o040500, entries))
        }
        ["fd", n] => {
            let fd: i32 = n.parse().map_err(|_| ENOENT)?;
            if is_current {
                let target = ctx.fd_targets.get(&fd).ok_or(ENOENT)?;
                Ok(link_node(path, target.clone()))
            } else if proc.fds.contains(&fd) {
                Ok(link_node(
                    path,
                    match fd {
                        0 | 1 | 2 => "/dev/tty".to_string(),
                        _ => format!("anon_inode:[{fd}]"),
                    },
                ))
            } else {
                Err(ENOENT)
            }
        }
        ["fdinfo"] => {
            let fds: Vec<i32> = if is_current {
                ctx.fd_targets.keys().copied().collect()
            } else {
                proc.fds.clone()
            };
            let owned: Vec<String> = fds.iter().map(|f| f.to_string()).collect();
            let entries: Vec<(&str, u8)> =
                owned.iter().map(|s| (s.as_str(), DT_REG)).collect();
            Ok(dir_node(path, 0o040500, entries))
        }
        ["fdinfo", n] => {
            let fd: i32 = n.parse().map_err(|_| ENOENT)?;
            let known = if is_current {
                ctx.fd_targets.contains_key(&fd)
            } else {
                proc.fds.contains(&fd)
            };
            if known {
                Ok(file_node(path, 0o100444, "pos:\t0\nflags:\t0100002\nmnt_id:\t1\n", false))
            } else {
                Err(ENOENT)
            }
        }
        ["ns"] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("cgroup", DT_LNK),
                ("ipc", DT_LNK),
                ("mnt", DT_LNK),
                ("net", DT_LNK),
                ("pid", DT_LNK),
                ("time", DT_LNK),
                ("user", DT_LNK),
                ("uts", DT_LNK),
            ],
        )),
        ["ns", which] => {
            let kind = NsKind::from_name(which).ok_or(ENOENT)?;
            // pid_for_children/time_for_children report the
            // namespace children will be born into; we do not
            // track it in ProcInfo, so they answer the current
            // one (exact unless unshare(NEWPID) already ran).
            Ok(link_node(
                path,
                format!("{}:[{}]", kind.name(), proc.ns_ids.get(kind)),
            ))
        }
        ["task"] => {
            let owned = proc.ns_tid.to_string();
            Ok(dir_node(path, 0o040555, vec![(owned.as_str(), DT_DIR)]))
        }
        ["task", tid] => {
            if tid.parse::<i32>().ok() == Some(proc.ns_tid) {
                // A task dir mirrors the process dir for the main thread.
                proc_pid_lookup(kernel, ctx, path, proc, &[])
            } else {
                Err(ENOENT)
            }
        }
        ["task", tid, inner @ ..] => {
            if tid.parse::<i32>().ok() == Some(proc.ns_tid) {
                proc_pid_lookup(kernel, ctx, path, proc, inner)
            } else {
                Err(ENOENT)
            }
        }
        _ => Err(ENOENT),
    }
}

fn render_limits() -> String {
    let mut out = String::from(
        "Limit                     Soft Limit           Hard Limit           Units\n",
    );
    for (name, soft, hard, unit) in [
        ("Max cpu time", "unlimited", "unlimited", "seconds"),
        ("Max file size", "unlimited", "unlimited", "bytes"),
        ("Max data size", "unlimited", "unlimited", "bytes"),
        ("Max stack size", "8388608", "8388608", "bytes"),
        ("Max core file size", "0", "unlimited", "bytes"),
        ("Max resident set", "unlimited", "unlimited", "bytes"),
        ("Max processes", "8192", "8192", "processes"),
        ("Max open files", "1024", "4096", "files"),
        ("Max locked memory", "8388608", "8388608", "bytes"),
        ("Max address space", "unlimited", "unlimited", "bytes"),
        ("Max file locks", "unlimited", "unlimited", "locks"),
        ("Max pending signals", "8192", "8192", "signals"),
        ("Max msgqueue size", "819200", "819200", "bytes"),
        ("Max nice priority", "0", "0", ""),
        ("Max realtime priority", "0", "0", ""),
        ("Max realtime timeout", "unlimited", "unlimited", "us"),
    ] {
        out.push_str(&format!("{name:<26}{soft:<21}{hard:<21}{unit}\n"));
    }
    out
}

fn render_net_dev(current: &ProcInfo) -> String {
    let mut out = String::from(
        "Inter-|   Receive                                                |  Transmit\n \
         face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n",
    );
    out.push_str("    lo: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n");
    if current.net_initial {
        out.push_str("  eth0: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n");
    }
    out
}

/// Minimal cgroup2 hierarchy: one root cgroup, controllers listed,
/// cgroup.procs naming the reader. Writing procs is accepted by
/// the write hook only for pids that exist (single cgroup: moving
/// within it is a no-op, as on a real root-only hierarchy).
fn cgroup_lookup(ctx: &LookupCtx, path: &str, rel: &str) -> Result<VNode, i64> {
    let comps: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    let limits = ctx
        .current
        .ns_state
        .as_ref()
        .map(|ns| ns.cgroup.limits.borrow().clone())
        .unwrap_or_default();
    let fmt_max = |v: Option<u64>| match v {
        Some(n) => format!("{n}\n"),
        None => "max\n".to_string(),
    };
    match comps.as_slice() {
        [] => Ok(dir_node(
            path,
            0o040755,
            vec![
                ("cgroup.controllers", DT_REG),
                ("cgroup.procs", DT_REG),
                ("cgroup.subtree_control", DT_REG),
                ("cgroup.max.depth", DT_REG),
                ("cgroup.max.descendants", DT_REG),
                ("cgroup.stat", DT_REG),
                ("cgroup.type", DT_REG),
                ("cpu.max", DT_REG),
                ("cpu.stat", DT_REG),
                ("memory.max", DT_REG),
                ("memory.current", DT_REG),
                ("memory.events", DT_REG),
                ("pids.max", DT_REG),
                ("pids.current", DT_REG),
                ("pids.events", DT_REG),
            ],
        )),
        ["cgroup.controllers"] => Ok(file_node(path, 0o100444, "cpu memory pids\n", false)),
        ["cgroup.procs"] => Ok(file_node(
            path,
            0o100644,
            ctx.processes
                .iter()
                .filter_map(|p| p.pid_in(ctx.current.ns_ids.pid))
                .map(|pid| format!("{pid}\n"))
                .collect::<String>(),
            true,
        )),
        ["cgroup.subtree_control"] => Ok(file_node(
            path,
            0o100644,
            if limits.subtree_control.is_empty() {
                "\n".to_string()
            } else {
                format!("{}\n", limits.subtree_control)
            },
            true,
        )),
        ["cgroup.max.depth"] | ["cgroup.max.descendants"] => {
            Ok(file_node(path, 0o100644, "max\n", true))
        }
        ["cgroup.stat"] => Ok(file_node(path, 0o100444, "nr_descendants 0\nnr_dying_descendants 0\n", false)),
        ["cgroup.type"] => Ok(file_node(path, 0o100444, "domain\n", false)),
        ["cpu.max"] => Ok(file_node(
            path,
            0o100644,
            if limits.cpu_max.is_empty() {
                "max 100000\n".to_string()
            } else {
                format!("{}\n", limits.cpu_max)
            },
            true,
        )),
        ["cpu.stat"] => Ok(file_node(
            path,
            0o100444,
            "usage_usec 0\nuser_usec 0\nsystem_usec 0\nnr_periods 0\nnr_throttled 0\nthrottled_usec 0\n",
            false,
        )),
        ["memory.max"] => Ok(file_node(path, 0o100644, fmt_max(limits.memory_max), true)),
        ["pids.max"] => Ok(file_node(path, 0o100644, fmt_max(limits.pids_max), true)),
        ["pids.current"] => Ok(file_node(
            path,
            0o100444,
            format!("{}\n", ctx.processes.len().max(1)),
            false,
        )),
        ["memory.current"] => Ok(file_node(path, 0o100444, "0\n", false)),
        ["memory.events"] => Ok(file_node(
            path,
            0o100444,
            "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n",
            false,
        )),
        ["pids.events"] => Ok(file_node(path, 0o100444, "max 0\n", false)),
        _ => Err(ENOENT),
    }
}

fn sys_lookup(
    _kernel: &mut KernelFs,
    ctx: &LookupCtx,
    path: &str,
    rel: &str,
) -> Result<VNode, i64> {
    let comps: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    match comps.as_slice() {
        [] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("block", DT_DIR),
                ("bus", DT_DIR),
                ("class", DT_DIR),
                ("dev", DT_DIR),
                ("devices", DT_DIR),
                ("firmware", DT_DIR),
                ("fs", DT_DIR),
                ("kernel", DT_DIR),
                ("module", DT_DIR),
                ("power", DT_DIR),
            ],
        )),
        ["kernel"] => Ok(dir_node(
            path,
            0o040555,
            vec![
                ("hostname", DT_REG),
                ("ostype", DT_REG),
                ("osrelease", DT_REG),
                ("version", DT_REG),
                ("uevent_seqnum", DT_REG),
            ],
        )),
        ["kernel", "hostname"] => Ok(file_node(
            path,
            0o100644,
            format!("{}\n", ctx.hostname),
            true,
        )),
        ["kernel", "ostype"] => Ok(file_node(path, 0o100444, "Linux\n", false)),
        ["kernel", "osrelease"] => {
            Ok(file_node(path, 0o100444, format!("{OSRELEASE}\n"), false))
        }
        ["kernel", "version"] => Ok(file_node(path, 0o100444, "#1 SMP PREEMPT\n", false)),
        ["kernel", "uevent_seqnum"] => Ok(file_node(path, 0o100444, "0\n", false)),
        ["devices"] => Ok(dir_node(path, 0o040555, vec![("system", DT_DIR)])),
        ["devices", "system"] => Ok(dir_node(
            path,
            0o040555,
            vec![("cpu", DT_DIR), ("memory", DT_DIR), ("node", DT_DIR)],
        )),
        ["devices", "system", "cpu"] => {
            let mut names: Vec<(&str, u8)> = vec![
                ("online", DT_REG),
                ("possible", DT_REG),
                ("present", DT_REG),
                ("offline", DT_REG),
                ("kernel_max", DT_REG),
                ("isolated", DT_REG),
                ("nohz_full", DT_REG),
            ];
            let owned: Vec<String> = (0..NCPU).map(|i| format!("cpu{i}")).collect();
            for o in &owned {
                names.push((o.as_str(), DT_DIR));
            }
            Ok(dir_node(path, 0o040555, names))
        }
        ["devices", "system", "cpu", "online"]
        | ["devices", "system", "cpu", "possible"]
        | ["devices", "system", "cpu", "present"] => Ok(file_node(
            path,
            0o100444,
            if NCPU == 1 {
                "0\n".to_string()
            } else {
                format!("0-{}\n", NCPU - 1)
            },
            false,
        )),
        ["devices", "system", "cpu", "offline"]
        | ["devices", "system", "cpu", "isolated"]
        | ["devices", "system", "cpu", "nohz_full"] => {
            Ok(file_node(path, 0o100444, "\n", false))
        }
        ["devices", "system", "cpu", "kernel_max"] => {
            Ok(file_node(path, 0o100444, "63\n", false))
        }
        ["devices", "system", "cpu", cpu] => {
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx >= NCPU {
                return Err(ENOENT);
            }
            Ok(dir_node(
                path,
                0o040555,
                vec![
                    ("online", DT_REG),
                    ("topology", DT_DIR),
                    ("cache", DT_DIR),
                    ("cpufreq", DT_DIR),
                ],
            ))
        }
        ["devices", "system", "cpu", cpu, "online"] => {
            // cpu0 has no online file on real sysfs (it cannot be
            // offlined); other CPUs do. With NCPU=1 this is ENOENT.
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx == 0 || idx >= NCPU {
                Err(ENOENT)
            } else {
                Ok(file_node(path, 0o100644, "1\n", true))
            }
        }
        ["devices", "system", "cpu", cpu, "topology"] => {
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx >= NCPU {
                return Err(ENOENT);
            }
            Ok(dir_node(
                path,
                0o040555,
                vec![
                    ("core_id", DT_REG),
                    ("physical_package_id", DT_REG),
                    ("cluster_id", DT_REG),
                    ("core_cpus_list", DT_REG),
                    ("thread_siblings_list", DT_REG),
                ],
            ))
        }
        ["devices", "system", "cpu", cpu, "topology", leaf] => {
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx >= NCPU {
                return Err(ENOENT);
            }
            let val = match *leaf {
                "core_id" | "physical_package_id" | "cluster_id" => format!("{idx}\n"),
                "core_cpus_list" | "thread_siblings_list" => format!("{idx}\n"),
                _ => return Err(ENOENT),
            };
            Ok(file_node(path, 0o100444, val, false))
        }
        ["devices", "system", "cpu", cpu, "cache"] => {
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx >= NCPU {
                return Err(ENOENT);
            }
            Ok(dir_node(path, 0o040555, vec![]))
        }
        ["devices", "system", "cpu", cpu, "cpufreq"] => {
            let idx = parse_cpu_index(cpu).ok_or(ENOENT)?;
            if idx >= NCPU {
                return Err(ENOENT);
            }
            // No cpufreq driver in the guest: an empty dir, and the
            // usual scaling_* files answer ENOENT, as on a kernel
            // without cpufreq support.
            Ok(dir_node(path, 0o040555, vec![]))
        }
        ["devices", "system", "memory"] => Ok(dir_node(
            path,
            0o040555,
            vec![("block_size_bytes", DT_REG)],
        )),
        ["devices", "system", "memory", "block_size_bytes"] => {
            Ok(file_node(path, 0o100444, "8000000\n", false))
        }
        ["devices", "system", "node"] => Ok(dir_node(
            path,
            0o040555,
            vec![("online", DT_REG), ("possible", DT_REG), ("node0", DT_DIR)],
        )),
        ["devices", "system", "node", "online"]
        | ["devices", "system", "node", "possible"] => {
            Ok(file_node(path, 0o100444, "0\n", false))
        }
        ["devices", "system", "node", "node0"] => Ok(dir_node(
            path,
            0o040555,
            vec![("cpulist", DT_REG), ("meminfo", DT_REG)],
        )),
        ["devices", "system", "node", "node0", "cpulist"] => {
            Ok(file_node(path, 0o100444, "0\n", false))
        }
        ["devices", "system", "node", "node0", "meminfo"] => Ok(file_node(
            path,
            0o100444,
            format!("Node 0 MemTotal:       {MEM_TOTAL_KB} kB\nNode 0 MemFree:        {MEM_FREE_KB} kB\n"),
            false,
        )),
        ["class"] => Ok(dir_node(
            path,
            0o040555,
            vec![("tty", DT_DIR), ("net", DT_DIR), ("block", DT_DIR)],
        )),
        ["class", "tty"] => Ok(dir_node(
            path,
            0o040555,
            vec![("console", DT_LNK), ("tty", DT_LNK), ("ptmx", DT_LNK)],
        )),
        ["class", "net"] => {
            let mut names: Vec<(&str, u8)> = vec![("lo", DT_DIR)];
            if ctx.current.net_initial {
                names.push(("eth0", DT_DIR));
            }
            Ok(dir_node(path, 0o040555, names))
        }
        ["class", "net", iface] => {
            let known = *iface == "lo" || (*iface == "eth0" && ctx.current.net_initial);
            if !known {
                return Err(ENOENT);
            }
            Ok(dir_node(
                path,
                0o040555,
                vec![
                    ("operstate", DT_REG),
                    ("flags", DT_REG),
                    ("mtu", DT_REG),
                    ("address", DT_REG),
                    ("ifindex", DT_REG),
                    ("carrier", DT_REG),
                ],
            ))
        }
        ["class", "net", iface, leaf] => {
            let is_lo = *iface == "lo";
            let known = is_lo || (*iface == "eth0" && ctx.current.net_initial);
            if !known {
                return Err(ENOENT);
            }
            let up = if is_lo { ctx.current.lo_up } else { true };
            let val = match *leaf {
                "operstate" => if up { "up\n" } else { "down\n" }.to_string(),
                "flags" => format!("{:#x}\n", if is_lo { 0x9 } else { 0x1003 } | if up { 0x1 } else { 0 }),
                "mtu" => if is_lo { "65536\n" } else { "1500\n" }.to_string(),
                "address" => if is_lo {
                    "00:00:00:00:00:00\n".to_string()
                } else {
                    "02:00:00:00:00:01\n".to_string()
                },
                "ifindex" => if is_lo { "1\n" } else { "2\n" }.to_string(),
                "carrier" => if up { "1\n" } else { "0\n" }.to_string(),
                _ => return Err(ENOENT),
            };
            Ok(file_node(path, 0o100444, val, false))
        }
        ["class", "block"] => Ok(dir_node(path, 0o040555, vec![])),
        ["bus"] | ["block"] | ["dev"] | ["firmware"] | ["fs"] | ["module"] | ["power"] => {
            Ok(dir_node(path, 0o040555, vec![]))
        }
        _ => Err(ENOENT),
    }
}

fn parse_cpu_index(s: &str) -> Option<usize> {
    s.strip_prefix("cpu")?.parse().ok()
}

fn dev_lookup(ctx: &LookupCtx, path: &str, rel: &str) -> Result<VNode, i64> {
    let comps: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    match comps.as_slice() {
        [] => Ok(dir_node(
            path,
            0o040755,
            vec![
                ("console", DT_CHR),
                ("fd", DT_LNK),
                ("full", DT_CHR),
                ("null", DT_CHR),
                ("ptmx", DT_CHR),
                ("pts", DT_DIR),
                ("random", DT_CHR),
                ("shm", DT_DIR),
                ("stderr", DT_LNK),
                ("stdin", DT_LNK),
                ("stdout", DT_LNK),
                ("tty", DT_CHR),
                ("urandom", DT_CHR),
                ("zero", DT_CHR),
            ],
        )),
        ["null"] => Ok(VNode::CharDev { mode: 0o020666, ino: ino_for(path), rdev: (1 << 8) | 3 }),
        ["zero"] => Ok(VNode::CharDev { mode: 0o020666, ino: ino_for(path), rdev: (1 << 8) | 5 }),
        ["full"] => Ok(VNode::CharDev { mode: 0o020666, ino: ino_for(path), rdev: (1 << 8) | 7 }),
        ["random"] => Ok(VNode::CharDev { mode: 0o020666, ino: ino_for(path), rdev: (1 << 8) | 8 }),
        ["urandom"] => Ok(VNode::CharDev { mode: 0o020666, ino: ino_for(path), rdev: (1 << 8) | 9 }),
        ["tty"] | ["console"] => Ok(VNode::CharDev {
            mode: 0o020666,
            ino: ino_for(path),
            rdev: (5 << 8),
        }),
        ["ptmx"] => Ok(VNode::CharDev {
            mode: 0o020666,
            ino: ino_for(path),
            rdev: (5 << 8) | 2,
        }),
        ["fd"] => Ok(link_node(path, "/proc/self/fd".into())),
        ["stdin"] => Ok(link_node(path, "/proc/self/fd/0".into())),
        ["stdout"] => Ok(link_node(path, "/proc/self/fd/1".into())),
        ["stderr"] => Ok(link_node(path, "/proc/self/fd/2".into())),
        ["pts"] => devpts_lookup(ctx, path, ""),
        ["pts", n] => devpts_lookup(ctx, path, n),
        _ => Err(ENOENT),
    }
}

fn devpts_lookup(ctx: &LookupCtx, path: &str, rel: &str) -> Result<VNode, i64> {
    let comps: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    match comps.as_slice() {
        [] => {
            let owned: Vec<String> = ctx.pty_ids.iter().map(|i| i.to_string()).collect();
            let mut names: Vec<(&str, u8)> = vec![("ptmx", DT_CHR)];
            for o in &owned {
                names.push((o.as_str(), DT_CHR));
            }
            Ok(dir_node(path, 0o040755, names))
        }
        ["ptmx"] => Ok(VNode::CharDev {
            mode: 0o020666,
            ino: ino_for(path),
            rdev: (5 << 8) | 2,
        }),
        [n] => {
            let id: u32 = n.parse().map_err(|_| ENOENT)?;
            if ctx.pty_ids.contains(&id) {
                Ok(VNode::CharDev {
                    mode: 0o020620,
                    ino: ino_for(path),
                    rdev: (136 << 8) | id as u64,
                })
            } else {
                Err(ENOENT)
            }
        }
        _ => Err(ENOENT),
    }
}

fn tmpfs_lookup(
    kernel: &mut KernelFs,
    mount: &Mount,
    path: &str,
    rel: &str,
) -> Result<VNode, i64> {
    let store = kernel.tmpfs_store(mount.id);
    let store = store.borrow();
    if rel.is_empty() || store.dirs.contains(rel) {
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        let mut names: Vec<(String, u8)> = Vec::new();
        for d in &store.dirs {
            if let Some(rest) = d.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    names.push((rest.to_string(), DT_DIR));
                }
            }
        }
        for f in store.files.keys() {
            if let Some(rest) = f.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    names.push((rest.to_string(), DT_REG));
                }
            }
        }
        for f in store.links.keys() {
            if let Some(rest) = f.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    names.push((rest.to_string(), DT_LNK));
                }
            }
        }
        names.sort();
        names.dedup();
        let entries: Vec<(&str, u8)> =
            names.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        return Ok(dir_node(path, 0o041777, entries));
    }
    if let Some(data) = store.files.get(rel) {
        return Ok(VNode::File {
            mode: 0o100644,
            ino: ino_for(path),
            data: Rc::clone(data),
            writable: true,
        });
    }
    if let Some(target) = store.links.get(rel) {
        return Ok(link_node(path, target.clone()));
    }
    Err(ENOENT)
}

// ---------------------------------------------------------------------
// Vfs integration
// ---------------------------------------------------------------------

/// Full stat answer for the syscall layer (statx/newfstatat).
#[derive(Debug, Clone, Copy)]
pub struct VStat {
    pub mode: u32,
    pub size: i64,
    pub dev: u64,
    pub ino: u64,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub rdev: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
}

impl Vfs {
    pub fn set_current_process(&mut self, info: ProcInfo) {
        self.proc_registry
            .borrow_mut()
            .insert(info.pid, info.clone());
        self.current = info;
        self.processes = self.proc_registry.borrow().values().cloned().collect();
    }

    pub fn set_processes(&mut self, list: Vec<ProcInfo>) {
        {
            let mut registry = self.proc_registry.borrow_mut();
            for info in list {
                registry.insert(info.pid, info);
            }
        }
        self.processes = self.proc_registry.borrow().values().cloned().collect();
    }

    pub fn forget_process(&mut self, pid: i32) {
        self.proc_registry.borrow_mut().remove(&pid);
        self.processes = self.proc_registry.borrow().values().cloned().collect();
    }

    pub fn kernel_rc(&self) -> Rc<RefCell<KernelFs>> {
        Rc::clone(&self.kernel)
    }

    pub fn mnt_ns_id(&self) -> u64 {
        self.kernel.borrow().mnt_ns
    }

    pub fn hostname(&self) -> String {
        self.ns.uts.hostname.borrow().clone()
    }

    pub fn set_hostname(&mut self, name: &str) -> i64 {
        if name.is_empty() || name.len() > 64 || name.contains('/') {
            return EINVAL;
        }
        *self.ns.uts.hostname.borrow_mut() = name.to_string();
        0
    }

    pub fn set_domainname(&mut self, name: &str) -> i64 {
        if name.len() > 64 {
            return EINVAL;
        }
        *self.ns.uts.domainname.borrow_mut() = name.to_string();
        0
    }

    pub fn uptime_ticks(&self) -> u64 {
        self.kernel.borrow().uptime_ticks()
    }

    /// Guest absolute path for a dirfd-relative or absolute path.
    pub fn guest_abs(&self, dirfd: i32, guest_path: &str) -> String {
        // Fast join for the common already-clean path (no dot
        // components, no doubled slash, no trailing slash):
        // normalize_guest_path splits and rejoins every component
        // on every path syscall.
        let clean = !guest_path.contains("//")
            && !guest_path.ends_with('/')
            && !guest_path.split('/').any(|p| p == "." || p == "..");
        if guest_path.starts_with('/') {
            return if clean {
                guest_path.to_string()
            } else {
                normalize_guest_path("/", guest_path)
            };
        }
        let base = match dirfd {
            -100 => self.getcwd(),
            fd => match self.fds.get(&fd) {
                Some(Fd::VirtualDir { path, .. }) => path.clone(),
                Some(Fd::Dir { host, .. }) => self.host_to_guest(host),
                _ => self.getcwd(),
            },
        };
        if clean && !guest_path.is_empty() {
            if base == "/" {
                format!("/{guest_path}")
            } else {
                format!("{base}/{guest_path}")
            }
        } else {
            normalize_guest_path(&base, guest_path)
        }
    }

    pub fn host_to_guest(&self, host: &std::path::Path) -> String {
        match host.strip_prefix(&self.root) {
            Ok(rel) => {
                let s = rel.to_string_lossy();
                if s.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{s}")
                }
            }
            Err(_) => "/".to_string(),
        }
    }

    /// Host path backing a guest path, honouring bind mounts.
    pub fn host_for_guest(&self, guest_abs: &str) -> std::path::PathBuf {
        if let Some(host) = self.overlay_candidate(guest_abs) {
            return host;
        }
        let kernel = self.kernel.borrow();
        if let Some((mount, rel)) = kernel.mounts.resolve(guest_abs) {
            if mount.fstype == "rootfs" {
                // The pre-pivot root lives under put_old
                // (/oldroot); its host tree is the original rootfs.
                if mount.target != "/" && mount.backing.is_none() {
                    return self.orig_root.join(rel.trim_start_matches('/'));
                }
                if let Some(backing) = &mount.backing {
                    let src = join_guest(backing, &rel);
                    if let Some(rest) = src.strip_prefix("/oldroot") {
                        return self.orig_root.join(rest.trim_start_matches('/'));
                    }
                    return self.root.join(src.trim_start_matches('/'));
                }
            }
        }
        self.root.join(guest_abs.trim_start_matches('/'))
    }


    // ---- overlayfs -------------------------------------------------
    /// (spec, rel) when guest_abs lands on an overlay mount.
    pub fn overlay_for(&self, guest_abs: &str) -> Option<(OverlaySpec, String)> {
        let kernel = self.kernel.borrow();
        let (mount, rel) = kernel.mounts.resolve(guest_abs)?;
        mount.overlay.clone().map(|spec| (spec, rel))
    }

    fn overlay_base_host(&self, guest_dir: &str, rel: &str) -> std::path::PathBuf {
        // Spec dirs are guest paths on the rootfs/bind tree; join
        // directly to avoid recursing into overlay resolution.
        let mut out = self.root.join(guest_dir.trim_start_matches('/'));
        if !rel.is_empty() {
            out.push(rel);
        }
        out
    }

    fn whiteout_path(&self, spec: &OverlaySpec, rel: &str) -> Option<std::path::PathBuf> {
        let upper = spec.upper.as_ref()?;
        let (parent, name) = match rel.rfind('/') {
            Some(i) => (&rel[..i], &rel[i + 1..]),
            None => ("", rel),
        };
        if name.is_empty() {
            return None;
        }
        Some(
            self.overlay_base_host(upper, parent)
                .join(format!(".wh.{name}")),
        )
    }

    pub fn overlay_whiteouted(&self, spec: &OverlaySpec, rel: &str) -> bool {
        // Any whiteouted ancestor hides the whole subtree.
        let mut cur = String::new();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            if let Some(wh) = self.whiteout_path(spec, &cur) {
                if wh.symlink_metadata().is_ok() {
                    return true;
                }
            }
        }
        false
    }

    /// Host path that backs a guest path on an overlay: upper if
    /// present, else first lower containing it, else the upper
    /// path (create target) or first lower. Whiteouted paths
    /// resolve to the (nonexistent) upper path so stat/open get
    /// ENOENT. None when not on an overlay.
    pub fn overlay_candidate(&self, guest_abs: &str) -> Option<std::path::PathBuf> {
        let (spec, rel) = self.overlay_for(guest_abs)?;
        if let Some(upper) = &spec.upper {
            let up = self.overlay_base_host(upper, &rel);
            if up.symlink_metadata().is_ok() {
                return Some(up);
            }
            if self.overlay_whiteouted(&spec, &rel) {
                return Some(up);
            }
        }
        for lower in &spec.lower {
            let cand = self.overlay_base_host(lower, &rel);
            if cand.symlink_metadata().is_ok() {
                return Some(cand);
            }
        }
        Some(match &spec.upper {
            Some(upper) => self.overlay_base_host(upper, &rel),
            None => self.overlay_base_host(&spec.lower[0], &rel),
        })
    }

    /// Ensure upper parent directories exist (copy-up of the
    /// directory chain, modes preserved where a lower dir exists).
    fn overlay_ensure_upper_parents(&self, spec: &OverlaySpec, rel: &str) -> Result<(), i64> {
        let Some(upper) = &spec.upper else {
            return Err(EROFS);
        };
        let parent = match rel.rfind('/') {
            Some(i) => &rel[..i],
            None => return Ok(()),
        };
        let mut cur = String::new();
        for part in parent.split('/').filter(|p| !p.is_empty()) {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            let up = self.overlay_base_host(upper, &cur);
            if up.is_dir() {
                continue;
            }
            std::fs::create_dir(&up).map_err(|e| -(e.raw_os_error().unwrap_or(2) as i64))?;
            // Copy mode from the lower dir being shadowed.
            for lower in &spec.lower {
                let lp = self.overlay_base_host(lower, &cur);
                if let Ok(md) = lp.metadata() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &up,
                        std::fs::Permissions::from_mode(md.permissions().mode()),
                    );
                    break;
                }
            }
        }
        Ok(())
    }

    /// Copy a lower entry up to upper (file content+mode, symlink
    /// target, or empty dir). Returns the upper host path.
    pub fn overlay_copy_up(&self, guest_abs: &str) -> Result<Option<std::path::PathBuf>, i64> {
        let Some((spec, rel)) = self.overlay_for(guest_abs) else {
            return Ok(None);
        };
        let Some(upper) = &spec.upper else {
            return Err(EROFS);
        };
        let up = self.overlay_base_host(upper, &rel);
        if up.symlink_metadata().is_ok() {
            return Ok(Some(up));
        }
        if self.overlay_whiteouted(&spec, &rel) {
            return Err(ENOENT);
        }
        let mut lower_host = None;
        for lower in &spec.lower {
            let cand = self.overlay_base_host(lower, &rel);
            if cand.symlink_metadata().is_ok() {
                lower_host = Some(cand);
                break;
            }
        }
        let Some(lower_host) = lower_host else {
            return Err(ENOENT);
        };
        self.overlay_ensure_upper_parents(&spec, &rel)?;
        let md = lower_host
            .symlink_metadata()
            .map_err(|_| ENOENT)?;
        if md.file_type().is_symlink() {
            let target = std::fs::read_link(&lower_host).map_err(|_| ENOENT)?;
            std::os::unix::fs::symlink(&target, &up)
                .map_err(|e| -(e.raw_os_error().unwrap_or(2) as i64))?;
        } else if md.is_dir() {
            std::fs::create_dir(&up)
                .map_err(|e| -(e.raw_os_error().unwrap_or(2) as i64))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &up,
                std::fs::Permissions::from_mode(md.permissions().mode()),
            );
        } else {
            std::fs::copy(&lower_host, &up)
                .map_err(|e| -(e.raw_os_error().unwrap_or(2) as i64))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &up,
                std::fs::Permissions::from_mode(md.permissions().mode()),
            );
        }
        Ok(Some(up))
    }

    /// Upper host path for creating a new entry: parents copied
    /// up, any whiteout for the name removed.
    pub fn overlay_create_path(&self, guest_abs: &str) -> Result<Option<std::path::PathBuf>, i64> {
        let Some((spec, rel)) = self.overlay_for(guest_abs) else {
            return Ok(None);
        };
        let Some(upper) = &spec.upper else {
            return Err(EROFS);
        };
        self.overlay_ensure_upper_parents(&spec, &rel)?;
        if let Some(wh) = self.whiteout_path(&spec, &rel) {
            let _ = std::fs::remove_file(wh);
        }
        Ok(Some(self.overlay_base_host(upper, &rel)))
    }

    /// Merged directory entries for an overlay dir, or None when
    /// not an overlay / not a directory in any layer.
    pub fn overlay_dir_entries(&self, guest_abs: &str) -> Option<Vec<VEntry>> {
        let (spec, rel) = self.overlay_for(guest_abs)?;
        let mut seen: std::collections::BTreeMap<String, u8> = Default::default();
        let mut any_dir = rel.is_empty();
        // Upper first (wins), then lowers unless opaque/whiteout.
        let mut layers: Vec<std::path::PathBuf> = Vec::new();
        if let Some(upper) = &spec.upper {
            layers.push(self.overlay_base_host(upper, &rel));
        }
        let opaque = spec.upper.as_ref().is_some_and(|upper| {
            self.overlay_base_host(upper, &rel)
                .join(".wh..wh..opq")
                .exists()
        });
        if !opaque && !self.overlay_whiteouted(&spec, &rel) {
            for lower in &spec.lower {
                layers.push(self.overlay_base_host(lower, &rel));
            }
        }
        for (li, layer) in layers.iter().enumerate() {
            let Ok(rd) = std::fs::read_dir(layer) else {
                continue;
            };
            any_dir = true;
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(".wh.") {
                    continue;
                }
                if li > 0 || spec.upper.is_none() {
                    // Lower entry hidden by a whiteout in upper?
                    let child_rel = if rel.is_empty() {
                        name.clone()
                    } else {
                        format!("{rel}/{name}")
                    };
                    if self.overlay_whiteouted(&spec, &child_rel) {
                        continue;
                    }
                }
                let ty = e
                    .file_type()
                    .map(|t| {
                        if t.is_dir() {
                            DT_DIR
                        } else if t.is_symlink() {
                            DT_LNK
                        } else {
                            DT_REG
                        }
                    })
                    .unwrap_or(DT_REG);
                seen.entry(name).or_insert(ty);
            }
        }
        if !any_dir {
            return None;
        }
        let mut entries = vec![
            VEntry { name: ".".into(), ino: ino_for(guest_abs), dtype: DT_DIR },
            VEntry { name: "..".into(), ino: ino_for("/"), dtype: DT_DIR },
        ];
        for (name, dtype) in seen {
            entries.push(VEntry {
                ino: ino_for(&join_guest(guest_abs, &name)),
                name,
                dtype,
            });
        }
        Some(entries)
    }

    /// unlink/rmdir on an overlay: remove upper entry, whiteout
    /// the lower one. None when not on an overlay.
    pub fn overlay_unlink(&mut self, guest_abs: &str, remove_dir: bool) -> Option<i64> {
        let (spec, rel) = self.overlay_for(guest_abs)?;
        if rel.is_empty() {
            return Some(EBUSY);
        }
        let Some(upper) = &spec.upper else {
            return Some(EROFS);
        };
        // Merged existence / type checks.
        let cand = self.overlay_candidate(guest_abs)?;
        let Ok(md) = cand.symlink_metadata() else {
            return Some(ENOENT);
        };
        if remove_dir && !md.is_dir() {
            return Some(ENOTDIR);
        }
        if !remove_dir && md.is_dir() {
            return Some(EISDIR);
        }
        if remove_dir {
            if let Some(entries) = self.overlay_dir_entries(guest_abs) {
                if entries.len() > 2 {
                    return Some(-39); // ENOTEMPTY
                }
            }
        }
        let up = self.overlay_base_host(upper, &rel);
        let in_upper = up.symlink_metadata().is_ok();
        let in_lower = spec.lower.iter().any(|lower| {
            self.overlay_base_host(lower, &rel)
                .symlink_metadata()
                .is_ok()
        });
        if in_upper {
            let r = if remove_dir {
                std::fs::remove_dir(&up)
            } else {
                std::fs::remove_file(&up)
            };
            if let Err(e) = r {
                return Some(-(e.raw_os_error().unwrap_or(2) as i64));
            }
        }
        if in_lower {
            if let Err(e) = self.overlay_ensure_upper_parents(&spec, &rel) {
                return Some(e);
            }
            if let Some(wh) = self.whiteout_path(&spec, &rel) {
                if let Err(e) = std::fs::File::create(&wh) {
                    return Some(-(e.raw_os_error().unwrap_or(2) as i64));
                }
            }
        }
        Some(0)
    }

    /// mkdir on an overlay. None when not on an overlay.
    pub fn overlay_mkdir(&mut self, guest_abs: &str) -> Option<i64> {
        let (_spec, rel) = self.overlay_for(guest_abs)?;
        if rel.is_empty() {
            return Some(-17); // EEXIST mountpoint
        }
        if self
            .overlay_candidate(guest_abs)
            .is_some_and(|c| c.symlink_metadata().is_ok())
        {
            return Some(-17);
        }
        match self.overlay_create_path(guest_abs) {
            Ok(Some(up)) => Some(match std::fs::create_dir(&up) {
                Ok(()) => 0,
                Err(e) => -(e.raw_os_error().unwrap_or(2) as i64),
            }),
            Ok(None) => None,
            Err(e) => Some(e),
        }
    }

    /// True when the path lands on a virtual mount (proc/sys/dev/
    /// tmpfs) rather than the host-backed rootfs.
    pub fn is_virtual_path(&self, dirfd: i32, guest_path: &str) -> bool {
        let abs = self.guest_abs(dirfd, guest_path);
        self.kernel
            .borrow()
            .mounts
            .resolve(&abs)
            .is_some_and(|(m, _)| m.is_virtual())
    }

    fn lookup_ctx(&self) -> (BTreeMap<i32, String>, Vec<u32>) {
        let mut targets = BTreeMap::new();
        for (&fd, entry) in &self.fds {
            targets.insert(fd, self.fd_target(fd, entry));
        }
        let pty_ids: Vec<u32> = self.ptys.keys().copied().collect();
        (targets, pty_ids)
    }

    fn fd_target(&self, fd: i32, entry: &Fd) -> String {
        match entry {
            Fd::Stdin | Fd::Stdout | Fd::Stderr => "/dev/tty".to_string(),
            Fd::Null => "/dev/null".to_string(),
            Fd::Zero => "/dev/zero".to_string(),
            Fd::Full => "/dev/full".to_string(),
            Fd::File(_) | Fd::Dir { .. } => match self.get_file_fd(fd) {
                Some(hfd) => std::fs::read_link(format!("/proc/self/fd/{hfd}"))
                    .map(|p| {
                        let s = p.to_string_lossy().into_owned();
                        let root_s = self.root.to_string_lossy().into_owned();
                        let orig_s = self.orig_root.to_string_lossy().into_owned();
                        match s.strip_prefix(&root_s) {
                            Some(rest) if rest.starts_with('/') => rest.to_string(),
                            Some(_) => "/".to_string(),
                            None => match s.strip_prefix(&orig_s) {
                                // Under the pre-pivot root: it is
                                // reachable as /oldroot/... now.
                                Some(rest) if rest.starts_with('/') => {
                                    format!("/oldroot{rest}")
                                }
                                _ => s,
                            },
                        }
                    })
                    .unwrap_or_else(|_| format!("anon_inode:[{fd}]")),
                None => match entry {
                    Fd::Dir { host, .. } => self.host_to_guest(host),
                    _ => format!("anon_inode:[{fd}]"),
                },
            },
            Fd::PipeRead(q) | Fd::PipeWrite(q) => format!("pipe:[{}]", q.borrow().id),
            Fd::Socket(_) => format!("socket:[{fd}]"),
            Fd::PtyMaster { .. } => "/dev/ptmx".to_string(),
            Fd::PtySlave { .. } => "/dev/pts/0".to_string(),
            Fd::Virtual { path, .. } | Fd::VirtualDir { path, .. } => path.clone(),
            Fd::Epoll(_) => "anon_inode:[eventpoll]".to_string(),
            Fd::EventFd(_) => "anon_inode:[eventfd]".to_string(),
            Fd::TimerFd(_) => "anon_inode:[timerfd]".to_string(),
            Fd::SignalFd { .. } => "anon_inode:[signalfd]".to_string(),
            Fd::Inotify(_) => "anon_inode:[inotify]".to_string(),
            Fd::StreamPair { .. } | Fd::UnixListener { .. } => format!("socket:[{fd}]"),
            Fd::Ns(obj) => format!("{}:[{}]", obj.kind().name(), obj.id()),
        }
    }

    /// Look up a guest path on a virtual mount. `None` means the
    /// path is host-backed and the caller should use the rootfs.
    pub fn virtual_lookup(&mut self, guest_abs: &str) -> Option<Result<VNode, i64>> {
        let is_virtual = self
            .kernel
            .borrow()
            .mounts
            .resolve(guest_abs)
            .is_some_and(|(m, _)| m.is_virtual());
        if !is_virtual {
            return None;
        }
        let (fd_targets, pty_ids) = self.lookup_ctx();
        let current = self.current.clone();
        let processes = self.processes.clone();
        let ctx = LookupCtx {
            current: &current,
            processes: &processes,
            fd_targets: &fd_targets,
            pty_ids: &pty_ids,
            hostname: self.hostname(),
            domainname: self.ns.uts.domainname.borrow().clone(),
        };
        let mut kernel = self.kernel.borrow_mut();
        Some(lookup(&mut kernel, &ctx, guest_abs))
    }

    /// Open a virtual node as a new fd. Handles symlink following
    /// (including /proc/self/fd/<n> dup semantics) by recursing into
    /// openat_in with a depth cap.
    pub fn open_virtual(&mut self, guest_abs: &str, flags: i32, depth: u32) -> Option<i64> {
        if depth > 8 {
            return Some(ELOOP);
        }
        let node = self.virtual_lookup(guest_abs)?;
        let node = match node {
            Ok(n) => n,
            Err(e) => {
                // tmpfs create: O_CREAT on a missing tmpfs path makes
                // the file (parent must exist as a tmpfs dir).
                if e == ENOENT && flags & 0o100 != 0 {
                    if let Some(fd) = self.tmpfs_create(guest_abs, flags) {
                        return Some(fd);
                    }
                }
                return Some(e);
            }
        };
        let acc = flags & 3;
        let read_only_mount = self
            .kernel
            .borrow()
            .mounts
            .resolve(guest_abs)
            .is_some_and(|(m, _)| m.read_only());
        match node {
            VNode::Symlink { target, .. } => {
                // /proc/self/fd/<n> and /dev/fd/<n> open the fd itself.
                let fd_part = target
                    .strip_prefix("/proc/self/fd/")
                    .or_else(|| guest_abs.strip_prefix("/proc/self/fd/"))
                    .or_else(|| guest_abs.strip_prefix("/dev/fd/"));
                if let Some(rest) = fd_part {
                    if let Ok(ofd) = rest.parse::<i32>() {
                        if self.has_fd(ofd) {
                            let nfd = self.next_free_fd();
                            let r = self.dup3(ofd, nfd);
                            if r >= 0 && flags & 0x80000 != 0 {
                                self.set_cloexec(r as i32, true);
                            }
                            return Some(r);
                        }
                        return Some(ENOENT);
                    }
                }
                let next = if target.starts_with('/') {
                    normalize_guest_path("/", &target)
                } else {
                    let parent = match guest_abs.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(i) => guest_abs[..i].to_string(),
                    };
                    normalize_guest_path(&parent, &target)
                };
                if self.is_virtual_path(-100, &next) {
                    self.open_virtual(&next, flags, depth + 1)
                } else {
                    Some(self.openat_in(-100, &next, flags))
                }
            }
            VNode::Dir { mut entries, .. } => {
                if acc != 0 {
                    return Some(EISDIR);
                }
                if flags & 0o100 != 0 && flags & 0o200 != 0 {
                    return Some(-17); // EEXIST with O_CREAT|O_EXCL
                }
                let fd = self.next_free_fd();
                // /proc/self/fd lists the directory fd itself too;
                // entries were generated before it existed.
                if guest_abs.ends_with("/fd")
                    && !entries.iter().any(|e| e.name == fd.to_string())
                {
                    entries.push(VEntry {
                        name: fd.to_string(),
                        ino: ino_for(&format!("{guest_abs}/{fd}")),
                        dtype: DT_LNK,
                    });
                }
                self.fds.insert(
                    fd,
                    Fd::VirtualDir {
                        path: guest_abs.to_string(),
                        entries,
                        cursor: Rc::new(RefCell::new(0)),
                    },
                );
                self.apply_open_flags(fd, flags);
                Some(fd as i64)
            }
            VNode::File {
                mode,
                ino,
                data,
                writable,
            } => {
                if flags & 0o200000 != 0 {
                    return Some(ENOTDIR); // O_DIRECTORY on a file
                }
                if acc != 0 || flags & 0o1000 != 0 {
                    if !writable || read_only_mount {
                        return Some(EROFS);
                    }
                }
                if flags & 0o1000 != 0 && acc != 0 {
                    data.borrow_mut().clear();
                }
                let fd = self.next_free_fd();
                self.fds.insert(
                    fd,
                    Fd::Virtual {
                        path: guest_abs.to_string(),
                        data,
                        pos: Rc::new(RefCell::new(0)),
                        mode,
                        ino,
                        writable: writable && !read_only_mount,
                    },
                );
                self.apply_open_flags(fd, flags);
                Some(fd as i64)
            }
            VNode::CharDev { .. } => {
                // Materialised by the device branch in openat_in;
                // reaching here means an unmodelled device node.
                Some(ENODEV)
            }
        }
    }

    fn apply_open_flags(&mut self, fd: i32, flags: i32) {
        if flags & 0x80000 != 0 {
            self.cloexec.insert(fd);
        }
        if flags & 0x800 != 0 {
            self.nonblock.insert(fd);
        }
    }

    fn tmpfs_create(&mut self, guest_abs: &str, flags: i32) -> Option<i64> {
        let (mount_id, rel) = {
            let kernel = self.kernel.borrow();
            let (m, rel) = kernel.mounts.resolve(guest_abs)?;
            if m.fstype != "tmpfs" || m.read_only() {
                return None;
            }
            (m.id, rel)
        };
        if rel.is_empty() || rel.contains("//") {
            return None;
        }
        let parent = match rel.rfind('/') {
            Some(i) => rel[..i].to_string(),
            None => String::new(),
        };
        let data = {
            let mut kernel = self.kernel.borrow_mut();
            let store = kernel.tmpfs_store(mount_id);
            let mut store = store.borrow_mut();
            if !parent.is_empty() && !store.dirs.contains(&parent) {
                return Some(ENOENT);
            }
            if store.dirs.contains(&rel) {
                return Some(EISDIR);
            }
            let data = Rc::new(RefCell::new(Vec::new()));
            store.files.insert(rel.clone(), Rc::clone(&data));
            data
        };
        let fd = self.next_free_fd();
        self.fds.insert(
            fd,
            Fd::Virtual {
                path: guest_abs.to_string(),
                data,
                pos: Rc::new(RefCell::new(0)),
                mode: 0o100644,
                ino: ino_for(guest_abs),
                writable: true,
            },
        );
        self.apply_open_flags(fd, flags);
        Some(fd as i64)
    }

    /// mkdir on tmpfs; EROFS on other virtual mounts, None if host.
    pub fn virtual_symlink(&mut self, guest_abs: &str, target: &str) -> Option<i64> {
        let (mount_id, rel, fstype, ro) = {
            let kernel = self.kernel.borrow();
            let (m, rel) = kernel.mounts.resolve(guest_abs)?;
            if !m.is_virtual() {
                return None;
            }
            (m.id, rel, m.fstype.clone(), m.read_only())
        };
        if fstype != "tmpfs" && fstype != "mqueue" || ro {
            return Some(EROFS);
        }
        if rel.is_empty() {
            return Some(-17);
        }
        let mut kernel = self.kernel.borrow_mut();
        let store = kernel.tmpfs_store(mount_id);
        let mut store = store.borrow_mut();
        if store.dirs.contains(&rel)
            || store.files.contains_key(&rel)
            || store.links.contains_key(&rel)
        {
            return Some(-17);
        }
        store.links.insert(rel, target.to_string());
        Some(0)
    }

    pub fn virtual_mkdir(&mut self, guest_abs: &str) -> Option<i64> {
        let (mount_id, rel, fstype, ro) = {
            let kernel = self.kernel.borrow();
            let (m, rel) = kernel.mounts.resolve(guest_abs)?;
            if !m.is_virtual() {
                return None;
            }
            (m.id, rel, m.fstype.clone(), m.read_only())
        };
        if rel.is_empty() {
            return Some(-17); // the mountpoint itself exists
        }
        if fstype != "tmpfs" || ro {
            return Some(EROFS);
        }
        let parent = match rel.rfind('/') {
            Some(i) => rel[..i].to_string(),
            None => String::new(),
        };
        let mut kernel = self.kernel.borrow_mut();
        let store = kernel.tmpfs_store(mount_id);
        let mut store = store.borrow_mut();
        if store.dirs.contains(&rel) || store.files.contains_key(&rel) {
            return Some(-17);
        }
        if !parent.is_empty() && !store.dirs.contains(&parent) {
            return Some(ENOENT);
        }
        store.dirs.insert(rel);
        Some(0)
    }

    /// unlink/rmdir on tmpfs; EROFS on other virtual mounts.
    pub fn virtual_unlink(&mut self, guest_abs: &str, remove_dir: bool) -> Option<i64> {
        let (mount_id, rel, fstype, ro) = {
            let kernel = self.kernel.borrow();
            let (m, rel) = kernel.mounts.resolve(guest_abs)?;
            if !m.is_virtual() {
                return None;
            }
            (m.id, rel, m.fstype.clone(), m.read_only())
        };
        if fstype != "tmpfs" || ro {
            return Some(EROFS);
        }
        let mut kernel = self.kernel.borrow_mut();
        let store = kernel.tmpfs_store(mount_id);
        let mut store = store.borrow_mut();
        if remove_dir {
            let prefix = format!("{rel}/");
            let nonempty = store.dirs.iter().any(|d| d.starts_with(&prefix))
                || store.files.keys().any(|f| f.starts_with(&prefix));
            if nonempty {
                return Some(-39); // ENOTEMPTY
            }
            if store.dirs.remove(&rel) {
                Some(0)
            } else {
                Some(ENOENT)
            }
        } else if store.files.remove(&rel).is_some() {
            Some(0)
        } else if store.dirs.contains(&rel) {
            Some(EISDIR)
        } else {
            Some(ENOENT)
        }
    }

    /// The process a /proc/<pid>/... path names, in the reader's
    /// pid namespace ("self" included).
    fn proc_target(&self, path: &str) -> Option<ProcInfo> {
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        if comps.len() < 3 || comps[0] != "proc" {
            return None;
        }
        if comps[1] == "self" {
            return Some(self.current.clone());
        }
        let pid: i32 = comps[1].parse().ok()?;
        if pid == self.current.ns_pid {
            return Some(self.current.clone());
        }
        self.processes
            .iter()
            .find(|p| p.pid_in(self.current.ns_ids.pid) == Some(pid))
            .cloned()
    }

    /// Write to a virtual file fd. Hostname/domainname update the
    /// uts namespace; uid_map/gid_map/setgroups write through to
    /// the target process's user namespace with Linux permission
    /// rules; tmpfs files write through the shared buffer.
    pub fn virtual_write(&mut self, path: &str, data: &Rc<RefCell<Vec<u8>>>, pos: &Rc<RefCell<usize>>, bytes: &[u8]) -> i64 {
        let text = String::from_utf8_lossy(bytes).into_owned();
        if path == "/proc/sys/kernel/hostname" || path == "/sys/kernel/hostname" {
            let name = text.trim().to_string();
            let r = self.set_hostname(&name);
            if r == 0 {
                *data.borrow_mut() = format!("{name}\n").into_bytes();
                bytes.len() as i64
            } else {
                r
            }
        } else if path == "/proc/sys/kernel/domainname" {
            let r = self.set_domainname(text.trim());
            if r == 0 { bytes.len() as i64 } else { r }
        } else if path.ends_with("/uid_map") || path.ends_with("/gid_map")
            || path.ends_with("/setgroups")
        {
            let Some(target) = self.proc_target(path) else {
                return ENOENT;
            };
            let user_ns = Rc::clone(&target.user_ns);
            let r = if path.ends_with("/setgroups") {
                user_ns.write_setgroups(&text)
            } else {
                let is_uid = path.ends_with("/uid_map");
                // Privileged in the parent namespace: writer is in
                // the parent (or an ancestor) with CAP_SETUID/
                // CAP_SETGID effective, or kuid 0 there. The
                // creator writing its own map from inside counts
                // through its parent-namespace identity.
                let parent = user_ns.parent.clone();
                let (privileged, own_in_parent) = match &parent {
                    None => (false, None),
                    Some(parent) => {
                        let writer_in_parent = Rc::ptr_eq(&self.current.user_ns, parent)
                            || self.current.user_ns.is_initial();
                        let cap = if is_uid {
                            crate::namespace::CAP_SETUID
                        } else {
                            crate::namespace::CAP_SETGID
                        };
                        let privileged = (writer_in_parent
                            && self.current.cap_eff & (1u64 << cap) != 0)
                            || self.current.euid == 0;
                        let own = if is_uid {
                            let v = parent.uid_out(self.current.uid);
                            (v != crate::namespace::OVERFLOW_ID).then_some(v)
                        } else {
                            let v = parent.gid_out(self.current.gid);
                            (v != crate::namespace::OVERFLOW_ID).then_some(v)
                        };
                        (privileged, own)
                    }
                };
                user_ns.write_map(is_uid, &text, privileged, own_in_parent)
            };
            if r == 0 {
                *data.borrow_mut() = if path.ends_with("/uid_map") {
                    user_ns.render_uid_map().into_bytes()
                } else if path.ends_with("/gid_map") {
                    user_ns.render_gid_map().into_bytes()
                } else if user_ns.setgroups_allow() {
                    b"allow\n".to_vec()
                } else {
                    b"deny\n".to_vec()
                };
                bytes.len() as i64
            } else {
                r
            }
        } else if path.ends_with("/pids.max")
            || path.ends_with("/memory.max")
            || path.ends_with("/cpu.max")
            || path.ends_with("/cgroup.subtree_control")
        {
            let Some(ns) = &self.current.ns_state else {
                return EINVAL;
            };
            let text = text.trim().to_string();
            let mut limits = ns.cgroup.limits.borrow_mut();
            let parse_max = |t: &str| -> Option<Option<u64>> {
                if t == "max" {
                    Some(None)
                } else {
                    t.parse::<u64>().ok().map(Some)
                }
            };
            let r = if path.ends_with("/pids.max") {
                match parse_max(&text) {
                    Some(v) => {
                        limits.pids_max = v;
                        0
                    }
                    None => EINVAL,
                }
            } else if path.ends_with("/memory.max") {
                match parse_max(&text) {
                    Some(v) => {
                        limits.memory_max = v;
                        0
                    }
                    None => EINVAL,
                }
            } else if path.ends_with("/cpu.max") {
                // "$MAX $PERIOD" or "max $PERIOD"
                let parts: Vec<&str> = text.split_whitespace().collect();
                let ok = parts.len() == 2
                    && (parts[0] == "max" || parts[0].parse::<u64>().is_ok())
                    && parts[1].parse::<u64>().is_ok();
                if ok {
                    limits.cpu_max = text.clone();
                    0
                } else {
                    EINVAL
                }
            } else {
                // subtree_control: +cpu +memory +pids / -cpu ...
                let mut cur: Vec<String> = limits
                    .subtree_control
                    .split_whitespace()
                    .map(|s| s.to_string())
                    .collect();
                let mut ok = true;
                for tok in text.split_whitespace() {
                    if let Some(name) = tok.strip_prefix('+') {
                        if !matches!(name, "cpu" | "memory" | "pids") {
                            ok = false;
                        } else if !cur.iter().any(|c| c == name) {
                            cur.push(name.to_string());
                        }
                    } else if let Some(name) = tok.strip_prefix('-') {
                        cur.retain(|c| c != name);
                    } else {
                        ok = false;
                    }
                }
                if ok {
                    limits.subtree_control = cur.join(" ");
                    0
                } else {
                    EINVAL
                }
            };
            if r == 0 {
                bytes.len() as i64
            } else {
                r
            }
        } else if path.ends_with("cgroup.procs") {
            // Single root cgroup: writing an existing pid is a
            // no-op move; anything else is ESRCH/EINVAL.
            match text.trim().parse::<i32>() {
                Ok(pid) if pid == 0 || self.proc_target(&format!("/proc/{pid}/status")).is_some() => {
                    bytes.len() as i64
                }
                Ok(_) => -3, // ESRCH
                Err(_) => EINVAL,
            }
        } else {
            let mut buf = data.borrow_mut();
            let start = *pos.borrow();
            if start > buf.len() {
                buf.resize(start, 0);
            }
            let end = start + bytes.len();
            if end > buf.len() {
                buf.resize(end, 0);
            }
            buf[start..end].copy_from_slice(bytes);
            *pos.borrow_mut() = end;
            bytes.len() as i64
        }
    }

    pub fn readlink_guest(&mut self, path: &str) -> Result<String, i64> {
        self.readlink_at(-100, path)
    }

    pub fn readlink_at(&mut self, dirfd: i32, path: &str) -> Result<String, i64> {
        let abs = self.guest_abs(dirfd, path);
        if let Some(target) = self.resolve_fd_path(&abs) {
            return Ok(target);
        }
        if let Some(node) = self.virtual_lookup(&abs) {
            return match node? {
                VNode::Symlink { target, .. } => Ok(target),
                _ => Err(EINVAL),
            };
        }
        // Host-backed: return the symlink target as stored (guest
        // absolute or relative), EINVAL for non-symlinks.
        let host = self.host_for_guest(&abs);
        match std::fs::read_link(&host) {
            Ok(t) => Ok(t.to_string_lossy().into_owned()),
            Err(e) => Err(match e.kind() {
                std::io::ErrorKind::NotFound => ENOENT,
                _ => EINVAL,
            }),
        }
    }

    pub fn stat_guest(&mut self, path: &str) -> Result<(u32, i64, u64, u64), i64> {
        let s = self.stat_at(-100, path, true)?;
        Ok((s.mode, s.size, s.dev, s.ino))
    }

    /// stat with optional symlink following (AT_SYMLINK_NOFOLLOW).
    /// statx/newfstatat with AT_EMPTY_PATH and an empty pathname
    /// stats the fd itself. rustc mmaps each rlib at the size
    /// statx(fd, "", AT_EMPTY_PATH) reports; resolving the empty
    /// path against the cwd instead gave a directory's 4096, so
    /// every archive parsed as truncated ("Archive member size
    /// is too large", std metadata not found).
    pub fn stat_fd(&self, fd: i32) -> Result<VStat, i64> {
        match self.fstat(fd) {
            Some(s) => Ok(VStat {
                mode: s.mode,
                size: s.size,
                dev: s.dev,
                ino: s.ino,
                uid: s.uid,
                gid: s.gid,
                nlink: s.nlink,
                rdev: s.rdev,
                atime: s.atime,
                mtime: s.mtime,
                ctime: s.ctime,
            }),
            None => Err(-9), // EBADF
        }
    }

    fn vstat_from_meta(&self, m: &std::fs::Metadata) -> VStat {
        use std::os::unix::fs::MetadataExt;
        // Directory modes are normalised to 755: host extraction
        // umask (750 here) must not leak into the guest, whose
        // rootfs dirs are 755. File modes stay real (shadow/keys
        // checks need them).
        let mode = if m.is_dir() { 0o040755 } else { m.mode() };
        VStat {
            mode,
            size: m.len() as i64,
            dev: m.dev(),
            ino: m.ino(),
            // Host ownership is kuid numbering; a reader in a
            // user namespace sees it mapped (unmapped owners
            // show as nobody).
            uid: self.current.user_ns.uid_out(m.uid()),
            gid: self.current.user_ns.gid_out(m.gid()),
            nlink: m.nlink() as u32,
            rdev: m.rdev(),
            atime: m.atime(),
            mtime: m.mtime(),
            ctime: m.ctime(),
        }
    }

    pub fn stat_at(&mut self, dirfd: i32, path: &str, follow: bool) -> Result<VStat, i64> {
        let mut abs = self.guest_abs(dirfd, path);
        // Traversal fast path: single-component name under an
        // open directory fd (find/fts stat each entry this way).
        // A symlink is only fast when not following it; following
        // must resolve the target guest-side, so that case falls
        // through to resolve_follow below.
        if let Some(host) = self.dirfd_single_host(dirfd, path, &abs, !follow, false) {
            let meta = if follow {
                std::fs::metadata(&host)
            } else {
                std::fs::symlink_metadata(&host)
            };
            return match meta {
                Ok(m) => Ok(self.vstat_from_meta(&m)),
                Err(_) => Err(ENOENT),
            };
        }
        for _ in 0..8 {
            if let Some(node) = self.virtual_lookup(&abs) {
                let node = node?;
                match node {
                    VNode::Symlink { target, ino } => {
                        if !follow {
                            return Ok(VStat {
                                mode: 0o120777,
                                size: target.len() as i64,
                                dev: 4,
                                ino,
                                uid: 0,
                                gid: 0,
                                nlink: 1,
                                rdev: 0,
                                atime: self.kernel.borrow().boot_unix as i64,
                                mtime: self.kernel.borrow().boot_unix as i64,
                                ctime: self.kernel.borrow().boot_unix as i64,
                            });
                        }
                        abs = if target.starts_with('/') {
                            normalize_guest_path("/", &target)
                        } else {
                            let parent = match abs.rfind('/') {
                                Some(0) | None => "/".to_string(),
                                Some(i) => abs[..i].to_string(),
                            };
                            normalize_guest_path(&parent, &target)
                        };
                        continue;
                    }
                    VNode::Dir { mode, ino, .. } => {
                        return Ok(VStat {
                            mode,
                            size: 0,
                            dev: 4,
                            ino,
                            uid: 0,
                            gid: 0,
                            nlink: 2,
                            rdev: 0,
                            atime: self.kernel.borrow().boot_unix as i64,
                            mtime: self.kernel.borrow().boot_unix as i64,
                            ctime: self.kernel.borrow().boot_unix as i64,
                        });
                    }
                    VNode::File { mode, ino, data, .. } => {
                        // proc/sys files report size 0 in Linux even
                        // though reads generate content; tmpfs files
                        // report their real size.
                        let on_tmpfs = self
                            .kernel
                            .borrow()
                            .mounts
                            .resolve(&abs)
                            .is_some_and(|(m, _)| m.fstype == "tmpfs");
                        return Ok(VStat {
                            mode,
                            size: if on_tmpfs {
                                data.borrow().len() as i64
                            } else {
                                0
                            },
                            dev: 4,
                            ino,
                            uid: self.current.user_ns.uid_out(self.current.uid),
                            gid: self.current.user_ns.gid_out(self.current.gid),
                            nlink: 1,
                            rdev: 0,
                            atime: self.kernel.borrow().boot_unix as i64,
                            mtime: self.kernel.borrow().boot_unix as i64,
                            ctime: self.kernel.borrow().boot_unix as i64,
                        });
                    }
                    VNode::CharDev { mode, ino, rdev } => {
                        return Ok(VStat {
                            mode,
                            size: 0,
                            dev: 5,
                            ino,
                            uid: 0,
                            gid: 0,
                            nlink: 1,
                            rdev,
                            atime: self.kernel.borrow().boot_unix as i64,
                            mtime: self.kernel.borrow().boot_unix as i64,
                            ctime: self.kernel.borrow().boot_unix as i64,
                        });
                    }
                }
            }
            // Host-backed. Following must resolve symlinks the
            // guest way first: host metadata() on a link with an
            // absolute target stats that target on the HOST root.
            // apt stages .debs as absolute symlinks in
            // /tmp/apt-dpkg-install-* and dpkg stats them; the
            // host has no /var/cache/apt/archives/<deb>, so every
            // guest apt install died "cannot stat pathname".
            let host = if follow {
                self.resolve_follow(-100, &abs)
            } else {
                self.host_for_guest(&abs)
            };
            let meta = if follow {
                std::fs::metadata(&host)
            } else {
                std::fs::symlink_metadata(&host)
            };
            return match meta {
                Ok(m) => Ok(self.vstat_from_meta(&m)),
                Err(_) => Err(ENOENT),
            };
        }
        Err(ELOOP)
    }

    /// Resolve a /proc/self/fd/<n> path to the fd's guest path
    /// (bwrap mounts by fd to avoid path races).
    pub fn resolve_fd_path(&self, path: &str) -> Option<String> {
        let rest = path
            .strip_prefix("/proc/self/fd/")
            .or_else(|| path.strip_prefix("/dev/fd/"))?;
        let fd: i32 = rest.parse().ok()?;
        let entry = self.fds.get(&fd)?;
        Some(self.fd_target(fd, entry))
    }

    pub fn mount_guest(
        &mut self,
        source: &str,
        target: &str,
        fstype: &str,
        flags: u64,
        data: &str,
    ) -> i64 {
        // bwrap mounts with paths relative to its cwd, and by
        // fd (/proc/self/fd/<n>) for the mountpoint.
        let target_abs = self
            .resolve_fd_path(target)
            .unwrap_or_else(|| self.guest_abs(-100, target));
        let source_owned;
        let source = if flags & MS_BIND != 0 {
            source_owned = self
                .resolve_fd_path(source)
                .unwrap_or_else(|| self.guest_abs(-100, source));
            &source_owned
        } else {
            source
        };
        // The mountpoint must exist (host dir or virtual dir), except
        // for remount/propagation changes on an existing mount.
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[mount-entry] src={source:?} tgt={target_abs:?}");
        }
        let is_remount = flags & (MS_REMOUNT | MS_PRIVATE | MS_SHARED | MS_SLAVE | MS_UNBINDABLE) != 0;
        if !is_remount {
            // Mountpoint must exist. Directory mounts need a
            // directory; a bind mount may also land file-on-file
            // (bwrap binds single files like /etc/resolv.conf).
            match self.stat_at(-100, &target_abs, true) {
                Ok(s) if s.mode & 0o170000 == 0o040000 => {}
                Ok(_) if flags & MS_BIND != 0 => {}
                Ok(_) => return ENOTDIR,
                Err(e) => return e,
            }
            if flags & MS_BIND != 0 {
                if self.stat_at(-100, source, true).is_err() {
                    return ENOENT;
                }
            }
        }
        if std::env::var_os("AIXODIA_TRACE").is_some() {
            eprintln!("[mount-resolved] src={source:?} tgt={target_abs:?} fs={fstype:?} flags={flags:#x}");
        }
        // Overlay option paths may be relative to the caller's cwd.
        let data_owned;
        let data = if fstype == "overlay" {
            let mut parts = Vec::new();
            for opt in data.split(',').filter(|o| !o.is_empty()) {
                if let Some(v) = opt.strip_prefix("lowerdir=") {
                    let dirs: Vec<String> = v
                        .split(':')
                        .map(|d| self.guest_abs(-100, d))
                        .collect();
                    parts.push(format!("lowerdir={}", dirs.join(":")));
                } else if let Some(v) = opt.strip_prefix("upperdir=") {
                    parts.push(format!("upperdir={}", self.guest_abs(-100, v)));
                } else if let Some(v) = opt.strip_prefix("workdir=") {
                    parts.push(format!("workdir={}", self.guest_abs(-100, v)));
                } else {
                    parts.push(opt.to_string());
                }
            }
            // lower/upper/work must exist as directories.
            for part in &parts {
                for key in ["lowerdir=", "upperdir=", "workdir="] {
                    if let Some(v) = part.strip_prefix(key) {
                        for d in v.split(':') {
                            match self.stat_at(-100, d, true) {
                                Ok(st) if st.mode & 0o170000 == 0o040000 => {}
                                Ok(_) => return ENOTDIR,
                                Err(e) => return e,
                            }
                        }
                    }
                }
            }
            data_owned = parts.join(",");
            &data_owned
        } else {
            data
        };
        let mut kernel = self.kernel.borrow_mut();
        match kernel.mounts.mount(source, &target_abs, fstype, flags, data) {
            Ok(()) => {
                // A bind over / (bwrap --bind / /) moves the host
                // root with it.
                if target_abs == "/" && flags & MS_BIND != 0 {
                    if source == "/" {
                        self.root = self.orig_root.clone();
                    } else if let Some(rest) = source.strip_prefix("/oldroot") {
                        self.root =
                            self.orig_root.join(rest.trim_start_matches('/'));
                    }
                }
                // Fresh tmpfs mount gets an empty store.
                let ids: Vec<u64> = kernel
                    .mounts
                    .mounts()
                    .iter()
                    .filter(|m| m.fstype == "tmpfs" || m.fstype == "mqueue")
                    .map(|m| m.id)
                    .collect();
                for id in ids {
                    kernel.tmpfs_store(id);
                }
                0
            }
            Err(e) => e,
        }
    }

    pub fn umount_guest(&mut self, target: &str, flags: u64) -> i64 {
        let mut target_abs = self.guest_abs(-100, target);
        if target_abs == "/" && flags & 2 != 0 {
            // bwrap umount2(".", MNT_DETACH) after pivot_root(".",
            // "."): detach the old root stacked under the new one.
            let has_old = self
                .kernel
                .borrow()
                .mounts
                .mounts()
                .iter()
                .any(|m| m.target == "/oldroot");
            if has_old {
                target_abs = "/oldroot".to_string();
            } else {
                // Old root already detached in our mount table.
                return 0;
            }
        }
        let mut kernel = self.kernel.borrow_mut();
        match kernel.mounts.umount(&target_abs, flags) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }

    /// unshare(flags): replace the named namespace objects with
    /// fresh ones. Returns the flags actually unshared so the
    /// syscall layer can apply credential effects (a new user
    /// namespace grants full capabilities inside it), or a
    /// negative errno. Permission (CAP_SYS_ADMIN in the current
    /// user namespace, or in the new one when CLONE_NEWUSER is in
    /// the same call) is checked by the caller, which owns caps.
    pub fn unshare(&mut self, flags: u64) -> i64 {
        use crate::namespace::{
            CgroupNs, IpcNs, NetNs, PidNs, UserNs, NS_FLAGS,
        };
        if flags & !NS_FLAGS != 0 {
            return EINVAL;
        }
        // CLONE_NEWUSER cannot be combined with CLONE_THREAD/
        // CLONE_FS; those bits are not in NS_FLAGS and already
        // rejected above.
        if flags & CLONE_NEWUSER != 0 {
            let owner = self.current.uid;
            self.ns.user = UserNs::new_child(&self.ns.user, owner);
        }
        if flags & CLONE_NEWNS != 0 {
            let cloned = self.kernel.borrow().unshare_clone();
            self.kernel = Rc::new(RefCell::new(cloned));
        }
        if flags & CLONE_NEWUTS != 0 {
            self.ns.uts = self.ns.uts.new_child();
        }
        if flags & CLONE_NEWIPC != 0 {
            self.ns.ipc = IpcNs::new_isolated();
        }
        if flags & CLONE_NEWNET != 0 {
            self.ns.net = NetNs::new_isolated();
        }
        if flags & CLONE_NEWCGROUP != 0 {
            self.ns.cgroup = CgroupNs::new_isolated();
        }
        if flags & CLONE_NEWPID != 0 {
            // The caller stays in its pid namespace; children are
            // born into the new one (pid 1 first).
            self.ns.pid_children = PidNs::new_child(&self.ns.pid);
        }
        if flags & CLONE_NEWTIME != 0 {
            self.ns.time_children = self.ns.time.new_child();
        }
        0
    }

    /// setns(fd, nstype): adopt the namespace behind an ns fd.
    /// Pid/time namespaces affect children only, as on Linux.
    /// Returns the kind adopted (for credential effects) or errno.
    pub fn setns(&mut self, fd: i32, nstype: u64) -> Result<NsKind, i64> {
        use crate::vfs::NsObject;
        let obj = match self.fds.get(&fd) {
            Some(Fd::Ns(obj)) => obj.clone(),
            Some(_) => return Err(EINVAL),
            None => return Err(EBADF),
        };
        if nstype != 0 && nstype != obj.kind().clone_flag() {
            return Err(EINVAL);
        }
        let kind = obj.kind();
        match obj {
            NsObject::Mnt(kernel) => self.kernel = kernel,
            NsObject::Uts(uts) => self.ns.uts = uts,
            NsObject::Ipc(ipc) => self.ns.ipc = ipc,
            NsObject::User(user) => self.ns.user = user,
            NsObject::Pid(pid) => self.ns.pid_children = pid,
            NsObject::Net(net) => self.ns.net = net,
            NsObject::Cgroup(cgroup) => self.ns.cgroup = cgroup,
            NsObject::Time(time) => self.ns.time_children = time,
        }
        Ok(kind)
    }

    /// Open /proc/<pid>/ns/<kind> as an ns fd. The target process
    /// is named in the reader's pid namespace. Returns None when
    /// the path is not an ns path.
    pub fn open_ns(&mut self, guest_abs: &str, flags: i32) -> Option<i64> {
        use crate::vfs::NsObject;
        let comps: Vec<&str> = guest_abs.split('/').filter(|c| !c.is_empty()).collect();
        let (pid_part, kind_part) = match comps.as_slice() {
            ["proc", "thread-self", "ns", kind] => ("self", *kind),
            ["proc", pid, "ns", kind] => (*pid, *kind),
            _ => return None,
        };
        let kind = NsKind::from_name(kind_part)?;
        let target = if pid_part == "self" {
            self.current.clone()
        } else {
            let pid: i32 = pid_part.parse().ok()?;
            match self
                .processes
                .iter()
                .find(|p| p.pid_in(self.current.ns_ids.pid) == Some(pid))
                .cloned()
            {
                Some(p) => p,
                None => return Some(ENOENT),
            }
        };
        // Permission: CAP_SYS_ADMIN in the target's user
        // namespace. Approximated as: we hold the capability and
        // our user namespace is the target's or an ancestor of
        // it (kuid root in the initial namespace qualifies).
        let has_cap = self.current.cap_eff
            & (1u64 << crate::namespace::CAP_SYS_ADMIN)
            != 0;
        let mut ancestor = Some(Rc::clone(&target.user_ns));
        let mut in_scope = false;
        while let Some(ns) = ancestor {
            if Rc::ptr_eq(&ns, &self.ns.user) {
                in_scope = true;
                break;
            }
            ancestor = ns.parent.clone();
        }
        if !has_cap || !in_scope {
            return Some(EPERM);
        }
        let target_ns = target.ns_state.clone();
        let obj = match kind {
            NsKind::Mnt => match &target.kernel {
                Some(k) => NsObject::Mnt(Rc::clone(k)),
                None if target.ns_ids.mnt == self.kernel.borrow().mnt_ns => {
                    NsObject::Mnt(Rc::clone(&self.kernel))
                }
                None => return Some(EPERM),
            },
            NsKind::User => NsObject::User(Rc::clone(&target.user_ns)),
            NsKind::Uts => match &target_ns {
                Some(ns) => NsObject::Uts(Rc::clone(&ns.uts)),
                None => NsObject::Uts(Rc::clone(&self.ns.uts)),
            },
            NsKind::Ipc => match &target_ns {
                Some(ns) => NsObject::Ipc(Rc::clone(&ns.ipc)),
                None => NsObject::Ipc(Rc::clone(&self.ns.ipc)),
            },
            NsKind::Pid => match &target_ns {
                Some(ns) => NsObject::Pid(Rc::clone(&ns.pid)),
                None => NsObject::Pid(Rc::clone(&self.ns.pid)),
            },
            NsKind::Net => match &target_ns {
                Some(ns) => NsObject::Net(Rc::clone(&ns.net)),
                None => NsObject::Net(Rc::clone(&self.ns.net)),
            },
            NsKind::Cgroup => match &target_ns {
                Some(ns) => NsObject::Cgroup(Rc::clone(&ns.cgroup)),
                None => NsObject::Cgroup(Rc::clone(&self.ns.cgroup)),
            },
            NsKind::Time => match &target_ns {
                Some(ns) => NsObject::Time(Rc::clone(&ns.time)),
                None => NsObject::Time(Rc::clone(&self.ns.time)),
            },
        };
        let fd = self.next_free_fd();
        self.fds.insert(fd, Fd::Ns(obj));
        if flags & 0x80000 != 0 {
            self.cloexec.insert(fd);
        }
        Some(fd as i64)
    }

    /// chroot(2): re-root at a host-backed directory. The mount
    /// table is re-rooted with it (mounts under the new root keep
    /// working), unlike a reset, which would lose a proc/tmpfs
    /// mounted inside before the chroot.
    pub fn chroot_guest(&mut self, path: &str) -> i64 {
        let abs = self.guest_abs(-100, path);
        if self.is_virtual_path(-100, &abs) {
            return EINVAL;
        }
        let host = self.host_for_guest(&abs);
        if !host.is_dir() {
            return ENOENT;
        }
        self.root = host.clone();
        self.cwd = host;
        self.cwd_guest = Some("/".to_string());
        self.kernel.borrow_mut().mounts.reroot_chroot(&abs);
        0
    }

    /// pivot_root(new_root, put_old): swap the root mount for the
    /// mount at new_root, moving the old tree under put_old.
    pub fn pivot_root_guest(&mut self, new_root: &str, put_old: &str) -> i64 {
        let new_abs = self.guest_abs(-100, new_root);
        let put_abs = self.guest_abs(-100, put_old);
        if new_abs == put_abs {
            // bwrap's pivot_root(".", ".") after chdir into the
            // new root: already there, old root is under ./oldroot.
            return 0;
        }
        // bwrap pivots into a tmpfs newroot: virtual roots are
        // fine, the mount table carries the real content.
        match self.stat_at(-100, &new_abs, true) {
            Ok(s) if s.mode & 0o170000 == 0o040000 => {}
            Ok(_) => return ENOTDIR,
            Err(e) => return e,
        }
        match self.stat_at(-100, &put_abs, true) {
            Ok(s) if s.mode & 0o170000 == 0o040000 => {}
            Ok(_) => return ENOTDIR,
            Err(e) => return e,
        }
        let host = self.host_for_guest(&new_abs);
        if let Err(e) = self.kernel.borrow_mut().mounts.pivot(&new_abs, &put_abs) {
            return e;
        }
        self.root = host.clone();
        self.cwd = host;
        self.cwd_guest = Some("/".to_string());
        0
    }

    /// statfs magic + geometry for a guest path or fd.
    pub fn statfs_guest(&self, guest_abs: &str) -> (u64, u64, u64, u64) {
        // (f_type, f_bsize, f_blocks, f_bfree)
        let kernel = self.kernel.borrow();
        let fstype = kernel
            .mounts
            .resolve(guest_abs)
            .map(|(m, _)| m.fstype.clone())
            .unwrap_or_else(|| "rootfs".to_string());
        let magic = match fstype.as_str() {
            "proc" => 0x9fa0,
            "sysfs" => 0x6265_6572,
            "tmpfs" => 0x0102_1994,
            "devtmpfs" => 0x0102_1994,
            "devpts" => 0x1cd1,
            "cgroup2" => 0x6367_7270,
            "mqueue" => 0x1980_0202,
            _ => 0xef53, // ext4-like root backing
        };
        (magic, 4096, MEM_TOTAL_KB / 4, MEM_FREE_KB / 4)
    }
}
