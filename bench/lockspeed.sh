#!/bin/bash
# What encryption costs: the same work on a drive without a key and on one with it, one after the other and in turns.
# Uses a local S3 server, so that the network hides nothing. Usage: lockspeed.sh [rounds]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/lockspeed; U=http://127.0.0.1:9151/bucket; M=$W/mnt
quit() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9151 .*$W/s3"; rm -rf $W/src; exit $1; }
up() { tmux new-session -d -s attic-lockspeed "sudo $K $BIN mount $U/$1 $M $W/$2 4096 2>&1 | tee -a $W/log"; for i in $(seq 400); do mountpoint -q $M && return; sleep .05; done; echo "FAILED: did not mount"; quit 1; }
down() { sudo umount $M; while tmux has-session -t "=attic-lockspeed" 2>/dev/null; do sleep .1; done; }
used() { local p=$(pgrep -f "^$BIN mount $U"); awk '{print ($14 + $15) / 100}' /proc/$p/stat; }
timed() { local what=$1 a=$(used) t=$(date +%s.%N); shift; "$@" > /dev/null; echo "$(date +%s.%N) $t $(used) $a" | awk -v w="$what" -v n="$N" '{printf "%-10s %-34s %6.2f s, Attic used %5.2f s of processor time\n", n, w, $1 - $2, $3 - $4}'; }
fresh() { sync; echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null; }
sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9151 .*$W/s3"; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,src,s3/bucket}
$BIN new-key $W/key > /dev/null
tmux new-session -d -s attic-lockspeed-s3 "rclone serve s3 --addr 127.0.0.1:9151 --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1.5
python3 -c "
import os, random
r = random.Random(1); s = '$W/src'
with open(s + '/film', 'wb') as f:
    for _ in range(1000): f.write(r.randbytes(1 << 20))
words = [bytes(r.choices(b'abcdefghijklmnop', k=r.randrange(2, 9))) for _ in range(5000)]
os.mkdir(s + '/code')
for i in range(10000):
    if i % 100 == 0: os.mkdir(f'{s}/code/{i // 100}')
    open(f'{s}/code/{i // 100}/{i}', 'wb').write(b' '.join(r.choices(words, k=r.randrange(20, 2000))))"
for r in $(seq ${1:-3}); do for N in plain encrypted; do
  K=; [ $N = plain ] || K="ATTIC_SECRET_FILE=$W/key"
  up $N$r a$N$r; fresh
  timed "copy 1 GB in and send it" sh -c "cp $W/src/film $M/ && sudo $BIN sync $W/a$N$r"
  timed "copy 10,000 files in and send them" sh -c "cp -r $W/src/code $M/ && sudo $BIN sync $W/a$N$r"
  down; fresh; up $N$r b$N$r
  timed "read 1 GB from the bucket" cat $M/film
  timed "read 10,000 files from the bucket" sh -c "find $M/code -type f | xargs -P8 -n50 cat"
  cmp $M/film $W/src/film || { echo "FAILED: other content"; quit 1; }; diff -r $M/code $W/src/code || { echo "FAILED: other content"; quit 1; }
  down; echo "           in the bucket: $(du -sb $W/s3/bucket/$N$r | cut -f1) bytes"; sudo rm -rf $W/a$N$r $W/b$N$r $W/s3/bucket/$N$r
done; done
quit 0
