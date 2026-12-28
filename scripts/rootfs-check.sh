#!/usr/bin/env bash
# rootfs-check.sh -- validate Debian rootfs packaging for the aixodia
# local terminal, host-side only. Nothing is downloaded, built, or
# executed from the guest; this script only inspects files in an
# extracted rootfs directory. Companion to scripts/rootfs-smoke.sh,
# which actually runs guest code (shell basics + apt) and is slow.
#
# Usage:
#   bash scripts/rootfs-check.sh [ROOTFS] [--json] [--strict]
#   bash scripts/rootfs-check.sh ROOTFS --fix-local
#
# Rootfs resolution (first existing wins):
#   1. positional ROOTFS argument
#   2. $AIXODIA_ROOTFS
#   3. ./rootfs/debian13            (relative to the caller's cwd)
#   4. ~/workspace/aixodia-rootfs/debian13
# An explicitly given path (1 or 2) that does not exist is an error,
# not a silent fall-through to the next candidate.
#
# Environment:
#   AIXODIA_ROOTFS     Rootfs path (see resolution order above).
#   ROOTFS_CHECK_JSON  Set to 1 for JSON-lines output (same as --json).
#
# Severities:
#   error  Packaging gap that breaks basic guest operation (apt/dpkg/
#          shell/DNS/signature verification). Exit code 1.
#   warn   Degraded behaviour or noisy warnings in the guest (missing
#          _apt sandbox user, no machine-id, /tmp without sticky bit,
#          ...). Does not fail the run unless --strict is given.
#   info   Worth knowing, not a defect by itself (sudo absent,
#          hardlink counts, absolute symlinks that are fine inside
#          the guest but trap host-side tools).
#   ok     Check passed.
#
# Output: human-readable, grouped by section, with a summary of
# counts by severity. With --json (or ROOTFS_CHECK_JSON=1) stdout is
# JSON lines instead: one {"type":"check",...} object per check plus
# a final {"type":"summary",...} object. Fix messages then go to
# stderr so stdout stays parseable.
#
# Exit code: 0 if no errors (and, with --strict, no warnings),
# 1 if errors were found (or a --fix-local change failed),
# 2 for usage errors / no rootfs found.
#
# A fresh rootfs from the current packaging (release rootfs-debian13,
# debian13-arm64.tgz) is EXPECTED TO FAIL several checks today --
# that is the point of this script: it documents the packaging debt
# (missing /etc/passwd and /etc/group, no _apt user, empty dpkg
# status, ...) as a repeatable checklist instead of rediscovering it
# through apt warnings. A mutated rootfs that apt has already run in
# will look better than a fresh one; check a fresh extraction to see
# the true packaging state.
#
# --fix-local patches ONLY the rootfs directory given explicitly as
# the positional argument (it refuses to fix a default-discovered
# path), prints every change it makes, and is idempotent. It is for
# making test copies usable, NOT a substitute for fixing the rootfs
# packaging: it deliberately does not invent apt sources, keyrings,
# or dpkg status content, which remain errors for the packager.
#
# Dependencies: bash (>= 4.4) + coreutils only.
set -u

# --- arguments -------------------------------------------------------
JSON=0
[ "${ROOTFS_CHECK_JSON:-}" = "1" ] && JSON=1
STRICT=0
FIX=0
ROOTFS_ARG=""
while [ $# -gt 0 ]; do
    case "$1" in
        --json) JSON=1 ;;
        --strict) STRICT=1 ;;
        --fix-local) FIX=1 ;;
        -h|--help)
            sed -n '2,61p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        --)
            shift
            while [ $# -gt 0 ]; do
                if [ -n "$ROOTFS_ARG" ]; then
                    echo "rootfs-check: unexpected extra argument: $1" >&2
                    exit 2
                fi
                ROOTFS_ARG="$1"
                shift
            done
            break
            ;;
        -*)
            echo "rootfs-check: unknown option: $1" >&2
            echo "usage: bash scripts/rootfs-check.sh [ROOTFS] [--json] [--strict] [--fix-local]" >&2
            exit 2
            ;;
        *)
            if [ -n "$ROOTFS_ARG" ]; then
                echo "rootfs-check: unexpected extra argument: $1" >&2
                exit 2
            fi
            ROOTFS_ARG="$1"
            ;;
    esac
    shift
done

# --- locate the rootfs (never download or build anything) ------------
ROOTFS=""
ROOTFS_SOURCE=""
if [ -n "$ROOTFS_ARG" ]; then
    ROOTFS="$ROOTFS_ARG"
    ROOTFS_SOURCE="argument"
    if [ ! -d "$ROOTFS" ]; then
        echo "rootfs-check: rootfs directory does not exist: $ROOTFS" >&2
        exit 2
    fi
elif [ -n "${AIXODIA_ROOTFS:-}" ]; then
    ROOTFS="$AIXODIA_ROOTFS"
    ROOTFS_SOURCE="AIXODIA_ROOTFS"
    if [ ! -d "$ROOTFS" ]; then
        echo "rootfs-check: AIXODIA_ROOTFS directory does not exist: $ROOTFS" >&2
        exit 2
    fi
elif [ -d "./rootfs/debian13" ]; then
    ROOTFS="./rootfs/debian13"
    ROOTFS_SOURCE="discovered ./rootfs/debian13"
elif [ -d "$HOME/workspace/aixodia-rootfs/debian13" ]; then
    ROOTFS="$HOME/workspace/aixodia-rootfs/debian13"
    ROOTFS_SOURCE="discovered ~/workspace/aixodia-rootfs/debian13"
else
    echo "rootfs-check: no rootfs found. Looked for, in order:" >&2
    echo "  1. positional argument        (not given)" >&2
    echo "  2. \$AIXODIA_ROOTFS           (not set)" >&2
    echo "  3. ./rootfs/debian13          (missing)" >&2
    echo "  4. ~/workspace/aixodia-rootfs/debian13 (missing)" >&2
    echo "This script never downloads a rootfs; extract one first or pass its path." >&2
    exit 2
fi
# Canonicalise so prefix-stripping and safety checks are reliable.
ROOTFS=$(cd -- "$ROOTFS" 2>/dev/null && pwd -P) || {
    echo "rootfs-check: cannot enter rootfs directory: $ROOTFS" >&2
    exit 2
}

if [ "$FIX" -eq 1 ] && [ "$ROOTFS_SOURCE" != "argument" ]; then
    echo "rootfs-check: --fix-local requires the rootfs as an explicit positional argument;" >&2
    echo "refusing to fix a path found via $ROOTFS_SOURCE ($ROOTFS)." >&2
    echo "Re-run as: bash scripts/rootfs-check.sh $ROOTFS --fix-local" >&2
    exit 2
fi

# --- reporting -------------------------------------------------------
N_ERROR=0
N_WARN=0
N_INFO=0
N_OK=0

json_escape() {
    local s="$1"
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\t'/\\t}
    s=${s//$'\r'/\\r}
    s=${s//$'\n'/\\n}
    printf '%s' "$s"
}

report() {
    # report <severity> <name> <detail>
    local sev="$1" name="$2" detail="$3"
    case "$sev" in
        error) N_ERROR=$((N_ERROR + 1)) ;;
        warn)  N_WARN=$((N_WARN + 1)) ;;
        info)  N_INFO=$((N_INFO + 1)) ;;
        ok)    N_OK=$((N_OK + 1)) ;;
    esac
    if [ "$JSON" -eq 1 ]; then
        printf '{"type":"check","severity":"%s","name":"%s","detail":"%s"}\n' \
            "$sev" "$(json_escape "$name")" "$(json_escape "$detail")"
    else
        case "$sev" in
            error) printf 'ERROR %-24s %s\n' "$name" "$detail" ;;
            warn)  printf 'WARN  %-24s %s\n' "$name" "$detail" ;;
            info)  printf 'info  %-24s %s\n' "$name" "$detail" ;;
            ok)    printf 'ok    %-24s %s\n' "$name" "$detail" ;;
        esac
    fi
}

section() {
    [ "$JSON" -eq 1 ] && return 0
    printf '\n== %s ==\n' "$1"
}

# --- guest path resolution -------------------------------------------
# Resolve a guest-absolute path (given without the leading /) inside
# the rootfs, the way the guest kernel would: absolute symlink targets
# restart at the guest root, ".." cannot escape it. Host-side tools
# that simply follow symlinks would read the HOST's /usr/lib/... for a
# guest symlink like /etc/localtime -> /usr/share/zoneinfo/... and
# report false ok, so every content check goes through here.
# Echoes the host path; returns 1 if any component is missing, the
# path escapes the guest root, or symlinks loop.
guest_resolve() {
    local -a queue=() done=() tparts=()
    local comp target hostpath expansions=0
    IFS=/ read -ra queue <<< "$1"
    while [ "${#queue[@]}" -gt 0 ]; do
        comp="${queue[0]}"
        queue=("${queue[@]:1}")
        case "$comp" in
            ''|.) continue ;;
            ..)
                if [ "${#done[@]}" -gt 0 ]; then
                    unset 'done[-1]'
                else
                    return 1
                fi
                continue
                ;;
        esac
        done+=("$comp")
        hostpath="$ROOTFS/$(IFS=/; echo "${done[*]}")"
        if [ -L "$hostpath" ]; then
            expansions=$((expansions + 1))
            [ "$expansions" -gt 40 ] && return 1
            target=$(readlink -- "$hostpath") || return 1
            unset 'done[-1]'
            IFS=/ read -ra tparts <<< "$target"
            case "$target" in
                /*) done=() ;;
            esac
            queue=("${tparts[@]}" "${queue[@]}")
        elif [ ! -e "$hostpath" ]; then
            return 1
        fi
    done
    if [ "${#done[@]}" -eq 0 ]; then
        printf '%s\n' "$ROOTFS"
    else
        printf '%s/%s\n' "$ROOTFS" "$(IFS=/; echo "${done[*]}")"
    fi
}

# resolved_file <guest-rel-path>: echo host path if it resolves to a
# regular file inside the guest, else echo nothing and return 1.
resolved_file() {
    local p
    p=$(guest_resolve "$1") || return 1
    [ -f "$p" ] || return 1
    printf '%s\n' "$p"
}

resolved_dir() {
    local p
    p=$(guest_resolve "$1") || return 1
    [ -d "$p" ] || return 1
    printf '%s\n' "$p"
}

mode_of() { stat -c %a -- "$1" 2>/dev/null; }

first_line() {
    # first_line <file>: first line, CR stripped, may be empty
    local line=""
    IFS= read -r line < "$1" 2>/dev/null || true
    printf '%s' "${line%$'\r'}"
}

# --- --fix-local -----------------------------------------------------
FIX_CHANGES=0
FIX_FAILED=0

fix_note() {
    # Every change is printed, never silent. In JSON mode fixes go to
    # stderr so stdout remains pure JSON lines.
    if [ "$JSON" -eq 1 ]; then
        printf 'fix: %s\n' "$1" >&2
    else
        printf 'fix: %s\n' "$1"
    fi
}

fix_mkdir() {
    # fix_mkdir <guest-rel-dir> [mode]
    local rel="$1" mode="${2:-}" host="$ROOTFS/$1"
    if [ -d "$host" ] && [ ! -L "$host" ]; then
        return 0
    fi
    if [ -e "$host" ] || [ -L "$host" ]; then
        fix_note "FAILED: /$rel exists but is not a directory; left alone"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
    if mkdir -p -- "$host" 2>/dev/null; then
        FIX_CHANGES=$((FIX_CHANGES + 1))
        fix_note "created directory /$rel"
        if [ -n "$mode" ]; then
            chmod "$mode" -- "$host" 2>/dev/null || true
        fi
    else
        fix_note "FAILED: cannot create directory /$rel (permissions?)"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
}

fix_mode() {
    # fix_mode <guest-rel-path> <wanted-mode>
    local rel="$1" want="$2" host="$ROOTFS/$1" have
    [ -e "$host" ] || return 0
    have=$(mode_of "$host")
    if [ "$have" != "$want" ]; then
        if chmod "$want" -- "$host" 2>/dev/null; then
            FIX_CHANGES=$((FIX_CHANGES + 1))
            fix_note "chmod /$rel $have -> $want"
        else
            fix_note "FAILED: cannot chmod /$rel to $want (permissions?)"
            FIX_FAILED=$((FIX_FAILED + 1))
        fi
    fi
}

fix_write_new() {
    # fix_write_new <guest-rel-path> <mode> <content>
    # Creates the file only if missing; never overwrites.
    local rel="$1" mode="$2" content="$3" host="$ROOTFS/$1"
    if [ -L "$host" ]; then
        fix_note "FAILED: /$rel is a symlink; refusing to write through it"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
    [ -e "$host" ] && return 0
    mkdir -p -- "$(dirname -- "$host")" 2>/dev/null || true
    if printf '%s' "$content" > "$host" 2>/dev/null; then
        chmod "$mode" -- "$host" 2>/dev/null || true
        FIX_CHANGES=$((FIX_CHANGES + 1))
        fix_note "created /$rel"
    else
        fix_note "FAILED: cannot create /$rel (permissions?)"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
}

fix_ensure_entry() {
    # fix_ensure_entry <guest-rel-file> <entry-name> <full-line>
    # Appends the line if no "<name>:" entry exists yet. Idempotent.
    local rel="$1" name="$2" line="$3" host="$ROOTFS/$1" existed=0
    [ -e "$host" ] && existed=1
    if [ -L "$host" ]; then
        fix_note "FAILED: /$rel is a symlink; refusing to append through it"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
    if [ -f "$host" ] && grep -q "^${name}:" -- "$host" 2>/dev/null; then
        return 0
    fi
    mkdir -p -- "$(dirname -- "$host")" 2>/dev/null || true
    # Keep entries on their own line even if the file lacks a
    # trailing newline.
    if [ -s "$host" ] && [ -n "$(tail -c 1 -- "$host" 2>/dev/null)" ]; then
        printf '\n' >> "$host" 2>/dev/null || true
    fi
    if printf '%s\n' "$line" >> "$host" 2>/dev/null; then
        # Only set the mode on a file we just created; never silently
        # re-mode an existing file.
        [ "$existed" -eq 0 ] && chmod 644 -- "$host" 2>/dev/null || true
        FIX_CHANGES=$((FIX_CHANGES + 1))
        fix_note "added $name entry to /$rel"
    else
        fix_note "FAILED: cannot append $name entry to /$rel (permissions?)"
        FIX_FAILED=$((FIX_FAILED + 1))
        return 1
    fi
}

run_fix_local() {
    local d root_shell hn mid
    # Safety: never patch a host root or home directory by mistake,
    # and only patch something that at least looks like a rootfs.
    case "$ROOTFS" in
        /|"$HOME")
            echo "rootfs-check: refusing --fix-local on $ROOTFS" >&2
            exit 2
            ;;
    esac
    if [ ! -d "$ROOTFS/usr" ]; then
        echo "rootfs-check: $ROOTFS has no usr/ directory; not a rootfs, refusing --fix-local" >&2
        exit 2
    fi
    # Writing through a symlinked directory could escape the guest
    # root onto the host; refuse if any directory we touch is one.
    for d in etc var var/lib var/lib/dpkg var/cache var/cache/apt \
             var/cache/apt/archives var/lib/apt var/lib/apt/lists \
             tmp root proc sys dev dev/pts; do
        if [ -L "$ROOTFS/$d" ]; then
            echo "rootfs-check: /$d in $ROOTFS is a symlink; refusing --fix-local" >&2
            exit 2
        fi
    done

    fix_note "patching $ROOTFS (explicit argument); every change is listed"
    # Created dirs/files get conventional modes regardless of the
    # caller's umask; /tmp and /root are chmodded explicitly below.
    umask 022
    fix_mkdir etc

    # /etc/passwd: root + _apt sandbox user + nobody. Root shell is
    # /bin/bash when the rootfs ships it, else /bin/sh.
    root_shell=/bin/sh
    [ -e "$ROOTFS/usr/bin/bash" ] && root_shell=/bin/bash
    fix_ensure_entry etc/passwd root \
        "root:x:0:0:root:/root:$root_shell"
    fix_ensure_entry etc/passwd _apt \
        "_apt:x:100:65534::/nonexistent:/usr/sbin/nologin"
    fix_ensure_entry etc/passwd nobody \
        "nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin"
    # /etc/group: root, nogroup (the _apt user's primary group on
    # stock Debian), plus an _apt group for completeness.
    fix_ensure_entry etc/group root "root:x:0:"
    fix_ensure_entry etc/group nogroup "nogroup:x:65534:"
    fix_ensure_entry etc/group _apt "_apt:x:100:"

    # Hostname / hosts. An empty hostname file is removed first so
    # fix_write_new (create-only) can replace it.
    if [ ! -s "$ROOTFS/etc/hostname" ] && [ ! -L "$ROOTFS/etc/hostname" ]; then
        [ -e "$ROOTFS/etc/hostname" ] && rm -f -- "$ROOTFS/etc/hostname"
        fix_write_new etc/hostname 644 "aixodia
"
    fi
    hn=$(first_line "$ROOTFS/etc/hostname")
    [ -n "$hn" ] || hn=aixodia
    if [ ! -e "$ROOTFS/etc/hosts" ]; then
        fix_write_new etc/hosts 644 "127.0.0.1 localhost
127.0.1.1 $hn
::1 localhost ip6-localhost ip6-loopback
"
    else
        if ! grep -Eq '^[0-9.]+[[:space:]]+([^[:space:]]+[[:space:]]+)*localhost([[:space:]]|$)' \
                -- "$ROOTFS/etc/hosts" 2>/dev/null; then
            fix_ensure_entry etc/hosts "127.0.0.1" "127.0.0.1 localhost"
        fi
        if ! grep -q "[[:space:]]$hn\([[:space:]]\|\$\)" -- "$ROOTFS/etc/hosts" 2>/dev/null; then
            fix_ensure_entry etc/hosts "127.0.1.1" "127.0.1.1 $hn"
        fi
    fi

    # DNS: placeholder only, and only if missing entirely. The real
    # resolver must be injected by the host/Android side at runtime.
    if [ ! -e "$ROOTFS/etc/resolv.conf" ]; then
        fix_write_new etc/resolv.conf 644 "# aixodia placeholder: host/Android should inject real DNS here
nameserver 1.1.1.1
"
        fix_note "/etc/resolv.conf is a PLACEHOLDER (1.1.1.1); host/Android must inject real DNS"
    fi

    # dpkg/apt state directories. The status file is created empty
    # only; inventing package records is the packager's job, and the
    # dpkg-status check will keep failing until it is populated.
    fix_mkdir var/lib/dpkg/status.d
    fix_write_new var/lib/dpkg/status 644 ""
    fix_mkdir var/cache/apt/archives/partial
    fix_mkdir var/lib/apt/lists/partial

    # Mountpoint / scratch directories and their modes.
    fix_mkdir proc
    fix_mkdir sys
    fix_mkdir dev/pts
    fix_mkdir tmp 1777
    fix_mode tmp 1777
    fix_mkdir root 700
    fix_mode root 700

    # machine-id: generate only if missing or empty; an existing
    # (even invalid) value is left alone.
    if [ ! -s "$ROOTFS/etc/machine-id" ]; then
        mid=""
        if [ -r /proc/sys/kernel/random/uuid ]; then
            mid=$(tr -d '-' < /proc/sys/kernel/random/uuid 2>/dev/null)
        fi
        if [ -z "$mid" ] && [ -r /dev/urandom ]; then
            mid=$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
        fi
        if [ -n "$mid" ]; then
            # Remove an empty placeholder file so fix_write_new acts.
            [ -e "$ROOTFS/etc/machine-id" ] && rm -f -- "$ROOTFS/etc/machine-id"
            fix_write_new etc/machine-id 644 "$mid
"
        else
            fix_note "FAILED: cannot generate machine-id (no uuid source)"
            FIX_FAILED=$((FIX_FAILED + 1))
        fi
    fi

    if [ "$FIX_CHANGES" -eq 0 ] && [ "$FIX_FAILED" -eq 0 ]; then
        fix_note "no changes needed (already patched; fix is idempotent)"
    else
        fix_note "$FIX_CHANGES change(s) made, $FIX_FAILED failure(s)"
    fi
    fix_note "apt sources, keyrings and dpkg status content are NOT invented here; see errors below"
}

if [ "$JSON" -eq 0 ]; then
    printf 'rootfs: %s (via %s)\n' "$ROOTFS" "$ROOTFS_SOURCE"
    printf 'host-side inspection only; no guest code is executed\n'
    [ "$STRICT" -eq 1 ] && printf 'strict mode: warnings also fail the run\n'
fi
[ "$FIX" -eq 1 ] && run_fix_local

# --- checks: identity ------------------------------------------------
section "identity"

p=$(resolved_file etc/os-release) || p=""
if [ -z "$p" ]; then
    report error os-release "/etc/os-release missing or dangling; guest cannot identify itself"
elif grep -Eq '^ID=debian[[:space:]]*$' -- "$p" 2>/dev/null; then
    pretty=$(grep -m1 '^PRETTY_NAME=' -- "$p" 2>/dev/null | cut -d= -f2- | tr -d '"')
    report ok os-release "Debian (${pretty:-no PRETTY_NAME})"
elif grep -Eq '^ID_LIKE=.*debian' -- "$p" 2>/dev/null; then
    report warn os-release "ID is not debian but ID_LIKE mentions debian (derivative rootfs?)"
else
    report error os-release "/etc/os-release does not identify as Debian (wrong rootfs?)"
fi

p=$(resolved_file etc/hostname) || p=""
hn=""
[ -n "$p" ] && hn=$(first_line "$p")
if [ -n "$hn" ]; then
    report ok hostname "/etc/hostname is '$hn'"
else
    report warn hostname "/etc/hostname missing or empty; guest hostname unset"
fi

p=$(resolved_file etc/hosts) || p=""
if [ -z "$p" ]; then
    report warn hosts "/etc/hosts missing; localhost and hostname will not resolve"
elif grep -Eq '^[0-9.]+[[:space:]]+([^[:space:]]+[[:space:]]+)*localhost([[:space:]]|$)' -- "$p" 2>/dev/null; then
    report ok hosts "/etc/hosts present with localhost entry"
else
    report warn hosts "/etc/hosts present but has no localhost entry"
fi

p=$(resolved_file etc/machine-id) || p=""
mid=""
[ -n "$p" ] && mid=$(first_line "$p")
if [ -z "$p" ]; then
    report warn machine-id "/etc/machine-id missing; systemd/dbus identity unset"
elif printf '%s' "$mid" | grep -Eq '^[0-9a-f]{32}$'; then
    report ok machine-id "/etc/machine-id present (32 hex chars)"
elif [ "$mid" = "uninitialized" ]; then
    report warn machine-id "/etc/machine-id is 'uninitialized'; will be generated on first boot if anything does that"
else
    report warn machine-id "/etc/machine-id present but not 32 lowercase hex chars: '$mid'"
fi

p=$(resolved_file etc/timezone) || p=""
tz=""
[ -n "$p" ] && tz=$(first_line "$p")
if [ -n "$tz" ]; then
    report ok timezone "/etc/timezone is '$tz'"
elif p=$(resolved_file etc/localtime) && [ -n "$p" ]; then
    report ok timezone "/etc/localtime resolves inside the guest"
elif [ -L "$ROOTFS/etc/localtime" ]; then
    report warn timezone "/etc/localtime is a dangling symlink inside the guest; timezone unset"
else
    report warn timezone "no /etc/timezone and no /etc/localtime; guest clock zone unset (likely UTC)"
fi

p=$(resolved_file etc/locale.gen) || p=""
if [ -z "$p" ]; then
    report warn locale-gen "/etc/locale.gen missing; no locales can be generated"
elif grep -Ev '^[[:space:]]*(#|$)' -- "$p" 2>/dev/null | grep -q .; then
    report ok locale-gen "/etc/locale.gen has at least one enabled locale"
else
    report warn locale-gen "/etc/locale.gen present but every locale is commented out"
fi

p=$(resolved_file etc/default/locale) || p=""
lang=""
if [ -n "$p" ]; then
    lang=$(grep -m1 '^LANG=' -- "$p" 2>/dev/null | cut -d= -f2- | tr -d '"')
fi
if [ -n "$lang" ]; then
    report ok default-locale "LANG=$lang in /etc/default/locale"
else
    report info default-locale "no LANG in /etc/default/locale; guest falls back to C/C.UTF-8"
fi

# --- checks: users ---------------------------------------------------
section "users"

passwd_p=$(resolved_file etc/passwd) || passwd_p=""
if [ -z "$passwd_p" ]; then
    report error passwd "/etc/passwd missing; no user database (apt/dpkg/shell all assume one)"
    report info passwd-root "not checked: /etc/passwd missing"
    report warn passwd-apt-user "no _apt sandbox user; apt will warn and download unsandboxed as root"
    report info passwd-nobody "not checked: /etc/passwd missing"
else
    report ok passwd "/etc/passwd present"
    if grep -q '^root:' -- "$passwd_p" 2>/dev/null; then
        report ok passwd-root "root entry present"
    else
        report error passwd-root "/etc/passwd has no root entry"
    fi
    if grep -q '^_apt:' -- "$passwd_p" 2>/dev/null; then
        report ok passwd-apt-user "_apt sandbox user present"
    else
        report warn passwd-apt-user "no _apt sandbox user; apt will warn and download unsandboxed as root"
    fi
    if grep -q '^nobody:' -- "$passwd_p" 2>/dev/null; then
        report ok passwd-nobody "nobody entry present"
    else
        report info passwd-nobody "no nobody entry; some daemons/tools expect one"
    fi
fi

group_p=$(resolved_file etc/group) || group_p=""
if [ -z "$group_p" ]; then
    report error group "/etc/group missing; no group database"
    report info group-root "not checked: /etc/group missing"
    report info group-nogroup "not checked: /etc/group missing"
    report info group-apt "not checked: /etc/group missing"
else
    report ok group "/etc/group present"
    if grep -q '^root:' -- "$group_p" 2>/dev/null; then
        report ok group-root "root group present"
    else
        report warn group-root "/etc/group has no root group"
    fi
    if grep -q '^nogroup:' -- "$group_p" 2>/dev/null; then
        report ok group-nogroup "nogroup present (_apt primary group on stock Debian)"
    else
        report warn group-nogroup "/etc/group has no nogroup; _apt/nobody primary group unresolvable"
    fi
    if grep -q '^_apt:' -- "$group_p" 2>/dev/null; then
        report ok group-apt "_apt group present"
    else
        report info group-apt "no _apt group (stock Debian uses nogroup for _apt; --fix-local adds one)"
    fi
fi

p=$(resolved_file etc/shadow) || p=""
if [ -z "$p" ]; then
    report warn shadow "/etc/shadow missing; password auth impossible (warn only: may be intentional)"
else
    m=$(mode_of "$p")
    case "$m" in
        600|640|0) report ok shadow "/etc/shadow present, mode $m" ;;
        *) report warn shadow "/etc/shadow present but mode $m is group/world-accessible (want 600 or 640)" ;;
    esac
fi

p=$(resolved_dir root) || p=""
if [ -z "$p" ]; then
    report warn root-home "/root missing; root has no home directory"
    report info root-home-mode "not checked: /root missing"
else
    report ok root-home "/root present"
    m=$(mode_of "$p")
    if [ "$m" = "700" ]; then
        report ok root-home-mode "/root mode 700"
    else
        report warn root-home-mode "/root mode is $m, want 700"
    fi
fi

if p=$(resolved_dir home) && [ -n "$p" ]; then
    report ok home-dir "/home present"
else
    report warn home-dir "/home missing; user home directories have nowhere to live"
fi

# --- checks: network and apt -----------------------------------------
section "network and apt"

p=$(resolved_file etc/resolv.conf) || p=""
if [ -z "$p" ]; then
    report error resolv-conf "/etc/resolv.conf missing; DNS resolution will fail (apt included)"
elif [ ! -s "$p" ]; then
    report error resolv-conf "/etc/resolv.conf is empty; DNS resolution will fail (apt included)"
elif grep -q 'aixodia placeholder' -- "$p" 2>/dev/null; then
    report warn resolv-conf "/etc/resolv.conf is the --fix-local placeholder (1.1.1.1); host/Android must inject real DNS"
elif grep -q '^nameserver[[:space:]]' -- "$p" 2>/dev/null; then
    ns=$(grep -m1 '^nameserver[[:space:]]' -- "$p" 2>/dev/null | awk '{print $2}')
    report ok resolv-conf "/etc/resolv.conf present, first nameserver $ns"
else
    report warn resolv-conf "/etc/resolv.conf present but has no nameserver line"
fi

# apt sources: sources.list and/or sources.list.d/*.{list,sources}
sources_found=""
sources_files=""
p=$(resolved_file etc/apt/sources.list) || p=""
if [ -n "$p" ]; then
    sources_files="$p"
    if grep -Eq '^[[:space:]]*deb[[:space:]]' -- "$p" 2>/dev/null; then
        sources_found="/etc/apt/sources.list"
    fi
fi
if [ -d "$ROOTFS/etc/apt/sources.list.d" ]; then
    for f in "$ROOTFS"/etc/apt/sources.list.d/*.list \
             "$ROOTFS"/etc/apt/sources.list.d/*.sources; do
        [ -f "$f" ] || continue
        sources_files="$sources_files $f"
        if [ -z "$sources_found" ] && \
           grep -Eq '^[[:space:]]*deb[[:space:]]|^URIs:' -- "$f" 2>/dev/null; then
            sources_found="/etc/apt/sources.list.d/$(basename -- "$f")"
        fi
    done
fi
if [ -n "$sources_found" ]; then
    report ok apt-sources "apt sources configured in $sources_found"
else
    report error apt-sources "no deb entries in /etc/apt/sources.list or sources.list.d; apt has nowhere to fetch from (packaging must provide these)"
fi

# apt signature keyrings: default archive keyring, trusted.gpg.d, or
# a Signed-By: path referenced from a .sources file.
keyring_found=""
p=$(resolved_file usr/share/keyrings/debian-archive-keyring.gpg) || p=""
if [ -n "$p" ] && [ -s "$p" ]; then
    keyring_found="/usr/share/keyrings/debian-archive-keyring.gpg"
fi
if [ -z "$keyring_found" ] && [ -d "$ROOTFS/etc/apt/trusted.gpg.d" ]; then
    for f in "$ROOTFS"/etc/apt/trusted.gpg.d/*.gpg \
             "$ROOTFS"/etc/apt/trusted.gpg.d/*.asc; do
        if [ -f "$f" ] && [ -s "$f" ]; then
            keyring_found="/etc/apt/trusted.gpg.d/$(basename -- "$f")"
            break
        fi
    done
fi
if [ -z "$keyring_found" ] && [ -n "$sources_files" ]; then
    # shellcheck disable=SC2086 # sources_files is a deliberate word list
    signed_by=$(grep -h -i '^Signed-By:' $sources_files 2>/dev/null | head -n 1 | cut -d: -f2- | tr -d ' \r')
    if [ -n "$signed_by" ]; then
        p=$(resolved_file "${signed_by#/}") || p=""
        if [ -n "$p" ] && [ -s "$p" ]; then
            keyring_found="$signed_by (via Signed-By)"
        fi
    fi
fi
if [ -n "$keyring_found" ]; then
    report ok apt-keyring "apt signature keyring present: $keyring_found"
else
    report error apt-keyring "no Debian archive keyring found; apt signature verification will fail (packaging must provide it)"
fi

p=$(resolved_file etc/ssl/certs/ca-certificates.crt) || p=""
if [ -n "$p" ] && [ -s "$p" ]; then
    report ok ca-certificates "/etc/ssl/certs/ca-certificates.crt present and non-empty"
elif [ -n "$p" ]; then
    report warn ca-certificates "/etc/ssl/certs/ca-certificates.crt is empty; TLS verification will fail"
else
    report warn ca-certificates "/etc/ssl/certs/ca-certificates.crt missing; https apt/curl/wget verification will fail"
fi

p=$(resolved_file var/lib/dpkg/status) || p=""
if [ -z "$p" ]; then
    report error dpkg-status "/var/lib/dpkg/status missing; dpkg has no package database"
elif [ ! -s "$p" ]; then
    report error dpkg-status "/var/lib/dpkg/status is empty; dpkg thinks nothing is installed while /usr is populated (packaging must populate it)"
elif grep -q '^Package:' -- "$p" 2>/dev/null; then
    npkg=$(grep -c '^Package:' -- "$p" 2>/dev/null)
    report ok dpkg-status "/var/lib/dpkg/status present with $npkg package record(s)"
else
    report warn dpkg-status "/var/lib/dpkg/status non-empty but has no Package: records"
fi

if p=$(resolved_dir var/lib/dpkg/status.d) && [ -n "$p" ]; then
    report ok dpkg-status-d "/var/lib/dpkg/status.d present"
else
    report warn dpkg-status-d "/var/lib/dpkg/status.d missing; dpkg trigger/status fragments have nowhere to go"
fi

if p=$(resolved_dir var/cache/apt/archives/partial) && [ -n "$p" ]; then
    report ok apt-archives-partial "/var/cache/apt/archives/partial present"
else
    report warn apt-archives-partial "/var/cache/apt/archives/partial missing; apt downloads may fail"
fi

if p=$(resolved_dir var/lib/apt/lists/partial) && [ -n "$p" ]; then
    report ok apt-lists-partial "/var/lib/apt/lists/partial present"
else
    report warn apt-lists-partial "/var/lib/apt/lists/partial missing; apt-get update may fail"
fi

# --- checks: core binaries -------------------------------------------
section "core binaries"

for spec in "apt-get usr/bin/apt-get" "dpkg usr/bin/dpkg" "sh usr/bin/sh"; do
    set -- $spec
    bin_name="$1" bin_rel="$2"
    p=$(resolved_file "$bin_rel") || p=""
    if [ -z "$p" ]; then
        report error "bin-$bin_name" "/$bin_rel missing or dangling"
    elif [ -x "$p" ]; then
        report ok "bin-$bin_name" "/$bin_rel present and executable"
    else
        report error "bin-$bin_name" "/$bin_rel present but not executable (mode $(mode_of "$p"))"
    fi
done

p=$(resolved_file usr/bin/bash) || p=""
if [ -n "$p" ] && [ -x "$p" ]; then
    report ok bin-bash "/usr/bin/bash present and executable"
else
    report info bin-bash "/usr/bin/bash absent; root shell and scripts must use /bin/sh"
fi

p=$(resolved_file lib/ld-linux-aarch64.so.1) || p=""
if [ -z "$p" ]; then
    p=$(resolved_file usr/lib/ld-linux-aarch64.so.1) || p=""
fi
if [ -n "$p" ]; then
    report ok elf-loader "aarch64 dynamic loader present (ld-linux-aarch64.so.1)"
else
    report error elf-loader "ld-linux-aarch64.so.1 not found via /lib or /usr/lib; no dynamically linked guest binary can start"
fi

# ELF e_machine of apt-get: offset 18, little-endian; 183 = AArch64.
p=$(resolved_file usr/bin/apt-get) || p=""
if [ -z "$p" ]; then
    report info apt-get-arch "not checked: /usr/bin/apt-get missing"
else
    read -r b0 b1 <<EOF
$(od -An -tu1 -j 18 -N 2 -- "$p" 2>/dev/null)
EOF
    if [ "${b0:-}" = "183" ] && [ "${b1:-}" = "0" ]; then
        report ok apt-get-arch "/usr/bin/apt-get is AArch64 (e_machine 183)"
    elif [ -n "${b0:-}" ]; then
        report warn apt-get-arch "/usr/bin/apt-get e_machine bytes are ${b0} ${b1:-?}, not AArch64 (183 0); wrong-architecture rootfs?"
    else
        report info apt-get-arch "could not read ELF header of /usr/bin/apt-get (script or truncated?)"
    fi
fi

for bin_name in su sudo; do
    p=$(resolved_file "usr/bin/$bin_name") || p=""
    if [ -z "$p" ]; then
        report info "setuid-$bin_name" "/usr/bin/$bin_name absent (normal for sudo; su usually ships with util-linux)"
    elif [ -u "$p" ]; then
        report ok "setuid-$bin_name" "/usr/bin/$bin_name present with setuid bit"
    else
        report warn "setuid-$bin_name" "/usr/bin/$bin_name present but setuid bit lost (mode $(mode_of "$p")); privilege escalation will not work"
    fi
done

# --- checks: filesystem layout ---------------------------------------
section "filesystem layout"

for spec in "bin usr/bin" "lib usr/lib" "sbin usr/sbin"; do
    set -- $spec
    link_name="$1" link_want="$2"
    if [ -L "$ROOTFS/$link_name" ]; then
        target=$(readlink -- "$ROOTFS/$link_name")
        case "$target" in
            "$link_want"|"/$link_want"|"./$link_want")
                report ok "usrmerge-$link_name" "/$link_name -> $target (usrmerge)"
                ;;
            *)
                report warn "usrmerge-$link_name" "/$link_name -> $target, expected $link_want"
                ;;
        esac
    elif [ -d "$ROOTFS/$link_name" ]; then
        report warn "usrmerge-$link_name" "/$link_name is a real directory, not a usrmerge symlink to $link_want"
    else
        report error "usrmerge-$link_name" "/$link_name missing; /$link_name/* paths will not resolve"
    fi
done

p=$(resolved_dir tmp) || p=""
if [ -z "$p" ]; then
    report error tmp-dir "/tmp missing"
    report info tmp-mode "not checked: /tmp missing"
else
    report ok tmp-dir "/tmp present"
    m=$(mode_of "$p")
    if [ "$m" = "1777" ]; then
        report ok tmp-mode "/tmp mode 1777 (sticky, world-writable)"
    else
        report warn tmp-mode "/tmp mode is $m, want 1777 (sticky bit + world-writable)"
    fi
fi

for d in proc sys; do
    if p=$(resolved_dir "$d") && [ -n "$p" ]; then
        report ok "mountpoint-$d" "/$d mountpoint directory present"
    else
        report warn "mountpoint-$d" "/$d mountpoint directory missing; runtime cannot mount/synthesize /$d there"
    fi
done

for dev in null zero ptmx; do
    p=$(guest_resolve "dev/$dev") || p=""
    if [ -n "$p" ] && [ -c "$p" ]; then
        report ok "dev-$dev" "/dev/$dev present as character device"
    elif [ -n "$p" ]; then
        report warn "dev-$dev" "/dev/$dev exists but is not a character device"
    else
        report warn "dev-$dev" "/dev/$dev missing from packaging (fine only if the runtime synthesizes it)"
    fi
done

if p=$(resolved_dir dev/pts) && [ -n "$p" ]; then
    report ok dev-pts "/dev/pts present"
else
    report warn dev-pts "/dev/pts missing; pty allocation may fail unless the runtime synthesizes it"
fi

# Absolute symlinks: normal inside a guest, but they escape the guest
# root when a host tool follows them naively. Sample /etc and
# /usr/bin (top level) and verify each absolute link still resolves
# to something inside the guest.
abs_count=0
abs_bad=0
abs_examples=""
sample_count=0
while IFS= read -r link; do
    [ -n "$link" ] || continue
    sample_count=$((sample_count + 1))
    target=$(readlink -- "$link" 2>/dev/null) || continue
    case "$target" in
        /*)
            abs_count=$((abs_count + 1))
            rel="${link#"$ROOTFS"/}"
            if ! guest_resolve "$rel" >/dev/null 2>&1; then
                abs_bad=$((abs_bad + 1))
                if [ "$abs_bad" -le 3 ]; then
                    abs_examples="$abs_examples /$rel->$target"
                fi
            fi
            ;;
    esac
done <<EOF
$(find "$ROOTFS/etc" "$ROOTFS/usr/bin" -maxdepth 1 -type l 2>/dev/null | head -n 300)
EOF
if [ "$sample_count" -eq 0 ]; then
    report info absolute-symlinks "no symlinks sampled in /etc or /usr/bin"
elif [ "$abs_bad" -gt 0 ]; then
    report warn absolute-symlinks "$abs_bad of $abs_count sampled absolute symlink(s) dangle inside the guest:$abs_examples"
else
    report info absolute-symlinks "$abs_count absolute symlink(s) in sample of $sample_count (/etc, /usr/bin); all resolve inside the guest, but host tools must not follow them naively"
fi

# Ownership sanity on key paths: a packaged rootfs should be
# root-owned. Non-root ownership can be legitimate under Android uid
# mapping, hence warn, not error.
own_bad=""
for rel in . etc usr var usr/bin/apt-get var/lib/dpkg; do
    if [ "$rel" = "." ]; then
        p="$ROOTFS"
    else
        p=$(guest_resolve "$rel") || continue
    fi
    uid=$(stat -c %u -- "$p" 2>/dev/null) || continue
    if [ "$uid" != "0" ]; then
        own_bad="$own_bad /$rel(uid=$uid)"
    fi
done
if [ -n "$own_bad" ]; then
    report warn ownership "non-root-owned key path(s):$own_bad (expected only under Android uid mapping)"
else
    report ok ownership "key paths (/, /etc, /usr, /var, apt-get, dpkg dir) are root-owned"
fi

# Hardlinks: informational; a tarball extraction that broke hardlinks
# still works, just wastes space, so this never warns.
if [ -d "$ROOTFS/usr/bin" ]; then
    nlinks=$(find "$ROOTFS/usr/bin" -maxdepth 1 -type f -links +1 2>/dev/null | wc -l)
    nlinks=${nlinks//[[:space:]]/}
    report info hardlinks "$nlinks hardlinked file(s) sampled in /usr/bin (informational only)"
else
    report info hardlinks "not checked: /usr/bin missing"
fi

# --- checks: packaging completeness (build-rootfs.sh output) --------
section "packaging completeness"

# Prebuilt apt cache: without it the first guest apt run spends
# minutes regenerating pkgcache.bin in the interpreter.
p=$(resolved_file var/cache/apt/pkgcache.bin) || p=""
if [ -n "$p" ] && [ -s "$p" ]; then
    report ok apt-pkgcache "/var/cache/apt/pkgcache.bin prebuilt ($(stat -c %s -- "$p") bytes)"
else
    report warn apt-pkgcache "no prebuilt pkgcache.bin; first guest apt run regenerates it slowly (scripts/build-rootfs.sh prebuilds it)"
fi

# dpkg files-lists: empty .list placeholders (the old
# rootfs-package-fix.sh debt) mean base-package upgrades cannot
# remove old files. Real lists come from the .debs.
if [ -d "$ROOTFS/var/lib/dpkg/info" ]; then
    n_list=$(find "$ROOTFS/var/lib/dpkg/info" -maxdepth 1 -name '*.list' | wc -l)
    n_empty=$(find "$ROOTFS/var/lib/dpkg/info" -maxdepth 1 -name '*.list' -size 0 | wc -l)
    n_list=${n_list//[[:space:]]/}; n_empty=${n_empty//[[:space:]]/}
    if [ "$n_list" -eq 0 ]; then
        report warn dpkg-info-lists "no /var/lib/dpkg/info/*.list files; dpkg cannot remove base-package files on upgrade"
    elif [ "$n_empty" -gt 0 ]; then
        report warn dpkg-info-lists "$n_empty of $n_list dpkg .list file(s) are empty placeholders; those upgrades will not remove old files"
    else
        report ok dpkg-info-lists "$n_list dpkg .list file(s), none empty"
    fi
else
    report warn dpkg-info-lists "/var/lib/dpkg/info missing"
fi

p=$(resolved_file usr/bin/awk) || p=""
if [ -n "$p" ]; then
    report ok bin-awk "/usr/bin/awk resolves (alternatives link present)"
else
    report warn bin-awk "/usr/bin/awk missing or dangling; mawk ships without the alternatives link in the old packaging"
fi

# Lists freshness: stale lists 404 when the pool rotates.
newest_list=""
for f in "$ROOTFS"/var/lib/apt/lists/*_InRelease; do
    [ -f "$f" ] || continue
    if [ -z "$newest_list" ] || [ "$f" -nt "$newest_list" ]; then
        newest_list="$f"
    fi
done
if [ -z "$newest_list" ]; then
    report warn apt-lists-age "no apt InRelease lists shipped; first guest apt-get update must fetch everything"
else
    age_days=$(( ( $(date +%s) - $(stat -c %Y -- "$newest_list") ) / 86400 ))
    if [ "$age_days" -gt 30 ]; then
        report warn apt-lists-age "newest apt list is ${age_days}d old; pool rotation may 404 installs until apt-get update"
    else
        report ok apt-lists-age "newest apt list is ${age_days}d old"
    fi
fi

p=$(resolved_file usr/bin/whiptail) || p=""
if [ -n "$p" ]; then
    report ok debconf-frontend "whiptail present; debconf Dialog frontend can ask package questions"
else
    report info debconf-frontend "whiptail absent; debconf Dialog frontend falls back (Readline/Noninteractive)"
fi

# --- summary ---------------------------------------------------------
TOTAL=$((N_ERROR + N_WARN + N_INFO + N_OK))
FAIL=0
[ "$N_ERROR" -gt 0 ] && FAIL=1
[ "$STRICT" -eq 1 ] && [ "$N_WARN" -gt 0 ] && FAIL=1
[ "$FIX_FAILED" -gt 0 ] && FAIL=1

if [ "$JSON" -eq 1 ]; then
    strict_json=false; [ "$STRICT" -eq 1 ] && strict_json=true
    fix_json=false; [ "$FIX" -eq 1 ] && fix_json=true
    printf '{"type":"summary","rootfs":"%s","error":%d,"warn":%d,"info":%d,"ok":%d,"total":%d,"strict":%s,"fix_local":%s,"fix_changes":%d,"fix_failed":%d}\n' \
        "$(json_escape "$ROOTFS")" "$N_ERROR" "$N_WARN" "$N_INFO" "$N_OK" \
        "$TOTAL" "$strict_json" "$fix_json" "$FIX_CHANGES" "$FIX_FAILED"
else
    printf '\nsummary: %d error, %d warn, %d info, %d ok (%d checks)\n' \
        "$N_ERROR" "$N_WARN" "$N_INFO" "$N_OK" "$TOTAL"
    if [ "$FAIL" -eq 1 ]; then
        printf 'rootfs-check: FAIL\n'
        if [ "$FIX" -eq 0 ] && [ "$N_ERROR" -gt 0 ]; then
            printf 'hint: --fix-local on an explicit copy patches the basics;\n'
            printf '      apt sources, keyrings and dpkg status content are packaging fixes.\n'
        fi
    else
        printf 'rootfs-check: PASS\n'
    fi
fi

exit "$FAIL"
