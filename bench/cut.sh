#!/bin/bash
# Power cuts at bad moments: just after content was fetched, and just after a restart that followed a crash.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/cut; PORT=9144; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
s3() { tmux new-session -d -s attic-s3c "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; for i in $(seq 60); do curl -s -m 5 -o /dev/null $U && return; sleep .5; done; fail "no test server"; }
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; sleep 1; sudo umount $W/img $W/img2 2>/dev/null; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-cut "sudo ATTIC_SMALL=1 $2 $BIN mount $U $M $W/$1 512 2>&1 | tee -a $W/log"; for i in $(seq 800); do mountpoint -q $M && return; sleep .05; tmux has-session -t "=attic-cut" 2>/dev/null || break; done; fail "did not mount"; }
down() { sudo umount $M || fail "busy"; for i in $(seq 300); do tmux has-session -t "=attic-cut" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
killed() { sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; for i in $(seq 100); do tmux has-session -t "=attic-cut" 2>/dev/null || return; sleep .05; done; }
# The cache sits on its own disk image, and a clone of the image holds only what had really been written.
disk() { sudo umount $W/img 2>/dev/null; rm -f $W/disk.img; truncate -s 2G $W/disk.img; mkfs.ext4 -q $W/disk.img; sudo mount -o loop $W/disk.img $W/img; sudo chown $USER $W/img; }
cut() { cp --reflink=always $W/disk.img $W/cut.img || fail "clone"; }
after() { sudo mount -o loop $W/cut.img $W/img2; up img2/cache ATTIC_BOOT=abc; }
sudo umount -l $M 2>/dev/null; nos3; sudo umount $W/img $W/img2 2>/dev/null; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,img,img2,s3/bucket}; s3
bad=0
echo "== just after content was fetched"
up first; for i in 0 1 2 3; do head -c 20000000 /dev/urandom > $W/a$i; cp $W/a$i $M/a$i; done; sudo $BIN sync $W/first > /dev/null; down
for round in 1 2 3; do
  disk; up img/cache; for i in $(seq 3000); do echo $i > $M/r$round-$((i % 500)); done; for i in 0 1 2 3; do cat $M/a$i > /dev/null; done
  n=$(sudo sh -c "ls $W/img/cache/journal*"); for i in $(seq 4000); do echo $i > $M/r$round-$((i % 500)); [ "$(sudo sh -c "ls $W/img/cache/journal*")" = "$n" ] || break; done; cut
  echo "round $round: a new journal after $i small files"
  killed; after; for i in 0 1 2 3; do cmp $W/a$i $M/a$i || bad=$((bad + 1)); done; down; sudo umount $W/img2
  # What the first drive had not sent is given up with its disk; the bucket goes on from what it has.
done
echo "files that read wrong: $bad"; first=$bad; bad=0
echo "== just after a small change to content that was fetched"
for round in 1 2 3; do
  disk; up img/cache; python3 -c "
import os
for i in range(4):
    for f in (f'$M/a{i}', f'$W/a{i}'):
        with open(f, 'r+b') as h:
            for k in range(0, 20_000_000, 1 << 20): h.seek(k + 500_000); h.write(b'round $round')
            h.flush(); os.fsync(h.fileno())" || fail writer
  cut; killed; after; for i in 0 1 2 3; do cmp $W/a$i $M/a$i || bad=$((bad + 1)); done
  sudo $BIN sync $W/img2/cache > /dev/null; down; sudo umount $W/img2; sudo rm -rf $W/first; up first
  for i in 0 1 2 3; do cmp $W/a$i $M/a$i || { echo "wrong in the bucket too"; bad=$((bad + 1)); }; done; down
done
echo "files that read wrong: $bad"; first=$((first + bad)); bad=0
echo "== just after a restart that followed a crash"
for round in 1 2 3; do
  disk; up img/cache; nos3; sleep .3
  python3 -c "
import os
for i in range(60):
    with open(f'$M/safe{i}', 'wb') as h: h.write(bytes([i + $round]) * (i * 4001 + 1)); h.flush(); os.fsync(h.fileno())" || fail writer
  killed; up img/cache; cut; killed; after
  python3 -c "
import sys
bad = 0
for i in range(60):
    try: bad += open(f'$M/safe{i}', 'rb').read() != bytes([i + $round]) * (i * 4001 + 1)
    except OSError: bad += 1
print('round $round:', bad, 'of 60 saved files lost'); sys.exit(bad > 0)" || bad=$((bad + 1))
  down; sudo umount $W/img2; s3
done
grep -aiE 'panic|has no blocks' $W/log | sort | uniq -c | head -5
[ $first = 0 ] && [ $bad = 0 ] || fail "content was lost"
echo PASSED; end 0
