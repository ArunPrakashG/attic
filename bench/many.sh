#!/bin/bash
# Memory and speed with very many files. Usage: many.sh [files]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}; N=${1:-1000000}
W=$HOME/.cache/attic-bench/many; PORT=9153; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; sleep 1; sudo rm -rf --one-file-system $W; exit $1; }
up() { tmux new-session -d -s attic-many "sudo $BIN mount $U $M $W/cache 2048 2>&1 | tee -a $W/log"; for i in $(seq 600); do mountpoint -q $M && return; sleep .1; done; echo "did not mount"; tail -5 $W/log; end 1; }
down() { sudo umount $M; for i in $(seq 600); do tmux has-session -t attic-many 2>/dev/null || return; sleep .1; done; echo "did not stop"; end 1; }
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
ls -la $W/cache $W/s3/bucket | awk '{print $5, $9}' | grep -E 'journal|index'
down; end 0
