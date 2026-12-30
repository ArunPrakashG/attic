#!/bin/bash
# Whether a cache on a disk that compresses holds more, and still stays within its size. Usage: weight.sh
# Uses a small btrfs in memory and a local S3 server.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
W=/dev/shm/attic-weight; PORT=9126; M=$W/mnt; U=http://127.0.0.1:$PORT/bucket; MB=200
end() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; for i in $(seq 100); do tmux has-session -t "=attic-weight" 2>/dev/null || break; sleep .1; done; sudo umount $W/disk 2>/dev/null && rm -rf $W; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
disk() { sync -f $W/disk; sudo du -sm $W/disk/cache/f $W/disk/cache/small | awk '{s += $1} END {print s}'; }
real() { sync -f $W/disk; df -m --output=used $W/disk | tail -1 | tr -d ' '; }
look() { sudo $BIN status $W/disk/cache | sed -n 3p; echo "  $1: $(disk) MB of content, $(real) MB used on the whole disk"; }
up() { tmux new-session -d -s attic-weight "sudo $BIN mount $U $M $W/disk/cache $MB 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
down() { sudo umount $M; for i in $(seq 300); do tmux has-session -t "=attic-weight" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
sudo umount -l $M $W/disk 2>/dev/null; rm -rf $W; mkdir -p $W/{mnt,disk,s3/bucket}; truncate -s 2G $W/img; mkfs.btrfs -q $W/img
sudo mount -o loop,noatime,compress=zstd:1 $W/img $W/disk; sudo chown $USER $W/disk
tmux new-session -d -s attic-s3w "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; up; sudo chattr +m $W/disk/cache/small # as btrfs does by itself now and then
for i in $(seq 40); do seq $((i * 10000000)) $((i * 10000000 + 1100000)) > $M/text$i; [ $((i % 10)) = 0 ] && sleep 6; done; sudo $BIN sync $W/disk/cache > /dev/null; sleep 50; look "400 MB of text"
H=$(disk); [ $H -gt 300 ] || fail "only $H MB of the text is here"
down; up; sleep 7; [ $(disk) -gt 300 ] || fail "a new start threw the content away"
for i in $(seq 30); do head -c 10M /dev/urandom > $M/noise$i; sleep .5; done; sudo $BIN sync $W/disk/cache > /dev/null; sleep 50; look "and 300 MB that does not shrink"
R=$(real); [ $R -lt $((MB + 60)) ] || fail "$R MB used, more than the $MB allowed and some for lists and logs"
for r in 1 2; do mkdir $M/few$r; python3 -c "
import os
for i in range(400):
    open(f'$M/few$r/{i}', 'wb').write(os.urandom(50000) if i % 8 == 0 else b'small file %d of the test ' % i * 2500)"; sudo $BIN sync $W/disk/cache > /dev/null; sleep 7; done; sync -f $W/disk
S=$(sudo compsize $W/disk/cache/small | awk '$1 == "zstd" {print int($4)}'); echo "  small files: ${S:-0} MB of 47 are compressed"; [ "${S:-0}" -gt 15 ] || fail "small files are not compressed"
for i in $(seq 40); do cmp <(seq $((i * 10000000)) $((i * 10000000 + 1100000))) $M/text$i || fail "text$i"; done
echo PASSED; end 0
