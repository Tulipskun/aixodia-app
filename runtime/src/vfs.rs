use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use crate::tty::TtyState;

pub const ENOENT: i64 = -2;
pub const EBADF: i64 = -9;
pub const EINVAL: i64 = -22;

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    File(File),
}

pub struct Vfs {
    root: PathBuf,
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
        Self {
            root,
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
                Fd::Stdin => Fd::Stdin,
                Fd::Stdout => Fd::Stdout,
                Fd::Stderr => Fd::Stderr,
            };
            fds.insert(fd, cloned);
        }
        Vfs {
            root: self.root.clone(),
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

    pub fn openat(&mut self, guest_path: &str, flags: i32) -> i64 {
        let host = self.resolve(guest_path);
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
                self.fds.insert(fd, Fd::File(f));
                fd as i64
            }
            Err(_) => ENOENT,
        }
    }

    pub fn close(&mut self, fd: i32) -> i64 {
        if self.fds.remove(&fd).is_some() {
            0
        } else {
            EBADF
        }
    }

    pub fn read(&mut self, fd: i32, len: usize) -> Result<Vec<u8>, i64> {
        match self.fds.get_mut(&fd).ok_or(EBADF)? {
            Fd::Stdin => Ok(self.tty.read(len)),
            Fd::File(f) => {
                let mut buf = vec![0u8; len];
                let n = f.read(&mut buf).map_err(|_| EINVAL)?;
                buf.truncate(n);
                Ok(buf)
            }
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
            Some(Fd::File(f)) => f.write(data).map(|n| n as i64).unwrap_or(EINVAL),
            _ => EBADF,
        }
    }

    pub fn lseek(&mut self, fd: i32, off: i64, whence: i32) -> i64 {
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
            Some(Fd::Stdin | Fd::Stdout | Fd::Stderr) => Some((0o020620, 0, 0, 0)),
            None => None,
        }
    }

    pub fn is_tty(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin | Fd::Stdout | Fd::Stderr))
    }

    pub fn is_stdin(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin))
    }
}
