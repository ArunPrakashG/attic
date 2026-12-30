#!/bin/bash
# Someone who reads only the start of each file in a folder, where some files were larger once and are stored in one piece now: the guess for the
# next file must ask for something that exists, and must not hold up or fail the one who then reads that file.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/heads; URL=http://127.0.0.1:9124/bucket
end() { sudo umount $W/mnt 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9124 .*$W/s3"; exit $1; }
sudo umount $W/mnt 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,src/d,s3/bucket}
for i in $(seq 10 25); do
  if [ $((i % 4)) = 0 ]; then seq $((i * 1000000)) $((i * 1000000 + 11000)) > $W/src/d/$i; else head -c 2000000 /dev/urandom > $W/src/d/$i; fi
done
tmux new-session -d -s attic-heads-s3 "rclone serve s3 --addr 127.0.0.1:9124 --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1
$BIN pack $W/src $URL || end 1
up() { tmux new-session -d -s attic-heads "sudo $BIN mount $URL $W/mnt $W/cache 256 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $W/mnt && return; sleep .1; done; echo "did not mount"; end 1; }
up
for i in 12 16 20 24; do for d in $W/src/d $W/mnt/d; do seq $((i * 1000000)) $((i * 1000000 + 80000)) > $d/$i; truncate -s 99000 $d/$i; done; done
sudo $BIN sync $W/cache; sudo umount $W/mnt; while tmux has-session -t "=attic-heads" 2>/dev/null; do sleep .1; done; sudo rm -rf $W/cache; up
bad=0
for f in $W/src/d/*; do
  n=$(basename $f); s=$(date +%s%N)
  if [ $((n % 4)) = 0 ]; then cmp $f $W/mnt/d/$n || bad=1; else cmp -n 4096 $f $W/mnt/d/$n || bad=1; fi
  ms=$((($(date +%s%N) - s) / 1000000)); [ $ms -lt 2000 ] || { echo "$n took $ms ms"; bad=1; }
  sleep .05
done
grep "fetch of" $W/log && bad=1
[ $bad = 0 ] && echo PASSED || echo FAILED
end $bad
