#!/usr/bin/env bash
# Real-rootfs regression smoke for the local terminal runtime
# (task.md Step 1): shell basics, then `apt-get update` against the
# signed Debian repositories, install the `hello` package, run it.
#
# Usage (from the repo root, on a machine with some CPU to spare --
# the interpreter is slow, apt takes minutes):
#
#   bash scripts/rootfs-smoke.sh              # basics + apt (default)
#   bash scripts/rootfs-smoke.sh --basic-only # shell basics only
#   bash scripts/rootfs-smoke.sh --apt        # same as default
#
# Prerequisites: bash, cargo/rustc (stable), timeout (coreutils),
# and -- only if the rootfs has to be downloaded -- curl or wget + tar.
# The apt stage needs network egress from the guest: direct, or via
# an HTTP proxy (see AIXODIA_APT_PROXY below).
#
# Environment:
#   AIXODIA_ROOTFS     Path to an extracted Debian 13 arm64 rootfs.
#                      Default: ~/workspace/aixodia-rootfs/debian13
#                      if it exists, else ./rootfs/debian13.
#                      If neither exists, the rootfs tarball is
#                      downloaded from this repo's GitHub release
#                      (rootfs-debian13) into ./rootfs/ and extracted.
#   AIXODIA_ROOTFS_URL Override the rootfs tarball URL.
#   AIXODIA_APT_PROXY  Passed to apt as Acquire::http::Proxy=<value>
#                      for machines whose egress needs a proxy.
#   AIXODIA_STEPS      Interpreter step cap per guest command
#                      (default 50000000000; apt needs a large cap).
#   AIXODIA_TIMEOUT    Wall-clock timeout per guest command, seconds
#                      (default 1800).
#
# Exit code: 0 only if every stage passes, 1 otherwise. Each stage
# prints "ok" or "FAIL" with the guest exit code; a stage also fails
# if aixodia-run reports anything but result=Exited(0) on stderr
# (its own process exit code is 0 even on StepLimit/Fault).
set -u
cd "$(dirname "$0")/.." || exit 1

MODE=apt
case "${1:-}" in
    ""|--apt) MODE=apt ;;
    --basic-only) MODE=basic ;;
    *) echo "usage: bash scripts/rootfs-smoke.sh [--apt|--basic-only]" >&2; exit 2 ;;
esac

# --- locate or fetch the rootfs -------------------------------------
ROOTFS="${AIXODIA_ROOTFS:-}"
if [ -z "$ROOTFS" ]; then
    if [ -d "$HOME/workspace/aixodia-rootfs/debian13" ]; then
        ROOTFS="$HOME/workspace/aixodia-rootfs/debian13"
    else
        ROOTFS="$PWD/rootfs/debian13"
    fi
fi
if [ ! -x "$ROOTFS/usr/bin/apt-get" ]; then
    URL="${AIXODIA_ROOTFS_URL:-https://github.com/Tulipskun/aixodia-app/releases/download/rootfs-debian13/debian13-arm64.tgz}"
    echo "rootfs not found at $ROOTFS -- downloading $URL"
    mkdir -p "$(dirname "$ROOTFS")"
    TARBALL="$(dirname "$ROOTFS")/debian13-arm64.tgz"
    if command -v curl >/dev/null 2>&1; then
        curl -fL -o "$TARBALL" "$URL" || { echo "FAIL download rootfs"; exit 1; }
    elif command -v wget >/dev/null 2>&1; then
        wget -O "$TARBALL" "$URL" || { echo "FAIL download rootfs"; exit 1; }
    else
        echo "FAIL: need curl or wget to download the rootfs (or set AIXODIA_ROOTFS)"
        exit 1
    fi
    mkdir -p "$ROOTFS"
    tar -xzf "$TARBALL" -C "$ROOTFS" || { echo "FAIL extract rootfs"; exit 1; }
fi
echo "rootfs: $ROOTFS"

# --- build -----------------------------------------------------------
BIN=runtime/target/release/aixodia-run
echo "building aixodia-run (release)..."
(cd runtime && cargo build --release) || { echo "FAIL cargo build --release"; exit 1; }

# --- guest runner ----------------------------------------------------
fail=0
run_guest() {
    # run_guest <label> <expected-output-regex> <guest-elf> [args...]
    local label="$1" want="$2" elf="$3"
    shift 3
    local out rc err start=$SECONDS
    err=$(mktemp)
    echo "--- $label"
    out=$(AIXODIA_STEPS="${AIXODIA_STEPS:-50000000000}" \
        timeout "${AIXODIA_TIMEOUT:-1800}" \
        "$BIN" "$ROOTFS" "$elf" "$@" 2>"$err")
    rc=$?
    printf '%s\n' "$out" | tail -20
    if [ $rc -ne 0 ]; then
        echo "FAIL $label: aixodia-run exit=$rc ($((SECONDS-start))s)"
        tail -5 "$err"
        fail=1
    elif ! grep -q 'result=Exited(0)' "$err"; then
        echo "FAIL $label: guest did not exit cleanly ($((SECONDS-start))s):"
        tail -5 "$err"
        fail=1
    elif ! printf '%s' "$out" | grep -qE "$want"; then
        echo "FAIL $label: output does not match /$want/ ($((SECONDS-start))s)"
        fail=1
    else
        echo "ok   $label (guest exit 0, $((SECONDS-start))s)"
    fi
    rm -f "$err"
}

run_guest "ls /"            "usr"             /bin/sh -c 'ls /'
run_guest "cat os-release"  "Debian"          /bin/sh -c 'cat /etc/os-release'
run_guest "pipe"            "HELLO"           /bin/sh -c 'echo hello | tr a-z A-Z'
run_guest "redirection"     "redir-test"      /bin/sh -c 'echo redir-test > /tmp/x.txt; cat /tmp/x.txt'
run_guest "child status"    "true=0 false=1"  /bin/sh -c '/bin/true; echo -n "true=$? "; /bin/false; echo "false=$?"'

if [ "$MODE" = apt ]; then
    proxy_opt=()
    if [ -n "${AIXODIA_APT_PROXY:-}" ]; then
        proxy_opt=(-o "Acquire::http::Proxy=$AIXODIA_APT_PROXY")
    fi
    run_guest "apt-get update (signed repos)" "Reading package lists.*Done" \
        /usr/bin/apt-get update -o Acquire::Languages=none "${proxy_opt[@]}"
    run_guest "apt-get install hello" "Setting up hello|hello is already the newest version" \
        /usr/bin/apt-get install -y --no-install-recommends hello \
        -o Acquire::Languages=none "${proxy_opt[@]}"
    run_guest "hello runs" "Hello, world!" /usr/bin/hello
fi

if [ $fail -ne 0 ]; then
    echo "rootfs smoke: FAIL"
    exit 1
fi
echo "rootfs smoke: PASS"
