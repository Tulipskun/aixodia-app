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
