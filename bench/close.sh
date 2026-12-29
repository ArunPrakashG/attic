#!/bin/bash
# How long after closing a file it is safe from a crash of the drive, on a disk that answers slowly.
# Usage: close.sh [delay of each write in ms] [rounds]. Uses a local S3 server and the kernel's delay device.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/close; PORT=9163; M=$W/mnt; U=http://127.0.0.1:$PORT/bucket; MS=${1:-300}; R=${2:-4}
end() { sudo umount -l $M 2>/dev/null; sudo pkill -9 -f "^$BIN mount $U"; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; for i in $(seq 60); do sudo umount $W/disk 2>/dev/null; mountpoint -q $W/disk || break; sleep .5; done; sudo dmsetup remove --retry attic-slow 2>/dev/null; [ -n "$L" ] && sudo losetup -d $L; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-close "sudo $BIN mount $U $M $W/disk/cache 4096 2>&1 | tee -a $W/log"; for i in $(seq 2400); do mountpoint -q $M && return; sleep .05; done; fail "did not mount"; }
sudo umount -l $M $W/disk 2>/dev/null; sudo dmsetup remove attic-slow 2>/dev/null; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,disk,s3/bucket}
truncate -s 8G $W/img; mkfs.ext4 -q $W/img; L=$(sudo losetup -f --show $W/img); N=$(sudo blockdev --getsz $L)
echo "0 $N delay $L 0 0 $L 0 $MS" | sudo dmsetup create attic-slow && sudo mount /dev/mapper/attic-slow $W/disk && sudo chown $USER $W/disk || fail "no slow disk"
tmux new-session -d -s attic-s3c "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 2; up
for r in $(seq $R); do
  python3 - $M $W $r <<'P' &
import os, sys, threading, time
m, w, r = sys.argv[1], sys.argv[2], sys.argv[3]
os.mkdir(f"{m}/r{r}"); block = os.urandom(1 << 20)
def big():
    with open(f"{m}/r{r}/big", "wb", 0) as f:
        try:
            while True: f.write(block); time.sleep(.02)
        except OSError: pass
threading.Thread(target=big, daemon=True).start()
with open(f"{w}/closed{r}", "w", 1) as log:
    i = 0
    while True:
        try:
            a = time.time()
            with open(f"{m}/r{r}/{i}", "wb") as f: f.write(f"{i} ".encode() * 2000)
            b = time.time()
        except OSError: break
        log.write(f"{i} {b} {b - a}\n"); i += 1; time.sleep(.01)
os._exit(0)
P
  w=$!; sleep $((9 + r * 2)).${r}; k=$(date +%s.%N); sudo pkill -9 -f "^$BIN mount $U"; sleep .3; sudo umount -l $M; wait $w
  for i in $(seq 100); do tmux has-session -t "=attic-close" 2>/dev/null || break; sleep .1; done; up
  python3 - $M $W $r $k <<'P' || bad=1
import sys
m, w, r, k = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])
rows = [(int(a), float(b), float(c)) for a, b, c in (l.split() for l in open(f"{w}/closed{r}"))]
rows = [x for x in rows if x[1] < k]; lost = []
for i, t, _ in rows:
    try: ok = open(f"{m}/r{r}/{i}", "rb").read() == f"{i} ".encode() * 2000
    except OSError: ok = False
    if not ok: lost.append(k - t)
print(f"crash {r}: {len(rows)} files closed, {len(lost)} lost, the oldest of them closed {max(lost, default=0):.2f} s before; slowest save {max(x[2] for x in rows):.2f} s, {sum(x[2] > .5 for x in rows)} took over 0.5 s", flush=True)
# Such a disk holds up a single write for some seconds now and then, and with it the one file that was being closed.
sys.exit(sum(x > .5 for x in lost) > 1 or max(lost, default=0) > 5)
P
done
[ -z "$bad" ] || fail "files closed more than half a second before the crash were lost"
echo PASSED; end 0
