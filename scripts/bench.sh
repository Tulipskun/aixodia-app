#!/usr/bin/env bash
# Appine-comparable benchmarks for the aixodia-app local terminal
# runtime (the ARM64 interpreter + syscall runtime behind
# aixodia-run), measured against a host-native baseline.
#
# Clean-room note: the only Appine figures used here are the ratios
# published in its README (native = 1.0x, lower is faster). No Appine
# source was read, copied, or run to write this script. Where the
# published label does not pin down the exact workload (node compute,
# go build cache state, gcc parallelism, git repo state, gzip input
# entropy), this script defines its own workload below and says so;
# those rows are indicative, not a reproduction of Appine's setup.
#
# Benchmarks and published Appine ratio targets (vs native):
#   spawn      100x /bin/true in one shell            0.9x
#   find       find /usr -type f | wc -l              1.0x
#   gitstatus  git status, 890-file repo              1.6x
#   gzip       gzip of 16 MiB                         1.8x
#   tarcp      tar + cp -r + rm -rf, 890 files        2.2x
#   node       node compute loop (defined below)      2.0x
#   go         go build                               2.6x
#   gcc        gcc -O2, 4 parallel compiles (-j4)     2.8x
#
# Methodology -- read before quoting numbers:
#   * Warm vs cold: Appine's published numbers are warm, in-session
#     figures (a long-lived terminal session). aixodia-run is a fresh
#     process per guest command, so every guest rep here pays process
#     start, rootfs open, and interpreter cold start: cold-ish, not
#     warm. Setup work (generating files, warming the go build cache)
#     is run untimed before the reps, and the host page cache for the
#     rootfs is warm after setup, but there is no warm guest session.
#     Expect our ratios to look worse than a warm-session runtime's
#     for spawn-heavy rows especially; that gap is partly process
#     model, not only interpreter speed.
#   * Rootfs state matters: find /usr and spawn costs depend on
#     whether the rootfs is fresh or has been mutated by apt (extra
#     packages = more files under /usr, bigger dpkg state). Record
#     which rootfs you used. This script itself mutates the rootfs:
#     bench data under guest /tmp/aixodia-bench-<name> (removed at
#     the start of each bench's setup, left in place afterwards for
#     inspection), the go build cache under that directory, and --
#     only with BENCH_INSTALL=1 -- apt package installs.
#   * Host baseline is indicative, not apples-to-apples: the host is
#     x86_64 running native binaries; the guest is arm64 code under
#     an interpreter. ratio = guest_median / host_median therefore
#     mixes ISA, binary, and host CPU differences with interpreter
#     overhead. Appine's ratios are against native on the same
#     device. Treat ratio and ratio_vs_appine (= ratio /
#     appine_ratio; >1 means further from native than Appine's
#     published figure) as order-of-magnitude tracking, not a
#     head-to-head result.
#   * Each bench runs BENCH_REPS times (default 3) on guest and host;
#     min and median are reported, ratios use medians. The first rep
#     is usually the coldest; min approximates the warmest rep.
#   * Host baseline data mirrors the guest workload: same /bin/true
#     loop, find over $ROOTFS/usr (the same tree the guest sees as
#     /usr), the same deterministic 16 MiB gzip input, the same
#     890-file tar/cp/rm tree, and -- when the host has the tool --
#     the same git/node/gcc/go workloads. Host setup is untimed,
#     like guest setup.
#   * Workload definitions where the label is ambiguous:
#       gzip: deterministic repetitive pattern (yes | head -c
#         16777216), gzip -c at the default level to /dev/null.
#         Repetitive input compresses trivially; CPU is mostly
#         scanning. Not entropy-matched to Appine's unknown input.
#       tarcp: 890 small files generated in setup; timed part is
#         tar cf + cp -r + rm -rf of the copy and archive, leaving
#         the source tree intact for the next rep.
#       gitstatus: 890 files committed to a clean repo in setup
#         (index refreshed once there); timed part is plain
#         `git status` with output captured, not /dev/null.
#       node: node -e loop of 20,000,000 Math.sqrt additions.
#       gcc: 4 generated C files (200 small functions each),
#         compiled with gcc -O2 -c as 4 background jobs + wait,
#         approximating a -j4 build without requiring make.
#       go: small compute main package; setup does one untimed
#         build so the timed reps are warm-cache rebuilds
#         (GOCACHE/GOPATH under the bench dir, GOPROXY=off,
#         GOTOOLCHAIN=local). A cold-cache go build would be a
#         different, much larger number.
#   * Tool gating: gitstatus/node/gcc/go (and gzip/tar/find/spawn)
#     run only if the tool exists in the guest rootfs; otherwise the
#     bench is reported as skipped with the reason, not a failure.
#     Installing toolchains is the workload suite's job, not this
#     script's. The one exception: BENCH_INSTALL=1 apt-get installs
#     git and/or gzip if a selected bench needs them and they are
#     missing. Nothing else is ever installed.
#   * Guest success requires result=Exited(0) on aixodia-run's
#     stderr; its own exit code is 0 even on Fault/StepLimit (same
#     convention as scripts/rootfs-smoke.sh). Guest env is fixed by
#     aixodia-run: TERM=xterm-256color HOME=/root PATH=/usr/bin:/bin.
#     Guest /bin/sh is dash.
#
# Usage (from the repo root, on a machine with CPU to spare -- the
# interpreter is slow and the full suite takes a while):
#
#   bash scripts/bench.sh
#   BENCH_ONLY=spawn,find bash scripts/bench.sh
#   BENCH_REPS=5 BENCH_JSON=bench-results.jsonl bash scripts/bench.sh
#   BENCH_INSTALL=1 bash scripts/bench.sh   # apt-install git/gzip if needed
#
# Prerequisites: bash, cargo/rustc (unless BENCH_NO_BUILD=1),
# timeout/awk/sort/date (coreutils), and -- only if the rootfs has
# to be downloaded -- curl or wget + tar. python3 is used for
# median/JSON when present, awk/printf otherwise. No other deps.
#
# Environment:
#   AIXODIA_ROOTFS   Path to an extracted Debian 13 arm64 rootfs.
#                    Default: ~/workspace/aixodia-rootfs/debian13
#                    if it exists, else ./rootfs/debian13.
#                    If neither exists, the rootfs tarball is
#                    downloaded from this repo's GitHub release
#                    (rootfs-debian13) into ./rootfs/ and extracted.
#   AIXODIA_ROOTFS_URL Override the rootfs tarball URL.
#   AIXODIA_APT_PROXY  Passed to apt as Acquire::http::Proxy=<value>;
#                    only used with BENCH_INSTALL=1.
#   AIXODIA_STEPS    Interpreter step cap per guest command
#                    (default 50000000000).
#   BENCH_TIMEOUT    Wall-clock timeout per guest command (setup,
#                    install, and each rep), seconds (default 1800).
#   BENCH_REPS       Reps per bench, guest and host (default 3).
#   BENCH_ONLY       Comma list of benches to run (others skipped).
#   BENCH_SKIP       Comma list of benches to skip.
#   BENCH_JSON       File for JSON-lines results (one object per
#                    bench; truncated at start; relative paths are
#                    repo-root relative). Default: JSON lines go to
#                    stdout, interleaved after each human line.
#   BENCH_INSTALL=1  apt-get install git/gzip in the guest if a
#                    selected bench needs them and they are missing.
#                    An install failure counts as a failure.
#   BENCH_NO_BUILD=1 Skip cargo build; use the existing
#                    runtime/target/release/aixodia-run.
#   BENCH_NO_HOST=1  Skip the host-native baseline (ratios null).
#
# Output: one human summary line per bench plus one JSON object per
# bench with fields bench, status (ok|skipped|failed), guest_min_s,
# guest_median_s, host_min_s, host_median_s, ratio, appine_ratio,
# ratio_vs_appine, reps (completed guest reps), host_status
# (ok|skipped|failed|disabled), reason, detail. Numbers are null
# when not applicable (skipped, no host baseline, ...).
#
# Exit code: 0 if every non-skipped bench completed all reps with
# result=Exited(0) (and any BENCH_INSTALL succeeded), 1 otherwise,
# 2 on usage/env errors. Skipped benches are not failures; a failed
# host baseline alone does not fail the run (host_status=failed).
set -u
cd "$(dirname "$0")/.." || exit 1

ALL_BENCHES="spawn find gitstatus gzip tarcp node go gcc"
BENCH_REPS="${BENCH_REPS:-3}"
BENCH_TIMEOUT="${BENCH_TIMEOUT:-1800}"
BENCH_ONLY="${BENCH_ONLY:-}"
BENCH_SKIP="${BENCH_SKIP:-}"
# Tolerate spaces in the comma lists.
BENCH_ONLY=$(printf '%s' "$BENCH_ONLY" | tr -d '[:space:]')
BENCH_SKIP=$(printf '%s' "$BENCH_SKIP" | tr -d '[:space:]')

case "$BENCH_REPS" in
    ''|*[!0-9]*|0) echo "FAIL: BENCH_REPS must be a positive integer (got '$BENCH_REPS')" >&2; exit 2 ;;
esac
case "$BENCH_TIMEOUT" in
    ''|*[!0-9]*|0) echo "FAIL: BENCH_TIMEOUT must be a positive integer, seconds (got '$BENCH_TIMEOUT')" >&2; exit 2 ;;
esac
for list in "$BENCH_ONLY" "$BENCH_SKIP"; do
    [ -n "$list" ] || continue
    old_ifs=$IFS; IFS=,
    for name in $list; do
        case " $ALL_BENCHES " in
            *" $name "*) ;;
            *) IFS=$old_ifs; echo "FAIL: unknown bench '$name' (known: $ALL_BENCHES)" >&2; exit 2 ;;
        esac
    done
    IFS=$old_ifs
done

for cmd in timeout awk sort date tr head tail grep mktemp; do
    command -v "$cmd" >/dev/null 2>&1 || { echo "FAIL: need '$cmd' on the host"; exit 1; }
done
HAS_PYTHON=0
command -v python3 >/dev/null 2>&1 && HAS_PYTHON=1

# --- locate or fetch the rootfs (same convention as rootfs-smoke) ---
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
if [ "${BENCH_NO_BUILD:-}" = "1" ]; then
    echo "BENCH_NO_BUILD=1: using existing $BIN"
else
    echo "building aixodia-run (release)..."
    (cd runtime && cargo build --release) || { echo "FAIL cargo build --release"; exit 1; }
fi
[ -x "$BIN" ] || { echo "FAIL: $BIN not executable"; exit 1; }

# --- scratch state ---------------------------------------------------
OUT_FILE=$(mktemp) || exit 1
ERR_FILE=$(mktemp) || exit 1
HOST_TMP=""
if [ "${BENCH_NO_HOST:-}" != "1" ]; then
    HOST_TMP=$(mktemp -d) || exit 1
fi
cleanup() {
    rm -f "$OUT_FILE" "$ERR_FILE"
    if [ -n "$HOST_TMP" ]; then rm -rf "$HOST_TMP"; fi
}
trap cleanup EXIT

if [ -n "${BENCH_JSON:-}" ]; then
    case "$BENCH_JSON" in
        */*) mkdir -p "$(dirname "$BENCH_JSON")" || { echo "FAIL: cannot create dir for BENCH_JSON=$BENCH_JSON"; exit 1; } ;;
    esac
    : > "$BENCH_JSON" || { echo "FAIL: cannot write BENCH_JSON=$BENCH_JSON"; exit 1; }
    echo "json: $BENCH_JSON"
fi

fail=0
INSTALL_FAILED=0

# Resolved guest tool paths (defaults assume PATH=/usr/bin:/bin;
# run_bench replaces these with the path actually found in rootfs).
GUEST_FIND=find
GUEST_GZIP=gzip
GUEST_TAR=tar
GUEST_GIT=git
GUEST_NODE=node
GUEST_GCC=gcc
GUEST_GO=go

# --- helpers ---------------------------------------------------------
appine_ratio() {
    case "$1" in
        spawn) echo 0.9 ;;
        find) echo 1.0 ;;
        gitstatus) echo 1.6 ;;
        gzip) echo 1.8 ;;
        tarcp) echo 2.2 ;;
        node) echo 2.0 ;;
        go) echo 2.6 ;;
        gcc) echo 2.8 ;;
    esac
}

in_list() { # in_list <name> <comma-list>
    case ",$2," in
        *",$1,"*) return 0 ;;
        *) return 1 ;;
    esac
}

selected() { # selected <name>
    if [ -n "$BENCH_ONLY" ] && ! in_list "$1" "$BENCH_ONLY"; then return 1; fi
    if in_list "$1" "$BENCH_SKIP"; then return 1; fi
    return 0
}

now_s() {
    local t
    t=$(date +%s.%N 2>/dev/null)
    case "$t" in
        ''|*[!0-9.]*) date +%s ;;  # no %N support: whole seconds
        *) printf '%s' "$t" ;;
    esac
}

elapsed_s() { # elapsed_s <start> <end>
    awk -v s="$1" -v e="$2" 'BEGIN { printf "%.6f", e - s }'
}

stats_min_median() { # stats_min_median <seconds...> -> "min median"
    if [ "$HAS_PYTHON" = "1" ]; then
        python3 -c 'import statistics, sys
xs = sorted(float(x) for x in sys.argv[1:])
print("%.6f %.6f" % (xs[0], statistics.median(xs)))' "$@"
    else
        printf '%s\n' "$@" | sort -n | awk '
            { a[NR] = $1 }
            END {
                if (NR % 2) m = a[(NR + 1) / 2]
                else m = (a[NR / 2] + a[NR / 2 + 1]) / 2
                printf "%.6f %.6f", a[1], m
            }'
    fi
}

json_escape() {
    printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

num_or_null() {
    if [ -n "$1" ]; then printf '%s' "$1"; else printf 'null'; fi
}

str_or_null() {
    if [ -n "$1" ]; then printf '"%s"' "$(json_escape "$1")"; else printf 'null'; fi
}

# emit_json <bench> <status> <guest_min> <guest_med> <host_min>
#           <host_med> <ratio> <appine> <ratio_vs> <reps>
#           <host_status> <reason> <detail>
# Empty numeric fields become JSON null.
emit_json() {
    if [ "$HAS_PYTHON" = "1" ]; then
        python3 -c 'import json, sys
def num(v):
    return float(v) if v else None
bench, status, gmin, gmed, hmin, hmed, ratio, appine, vs, reps, \
    host_status, reason, detail = sys.argv[1:]
print(json.dumps({
    "bench": bench, "status": status,
    "guest_min_s": num(gmin), "guest_median_s": num(gmed),
    "host_min_s": num(hmin), "host_median_s": num(hmed),
    "ratio": num(ratio), "appine_ratio": num(appine),
    "ratio_vs_appine": num(vs), "reps": int(reps),
    "host_status": host_status,
    "reason": reason or None, "detail": detail or None,
}))' "$@"
    else
        printf '{"bench": "%s", "status": "%s", "guest_min_s": %s, "guest_median_s": %s, "host_min_s": %s, "host_median_s": %s, "ratio": %s, "appine_ratio": %s, "ratio_vs_appine": %s, "reps": %s, "host_status": "%s", "reason": %s, "detail": %s}\n' \
            "$(json_escape "$1")" "$(json_escape "$2")" \
            "$(num_or_null "$3")" "$(num_or_null "$4")" \
            "$(num_or_null "$5")" "$(num_or_null "$6")" \
            "$(num_or_null "$7")" "$(num_or_null "$8")" \
            "$(num_or_null "$9")" "${10}" \
            "$(json_escape "${11}")" \
            "$(str_or_null "${12}")" "$(str_or_null "${13}")"
    fi
}

fmt_s() { # seconds or "-"
    if [ -n "$1" ]; then printf '%.3f' "$1"; else printf '%s' '-'; fi
}

fmt_x() { # ratio or "-"
    if [ -n "$1" ]; then printf '%.2fx' "$1"; else printf '%s' '-'; fi
}

# report <bench> <status> <guest_min> <guest_med> <host_min>
#        <host_med> <ratio> <ratio_vs> <reps> <host_status>
#        <reason> <detail>
report() {
    local name="$1" status="$2" appine
    appine=$(appine_ratio "$name")
    printf '%-10s %-8s guest_min=%-9s guest_med=%-9s host_min=%-9s host_med=%-9s ratio=%-9s appine=%sx ratio_vs_appine=%s reps=%s host=%s\n' \
        "$name" "$status" \
        "$(fmt_s "$3")" "$(fmt_s "$4")" "$(fmt_s "$5")" "$(fmt_s "$6")" \
        "$(fmt_x "$7")" "$appine" "$(fmt_x "$8")" "$9" "${10}"
    if [ -n "${11}" ]; then echo "  reason: ${11}"; fi
    if [ -n "${12}" ]; then echo "  detail: ${12}"; fi
    if [ -n "${BENCH_JSON:-}" ]; then
        emit_json "$name" "$status" "$3" "$4" "$5" "$6" "$7" "$appine" \
            "$8" "$9" "${10}" "${11}" "${12}" >> "$BENCH_JSON"
    else
        emit_json "$name" "$status" "$3" "$4" "$5" "$6" "$7" "$appine" \
            "$8" "$9" "${10}" "${11}" "${12}"
    fi
}

report_skip() { # report_skip <bench> <reason>
    report "$1" skipped "" "" "" "" "" "" 0 skipped "$2" ""
}

# --- guest runner ----------------------------------------------------
# run_guest <label> <guest-elf> [args...]
# Sets LAST_ELAPSED (seconds), LAST_RC (aixodia-run/timeout exit),
# LAST_OK=1 only if rc=0 and stderr shows result=Exited(0).
# Guest stdout/stderr land in $OUT_FILE/$ERR_FILE for the caller.
LAST_ELAPSED=0
LAST_RC=0
LAST_OK=0
run_guest() {
    local label="$1" elf="$2" start end
    shift 2
    start=$(now_s)
    AIXODIA_STEPS="${AIXODIA_STEPS:-50000000000}" \
        timeout "$BENCH_TIMEOUT" \
        "$BIN" "$ROOTFS" "$elf" "$@" >"$OUT_FILE" 2>"$ERR_FILE"
    LAST_RC=$?
    end=$(now_s)
    LAST_ELAPSED=$(elapsed_s "$start" "$end")
    LAST_OK=0
    if [ "$LAST_RC" -eq 0 ] && grep -q 'result=Exited(0)' "$ERR_FILE"; then
        LAST_OK=1
    fi
    if [ "$LAST_OK" != "1" ]; then
        echo "  FAIL $label: aixodia-run exit=$LAST_RC after ${LAST_ELAPSED}s"
        echo "  guest stdout (tail):"; tail -5 "$OUT_FILE" | sed 's/^/    /'
        echo "  guest stderr (tail):"; tail -5 "$ERR_FILE" | sed 's/^/    /'
    fi
}

run_guest_script() { # run_guest_script <label> <dash script>
    run_guest "$1" /bin/sh -c "$2"
}

# --- guest tool detection --------------------------------------------
# guest_tool_path <tool>: print the guest-absolute path of the first
# candidate present in the rootfs, or fail. Checks the host-side
# rootfs tree; -L covers symlinks whose target only resolves inside
# the guest.
guest_tool_path() {
    local candidates p
    case "$1" in
        true) candidates="/bin/true /usr/bin/true" ;;
        find) candidates="/usr/bin/find /bin/find" ;;
        gzip) candidates="/usr/bin/gzip /bin/gzip" ;;
        tar)  candidates="/usr/bin/tar /bin/tar" ;;
        cp)   candidates="/usr/bin/cp /bin/cp" ;;
        rm)   candidates="/usr/bin/rm /bin/rm" ;;
        git)  candidates="/usr/bin/git /usr/local/bin/git" ;;
        node) candidates="/usr/bin/node /usr/local/bin/node /opt/node/bin/node" ;;
        gcc)  candidates="/usr/bin/gcc /usr/local/bin/gcc" ;;
        go)   candidates="/usr/local/go/bin/go /usr/bin/go /opt/go/bin/go" ;;
        *) return 1 ;;
    esac
    for p in $candidates; do
        if [ -e "$ROOTFS$p" ] || [ -L "$ROOTFS$p" ]; then
            printf '%s' "$p"
            return 0
        fi
    done
    return 1
}

# check_guest_tools <bench>: 0 if the bench can run in the guest
# (and GUEST_* paths are set), 1 with SKIP_REASON set otherwise.
SKIP_REASON=""
check_guest_tools() {
    local p
    SKIP_REASON=""
    case "$1" in
        spawn)
            guest_tool_path true >/dev/null || {
                SKIP_REASON="/bin/true not in guest rootfs"; return 1; } ;;
        find)
            p=$(guest_tool_path find) || {
                SKIP_REASON="find not in guest rootfs"; return 1; }
            GUEST_FIND="$p" ;;
        gzip)
            p=$(guest_tool_path gzip) || {
                if [ "$INSTALL_FAILED" = "1" ]; then
                    SKIP_REASON="gzip not in guest rootfs and BENCH_INSTALL apt-get install failed"
                else
                    SKIP_REASON="gzip not in guest rootfs (BENCH_INSTALL=1 apt-get installs it)"
                fi
                return 1; }
            GUEST_GZIP="$p" ;;
        tarcp)
            p=$(guest_tool_path tar) || {
                SKIP_REASON="tar not in guest rootfs"; return 1; }
            GUEST_TAR="$p"
            guest_tool_path cp >/dev/null || {
                SKIP_REASON="cp not in guest rootfs"; return 1; }
            guest_tool_path rm >/dev/null || {
                SKIP_REASON="rm not in guest rootfs"; return 1; } ;;
        gitstatus)
            p=$(guest_tool_path git) || {
                if [ "$INSTALL_FAILED" = "1" ]; then
                    SKIP_REASON="git not in guest rootfs and BENCH_INSTALL apt-get install failed"
                else
                    SKIP_REASON="git not in guest rootfs (BENCH_INSTALL=1 apt-get installs it; otherwise toolchain install is the workload suite's job)"
                fi
                return 1; }
            GUEST_GIT="$p" ;;
        node)
            p=$(guest_tool_path node) || {
                SKIP_REASON="node not in guest rootfs (toolchain install is the workload suite's job)"
                return 1; }
            GUEST_NODE="$p" ;;
        go)
            p=$(guest_tool_path go) || {
                SKIP_REASON="go not in guest rootfs (toolchain install is the workload suite's job)"
                return 1; }
            GUEST_GO="$p" ;;
        gcc)
            p=$(guest_tool_path gcc) || {
                SKIP_REASON="gcc not in guest rootfs (toolchain install is the workload suite's job)"
                return 1; }
            GUEST_GCC="$p" ;;
    esac
    return 0
}

# --- guest workloads -------------------------------------------------
# Setup scripts are untimed. Each starts by removing its bench dir
# under guest /tmp so reruns are comparable. Timed scripts assume
# setup ran. Both are dash (/bin/sh) scripts.
guest_setup_script() {
    case "$1" in
        spawn) printf '%s' 'rm -rf /tmp/aixodia-bench-spawn' ;;
        find)  printf '%s' 'rm -rf /tmp/aixodia-bench-find' ;;
        node)  printf '%s' 'rm -rf /tmp/aixodia-bench-node' ;;
        gzip)
            printf '%s' 'rm -rf /tmp/aixodia-bench-gzip && mkdir -p /tmp/aixodia-bench-gzip && yes aixodia-bench-0123456789abcdef | head -c 16777216 > /tmp/aixodia-bench-gzip/input.bin && [ "$(wc -c < /tmp/aixodia-bench-gzip/input.bin | tr -d " ")" = 16777216 ]' ;;
        tarcp)
            printf '%s' 'rm -rf /tmp/aixodia-bench-tarcp && mkdir -p /tmp/aixodia-bench-tarcp/src && i=1 && while [ "$i" -le 890 ]; do printf "aixodia bench file %d\n0123456789abcdef0123456789abcdef\n" "$i" > "/tmp/aixodia-bench-tarcp/src/file-$i.txt" || exit 1; i=$((i+1)); done' ;;
        gitstatus)
            printf '%s' "rm -rf /tmp/aixodia-bench-gitstatus && mkdir -p /tmp/aixodia-bench-gitstatus/repo && cd /tmp/aixodia-bench-gitstatus/repo && i=1 && while [ \"\$i\" -le 890 ]; do printf 'aixodia bench file %d\n0123456789abcdef0123456789abcdef\n' \"\$i\" > \"file-\$i.txt\" || exit 1; i=\$((i+1)); done && $GUEST_GIT -c init.defaultBranch=main init -q && $GUEST_GIT config user.email bench@example.invalid && $GUEST_GIT config user.name 'aixodia bench' && $GUEST_GIT add . && $GUEST_GIT commit -q -m bench && $GUEST_GIT status --porcelain > /tmp/aixodia-bench-gitstatus/status.txt && [ ! -s /tmp/aixodia-bench-gitstatus/status.txt ]" ;;
        gcc)
            printf '%s' 'rm -rf /tmp/aixodia-bench-gcc && mkdir -p /tmp/aixodia-bench-gcc && cd /tmp/aixodia-bench-gcc && n=1 && while [ "$n" -le 4 ]; do j=1; : > "f$n.c" || exit 1; while [ "$j" -le 200 ]; do printf "double bench_%d_%d(double x) { double s = x; int i; for (i = 0; i < 100; i++) s = s * 1.000001 + i; return s; }\n" "$n" "$j" >> "f$n.c" || exit 1; j=$((j+1)); done; n=$((n+1)); done' ;;
        go)
            printf '%s' "rm -rf /tmp/aixodia-bench-go && mkdir -p /tmp/aixodia-bench-go && cd /tmp/aixodia-bench-go && printf 'package main\n\nimport \"fmt\"\n\nfunc main() {\n s := 0.0\n for i := 0; i < 20000000; i++ { s += float64(i) * 1.000001 }\n fmt.Printf(\"%%.2f\\\\n\", s)\n}\n' > main.go && printf 'module bench\n\ngo 1.21\n' > go.mod && export GOCACHE=/tmp/aixodia-bench-go/gocache GOPATH=/tmp/aixodia-bench-go/gopath GOPROXY=off GOTOOLCHAIN=local && $GUEST_GO build -o app . && test -x app" ;;
    esac
}

guest_cmd_script() {
    case "$1" in
        spawn)
            printf '%s' 'i=0; while [ "$i" -lt 100 ]; do /bin/true || exit 1; i=$((i+1)); done' ;;
        find)
            printf '%s' "$GUEST_FIND /usr -type f | wc -l" ;;
        gzip)
            printf '%s' "$GUEST_GZIP -c /tmp/aixodia-bench-gzip/input.bin > /dev/null" ;;
        tarcp)
            printf '%s' "cd /tmp/aixodia-bench-tarcp && $GUEST_TAR cf archive.tar src && cp -r src copy && rm -rf copy archive.tar && test -d src" ;;
        gitstatus)
            printf '%s' "cd /tmp/aixodia-bench-gitstatus/repo && $GUEST_GIT status" ;;
        node)
            printf '%s' "$GUEST_NODE -e 'let s = 0; for (let i = 0; i < 20000000; i++) s += Math.sqrt(i); console.log(s.toFixed(2));'" ;;
        go)
            printf '%s' "export GOCACHE=/tmp/aixodia-bench-go/gocache GOPATH=/tmp/aixodia-bench-go/gopath GOPROXY=off GOTOOLCHAIN=local; cd /tmp/aixodia-bench-go || exit 1; rm -f app; $GUEST_GO build -o app . && test -x app" ;;
        gcc)
            printf '%s' "cd /tmp/aixodia-bench-gcc || exit 1; rm -f f1.o f2.o f3.o f4.o; $GUEST_GCC -O2 -c f1.c -o f1.o & $GUEST_GCC -O2 -c f2.c -o f2.o & $GUEST_GCC -O2 -c f3.c -o f3.o & $GUEST_GCC -O2 -c f4.c -o f4.o & wait; test -f f1.o && test -f f2.o && test -f f3.o && test -f f4.o" ;;
    esac
}

# validate_output <bench>: sanity-check $OUT_FILE from the last run
# (guest or host). Sets VALIDATE_DETAIL (e.g. find file count).
# This catches pipelines whose exit status would mask a failure
# (find | wc -l reports wc's status).
VALIDATE_DETAIL=""
validate_output() {
    local first
    VALIDATE_DETAIL=""
    case "$1" in
        find)
            first=$(head -n 1 "$OUT_FILE" | tr -d '[:space:]')
            case "$first" in
                ''|*[!0-9]*|0) return 1 ;;
            esac
            VALIDATE_DETAIL="files=$first" ;;
        node)
            first=$(head -n 1 "$OUT_FILE" | tr -d '[:space:]')
            case "$first" in
                [0-9]*.[0-9]*) ;;
                *) return 1 ;;
            esac
            VALIDATE_DETAIL="result=$first" ;;
        gitstatus)
            [ -s "$OUT_FILE" ] || return 1 ;;
    esac
    return 0
}

# --- host baseline ---------------------------------------------------
host_tool_ok() {
    case "$1" in
        spawn) [ -x /bin/true ] ;;
        find) command -v find >/dev/null 2>&1 && [ -d "$ROOTFS/usr" ] ;;
        gzip) command -v gzip >/dev/null 2>&1 ;;
        tarcp) command -v tar >/dev/null 2>&1 && command -v cp >/dev/null 2>&1 && command -v rm >/dev/null 2>&1 ;;
        gitstatus) command -v git >/dev/null 2>&1 ;;
        node) command -v node >/dev/null 2>&1 ;;
        go) command -v go >/dev/null 2>&1 ;;
        gcc) command -v gcc >/dev/null 2>&1 ;;
        *) return 1 ;;
    esac
}

gen_890() { # gen_890 <dir>: same 890 files as the guest setup
    local dir="$1" i=1
    while [ "$i" -le 890 ]; do
        printf 'aixodia bench file %d\n0123456789abcdef0123456789abcdef\n' "$i" \
            > "$dir/file-$i.txt" || return 1
        i=$((i+1))
    done
}

host_setup() { # host_setup <bench>: untimed, mirrors guest setup
    local n j
    case "$1" in
        spawn|find|node) return 0 ;;
        gzip)
            mkdir -p "$HOST_TMP/gzip" || return 1
            yes aixodia-bench-0123456789abcdef | head -c 16777216 \
                > "$HOST_TMP/gzip/input.bin" || return 1
            [ "$(wc -c < "$HOST_TMP/gzip/input.bin" | tr -d ' ')" = 16777216 ] ;;
        tarcp)
            mkdir -p "$HOST_TMP/tarcp/src" || return 1
            gen_890 "$HOST_TMP/tarcp/src" ;;
        gitstatus)
            mkdir -p "$HOST_TMP/gitstatus/repo" || return 1
            gen_890 "$HOST_TMP/gitstatus/repo" || return 1
            ( cd "$HOST_TMP/gitstatus/repo" \
                && git -c init.defaultBranch=main init -q \
                && git config user.email bench@example.invalid \
                && git config user.name 'aixodia bench' \
                && git add . \
                && git commit -q -m bench \
                && git status --porcelain > "$HOST_TMP/gitstatus/status.txt" \
                && [ ! -s "$HOST_TMP/gitstatus/status.txt" ] ) ;;
        gcc)
            mkdir -p "$HOST_TMP/gcc" || return 1
            n=1
            while [ "$n" -le 4 ]; do
                : > "$HOST_TMP/gcc/f$n.c" || return 1
                j=1
                while [ "$j" -le 200 ]; do
                    printf 'double bench_%d_%d(double x) { double s = x; int i; for (i = 0; i < 100; i++) s = s * 1.000001 + i; return s; }\n' \
                        "$n" "$j" >> "$HOST_TMP/gcc/f$n.c" || return 1
                    j=$((j+1))
                done
                n=$((n+1))
            done ;;
        go)
            mkdir -p "$HOST_TMP/go" || return 1
            printf 'package main\n\nimport "fmt"\n\nfunc main() {\n s := 0.0\n for i := 0; i < 20000000; i++ { s += float64(i) * 1.000001 }\n fmt.Printf("%%.2f\\n", s)\n}\n' \
                > "$HOST_TMP/go/main.go" || return 1
            printf 'module bench\n\ngo 1.21\n' > "$HOST_TMP/go/go.mod" || return 1
            ( export GOCACHE="$HOST_TMP/go/gocache" GOPATH="$HOST_TMP/go/gopath" \
                     GOPROXY=off GOTOOLCHAIN=local
              cd "$HOST_TMP/go" && go build -o app . && test -x app ) ;;
    esac
}

host_once() { # host_once <bench>: one timed host rep
    local i
    case "$1" in
        spawn)
            i=0
            while [ "$i" -lt 100 ]; do
                /bin/true || return 1
                i=$((i+1))
            done ;;
        find)
            find "$ROOTFS/usr" -type f 2>/dev/null | wc -l ;;
        gzip)
            gzip -c "$HOST_TMP/gzip/input.bin" > /dev/null ;;
        tarcp)
            ( cd "$HOST_TMP/tarcp" && tar cf archive.tar src \
                && cp -r src copy && rm -rf copy archive.tar && test -d src ) ;;
        gitstatus)
            ( cd "$HOST_TMP/gitstatus/repo" && git status ) ;;
        node)
            node -e 'let s = 0; for (let i = 0; i < 20000000; i++) s += Math.sqrt(i); console.log(s.toFixed(2));' ;;
        go)
            ( export GOCACHE="$HOST_TMP/go/gocache" GOPATH="$HOST_TMP/go/gopath" \
                     GOPROXY=off GOTOOLCHAIN=local
              cd "$HOST_TMP/go" || exit 1
              rm -f app
              go build -o app . && test -x app ) ;;
        gcc)
            ( cd "$HOST_TMP/gcc" || exit 1
              rm -f f1.o f2.o f3.o f4.o
              gcc -O2 -c f1.c -o f1.o &
              gcc -O2 -c f2.c -o f2.o &
              gcc -O2 -c f3.c -o f3.o &
              gcc -O2 -c f4.c -o f4.o &
              wait
              test -f f1.o && test -f f2.o && test -f f3.o && test -f f4.o ) ;;
    esac
}

# --- optional apt install of git/gzip --------------------------------
maybe_install() {
    local pkgs=() proxy_opt=()
    if selected gitstatus && ! guest_tool_path git >/dev/null; then
        pkgs+=(git)
    fi
    if selected gzip && ! guest_tool_path gzip >/dev/null; then
        pkgs+=(gzip)
    fi
    [ "${#pkgs[@]}" -gt 0 ] || return 0
    if [ -n "${AIXODIA_APT_PROXY:-}" ]; then
        proxy_opt=(-o "Acquire::http::Proxy=$AIXODIA_APT_PROXY")
    fi
    echo "BENCH_INSTALL=1: apt-get install ${pkgs[*]} in guest (mutates rootfs)"
    run_guest "apt-get update" /usr/bin/apt-get update \
        -o Acquire::Languages=none "${proxy_opt[@]}"
    if [ "$LAST_OK" != "1" ]; then
        INSTALL_FAILED=1; fail=1; return 0
    fi
    run_guest "apt-get install ${pkgs[*]}" /usr/bin/apt-get install -y \
        --no-install-recommends "${pkgs[@]}" \
        -o Acquire::Languages=none "${proxy_opt[@]}"
    if [ "$LAST_OK" != "1" ]; then
        INSTALL_FAILED=1; fail=1
    fi
}

# --- one bench ---------------------------------------------------------
run_bench() {
    local name="$1" script rep start end rc
    local guest_times=() host_times=()
    local guest_min="" guest_med="" host_min="" host_med=""
    local ratio="" ratio_vs="" host_status="skipped" reason="" detail=""
    local guest_detail="" host_detail="" stats

    if ! selected "$name"; then
        if [ -n "$BENCH_ONLY" ] && ! in_list "$name" "$BENCH_ONLY"; then
            report_skip "$name" "excluded by BENCH_ONLY"
        else
            report_skip "$name" "excluded by BENCH_SKIP"
        fi
        return 0
    fi
    if ! check_guest_tools "$name"; then
        report_skip "$name" "$SKIP_REASON"
        return 0
    fi

    echo "--- $name (appine target $(appine_ratio "$name")x, $BENCH_REPS reps)"
    script=$(guest_setup_script "$name")
    echo "  guest setup (untimed)..."
    run_guest_script "$name setup" "$script"
    if [ "$LAST_OK" != "1" ]; then
        report "$name" failed "" "" "" "" "" "" 0 skipped \
            "guest setup failed (aixodia-run exit=$LAST_RC, no result=Exited(0))" ""
        fail=1
        return 0
    fi
    echo "  guest setup done (${LAST_ELAPSED}s)"

    script=$(guest_cmd_script "$name")
    rep=1
    while [ "$rep" -le "$BENCH_REPS" ]; do
        run_guest_script "$name guest rep $rep" "$script"
        if [ "$LAST_OK" != "1" ]; then
            reason="guest rep $rep failed (aixodia-run exit=$LAST_RC, no result=Exited(0))"
            break
        fi
        if ! validate_output "$name"; then
            reason="guest rep $rep produced unexpected output"
            echo "  FAIL $name guest rep $rep: unexpected output:"
            tail -5 "$OUT_FILE" | sed 's/^/    /'
            break
        fi
        guest_detail="$VALIDATE_DETAIL"
        guest_times+=("$LAST_ELAPSED")
        echo "  guest rep $rep/$BENCH_REPS: ${LAST_ELAPSED}s"
        rep=$((rep+1))
    done
    if [ -n "$reason" ]; then
        if [ "${#guest_times[@]}" -gt 0 ]; then
            stats=$(stats_min_median "${guest_times[@]}")
            guest_min=${stats%% *}; guest_med=${stats##* }
        fi
        report "$name" failed "$guest_min" "$guest_med" "" "" "" "" \
            "${#guest_times[@]}" skipped "$reason" "$guest_detail"
        fail=1
        return 0
    fi
    stats=$(stats_min_median "${guest_times[@]}")
    guest_min=${stats%% *}; guest_med=${stats##* }

    # Host baseline (never fails the run by itself).
    if [ "${BENCH_NO_HOST:-}" = "1" ]; then
        host_status="disabled"
    elif ! host_tool_ok "$name"; then
        host_status="skipped"
        reason="host baseline skipped: host tool/tree unavailable"
    elif ! host_setup "$name" >"$OUT_FILE" 2>"$ERR_FILE"; then
        host_status="failed"
        reason="host baseline setup failed"
        echo "  host setup failed:"; tail -5 "$ERR_FILE" | sed 's/^/    /'
    else
        host_status="ok"
        rep=1
        while [ "$rep" -le "$BENCH_REPS" ]; do
            start=$(now_s)
            host_once "$name" >"$OUT_FILE" 2>"$ERR_FILE"
            rc=$?
            end=$(now_s)
            if [ "$rc" -ne 0 ] || ! validate_output "$name"; then
                host_status="failed"
                reason="host baseline rep $rep failed (exit=$rc)"
                echo "  host rep $rep failed (exit=$rc):"
                tail -5 "$ERR_FILE" | sed 's/^/    /'
                host_times=()
                break
            fi
            host_detail="$VALIDATE_DETAIL"
            host_times+=("$(elapsed_s "$start" "$end")")
            echo "  host rep $rep/$BENCH_REPS: ${host_times[$((rep-1))]}s"
            rep=$((rep+1))
        done
        if [ "$host_status" = "ok" ]; then
            stats=$(stats_min_median "${host_times[@]}")
            host_min=${stats%% *}; host_med=${stats##* }
        fi
    fi

    if [ -n "$host_med" ]; then
        stats=$(awk -v g="$guest_med" -v h="$host_med" \
                    -v a="$(appine_ratio "$name")" \
            'BEGIN { if (h > 0) printf "%.4f %.4f", g / h, (g / h) / a }')
        if [ -n "$stats" ]; then
            ratio=${stats%% *}; ratio_vs=${stats##* }
        fi
    fi
    if [ -n "$guest_detail" ] || [ -n "$host_detail" ]; then
        detail="guest $guest_detail host $host_detail"
    fi
    report "$name" ok "$guest_min" "$guest_med" "$host_min" "$host_med" \
        "$ratio" "$ratio_vs" "${#guest_times[@]}" "$host_status" \
        "$reason" "$detail"
}

# --- main --------------------------------------------------------------
echo "bench: reps=$BENCH_REPS timeout=${BENCH_TIMEOUT}s steps=${AIXODIA_STEPS:-50000000000} host_arch=$(uname -m 2>/dev/null || echo unknown) guest_arch=arm64 (interpreter)"
echo "note: guest reps are fresh aixodia-run processes (cold-ish); Appine targets are warm in-session. Host is native x86_64 vs arm64 guest: ratios are indicative. See header."
if [ "${BENCH_INSTALL:-}" = "1" ]; then
    maybe_install
fi
for name in $ALL_BENCHES; do
    run_bench "$name"
done

if [ "$fail" -ne 0 ]; then
    echo "bench: FAIL"
    exit 1
fi
echo "bench: PASS"
