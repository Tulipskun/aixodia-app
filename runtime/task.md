# aixodia-runtime: kernel simulation plan

## Current state

The runtime is an ARM64 interpreter plus a syscall layer (`vfs.rs`,
`syscall.rs`, `runtime.rs`). It can run simple binaries, a basic shell, and
some package-manager operations, but process, filesystem, and namespace state
are still mixed together. This is not yet a full user-space kernel comparable
to Appine.

Known blockers:

- `apt-get update` fails at `sqv` signature verification during the apt method
  fork/exec path, even though a later direct `sqv` run on the same files can
  pass. This points at process/file synchronization or inherited-fd semantics.
- Interactive shell behavior still needs a full regression pass with real
  Debian rootfs commands (`ls`, `cat`, pipes, redirection, signals).
- Missing kernel subsystems: mount table, namespaces, capabilities,
  credentials separation, `/proc`, `/sys`, complete socket/fs semantics, and
  container isolation.

## Target architecture

Introduce a `kernel` layer that owns per-process and per-namespace state
instead of spreading it through `Vfs` and syscall handlers.

- `KernelState`: process table, next pid, child/parent relationships, global
  signal and scheduling state.
- `Process`: CPU, memory, credentials, signal state, fd table, cwd/root,
  wait status, and namespace references.
- `FileTable`: open file descriptions with shared file offsets on `dup`/`fork`,
  `CLOEXEC` handling on `exec`, and proper close-on-last-reference behavior.
- `MountNamespace`: mount table and path resolution (`/`, `/proc`, `/sys`,
  bind mounts, read-only flags).
- `Credentials`: real/effective/saved uid/gid, supplementary groups, and
  capability masks.
- `SocketLayer`: socket state owned by the process, with correct sockaddr
  family handling and blocking readiness.

## Steps

### Step 1 — Freeze current behavior with regression fixtures
- Add a real-rootfs smoke script that runs against Debian 13 arm64:
  `ls /`, `ls -la /`, `cat`, pipes/redirection, `sh -c`, `apt-get update`.
- Keep the fixture opt-in (`AIXODIA_ROOTFS=...`) so normal `cargo test` stays
  fast.
- Record current failures: getaddrinfo, sqv verification, interactive shell.

### Step 2 — Extract `FileTable` from `Vfs`
- Move fd table, open-file descriptions, offsets, `CLOEXEC`, nonblocking flags,
  and directory cursors into `FileTable`.
- Make `fork` duplicate the descriptor table while sharing open-file offsets,
  matching POSIX.
- Add tests for `fork` offset sharing, independent offsets after `dup`, and
  `CLOEXEC` closing on `exec`.

### Step 3 — Fix apt/sqV process and file synchronization
- Trace temp-file creation, fork, exec, and read order around apt's `sqv`
  method.
- Verify inherited descriptors and pipe ordering: a child must not observe a
  partial file after the parent's write/close path completes.
- Reproduce with a minimal guest program that writes a temp file, forks,
  execs a reader, and checks byte-exact output.
- Acceptance: `apt-get update` completes with signed Debian repositories and
  installs a small package from the real rootfs.

### Step 4 — Separate `KernelState` and `Process`
- Move process table, parent/child relationships, wait queues, and pid
  allocation out of ad-hoc `Runtime` fields into `KernelState`.
- Keep one `Process` per guest pid; syscall handlers receive kernel + current
  process instead of mutating global `Vfs`.
- Acceptance: existing runtime tests pass; `fork`/`exec`/`wait4` still work.

### Step 5 — Credentials, signals, and wait semantics
- Store uid/euid/suid, gid/egid/sgid, and groups in `Process`.
- Implement credential-changing syscalls with permission checks rather than
  unconditional writes.
- Implement blocking `wait4`, signal masks, default/ignored handlers, and
  parent/child signal delivery.
- Acceptance: shell job control (`Ctrl-C`, background job, wait) and apt's
  sandbox credential switch pass tests.

### Step 6 — Mount table and namespaces
- Add `MountNamespace` with root, cwd, mount list, and bind/read-only flags.
- Route path resolution through the mount table.
- Implement basic `unshare`/`setns`/`mount`/`umount` for mount and pid
  namespaces with clear unsupported errors for namespaces not yet implemented.
- Add virtual `/proc` and `/sys` entries needed by Linux tools (`/proc/self`,
  `/proc/mounts`, `/proc/cpuinfo`, `/proc/stat` basics).
- Acceptance: chroot-like rootfs isolation, `mount` in a new namespace, and
  `/proc/self/exe` work.

### Step 7 — Sockets and network semantics
- Move socket state into the process kernel layer.
- Complete IPv4/IPv6 sockaddr conversion, `getsockname`/`getpeername`, listen
  and accept, nonblocking readiness, and UDP/TCP error mapping.
- Acceptance: DNS resolution, HTTP download, and apt's network methods work
  without glibc assertions.

### Step 8 — Terminal and Android integration stability
- Validate interactive dash/bash through the JNI/Android path with real typed
  commands (`ls`, `less`, `cat`, `Ctrl-C`, resize).
- Keep the terminal emulator independent from the kernel layer.
- Acceptance: no raw escape leakage, no hang on prompt, resize reaches guest.

### Step 9 — Container foundation
- Add namespace-aware process creation, mount isolation, simple cgroup-like
  process limits, and a minimal init/entry process model.
- Do not expose Docker compatibility until namespace, mount, and filesystem
  semantics pass tests.
- Acceptance: a guest binary can run in an isolated root with its own
  `/proc`, mounts, and process tree.

### Step 10 — Final verification and release
- Run `cargo test`, Kotlin unit tests, real-rootfs smoke script, and manual
  local terminal checks.
- Build release APK and verify signed artifact.
- Update README with exact supported kernel features and remaining limits.
