# AIxodia

AIxodia is an Android control surface for `Tulipskun/aixodia-engine`: a native
terminal, remote screen, file browser, and a local Linux runtime, all without
root. There is no chat or AI-agent screen in the app.

## Screens

- **Engines** — the home screen. Lists the engines published for the signed-in
  account, their health and readings, and opens a pane on one engine.
- **Terminal** — one tab per shell over the engine's dedicated `/terminal`
  WebSocket. The app owns the VT/ANSI emulator (`TerminalEmulator` +
  `TerminalView`), scrollback, mouse reporting, resize, and input encoding.
  Shells live in tmux (`aix-<id>`) when tmux is available, so an engine restart
  can reattach. Output is replayed from a 4 MiB ring preceded by a reset and
  the saved terminal modes. A header search finds output across scrollback and
  the live page, tapping a URL in plain shell output opens it, multi-line
  commands ask for confirmation before sending, and text size is adjustable.
- **Screen** — remote desktop frames over the engine's `/screen` channel with
  touch/pointer input, keyboard bar, and reconnect handling.
- **Files** — browse, view, and upload files on the selected engine.
- **Local terminal** — runs unmodified aarch64 Linux binaries on the phone
  inside the app's own Rust runtime (`libaixodia_runtime.so`), including a TTY
  with line discipline, termios/winsize ioctls, signals, and clone/execve/wait4.
- **Settings** — engine address, connection options, direct-channel switching
  per engine, debug tools, and app update checks.

## Layout

```text
app/            Android client (Kotlin, Compose Material3, Room, OkHttp WS)
runtime/        Rust CPU + syscall engine that runs the on-device shell
scripts/        build-runtime.sh (build .so), release.sh (sign/publish)
```

### The on-device runtime

`runtime/` runs unmodified aarch64 Linux binaries inside the app process: an
ARM64 interpreter plus a Linux syscall layer. It is built as
`libaixodia_runtime.so` and loaded through JNI by `LocalRuntime.kt`.

The `.so` is **not committed**. `scripts/build-runtime.sh` builds it with
`cargo-ndk`, and Gradle runs that script before packaging, so the binary in an
APK matches the source in the same commit.

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/<version>"

bash scripts/build-runtime.sh
cargo test --manifest-path runtime/Cargo.toml
```

For Kotlin-only work without the Rust/NDK toolchain, pass
`-PaixodiaSkipRuntime` to reuse the existing `.so` in `jniLibs/`.

## Setup

1. Run the `Tulipskun/aixodia-engine` daemon. It serves the terminal, screen,
   files, and engine HTTP/WebSocket APIs.
2. Open the app and sign in with GitHub Device Flow. The app exchanges the
   GitHub token through the engine's auth endpoint and keeps only the engine's
   session token, sealed with the Android Keystore (`TokenCipher`).
3. Pick an engine from the Engines screen. A changed address can also be
   entered manually in Settings.

## Authentication

- GitHub Device Flow finds the engine published for the signed-in account and
  signs in to it.
- The GitHub token is sealed with the Android Keystore so a restart can
  re-find the engine and re-exchange it; it is never logged or sent anywhere
  except GitHub and the engine's auth endpoint.
- A single-use terminal ticket is requested over authenticated HTTP before
  each `/terminal` WebSocket attaches.

## Reconnecting

- A dropped terminal socket requests a fresh ticket and redraws from the
  engine's ring. While terminal tabs are open a foreground service keeps their
  WebSockets attached across app switches.
- A dropped screen socket reconnects with capped backoff; the screen pane
  releases its socket when left.
- Engine discovery refreshes the list and health status; the selected engine
  can be rechecked from the Engines screen.
- Closing a terminal tab sends `close`, so the shell and tmux slot are freed.

## Releasing

Every push to `main` runs `.github/workflows/release.yml`, which runs
`scripts/release.sh` on a GitHub runner. The script can also be run from the
Actions tab or locally with an Android SDK and `gh`.

In CI the signing key is checked out from the private `Tulipskun/aixodia-keys`
repo over a read-only deploy key (`secrets.AIXODIA_KEY_SSH_KEY`) and staged
before signing. The script refuses a dirty tree, pushes the current branch,
builds the release APK, verifies the signature, and updates the rolling
`latest` GitHub Release and `AIxodia-version.json`.

Neither the signing key nor its password is committed. The shared key and a
versionCode that moves forward on every build let an APK update over the
previous release with app data preserved.
