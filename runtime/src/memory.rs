use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::rc::Rc;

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
    /// Mapped length in bytes. `data` may be shorter: the tail
    /// beyond it is untouched zero pages. Go reserves its heap
    /// arena (64 MiB) and page-allocator summaries (512 MiB) as
    /// PROT_NONE mappings and only commits pieces with mprotect;
    /// backing every reservation with a full Vec cost over a
    /// gigabyte of host RAM before `go version` printed anything.
    /// Reads past `data` return zeros; writes materialize it.
    len: u64,
    data: Vec<u8>,
    prot: Prot,
}

impl Region {
    fn end(&self) -> u64 {
        self.base + self.len
    }
}

/// A MAP_SHARED file mapping: guest writes must reach the file on
/// msync/munmap/exit. apt builds its pkgcache exactly this way
/// (mmap MAP_SHARED over pkgcache.bin, write the whole cache,
/// msync, munmap); when file mappings were read-only snapshots
/// the cache never landed on disk, so every apt invocation
/// re-parsed the 56 MB Packages index from scratch and the
/// in-memory cache it built could not resolve download sources.
#[derive(Debug)]
struct SharedMapping {
    base: u64,
    len: u64,
    file: File,
    offset: u64,
    /// Bytes as of last flush/reload. Flush writes only when the
    /// region differs, so a process that has not touched a SysV
    /// shm segment cannot clobber another process's writes with
    /// its stale snapshot at a sync boundary.
    synced: Vec<u8>,
}

impl SharedMapping {
    fn end(&self) -> u64 {
        self.base + self.len
    }
}

#[derive(Debug)]
struct Inner {
    regions: BTreeMap<u64, Region>,
    shared: Vec<SharedMapping>,
    brk_base: u64,
    brk_cur: u64,
    mmap_next: u64,
    /// Direct-mapped cache of regions scalar accesses hit,
    /// indexed by guest page: a BTreeMap range walk per access
    /// dominated interpreter/DBT time, and a single-entry cache
    /// thrashed between code, heap, stack and libc data on
    /// every other load/store (find: region_base was the top
    /// sampled host function). Entries are (base, backed_end,
    /// data_ptr); invalidated by every mapping change.
    cache: [(u64, u64, usize); 8],
    /// Sorted, merged [start, end) ranges mapped executable.
    /// Authoritative for code-write tracking: Region.prot cannot
    /// be, because map_fixed merges touching regions under the
    /// newest prot (an ELF text segment merged with its data
    /// segment would lose exec). The DBT cache invalidates from
    /// dirty_exec_pages, so a write to a page in these ranges is
    /// recorded wherever it comes from (translated store,
    /// interpreter store, syscall copy-in).
    exec_ranges: Vec<(u64, u64)>,
    dirty_exec_pages: Vec<u64>,
    /// Last page a scalar write checked, and whether it was exec:
    /// stores overwhelmingly hit one stack/heap page repeatedly.
    write_page: u64,
    write_page_exec: bool,
    /// Bumped whenever region backing store may move or the
    /// mapping set changes. The native DBT region table caches
    /// host pointers into region data; it rebuilds whenever this
    /// changes, so a stale pointer can never be dereferenced by
    /// generated code.
    generation: u64,
    /// Unique per address space (never reused, unlike the Rc
    /// address after execve drops the old memory).
    uid: u64,
}

impl Clone for Inner {
    fn clone(&self) -> Self {
        Self {
            regions: self.regions.clone(),
            // Fork deep-copies the address space, so parent and
            // child flush their own snapshots; the file handle is
            // shared so either one's msync/munmap writes through.
            shared: self
                .shared
                .iter()
                .filter_map(|s| {
                    s.file.try_clone().ok().map(|file| SharedMapping {
                        base: s.base,
                        len: s.len,
                        file,
                        offset: s.offset,
                        synced: s.synced.clone(),
                    })
                })
                .collect(),
            brk_base: self.brk_base,
            brk_cur: self.brk_cur,
            mmap_next: self.mmap_next,
            cache: [(0, 0, 0); 8],
            exec_ranges: self.exec_ranges.clone(),
            dirty_exec_pages: Vec::new(),
            write_page: u64::MAX,
            write_page_exec: false,
            generation: self.generation,
            uid: next_uid(),
        }
    }
}

fn next_uid() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Guest address space. `clone()` is a deep copy (fork semantics);
/// `share()` hands out the same address space for CLONE_VM threads,
/// whose futex/mutex words must be visible to every thread — xz's
/// threaded decoder deadlocked when its worker thread updated a
/// private snapshot the main thread never saw.
#[derive(Debug)]
pub struct GuestMemory {
    inner: Rc<RefCell<Inner>>,
}

impl Clone for GuestMemory {
    fn clone(&self) -> Self {
        Self {
            inner: Rc::new(RefCell::new(self.inner.borrow().clone())),
        }
    }
}

impl Default for GuestMemory {
    fn default() -> Self {
        Self::new()
    }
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
            inner: Rc::new(RefCell::new(Inner {
                regions: BTreeMap::new(),
                shared: Vec::new(),
                brk_base: 0x0040_0000_0000,
                brk_cur: 0x0040_0000_0000,
                mmap_next: 0x0070_0000_0000,
                cache: [(0, 0, 0); 8],
                exec_ranges: Vec::new(),
                dirty_exec_pages: Vec::new(),
                write_page: u64::MAX,
                write_page_exec: false,
                generation: 0,
                uid: next_uid(),
            })),
        }
    }

    /// Identity of the underlying address space (shared across
    /// CLONE_VM, distinct after fork/exec). Native DBT validation
    /// keys on (id, generation).
    pub fn id(&self) -> u64 {
        self.inner.borrow().uid
    }

    pub fn generation(&self) -> u64 {
        self.inner.borrow().generation
    }

    /// Backed region containing `addr`, for the native DBT region
    /// table: (base, backed_end, host_ptr, exec). Accesses past
    /// backed_end are the sparse zero tail and deliberately not
    /// covered, so generated code exits to Rust there and the
    /// interpreter materializes/faults with exact semantics.
    pub fn region_info(&self, addr: u64) -> Option<(u64, u64, usize, bool)> {
        let inner = self.inner.borrow();
        let (&base, reg) = inner.regions.range(..=addr).next_back()?;
        if addr >= reg.end() || reg.data.is_empty() {
            return None;
        }
        let backed_end = (base + reg.data.len() as u64).min(reg.end());
        if addr >= backed_end {
            return None;
        }
        let exec = reg.prot.exec || Self::is_exec(&inner, addr);
        Some((base, backed_end, reg.data.as_ptr() as usize, exec))
    }

    /// Same address space, shared (CLONE_VM thread).
    pub fn share(&self) -> Self {
        Self {
            inner: Rc::clone(&self.inner),
        }
    }

    fn set_exec_range(inner: &mut Inner, start: u64, end: u64, exec: bool) {
        inner.write_page = u64::MAX;
        // Remove [start, end) from the ranges, splitting as needed.
        let mut kept: Vec<(u64, u64)> = Vec::with_capacity(inner.exec_ranges.len() + 1);
        for (a, b) in inner.exec_ranges.drain(..) {
            if b <= start || a >= end {
                kept.push((a, b));
            } else {
                if a < start {
                    kept.push((a, start));
                }
                if b > end {
                    kept.push((end, b));
                }
            }
        }
        if exec {
            kept.push((start, end));
            kept.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::with_capacity(kept.len());
            for r in kept {
                match merged.last_mut() {
                    Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
                    _ => merged.push(r),
                }
            }
            inner.exec_ranges = merged;
        } else {
            inner.exec_ranges = kept;
        }
    }

    fn is_exec(inner: &Inner, addr: u64) -> bool {
        let i = inner.exec_ranges.partition_point(|r| r.1 <= addr);
        matches!(inner.exec_ranges.get(i), Some(r) if r.0 <= addr)
    }

    fn mark_code_write(inner: &mut Inner, addr: u64, len: u64) {
        if inner.exec_ranges.is_empty() || len == 0 {
            return;
        }
        let end = addr.saturating_add(len);
        for &(a, b) in &inner.exec_ranges {
            let lo = a.max(addr & !(PAGE_SIZE - 1));
            let hi = b.min(end);
            let mut page = lo;
            while page < hi {
                if inner.dirty_exec_pages.last() != Some(&page) {
                    inner.dirty_exec_pages.push(page);
                }
                page += PAGE_SIZE;
            }
        }
    }

    /// Executable pages written since the last drain. The runtime
    /// invalidates DBT blocks overlapping them.
    pub fn take_dirty_exec_pages(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.inner.borrow_mut().dirty_exec_pages)
    }

    pub fn set_brk_base(&mut self, base: u64) {
        let b = align_up(base, PAGE_SIZE);
        let mut inner = self.inner.borrow_mut();
        inner.brk_base = b;
        inner.brk_cur = b;
    }

    pub fn brk(&mut self, addr: u64) -> u64 {
        let (brk_base, brk_cur) = {
            let inner = self.inner.borrow();
            (inner.brk_base, inner.brk_cur)
        };
        if addr == 0 || addr < brk_base {
            return brk_cur;
        }
        let new_end = align_up(addr, PAGE_SIZE);
        let old_end = align_up(brk_cur, PAGE_SIZE);
        if new_end > old_end {
            self.map_fixed(old_end, new_end - old_end, Prot::RW);
        }
        self.inner.borrow_mut().brk_cur = addr;
        addr
    }

    /// Map [addr, addr+size) as fresh zero pages, replacing whatever
    /// was there (MAP_FIXED semantics). Bytes of overlapping regions
    /// outside the new range survive — ELF segments share boundary
    /// pages — and adjacent regions merge into one, because a load or
    /// store may span the boundary (glibc memcpy's 16-byte loads do)
    /// and the access check requires it inside one Region.
    ///
    /// The previous implementation returned early when a region at
    /// the same base was already large enough, leaving its stale
    /// bytes in place: a guest that munmap'd an arena and mmap'd it
    /// back got the old contents instead of zero pages, corrupting
    /// allocator metadata and, in apt's sqv, signature verification
    /// ("Message has been manipulated") once enough keyrings had
    /// churned the heap.
    pub fn map_fixed(&mut self, addr: u64, size: u64, prot: Prot) {
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size.max(1)), PAGE_SIZE);
        // Collect every region overlapping or touching [start, end).
        let mut inner = self.inner.borrow_mut();
        let touching: Vec<u64> = inner
            .regions
            .iter()
            .filter(|(_, r)| r.base <= end && r.end() >= start)
            .map(|(&b, _)| b)
            .collect();
        // Fast path, the ld.so segment carve: one region already
        // covers the whole new range (a PROT_NONE reservation, or
        // the merged image region). Zero the backed intersection
        // in place instead of copying every preserved byte into a
        // fresh Vec -- the copy path re-copied libc's 1.7 MB text
        // segment on every subsequent segment map, which was most
        // of guest mmap cost per spawn. Semantics identical to
        // the general path: outside bytes survive, inside reads
        // zero, merged region takes the new prot.
        if touching.len() == 1 {
            let base = touching[0];
            let region = &mut inner.regions.get_mut(&base).unwrap();
            if region.base <= start && region.end() >= end {
                let lo = (start - region.base) as usize;
                let hi = ((end - region.base) as usize).min(region.data.len());
                if lo < hi {
                    region.data[lo..hi].fill(0);
                }
                region.prot = prot;
                Self::set_exec_range(&mut inner, start, end, prot.exec);
                inner.cache = [(0, 0, 0); 8];
                inner.generation += 1;
                return;
            }
        }
        let span_start = touching
            .iter()
            .map(|b| (*b).min(start))
            .min()
            .unwrap_or(start);
        let span_end = touching
            .iter()
            .map(|b| inner.regions[b].end().max(end))
            .max()
            .unwrap_or(end);
        // Only preserved bytes need backing store; the fresh
        // mapping itself starts as untouched zero pages.
        let mut preserved: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut data_len = 0usize;
        for b in touching {
            let region = inner.regions.remove(&b).unwrap();
            // Preserve only the parts outside the new mapping.
            for (from, to) in [(region.base, start), (end, region.end())] {
                let lo = from.max(region.base);
                let hi = to.min(region.end());
                if lo < hi {
                    let src_lo = (lo - region.base) as usize;
                    let src_hi = ((hi - region.base) as usize).min(region.data.len());
                    if src_lo < src_hi {
                        let dst = (lo - span_start) as usize;
                        data_len = data_len.max(dst + (src_hi - src_lo));
                        preserved.push((dst, region.data[src_lo..src_hi].to_vec()));
                    }
                }
            }
        }
        let mut data = vec![0u8; data_len];
        for (dst, bytes) in preserved {
            data[dst..dst + bytes.len()].copy_from_slice(&bytes);
        }
        inner.regions.insert(
            span_start,
            Region {
                base: span_start,
                len: span_end - span_start,
                data,
                prot,
            },
        );
        Self::set_exec_range(&mut inner, start, end, prot.exec);
        inner.cache = [(0, 0, 0); 8];
        inner.generation += 1;
    }

    /// Is [addr, addr+len) free of any existing region?
    pub fn range_free(&self, addr: u64, len: u64) -> bool {
        let end = addr.saturating_add(len);
        let inner = self.inner.borrow();
        !inner
            .regions
            .values()
            .any(|r| r.base < end && r.end() > addr)
    }

    pub fn map_anon(&mut self, size: u64, prot: Prot) -> u64 {
        let len = align_up(size.max(1), PAGE_SIZE);
        // The bump allocator must not land inside a hinted
        // reservation (Go's arena) and replace it.
        let addr = loop {
            let addr = {
                let mut inner = self.inner.borrow_mut();
                let addr = inner.mmap_next;
                inner.mmap_next = addr + len + PAGE_SIZE;
                addr
            };
            if self.range_free(addr, len) {
                break addr;
            }
        };
        self.map_fixed(addr, len, prot);
        addr
    }

    /// mmap with an address hint but no MAP_FIXED: the kernel
    /// honours the hint when the range is free. Go's arena
    /// allocator probes hints 64 GiB apart and munmaps any result
    /// that is not the hinted address, so ignoring the hint made
    /// it probe the whole address space before printing anything.
    /// Returns None when the hint cannot be honoured (caller
    /// falls back to map_anon, or EEXIST for MAP_FIXED_NOREPLACE).
    pub fn map_hint(&mut self, hint: u64, size: u64, prot: Prot) -> Option<u64> {
        let len = align_up(size.max(1), PAGE_SIZE);
        if hint == 0 || hint % PAGE_SIZE != 0 || hint >= (1u64 << 48) {
            return None;
        }
        if hint.checked_add(len).map_or(true, |end| end >= (1u64 << 48)) {
            return None;
        }
        if !self.range_free(hint, len) {
            return None;
        }
        self.map_fixed(hint, len, prot);
        Some(hint)
    }

    /// Record [base, base+len) as MAP_SHARED over `file` at
    /// `offset`. Replaces any shared record fully inside the range.
    pub fn add_shared(&mut self, base: u64, len: u64, file: File, offset: u64) {
        let mut inner = self.inner.borrow_mut();
        inner
            .shared
            .retain(|s| s.end() <= base || s.base >= base + len);
        let synced = {
            use std::os::unix::fs::FileExt;
            let mut buf = vec![0u8; len as usize];
            let _ = file.read_at(&mut buf, offset);
            buf
        };
        inner.shared.push(SharedMapping {
            base,
            len,
            file,
            offset,
            synced,
        });
    }

    fn region_bytes(inner: &Inner, lo: u64, hi: u64) -> Vec<u8> {
        let mut out = vec![0u8; (hi - lo) as usize];
        let mut addr = lo;
        while addr < hi {
            let Some((&base, reg)) = inner.regions.range(..=addr).next_back() else {
                break;
            };
            if addr >= reg.end() {
                break;
            }
            let chunk_end = hi.min(reg.end());
            let src = (addr - base) as usize..(chunk_end - base) as usize;
            let dst = (addr - lo) as usize..(chunk_end - lo) as usize;
            if src.start < reg.data.len() {
                let n = src.len().min(reg.data.len() - src.start);
                out[dst.start..dst.start + n]
                    .copy_from_slice(&reg.data[src.start..src.start + n]);
            }
            addr = chunk_end;
        }
        out
    }

    /// Write back every shared mapping overlapping [addr, addr+len)
    /// (msync semantics; len 0 flushes to the end of the mapping
    /// containing addr, per POSIX).
    pub fn flush_shared(&mut self, addr: u64, len: u64) {
        use std::os::unix::fs::FileExt;
        let mut inner = self.inner.borrow_mut();
        // Collect (record index, lo, bytes) first: regions and
        // records both live in Inner.
        let mut writes: Vec<(usize, u64, Vec<u8>)> = Vec::new();
        for (i, s) in inner.shared.iter().enumerate() {
            let hi = if len == 0 { s.end() } else { addr + len };
            let lo = addr.max(s.base);
            let hi = hi.min(s.end());
            if lo < hi {
                let bytes = Self::region_bytes(&inner, lo, hi);
                let synced = s
                    .synced
                    .get((lo - s.base) as usize..(hi - s.base) as usize)
                    .unwrap_or(&[]);
                if bytes != synced {
                    writes.push((i, lo, bytes));
                }
            }
        }
        for (i, lo, bytes) in writes {
            let s = &mut inner.shared[i];
            let file_off = s.offset + (lo - s.base);
            let mut done = 0usize;
            while done < bytes.len() {
                match s.file.write_at(&bytes[done..], file_off + done as u64) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => done += n,
                }
            }
            let at = (lo - s.base) as usize;
            if s.synced.len() < at + bytes.len() {
                s.synced.resize(at + bytes.len(), 0);
            }
            s.synced[at..at + bytes.len()].copy_from_slice(&bytes);
        }
    }

    /// Total mapped guest bytes (cgroup memory accounting input).
    pub fn total_mapped(&self) -> u64 {
        self.inner.borrow().regions.values().map(|r| r.len).sum()
    }

    /// Flush shared mappings to their files, then reload them:
    /// SysV shm segments are shared files, and in a cooperative
    /// scheduler a syscall boundary is where another process's
    /// writes become visible.
    pub fn sync_shared(&mut self) {
        self.flush_all_shared();
        let mut inner = self.inner.borrow_mut();
        // Collect first: regions and shared records both live in
        // Inner and the reload mutates region data.
        let mut reloads: Vec<(u64, Vec<u8>)> = Vec::new();
        for rec in inner.shared.iter_mut() {
            use std::os::unix::fs::FileExt;
            let mut buf = vec![0u8; rec.len as usize];
            if rec.file.read_at(&mut buf, rec.offset).is_ok() {
                rec.synced = buf.clone();
                reloads.push((rec.base, buf));
            }
        }
        for (base, buf) in reloads {
            for region in inner.regions.values_mut() {
                if region.base <= base && base + buf.len() as u64 <= region.base + region.len {
                    let at = (base - region.base) as usize;
                    if region.data.len() < at + buf.len() {
                        region.data.resize(at + buf.len(), 0);
                    }
                    region.data[at..at + buf.len()].copy_from_slice(&buf);
                }
            }
        }
    }

    pub fn flush_all_shared(&mut self) {
        let ranges: Vec<(u64, u64)> = self
            .inner
            .borrow()
            .shared
            .iter()
            .map(|s| (s.base, s.len))
            .collect();
        for (base, len) in ranges {
            self.flush_shared(base, len);
        }
    }

    /// Flush and drop shared records overlapping [addr, addr+len)
    /// (munmap / MAP_FIXED replacement). Partial overlaps are
    /// trimmed to the surviving part.
    pub fn remove_shared(&mut self, addr: u64, len: u64) {
        self.flush_shared(addr, len);
        let end = addr + len;
        let mut inner = self.inner.borrow_mut();
        let mut kept = Vec::with_capacity(inner.shared.len());
        for mut s in inner.shared.drain(..) {
            if s.end() <= addr || s.base >= end {
                kept.push(s);
            } else if s.base < addr && s.end() > end {
                // Hole punched in the middle: keep both sides.
                if let Ok(file) = s.file.try_clone() {
                    kept.push(SharedMapping {
                        base: end,
                        len: s.end() - end,
                        file,
                        offset: s.offset + (end - s.base),
                        synced: s.synced[(end - s.base) as usize..].to_vec(),
                    });
                }
                s.len = addr - s.base;
                kept.push(s);
            } else if s.base < addr {
                s.len = addr - s.base;
                kept.push(s);
            } else if s.end() > end {
                s.offset += end - s.base;
                s.len = s.end() - end;
                s.base = end;
                kept.push(s);
            }
        }
        inner.shared = kept;
    }

    /// mremap moved a shared mapping: follow it so the eventual
    /// flush writes the grown cache, not the old address. apt's
    /// DynamicMMap grows pkgcache.bin by ftruncate + mremap.
    pub fn remap_shared(&mut self, old: u64, new: u64, new_len: u64) {
        let mut inner = self.inner.borrow_mut();
        for s in inner.shared.iter_mut() {
            if s.base == old {
                s.base = new;
                s.len = new_len;
                s.synced.resize(new_len as usize, 0);
            }
        }
    }

    /// Remove [addr, addr+size), trimming or splitting regions that
    /// only partly overlap. The previous retain() kept partially
    /// overlapped regions whole, so unmapped pages stayed readable
    /// and later mappings at the same address inherited stale data.
    pub fn unmap(&mut self, addr: u64, size: u64) {
        if size == 0 {
            return;
        }
        {
            let mut inner = self.inner.borrow_mut();
            inner.cache = [(0, 0, 0); 8];
        }
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size), PAGE_SIZE);
        let mut inner = self.inner.borrow_mut();
        inner.generation += 1;
        Self::set_exec_range(&mut inner, start, end, false);
        let overlapping: Vec<u64> = inner
            .regions
            .iter()
            .filter(|(_, r)| r.base < end && r.end() > start)
            .map(|(&b, _)| b)
            .collect();
        for b in overlapping {
            let mut region = inner.regions.remove(&b).unwrap();
            if region.base < start && region.end() <= end {
                // Head survives only: truncate in place, no copy
                // (ld.so munmaps the reservation head/tail around
                // every library; copying the surviving text each
                // time was pure spawn overhead).
                let keep = (start - region.base) as usize;
                region.data.truncate(keep.min(region.data.len()));
                region.len = start - region.base;
                inner.regions.insert(region.base, region);
            } else if region.base >= start && region.end() > end {
                // Tail survives only: drop the head in place.
                let skip = (end - region.base) as usize;
                if skip < region.data.len() {
                    region.data.drain(..skip);
                } else {
                    region.data.clear();
                }
                region.len = region.end() - end;
                region.base = end;
                inner.regions.insert(end, region);
            } else {
                if region.base < start {
                    let keep = (start - region.base) as usize;
                    inner.regions.insert(
                        region.base,
                        Region {
                            base: region.base,
                            len: start - region.base,
                            data: region.data[..keep.min(region.data.len())].to_vec(),
                            prot: region.prot,
                        },
                    );
                }
                if region.end() > end {
                    let skip = (end - region.base) as usize;
                    inner.regions.insert(
                        end,
                        Region {
                            base: end,
                            len: region.end() - end,
                            data: if skip < region.data.len() {
                                region.data[skip..].to_vec()
                            } else {
                                Vec::new()
                            },
                            prot: region.prot,
                        },
                    );
                }
            }
        }
    }

    pub fn protect(&mut self, addr: u64, size: u64, prot: Prot) {
        let start = align_down(addr, PAGE_SIZE);
        let end = align_up(addr.saturating_add(size), PAGE_SIZE);
        let mut inner = self.inner.borrow_mut();
        inner.generation += 1;
        Self::set_exec_range(&mut inner, start, end, prot.exec);
        for r in inner.regions.values_mut() {
            if r.base < end && r.end() > start {
                r.prot = prot;
            }
        }
    }

    pub fn write_bytes(&mut self, addr: u64, src: &[u8]) -> Result<(), MemError> {
        if src.is_empty() {
            return Ok(());
        }
        let end = addr
            .checked_add(src.len() as u64)
            .ok_or(MemError::Overflow)?;
        let mut inner = self.inner.borrow_mut();
        if let Some((&base, reg)) = inner.regions.range_mut(..=addr).next_back() {
            if end <= reg.end() {
                let ptr_before = reg.data.as_ptr();
                let off = (addr - base) as usize;
                // Append without pre-zeroing: resize(off+len, 0)
                // zero-filled the whole segment and then the copy
                // overwrote it (libc text paid both per spawn).
                if off >= reg.data.len() {
                    reg.data.resize(off, 0);
                    reg.data.extend_from_slice(src);
                } else if off + src.len() <= reg.data.len() {
                    reg.data[off..off + src.len()].copy_from_slice(src);
                } else {
                    let exist = reg.data.len() - off;
                    reg.data[off..].copy_from_slice(&src[..exist]);
                    reg.data.extend_from_slice(&src[exist..]);
                }
                // A resize above may have moved the backing store
                // the scalar cache pointer aimed into.
                let moved = reg.data.as_ptr() != ptr_before;
                inner.cache = [(0, 0, 0); 8];
                if moved {
                    inner.generation += 1;
                }
                Self::mark_code_write(&mut inner, addr, src.len() as u64);
                return Ok(());
            }
        }
        Err(MemError::Unmapped(addr))
    }

    /// Load `len` file bytes at `offset` directly into the region
    /// at `addr`, returning bytes read (short at EOF; the rest of
    /// the mapping stays the zero tail). File-backed mmap used to
    /// read into a zeroed Vec and copy it in -- two extra passes
    /// over libc's text segment on every spawn.
    pub fn write_from_file(
        &mut self,
        addr: u64,
        file: &File,
        offset: u64,
        len: usize,
    ) -> Result<usize, MemError> {
        let end = addr.checked_add(len as u64).ok_or(MemError::Overflow)?;
        let mut inner = self.inner.borrow_mut();
        let Some((&base, reg)) = inner.regions.range_mut(..=addr).next_back() else {
            return Err(MemError::Unmapped(addr));
        };
        if end > reg.end() {
            return Err(MemError::Unmapped(addr));
        }
        let off = (addr - base) as usize;
        let orig_len = reg.data.len();
        if off + len <= orig_len {
            // Backing store already covers the range (preserved
            // bytes may live past it): read in place, zero the
            // short-read tail inside the mapping.
            let mut done = 0usize;
            while done < len {
                match file.read_at(&mut reg.data[off + done..off + len], offset + done as u64) {
                    Ok(0) => break,
                    Ok(n) => done += n,
                    Err(_) => return Err(MemError::Unmapped(addr)),
                }
            }
            reg.data[off + done..off + len].fill(0);
            inner.cache = [(0, 0, 0); 8];
            inner.generation += 1;
            Self::mark_code_write(&mut inner, addr, done as u64);
            return Ok(done);
        }
        if off > orig_len {
            reg.data.resize(off, 0);
        }
        reg.data.reserve(len);
        // SAFETY: capacity for off+len is reserved; we set the
        // length, fill via read_at, then truncate to the bytes
        // actually read (zeroing nothing) before any other code
        // can observe the uninitialized tail. On error the
        // original length is restored the same way.
        let mut done = 0usize;
        let result = unsafe {
            reg.data.set_len(off + len);
            let dst = &mut reg.data[off..off + len];
            loop {
                if done >= len {
                    break Ok(done);
                }
                match file.read_at(&mut dst[done..], offset + done as u64) {
                    Ok(0) => break Ok(done),
                    Ok(n) => done += n,
                    Err(e) => break Err(e),
                }
            }
        };
        match result {
            Ok(n) => {
                reg.data.truncate(off + n);
                inner.cache = [(0, 0, 0); 8];
                inner.generation += 1;
                Self::mark_code_write(&mut inner, addr, n as u64);
                Ok(n)
            }
            Err(_) => {
                reg.data.truncate(orig_len);
                Err(MemError::Unmapped(addr))
            }
        }
    }

    pub fn read_bytes(&self, addr: u64, len: usize) -> Result<Vec<u8>, MemError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let end = addr.checked_add(len as u64).ok_or(MemError::Overflow)?;
        let inner = self.inner.borrow();
        if let Some((&base, reg)) = inner.regions.range(..=addr).next_back() {
            if end <= reg.end() {
                let ptr_before = reg.data.as_ptr();
                let off = (addr - base) as usize;
                let mut out = vec![0u8; len];
                if off < reg.data.len() {
                    let n = len.min(reg.data.len() - off);
                    out[..n].copy_from_slice(&reg.data[off..off + n]);
                }
                return Ok(out);
            }
        }
        Err(MemError::Unmapped(addr))
    }

    /// Base of the region containing [addr, end), via the
    /// last-hit cache when possible.
    fn cache_slot(addr: u64) -> usize {
        ((addr >> 12) & 7) as usize
    }

    fn region_base(inner: &mut Inner, addr: u64, end: u64) -> Option<u64> {
        let (base, cache_end, _) = inner.cache[Self::cache_slot(addr)];
        if cache_end != 0 && addr >= base && end <= cache_end {
            return Some(base);
        }
        let (&base, reg) = inner.regions.range(..=addr).next_back()?;
        if end > reg.end() {
            return None;
        }
        // The raw-pointer fast path may only cover backed bytes;
        // accesses into the untouched zero tail take the slow
        // path, which zero-fills reads and materializes writes.
        let slot = Self::cache_slot(addr);
        inner.cache[slot] = (
            base,
            base + reg.data.len() as u64,
            reg.data.as_ptr() as usize,
        );
        Some(base)
    }

    // Scalar accesses are the interpreter hot path (every
    // instruction fetch, load and store): no allocation, cached
    // region lookup. The old versions allocated a Vec per access
    // through read_bytes/write_bytes.
    fn read_scalar<const N: usize>(&self, addr: u64) -> Result<[u8; N], MemError> {
        let end = addr.checked_add(N as u64).ok_or(MemError::Overflow)?;
        {
            let inner = self.inner.borrow();
            let (cache_base, cache_end, cache_ptr) = inner.cache[Self::cache_slot(addr)];
            if cache_ptr != 0 && addr >= cache_base && end <= cache_end {
                let off = (addr - cache_base) as usize;
                let mut out = [0u8; N];
                // SAFETY: cache_ptr points into the cached region's
                // data; mapping changes invalidate it before the
                // data can move or be freed, and the RefCell borrow
                // excludes a concurrent mapping change.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (cache_ptr as *const u8).add(off),
                        out.as_mut_ptr(),
                        N,
                    );
                }
                return Ok(out);
            }
        }
        let mut inner = self.inner.borrow_mut();
        let base = Self::region_base(&mut inner, addr, end).ok_or(MemError::Unmapped(addr))?;
        let off = (addr - base) as usize;
        let reg = inner.regions.get(&base).ok_or(MemError::Unmapped(addr))?;
        let mut out = [0u8; N];
        if off < reg.data.len() {
            let n = N.min(reg.data.len() - off);
            out[..n].copy_from_slice(&reg.data[off..off + n]);
        }
        Ok(out)
    }

    fn write_scalar<const N: usize>(&mut self, addr: u64, bytes: [u8; N]) -> Result<(), MemError> {
        let end = addr.checked_add(N as u64).ok_or(MemError::Overflow)?;
        {
            // One borrow_mut for the copy and the code-write mark:
            // stores are the DBT hot path and the second borrow
            // (mark_scalar_code_write) showed up per store. The
            // 8-entry region cache slot is read from that borrow.
            let mut inner = self.inner.borrow_mut();
            let (cache_base, cache_end, cache_ptr) = inner.cache[Self::cache_slot(addr)];
            if cache_ptr != 0 && addr >= cache_base && end <= cache_end {
                let off = (addr - cache_base) as usize;
                // SAFETY: as in read_scalar; &mut self plus the
                // borrow exclude any other access to the region.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        (cache_ptr as *mut u8).add(off),
                        N,
                    );
                }
                Self::mark_scalar_code_write(&mut inner, addr, N as u64);
                return Ok(());
            }
        }
        let mut inner = self.inner.borrow_mut();
        let base = Self::region_base(&mut inner, addr, end).ok_or(MemError::Unmapped(addr))?;
        let off = (addr - base) as usize;
        let reg = inner
            .regions
            .get_mut(&base)
            .ok_or(MemError::Unmapped(addr))?;
        if off + N > reg.data.len() {
            reg.data.resize(off + N, 0);
        }
        reg.data[off..off + N].copy_from_slice(&bytes);
        inner.cache = [(0, 0, 0); 8];
        inner.generation += 1;
        Self::mark_code_write(&mut inner, addr, N as u64);
        Ok(())
    }

    fn mark_scalar_code_write(inner: &mut Inner, addr: u64, len: u64) {
        if inner.exec_ranges.is_empty() {
            return;
        }
        let page = addr & !(PAGE_SIZE - 1);
        if page != inner.write_page {
            inner.write_page = page;
            inner.write_page_exec = Self::is_exec(inner, page);
        }
        if inner.write_page_exec {
            if inner.dirty_exec_pages.last() != Some(&page) {
                inner.dirty_exec_pages.push(page);
            }
        }
        // A scalar access can straddle into the next page.
        if addr + len > page + PAGE_SIZE {
            Self::mark_code_write(inner, page + PAGE_SIZE, addr + len - page - PAGE_SIZE);
        }
    }

    pub fn read_u8(&self, addr: u64) -> Result<u8, MemError> {
        Ok(self.read_scalar::<1>(addr)?[0])
    }
    pub fn read_u16(&self, addr: u64) -> Result<u16, MemError> {
        Ok(u16::from_le_bytes(self.read_scalar(addr)?))
    }
    pub fn read_u32(&self, addr: u64) -> Result<u32, MemError> {
        Ok(u32::from_le_bytes(self.read_scalar(addr)?))
    }
    pub fn read_u64(&self, addr: u64) -> Result<u64, MemError> {
        Ok(u64::from_le_bytes(self.read_scalar(addr)?))
    }
    pub fn write_u8(&mut self, addr: u64, v: u8) -> Result<(), MemError> {
        self.write_scalar(addr, [v])
    }
    pub fn write_u16(&mut self, addr: u64, v: u16) -> Result<(), MemError> {
        self.write_scalar(addr, v.to_le_bytes())
    }
    pub fn write_u32(&mut self, addr: u64, v: u32) -> Result<(), MemError> {
        self.write_scalar(addr, v.to_le_bytes())
    }
    pub fn write_u64(&mut self, addr: u64, v: u64) -> Result<(), MemError> {
        self.write_scalar(addr, v.to_le_bytes())
    }

    /// Do the little-endian words at `addr` equal `words`? One
    /// region lookup + slice compare; DBT shared-pool adoption
    /// validates every adopted block this way. Bytes past the
    /// backed data are the zero tail.
    pub fn words_equal(&self, addr: u64, words: &[u32]) -> Result<bool, MemError> {
        let len = (words.len() as u64) * 4;
        let end = addr.checked_add(len).ok_or(MemError::Overflow)?;
        let inner = self.inner.borrow();
        let (cache_base, cache_end, cache_ptr) = inner.cache[Self::cache_slot(addr)];
        if cache_ptr != 0 && addr >= cache_base && end <= cache_end {
            let off = (addr - cache_base) as usize;
            // SAFETY: as in read_scalar.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (cache_ptr as *const u8).add(off),
                    len as usize,
                )
            };
            return Ok(bytes
                .chunks_exact(4)
                .zip(words)
                .all(|(b, w)| u32::from_le_bytes(b.try_into().unwrap()) == *w));
        }
        drop(inner);
        let mut inner = self.inner.borrow_mut();
        let base = Self::region_base(&mut inner, addr, end).ok_or(MemError::Unmapped(addr))?;
        let off = (addr - base) as usize;
        let reg = inner.regions.get(&base).ok_or(MemError::Unmapped(addr))?;
        for (i, w) in words.iter().enumerate() {
            let at = off + i * 4;
            let got = if at + 4 <= reg.data.len() {
                u32::from_le_bytes(reg.data[at..at + 4].try_into().unwrap())
            } else if at >= reg.data.len() {
                0
            } else {
                let mut b = [0u8; 4];
                b[..reg.data.len() - at].copy_from_slice(&reg.data[at..]);
                u32::from_le_bytes(b)
            };
            if got != *w {
                return Ok(false);
            }
        }
        Ok(true)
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

#[cfg(test)]
mod shared_mapping_tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn temp_file(tag: &str, initial: &[u8]) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!(
            "aixodia-shared-{}-{tag}",
            std::process::id()
        ));
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        f.write_all(initial).unwrap();
        (path, f)
    }

    fn slurp(path: &std::path::Path) -> Vec<u8> {
        let mut f = File::open(path).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        buf
    }

    #[test]
    fn shared_writes_flush_on_msync_and_munmap() {
        // apt's pkgcache pattern: mmap MAP_SHARED over a zeroed
        // file, write the cache, msync, munmap. The bytes must be
        // in the file afterwards or the next apt run regenerates.
        let (path, file) = temp_file("msync", &[0u8; 8192]);
        let mut mem = GuestMemory::new();
        let addr = mem.map_anon(8192, Prot::RW);
        mem.add_shared(addr, 8192, file, 0);
        mem.write_bytes(addr, b"pkgcache-header").unwrap();
        mem.write_bytes(addr + 4096, b"second-page").unwrap();
        mem.flush_shared(addr, 8192);
        let on_disk = slurp(&path);
        assert_eq!(&on_disk[..15], b"pkgcache-header");
        assert_eq!(&on_disk[4096..4107], b"second-page");
        // A later write flushed by munmap-style removal.
        mem.write_bytes(addr, b"updated").unwrap();
        mem.remove_shared(addr, 8192);
        mem.unmap(addr, 8192);
        assert_eq!(&slurp(&path)[..7], b"updated");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn shared_mapping_follows_mremap_growth() {
        let (path, file) = temp_file("mremap", &[0u8; 16384]);
        let mut mem = GuestMemory::new();
        let addr = mem.map_anon(4096, Prot::RW);
        mem.add_shared(addr, 4096, file, 0);
        mem.write_bytes(addr, b"before-grow").unwrap();
        // mremap move as syscall.rs does it: copy, unmap old.
        let data = mem.read_bytes(addr, 4096).unwrap();
        let new = mem.map_anon(16384, Prot::RW);
        mem.write_bytes(new, &data).unwrap();
        mem.remap_shared(addr, new, 16384);
        mem.unmap(addr, 4096);
        mem.write_bytes(new + 8192, b"grown-tail").unwrap();
        mem.flush_all_shared();
        let on_disk = slurp(&path);
        assert_eq!(&on_disk[..11], b"before-grow");
        assert_eq!(&on_disk[8192..8202], b"grown-tail");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn mmap_hint_honoured_and_reservation_is_sparse() {
        // Go's arena allocator: mmap a 64 MiB PROT_NONE hint,
        // munmap anything that is not the hinted address. The
        // hint must be honoured when free, and the reservation
        // must read as zeros / accept writes after mprotect
        // without backing the whole range up front.
        let mut mem = GuestMemory::new();
        let hint = 0x40_0000_0000u64;
        let addr = mem.map_hint(hint, 64 << 20, Prot::from_linux(0)).unwrap();
        assert_eq!(addr, hint);
        // Overlapping hint cannot be honoured.
        assert!(mem.map_hint(hint, 4096, Prot::RW).is_none());
        assert!(mem.map_hint(hint + 1, 4096, Prot::RW).is_none());
        // Untouched tail reads as zeros, writes materialize.
        assert_eq!(mem.read_u64(hint + (32 << 20)).unwrap(), 0);
        mem.protect(hint, 64 << 20, Prot::RW);
        mem.write_u64(hint + (32 << 20), 0xDEAD_BEEF).unwrap();
        assert_eq!(mem.read_u64(hint + (32 << 20)).unwrap(), 0xDEAD_BEEF);
        assert_eq!(mem.read_u64(hint).unwrap(), 0);
        // Bump allocator never lands inside the reservation.
        let anon = mem.map_anon(4096, Prot::RW);
        assert!(anon < hint || anon >= hint + (64 << 20));
        // Partial unmap of the sparse tail keeps the rest.
        mem.unmap(hint + (48 << 20), 16 << 20);
        assert_eq!(mem.read_u64(hint + (32 << 20)).unwrap(), 0xDEAD_BEEF);
        assert!(mem.read_u64(hint + (48 << 20)).is_err());
    }

    #[test]
    fn map_fixed_carve_zeroes_inside_preserves_outside() {
        // ld.so pattern: reserve, carve segments with MAP_FIXED,
        // munmap head/tail. Inside must read zero (no stale
        // bytes), outside must survive, and a later carve over
        // backed data must not resurrect it.
        let mut mem = GuestMemory::new();
        let base = 0x70_0000_0000u64;
        mem.map_fixed(base, 0x4000, Prot::from_linux(0));
        mem.protect(base, 0x4000, Prot::RW);
        mem.write_bytes(base, &[0xAA; 0x4000]).unwrap();
        mem.map_fixed(base + 0x1000, 0x2000, Prot::RX);
        assert_eq!(mem.read_u8(base).unwrap(), 0xAA);
        assert_eq!(mem.read_u8(base + 0x1000).unwrap(), 0);
        assert_eq!(mem.read_u8(base + 0x2FFF).unwrap(), 0);
        assert_eq!(mem.read_u8(base + 0x3000).unwrap(), 0xAA);
        mem.write_bytes(base + 0x1000, b"text").unwrap();
        mem.unmap(base, 0x1000);
        mem.unmap(base + 0x3000, 0x1000);
        assert_eq!(&mem.read_bytes(base + 0x1000, 4).unwrap(), b"text");
        assert!(mem.read_u8(base).is_err());
        assert!(mem.read_u8(base + 0x3000).is_err());
    }

    #[test]
    fn write_from_file_loads_and_zero_tails() {
        let (path, file) = temp_file("load", b"0123456789");
        let mut mem = GuestMemory::new();
        let addr = mem.map_anon(4096, Prot::RX);
        // Short read at EOF: rest of mapping is the zero tail.
        let n = mem.write_from_file(addr, &file, 4, 4096).unwrap();
        assert_eq!(n, 6);
        assert_eq!(&mem.read_bytes(addr, 6).unwrap(), b"456789");
        assert_eq!(mem.read_u8(addr + 100).unwrap(), 0);
        // Reload over backed data with a shorter file range:
        // bytes past the read inside the load range zero out,
        // preserved bytes past the range survive.
        mem.write_bytes(addr + 200, b"keep").unwrap();
        let n = mem.write_from_file(addr, &file, 0, 100).unwrap();
        assert_eq!(n, 10);
        assert_eq!(&mem.read_bytes(addr, 10).unwrap(), b"0123456789");
        assert_eq!(mem.read_u8(addr + 50).unwrap(), 0);
        assert_eq!(&mem.read_bytes(addr + 200, 4).unwrap(), b"keep");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn shared_offset_is_honoured() {
        let (path, file) = temp_file("offset", &[b'.'; 8192]);
        let mut mem = GuestMemory::new();
        let addr = mem.map_anon(4096, Prot::RW);
        mem.add_shared(addr, 4096, file, 4096);
        mem.write_bytes(addr, b"at-offset").unwrap();
        mem.flush_all_shared();
        let on_disk = slurp(&path);
        assert_eq!(&on_disk[..4096], &[b'.'; 4096][..]);
        assert_eq!(&on_disk[4096..4105], b"at-offset");
        let _ = std::fs::remove_file(path);
    }
}
