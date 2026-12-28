#!/bin/bash
# Programs that write through mapped memory: how fast, and whether nothing is lost when the drive is stopped by a
# signal, or its cache is dropped, right after. Uses a local S3 server.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/mapped; PORT=9151; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
end() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
gone() { for i in $(seq 300); do tmux has-session -t "=attic-map" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
up() { tmux new-session -d -s attic-map "sudo $BIN mount $U $M $W/cache 1024 2>&1 | tee -a $W/log"; for i in $(seq 200); do mountpoint -q $M && sleep .3 && return; sleep .05; done; fail "did not mount"; }
sudo umount -l $M 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3m "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 2; up
dev=$(awk -v m=$M '$5 == m {print $3}' /proc/self/mountinfo | tail -1); echo "limits: strict $(cat /sys/class/bdi/$dev/strict_limit), $(cat /sys/class/bdi/$dev/max_ratio)%"
[ "$(cat /sys/class/bdi/$dev/strict_limit)" = 0 ] || fail "the kernel's limit is still on"
fill() { python3 - "$@" <<'P'
import mmap, os, random, sys, time
paths, seed = sys.argv[2:], int(sys.argv[1])
for p in paths:  # each page is changed twice, a stretch at a time, as a linker does it
    rnd = random.Random(seed); fd = os.open(p, os.O_RDWR | os.O_CREAT | os.O_TRUNC); size = 150 << 20
    os.ftruncate(fd, size); m = mmap.mmap(fd, size); t = time.time()
    for r in range(2):
        parts = list(range(0, size, 64 << 10)); rnd.shuffle(parts)
        for at in parts: m[at + r * 20000: at + r * 20000 + 40000] = rnd.randbytes(40000)
    m.close(); os.close(fd); print(f"150 MB in {time.time() - t:.2f} s: {os.path.basename(p)}")
P
}
for round in 1 2 3; do
  fill $round $M/a $W/plain
  sudo pkill -TERM -f "^$BIN mount $U"; gone; sudo umount -l $M 2>/dev/null; up
  cmp $M/a $W/plain || fail "content after a stop by a signal, round $round"
done
fill 9 $M/a $W/plain; sudo $BIN sync $W/cache > /dev/null; sync $M/a; sudo $BIN sync $W/cache > /dev/null
sudo umount $M; gone; sudo rm -rf $W/cache; up; cmp $M/a $W/plain || fail "content from the bucket"
grep -aE "could not|slower|panic" $W/log; echo PASSED; end 0
