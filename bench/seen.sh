#!/bin/bash
# One drive on two computers: how long until a change can be seen on the other one, and what it costs to look when
# nothing changes. Usage: seen.sh [tries]. Uses a local S3 server, so the time for the upload itself is short.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/seen; PORT=9126; U=http://127.0.0.1:$PORT/bucket
end() { sudo umount -l $W/one $W/two 2>/dev/null; sleep 1; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; exit $1; }
sudo umount -l $W/one $W/two 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{one,two,s3/bucket}
tmux new-session -d -s attic-seen-s3 "rclone serve s3 -vv --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1
for n in one two; do tmux new-session -d -s attic-seen-$n "sudo ATTIC_NAME=$n $BIN mount $U $W/$n $W/cache-$n 1024 2>&1 | tee -a $W/$n.log"
  for i in $(seq 200); do mountpoint -q $W/$n && break; sleep .1; done; mountpoint -q $W/$n || { echo "FAILED: $n did not mount"; end 1; }; done
now() { date +%s%3N; }
seen() { local a=$(now); until [ "$(stat -c %s "$1" 2>/dev/null)" = "$2" ]; do sleep .05; [ $(($(now) - a)) -gt 120000 ] && { echo "FAILED: $1 did not come"; end 1; }; done; }
for t in $(seq ${1:-4}); do for w in "one two" "two one"; do set -- $w
  a=$(now); echo "try $t from $1" > $W/$1/note-$1; mv $W/$1/note-$1 $W/$1/n-$t-$1; seen $W/$2/n-$t-$1 $(stat -c %s $W/$1/n-$t-$1); b=$(now); cmp $W/$1/n-$t-$1 $W/$2/n-$t-$1 || end 1
  head -c 100M /dev/urandom > $W/big; c=$(now); cp $W/big $W/$1/big-$1; d=$(now); until cmp -s $W/big $W/$2/big-$1; do sleep .2; [ $(($(now) - c)) -gt 200000 ] && { echo "FAILED: the big file is not the same"; end 1; }; done; e=$(now)
  sleep $((RANDOM % 5)); f=$(now); rm $W/$2/n-$t-$1; while [ -e $W/$1/n-$t-$1 ]; do sleep .05; done; g=$(now)
  echo "from $1 to $2: a small file after $((b - a)) ms, 100 MB after $((e - d)) ms, a deleted file is gone after $((g - f)) ms"
done; done
sleep 30; for s in 60; do a=$(grep -c "GET\|HEAD\|PUT" $W/s3.log); sleep $s; echo "requests of both together in $s quiet seconds: $(($(grep -c "GET\|HEAD\|PUT" $W/s3.log) - a))"; done
for n in one two; do sudo umount $W/$n; done; sleep 2; tail -qn1 $W/one.log $W/two.log; end 0
