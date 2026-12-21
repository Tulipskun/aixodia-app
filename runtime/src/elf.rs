use crate::memory::{align_down, align_up, GuestMemory, Prot, PAGE_SIZE};

pub const EM_AARCH64: u16 = 183;
pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;
pub const ET_DYN: u16 = 3;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;

#[derive(Debug, Clone)]
pub struct LoadedImage {
    pub entry: u64,
    pub interp: Option<String>,
    pub phdr_addr: u64,
    pub phent: u16,
    pub phnum: u16,
    pub brk_base: u64,
    pub interp_base: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ElfError {
    TooShort,
    BadMagic,
    NotElf64Le,
    WrongArch(u16),
    BadBounds,
}

fn u16_le(b: &[u8], off: usize) -> Result<u16, ElfError> {
    let s = b.get(off..off + 2).ok_or(ElfError::TooShort)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], off: usize) -> Result<u32, ElfError> {
    let s = b.get(off..off + 4).ok_or(ElfError::TooShort)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_le(b: &[u8], off: usize) -> Result<u64, ElfError> {
    let s = b.get(off..off + 8).ok_or(ElfError::TooShort)?;
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}

pub fn load_elf64(
    mem: &mut GuestMemory,
    data: &[u8],
    pie_base: u64,
) -> Result<LoadedImage, ElfError> {
    if data.len() < 64 {
        return Err(ElfError::TooShort);
    }
    if &data[0..4] != b"\x7fELF" {
        return Err(ElfError::BadMagic);
    }
    if data[4] != 2 || data[5] != 1 {
        return Err(ElfError::NotElf64Le);
    }
    let e_type = u16_le(data, 16)?;
    let e_machine = u16_le(data, 18)?;
    if e_machine != EM_AARCH64 {
        return Err(ElfError::WrongArch(e_machine));
    }

    let e_entry = u64_le(data, 24)?;
    let e_phoff = u64_le(data, 32)? as usize;
    let e_phentsize = u16_le(data, 54)?;
    let e_phnum = u16_le(data, 56)?;

    let bias = if e_type == ET_DYN { pie_base } else { 0 };
    let mut interp = None;
    let mut phdr_addr = 0u64;
    let mut max_end = 0u64;

    for i in 0..e_phnum as usize {
        let off = e_phoff + i * e_phentsize as usize;
        if off + 56 > data.len() {
            return Err(ElfError::BadBounds);
        }
        let p_type = u32_le(data, off)?;
        let p_flags = u32_le(data, off + 4)?;
        let p_offset = u64_le(data, off + 8)? as usize;
        let p_vaddr = u64_le(data, off + 16)?;
        let p_filesz = u64_le(data, off + 32)? as usize;
        let p_memsz = u64_le(data, off + 40)?;

        match p_type {
            PT_PHDR => phdr_addr = bias + p_vaddr,
            PT_INTERP => {
                let s = data
                    .get(p_offset..p_offset + p_filesz)
                    .ok_or(ElfError::BadBounds)?;
                let nul = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                interp = Some(String::from_utf8_lossy(&s[..nul]).into_owned());
            }
            PT_LOAD if p_memsz > 0 => {
                let va = bias + p_vaddr;
                let seg_start = align_down(va, PAGE_SIZE);
                let seg_end = align_up(va + p_memsz, PAGE_SIZE);
                let prot = Prot::from_linux(p_flags as u64);
                mem.map_fixed(seg_start, seg_end - seg_start, prot);
                if p_filesz > 0 {
                    let src = data
                        .get(p_offset..p_offset + p_filesz)
                        .ok_or(ElfError::BadBounds)?;
                    mem.write_bytes(va, src).map_err(|_| ElfError::BadBounds)?;
                }
                if seg_end > max_end {
                    max_end = seg_end;
                }
            }
            _ => {}
        }
    }

    if max_end > 0 {
        mem.set_brk_base(max_end);
    }
    Ok(LoadedImage {
        entry: bias + e_entry,
        interp,
        phdr_addr,
        phent: e_phentsize,
        phnum: e_phnum,
        brk_base: align_up(max_end, PAGE_SIZE),
        interp_base: 0,
    })
}

pub fn build_stack(
    mem: &mut GuestMemory,
    image: &LoadedImage,
    argv: &[&str],
    envp: &[&str],
    random: &[u8; 16],
) -> u64 {
    let stack_size: u64 = 1024 * 1024;
    let stack_base: u64 = 0x007f_fff0_0000;
    mem.map_fixed(stack_base, stack_size, Prot::RW);
    let mut sp = stack_base + stack_size;

    sp -= 16;
    let rand_addr = sp;
    let _ = mem.write_bytes(rand_addr, random);

    let mut env_ptrs = Vec::with_capacity(envp.len());
    for e in envp.iter().rev() {
        let b = e.as_bytes();
        sp -= (b.len() + 1) as u64;
        let _ = mem.write_bytes(sp, b);
        let _ = mem.write_u8(sp + b.len() as u64, 0);
        env_ptrs.push(sp);
    }
    env_ptrs.reverse();

    let mut arg_ptrs = Vec::with_capacity(argv.len());
    for a in argv.iter().rev() {
        let b = a.as_bytes();
        sp -= (b.len() + 1) as u64;
        let _ = mem.write_bytes(sp, b);
        let _ = mem.write_u8(sp + b.len() as u64, 0);
        arg_ptrs.push(sp);
    }
    arg_ptrs.reverse();

    sp = align_down(sp, 16);

    let auxv: &[(u64, u64)] = &[
        (AT_PHDR, image.phdr_addr),
        (AT_PHENT, image.phent as u64),
        (AT_PHNUM, image.phnum as u64),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_BASE, image.interp_base),
        (AT_ENTRY, image.entry),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
        (AT_RANDOM, rand_addr),
        (AT_NULL, 0),
    ];

    let total_words = 1 + argv.len() + 1 + envp.len() + 1 + auxv.len() * 2;
    sp -= (total_words * 8) as u64;
    if sp % 16 != 0 {
        sp -= 8;
    }
    let top = sp;
    let mut cur = top;
    let mut push = |v: u64| {
        let _ = mem.write_u64(cur, v);
        cur += 8;
    };
    push(argv.len() as u64);
    for p in arg_ptrs {
        push(p);
    }
    push(0);
    for p in env_ptrs {
        push(p);
    }
    push(0);
    for &(k, v) in auxv {
        push(k);
        push(v);
    }
    top
}
