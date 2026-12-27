#!/bin/bash
# Memory and speed with very many files. Usage: [LIST_MB=60] many.sh [files]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}; N=${1:-1000000}
. "$(dirname "$0")/place.sh"
W=$B/many; PORT=9153; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; sleep 1; sudo rm -rf --one-file-system $W; exit $1; }
up() { tmux new-session -d -s attic-many "sudo $BIN mount $U $M $W/cache 2048 ${LIST_MB:+list=$LIST_MB} 2>&1 | tee -a $W/log"; for i in $(seq 600); do mountpoint -q $M && return; sleep .1; done; echo "did not mount"; tail -5 $W/log; end 1; }
down() { sudo umount $M; for i in $(seq 600); do tmux has-session -t "=attic-many" 2>/dev/null || return; sleep .1; done; echo "did not stop"; end 1; }
mem() { local p=$(pgrep -f "^$BIN mount $U"); echo "$1: $(awk '/^RssAnon/{a=$2} /^VmHWM/{h=$2} END{printf "%d MB, at most %d MB", a/1024, h/1024}' /proc/$p/status)"; }
sudo umount -l $M 2>/dev/null; nos3; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3m "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; up
mem "empty"
python3 - $M $N <<'E'
import os, sys, time
m, n = sys.argv[1], int(sys.argv[2]); t = time.time()
for i in range(n):
    if i % 10000 == 0: os.mkdir(f"{m}/project-{i // 10000}")
    if i % 100 == 0: d = f"{m}/project-{i // 10000}/component-{i // 100 % 100}"; os.mkdir(d)
    fd = os.open(f"{d}/source-file-{i:07}.txt", os.O_WRONLY | os.O_CREAT); os.write(fd, b"x" * 100); os.close(fd)
print(f"{n} files written in {time.time() - t:.0f} s")
E
mem "right after writing"
sudo $BIN sync $W/cache | head -2; mem "all sent"; sleep 30; mem "after a rest"; down; up; sleep 2; grep ready $W/log | tail -1; mem "after a new start"
s=$(date +%s.%N); find $M | wc -l; e=$(date +%s.%N); echo "list all: $(python3 -c "print(round($e - $s, 1))") s"; mem "after listing all"
python3 - $M $N <<'E'
import os, random, sys, time
m, n = sys.argv[1], int(sys.argv[2]); r = random.Random(1); t = time.time()
for _ in range(20000):
    i = r.randrange(n); os.path.exists(f"{m}/project-{i // 10000}/component-{i // 100 % 100}/no-{i}")
print(f"20,000 lookups of names that do not exist: {time.time() - t:.2f} s")
E
echo "on this PC: $(sudo du -shc $W/cache/list* $W/cache/journal* 2>/dev/null | tail -1 | cut -f1) for the list and the journal; in the bucket: $(du -shc $W/s3/bucket/{index,list} 2>/dev/null | tail -1 | cut -f1) for the listing"
a=$(du -sb $W/s3/bucket | cut -f1); touch $W/mark; sleep 1; for i in $(seq 60); do echo $i > $M/project-0/one-more; sudo $BIN sync $W/cache >/dev/null; done; sleep 15
echo "60 small changes sent one by one: listing objects written since: $(find $W/s3/bucket/{index,list} -type f -newer $W/mark -printf '%s\n' 2>/dev/null | awk '{n++; s += $1} END {printf "%d, %.1f MB", n, s / 1e6}')"
sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; sleep .5; up; echo "start after a crash: $(grep ready $W/log | tail -1)"
down; sudo rm -rf $W/cache; up; echo "start with an empty cache: $(grep ready $W/log | tail -1)"; mem "then"
s=$(date +%s.%N); rm -rf $M/project-1?; e=$(date +%s.%N); echo "delete 100,000 files: $(python3 -c "print(round($e - $s, 1))") s"
down; end 0
