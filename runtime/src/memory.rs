use std::collections::BTreeMap;

pub const PAGE_SIZE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prot {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

impl Prot {
    pub const RW: Self = Self {
        read: true,
        write: true,
        exec: false,
    };
    pub const RX: Self = Self {
        read: true,
        write: false,
        exec: true,
    };
    pub const RWX: Self = Self {
        read: true,
        write: true,
        exec: true,
    };

    pub fn from_linux(bits: u64) -> Self {
        Self {
            read: (bits & 1) != 0,
            write: (bits & 2) != 0,
            exec: (bits & 4) != 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Region {
    base: u64,
    data: Vec<u8>,
    prot: Prot,
}

impl Region {
    fn end(&self) -> u64 {
        self.base + self.data.len() as u64
    }
}

#[derive(Debug, Clone, Default)]
pub struct GuestMemory {
    regions: BTreeMap<u64, Region>,
    brk_base: u64,
    brk_cur: u64,
    mmap_next: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemError {
    Unmapped(u64),
    Overflow,
}

pub fn align_down(v: u64, align: u64) -> u64 {
    v & !(align - 1)
}

pub fn align_up(v: u64, align: u64) -> u64 {
    (v + align - 1) & !(align - 1)
}

impl GuestMemory {
    pub fn new() -> Self {
        Self {
            regions: BTreeMap::new(),
            brk_base: 0x0040_0000_0000,
            brk_cur: 0x0040_0000_0000,
            mmap_next: 0x0070_0000_0000,
        }
    }

    pub fn set_brk_base(&mut self, base: u64) {
        let b = align_up(base, PAGE_SIZE);
        self.brk_base = b;
        self.brk_cur = b;
    }

    pub fn brk(&mut self, addr: u64) -> u64 {
        if addr == 0 || addr < self.brk_base {
            return self.brk_cur;
        }
        let new_end = align_up(addr, PAGE_SIZE);
        let old_end = align_up(self.brk_cur, PAGE_SIZE);
        if new_end > old_end {
            self.map_fixed(old_end, new_end - old_end, Prot::RW);
        }
        self.brk_cur = addr;
        addr
    }

    pub fn map_fixed(&mut self, addr: u64, size: u64, prot: Prot) {
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size.max(1)), PAGE_SIZE);
        let len = (end - start) as usize;
        // Overwrite overlapping exact regions or merge safely
        if let Some(existing) = self.regions.get_mut(&start) {
            if existing.data.len() >= len {
                existing.prot = prot;
                return;
            }
            existing.data.resize(len, 0);
            existing.prot = prot;
            return;
        }
        // Keep adjacent mappings in one region: a load or store may span
        // the boundary (glibc memcpy's 16-byte loads do), and the access
        // check requires the whole access inside one Region.
        if let Some((_, prev)) = self.regions.range_mut(..start).next_back() {
            if prev.end() == start {
                prev.data.resize(prev.data.len() + len, 0);
                return;
            }
        }
        self.regions.insert(
            start,
            Region {
                base: start,
                data: vec![0u8; len],
                prot,
            },
        );
    }

    pub fn map_anon(&mut self, size: u64, prot: Prot) -> u64 {
        let len = align_up(size.max(1), PAGE_SIZE);
        let addr = self.mmap_next;
        self.mmap_next = addr + len + PAGE_SIZE;
        self.map_fixed(addr, len, prot);
        addr
    }

    pub fn unmap(&mut self, addr: u64, size: u64) {
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size), PAGE_SIZE);
        self.regions.retain(|&b, r| !(b >= start && r.end() <= end));
    }

    pub fn protect(&mut self, addr: u64, size: u64, prot: Prot) {
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size), PAGE_SIZE);
        for r in self.regions.values_mut() {
            if r.base < end && r.end() > start {
                r.prot = prot;
            }
        }
    }

    fn find_mut(&mut self, addr: u64, len: usize) -> Result<(&mut [u8], usize), MemError> {
        let end = addr.checked_add(len as u64).ok_or(MemError::Overflow)?;
        if let Some((&base, reg)) = self.regions.range_mut(..=addr).next_back() {
            if end <= reg.end() {
                let off = (addr - base) as usize;
                return Ok((&mut reg.data[off..off + len], len));
            }
        }
        Err(MemError::Unmapped(addr))
    }

    fn find(&self, addr: u64, len: usize) -> Result<&[u8], MemError> {
        let end = addr.checked_add(len as u64).ok_or(MemError::Overflow)?;
        if let Some((&base, reg)) = self.regions.range(..=addr).next_back() {
            if end <= reg.end() {
                let off = (addr - base) as usize;
                return Ok(&reg.data[off..off + len]);
            }
        }
        Err(MemError::Unmapped(addr))
    }

    pub fn write_bytes(&mut self, addr: u64, src: &[u8]) -> Result<(), MemError> {
        if src.is_empty() {
            return Ok(());
        }
        let (dst, _) = self.find_mut(addr, src.len())?;
        dst.copy_from_slice(src);
        Ok(())
    }

    pub fn read_bytes(&self, addr: u64, len: usize) -> Result<Vec<u8>, MemError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        Ok(self.find(addr, len)?.to_vec())
    }

    pub fn read_u8(&self, addr: u64) -> Result<u8, MemError> {
        Ok(self.find(addr, 1)?[0])
    }
    pub fn read_u16(&self, addr: u64) -> Result<u16, MemError> {
        let b = self.find(addr, 2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    pub fn read_u32(&self, addr: u64) -> Result<u32, MemError> {
        let b = self.find(addr, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn read_u64(&self, addr: u64) -> Result<u64, MemError> {
        let b = self.find(addr, 8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn write_u8(&mut self, addr: u64, v: u8) -> Result<(), MemError> {
        self.write_bytes(addr, &[v])
    }
    pub fn write_u16(&mut self, addr: u64, v: u16) -> Result<(), MemError> {
        self.write_bytes(addr, &v.to_le_bytes())
    }
    pub fn write_u32(&mut self, addr: u64, v: u32) -> Result<(), MemError> {
        self.write_bytes(addr, &v.to_le_bytes())
    }
    pub fn write_u64(&mut self, addr: u64, v: u64) -> Result<(), MemError> {
        self.write_bytes(addr, &v.to_le_bytes())
    }

    pub fn read_cstring(&self, mut addr: u64, max_len: usize) -> Result<Vec<u8>, MemError> {
        let mut out = Vec::new();
        for _ in 0..max_len {
            let b = self.read_u8(addr)?;
            if b == 0 {
                return Ok(out);
            }
            out.push(b);
            addr += 1;
        }
        Ok(out)
    }
}
