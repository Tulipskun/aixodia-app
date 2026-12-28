#!/usr/bin/env bash
# build-rootfs.sh -- build a correctly packaged Debian 13 arm64
# rootfs tarball (debian13-arm64.tgz) for the aixodia local
# terminal, host-side only. No guest code is executed: arm64
# maintainer scripts cannot run on the build host, so this script
# does host-side what dpkg + the essential postinsts would do, from
# the packages' own metadata:
#
#   1. Start from an existing rootfs tarball (--from-tarball, the
#      default repair/repack path) or a fresh debootstrap foreign
#      first stage (--debootstrap; second stage never runs).
#   2. Refresh apt lists with the HOST apt-get against the staging
#      rootfs (Architecture arm64, Languages none), so the shipped
#      lists are fresh instead of months stale (stale lists 404
#      when the pool rotates). Sources: trixie + trixie-updates +
#      trixie-security, main only (see --main-only).
#   3. Download the .deb for every base package (the set evidenced
#      by debootstrap/{required,base}, else the existing dpkg
#      status, plus --extra-packages with dependency closure;
#      default extras: ca-certificates, whiptail) via host
#      `apt-get download`, which verifies hashes against the lists.
#   4. Reinstall those .debs host-side: extract data.tar over the
#      staging tree (so file contents match the shipped versions)
#      and populate /var/lib/dpkg/info/<pkg>[:<arch>].{list,
#      md5sums,conffiles,postinst,...} from control.tar + the real
#      data.tar file list -- NOT empty placeholder .list files, so
#      upgrades of base packages remove their old files correctly.
#      /var/lib/dpkg/status is generated from the .deb control
#      files (with Conffiles + md5s), marked install ok installed.
#   5. Host-side postinst equivalents that first-run apt needs:
#      /etc/passwd|group from base-passwd's master files plus the
#      _apt sandbox user (and any other adduser --system users the
#      base postinsts declare), /etc/shadow|gshadow (mode 600),
#      update-alternatives links + admin files parsed from the
#      base postinsts (awk -> mawk etc.), ca-certificates bundle +
#      hash symlinks, /tmp 1777, /root 700, usrmerge symlinks,
#      apt partial dirs owned by _apt.
#   6. Identity policy (baked vs generated on device):
#        baked:    /etc/hostname "aixodia", /etc/hosts localhost
#                  entries, /etc/timezone UTC + localtime symlink,
#                  LANG=C.UTF-8, /etc/resolv.conf FALLBACK
#                  nameservers 1.1.1.1/8.8.8.8 (the app/runtime
#                  should overwrite with the device resolver;
#                  until it does, public DNS keeps apt working).
#        NOT baked: /etc/machine-id is "uninitialized" (a shared
#                  baked id would make every install identical;
#                  the app should generate one per install),
#                  no SSH host keys (none in the base set).
#   7. Prebuild /var/cache/apt/pkgcache.bin with the host apt
#      (apt-cache gencaches) inside a mount namespace where the
#      staging apt/dpkg dirs are bind-mounted over the host paths,
#      so paths embedded in the cache match the guest's /var/...
#      exactly. First guest apt-cache/apt-get then opens the cache
#      instead of regenerating it in the interpreter (measured
#      ~500 s). srcpkgcache.bin is dropped unless
#      --keep-srcpkgcache (43 MB; only showsrc/build-dep need it,
#      and apt-get update regenerates it). NOTE: cache validity is
#      mtime-based and RootfsInstaller does not preserve mtimes,
#      so the tarball orders lists, then dpkg status, then
#      pkgcache.bin LAST -- sequential extraction then gives the
#      cache the newest mtime on device too.
#   8. Validate with scripts/rootfs-check.sh (must be 0 errors),
#      then pack ustar-format tar (the Android RootfsInstaller
#      only understands ustar prefix paths, regular files, dirs,
#      symlinks and hardlinks; it preserves only the executable
#      bit, so setuid/1777/700/shadow-600 modes are correct in the
#      tarball but lost on device until the installer learns
#      modes -- see docs/rootfs-packaging.md) + gzip -n, and print
#      a size report.
#
# Usage:
#   bash scripts/build-rootfs.sh --from-tarball debian13-arm64.tgz
#   bash scripts/build-rootfs.sh --debootstrap --out debian13-arm64.tgz
#   bash scripts/build-rootfs.sh --from-tarball IN.tgz --dry-run
#
# Options:
#   --from-tarball FILE   Input rootfs tarball (repair/repack).
#   --debootstrap         Fresh debootstrap --foreign arm64 base
#                         (needs debootstrap + root on the host).
#   --out FILE            Output tarball (default
#                         ./debian13-arm64.tgz). Refuses to
#                         overwrite the input tarball.
#   --workdir DIR         Scratch dir (default ./rootfs-build).
#                         Reused across runs for the .deb download
#                         cache; staging is rebuilt every run. A
#                         non-empty dir without our marker file is
#                         refused.
#   --mirror URL          Debian mirror (default
#                         http://deb.debian.org/debian).
#   --security-mirror URL Default: mirror with /debian-security.
#   --suite NAME          Default trixie.
#   --main-only           Only <suite> main; skip -updates and
#                         -security (smaller lists/cache, no
#                         security updates until sources edited).
#   --extra-packages LIST Comma list added to the base set with
#                         dependency closure (default
#                         ca-certificates,whiptail: TLS roots for
#                         https, and a debconf Dialog frontend so
#                         package questions work in the terminal
#                         instead of falling back).
#   --no-extra-packages   Base set only, exactly as evidenced.
#   --no-refresh-lists    Keep the input rootfs's apt lists
#                         (offline rebuild; .debs must match them).
#   --no-pkgcache         Do not prebuild pkgcache.bin.
#   --keep-srcpkgcache    Keep srcpkgcache.bin too (+~43 MB raw).
#   --machine-id MODE     uninitialized (default) | generate.
#   --skip-check          Skip the rootfs-check.sh gate.
#   --dry-run             Print the plan and tool/input checks;
#                         write nothing.
#
# Environment: SOURCE_DATE_EPOCH, if set, is used as the tar
# member mtime (reproducible-ish; lists/cache content still
# depends on the mirror state at build time).
#
# Exit code: 0 success, 1 build/check failure, 2 usage error.
# Dependencies: bash, python3, tar, gzip, dpkg-deb, host apt-get;
# curl/wget not needed (apt downloads). Root is recommended
# (ownership/modes in the tarball); without root the build warns
# and ownership is whatever the extracting user is.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd -P)

MODE=""
INPUT=""
OUT="./debian13-arm64.tgz"
WORKDIR="./rootfs-build"
MIRROR="http://deb.debian.org/debian"
SECURITY_MIRROR=""
SUITE="trixie"
MAIN_ONLY=0
EXTRA="ca-certificates,whiptail"
REFRESH_LISTS=1
PKGCACHE=1
KEEP_SRCPKGCACHE=0
MACHINE_ID="uninitialized"
SKIP_CHECK=0
DRY_RUN=0

usage() { sed -n '2,110p' "$0" | sed 's/^# \{0,1\}//'; }

while [ $# -gt 0 ]; do
    case "$1" in
        --from-tarball) MODE=tarball; INPUT="${2:?--from-tarball needs a file}"; shift ;;
        --debootstrap) MODE=debootstrap ;;
        --out) OUT="${2:?--out needs a file}"; shift ;;
        --workdir) WORKDIR="${2:?--workdir needs a dir}"; shift ;;
        --mirror) MIRROR="${2:?--mirror needs a URL}"; shift ;;
        --security-mirror) SECURITY_MIRROR="${2:?--security-mirror needs a URL}"; shift ;;
        --suite) SUITE="${2:?--suite needs a name}"; shift ;;
        --main-only) MAIN_ONLY=1 ;;
        --extra-packages) EXTRA="${2:?--extra-packages needs a list}"; shift ;;
        --no-extra-packages) EXTRA="" ;;
        --no-refresh-lists) REFRESH_LISTS=0 ;;
        --no-pkgcache) PKGCACHE=0 ;;
        --keep-srcpkgcache) KEEP_SRCPKGCACHE=1 ;;
        --machine-id) MACHINE_ID="${2:?--machine-id needs a mode}"; shift ;;
        --skip-check) SKIP_CHECK=1 ;;
        --dry-run) DRY_RUN=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "build-rootfs: unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done

[ -n "$MODE" ] || { echo "build-rootfs: give --from-tarball FILE or --debootstrap" >&2; exit 2; }
case "$MACHINE_ID" in uninitialized|generate) ;; *)
    echo "build-rootfs: --machine-id must be uninitialized or generate" >&2; exit 2 ;; esac
[ -n "$SECURITY_MIRROR" ] || SECURITY_MIRROR="${MIRROR%/debian}/debian-security"

# --- safety: refuse dangerous paths ----------------------------------
abs() {
    case "$1" in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s/%s\n' "$PWD" "$1" ;;
    esac | python3 -c 'import os,sys; print(os.path.normpath(sys.stdin.read().strip()))'
}
WORKDIR_ABS=$(abs "$WORKDIR")
OUT_ABS=$(abs "$OUT")
case "$WORKDIR_ABS" in
    /|"$HOME"|"$HOME"/)
        echo "build-rootfs: refusing workdir $WORKDIR_ABS" >&2; exit 2 ;;
esac
if [ "$MODE" = tarball ]; then
    [ -f "$INPUT" ] || { echo "build-rootfs: input tarball not found: $INPUT" >&2; exit 2; }
    INPUT_ABS=$(abs "$INPUT")
    if [ "$INPUT_ABS" = "$OUT_ABS" ]; then
        echo "build-rootfs: --out must differ from the input tarball" >&2; exit 2
    fi
    case "$OUT_ABS" in "$WORKDIR_ABS"/*)
        echo "build-rootfs: --out must not be inside the workdir" >&2; exit 2 ;; esac
fi

# --- tool checks ------------------------------------------------------
missing=""
for tool in python3 tar gzip dpkg-deb apt-get sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
done
[ "$MODE" = debootstrap ] && ! command -v debootstrap >/dev/null 2>&1 && missing="$missing debootstrap"
if [ -n "$missing" ]; then
    echo "build-rootfs: missing host tools:$missing" >&2; exit 1
fi
IS_ROOT=0; [ "$(id -u)" = 0 ] && IS_ROOT=1

sources_lines() {
    echo "deb $MIRROR $SUITE main"
    if [ "$MAIN_ONLY" = 0 ]; then
        echo "deb $MIRROR $SUITE-updates main"
        echo "deb $SECURITY_MIRROR $SUITE-security main"
    fi
}

echo "build-rootfs plan:"
echo "  mode:        $MODE${INPUT:+ ($INPUT)}"
echo "  out:         $OUT_ABS"
echo "  workdir:     $WORKDIR_ABS"
echo "  sources:"; sources_lines | sed 's/^/    /'
echo "  extras:      ${EXTRA:-none}"
echo "  lists:       $([ "$REFRESH_LISTS" = 1 ] && echo refresh via host apt-get || echo keep input lists)"
echo "  pkgcache:    $([ "$PKGCACHE" = 1 ] && echo "prebuild (srcpkgcache $([ "$KEEP_SRCPKGCACHE" = 1 ] && echo kept || echo dropped))" || echo skipped)"
echo "  machine-id:  $MACHINE_ID"
echo "  host root:   $([ "$IS_ROOT" = 1 ] && echo yes || echo "no (ownership/modes will be approximate)")"
if [ "$DRY_RUN" = 1 ]; then
    echo "dry-run: nothing written."
    exit 0
fi
[ "$IS_ROOT" = 1 ] || echo "build-rootfs: WARNING not root; tarball ownership/modes approximate" >&2

# --- workdir ----------------------------------------------------------
MARKER="$WORKDIR_ABS/.aixodia-build-rootfs"
if [ -d "$WORKDIR_ABS" ] && [ -n "$(ls -A "$WORKDIR_ABS" 2>/dev/null)" ] && [ ! -f "$MARKER" ]; then
    echo "build-rootfs: workdir $WORKDIR_ABS is non-empty and not ours (no marker); refusing" >&2
    exit 2
fi
mkdir -p "$WORKDIR_ABS/debs" "$WORKDIR_ABS/control"
touch "$MARKER"
STAGING="$WORKDIR_ABS/staging"
if [ -d "$STAGING" ]; then
    # Only ever delete the staging dir inside our marked workdir.
    case "$STAGING" in "$WORKDIR_ABS"/staging) rm -rf -- "$STAGING" ;; *)
        echo "build-rootfs: internal staging path error" >&2; exit 1 ;; esac
fi
mkdir -p "$STAGING"

# --- stage 1: base tree ----------------------------------------------
if [ "$MODE" = tarball ]; then
    echo "extracting $INPUT ..."
    # Refuse entries that would escape staging.
    if tar -tzf "$INPUT" | grep -Eq '(^|/)\.\.(/|$)|^/'; then
        echo "build-rootfs: input tarball contains absolute or .. paths; refusing" >&2
        exit 1
    fi
    tar --numeric-owner -xzf "$INPUT" -C "$STAGING"
else
    echo "debootstrap --foreign arm64 $SUITE (first stage only) ..."
    debootstrap --arch=arm64 --foreign --variant=minbase \
        --include=apt "$SUITE" "$STAGING" "$MIRROR"
fi
[ -x "$STAGING/usr/bin/dpkg" ] || [ -e "$STAGING/usr/bin/dpkg" ] || {
    echo "build-rootfs: staging has no usr/bin/dpkg; not a Debian rootfs" >&2; exit 1; }

# --- stage 2: apt sources + fresh lists (host apt) --------------------
mkdir -p "$STAGING/etc/apt" "$STAGING/var/lib/apt/lists/partial" \
         "$STAGING/var/cache/apt/archives/partial" "$STAGING/var/lib/dpkg"
sources_lines > "$STAGING/etc/apt/sources.list"
# Languages none: no Translation lists to ship or decompress.
mkdir -p "$STAGING/etc/apt/apt.conf.d"
cat > "$STAGING/etc/apt/apt.conf.d/99aixodia" <<'EOF'
// aixodia rootfs packaging: keep first-run apt fast and small.
// No translation indexes (guest apt would decompress them in the
// interpreter); remove this file if you want localized apt output.
Acquire::Languages "none";
EOF

apt_host() {
    apt-get \
        -o Dir::State::lists="$STAGING/var/lib/apt/lists" \
        -o Dir::Cache="$STAGING/var/cache/apt" \
        -o Dir::Etc::sourcelist="$STAGING/etc/apt/sources.list" \
        -o Dir::Etc::sourceparts="-" \
        -o Dir::Etc::trustedparts="$STAGING/etc/apt/trusted.gpg.d" \
        -o Dir::Etc::parts="-" \
        -o Dir::State::status="$STAGING/var/lib/dpkg/status" \
        -o APT::Architecture=arm64 \
        -o Acquire::Languages=none \
        -o APT::Sandbox::User=root \
        "$@"
}
# apt-get update needs a status file to exist.
touch "$STAGING/var/lib/dpkg/status"
if [ "$REFRESH_LISTS" = 1 ]; then
    echo "refreshing apt lists via host apt-get (arm64) ..."
    apt_host update
    # Caches built against the pre-repair status must not ship;
    # pkgcache is regenerated in stage 5 against the final status.
    rm -f "$STAGING/var/cache/apt/pkgcache.bin" \
          "$STAGING/var/cache/apt/srcpkgcache.bin"
fi
ls "$STAGING"/var/lib/apt/lists/*_Packages >/dev/null 2>&1 || {
    echo "build-rootfs: no Packages lists in staging; cannot resolve base set" >&2; exit 1; }

# --- stage 3: resolve base set + download .debs -----------------------
PLAN="$WORKDIR_ABS/plan.tsv"
STAGING="$STAGING" EXTRA="$EXTRA" PLAN="$PLAN" python3 - <<'PYEOF'
import glob, os, re, subprocess, sys

staging = os.environ["STAGING"]
extras = [p for p in os.environ.get("EXTRA", "").split(",") if p]

# Parse every Packages list; keep all stanzas per package.
index = {}      # name -> list of field dicts
provides = {}   # virtual -> provider name
for path in sorted(glob.glob(os.path.join(
        staging, "var/lib/apt/lists/*_Packages"))):
    stanza, key = {}, None
    def flush(stanza):
        pkg = stanza.get("Package")
        if pkg:
            index.setdefault(pkg, []).append(stanza)
            for v in re.split(r",\s*", stanza.get("Provides", "")):
                v = v.split("(")[0].strip()
                if v:
                    provides.setdefault(v, pkg)
    for line in open(path, encoding="utf-8", errors="replace"):
        line = line.rstrip("\n")
        if not line:
            if stanza: flush(stanza)
            stanza, key = {}, None
        elif line[:1] in (" ", "\t") and key:
            stanza[key] += "\n" + line
        elif ":" in line:
            key, _, val = line.partition(":")
            stanza[key] = val.strip()
    if stanza: flush(stanza)

# Base set evidence, in authority order.
wanted = set()
for name in ("required", "base"):
    p = os.path.join(staging, "debootstrap", name)
    if os.path.isfile(p):
        wanted.update(w.strip() for w in open(p) if w.strip())
if not wanted:
    status = os.path.join(staging, "var/lib/dpkg/status")
    if os.path.isfile(status):
        for line in open(status, errors="replace"):
            if line.startswith("Package: "):
                wanted.add(line.split()[1])
if not wanted:
    # Fresh debootstrap foreign stage: no package lists of its
    # own. Priority required+important is the debootstrap base
    # definition (doc dirs over-claim, e.g. perl-base ships
    # doc/perl but full perl is not installed).
    for pkg, stanzas in index.items():
        if any(s.get("Priority") in ("required", "important")
               for s in stanzas):
            wanted.add(pkg)
    if wanted:
        print("base set: from Packages Priority required+important")
if not wanted:
    sys.exit("build-rootfs: no base-package evidence in staging")
print(f"base set: {len(wanted)} packages evidenced")

def candidate(name):
    """Highest-version stanza for name (apt pinning is uniform
    500 across suite/updates/security here)."""
    stanzas = index.get(name) or index.get(provides.get(name, ""), [])
    if not stanzas:
        return None
    best = stanzas[0]
    for s in stanzas[1:]:
        rc = subprocess.run(
            ["dpkg", "--compare-versions", s["Version"], "gt",
             best["Version"]]).returncode
        if rc == 0:
            best = s
    return best

def dep_names(field):
    names = []
    for group in re.split(r",\s*", field or ""):
        for alt in group.split("|"):
            alt = re.sub(r"\s*\(.*?\)", "", alt).strip()
            alt = re.sub(r"\s*\[.*?\]", "", alt).strip()
            alt = alt.split(":")[0].strip()  # strip :any/:arm64
            if alt and (alt in index or alt in provides):
                names.append(alt)
                break
    return names

# Dependency closure over Pre-Depends+Depends for the whole set,
# so extras (and any base package whose deps the old rootfs
# somehow lacked) are complete.
resolved = {}
queue = sorted(wanted) + extras
while queue:
    name = queue.pop(0)
    if name in resolved:
        continue
    stanza = candidate(name)
    if stanza is None:
        sys.exit(f"build-rootfs: package not in lists: {name}")
    resolved[stanza["Package"]] = stanza
    for dep in dep_names(stanza.get("Pre-Depends", "")) + \
               dep_names(stanza.get("Depends", "")):
        real = provides.get(dep, dep)
        if real not in resolved:
            queue.append(real)

with open(os.environ["PLAN"], "w") as f:
    for pkg in sorted(resolved):
        s = resolved[pkg]
        f.write(f"{pkg}\t{s['Version']}\t{s.get('Architecture','arm64')}\n")
print(f"resolved: {len(resolved)} packages "
      f"(base {len(wanted)} + extras/deps)")
PYEOF

echo "downloading .debs via host apt-get download (cached in workdir) ..."
(
    cd "$WORKDIR_ABS/debs"
    # apt-get download writes <pkg>_<version>_<arch>.deb in cwd and
    # verifies hashes against the lists. Skip ones already cached.
    to_fetch=()
    while IFS=$'\t' read -r pkg ver arch; do
        f="${pkg}_${ver//:/%3a}_${arch}.deb"
        [ -f "$f" ] || to_fetch+=("$pkg=$ver")
    done < "$PLAN"
    if [ "${#to_fetch[@]}" -gt 0 ]; then
        echo "  fetching ${#to_fetch[@]} .deb(s)"
        apt_host download "${to_fetch[@]}"
    else
        echo "  all .debs already cached"
    fi
)

# --- stage 4: reinstall .debs host-side + identity fixups -------------
STAGING="$STAGING" WORKDIR="$WORKDIR_ABS" PLAN="$PLAN" \
MACHINE_ID="$MACHINE_ID" IS_ROOT="$IS_ROOT" python3 - <<'PYEOF'
import glob, os, re, shutil, subprocess, sys, tarfile

staging = os.environ["STAGING"]
workdir = os.environ["WORKDIR"]
is_root = os.environ.get("IS_ROOT") == "1"
plan = [line.rstrip("\n").split("\t")
        for line in open(os.environ["PLAN"]) if line.strip()]

def note(m): print(f"  {m}")
def spath(rel): return os.path.join(staging, rel)

# Clean stale dpkg admin state from the input image; it is all
# regenerated from the .debs below. (info/format is kept.)
info_dir = spath("var/lib/dpkg/info")
os.makedirs(info_dir, exist_ok=True)
for name in os.listdir(info_dir):
    if name != "format":
        os.remove(os.path.join(info_dir, name))
for rel in ("var/lib/dpkg/status-old", "var/lib/dpkg/available",
            "var/lib/dpkg/available-old"):
    if os.path.exists(spath(rel)):
        os.remove(spath(rel))

records = {}
postinsts = {}
for pkg, ver, arch in plan:
    deb = os.path.join(
        workdir, "debs", f"{pkg}_{ver.replace(':', '%3a')}_{arch}.deb")
    if not os.path.isfile(deb):
        sys.exit(f"build-rootfs: downloaded .deb missing: {deb}")
    # Control files.
    ctrl_dir = os.path.join(workdir, "control", pkg)
    shutil.rmtree(ctrl_dir, ignore_errors=True)
    os.makedirs(ctrl_dir)
    with subprocess.Popen(["dpkg-deb", "--ctrl-tarfile", deb],
                          stdout=subprocess.PIPE) as p:
        with tarfile.open(fileobj=p.stdout, mode="r|") as tf:
            tf.extractall(ctrl_dir)
    control = {}
    key = None
    for line in open(os.path.join(ctrl_dir, "control"),
                     encoding="utf-8", errors="replace"):
        line = line.rstrip("\n")
        if line[:1] in (" ", "\t") and key:
            control[key] += "\n" + line
        elif ":" in line:
            key, _, val = line.partition(":")
            control[key] = val.strip()
    if control.get("Package") != pkg or control.get("Version") != ver:
        sys.exit(f"build-rootfs: .deb mismatch for {pkg}: "
                 f"{control.get('Package')} {control.get('Version')}")
    multi = control.get("Multi-Arch", "")
    info_name = f"{pkg}:{arch}" if multi == "same" else pkg

    # Real files-list from data.tar, then extract data over staging
    # (fresh-image semantics: shipped defaults win over the older
    # input image's copies; there are no user edits to preserve).
    listing = subprocess.run(
        ["dpkg-deb", "--fsys-tarfile", deb],
        stdout=subprocess.PIPE, check=True).stdout
    files, seen = [], set()
    import io
    with tarfile.open(fileobj=io.BytesIO(listing), mode="r:") as tf:
        for m in tf.getmembers():
            name = m.name
            if name in (".", "./"):
                path = "/."
            else:
                path = "/" + name.lstrip("./").rstrip("/")
            if path not in seen:
                seen.add(path)
                files.append(path)
    with subprocess.Popen(["dpkg-deb", "--fsys-tarfile", deb],
                          stdout=subprocess.PIPE) as p:
        tar = subprocess.run(
            ["tar", "--numeric-owner", "-x", "-C", staging,
             "--delay-directory-restore"],
            stdin=p.stdout)
        if tar.returncode != 0:
            sys.exit(f"build-rootfs: data extract failed for {pkg}")

    # dpkg info files: every control.tar member except `control`
    # becomes info/<name>.<member>; plus the real .list.
    md5s = {}
    for name in sorted(os.listdir(ctrl_dir)):
        src = os.path.join(ctrl_dir, name)
        if name == "control" or not os.path.isfile(src):
            continue
        dst = os.path.join(info_dir, f"{info_name}.{name}")
        shutil.copyfile(src, dst)
        if name in ("postinst", "preinst", "prerm", "postrm", "config"):
            os.chmod(dst, 0o755)
        if name == "md5sums":
            for line in open(src, errors="replace"):
                parts = line.split(None, 1)
                if len(parts) == 2:
                    md5s[parts[1].strip().lstrip("*")] = parts[0]
        if name == "postinst":
            postinsts[pkg] = open(src, errors="replace").read()
    with open(os.path.join(info_dir, f"{info_name}.list"), "w") as f:
        f.write("\n".join(files) + "\n")

    # Status record from control (+ Conffiles with md5s, as dpkg
    # writes them; Description last).
    out = [f"Package: {pkg}", "Status: install ok installed"]
    for k, v in control.items():
        if k not in ("Package", "Description"):
            out.append(f"{k}: {v}")
    conffiles = os.path.join(ctrl_dir, "conffiles")
    if os.path.isfile(conffiles):
        entries = []
        for line in open(conffiles, errors="replace"):
            path = line.strip().split()[0] if line.strip() else ""
            if path:
                # dpkg rejects a Conffiles line without an md5.
                # Some conffiles are absent from md5sums; hash the
                # shipped file itself then (it is the pristine
                # default we just extracted).
                md5 = md5s.get(path.lstrip("/"), "")
                if not md5:
                    import hashlib
                    host = spath(path.lstrip("/"))
                    if os.path.isfile(host):
                        md5 = hashlib.md5(
                            open(host, "rb").read()).hexdigest()
                if md5:
                    entries.append(f" {path} {md5}")
        if entries:
            out.append("Conffiles:\n" + "\n".join(entries))
    if "Description" in control:
        out.append(f"Description: {control['Description']}")
    records[pkg] = "\n".join(out)

os.makedirs(spath("var/lib/dpkg"), exist_ok=True)
with open(spath("var/lib/dpkg/status"), "w") as f:
    for pkg in sorted(records):
        f.write(records[pkg] + "\n\n")
os.chmod(spath("var/lib/dpkg/status"), 0o644)
shutil.copyfile(spath("var/lib/dpkg/status"),
                spath("var/lib/dpkg/status-old"))
for rel in ("var/lib/dpkg/status.d", "var/lib/dpkg/updates",
            "var/lib/dpkg/triggers", "var/lib/dpkg/alternatives"):
    os.makedirs(spath(rel), exist_ok=True)
for rel in ("var/lib/dpkg/diversions", "var/lib/dpkg/statoverride"):
    if not os.path.exists(spath(rel)):
        open(spath(rel), "w").close()
note(f"dpkg status + real info/.list for {len(records)} packages")

# --- identity: passwd/group from base-passwd masters + _apt etc.
def read_entries(rel):
    entries, order = {}, []
    if os.path.isfile(spath(rel)):
        for line in open(spath(rel), errors="replace"):
            line = line.rstrip("\n")
            if ":" in line and not line.startswith("#"):
                name = line.split(":", 1)[0]
                if name not in entries:
                    order.append(name)
                entries[name] = line
    return entries, order

passwd, pw_order = read_entries("etc/passwd")
if "root" not in passwd:
    passwd, pw_order = read_entries("usr/share/base-passwd/passwd.master")
group, gr_order = read_entries("etc/group")
if "root" not in group:
    group, gr_order = read_entries("usr/share/base-passwd/group.master")
shell = "/bin/bash" if os.path.exists(spath("usr/bin/bash")) else "/bin/sh"
def ensure_user(name, line):
    if name not in passwd:
        passwd[name] = line
        pw_order.append(name)
        note(f"added user {name}")
def ensure_group(name, line):
    if name not in group:
        group[name] = line
        gr_order.append(name)
        note(f"added group {name}")
ensure_user("root", f"root:x:0:0:root:/root:{shell}")
ensure_user("_apt", "_apt:x:42:65534::/nonexistent:/usr/sbin/nologin")
ensure_user("nobody",
            "nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin")
ensure_group("root", "root:x:0:")
ensure_group("nogroup", "nogroup:x:65534:")
ensure_group("_apt", "_apt:x:100:")
# Other adduser --system users declared by base postinsts.
used_uids = {int(l.split(":")[2]) for l in passwd.values()
             if l.split(":")[2].isdigit()}
next_uid = 101
for pkg, text in sorted(postinsts.items()):
    for m in re.finditer(r"adduser\s+([^\n;|&]*)", text):
        args = m.group(1)
        if "--system" not in args:
            continue
        toks = [t for t in args.split() if not t.startswith("-")
                and "$" not in t]
        # drop option values that look like paths/numbers
        toks = [t for t in toks if "/" not in t and not t.isdigit()]
        if not toks:
            continue
        name = toks[-1].strip("'\"")
        if name in passwd or not re.fullmatch(r"[a-z_][a-z0-9_-]*", name):
            continue
        while next_uid in used_uids:
            next_uid += 1
        ensure_user(name, f"{name}:x:{next_uid}:65534::"
                          f"/nonexistent:/usr/sbin/nologin")
        used_uids.add(next_uid)
        next_uid += 1
os.makedirs(spath("etc"), exist_ok=True)
with open(spath("etc/passwd"), "w") as f:
    f.write("\n".join(passwd[n] for n in pw_order) + "\n")
with open(spath("etc/group"), "w") as f:
    f.write("\n".join(group[n] for n in gr_order) + "\n")
with open(spath("etc/shadow"), "w") as f:
    for n in pw_order:
        f.write(f"{n}:*:20000:0:99999:7:::\n")
with open(spath("etc/gshadow"), "w") as f:
    for n in gr_order:
        f.write(f"{n}:*::\n")
for rel, mode in (("etc/passwd", 0o644), ("etc/group", 0o644),
                  ("etc/shadow", 0o600), ("etc/gshadow", 0o600)):
    os.chmod(spath(rel), mode)
note(f"passwd/group/shadow/gshadow ({len(pw_order)} users)")

# --- alternatives parsed from postinst update-alternatives calls.
alts = {}  # name -> {link, providers: [(prio, path, slaves)]}
for pkg, text in sorted(postinsts.items()):
    # join backslash continuations, then find --install calls
    text = text.replace("\\\n", " ")
    for m in re.finditer(
            r"update-alternatives\s+--install\s+(\S+)\s+(\S+)\s+"
            r"(\S+)\s+(\d+)((?:\s+--slave\s+\S+\s+\S+\s+\S+)*)",
            text):
        link, name, path, prio, slaves = m.groups()
        if "$" in link + name + path:
            continue
        if not os.path.lexists(spath(path.lstrip("/"))):
            continue
        slave_list = re.findall(
            r"--slave\s+(\S+)\s+(\S+)\s+(\S+)", slaves)
        entry = alts.setdefault(name, {"link": link, "providers": []})
        entry["providers"].append((int(prio), path, slave_list))
for name, entry in sorted(alts.items()):
    providers = sorted(entry["providers"], reverse=True)
    best_prio, best_path, best_slaves = providers[0]
    alt_dir = spath("etc/alternatives")
    os.makedirs(alt_dir, exist_ok=True)
    def set_link(guest_link, target):
        host = spath(guest_link.lstrip("/"))
        os.makedirs(os.path.dirname(host), exist_ok=True)
        if os.path.islink(host) or os.path.exists(host):
            if os.path.islink(host) and os.readlink(host) == target:
                return
            os.remove(host)
        os.symlink(target, host)
    set_link(f"/etc/alternatives/{name}", best_path)
    set_link(entry["link"], f"/etc/alternatives/{name}")
    admin = ["auto", entry["link"]]
    for s_link, s_name, s_path in best_slaves:
        admin += [s_name, s_link]
        if os.path.lexists(spath(s_path.lstrip("/"))):
            set_link(f"/etc/alternatives/{s_name}", s_path)
            set_link(s_link, f"/etc/alternatives/{s_name}")
    admin.append("")
    for prio, path, slaves in providers:
        admin += [path, str(prio)]
        admin += [s_path for _, _, s_path in slaves]
    with open(spath(f"var/lib/dpkg/alternatives/{name}"), "w") as f:
        f.write("\n".join(admin) + "\n")
    note(f"alternative {name} -> {best_path} (prio {best_prio})")

# --- ca-certificates bundle (update-ca-certificates equivalent).
moz = spath("usr/share/ca-certificates/mozilla")
if os.path.isdir(moz):
    certs = sorted(glob.glob(os.path.join(moz, "*.crt")))
    bundle_dir = spath("etc/ssl/certs")
    os.makedirs(bundle_dir, exist_ok=True)
    with open(os.path.join(bundle_dir, "ca-certificates.crt"),
              "wb") as out:
        for cert in certs:
            out.write(open(cert, "rb").read())
    linked = 0
    for cert in certs:
        r = subprocess.run(["openssl", "x509", "-hash", "-noout",
                            "-in", cert], capture_output=True,
                           text=True)
        h = r.stdout.strip()
        if not h:
            continue
        for i in range(10):
            link = os.path.join(bundle_dir, f"{h}.{i}")
            if not os.path.lexists(link):
                target = ("../../usr/share/ca-certificates/mozilla/"
                          + os.path.basename(cert))
                if len(target) > 100:
                    # ustar linkname limit (and the Android
                    # installer): ship a copy instead of a link.
                    shutil.copyfile(cert, link)
                else:
                    os.symlink(target, link)
                linked += 1
                break
    note(f"ca-certificates bundle: {len(certs)} roots, "
         f"{linked} hash links")

# --- baked identity + layout fixups.
def write_new(rel, content, mode=0o644, force=False):
    host = spath(rel)
    if os.path.islink(host):
        os.remove(host)
    if os.path.exists(host) and not force:
        return
    os.makedirs(os.path.dirname(host), exist_ok=True)
    with open(host, "w") as f:
        f.write(content)
    os.chmod(host, mode)
# Force: the input image may carry the packager's hostname/hosts.
write_new("etc/hostname", "aixodia\n", force=True)
write_new("etc/hosts",
          "127.0.0.1 localhost\n127.0.1.1 aixodia\n"
          "::1 localhost ip6-localhost ip6-loopback\n", force=True)
# Fallback DNS; app/runtime should overwrite per device.
write_new("etc/resolv.conf",
          "# aixodia fallback DNS; overwritten by the app/runtime "
          "with the device resolver when available\n"
          "nameserver 1.1.1.1\nnameserver 8.8.8.8\n", force=True)
write_new("etc/timezone", "UTC\n")
tz_link = spath("etc/localtime")
if os.path.islink(tz_link) or os.path.exists(tz_link):
    os.remove(tz_link)
os.symlink("/usr/share/zoneinfo/Etc/UTC", tz_link)
write_new("etc/default/locale", "LANG=C.UTF-8\n")
write_new("etc/fstab", "# aixodia: no block devices; runtime "
                       "synthesizes /proc and /sys\n")
mid_mode = os.environ.get("MACHINE_ID", "uninitialized")
if mid_mode == "generate":
    import uuid
    write_new("etc/machine-id", uuid.uuid4().hex + "\n", force=True)
    note("machine-id generated (shared by all installs of this "
         "tarball!)")
else:
    write_new("etc/machine-id", "uninitialized\n", force=True)
    note("machine-id left uninitialized (per-install generation "
         "is the app's job)")

for rel, mode in (("tmp", 0o1777), ("var/tmp", 0o1777),
                  ("root", 0o700), ("home", 0o755), ("proc", 0o755),
                  ("sys", 0o755), ("dev", 0o755),
                  ("dev/pts", 0o755), ("dev/shm", 0o1777),
                  ("run", 0o755), ("var/log", 0o755),
                  ("var/cache/apt/archives/partial", 0o755),
                  ("var/lib/apt/lists/partial", 0o755)):
    host = spath(rel)
    os.makedirs(host, exist_ok=True)
    os.chmod(host, mode)
for link, target in (("bin", "usr/bin"), ("lib", "usr/lib"),
                     ("sbin", "usr/sbin")):
    host = spath(link)
    if os.path.islink(host):
        if os.readlink(host) != target:
            os.remove(host)
            os.symlink(target, host)
    elif not os.path.exists(host):
        os.symlink(target, host)
if is_root:
    # _apt uid comes from base-passwd's master (42), not a guess.
    apt_uid = int(passwd["_apt"].split(":")[2])
    for rel in ("var/cache/apt/archives/partial",
                "var/lib/apt/lists/partial"):
        os.chown(spath(rel), apt_uid, 65534)  # _apt:nogroup

# --- cleanup: build/host leftovers must not ship.
for rel in ("debootstrap", "var/cache/apt/archives"):
    host = spath(rel)
    if os.path.isdir(host):
        for name in os.listdir(host):
            p = os.path.join(host, name)
            if rel.endswith("archives") and name == "partial":
                continue
            if os.path.isdir(p) and not os.path.islink(p):
                shutil.rmtree(p)
            else:
                os.remove(p)
        if rel == "debootstrap":
            os.rmdir(host)
for rel in ("tmp", "var/tmp", "run", "root"):
    host = spath(rel)
    if os.path.isdir(host):
        for name in os.listdir(host):
            p = os.path.join(host, name)
            if os.path.isdir(p) and not os.path.islink(p):
                shutil.rmtree(p)
            else:
                os.remove(p)
for pattern in ("var/log/*.log", "var/log/*-old", "etc/*-",
                "var/cache/debconf/*.dat-old"):
    for p in glob.glob(spath(pattern)):
        if os.path.isfile(p):
            os.remove(p)
# Device nodes / host symlinks under /dev: the runtime
# synthesizes devices; the Android installer skips device nodes.
dev = spath("dev")
for name in os.listdir(dev):
    p = os.path.join(dev, name)
    if name in ("pts", "shm"):
        continue
    if os.path.isdir(p) and not os.path.islink(p):
        shutil.rmtree(p)
    else:
        os.remove(p)
note("cleanup done (debootstrap/, .deb cache, tmp/run/root, /dev)")
PYEOF

# --- stage 5: prebuilt pkgcache via host apt --------------------------
# The cache carries an apt-version-dependent validity field:
# measured 2026-12-28, a cache generated by host apt 3.0.3 was
# rejected (and regenerated, ~5 min in the interpreter) by guest
# apt 3.0.4, while a cache from a host-arch apt 3.0.4 binary was
# byte-identical to the guest-generated one. So fetch the
# host-architecture apt + libapt-pkg .debs at exactly the guest
# apt version from the pool and run that apt-cache; fall back to
# the host apt-cache with a warning if that is impossible.
if [ "$PKGCACHE" = 1 ]; then
    echo "prebuilding pkgcache.bin with apt-cache gencaches ..."
    rm -f "$STAGING/var/cache/apt/pkgcache.bin" \
          "$STAGING/var/cache/apt/srcpkgcache.bin"
    GUEST_APT_VER=$(awk -F'\t' '$1=="apt"{print $2}' "$PLAN")
    HOST_ARCH=$(dpkg --print-architecture 2>/dev/null || echo amd64)
    APT_CACHE_BIN="apt-cache"
    APT_CACHE_LD=""
    if [ -n "$GUEST_APT_VER" ]; then
        HOSTAPT="$WORKDIR_ABS/host-apt/$GUEST_APT_VER"
        mkdir -p "$HOSTAPT"
        ver_file="${GUEST_APT_VER#*:}"  # pool filenames drop epoch
        ok=1
        for pkg in apt libapt-pkg7.0; do
            deb="$HOSTAPT/${pkg}_${ver_file}_${HOST_ARCH}.deb"
            if [ ! -f "$deb" ]; then
                got=0
                for base in "$MIRROR" "$SECURITY_MIRROR"; do
                    url="$base/pool/main/a/apt/${pkg}_${ver_file}_${HOST_ARCH}.deb"
                    if command -v curl >/dev/null 2>&1; then
                        curl -fsSL -o "$deb.tmp" "$url" && got=1 && break
                    elif command -v wget >/dev/null 2>&1; then
                        wget -q -O "$deb.tmp" "$url" && got=1 && break
                    fi
                done
                if [ "$got" = 1 ]; then mv "$deb.tmp" "$deb"; else ok=0; fi
            fi
            # Verify the downloaded .deb really is pkg/ver/arch.
            if [ "$ok" = 1 ]; then
                meta=$(dpkg-deb -f "$deb" Package Version Architecture \
                       2>/dev/null | tr '\n' ' ')
                case "$meta" in
                    *"$pkg"*"$GUEST_APT_VER"*"$HOST_ARCH"*) ;;
                    *) echo "build-rootfs: host apt .deb mismatch: $meta" >&2
                       ok=0 ;;
                esac
            fi
        done
        if [ "$ok" = 1 ]; then
            rm -rf "$HOSTAPT/root"
            mkdir -p "$HOSTAPT/root"
            for pkg in apt libapt-pkg7.0; do
                dpkg-deb -x "$HOSTAPT/${pkg}_${ver_file}_${HOST_ARCH}.deb" \
                    "$HOSTAPT/root"
            done
            libdir=$(dirname "$(find "$HOSTAPT/root" \
                -name 'libapt-pkg.so*' | head -n 1)")
            if [ -x "$HOSTAPT/root/usr/bin/apt-cache" ] && \
               [ -n "$libdir" ] && \
               LD_LIBRARY_PATH="$libdir" \
                   "$HOSTAPT/root/usr/bin/apt-cache" --version \
                   >/dev/null 2>&1; then
                APT_CACHE_BIN="$HOSTAPT/root/usr/bin/apt-cache"
                APT_CACHE_LD="$libdir"
                echo "  using host-arch apt $GUEST_APT_VER" \
                     "(matches guest; cache will be trusted)"
            else
                ok=0
            fi
        fi
        if [ "$ok" = 0 ]; then
            echo "build-rootfs: WARNING could not fetch host-arch" \
                 "apt $GUEST_APT_VER; using host apt-cache, guest" \
                 "apt may regenerate the cache on first run" >&2
        fi
    fi
    if [ "$IS_ROOT" = 1 ] && command -v unshare >/dev/null 2>&1; then
        # Bind staging apt/dpkg dirs over the host paths inside a
        # mount namespace so cache-embedded paths are the guest's
        # /var/... paths, not the staging path.
        STAGING="$STAGING" APT_CACHE_BIN="$APT_CACHE_BIN" \
        APT_CACHE_LD="$APT_CACHE_LD" unshare -rm bash -c '
            set -e
            mount --bind "$STAGING/var/lib/apt" /var/lib/apt
            mount --bind "$STAGING/var/cache/apt" /var/cache/apt
            mount --bind "$STAGING/var/lib/dpkg" /var/lib/dpkg
            mount --bind "$STAGING/etc/apt" /etc/apt
            LD_LIBRARY_PATH="$APT_CACHE_LD" "$APT_CACHE_BIN" \
                -o APT::Architecture=arm64 \
                -o APT::Architectures=arm64 \
                -o Acquire::Languages=none \
                -o APT::Sandbox::User=root gencaches
        '
    else
        echo "build-rootfs: WARNING no root/unshare; cache paths will" \
             "embed the staging path and guest apt may regenerate" >&2
        LD_LIBRARY_PATH="$APT_CACHE_LD" "$APT_CACHE_BIN" \
            -o Dir::State::lists="$STAGING/var/lib/apt/lists" \
            -o Dir::Cache="$STAGING/var/cache/apt" \
            -o Dir::Etc::sourcelist="$STAGING/etc/apt/sources.list" \
            -o Dir::Etc::sourceparts="-" -o Dir::Etc::parts="-" \
            -o Dir::State::status="$STAGING/var/lib/dpkg/status" \
            -o APT::Architecture=arm64 -o APT::Architectures=arm64 \
            -o Acquire::Languages=none \
            -o APT::Sandbox::User=root gencaches
    fi
    [ -f "$STAGING/var/cache/apt/pkgcache.bin" ] || {
        echo "build-rootfs: pkgcache.bin was not generated" >&2; exit 1; }
    if [ "$KEEP_SRCPKGCACHE" = 0 ]; then
        rm -f "$STAGING/var/cache/apt/srcpkgcache.bin"
    fi
    # Cache must be newer than lists+status for apt to trust it.
    touch "$STAGING/var/cache/apt/pkgcache.bin"
    [ "$KEEP_SRCPKGCACHE" = 1 ] && \
        touch "$STAGING/var/cache/apt/srcpkgcache.bin"
fi

# --- stage 6: validate -------------------------------------------------
# Host dpkg must parse the generated status (catches malformed
# Conffiles lines etc. before the guest does).
dpkg-query --admindir="$STAGING/var/lib/dpkg" -W >/dev/null
echo "dpkg status parses cleanly (host dpkg-query)"
if [ "$SKIP_CHECK" = 0 ] && [ -f "$SCRIPT_DIR/rootfs-check.sh" ]; then
    echo "validating with rootfs-check.sh ..."
    bash "$SCRIPT_DIR/rootfs-check.sh" "$STAGING"
fi

# --- stage 7: pack (ustar, cache last) ---------------------------------
echo "packing $OUT_ABS ..."
FILELIST="$WORKDIR_ABS/filelist.txt"
STAGING="$STAGING" FILELIST="$FILELIST" python3 - <<'PYEOF'
import os, sys
staging = os.environ["STAGING"]
entries = []
for dirpath, dirnames, filenames in os.walk(staging):
    dirnames.sort()
    for name in sorted(dirnames + filenames):
        full = os.path.join(dirpath, name)
        rel = os.path.relpath(full, staging)
        entries.append(rel)
# Installer mtime policy: lists, then dpkg status, then pkgcache
# LAST so sequential extraction gives the cache the newest mtime.
def rank(rel):
    if rel.startswith("var/lib/apt/lists/"):
        return 1
    if rel in ("var/lib/dpkg/status", "var/lib/dpkg/status-old"):
        return 2
    if rel == "var/cache/apt/srcpkgcache.bin":
        return 3
    if rel == "var/cache/apt/pkgcache.bin":
        return 4
    return 0
entries.sort(key=lambda r: (rank(r), r))
# ustar/installer limits: path <= 255, each component <= 100,
# symlink target (linkname) <= 100.
bad = [r for r in entries
       if len(r) > 255 or any(len(c) > 100 for c in r.split("/"))]
bad += [r for r in entries
        if os.path.islink(os.path.join(staging, r))
        and len(os.readlink(os.path.join(staging, r))) > 100]
if bad:
    sys.exit("build-rootfs: paths too long for ustar/installer: "
             + ", ".join(bad[:10]))
with open(os.environ["FILELIST"], "w") as f:
    f.write("\n".join(entries) + "\n")
print(f"  {len(entries)} entries")
PYEOF
mkdir -p "$(dirname -- "$OUT_ABS")"
TAR_MTIME=()
[ -n "${SOURCE_DATE_EPOCH:-}" ] && TAR_MTIME=(--mtime="@$SOURCE_DATE_EPOCH")
tar --format=ustar --numeric-owner "${TAR_MTIME[@]}" \
    --no-recursion -C "$STAGING" -T "$FILELIST" -cf - \
    | gzip -n -9 > "$OUT_ABS.tmp"
mv "$OUT_ABS.tmp" "$OUT_ABS"

# --- size report --------------------------------------------------------
echo "size report:"
printf '  staging tree:   %s\n' "$(du -sh "$STAGING" | cut -f1)"
printf '  tarball:        %s (%s bytes)\n' \
    "$(du -h "$OUT_ABS" | cut -f1)" "$(stat -c %s "$OUT_ABS")"
printf '  apt lists:      %s\n' \
    "$(du -sh "$STAGING/var/lib/apt/lists" | cut -f1)"
if [ -f "$STAGING/var/cache/apt/pkgcache.bin" ]; then
    printf '  pkgcache.bin:   %s\n' \
        "$(du -h "$STAGING/var/cache/apt/pkgcache.bin" | cut -f1)"
fi
printf '  packages:       %s\n' "$(wc -l < "$PLAN")"
printf '  sha256:         %s\n' "$(sha256sum "$OUT_ABS" | cut -d' ' -f1)"
echo "done: $OUT_ABS"
echo "publish: gh release upload rootfs-debian13 $OUT_ABS --clobber"
echo "         (only when you choose; see docs/rootfs-packaging.md)"
