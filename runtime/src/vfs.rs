use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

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
    pub stdin_buf: Vec<u8>,
    pub stdin_pos: usize,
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
            stdin_buf: Vec::new(),
            stdin_pos: 0,
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
        }
    }

    /// Maps a guest absolute path into the host rootfs without allowing `..` escape.
    pub fn write_stdin(&mut self, data: &[u8]) {
        if self.stdin_pos > 0 && self.stdin_pos >= self.stdin_buf.len() {
            self.stdin_buf.clear();
            self.stdin_pos = 0;
        }
        self.stdin_buf.extend_from_slice(data);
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
            Fd::Stdin => {
                let rem = &self.stdin_buf[self.stdin_pos..];
                let n = rem.len().min(len);
                let out = rem[..n].to_vec();
                self.stdin_pos += n;
                Ok(out)
            }
            Fd::File(f) => {
                let mut buf = vec![0u8; len];
                let n = f.read(&mut buf).map_err(|_| EINVAL)?;
                buf.truncate(n);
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

    pub fn is_tty(&self, fd: i32) -> bool {
        matches!(self.fds.get(&fd), Some(Fd::Stdin | Fd::Stdout | Fd::Stderr))
    }
}
