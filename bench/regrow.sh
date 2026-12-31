#!/bin/bash
# A file is cut short and grows again, the bucket hears of the cut while the new end still waits, and then the drive is
# killed. The new end must be there afterwards, and reach the bucket. Usage: regrow.sh. Uses a local S3 server.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/regrow; PORT=9167; M=$W/mnt; U=http://127.0.0.1:$PORT/bucket
gone() { for i in $(seq 300); do tmux has-session -t "=attic-regrow" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
end() { sudo umount -l $M 2>/dev/null; sudo pkill -9 -f "^$BIN mount $U"; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-regrow "sudo $BIN mount $U $M $W/cache 64 2>&1 | tee -a $W/log"; for i in $(seq 600); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
sudo umount -l $M 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3g "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; up
head -c 3000000 /dev/urandom > $W/want; cp $W/want $M/a; sudo $BIN sync $W/cache
logs() { ls $W/s3/bucket/log 2>/dev/null | wc -l; }
truncate -s 2000000 $W/want $M/a; head -c 105030 /dev/urandom > $W/end; cat $W/end >> $W/want; cat $W/end >> $M/a
# It changes all the time, so it is not sent. The other file makes the bucket hear of the rest after 30 seconds.
n=$(logs); for i in $(seq 600); do printf x | tee >(dd of=$W/want bs=1 seek=2100000 conv=notrunc status=none) | dd of=$M/a bs=1 seek=2100000 conv=notrunc status=none
  echo $i > $M/b; [ $(logs) -gt $n ] && break; sleep .1; done
[ $(logs) -gt $n ] || fail "nothing was sent"
sleep 1; sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; gone; up
cmp $W/want $M/a || fail "wrong right after the crash"
sudo $BIN sync $W/cache; sudo umount $M; gone; sudo rm -rf $W/cache; up
cmp $W/want $M/a || fail "the new end never reached the bucket"
echo PASSED; end 0
