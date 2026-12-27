#!/bin/bash
# Rarer cases: indexers must not fetch, the journal shrinks again, more unsent data than the cache may hold.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/gaps; PORT=9143; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
s3() { tmux new-session -d -s attic-s3g "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; }
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; sleep 1; sudo umount $W/img 2>/dev/null; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-gaps "sudo $BIN mount $U $M $W/$1 $2 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
down() { sudo umount $M || fail "busy"; for i in $(seq 300); do tmux has-session -t "=attic-gaps" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
killed() { sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; sleep .5; }
sudo umount -l $M 2>/dev/null; nos3; sudo umount $W/img 2>/dev/null; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket,bin}; s3; up cache 512
echo "== indexers"
head -c 3000000 /dev/urandom > $W/a; cp $W/a $M/a; echo small > $M/b
sudo $BIN sync $W/cache > /dev/null; down; sudo rm -rf $W/cache; up cache 512
cp $(command -v cat) $W/bin/tumblerd; cp $(command -v cat) $W/bin/baloo_file_extr
for p in tumblerd baloo_file_extr; do for f in a b; do $W/bin/$p $M/$f > /dev/null 2>&1 && echo "$p could read $f, which was not on this PC"; done; done
echo "kept after the indexers: $(sudo $BIN status $W/cache | tail -1)"
cmp $W/a $M/a || fail "a differs for a normal program afterwards"
$W/bin/tumblerd $M/a | cmp - $W/a && echo "an indexer can read what is here already"
echo "== the journal"
python3 - $M $W <<'E' || fail "journal"
import os, sys, hashlib
m, w = sys.argv[1:]
big = 0
for i in range(900):
    p = f"{m}/j{i % 40}"
    d = os.urandom(200_000)
    fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC); os.write(fd, d); os.fsync(fd); os.close(fd)
    open(f"{w}/j{i % 40}.sum", "w").write(hashlib.sha256(d).hexdigest())
    # The journal can be replaced by the next one between the two looks.
    if i % 20 == 0: big = max(big, sum(int(x.split()[0]) for x in os.popen(f"sudo du -sk {w}/cache/journal* 2>/dev/null").read().splitlines()))
print("largest journal seen:", big >> 10, "MB")
E
sleep 6; echo "journal after a rest: $(sudo du -sch $W/cache/journal* | tail -1)"
sums() { python3 - $M $W <<'E' || fail "saved files after $1"
import sys, hashlib
m, w = sys.argv[1:]
for i in range(40): assert hashlib.sha256(open(f"{m}/j{i}", "rb").read()).hexdigest() == open(f"{w}/j{i}.sum").read(), i
E
}
sums "a rest"; killed; up cache 512; sums "a kill"; sudo $BIN sync $W/cache >/dev/null; down; sudo rm -rf $W/cache; up cache 512; sums "an empty cache"
echo "== 400 MB written without a line, cache of 64 MB"
down; up cache 64; nos3; sleep .3
python3 -c "
import os
for i in range(8): open(f'$W/o{i}', 'wb').write(os.urandom(50 << 20))"
cp $W/o0 $M/ 2>/dev/null; timeout 200 cp $W/o1 $M/ 2>&1 | sed 's/.*: //'; echo "the copy that did not fit ended by itself: $([ ${PIPESTATUS[0]} = 124 ] && echo no || echo yes)"; sudo $BIN status $W/cache
[ "$(sudo $BIN status $W/cache | head -1)" = "no connection to the bucket, trying again" ] || fail "status without a line"
s3; cp $W/o? $M/ || fail "copy with a line"; sudo $BIN sync $W/cache
down; sudo rm -rf $W/cache; up cache 64; for i in $(seq 0 7); do cmp $W/o$i $M/o$i || fail "o$i from the bucket"; done; down
echo "== 3 GB written while the disk has only 1 GB"
truncate -s 1G $W/disk.img; mkfs.ext4 -q $W/disk.img; mkdir -p $W/img; sudo mount -o loop $W/disk.img $W/img; sudo chown $USER $W/img
up img/cache 4096; for n in 1 2 3 4 5 6 7 8; do mkdir $M/n$n; cp $W/o? $M/n$n/ || fail "copy $n: $(df -h $W/img | tail -1)"; done
sleep 12; sudo $BIN status $W/img/cache; df -h --output=size,used,avail $W/img | tail -1
for n in 1 5 8; do for i in 0 7; do cmp $W/o$i $M/n$n/o$i || fail "n$n/o$i"; done; done
down; grep -iE 'panic|could not|cannot' $W/log | sort | uniq -c | sort -rn | head -5
echo PASSED; end 0
