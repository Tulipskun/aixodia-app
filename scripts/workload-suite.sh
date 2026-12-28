#!/usr/bin/env bash
# Staged guest workloads for the aixodia local terminal runtime:
# the clean-room capability ladder measured against Appine's
# publicly published feature claims (apk/apt, Vim, Python, Clang,
# Java, Node, Go, Rust, Codex CLI). This script is the workload
# counterpart of scripts/rootfs-smoke.sh (which stays the apt
# acceptance gate); it complements, never replaces, that script.
#
# Stages, in priority order (each independently skippable):
#   shell    extended shell: here-doc, functions, job control,
#            signals/trap, arithmetic, globbing, coreutils pipeline
#   editor   vim headless edit + less headless page
#   python   python3 compute/io/json/subprocess
#   node     node compute/fs
#   git      init/add/commit/log/status in guest /tmp
#   gcc      compile + run C hello (gcc)
#   clang    compile + run C hello (clang)
#   go       build + run Go hello
#   rust     rustc hello; cargo project build (WORKLOAD_CARGO=1)
#   java     javac + java hello (only if WORKLOAD_JAVA=1; large)
#   codex    npm install -g @openai/codex (only if WORKLOAD_CODEX=1)
# Docker and Kitty graphics are deliberately NOT here: they need
# the namespace/container and terminal-UX tracks first.
#
# Usage (from repo root, on a machine with CPU to spare; the
# interpreter is slow and first-time apt installs take minutes):
#   bash scripts/workload-suite.sh                 # all default stages
#   WORKLOAD_ONLY=shell,editor,python bash scripts/workload-suite.sh
#   WORKLOAD_SKIP=go,rust bash scripts/workload-suite.sh
#   WORKLOAD_INSTALL=0 bash scripts/workload-suite.sh  # no apt installs
#
# Environment:
#   AIXODIA_ROOTFS     Guest rootfs (same resolution as rootfs-smoke.sh;
#                      downloaded from the repo release if missing).
#                      NOTE: stages mutate the rootfs (apt installs,
#                      /tmp files). Use a copy for repeatable runs.
#   AIXODIA_APT_PROXY  Passed to apt as Acquire::http::Proxy=<value>.
#   AIXODIA_STEPS      Interpreter step cap per guest command
#                      (default 50000000000).
#   WORKLOAD_TIMEOUT   Wall-clock timeout per guest command, seconds
#                      (default 1800). Installs use
#                      WORKLOAD_INSTALL_TIMEOUT (default 3600).
#   WORKLOAD_ONLY      Comma list of stages to run (default: all).
#   WORKLOAD_SKIP      Comma list of stages to skip.
#   WORKLOAD_INSTALL   1 (default): apt-get install missing tools in
#                      the guest. 0: stage is skipped if tool missing.
#   WORKLOAD_JSON      JSON-lines results file
#                      (default ./workload-results.jsonl).
#   WORKLOAD_NO_BUILD  1: do not cargo-build aixodia-run first.
#
# Output: human ok/FAIL/SKIP lines with timings, plus one JSON
# object per stage in $WORKLOAD_JSON:
#   {"stage":"python","status":"pass","seconds":12.3,"detail":"..."}
# Exit code: 0 if no stage failed (skips are not failures), else 1.
# A guest command only counts as success if aixodia-run reports
# result=Exited(0) on stderr and stdout matches the expected regex
# (aixodia-run's own exit code is 0 even on Fault/StepLimit).
set -u
cd "$(dirname "$0")/.." || exit 1

# --- rootfs (same resolution as rootfs-smoke.sh) --------------------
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
if [ "${WORKLOAD_NO_BUILD:-0}" != 1 ]; then
    echo "building aixodia-run (release)..."
    (cd runtime && cargo build --release) || { echo "FAIL cargo build --release"; exit 1; }
fi
[ -x "$BIN" ] || { echo "FAIL $BIN missing (build it or unset WORKLOAD_NO_BUILD)"; exit 1; }

JSON="${WORKLOAD_JSON:-$PWD/workload-results.jsonl}"
: > "$JSON" || { echo "FAIL cannot write $JSON"; exit 1; }
echo "json results: $JSON"

now() { date +%s.%N; }
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN{printf "%.1f", b-a}'; }
json_escape() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g' | tr '\n' ' '; }
emit_json() { # stage status seconds detail
    printf '{"stage":"%s","status":"%s","seconds":%s,"detail":"%s"}\n' \
        "$1" "$2" "$3" "$(json_escape "$4")" >> "$JSON"
}

# --- guest runner ----------------------------------------------------
# guest_sh <script> <expected-regex> [timeout-seconds]
# Returns 0 only on result=Exited(0) + regex match. Last guest
# stdout is in $GUEST_OUT, stderr tail in $GUEST_ERR.
GUEST_OUT="" GUEST_ERR=""
guest_sh() {
    local script="$1" want="$2" tmo="${3:-${WORKLOAD_TIMEOUT:-1800}}"
    local err rc
    err=$(mktemp)
    GUEST_OUT=$(AIXODIA_STEPS="${AIXODIA_STEPS:-50000000000}" \
        timeout "$tmo" "$BIN" "$ROOTFS" /bin/sh -c "$script" 2>"$err")
    rc=$?
    GUEST_ERR=$(tail -3 "$err")
    rm -f "$err"
    [ $rc -eq 0 ] || return 1
    printf '%s' "$GUEST_ERR" | grep -q 'result=Exited(0)' || return 1
    printf '%s' "$GUEST_OUT" | grep -qE "$want" || return 1
    return 0
}

# --- apt install helper ----------------------------------------------
APT_UPDATED=0
apt_install() { # package...
    local proxy_opt=""
    [ -n "${AIXODIA_APT_PROXY:-}" ] && proxy_opt="-o Acquire::http::Proxy=$AIXODIA_APT_PROXY"
    if [ $APT_UPDATED -eq 0 ]; then
        echo "  apt-get update (once, for installs)..."
        guest_sh "/usr/bin/apt-get update -o Acquire::Languages=none $proxy_opt" \
            "Reading package lists.*Done" "${WORKLOAD_INSTALL_TIMEOUT:-3600}" || return 1
        APT_UPDATED=1
    fi
    echo "  apt-get install -y --no-install-recommends $* ..."
    guest_sh "/usr/bin/apt-get install -y --no-install-recommends $* -o Acquire::Languages=none $proxy_opt" \
        "Setting up|is already the newest version" "${WORKLOAD_INSTALL_TIMEOUT:-3600}"
}

# ensure_tool <command> <package...>: 0 = present/installed,
# 2 = missing and installs disabled (stage should skip), 1 = failed.
ensure_tool() {
    local cmd="$1"; shift
    if guest_sh "command -v $cmd" "." 300; then
        return 0
    fi
    if [ "${WORKLOAD_INSTALL:-1}" != 1 ]; then
        return 2
    fi
    apt_install "$@" || return 1
    guest_sh "command -v $cmd" "." 300
}

# --- stages ----------------------------------------------------------
# Each stage_* returns 0 pass, 2 skip, 1 fail; sets STAGE_DETAIL.
STAGE_DETAIL=""

stage_shell() {
    guest_sh 'cat <<EOF
heredoc-ok
EOF' "heredoc-ok" || { STAGE_DETAIL="here-doc: $GUEST_ERR"; return 1; }
    guest_sh 'f() { echo "fn-$1"; }; f works' "fn-works" \
        || { STAGE_DETAIL="functions: $GUEST_ERR"; return 1; }
    guest_sh 'echo $((6*7))' "^42$" \
        || { STAGE_DETAIL="arithmetic: $GUEST_ERR"; return 1; }
    # Explicit short caps: a job-control/signal hang must fail in
    # minutes, not burn the 1800s default guest timeout.
    guest_sh 'sleep 0.2 & pid=$!; wait $pid; echo "job=$?"' "job=0" 120 \
        || { STAGE_DETAIL="job control wait: $GUEST_ERR"; return 1; }
    guest_sh 'trap "echo trapped" USR1; kill -USR1 $$; echo after' "trapped" 120 \
        || { STAGE_DETAIL="signal trap: $GUEST_ERR"; return 1; }
    guest_sh 'sleep 5 & pid=$!; kill $pid; wait $pid; echo "killed=$?"' "killed=143|killed=137" 120 \
        || { STAGE_DETAIL="kill background: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    guest_sh 'rm -rf /tmp/wl-shell; mkdir -p /tmp/wl-shell; cd /tmp/wl-shell; touch a.txt b.txt c.log; echo *.txt' "a.txt b.txt" \
        || { STAGE_DETAIL="glob: $GUEST_ERR"; return 1; }
    # mawk, not awk: the fresh rootfs ships /usr/bin/mawk but no
    # awk alternative symlink (rootfs packaging gap).
    guest_sh 'printf "one\ntwo\nthree\n" | grep t | sed s/t/T/ | mawk "{print NR\": \"\$0}"' "2: Three" \
        || { STAGE_DETAIL="grep/sed/mawk pipeline: out=$GUEST_OUT"; return 1; }
    guest_sh 'echo err-msg >&2; echo out-msg' "out-msg" \
        || { STAGE_DETAIL="stderr redirect: $GUEST_ERR"; return 1; }
    guest_sh 'cd /tmp/wl-shell; tar -cf /tmp/wl.tar a.txt b.txt && tar -tf /tmp/wl.tar' "a.txt" \
        || { STAGE_DETAIL="tar roundtrip: $GUEST_ERR"; return 1; }
    guest_sh 'echo gzip-me | gzip | gzip -d' "gzip-me" \
        || { STAGE_DETAIL="gzip roundtrip: $GUEST_ERR"; return 1; }
    guest_sh 'find /usr/share/doc -maxdepth 1 -type d | head -3; echo find-done' "find-done" \
        || { STAGE_DETAIL="find: $GUEST_ERR"; return 1; }
    STAGE_DETAIL="heredoc/functions/jobs/signals/glob/pipeline/tar/gzip/find"
    return 0
}

stage_editor() {
    ensure_tool vim vim; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="vim missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="vim install failed: $GUEST_ERR"; return 1; }
    guest_sh 'rm -f /tmp/wl-vim.txt; vim -Nu NONE -n --noplugin -es -c "call setline(1, \"vim-ok\")" -c "wq! /tmp/wl-vim.txt" </dev/null; cat /tmp/wl-vim.txt' \
        "vim-ok" || { STAGE_DETAIL="vim headless edit: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    ensure_tool less less; rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="vim ok; less missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="less install failed: $GUEST_ERR"; return 1; }
    guest_sh 'printf "less-ok\n" > /tmp/wl-less.txt; LESS=-FX less /tmp/wl-less.txt; echo less-exit=$?' \
        "less-exit=0" || { STAGE_DETAIL="less headless: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="vim -es edit + less -FX"
    return 0
}

stage_python() {
    ensure_tool python3 python3; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="python3 missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="python3 install failed: $GUEST_ERR"; return 1; }
    guest_sh 'python3 -c "
import json, hashlib, subprocess, sys
print(\"py\", sys.version_info[0])
print(json.dumps({\"sum\": sum(range(101))}))
print(hashlib.sha256(b\"aixodia\").hexdigest()[:8])
print(subprocess.check_output([\"/bin/echo\", \"sub-ok\"]).decode().strip())
"' "sub-ok" || { STAGE_DETAIL="python3 run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    printf '%s' "$GUEST_OUT" | grep -q '"sum": 5050' \
        || { STAGE_DETAIL="python3 compute wrong: $GUEST_OUT"; return 1; }
    STAGE_DETAIL="python3 json/hashlib/subprocess"
    return 0
}

stage_node() {
    ensure_tool node nodejs; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="node missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="nodejs install failed: $GUEST_ERR"; return 1; }
    guest_sh 'node -e "
const fs = require(\"fs\");
fs.writeFileSync(\"/tmp/wl-node.txt\", \"node-ok\");
console.log(process.version);
console.log(fs.readFileSync(\"/tmp/wl-node.txt\", \"utf8\"));
console.log([1,2,3].map(x => x*x).join(\",\"));
"' "node-ok" || { STAGE_DETAIL="node run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="node fs/compute"
    return 0
}

stage_git() {
    ensure_tool git git; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="git missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="git install failed: $GUEST_ERR"; return 1; }
    guest_sh 'rm -rf /tmp/wl-git; mkdir -p /tmp/wl-git; cd /tmp/wl-git && git init -q . && git config user.email wl@aixodia.local && git config user.name workload && echo hello > README.md && git add . && git commit -qm init && git log --oneline && git status --porcelain | wc -l' \
        "init" || { STAGE_DETAIL="git init/commit: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="git init/add/commit/log/status"
    return 0
}

stage_gcc() {
    ensure_tool gcc gcc; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="gcc missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="gcc install failed: $GUEST_ERR"; return 1; }
    guest_sh 'cat > /tmp/wl-hello.c <<EOF
#include <stdio.h>
int main(void) { printf("gcc-ok %d\n", 6*7); return 0; }
EOF
gcc -O2 -o /tmp/wl-hello /tmp/wl-hello.c && /tmp/wl-hello' \
        "gcc-ok 42" || { STAGE_DETAIL="gcc build/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="gcc -O2 hello"
    return 0
}

stage_clang() {
    ensure_tool clang clang; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="clang missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="clang install failed: $GUEST_ERR"; return 1; }
    guest_sh 'clang -O2 -o /tmp/wl-hello-clang /tmp/wl-hello.c 2>/dev/null || { cat > /tmp/wl-hello.c <<EOF
#include <stdio.h>
int main(void) { printf("gcc-ok %d\n", 6*7); return 0; }
EOF
clang -O2 -o /tmp/wl-hello-clang /tmp/wl-hello.c; }; /tmp/wl-hello-clang' \
        "gcc-ok 42" || { STAGE_DETAIL="clang build/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="clang -O2 hello"
    return 0
}

stage_go() {
    ensure_tool go golang-go; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="go missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="golang-go install failed: $GUEST_ERR"; return 1; }
    guest_sh 'export GOCACHE=/tmp/gocache GOPATH=/tmp/gopath GOPROXY=off GOTOOLCHAIN=local HOME=/root; cat > /tmp/wl-hello.go <<EOF
package main
import "fmt"
func main() { fmt.Println("go-ok", 6*7) }
EOF
cd /tmp && go build -o /tmp/wl-hello-go wl-hello.go && /tmp/wl-hello-go' \
        "go-ok 42" || { STAGE_DETAIL="go build/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="go build hello (GOPROXY=off)"
    return 0
}

stage_rust() {
    ensure_tool rustc rustc; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="rustc missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="rustc install failed: $GUEST_ERR"; return 1; }
    guest_sh 'cat > /tmp/wl-hello.rs <<EOF
fn main() { println!("rust-ok {}", 6*7); }
EOF
rustc -O -o /tmp/wl-hello-rust /tmp/wl-hello.rs && /tmp/wl-hello-rust' \
        "rust-ok 42" || { STAGE_DETAIL="rustc build/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    if [ "${WORKLOAD_CARGO:-0}" = 1 ]; then
        ensure_tool cargo cargo; rc=$?
        [ $rc -ne 0 ] && { STAGE_DETAIL="rustc ok; cargo unavailable rc=$rc"; return 1; }
        guest_sh 'export CARGO_HOME=/tmp/cargohome CARGO_NET_OFFLINE=true; rm -rf /tmp/wl-cargo; cargo new -q /tmp/wl-cargo && cd /tmp/wl-cargo && cargo run -q' \
            "Hello, world!" || { STAGE_DETAIL="cargo new/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
        STAGE_DETAIL="rustc -O hello + cargo new/run offline"
    else
        STAGE_DETAIL="rustc -O hello (cargo gated by WORKLOAD_CARGO=1)"
    fi
    return 0
}

stage_java() {
    if [ "${WORKLOAD_JAVA:-0}" != 1 ]; then
        STAGE_DETAIL="gated by WORKLOAD_JAVA=1 (large install)"
        return 2
    fi
    ensure_tool javac default-jdk-headless; local rc=$?
    [ $rc -eq 2 ] && { STAGE_DETAIL="javac missing, installs disabled"; return 2; }
    [ $rc -ne 0 ] && { STAGE_DETAIL="jdk install failed: $GUEST_ERR"; return 1; }
    guest_sh 'cat > /tmp/Hello.java <<EOF
public class Hello { public static void main(String[] a) { System.out.println("java-ok " + 6*7); } }
EOF
cd /tmp && javac Hello.java && java Hello' \
        "java-ok 42" || { STAGE_DETAIL="java build/run: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="javac + java hello"
    return 0
}

stage_codex() {
    if [ "${WORKLOAD_CODEX:-0}" != 1 ]; then
        STAGE_DETAIL="gated by WORKLOAD_CODEX=1 (network npm install)"
        return 2
    fi
    ensure_tool node nodejs npm; local rc=$?
    [ $rc -ne 0 ] && { STAGE_DETAIL="node/npm unavailable rc=$rc"; return 1; }
    guest_sh 'npm install -g @openai/codex && codex --version' "codex" \
        "${WORKLOAD_INSTALL_TIMEOUT:-3600}" \
        || { STAGE_DETAIL="codex install: out=$GUEST_OUT err=$GUEST_ERR"; return 1; }
    STAGE_DETAIL="npm i -g @openai/codex + --version"
    return 0
}

# --- driver ----------------------------------------------------------
ALL_STAGES="shell editor python node git gcc clang go rust java codex"
in_list() { case ",$2," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }

fail=0 pass=0 skip=0
for stage in $ALL_STAGES; do
    if [ -n "${WORKLOAD_ONLY:-}" ] && ! in_list "$stage" "$WORKLOAD_ONLY"; then
        continue
    fi
    if [ -n "${WORKLOAD_SKIP:-}" ] && in_list "$stage" "$WORKLOAD_SKIP"; then
        echo "SKIP $stage (WORKLOAD_SKIP)"
        emit_json "$stage" skip 0 "WORKLOAD_SKIP"
        skip=$((skip+1))
        continue
    fi
    echo "--- stage $stage"
    start=$(now)
    STAGE_DETAIL=""
    "stage_$stage"
    rc=$?
    secs=$(elapsed "$start" "$(now)")
    case $rc in
        0) echo "ok   $stage (${secs}s) $STAGE_DETAIL"
           emit_json "$stage" pass "$secs" "$STAGE_DETAIL"; pass=$((pass+1)) ;;
        2) echo "SKIP $stage (${secs}s) $STAGE_DETAIL"
           emit_json "$stage" skip "$secs" "$STAGE_DETAIL"; skip=$((skip+1)) ;;
        *) echo "FAIL $stage (${secs}s) $STAGE_DETAIL"
           emit_json "$stage" fail "$secs" "$STAGE_DETAIL"; fail=$((fail+1)) ;;
    esac
done

echo "workload suite: pass=$pass skip=$skip fail=$fail (json: $JSON)"
[ $fail -eq 0 ] || exit 1
exit 0
