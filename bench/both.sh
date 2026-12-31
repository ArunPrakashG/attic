#!/bin/bash
# One drive on two computers: both change the same folders, often without hearing of each other, get cut off and killed,
# and must end up the same with nothing lost. Usage: both.sh [rounds] [steps] [seed]. Uses a local S3 server.
HERE=$(cd "$(dirname "$0")/.." && pwd); export ATTIC_BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=${ATTIC_BOTH:-$B/both}; PORT=9124
stop() { sudo pkill -9 -f "^[^ ]*attic[^ ]* mount http://127.0.0.1:91[0-9]*/bucket $W/"; sleep .3; sudo umount -l $W/one $W/two 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; pkill -f "^python3 $HERE/bench/line.py 913[12] $PORT $W/"; sleep .2; }
stop; sudo rm -rf $W; mkdir -p $W/{one,two,logs,s3/bucket}
tmux new-session -d -s attic-both-s3 "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"
for i in 1 2; do echo ok > $W/mode$i; tmux new-session -d -s attic-both-line$i "python3 $HERE/bench/line.py 913$i $PORT $W/mode$i $W/logs > $W/line$i.log 2>&1"; done
sleep 1
python3 $HERE/bench/both.py $W "${1:-12}" "${2:-60}" "${3:-1}"; R=$?
stop; exit $R
