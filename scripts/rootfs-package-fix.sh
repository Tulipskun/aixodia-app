#!/usr/bin/env bash
# rootfs-package-fix.sh -- repair the packaging gaps in a COPY of
# the Debian rootfs that break guest apt/dpkg, host-side only.
# NOTE: for building a new release tarball use
# scripts/build-rootfs.sh instead -- it derives real dpkg
# files-lists and a prebuilt pkgcache.bin from the .debs, while
# this script's empty .list placeholders remain a known debt.
# This script stays useful for quick repair of an existing copy.
# Companion to scripts/rootfs-check.sh (which reports the gaps and
# patches only basics via --fix-local, deliberately not inventing
# dpkg status content). This script is the packaging step that
# does generate that content, from evidence inside the rootfs:
#
#   * /etc/passwd + /etc/group: root, _apt sandbox user, nobody,
#     nogroup (apt warns and downloads unsandboxed without _apt).
#   * /var/lib/dpkg/status: the shipped rootfs has a 0-byte status
#     while /usr is fully populated, so apt thinks nothing is
#     installed and replans every base package (a vim+python+node
#     +git install planned 91 packages including libc6 and dpkg
#     themselves). Records are generated for the base packages the
#     rootfs itself evidences -- usr/share/doc/<pkg> directories
#     union debootstrap/{required,base} -- with field values taken
#     from the rootfs's own apt Packages index, marked
#     "install ok installed". The debootstrap list is authoritative
#     when present: usr/share/doc alone over-claims (perl-base
#     ships a doc/perl directory, and marking full perl installed
#     breaks apt with unmet perl-modules/libperl dependencies).
#     Only generated when status is empty
#     (or with --force-status); a populated status is left alone.
#   * awk alternative: mawk ships without the /usr/bin/awk
#     alternatives link, so anything calling awk fails. Creates
#     etc/alternatives/awk -> /usr/bin/mawk, usr/bin/awk ->
#     /etc/alternatives/awk, the man-page link, and the
#     var/lib/dpkg/alternatives/awk admin file.
#   * Stale apt caches (var/cache/apt/pkgcache.bin,
#     srcpkgcache.bin) are removed when status was regenerated,
#     so the next guest apt run rebuilds them against the new
#     status instead of trusting a cache built for an empty one.
#
# Usage:
#   bash scripts/rootfs-package-fix.sh ROOTFS [--force-status]
#   AIXODIA_PACKAGES=/path/to/Packages \
#       bash scripts/rootfs-package-fix.sh ROOTFS
#
# ROOTFS must be an explicit directory (a copy you own, not a
# shared/mounted rootfs). The Packages index defaults to the one
# inside the rootfs (var/lib/apt/lists/*_Packages).
#
# Exit code: 0 on success (including "nothing to do"), 1 on a
# failed repair, 2 for usage errors.
#
# Dependencies: bash + python3 (host-side only; no guest code runs).
set -eu

ROOTFS=""
FORCE=0
for arg in "$@"; do
    case "$arg" in
        --force-status) FORCE=1 ;;
        -h|--help) sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "usage: bash scripts/rootfs-package-fix.sh ROOTFS [--force-status]" >&2; exit 2 ;;
        *)
            if [ -n "$ROOTFS" ]; then
                echo "rootfs-package-fix: unexpected extra argument: $arg" >&2; exit 2
            fi
            ROOTFS="$arg" ;;
    esac
done
if [ -z "$ROOTFS" ] || [ ! -d "$ROOTFS" ]; then
    echo "rootfs-package-fix: ROOTFS must be an existing directory" >&2
    exit 2
fi
ROOTFS=$(cd -- "$ROOTFS" && pwd -P)
case "$ROOTFS" in
    /|"$HOME")
        echo "rootfs-package-fix: refusing to patch $ROOTFS" >&2; exit 2 ;;
esac
if [ ! -d "$ROOTFS/usr" ] || [ ! -e "$ROOTFS/usr/bin/dpkg" ]; then
    echo "rootfs-package-fix: $ROOTFS does not look like the Debian rootfs (no usr/bin/dpkg)" >&2
    exit 2
fi

ROOTFS="$ROOTFS" FORCE="$FORCE" python3 - <<'PYEOF'
import os, sys

root = os.environ["ROOTFS"]
force = os.environ.get("FORCE") == "1"
changes = []

def note(msg):
    changes.append(msg)
    print(f"fix: {msg}")

def ensure_entry(rel, name, line):
    path = os.path.join(root, rel)
    if os.path.islink(path):
        print(f"FAILED: /{rel} is a symlink; left alone", file=sys.stderr)
        return False
    existing = ""
    if os.path.exists(path):
        with open(path, encoding="utf-8", errors="replace") as f:
            existing = f.read()
        if any(l.startswith(name + ":") for l in existing.splitlines()):
            return True
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "a", encoding="utf-8") as f:
        if existing and not existing.endswith("\n"):
            f.write("\n")
        f.write(line + "\n")
    if not existing:
        os.chmod(path, 0o644)
    note(f"added {name} entry to /{rel}")
    return True

ok = True
shell = "/bin/bash" if os.path.exists(os.path.join(root, "usr/bin/bash")) else "/bin/sh"
ok &= ensure_entry("etc/passwd", "root", f"root:x:0:0:root:/root:{shell}")
ok &= ensure_entry("etc/passwd", "_apt", "_apt:x:100:65534::/nonexistent:/usr/sbin/nologin")
ok &= ensure_entry("etc/passwd", "nobody", "nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin")
ok &= ensure_entry("etc/group", "root", "root:x:0:")
ok &= ensure_entry("etc/group", "nogroup", "nogroup:x:65534:")
ok &= ensure_entry("etc/group", "_apt", "_apt:x:100:")

# --- awk alternative -------------------------------------------------
mawk = os.path.join(root, "usr/bin/mawk")
awk = os.path.join(root, "usr/bin/awk")
if os.path.exists(mawk) and not os.path.lexists(awk):
    alt_dir = os.path.join(root, "etc/alternatives")
    os.makedirs(alt_dir, exist_ok=True)
    alt = os.path.join(alt_dir, "awk")
    if not os.path.lexists(alt):
        os.symlink("/usr/bin/mawk", alt)
    os.symlink("/etc/alternatives/awk", awk)
    note("created awk alternative: /usr/bin/awk -> /etc/alternatives/awk -> /usr/bin/mawk")
    man_src = os.path.join(root, "usr/share/man/man1/mawk.1.gz")
    man_alt = os.path.join(alt_dir, "awk.1.gz")
    man_link = os.path.join(root, "usr/share/man/man1/awk.1.gz")
    if os.path.exists(man_src):
        if not os.path.lexists(man_alt):
            os.symlink("/usr/share/man/man1/mawk.1.gz", man_alt)
        if not os.path.lexists(man_link):
            os.symlink("/etc/alternatives/awk.1.gz", man_link)
    admin_dir = os.path.join(root, "var/lib/dpkg/alternatives")
    os.makedirs(admin_dir, exist_ok=True)
    admin = os.path.join(admin_dir, "awk")
    if not os.path.exists(admin):
        with open(admin, "w", encoding="utf-8") as f:
            f.write("auto\n/usr/bin/awk\nawk.1.gz\n"
                    "/usr/share/man/man1/awk.1.gz\n\n"
                    "/usr/bin/mawk\n5\n"
                    "/usr/share/man/man1/mawk.1.gz\n")
        note("created /var/lib/dpkg/alternatives/awk admin file")

# --- dpkg status -----------------------------------------------------
status_path = os.path.join(root, "var/lib/dpkg/status")
status_size = os.path.getsize(status_path) if os.path.exists(status_path) else 0
if status_size > 0 and not force:
    print(f"dpkg status already populated ({status_size} bytes); left alone "
          "(--force-status regenerates)")
else:
    # Base packages evidenced by the rootfs itself. The
    # debootstrap list is authoritative when present; doc dirs
    # over-claim (perl-base ships doc/perl, but full perl is not
    # installed and marking it so breaks apt's resolver).
    wanted = set()
    for name in ("required", "base"):
        p = os.path.join(root, "debootstrap", name)
        if os.path.isfile(p):
            with open(p, encoding="utf-8", errors="replace") as f:
                wanted.update(w.strip() for w in f if w.strip())
    if not wanted:
        doc_dir = os.path.join(root, "usr/share/doc")
        if os.path.isdir(doc_dir):
            wanted.update(os.listdir(doc_dir))
    if not wanted:
        print("FAILED: no base-package evidence (usr/share/doc, debootstrap/)",
              file=sys.stderr)
        ok = False
    else:
        # Packages index: explicit override, else the rootfs's own.
        index = os.environ.get("AIXODIA_PACKAGES", "")
        if not index:
            lists = os.path.join(root, "var/lib/apt/lists")
            cands = [os.path.join(lists, n) for n in sorted(os.listdir(lists))
                     if n.endswith("_Packages")] if os.path.isdir(lists) else []
            index = cands[0] if cands else ""
        if not index or not os.path.isfile(index):
            print("FAILED: no Packages index found (set AIXODIA_PACKAGES)",
                  file=sys.stderr)
            ok = False
        else:
            keep = ["Package", "Priority", "Section", "Installed-Size",
                    "Maintainer", "Architecture", "Multi-Arch", "Version",
                    "Essential", "Depends", "Pre-Depends", "Recommends",
                    "Suggests", "Conflicts", "Breaks", "Replaces",
                    "Provides", "Homepage", "Description"]
            records = {}
            stanza = []
            def flush(stanza):
                fields = {}
                order = []
                key = None
                for line in stanza:
                    if line[:1] in (" ", "\t") and key:
                        fields[key] += "\n" + line
                    elif ":" in line:
                        key, _, val = line.partition(":")
                        fields[key] = val.strip()
                        order.append(key)
                pkg = fields.get("Package")
                if pkg in wanted and pkg not in records:
                    out = [f"Package: {pkg}", "Status: install ok installed"]
                    for k in keep[1:]:
                        if k in fields:
                            out.append(f"{k}: {fields[k]}")
                    records[pkg] = "\n".join(out)
            with open(index, encoding="utf-8", errors="replace") as f:
                for line in f:
                    line = line.rstrip("\n")
                    if line:
                        stanza.append(line)
                    elif stanza:
                        flush(stanza)
                        stanza = []
                        if len(records) == len(wanted):
                            break
            if stanza:
                flush(stanza)
            missing = sorted(wanted - records.keys())
            if missing:
                print(f"warn: {len(missing)} evidenced package(s) not in "
                      f"Packages index, skipped: {', '.join(missing)}",
                      file=sys.stderr)
            if not records:
                print("FAILED: no status records generated", file=sys.stderr)
                ok = False
            else:
                # --force-status on a rootfs apt has already
                # installed into must not forget those packages:
                # keep existing records outside the base set.
                if os.path.isfile(status_path):
                    with open(status_path, encoding="utf-8",
                              errors="replace") as f:
                        existing = f.read()
                    for stanza in existing.split("\n\n"):
                        stanza = stanza.strip("\n")
                        if not stanza.startswith("Package: "):
                            continue
                        pkg = stanza.splitlines()[0][len("Package: "):]
                        if pkg not in records:
                            records[pkg] = stanza
                            note(f"preserved existing dpkg record for {pkg}")
                os.makedirs(os.path.dirname(status_path), exist_ok=True)
                with open(status_path, "w", encoding="utf-8") as f:
                    for pkg in sorted(records):
                        f.write(records[pkg] + "\n\n")
                os.chmod(status_path, 0o644)
                # dpkg warns per package whose files-list is
                # missing and assumes no files; the true lists
                # are not recoverable from the rootfs, so create
                # the empty lists dpkg already assumes. Upgrades
                # of base packages will not remove old files --
                # a known packaging debt, but quiet and no worse.
                info_dir = os.path.join(root, "var/lib/dpkg/info")
                os.makedirs(info_dir, exist_ok=True)
                made = 0
                for pkg, record in records.items():
                    arch = ""
                    multi = ""
                    for line in record.splitlines():
                        if line.startswith("Architecture: "):
                            arch = line.split(": ", 1)[1]
                        elif line.startswith("Multi-Arch: "):
                            multi = line.split(": ", 1)[1]
                    name = f"{pkg}:{arch}" if multi == "same" and arch else pkg
                    lst = os.path.join(info_dir, name + ".list")
                    if not os.path.exists(lst):
                        open(lst, "w").close()
                        made += 1
                if made:
                    note(f"created {made} empty dpkg files-list(s) in "
                         "/var/lib/dpkg/info (true lists unrecoverable)")
                note(f"generated /var/lib/dpkg/status with {len(records)} "
                     f"installed records (base from {os.path.basename(index)})")
                # A cache built against the empty status must not
                # be trusted against the new one.
                for cache in ("pkgcache.bin", "srcpkgcache.bin"):
                    p = os.path.join(root, "var/cache/apt", cache)
                    if os.path.exists(p):
                        os.remove(p)
                        note(f"removed stale /var/cache/apt/{cache}")

if not changes:
    print("no changes needed (already packaged correctly)")
sys.exit(0 if ok else 1)
PYEOF
