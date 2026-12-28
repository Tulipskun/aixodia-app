# Rootfs packaging (Debian 13 arm64)

How `debian13-arm64.tgz` — the tarball the app downloads on first
run — is built, what it must contain, and how to publish a refresh.
The builder is `scripts/build-rootfs.sh`; the validator is
`scripts/rootfs-check.sh`. `scripts/rootfs-package-fix.sh` is the
older quick-repair tool for an existing copy and is superseded for
release builds (its dpkg `.list` files are empty placeholders).

## Why packaging matters here

The local terminal runs unmodified arm64 Debian binaries in the
app's own interpreter + syscall runtime. Anything apt/dpkg would
normally fix up during installation (maintainer scripts,
alternatives, user creation, cache generation) either never ran —
the original tarball was a debootstrap foreign first stage, so
`/etc/passwd`, `/etc/group` and the dpkg status were missing/empty
while `/usr` was fully populated — or costs minutes when the guest
does it in the interpreter (first `pkgcache.bin` regeneration was
measured at ~500 s). Packaging therefore has to ship a rootfs that
is already in the state a finished Debian install would be in.

## Building

On a Linux host with `apt-get`, `dpkg-deb`, `tar`, `python3`
(root recommended for ownership/modes; the test machine works):

```sh
# Repair/repack from the current release tarball:
bash scripts/build-rootfs.sh --from-tarball debian13-arm64.tgz \
    --out debian13-arm64.tgz.new

# Or from scratch (debootstrap foreign first stage, arm64):
bash scripts/build-rootfs.sh --debootstrap --out debian13-arm64.tgz.new

bash scripts/build-rootfs.sh --from-tarball IN.tgz --dry-run  # plan only
```

The pipeline, host-side only (no guest code ever runs):

1. Extract the input (or debootstrap `--foreign --variant=minbase
   --include=apt`) into a staging tree in the workdir
   (`./rootfs-build` by default; the `.deb` download cache there is
   reused across runs, staging is rebuilt every run).
2. Write `/etc/apt/sources.list` (`trixie`, `trixie-updates`,
   `trixie-security`, `main`; `--main-only` to skip the latter
   two) and refresh the apt lists with the **host** `apt-get`
   configured for `Architecture arm64`. `Acquire::Languages "none"`
   is baked into `/etc/apt/apt.conf.d/99aixodia` so no Translation
   indexes ship or get decompressed in the guest.
3. Resolve the base package set (evidence: `debootstrap/required`
   + `debootstrap/base`, else existing dpkg status) plus extras
   with dependency closure. Default extras are `ca-certificates`
   (https roots; the original base had none) and `whiptail` (so
   debconf's Dialog frontend can ask package questions in the
   terminal instead of falling back). Download every `.deb` with
   host `apt-get download` (hash-verified against the lists).
4. Reinstall the `.debs` host-side: extract `data.tar` over
   staging so file contents match the shipped versions, and
   populate `/var/lib/dpkg/info/<pkg>[:<arch>].{list,md5sums,
   conffiles,postinst,...}` from `control.tar` plus the **real**
   `data.tar` file list. `/var/lib/dpkg/status` is generated from
   the `.deb` control files, including `Conffiles:` with md5s.
   Real `.list` files mean upgrading a base package removes its
   old files correctly — the old packaging's empty lists did not.
5. Host-side equivalents of the essential postinst work:
   `/etc/passwd`/`group` from base-passwd's master files plus the
   `_apt` sandbox user (uid from base-passwd master, primary
   group `nogroup`) and any
   other `adduser --system` users the base postinsts declare;
   `/etc/shadow`/`gshadow` mode 600; `update-alternatives` links
   and admin files parsed from the base postinsts (`awk -> mawk`
   etc.); the ca-certificates bundle and hash symlinks; `/tmp`
   1777, `/root` 700, usrmerge symlinks, apt `partial/` dirs owned
   by `_apt`.
6. Prebuild `/var/cache/apt/pkgcache.bin` with
   `apt-cache gencaches` inside a mount namespace (`unshare -rm`).
   The cache carries an apt-version-dependent validity field —
   measured 2026-12-28, a cache from host apt 3.0.3 was rejected
   by guest apt 3.0.4 and regenerated in ~5 minutes, while a
   cache from a host-architecture apt 3.0.4 binary was
   byte-identical to the guest-generated one — so the builder
   downloads the host-arch `apt` + `libapt-pkg7.0` `.deb`s at
   exactly the guest apt version from the pool and runs that
   `apt-cache` (falling back to the host one with a warning).
   where the staging apt/dpkg directories are bind-mounted over
   `/var/lib/apt`, `/var/cache/apt`, `/var/lib/dpkg`, `/etc/apt`,
   so paths embedded in the cache are the guest's `/var/...`
   paths. `srcpkgcache.bin` (~43 MB raw) is dropped unless
   `--keep-srcpkgcache`; only `apt-cache showsrc`/`build-dep`
   need it and `apt-get update` regenerates it.
7. Gate on `scripts/rootfs-check.sh` (0 errors required), then
   pack **ustar** tar + `gzip -n` and print a size report with
   sha256.

### Tar member order is load-bearing

apt decides cache validity by mtime (cache must be at least as new
as the lists and dpkg status), and the Android `RootfsInstaller`
does **not** preserve mtimes — extracted files get extraction
time. The tarball therefore orders members so that
`var/lib/apt/lists/*` come before `var/lib/dpkg/status`, and
`var/cache/apt/pkgcache.bin` is the **last** member. Sequential
extraction then gives the cache the newest mtime on device too,
and the first guest apt run opens the prebuilt cache instead of
regenerating it.

### Baked vs generated-on-device identity

| Item | Policy |
| --- | --- |
| `/etc/hostname`, `/etc/hosts` | Baked: `aixodia`, localhost entries |
| `/etc/resolv.conf` | Baked **fallback** public DNS (1.1.1.1, 8.8.8.8). The app/runtime should overwrite it with the device resolver; until it does, apt DNS still works |
| `/etc/timezone`, `/etc/localtime` | Baked UTC; device timezone injection is future app work |
| `LANG` | Baked `C.UTF-8` in `/etc/default/locale` |
| `/etc/machine-id` | Baked as `uninitialized` — never a shared id. Per-install generation is the app's job (not implemented yet; `--machine-id generate` exists for test images) |
| SSH host keys | None baked (no openssh-server in the base set) |
| `/etc/passwd` etc. | Baked from base-passwd masters + `_apt` |

## What RootfsInstaller expects

`app/.../local/RootfsInstaller.kt` downloads
`https://github.com/Tulipskun/aixodia-app/releases/download/rootfs-debian13/debian13-arm64.tgz`
(or reads a bundled asset of the same name) and extracts it with a
hand-rolled tar reader. Constraints that follow from that reader:

- **ustar only.** GNU longname (`L`) and pax (`x`) entries are
  skipped, silently dropping those files. Paths must fit ustar
  prefix form (≤255 chars, each component ≤100). The builder
  enforces this and fails the build otherwise.
- Only dirs, regular files, symlinks and hardlinks are extracted;
  device nodes are skipped (the runtime synthesizes `/dev`), and
  hardlink targets must appear earlier in the tar.
- **Only the executable bit survives extraction.** Modes such as
  `/tmp` 1777, `/root` 700, `/etc/shadow` 600 and setuid bits are
  correct in the tarball (and for host-side smoke tests) but are
  lost on device until the installer learns to apply modes.
  Ownership is likewise ignored (single app uid).
- Mtimes are not preserved — see the member-order note above.

Fixing the installer (modes, mtimes) is app-track work; the
tarball is already correct for when it lands.

## Publishing a refresh

Nothing is uploaded automatically. When you choose to publish:

```sh
bash scripts/build-rootfs.sh --from-tarball debian13-arm64.tgz \
    --out debian13-arm64.tgz.new
# smoke-test the new tarball first (fresh extraction):
bash scripts/rootfs-smoke.sh        # with AIXODIA_ROOTFS=<fresh extract>
gh release upload rootfs-debian13 debian13-arm64.tgz.new \
    --repo Tulipskun/aixodia-app --clobber
# (rename to debian13-arm64.tgz before upload; the asset name is
#  part of the download URL the app hardcodes)
```

Keep the asset name exactly `debian13-arm64.tgz` on the
`rootfs-debian13` release tag, or update
`RootfsInstaller.DEFAULT_DOWNLOAD_URL` in the same change.

## Refresh cadence

The shipped apt lists and `pkgcache.bin` are a snapshot. They stay
usable until the Debian pool rotates the referenced `.deb`
versions out (then installs 404 until the user runs
`apt-get update`, which always works because `InRelease`
verification uses the baked keyring). In practice:

- Rebuild and republish roughly **monthly**, and after each Debian
  point release (13.x) or a security update to a base package
  (libc6, apt, dpkg, openssl, sqv).
- `scripts/rootfs-check.sh` warns when the newest shipped list is
  over 30 days old — treat that warning on the release tarball as
  the refresh trigger.
- A rebuild is cheap: the workdir caches downloaded `.deb`s, and
  only changed packages are refetched.

## Known remaining gaps

- Maintainer-script effects beyond the ones listed above are not
  simulated (e.g. `ldconfig` cache generation — the guest loader
  works without `/etc/ld.so.cache` via default search paths;
  dpkg triggers are recorded in `info/*.triggers` but not run).
- `srcpkgcache.bin` is not shipped (see above).
- Installer mode/mtime loss on device (see above).
- Per-install `machine-id`, device DNS and timezone injection
  need app/runtime support.
