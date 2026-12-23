# aixodia-runtime: terminal ที่ใช้ได้จริง (TTY / termios / winsize / signal / fork)

## สถานะปัจจุบัน (ตรวจจากโค้ดจริง)

| จุด | ไฟล์ | ปัญหา |
|---|---|---|
| `SYS_IOCTL` | `src/syscall.rs:39` | `if is_tty { 0 } else { ENOTTY }` — ไม่ parse request, ไม่มี `TIOCGWINSZ`/`TIOCSWINSZ`/`TCGETS`/`TCSETS` |
| `SYS_RT_SIGACTION`, `SYS_RT_SIGPROCMASK` | `src/syscall.rs:15,16` | ตอบ 0 เปล่า ไม่เก็บอะไร → `Ctrl-C` ไม่มีผล |
| stdin | `src/vfs.rs:88-100` | byte buffer ตรง ๆ ไม่มี line discipline → ไม่มี echo / canonical / `^C` |
| ตาราง syscall | `src/syscall.rs` | ไม่มี `SYS_FORK`, `SYS_CLONE`, `SYS_EXECVE`, `SYS_WAIT4` → shell spawn child ไม่ได้ |
| `nativeRunElf` | `src/jni.rs:106`, `src/runtime.rs:48` | เรียก `load_elf` ทับทุกครั้ง → shell ตัวก่อนถูกทิ้ง |

ผลกับแอป: พิมพ์ได้แต่ prompt ไม่ตอบต่อเนื่องเต็มรูปแบบ, `vim`/`less` ใช้ไม่ได้, resize ไม่ถึง shell, `Ctrl-C` ไม่หยุดงาน

## แผน (6 ขั้น เรียงตามลำดับพึ่งพา)

### ขั้น 1 — TTY state ใน Vfs (ฐานราก)
- เพิ่ม `struct TtyState { termios_lflag: u32, winsize: (u16,u16), fg_pgrp: i32, input_queue: VecDeque<u8> }` ใน `vfs.rs`
- default ของ Linux: `termios_lflag = ISIG | ICANON | ECHO` (`0o1 | 0o2 | 0o10`)
- `write_stdin` ป้อนผ่าน state นี้แทน direct buffer
- เกณฑ์ผ่าน: unit test สร้าง Vfs → เซ็ต state → read คืนค่าตรง

### ขั้น 2 — line discipline (echo + canonical + ISIG)
- เพิ่ม `src/tty.rs`: `feed_input(bytes, out: &mut Vec<u8>) -> Option<i32 /*signal*/>`
  - `ICRNL`: `\r` → `\n`
  - echo กลับถ้า `ECHO`
  - canonical: ปล่อย read เฉพาะบรรทัดที่ครบ (เจอ `\n`)
  - `ISIG`: `^C` → `SIGINT`, `^\` → `SIGQUIT`, `^Z` → `SIGTSTP`
- `Vfs::read(fd=0)` คืนเฉพาะบรรทัดที่สมบูรณ์ (ไม่มี → 0)
- เกณฑ์ผ่าน: ป้อน `"ls\r"` → echo `ls\r\n`, read คืน `"ls\n"`; ป้อน `"\x03"` → `Some(SIGINT)`, ไม่ echo

### ขั้น 3 — ioctl จริง
- `TCGETS` (0x5401): เขียน `struct termios` (60 bytes, aarch64) ลง guest memory
- `TCSETS`/`TCSETSW` (0x5403/0x5404): อ่านจาก guest, เก็บใน `TtyState`
- `TIOCGWINSZ` (0x5413): เขียน `winsize { rows, cols, xpixel, ypixel }`
- `TIOCSWINSZ` (0x5414): เก็บ + ตั้ง pending `SIGWINCH`
- เกณฑ์ผ่าน: unit test round-trip winsize; termios 60 bytes และ lflag อยู่ offset ที่ถูก

### ขั้น 4 — signal ขั้นต่ำ (พอสำหรับ Ctrl-C)
- `Runtime` เก็บ `Vec<(sig, handler, mask)>`; `RT_SIGACTION` บันทึก, `RT_SIGPROCMASK` บันทึก mask
- `tty::feed_input` คืน signal → `Runtime::run` ส่งเข้า guest:
  - handler ≠ 0 → push `sig` ลง stack, pc ไป handler
  - `SIG_DFL` → process exit
- เกณฑ์ผ่าน: ป้อน `^C` แล้ว guest เห็น `SIGINT` (test ELF ตรวจ)

### ขั้น 5 — fork/exec/exit ขั้นต่ำ (shell ต้อง spawn)
- `SYS_CLONE` (220): สำเนา `Cpu + GuestMemory + fd table` เป็น process ใหม่; parent ได้ pid, child ได้ 0
- `SYS_EXECVE` (221): `load_elf` ทับ current process (argv/envp ใหม่)
- `SYS_WAIT4` (260): คืน exit status ของ child ที่ตายแล้ว
- เกณฑ์ผ่าน: shell script รัน `/bin/echo hi` ผ่าน fork/exec ได้ output `hi`

### ขั้น 6 — JNI/แอปฝั่ง Kotlin
- `nativeWriteStdin` ป้อนผ่าน `tty::feed_input` (ไม่ใช่ raw buffer)
- `nativeRunElf` คง handle ของ shell (ไม่ load ทับ), คืน pending signal ให้ Kotlin
- `LocalTerminalBackend`: ใช้ `nativeWriteStdin` + ส่ง signal ต่อ slice
- เกณฑ์ผ่าน: `assembleDebug` ผ่าน + ทดสอบ manual interactive shell บนอุปกรณ์

## Commit plan
- branch: `runtime-tty`
- commit ละขั้น (1 → 6) พร้อม unit test ของขั้นนั้น
- **ข้อกำหนดเบื้องต้น:** `/root/aixodia-runtime` ยังไม่มี `.git` → bootstrap repo ก่อน (init + initial commit ของโค้ดปัจจุบัน) เพื่อให้ commit/push มีความหมาย
- verify: `cargo test` ผ่านทุกขั้น, ขั้น 6 เพิ่ม `./gradlew :app:assembleDebug` บน fr5 หรือเครื่อง build

## หมายเหตุ
- ขั้น 1–2 เปลี่ยนพฤติกรรม stdin ของทุก guest program (ไม่ใช่แค่ terminal) → ต้องรัน regression test ของ `aixodia-run` กับ shell เดิมด้วย
- ระดับ ABI: `struct termios`/`winsize` ของ aarch64 Linux มีขนาด/offset ตายตัว; ต้องเขียนตาม `asm-generic/termbits.h` ให้ตรง ห้ามเดา
