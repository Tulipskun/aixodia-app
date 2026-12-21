#!/usr/bin/env bash
# Rebuilds libaixodia_runtime.so from runtime/ into app/src/main/jniLibs.
#
# The .so used to be a prebuilt binary copied in by hand, so the source and the
# binary could drift apart with nothing to catch it. The Android build now runs
# this script (see app/build.gradle.kts, task buildRustRuntime), which makes the
# shipped .so a build product of the checked-in Rust.
#
# Needs: rustup target add aarch64-linux-android, cargo-ndk, and an NDK
# (ANDROID_NDK_HOME, or an ndk/ directory under ANDROID_HOME).
set -euo pipefail

cd "$(dirname "$0")/.."

out="app/src/main/jniLibs/arm64-v8a"
mkdir -p "$out"

if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "cargo-ndk is required: cargo install cargo-ndk" >&2
  exit 1
fi

if [ -z "${ANDROID_NDK_HOME:-}" ] && [ -z "${NDK_HOME:-}" ]; then
  if [ -n "${ANDROID_HOME:-}" ] && [ -d "$ANDROID_HOME/ndk" ]; then
    ANDROID_NDK_HOME="$(find "$ANDROID_HOME/ndk" -maxdepth 1 -mindepth 1 -type d | sort -V | tail -1)"
    export ANDROID_NDK_HOME
  else
    echo "set ANDROID_NDK_HOME (or ANDROID_HOME with an ndk/ directory)" >&2
    exit 1
  fi
fi

# cargo-ndk resolves Cargo.toml from the current directory (not from
# --manifest-path) and appends the ABI name to -o itself: pointing it at
# jniLibs/arm64-v8a produced jniLibs/arm64-v8a/arm64-v8a/. It is given jniLibs/
# and writes arm64-v8a/ inside it.
libs_abs="$(cd "$out/.." && pwd)"
(cd runtime && cargo ndk -t arm64-v8a -o "$libs_abs" build --release)
ls -l "$out/libaixodia_runtime.so"
