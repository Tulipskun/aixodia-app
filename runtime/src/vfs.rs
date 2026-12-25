use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirEntryExt, FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use crate::tty::TtyState;

pub const ENOENT: i64 = -2;
pub const EBADF: i64 = -9;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;

pub struct Pipe {
    pub buf: VecDeque<u8>,
    pub writers: usize,
}

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    File(File),
    /// A pipe end: both ends share one queue (Rc so fork keeps sharing).
    PipeRead(Rc<RefCell<Pipe>>),
    PipeWrite(Rc<RefCell<Pipe>>),
    /// A directory opened for reading: getdents64 walks it from `cursor`,
    /// the index of the next entry in the virtual list (".", "..", then
    /// the host entries by name) — the cookie d_off hands back is that
    /// index, so the walk needs no stored position beyond it.
    Dir {
        host: PathBuf,
        cursor: usize,
    },
}

pub struct Vfs {
    root: PathBuf,
    cwd: PathBuf,
    fds: BTreeMap<i32, Fd>,
    next_fd: i32,
    pub tty: TtyState,
    pub pending_signals: VecDeque<i32>,
    pub stdout_buf: Vec<u8>,
    pub stderr_buf: Vec<u8>,
}

impl Vfs {
    pub fn new(root: PathBuf) -> Self {
        let mut fds = BTreeMap::new();
        fds.insert(0, Fd::Stdin);
        fds.insert(1, Fd::Stdout);
        fds.insert(2, Fd::Stderr);
        let cwd = if root.join("root").is_dir() {
            root.join("root")
        } else {
            root.clone()
        };
        Self {
            root,
            cwd,
            fds,
            next_fd: 3,
            tty: TtyState::new(),
            pending_signals: VecDeque::new(),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
        }
    }

    /// Feed host input through the tty line discipline; echo lands in
    /// `stdout_buf` and generated signals queue in `pending_signals`.
    /// Returns the first generated signal, if any.
    pub fn write_stdin(&mut self, data: &[u8]) -> Option<i32> {
        let mut echo = Vec::new();
        let mut signals = VecDeque::new();
        self.tty.feed_input(data, &mut echo, &mut signals);
        self.stdout_buf.extend_from_slice(&echo);
        let first = signals.front().copied();
        self.pending_signals.extend(signals);
        first
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Snapshot for clone/fork: duplicated fd table, independent tty input
    /// queues (both sides then diverge, as after a real fork).
    pub fn fork_child(&self) -> Vfs {
        let mut fds = BTreeMap::new();
        for (&fd, entry) in &self.fds {
            let cloned = match entry {
                Fd::File(f) => match f.try_clone() {
                    Ok(f2) => Fd::File(f2),
                    Err(_) => continue,
                },
                Fd::Dir { host, cursor } => Fd::Dir {
                    host: host.clone(),
                    cursor: *cursor,
                },
                Fd::Stdin => Fd::Stdin,
                Fd::Stdout => Fd::Stdout,
                Fd::Stderr => Fd::Stderr,
                Fd::PipeRead(q) => Fd::PipeRead(Rc::clone(q)),
                Fd::PipeWrite(q) => {
                    q.borrow_mut().writers += 1;
                    Fd::PipeWrite(Rc::clone(q))
                }
            };
            fds.insert(fd, cloned);
        }
        Vfs {
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            fds,
            next_fd: self.next_fd,
            tty: self.tty.clone(),
            pending_signals: VecDeque::new(),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
        }
    }

    pub fn resolve(&self, guest_path: &str) -> PathBuf {
        let mut out = self.root.clone();
        for comp in Path::new(guest_path).components() {
            match comp {
                Component::Normal(p) => out.push(p),
                Component::ParentDir => {
                    if out != self.root {
                        out.pop();
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Resolve a path the way *at syscalls do: absolute paths from the
    /// rootfs, relative paths under the directory fd (or the root, which
    /// stands in for the fake cwd on AT_FDCWD).
    pub fn resolve_at(&self, dirfd: i32, guest_path: &str) -> PathBuf {
        if guest_path.starts_with('/') {
            return self.resolve(guest_path);
        }
        let mut out = match dirfd {
            -100 => self.cwd.clone(),
            fd => match self.fds.get(&fd) {
                Some(Fd::Dir { host, .. }) => host.clone(),
                _ => self.cwd.clone(),
            },
        };
        for comp in Path::new(guest_path).components() {
            match comp {
                Component::Normal(p) => out.push(p),
                Component::ParentDir => {
                    if out != self.root {
                        out.pop();
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn openat(&mut self, guest_path: &str, flags: i32) -> i64 {
        self.openat_in(-100, guest_path, flags)
    }

    pub fn openat_in(&mut self, dirfd: i32, guest_path: &str, flags: i32) -> i64 {
        let host = self.resolve_at(dirfd, guest_path);
        let acc = flags & 3;
        let create = (flags & 0o100) != 0;
        let trunc = (flags & 0o1000) != 0;
        let append = (flags & 0o2000) != 0;
        let mut opts = OpenOptions::new();
        opts.read(acc == 0 || acc == 2);
        opts.write(acc == 1 || acc == 2);
        opts.create(create);
        opts.truncate(trunc);
        opts.append(append);
        match opts.open(&host) {
            Ok(f) => {
                let fd = self.next_fd;
                self.next_fd += 1;
                let entry = if f.metadata().is_ok_and(|m| m.is_dir()) {
                    Fd::Dir { host, cursor: 0 }
                } else {
                    Fd::File(f)
                };
                self.fds.insert(fd, entry);
                fd as i64
            }
            Err(_) => ENOENT,
        }
    }

    pub fn close(&mut self, fd: i32) -> i64 {
        match self.fds.remove(&fd) {
            Some(Fd::PipeWrite(q)) => {
                let mut q = q.borrow_mut();
                q.writers = q.writers.saturating_sub(1);
                0
            }
            Some(_) => 0,
            None => EBADF,
        }
    }

    pub fn read(&mut self, fd: i32, len: usize) -> Result<Vec<u8>, i64> {
        match self.fds.get_mut(&fd).ok_or(EBADF)? {
            Fd::Stdin => Ok(self.tty.read(len)),
            Fd::PipeRead(q) => {
                let mut q = q.borrow_mut();
                let n = q.buf.len().min(len);
                Ok(q.buf.drain(..n).collect())
            }
            Fd::PipeWrite(_) => Err(EBADF),
            Fd::File(f) => {
                let mut buf = vec![0u8; len];
                let n = f.read(&mut buf).map_err(|_| EINVAL)?;
                buf.truncate(n);
                Ok(buf)
            }
            Fd::Dir { .. } => Err(EISDIR),
            _ => Err(EBADF),
        }
    }

    /// Positional read for file-backed mmap; short at EOF, EBADF for non-files.
    pub fn read_at(&mut self, fd: i32, offset: u64, len: usize) -> Result<Vec<u8>, i64> {
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => {
                let mut buf = vec![0u8; len];
                let mut done = 0usize;
                while done < len {
                    match f.read_at(&mut buf[done..], offset + done as u64) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(_) => return Err(EINVAL),
                    }
                }
                buf.truncate(done);
                Ok(buf)
            }
            _ => Err(EBADF),
        }
    }

    pub fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        match self.fds.get_mut(&fd) {
            Some(Fd::Stdout) => {
                self.stdout_buf.extend_from_slice(data);
                data.len() as i64
            }
            Some(Fd::Stderr) => {
                self.stderr_buf.extend_from_slice(data);
                data.len() as i64
            }
            Some(Fd::PipeWrite(q)) => {
                q.borrow_mut().buf.extend(data);
                data.len() as i64
            }
            Some(Fd::PipeRead(_)) => EBADF,
            Some(Fd::File(f)) => f.write(data).map(|n| n as i64).unwrap_or(EINVAL),
            _ => EBADF,
        }
    }

    pub fn lseek(&mut self, fd: i32, off: i64, whence: i32) -> i64 {
        // A directory's file position is the getdents64 cookie, so
        // SEEK_SET/SEEK_CUR rewind or advance the walk (rewinddir is a
        // SEEK_SET to 0).
        if let Some(Fd::Dir { cursor, .. }) = self.fds.get_mut(&fd) {
            let next = match whence {
                0 => off,
                1 => *cursor as i64 + off,
                _ => return EINVAL,
            };
            if next < 0 {
                return EINVAL;
            }
            *cursor = next as usize;
            return next;
        }
        let Some(Fd::File(f)) = self.fds.get_mut(&fd) else {
            return EBADF;
        };
        let pos = match whence {
            0 => SeekFrom::Start(off.max(0) as u64),
            1 => SeekFrom::Current(off),
            2 => SeekFrom::End(off),
            _ => return EINVAL,
        };
        f.seek(pos).map(|n| n as i64).unwrap_or(EINVAL)
    }

    /// (mode, size, dev, ino) for fstat. dev/ino must be the host file's:
    /// the dynamic loader dedupes objects by file id, and all-zero ids make
    /// every library look like an already-loaded one.
    pub fn fstat(&self, fd: i32) -> Option<(u32, i64, u64, u64)> {
        match self.fds.get(&fd) {
            Some(Fd::File(f)) => f.metadata().ok().map(|m| {
                (
                    if m.is_dir() { 0o040755 } else { 0o100644 },
                    m.len() as i64,
                    m.dev(),
                    m.ino(),
                )
            }),
            Some(Fd::Dir { host, .. }) => std::fs::metadata(host)
                .ok()
                .map(|m| (0o040755, m.len() as i64, m.dev(), m.ino())),
            Some(Fd::Stdin | Fd::Stdout | Fd::Stderr) => Some((0o020620, 0, 0, 0)),
            Some(Fd::PipeRead(_) | Fd::PipeWrite(_)) => Some((0o010600, 0, 0, 0)),
            None => None,
        }
    }

    /// One getdents64 batch: linux_dirent64 records (ino@0, d_off@8,
    /// reclen@16, type@18, name@19, NUL-padded to 8) filling at most
    /// `count` bytes, starting at the fd's cookie. An empty result is
    /// end-of-directory; a first record that cannot fit is EINVAL, as
    /// in the kernel. Without this the syscall answered ENOSYS and
    /// every directory read in the guest — `ls` first of all — failed
    /// with "Function not implemented".
    pub fn getdents(&mut self, fd: i32, count: usize) -> Result<Vec<u8>, i64> {
        const DT_DIR: u8 = 4;
        const DT_REG: u8 = 8;
        const DT_LNK: u8 = 10;
        let (host, cursor) = match self.fds.get(&fd) {
            Some(Fd::Dir { host, cursor }) => (host.clone(), *cursor),
            Some(_) => return Err(ENOTDIR),
            None => return Err(EBADF),
        };
        let meta = std::fs::metadata(&host).map_err(|_| ENOENT)?;
        let parent_ino = host
            .parent()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.ino())
            .unwrap_or_else(|| meta.ino());
        // (ino, type, name): "." and ".." first, as a real getdents64
        // stream starts, then the host entries. The host order is the
        // filesystem's; sorting by name only keeps the walk
        // deterministic between the calls of one listing — listings
        // sort for display themselves.
        let mut ents: Vec<(u64, u8, Vec<u8>)> = vec![
            (meta.ino(), DT_DIR, b".".to_vec()),
            (parent_ino, DT_DIR, b"..".to_vec()),
        ];
        let mut host_ents: Vec<_> = std::fs::read_dir(&host)
            .map_err(|_| ENOENT)?
            .filter_map(|e| e.ok())
            .collect();
        host_ents.sort_by_key(|e| e.file_name());
        for e in host_ents {
            let ty = e
                .file_type()
                .map(|t| {
                    if t.is_dir() {
                        DT_DIR
                    } else if t.is_symlink() {
                        DT_LNK
                    } else if t.is_file() {
                        DT_REG
                    } else {
                        0
                    }
                })
                .unwrap_or(0);
            ents.push((e.ino(), ty, e.file_name().as_os_str().as_bytes().to_vec()));
        }

        let mut out = Vec::new();
        let mut idx = cursor;
        while idx < ents.len() {
            let (ino, ty, name) = &ents[idx];
            let reclen = (19 + name.len() + 1 + 7) & !7;
            if reclen > count && out.is_empty() {
                return Err(EINVAL);
            }
            if out.len() + reclen > count {
                break;
            }
            let start = out.len();
            out.extend_from_slice(&ino.to_le_bytes());
            out.extend_from_slice(&((idx + 1) as u64).to_le_bytes());
            out.extend_from_slice(&(reclen as u16).to_le_bytes());
            out.push(*ty);
            out.extend_from_slice(name);
            out.push(0);
            out.resize(start + reclen, 0);
            idx += 1;
        }
        if let Some(Fd::Dir { cursor: c, .. }) = self.fds.get_mut(&fd) {
            *c = idx;
        }
        Ok(out)
    }

    /// chdir(2): move the process cwd (kept as a host path inside rootfs).
    pub fn chdir(&mut self, guest_path: &str) -> i64 {
        let target = self.resolve_at(-100, guest_path);
        if target.is_dir() {
            self.cwd = target;
            0
        } else {
            ENOENT
        }
    }

    pub fn fchdir(&mut self, fd: i32) -> i64 {
        match self.fds.get(&fd) {
            Some(Fd::Dir { host, .. }) => {
                self.cwd = host.clone();
                0
            }
            Some(_) => ENOTDIR,
            None => EBADF,
        }
    }

    pub fn getcwd(&self) -> String {
        let rel = self.cwd.strip_prefix(&self.root).unwrap_or(std::path::Path::new(""));
        let s = rel.to_string_lossy();
        if s.is_empty() {
            "/".to_string()
        } else {
            format!("/{s}")
        }
    }

    /// Close every fd (a process exit closes its ends of shared pipes).
    pub fn close_all_fds(&mut self) {
        let fds = std::mem::take(&mut self.fds);
        for (_, entry) in fds {
            if let Fd::PipeWrite(q) = entry {
                let mut q = q.borrow_mut();
                q.writers = q.writers.saturating_sub(1);
            }
        }
    }

    pub fn has_fd(&self, fd: i32) -> bool {
        self.fds.contains_key(&fd)
    }

    pub fn read_would_block(&self, fd: i32) -> bool {
        match self.fds.get(&fd) {
            Some(Fd::PipeRead(q)) => {
                let q = q.borrow();
                q.buf.is_empty() && q.writers > 0
            }
            _ => false,
        }
    }

    pub fn next_free_fd(&self) -> i32 {
        let mut fd = 3;
        while self.fds.contains_key(&fd) {
            fd += 1;
        }
        fd
    }

    /// pipe2(2): returns the two new fds (read, write).
    pub fn pipe(&mut self) -> (i32, i32) {
        let q = Rc::new(RefCell::new(Pipe {
            buf: VecDeque::new(),
            writers: 1,
        }));
        let rd = self.next_fd;
        let wr = rd + 1;
        self.next_fd += 2;
        self.fds.insert(rd, Fd::PipeRead(Rc::clone(&q)));
        self.fds.insert(wr, Fd::PipeWrite(q));
        (rd, wr)
    }

    /// dup3(2): copy oldfd onto newfd (pipes keep sharing the queue).
    pub fn dup3(&mut self, oldfd: i32, newfd: i32) -> i64 {
        let entry = match self.fds.get(&oldfd) {
            Some(Fd::File(f)) => match f.try_clone() {
                Ok(f2) => Fd::File(f2),
                Err(_) => return EINVAL,
            },
            Some(Fd::Dir { host, cursor }) => Fd::Dir {
                host: host.clone(),
                cursor: *cursor,
            },
            Some(Fd::Stdin) => Fd::Stdin,
            Some(Fd::Stdout) => Fd::Stdout,
            Some(Fd::Stderr) => Fd::Stderr,
            Some(Fd::PipeRead(q)) => Fd::PipeRead(Rc::clone(q)),
            Some(Fd::PipeWrite(q)) => {
                q.borrow_mut().writers += 1;
                Fd::PipeWrite(Rc::clone(q))
            }
            None => return EBADF,
        };
        self.fds.insert(newfd, entry);
        if newfd >= self.next_fd {
            self.next_fd = newfd + 1;
        }
        newfd as i64
    }

    pub fn is_tty(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin | Fd::Stdout | Fd::Stderr))
    }

    pub fn is_stdin(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin))
    }
}

impl Drop for Vfs {
    fn drop(&mut self) {
        self.close_all_fds();
    }
}
