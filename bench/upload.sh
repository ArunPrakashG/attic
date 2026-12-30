#!/bin/bash
# How fast changes leave when the bucket takes a second to confirm each upload and some connections get stuck.
# Usage: upload.sh [MB]. Uses a local S3 server behind line.py.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/upload; PORT=9154; M=$W/mnt; MB=${1:-1000}
end() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; pkill -f "^python3 .*line.py 9155 $PORT $W/mode"; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-upload "sudo $BIN mount http://127.0.0.1:9155/bucket $M $W/$1 4096 2>&1 | tee -a $W/log"; for i in $(seq 200); do mountpoint -q $M && return; sleep .05; done; fail "did not mount"; }
down() { sudo umount $M; for i in $(seq 600); do tmux has-session -t "=attic-upload" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
sudo umount -l $M 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,s3/bucket}; echo ok > $W/mode
tmux new-session -d -s attic-s3u "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"
tmux new-session -d -s attic-line "python3 $HERE/bench/line.py 9155 $PORT $W/mode > $W/line.log 2>&1"; sleep 2; up cache
echo late > $W/mode; s=$(date +%s%N); most=0
python3 - $M $MB <<'P'
import os, random, sys
rnd = random.Random(1)
for i in range(int(sys.argv[2]) // 20):
    with open(f"{sys.argv[1]}/{i}", "wb") as f:
        for k in range(20): f.write(b"".join(rnd.randbytes(8192) * 4 for _ in range(32)))  # shrinks to a quarter, about as build files do
P
sudo $BIN sync $W/cache > /dev/null & p=$!
while kill -0 $p 2>/dev/null; do n=$(awk '/VmRSS/ {print int($2 / 1024)}' /proc/$(pgrep -f "^$BIN mount http://127.0.0.1:9155" | tail -1)/status); [ "$n" -gt $most ] && most=$n; sleep .2; done
echo "$MB MB sent in $(( ($(date +%s%N) - s) / 1000000 )) ms, at most $most MB of memory"; echo ok > $W/mode
was=$(cat $M/* | sha1sum); down; grep -a "^stopped" $W/log | tail -1 | cut -d, -f1
up other; [ "$was" = "$(cat $M/* | sha1sum)" ] || fail "content differs on a fresh start"; down; echo PASSED; end 0
