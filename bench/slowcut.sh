#!/bin/bash
# Power cuts while a slow disk is still busy with a sync: what was saved with fsync must be there, and what was only
# closed may be missing or empty, but never wrong. Usage: slowcut.sh [delay of each write in ms] [rounds]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/slowcut; PORT=9164; M=$W/mnt; U=http://127.0.0.1:$PORT/bucket; MS=${1:-20}; R=${2:-6}
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
clear() { sudo umount -l $M 2>/dev/null; sudo pkill -9 -f "^$BIN mount $U"; nos3; for d in disk disk2; do for i in $(seq 60); do sudo umount $W/$d 2>/dev/null; mountpoint -q $W/$d || break; sleep .5; done; done; sudo dmsetup remove --retry attic-slowcut 2>/dev/null; [ -n "$L" ] && sudo losetup -d $L; L=; }
fail() { echo "FAILED: $*"; tail -5 $W/log; clear; exit 1; }
up() { tmux new-session -d -s attic-slowcut "sudo ATTIC_BOOT=$2 $BIN mount $U $M $W/$1/cache 4096 2>&1 | tee -a $W/log"; for i in $(seq 1200); do mountpoint -q $M && return; sleep .05; done; fail "did not mount"; }
for r in $(seq $R); do
  clear; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,disk,disk2,s3/bucket}
  truncate -s 8G $W/img; mkfs.ext4 -q $W/img; L=$(sudo losetup -f --show $W/img)
  echo "0 $(sudo blockdev --getsz $L) delay $L 0 0 $L 0 $MS" | sudo dmsetup create attic-slowcut && sudo mount /dev/mapper/attic-slowcut $W/disk && sudo chown $USER $W/disk || fail "no slow disk"
  tmux new-session -d -s attic-s3sc "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; up disk aaa
  python3 - $M $W <<'P' &
import os, sys, threading, time
m, w = sys.argv[1:]
log = open(f"{w}/closed", "w", 1)
def big():
    with open(f"{m}/big", "wb", 0) as f:
        for i in range(2000): f.write(bytes([i % 251]) * (1 << 20)); time.sleep(.03)
def save(kind, sync, pause, start):
    try:
        for i in range(start, 1 << 30):
            n = i * 7919 % 60000 + 1; name = f"{kind}{i}"
            with open(f"{m}/{name}", "wb") as f:
                f.write((f"{name} " * (n // 4)).encode()[:n])
                if sync: f.flush(); os.fsync(f.fileno())
            log.write(f"{name} {n} {time.time()} {int(sync)}\n"); time.sleep(pause)
    except OSError: pass
for a in (big, lambda: save("c", False, .004, 0), lambda: save("s", True, .05, 0)):
    threading.Thread(target=lambda a=a: (a(), os._exit(0)), daemon=True).start()
time.sleep(120)
P
  w=$!; sleep $((8 + r)).$((r * 137 % 1000)); k=$(date +%s.%N); cp --reflink=always $W/img $W/cut.img || fail "clone"
  sudo pkill -9 -f "^$BIN mount $U"; sleep .3; sudo umount -l $M; wait $w; for i in $(seq 100); do tmux has-session -t "=attic-slowcut" 2>/dev/null || break; sleep .1; done
  nos3; sleep .5; tmux new-session -d -s attic-s3sc "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1
  sudo mount -o loop $W/cut.img $W/disk2; up disk2 bbb
  python3 - $M $W $r $k <<'P' || bad=1
import sys
m, w, r, k = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])
n = {"fsync": 0, "closed": 0, "missing": 0, "empty": 0, "LOST": 0, "WRONG": 0}
for l in open(f"{w}/closed"):
    name, size, t, sync = l.split(); size, sync = int(size), sync == "1"
    if float(t) > k: continue
    n["fsync" if sync else "closed"] += 1
    try: got = open(f"{m}/{name}", "rb").read()
    except FileNotFoundError: got = None
    except OSError: got = b"?"
    if got == (f"{name} " * (size // 4)).encode()[:size]: continue
    if sync: n["LOST"] += 1
    elif got is None: n["missing"] += 1
    elif not got: n["empty"] += 1
    else: n["WRONG"] += 1
print(f"cut {r}:", ", ".join(f"{v} {k}" for k, v in n.items()), flush=True)
sys.exit(n["LOST"] + n["WRONG"] > 0)
P
done
clear; grep -aiE 'panic|has no blocks|damaged' $W/log | sort | uniq -c | head -5
[ -z "$bad" ] || { echo "FAILED: content was lost or wrong"; exit 1; }
echo PASSED
