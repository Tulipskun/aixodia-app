# Device verification checklist (local terminal)

Goal: local terminal >= Appine benchmark (spawn 0.9x, find 1.0x native).
Run after updating the app through the in-app updater. Note phone model,
Android version, and whether native DBT was on for every number.

## 0. Enable native DBT (optional, for the on/off comparison)

Settings -> Local terminal -> "Native DBT (experimental)" on, then
force-stop and reopen the app (the gate is read once per process).
Opening the local terminal prints one line:

- `[aixodia] native DBT armed (W^X probe ok)` — tier-2 active.
- `[aixodia] native DBT unavailable (W^X probe denied); tier-1 DBT` —
  device denies executable anonymous memory; shell still works.

## 1. Basics

```sh
cd / && ls
ls -ld /tmp /root          # expect drwxrwxrwt / drwx------
cat /etc/resolv.conf       # DNS of the current network
date                       # device timezone
id; hostname
```

`ls /` must list only real entries (bin boot debootstrap dev etc home
lib proc root run sbin sys tmp usr var) — no garbage quoted names.

## 2. apt

```sh
time apt-cache policy vim   # first run: seconds, no ~500s regeneration
apt-get update
apt-get install -y hello && hello
```

## 3. Workloads

```sh
python3 -c 'print(sum(range(101)))'        # after installing python3
node -e 'console.log(42, process.version)' # after installing nodejs
gcc -O2 -x c - -o /tmp/h <<'EOF'
#include <stdio.h>
int main(void){printf("gcc-ok %d\n",42);return 0;}
EOF
/tmp/h
unshare -Urmpf sh -c 'echo pid=$$; id; mount -t proc proc /proc; ls /proc'
sleep 0.2 & wait; echo job-ok
```

## 4. Timing (run each with native OFF, then ON + app restart)

```sh
time sh -c 'i=0; while [ $i -lt 100 ]; do /bin/true; i=$((i+1)); done'
time find /usr -type f | wc -l
head -c 16777216 /dev/urandom > /tmp/blob
time md5sum /tmp/blob
time sha256sum /tmp/blob
```

Record wall times both ways. Spawn/find ratios vs native are the gap
to the Appine benchmark; md5/sha256 show DBT compute speed.

## 5. Terminal UX

- Open 3+ tabs (+ button), switch, close one; shells keep running.
- `htop` or `tail -f` updates without keypresses.
- Rotate: shell and scrollback survive.
- Kitty/Sixel image: `apt-get install -y chafa && chafa --format=kitty /usr/share/pixmaps/*.png` (or sixel).
- Close app mid rootfs download, reopen: install retries cleanly.
