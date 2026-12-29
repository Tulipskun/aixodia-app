//! Linux namespace state: user/pid/net/ipc/cgroup/uts/time objects
//! plus the per-process bundle that references them.
//!
//! Model, following documented Linux behaviour:
//! - A namespace is a shared object (`Rc`); fork/clone inherit the
//!   references, unshare/clone-with-flags replace them with fresh
//!   objects, setns adopts the object behind an ns fd. Two
//!   processes are in the same namespace iff they hold the same
//!   object, which is exactly what /proc/<pid>/ns/* identity means.
//! - Credentials are stored as kuid/kgid (ids in the initial user
//!   namespace). What getuid() reports is the kuid mapped through
//!   the process's user namespace; unmapped ids report the overflow
//!   id 65534, as on Linux.
//! - A pid namespace allocates pids for its members; a process in a
//!   nested pid namespace also holds a pid in every ancestor
//!   namespace (its pid chain), which is how the parent outside
//!   sees and waits for it while it sees itself as pid 1.
//! - A non-initial net namespace has only loopback, initially down,
//!   with its own TCP/UDP endpoint registries: binding 127.0.0.1:80
//!   inside it neither collides with nor reaches a listener in the
//!   parent namespace. The initial net namespace keeps using host
//!   sockets (that is the guest's real network).
//!
//! Honesty rules: unsupported operations answer the errno Linux
//! would (EINVAL/EPERM/ENETUNREACH/...), never fake success.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::vfs::PipeQueue;

// clone/unshare namespace flags (linux/sched.h).
pub const CLONE_NEWNS: u64 = 0x0002_0000;
pub const CLONE_NEWUTS: u64 = 0x0400_0000;
pub const CLONE_NEWIPC: u64 = 0x0800_0000;
pub const CLONE_NEWUSER: u64 = 0x1000_0000;
pub const CLONE_NEWPID: u64 = 0x2000_0000;
pub const CLONE_NEWNET: u64 = 0x4000_0000;
pub const CLONE_NEWCGROUP: u64 = 0x0200_0000;
pub const CLONE_NEWTIME: u64 = 0x0000_0080;
pub const CLONE_THREAD: u64 = 0x0001_0000;
pub const CLONE_FS: u64 = 0x0000_0200;
pub const CLONE_VM: u64 = 0x0000_0100;

pub const NS_FLAGS: u64 = CLONE_NEWNS
    | CLONE_NEWUTS
    | CLONE_NEWIPC
    | CLONE_NEWUSER
    | CLONE_NEWPID
    | CLONE_NEWNET
    | CLONE_NEWCGROUP
    | CLONE_NEWTIME;

pub const OVERFLOW_ID: u32 = 65534;
/// Full capability mask: CAP_CHOWN(0) .. CAP_CHECKPOINT_RESTORE(40).
pub const CAP_FULL: u64 = 0x0000_01ff_ffff_ffff;
pub const CAP_SETGID: u32 = 6;
pub const CAP_SETUID: u32 = 7;
pub const CAP_SYS_ADMIN: u32 = 21;
pub const CAP_SYS_CHROOT: u32 = 18;
pub const CAP_KILL: u32 = 5;
pub const CAP_NET_ADMIN: u32 = 12;
pub const CAP_DAC_OVERRIDE: u32 = 1;

pub const EPERM: i64 = -1;
pub const EINVAL: i64 = -22;

static NEXT_NS_ID: AtomicU64 = AtomicU64::new(4026532000);

pub fn next_ns_id() -> u64 {
    NEXT_NS_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsKind {
    Mnt,
    Uts,
    Ipc,
    User,
    Pid,
    Net,
    Cgroup,
    Time,
}

impl NsKind {
    pub fn name(self) -> &'static str {
        match self {
            NsKind::Mnt => "mnt",
            NsKind::Uts => "uts",
            NsKind::Ipc => "ipc",
            NsKind::User => "user",
            NsKind::Pid => "pid",
            NsKind::Net => "net",
            NsKind::Cgroup => "cgroup",
            NsKind::Time => "time",
        }
    }
    pub fn from_name(s: &str) -> Option<NsKind> {
        Some(match s {
            "mnt" => NsKind::Mnt,
            "uts" => NsKind::Uts,
            "ipc" => NsKind::Ipc,
            "user" => NsKind::User,
            "pid" => NsKind::Pid,
            "net" => NsKind::Net,
            "cgroup" => NsKind::Cgroup,
            "time" => NsKind::Time,
            // pid_for_children / time_for_children are the same
            // objects viewed from the parent side.
            "pid_for_children" => NsKind::Pid,
            "time_for_children" => NsKind::Time,
            _ => return None,
        })
    }
    pub fn clone_flag(self) -> u64 {
        match self {
            NsKind::Mnt => CLONE_NEWNS,
            NsKind::Uts => CLONE_NEWUTS,
            NsKind::Ipc => CLONE_NEWIPC,
            NsKind::User => CLONE_NEWUSER,
            NsKind::Pid => CLONE_NEWPID,
            NsKind::Net => CLONE_NEWNET,
            NsKind::Cgroup => CLONE_NEWCGROUP,
            NsKind::Time => CLONE_NEWTIME,
        }
    }
}

// ---------------------------------------------------------------------
// User namespace
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct IdExtent {
    pub inside: u32,
    /// First id in the *parent* user namespace's numbering.
    pub outside: u32,
    pub count: u32,
}

pub struct UserNs {
    pub id: u64,
    pub parent: Option<Rc<UserNs>>,
    uid_map: std::cell::RefCell<Vec<IdExtent>>,
    gid_map: std::cell::RefCell<Vec<IdExtent>>,
    uid_map_written: Cell<bool>,
    gid_map_written: Cell<bool>,
    /// /proc/<pid>/setgroups: true = "allow" (default), false =
    /// "deny", which an unprivileged writer must set before it may
    /// write gid_map.
    setgroups_allow: Cell<bool>,
    /// kuid of the creator, for map-write permission checks.
    pub owner_kuid: u32,
}

impl std::fmt::Debug for UserNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UserNs({})", self.id)
    }
}

impl UserNs {
    pub fn initial() -> Rc<UserNs> {
        Rc::new(UserNs {
            id: 4026531837,
            parent: None,
            uid_map: std::cell::RefCell::new(vec![IdExtent {
                inside: 0,
                outside: 0,
                count: u32::MAX,
            }]),
            gid_map: std::cell::RefCell::new(vec![IdExtent {
                inside: 0,
                outside: 0,
                count: u32::MAX,
            }]),
            uid_map_written: Cell::new(true),
            gid_map_written: Cell::new(true),
            setgroups_allow: Cell::new(true),
            owner_kuid: 0,
        })
    }

    pub fn new_child(parent: &Rc<UserNs>, owner_kuid: u32) -> Rc<UserNs> {
        Rc::new(UserNs {
            id: next_ns_id(),
            parent: Some(Rc::clone(parent)),
            uid_map: std::cell::RefCell::new(Vec::new()),
            gid_map: std::cell::RefCell::new(Vec::new()),
            uid_map_written: Cell::new(false),
            gid_map_written: Cell::new(false),
            setgroups_allow: Cell::new(true),
            owner_kuid,
        })
    }

    pub fn is_initial(&self) -> bool {
        self.parent.is_none()
    }

    fn map_out(extents: &[IdExtent], parent_id: u32) -> Option<u32> {
        extents.iter().find_map(|e| {
            let off = parent_id.checked_sub(e.outside)?;
            (off < e.count).then_some(e.inside + off)
        })
    }

    fn map_in(extents: &[IdExtent], inside: u32) -> Option<u32> {
        extents.iter().find_map(|e| {
            let off = inside.checked_sub(e.inside)?;
            (off < e.count).then_some(e.outside + off)
        })
    }

    /// kuid -> id as seen inside this namespace (overflow if the
    /// kuid has no mapping).
    pub fn uid_out(&self, kuid: u32) -> u32 {
        match &self.parent {
            None => kuid,
            Some(parent) => {
                let parent_id = parent.uid_out(kuid);
                if parent_id == OVERFLOW_ID && kuid != OVERFLOW_ID {
                    return OVERFLOW_ID;
                }
                Self::map_out(&self.uid_map.borrow(), parent_id).unwrap_or(OVERFLOW_ID)
            }
        }
    }

    pub fn gid_out(&self, kgid: u32) -> u32 {
        match &self.parent {
            None => kgid,
            Some(parent) => {
                let parent_id = parent.gid_out(kgid);
                if parent_id == OVERFLOW_ID && kgid != OVERFLOW_ID {
                    return OVERFLOW_ID;
                }
                Self::map_out(&self.gid_map.borrow(), parent_id).unwrap_or(OVERFLOW_ID)
            }
        }
    }

    /// id inside this namespace -> kuid, None if unmapped (setuid
    /// to such an id is EINVAL on Linux).
    pub fn uid_in(&self, inside: u32) -> Option<u32> {
        match &self.parent {
            None => Some(inside),
            Some(parent) => {
                let parent_id = Self::map_in(&self.uid_map.borrow(), inside)?;
                parent.uid_in(parent_id)
            }
        }
    }

    pub fn gid_in(&self, inside: u32) -> Option<u32> {
        match &self.parent {
            None => Some(inside),
            Some(parent) => {
                let parent_id = Self::map_in(&self.gid_map.borrow(), inside)?;
                parent.gid_in(parent_id)
            }
        }
    }

    pub fn render_uid_map(&self) -> String {
        render_map(&self.uid_map.borrow())
    }
    pub fn render_gid_map(&self) -> String {
        render_map(&self.gid_map.borrow())
    }
    pub fn setgroups_allow(&self) -> bool {
        self.setgroups_allow.get()
    }

    /// Write /proc/<pid>/setgroups. "deny" is required before an
    /// unprivileged gid_map write and cannot be undone once the
    /// gid_map is written.
    pub fn write_setgroups(&self, text: &str) -> i64 {
        if self.is_initial() {
            return EPERM;
        }
        match text.trim() {
            "deny" => {
                if self.gid_map_written.get() {
                    EPERM
                } else {
                    self.setgroups_allow.set(false);
                    0
                }
            }
            "allow" => {
                if self.gid_map_written.get() && !self.setgroups_allow.get() {
                    EPERM
                } else {
                    self.setgroups_allow.set(true);
                    0
                }
            }
            _ => EINVAL,
        }
    }

    /// Write uid_map/gid_map. `privileged_in_parent` means the
    /// writer holds CAP_SETUID/CAP_SETGID in the parent namespace
    /// (or is kuid 0 there); an unprivileged writer may map exactly
    /// one id: its own, expressed in parent numbering.
    pub fn write_map(
        &self,
        is_uid: bool,
        text: &str,
        privileged_in_parent: bool,
        writer_id_in_parent: Option<u32>,
    ) -> i64 {
        if self.is_initial() {
            return EPERM;
        }
        let (map, written) = if is_uid {
            (&self.uid_map, &self.uid_map_written)
        } else {
            (&self.gid_map, &self.gid_map_written)
        };
        if written.get() {
            return EPERM; // maps are write-once
        }
        let extents = match parse_map(text) {
            Some(e) if !e.is_empty() => e,
            _ => return EINVAL,
        };
        if !privileged_in_parent {
            let own = match writer_id_in_parent {
                Some(id) => id,
                None => return EPERM,
            };
            if extents.len() != 1 || extents[0].count != 1 || extents[0].outside != own {
                return EPERM;
            }
            if !is_uid && self.setgroups_allow.get() {
                // gid_map by an unprivileged writer requires
                // setgroups=deny first (the bwrap dance).
                return EPERM;
            }
        }
        *map.borrow_mut() = extents;
        written.set(true);
        0
    }
}

fn render_map(extents: &[IdExtent]) -> String {
    let mut out = String::new();
    for e in extents {
        out.push_str(&format!("{:>10} {:>10} {:>10}\n", e.inside, e.outside, e.count));
    }
    out
}

fn parse_map(text: &str) -> Option<Vec<IdExtent>> {
    let mut extents = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        if parts.len() != 3 {
            return None;
        }
        let inside: u32 = parts[0].parse().ok()?;
        let outside: u32 = parts[1].parse().ok()?;
        let count: u32 = parts[2].parse().ok()?;
        if count == 0
            || inside.checked_add(count).is_none()
            || outside.checked_add(count).is_none()
        {
            return None;
        }
        extents.push(IdExtent {
            inside,
            outside,
            count,
        });
    }
    if extents.len() > 340 {
        return None;
    }
    // No overlapping ranges on either side.
    for (i, a) in extents.iter().enumerate() {
        for b in &extents[i + 1..] {
            let overlap = |x0: u32, x1: u32, y0: u32, y1: u32| {
                (x0 as u64) < y0 as u64 + y1 as u64 && (y0 as u64) < x0 as u64 + x1 as u64
            };
            if overlap(a.inside, a.count, b.inside, b.count)
                || overlap(a.outside, a.count, b.outside, b.count)
            {
                return None;
            }
        }
    }
    Some(extents)
}

// ---------------------------------------------------------------------
// Pid namespace
// ---------------------------------------------------------------------

pub struct PidNs {
    pub id: u64,
    pub parent: Option<Rc<PidNs>>,
    next: Cell<i32>,
}

impl std::fmt::Debug for PidNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PidNs({})", self.id)
    }
}

impl PidNs {
    pub fn initial() -> Rc<PidNs> {
        // Pid 1 is the guest init the runtime starts with.
        Rc::new(PidNs {
            id: 4026531836,
            parent: None,
            next: Cell::new(2),
        })
    }
    pub fn new_child(parent: &Rc<PidNs>) -> Rc<PidNs> {
        Rc::new(PidNs {
            id: next_ns_id(),
            parent: Some(Rc::clone(parent)),
            next: Cell::new(1),
        })
    }
    pub fn is_initial(&self) -> bool {
        self.parent.is_none()
    }
    pub fn alloc(&self) -> i32 {
        let pid = self.next.get();
        self.next.set(if pid >= 4_194_304 { 2 } else { pid + 1 });
        pid
    }
    /// Ancestor chain from the initial namespace down to self.
    pub fn ancestry(self: &Rc<PidNs>) -> Vec<Rc<PidNs>> {
        let mut chain = vec![Rc::clone(self)];
        let mut cur = Rc::clone(self);
        while let Some(parent) = &cur.parent {
            chain.push(Rc::clone(parent));
            cur = Rc::clone(parent);
        }
        chain.reverse();
        chain
    }
}

// ---------------------------------------------------------------------
// Net namespace
// ---------------------------------------------------------------------

/// Pending accepted connections: (server rx, server tx) queue pairs,
/// the same shape AF_UNIX listeners queue.
pub type PendingPairs = Rc<
    std::cell::RefCell<
        VecDeque<(PipeQueue, PipeQueue, Option<SocketAddr>, Option<SocketAddr>)>,
    >,
>;

pub struct TcpEndpoint {
    pub addr: SocketAddr,
    pub listening: Cell<bool>,
    pub pending: PendingPairs,
}

pub struct UdpEndpoint {
    pub addr: SocketAddr,
    pub queue: Rc<std::cell::RefCell<VecDeque<(Vec<u8>, SocketAddr)>>>,
}

pub struct NetNs {
    pub id: u64,
    pub initial: bool,
    pub lo_up: Cell<bool>,
    pub eth_up: Cell<bool>,
    /// Addresses added with RTM_NEWADDR: (ifindex, addr bytes, prefixlen).
    pub addrs: std::cell::RefCell<Vec<(u32, Vec<u8>, u8)>>,
    next_port: Cell<u16>,
    tcp: std::cell::RefCell<BTreeMap<String, Rc<TcpEndpoint>>>,
    udp: std::cell::RefCell<BTreeMap<String, Rc<UdpEndpoint>>>,
}

impl std::fmt::Debug for NetNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NetNs({})", self.id)
    }
}

fn addr_key(addr: &SocketAddr) -> String {
    format!("{}:{}", addr.ip(), addr.port())
}

fn is_wildcard(addr: &SocketAddr) -> bool {
    addr.ip().is_unspecified()
}

impl NetNs {
    pub fn initial() -> Rc<NetNs> {
        Rc::new(NetNs {
            id: 4026531992,
            initial: true,
            lo_up: Cell::new(true),
            eth_up: Cell::new(true),
            addrs: Default::default(),
            next_port: Cell::new(32768),
            tcp: Default::default(),
            udp: Default::default(),
        })
    }
    pub fn new_isolated() -> Rc<NetNs> {
        Rc::new(NetNs {
            id: next_ns_id(),
            initial: false,
            lo_up: Cell::new(false),
            eth_up: Cell::new(false),
            addrs: Default::default(),
            next_port: Cell::new(32768),
            tcp: Default::default(),
            udp: Default::default(),
        })
    }

    pub fn alloc_port(&self) -> u16 {
        let p = self.next_port.get();
        self.next_port.set(if p >= 60999 { 32768 } else { p + 1 });
        p
    }

    /// Register a TCP bind in this namespace. EADDRINUSE if the
    /// address (or a wildcard covering it) is already bound here;
    /// listeners in other namespaces are invisible, which is the
    /// isolation a net namespace exists for.
    pub fn tcp_bind(&self, addr: SocketAddr) -> Result<Rc<TcpEndpoint>, i64> {
        let mut tcp = self.tcp.borrow_mut();
        for ep in tcp.values() {
            if ep.addr.port() == addr.port()
                && (ep.addr.ip() == addr.ip() || is_wildcard(&ep.addr) || is_wildcard(&addr))
                && ep.addr.is_ipv4() == addr.is_ipv4()
            {
                return Err(-98); // EADDRINUSE
            }
        }
        let ep = Rc::new(TcpEndpoint {
            addr,
            listening: Cell::new(false),
            pending: Rc::new(std::cell::RefCell::new(VecDeque::new())),
        });
        tcp.insert(addr_key(&addr), Rc::clone(&ep));
        Ok(ep)
    }

    pub fn tcp_unbind(&self, ep: &Rc<TcpEndpoint>) {
        let mut tcp = self.tcp.borrow_mut();
        let key = addr_key(&ep.addr);
        if tcp.get(&key).is_some_and(|e| Rc::ptr_eq(e, ep)) {
            tcp.remove(&key);
        }
    }

    /// The listening endpoint a loopback connect to `addr` reaches
    /// in this namespace, if any.
    pub fn tcp_lookup(&self, addr: &SocketAddr) -> Option<Rc<TcpEndpoint>> {
        let tcp = self.tcp.borrow();
        if let Some(ep) = tcp.get(&addr_key(addr)) {
            return Some(Rc::clone(ep));
        }
        tcp.values()
            .find(|ep| {
                ep.addr.port() == addr.port()
                    && is_wildcard(&ep.addr)
                    && ep.addr.is_ipv4() == addr.is_ipv4()
            })
            .cloned()
    }

    pub fn udp_bind(&self, addr: SocketAddr) -> Result<Rc<UdpEndpoint>, i64> {
        let mut udp = self.udp.borrow_mut();
        for ep in udp.values() {
            if ep.addr.port() == addr.port()
                && (ep.addr.ip() == addr.ip() || is_wildcard(&ep.addr) || is_wildcard(&addr))
                && ep.addr.is_ipv4() == addr.is_ipv4()
            {
                return Err(-98);
            }
        }
        let ep = Rc::new(UdpEndpoint {
            addr,
            queue: Rc::new(std::cell::RefCell::new(VecDeque::new())),
        });
        udp.insert(addr_key(&addr), Rc::clone(&ep));
        Ok(ep)
    }

    pub fn udp_unbind(&self, ep: &Rc<UdpEndpoint>) {
        let mut udp = self.udp.borrow_mut();
        let key = addr_key(&ep.addr);
        if udp.get(&key).is_some_and(|e| Rc::ptr_eq(e, ep)) {
            udp.remove(&key);
        }
    }

    pub fn udp_lookup(&self, addr: &SocketAddr) -> Option<Rc<UdpEndpoint>> {
        let udp = self.udp.borrow();
        if let Some(ep) = udp.get(&addr_key(addr)) {
            return Some(Rc::clone(ep));
        }
        udp.values()
            .find(|ep| {
                ep.addr.port() == addr.port()
                    && is_wildcard(&ep.addr)
                    && ep.addr.is_ipv4() == addr.is_ipv4()
            })
            .cloned()
    }
}

// ---------------------------------------------------------------------
// The remaining namespaces are identity objects (plus hostname for
// uts and clock offsets for time).
// ---------------------------------------------------------------------

pub struct UtsNs {
    pub id: u64,
    pub hostname: std::cell::RefCell<String>,
    pub domainname: std::cell::RefCell<String>,
}
impl std::fmt::Debug for UtsNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UtsNs({})", self.id)
    }
}
impl UtsNs {
    pub fn initial(hostname: &str) -> Rc<UtsNs> {
        Rc::new(UtsNs {
            id: 4026531838,
            hostname: std::cell::RefCell::new(hostname.to_string()),
            domainname: std::cell::RefCell::new("(none)".to_string()),
        })
    }
    pub fn new_child(&self) -> Rc<UtsNs> {
        Rc::new(UtsNs {
            id: next_ns_id(),
            hostname: std::cell::RefCell::new(self.hostname.borrow().clone()),
            domainname: std::cell::RefCell::new(self.domainname.borrow().clone()),
        })
    }
}

/// SysV IPC objects living in one IPC namespace. Shm segments
/// are host temp files so MAP_SHARED write-back (memory.rs) is
/// the sharing mechanism; sem/msg state is in-memory here.
pub struct ShmSeg {
    pub key: i32,
    pub size: usize,
    pub path: std::path::PathBuf,
    pub mode: u32,
    pub nattch: usize,
    pub marked_rm: bool,
    pub cpid: i32,
    pub lpid: i32,
}
pub struct SemSet {
    pub key: i32,
    pub values: Vec<i32>,
    pub mode: u32,
}
pub struct MsgQueue {
    pub key: i32,
    pub mode: u32,
    pub messages: std::collections::VecDeque<(i64, Vec<u8>)>,
}
#[derive(Default)]
pub struct IpcState {
    pub shm: std::collections::BTreeMap<i32, ShmSeg>,
    pub sem: std::collections::BTreeMap<i32, SemSet>,
    pub msg: std::collections::BTreeMap<i32, MsgQueue>,
    pub next_id: i32,
}
impl IpcState {
    pub fn alloc_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }
}

pub struct IpcNs {
    pub id: u64,
    pub state: std::cell::RefCell<IpcState>,
}
impl std::fmt::Debug for IpcNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IpcNs({})", self.id)
    }
}
impl IpcNs {
    pub fn initial() -> Rc<IpcNs> {
        Rc::new(IpcNs { id: 4026531839, state: Default::default() })
    }
    pub fn new_isolated() -> Rc<IpcNs> {
        Rc::new(IpcNs { id: next_ns_id(), state: Default::default() })
    }
}

/// Root-cgroup limits for this cgroup namespace. pids.max is
/// enforced at clone; memory.max is enforced approximately at
/// mmap/brk against mapped guest bytes; cpu.max is recorded
/// (no CPU-time enforcement in a cooperative scheduler).
#[derive(Clone, Default)]
pub struct CgroupLimits {
    pub pids_max: Option<u64>,
    pub memory_max: Option<u64>,
    pub cpu_max: String,
    pub subtree_control: String,
}
pub struct CgroupNs {
    pub id: u64,
    pub limits: std::cell::RefCell<CgroupLimits>,
}
impl std::fmt::Debug for CgroupNs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CgroupNs({})", self.id)
    }
}
impl CgroupNs {
    pub fn initial() -> Rc<CgroupNs> {
        Rc::new(CgroupNs { id: 4026531835, limits: Default::default() })
    }
    pub fn new_isolated() -> Rc<CgroupNs> {
        Rc::new(CgroupNs { id: next_ns_id(), limits: Default::default() })
    }
}

#[derive(Debug)]
pub struct TimeNs {
    pub id: u64,
    /// Offset added to CLOCK_MONOTONIC / CLOCK_BOOTTIME reads.
    pub monotonic_offset_ns: Cell<i64>,
    pub boottime_offset_ns: Cell<i64>,
}
impl TimeNs {
    pub fn initial() -> Rc<TimeNs> {
        Rc::new(TimeNs {
            id: 4026531834,
            monotonic_offset_ns: Cell::new(0),
            boottime_offset_ns: Cell::new(0),
        })
    }
    pub fn new_child(&self) -> Rc<TimeNs> {
        Rc::new(TimeNs {
            id: next_ns_id(),
            monotonic_offset_ns: Cell::new(self.monotonic_offset_ns.get()),
            boottime_offset_ns: Cell::new(self.boottime_offset_ns.get()),
        })
    }
}

/// Namespace ids as /proc/<pid>/ns/* reports them.
#[derive(Debug, Clone, Copy)]
pub struct NsIds {
    pub mnt: u64,
    pub uts: u64,
    pub ipc: u64,
    pub user: u64,
    pub pid: u64,
    pub net: u64,
    pub cgroup: u64,
    pub time: u64,
}

impl NsIds {
    pub fn get(&self, kind: NsKind) -> u64 {
        match kind {
            NsKind::Mnt => self.mnt,
            NsKind::Uts => self.uts,
            NsKind::Ipc => self.ipc,
            NsKind::User => self.user,
            NsKind::Pid => self.pid,
            NsKind::Net => self.net,
            NsKind::Cgroup => self.cgroup,
            NsKind::Time => self.time,
        }
    }
}

/// The per-process namespace bundle. The mount namespace object
/// itself is the KernelFs in Vfs (mount table + tmpfs stores); this
/// bundle carries everything else. `pid_children`/`time_children`
/// are what unshare(CLONE_NEWPID|CLONE_NEWTIME) and setns replace:
/// the caller stays in its own pid/time namespace, its children
/// are born into the new one.
#[derive(Clone)]
pub struct NsState {
    pub user: Rc<UserNs>,
    pub pid: Rc<PidNs>,
    pub pid_children: Rc<PidNs>,
    pub net: Rc<NetNs>,
    pub ipc: Rc<IpcNs>,
    pub cgroup: Rc<CgroupNs>,
    pub uts: Rc<UtsNs>,
    pub time: Rc<TimeNs>,
    pub time_children: Rc<TimeNs>,
}

impl NsState {
    pub fn initial(hostname: &str) -> NsState {
        let pid = PidNs::initial();
        let time = TimeNs::initial();
        NsState {
            user: UserNs::initial(),
            pid_children: Rc::clone(&pid),
            pid,
            net: NetNs::initial(),
            ipc: IpcNs::initial(),
            cgroup: CgroupNs::initial(),
            uts: UtsNs::initial(hostname),
            time_children: Rc::clone(&time),
            time,
        }
    }

    pub fn ids(&self, mnt: u64) -> NsIds {
        NsIds {
            mnt,
            uts: self.uts.id,
            ipc: self.ipc.id,
            user: self.user.id,
            pid: self.pid.id,
            net: self.net.id,
            cgroup: self.cgroup.id,
            time: self.time.id,
        }
    }
}
