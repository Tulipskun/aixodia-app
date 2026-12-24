use std::collections::VecDeque;

// termios c_lflag bits (asm-generic termbits.h)
pub const ISIG: u32 = 0x0001;
pub const ICANON: u32 = 0x0002;
pub const ECHO: u32 = 0x0008;
pub const ECHOE: u32 = 0x0010;
// c_iflag bits
pub const ICRNL: u32 = 0x0100;
// c_oflag bits
pub const OPOST: u32 = 0x0001;

// signal numbers (aarch64 / asm-generic)
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGTSTP: i32 = 20;
pub const SIGWINCH: i32 = 28;
pub const SIGCHLD: i32 = 17;

// c_cc indices (asm-generic termbits.h)
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VSUSP: usize = 10;

/// Bytes of the kernel `struct termios` (asm-generic termbits.h): four
/// tcflag_t fields, the line discipline byte and 19 control characters.
/// TCGETS writes exactly this many bytes to the pointer it is given, and
/// glibc's tcgetattr hands it a 36-byte kernel struct on its own stack —
/// writing the 60-byte userspace struct (with c_ispeed/c_ospeed) over it
/// smashed the caller's stack canary.
pub const KERNEL_TERMIOS_LEN: usize = 36;

#[derive(Clone)]
pub struct TtyState {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub line: u8,
    pub cc: [u8; 19],
    pub winsize_rows: u16,
    pub winsize_cols: u16,
    pub fg_pgrp: i32,
    readable: VecDeque<u8>,
    canon: Vec<u8>,
    /// A ^D typed on an empty canonical line: the next read returns 0
    /// (EOF) exactly once, as a real tty does, instead of blocking.
    eof_pending: bool,
}

impl Default for TtyState {
    fn default() -> Self {
        let mut cc = [0u8; 19];
        cc[VINTR] = 3;
        cc[VQUIT] = 0x1c;
        cc[VERASE] = 0x7f;
        cc[VKILL] = 0x15;
        cc[VEOF] = 4;
        cc[VSUSP] = 0x1a;
        Self {
            iflag: ICRNL,
            oflag: OPOST,
            cflag: 0x30, // CS8
            lflag: ISIG | ICANON | ECHO | ECHOE,
            line: 0,
            cc,
            winsize_rows: 24,
            winsize_cols: 80,
            fg_pgrp: 1,
            readable: VecDeque::new(),
            canon: Vec::new(),
            eof_pending: false,
        }
    }
}

impl TtyState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn readable_len(&self) -> usize {
        self.readable.len()
    }

    pub fn read(&mut self, len: usize) -> Vec<u8> {
        if self.readable.is_empty() && self.eof_pending {
            self.eof_pending = false;
            return Vec::new();
        }
        self.readable
            .drain(..len.min(self.readable.len()))
            .collect()
    }

    /// Whether the next stdin read should return EOF (a ^D on an empty
    /// canonical line) rather than block waiting for input.
    pub fn stdin_eof_pending(&self) -> bool {
        self.eof_pending
    }

    pub fn push_readable(&mut self, bytes: &[u8]) {
        self.readable.extend(bytes.iter().copied());
    }

    pub fn take_readable(&mut self) -> Vec<u8> {
        self.readable.drain(..).collect()
    }

    /// Feed host input through the line discipline. Echo goes to `echo_out`,
    /// generated signals are queued in `signals`.
    pub fn feed_input(
        &mut self,
        bytes: &[u8],
        echo_out: &mut Vec<u8>,
        signals: &mut VecDeque<i32>,
    ) {
        let echo = self.lflag & ECHO != 0;
        for &b in bytes {
            if self.lflag & ISIG != 0 {
                let sig = if b == self.cc[VINTR] {
                    Some(SIGINT)
                } else if b == self.cc[VQUIT] {
                    Some(SIGQUIT)
                } else if b == self.cc[VSUSP] {
                    Some(SIGTSTP)
                } else {
                    None
                };
                if let Some(sig) = sig {
                    self.canon.clear();
                    self.readable.clear();
                    signals.push_back(sig);
                    continue;
                }
            }
            let mut c = b;
            if self.iflag & ICRNL != 0 && c == b'\r' {
                c = b'\n';
            }
            if self.lflag & ICANON != 0 {
                if c == self.cc[VEOF] {
                    let line: Vec<u8> = self.canon.drain(..).collect();
                    if line.is_empty() {
                        self.eof_pending = true;
                    }
                    self.readable.extend(line);
                    continue;
                }
                if (c == self.cc[VERASE] || c == 0x08) && c != b'\n' {
                    if self.canon.pop().is_some() && echo && self.lflag & ECHOE != 0 {
                        echo_out.extend_from_slice(b"\x08 \x08");
                    }
                    continue;
                }
                if c == self.cc[VKILL] {
                    self.canon.clear();
                    continue;
                }
                self.canon.push(c);
                if echo {
                    if c == b'\n' {
                        echo_out.extend_from_slice(b"\r\n");
                    } else {
                        echo_out.push(c);
                    }
                }
                if c == b'\n' {
                    let line: Vec<u8> = self.canon.drain(..).collect();
                    self.readable.extend(line);
                }
            } else {
                self.readable.push_back(c);
                if echo {
                    echo_out.push(c);
                }
            }
        }
    }

    /// The kernel termios layout: iflag@0 oflag@4 cflag@8 lflag@12
    /// line@16 cc@17, 36 bytes in all ([`KERNEL_TERMIOS_LEN`]).
    pub fn termios_to_bytes(&self) -> [u8; KERNEL_TERMIOS_LEN] {
        let mut buf = [0u8; KERNEL_TERMIOS_LEN];
        buf[0..4].copy_from_slice(&self.iflag.to_le_bytes());
        buf[4..8].copy_from_slice(&self.oflag.to_le_bytes());
        buf[8..12].copy_from_slice(&self.cflag.to_le_bytes());
        buf[12..16].copy_from_slice(&self.lflag.to_le_bytes());
        buf[16] = self.line;
        buf[17..17 + self.cc.len()].copy_from_slice(&self.cc);
        buf
    }

    pub fn termios_from_bytes(&mut self, buf: &[u8]) {
        let rd = |off: usize| -> u32 {
            u32::from_le_bytes([
                buf.get(off).copied().unwrap_or(0),
                buf.get(off + 1).copied().unwrap_or(0),
                buf.get(off + 2).copied().unwrap_or(0),
                buf.get(off + 3).copied().unwrap_or(0),
            ])
        };
        self.iflag = rd(0);
        self.oflag = rd(4);
        self.cflag = rd(8);
        self.lflag = rd(12);
        self.line = buf.get(16).copied().unwrap_or(0);
        for i in 0..self.cc.len() {
            if let Some(&v) = buf.get(17 + i) {
                self.cc[i] = v;
            }
        }
        // Flushing semantics of TCSETSW/TCSETSF are not modelled; dropping
        // the partially-edited canonical line matches a mode change.
        self.canon.clear();
    }
}
