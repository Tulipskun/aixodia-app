#![cfg(target_os = "android")]
use crate::runtime::{RunResult, Runtime};
use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
type JEnv = *mut *const *const c_void;
type JObj = *mut c_void;
type JStr = *mut c_void;
type JBytes = *mut c_void;
unsafe fn jstr(env: JEnv, s: JStr) -> String {
    if s.is_null() {
        return String::new();
    }
    let t = *env;
    let get: extern "C" fn(JEnv, JStr, *mut u8) -> *const c_char = std::mem::transmute(*t.add(169));
    let rel: extern "C" fn(JEnv, JStr, *const c_char) = std::mem::transmute(*t.add(170));
    let p = get(env, s, std::ptr::null_mut());
    if p.is_null() {
        return String::new();
    }
    let out = CStr::from_ptr(p).to_string_lossy().into_owned();
    rel(env, s, p);
    out
}
unsafe fn to_jbytes(env: JEnv, data: &[u8]) -> JBytes {
    let t = *env;
    let new_fn: extern "C" fn(JEnv, i32) -> JBytes = std::mem::transmute(*t.add(176));
    let set_fn: extern "C" fn(JEnv, JBytes, i32, i32, *const i8) = std::mem::transmute(*t.add(208));
    let arr = new_fn(env, data.len() as i32);
    if !arr.is_null() && !data.is_empty() {
        set_fn(env, arr, 0, data.len() as i32, data.as_ptr() as *const i8);
    }
    arr
}
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeCreate(
    env: JEnv,
    _: JObj,
    rootfs: JStr,
) -> i64 {
    let root = unsafe { jstr(env, rootfs) };
    Box::into_raw(Box::new(Arc::new(Mutex::new(Runtime::new(PathBuf::from(
        root,
    )))))) as i64
}
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeDestroy(
    _: JEnv,
    _: JObj,
    h: i64,
) {
    if h != 0 {
        unsafe {
            drop(Box::from_raw(h as *mut Arc<Mutex<Runtime>>));
        }
    }
}
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeDrainStdout(
    env: JEnv,
    _: JObj,
    h: i64,
) -> JBytes {
    let mut out = Vec::new();
    if h != 0 {
        let rt = unsafe { &*(h as *const Arc<Mutex<Runtime>>) };
        if let Ok(mut g) = rt.lock() {
            out.append(&mut g.proc.vfs.stdout_buf);
            out.append(&mut g.proc.vfs.stderr_buf);
        }
    }
    unsafe { to_jbytes(env, &out) }
}
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeRunElf(
    env: JEnv,
    _: JObj,
    h: i64,
    path: JStr,
    max_steps: i32,
) -> i32 {
    if h == 0 {
        return -1;
    }
    let p = unsafe { jstr(env, path) };
    let rt = unsafe { &*(h as *const Arc<Mutex<Runtime>>) };
    let Ok(mut g) = rt.lock() else {
        return -2;
    };
    let host = g.proc.vfs.resolve(&p);
    let Ok(data) = std::fs::read(&host) else {
        return -3;
    };
    if let Err(e) = g.load_elf(
        &data,
        &[&p],
        &[
            "TERM=xterm-256color",
            "HOME=/root",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ],
    ) {
        g.proc
            .vfs
            .stderr_buf
            .extend_from_slice(format!("[aixodia load_elf error] {e:?}\n").as_bytes());
        return -4;
    }
    match g.run(max_steps.max(1) as usize) {
        RunResult::Exited(c) => c,
        RunResult::StepLimit => -5,
        RunResult::Fault(msg) => {
            g.proc
                .vfs
                .stderr_buf
                .extend_from_slice(format!("[aixodia fault] {msg}\n").as_bytes());
            -6
        }
    }
}

unsafe fn from_jbytes(env: JEnv, arr: JBytes) -> Vec<u8> {
    if arr.is_null() {
        return Vec::new();
    }
    let t = *env;
    let len_fn: extern "C" fn(JEnv, JBytes) -> i32 = std::mem::transmute(*t.add(171));
    let get_fn: extern "C" fn(JEnv, JBytes, i32, i32, *mut i8) = std::mem::transmute(*t.add(200));
    let len = len_fn(env, arr);
    if len <= 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; len as usize];
    get_fn(env, arr, 0, len, out.as_mut_ptr() as *mut i8);
    out
}
/// Feed input through the tty line discipline and resume the guest for
/// `max_steps`. Returns the guest exit code, -5 on step limit, -6 on fault,
/// mirroring nativeRunElf but without reloading the ELF.
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeRun(
    _env: JEnv,
    _: JObj,
    h: i64,
    max_steps: i32,
) -> i32 {
    if h == 0 {
        return -1;
    }
    let rt = unsafe { &*(h as *const Arc<Mutex<Runtime>>) };
    let Ok(mut g) = rt.lock() else {
        return -2;
    };
    match g.run(max_steps.max(1) as usize) {
        RunResult::Exited(c) => c,
        RunResult::StepLimit => -5,
        RunResult::Fault(msg) => {
            g.proc
                .vfs
                .stderr_buf
                .extend_from_slice(format!("[aixodia fault] {msg}\n").as_bytes());
            -6
        }
    }
}

/// Updates the guest winsize; a change queues SIGWINCH for delivery on the
/// next nativeRun slice.
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeSetWinsize(
    _env: JEnv,
    _: JObj,
    h: i64,
    cols: i32,
    rows: i32,
) {
    if h == 0 {
        return;
    }
    let rt = unsafe { &*(h as *const Arc<Mutex<Runtime>>) };
    if let Ok(mut g) = rt.lock() {
        g.proc.set_winsize(cols.max(0) as u16, rows.max(0) as u16);
    }
}

/// Returns the first signal the line discipline generated (0 = none);
/// signals stay queued in the runtime and are delivered by nativeRun.
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeWriteStdin(
    env: JEnv,
    _: JObj,
    h: i64,
    data: JBytes,
) -> i32 {
    if h == 0 || data.is_null() {
        return 0;
    }
    let bytes = unsafe { from_jbytes(env, data) };
    if bytes.is_empty() {
        return 0;
    }
    let rt = unsafe { &*(h as *const Arc<Mutex<Runtime>>) };
    if let Ok(mut g) = rt.lock() {
        return g.proc.vfs.write_stdin(&bytes).unwrap_or(0) as i32;
    }
    0
}

/// W^X probe + native DBT gate. The runtime reads AIXODIA_NATIVE once
/// per process (OnceLock), so this must run before the first guest
/// slice. If anonymous mmap cannot flip RW -> RX (SELinux/Play policy
/// on some devices), we refuse to arm the gate and tier-1 DBT keeps
/// running — the shell must never die because an optimization is
/// unavailable. If a device passes the 4 KiB probe but denies the
/// 4 MiB cache, runtime.rs disables the native tier fallibly and
/// tier-1 DBT keeps running.
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeSetNativeEnabled(
    _env: JEnv,
    _: JObj,
    enabled: u8,
) -> u8 {
    if enabled == 0 {
        std::env::remove_var("AIXODIA_NATIVE");
        return 0;
    }
    if !probe_wx() {
        std::env::remove_var("AIXODIA_NATIVE");
        return 0;
    }
    std::env::set_var("AIXODIA_NATIVE", "1");
    1
}

fn probe_wx() -> bool {
    extern "C" {
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            off: i64,
        ) -> *mut c_void;
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 2;
    const MAP_ANONYMOUS: i32 = 0x20;
    unsafe {
        let p = mmap(
            std::ptr::null_mut(),
            4096,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        );
        if p.is_null() || p as isize == -1 {
            return false;
        }
        // Write a return instruction pattern, then flip to RX: the exact
        // sequence the native code cache performs per page.
        std::ptr::write_bytes(p as *mut u8, 0xd6, 16);
        let ok = mprotect(p, 4096, PROT_READ | PROT_EXEC) == 0;
        munmap(p, 4096);
        ok
    }
}

/// Native DBT counters for the settings/status line.
#[no_mangle]
pub extern "C" fn Java_com_tulipskun_aixodia_local_LocalRuntime_nativeNativeStats(
    env: JEnv,
    _: JObj,
) -> JStr {
    let (segments, insns, misses, fallbacks, blocks) = crate::runtime::native_stats();
    let enabled = matches!(
        std::env::var("AIXODIA_NATIVE").as_deref(),
        Ok("1") | Ok("true")
    );
    let text = format!(
        "enabled={enabled} segments={segments} insns={insns} misses={misses} fallbacks={fallbacks} blocks={blocks}"
    );
    let c = std::ffi::CString::new(text).unwrap_or_default();
    unsafe {
        let t = *env;
        let new_str: extern "C" fn(JEnv, *const c_char) -> JStr =
            std::mem::transmute(*t.add(167));
        new_str(env, c.as_ptr())
    }
}
