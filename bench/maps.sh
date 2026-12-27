#!/bin/bash
# Programs map a file into their memory, close it and go on using it, as every running program does with its own code.
# The content they see must stay, also when the cache needs the room, and after the drive was restarted or killed.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/maps; PORT=9149; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { touch $W/stop; sudo umount -l $M 2>/dev/null; sleep 1; nos3; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-maps "sudo $BIN mount $U $M $W/cache 64 2>&1 | tee -a $W/log"; for i in $(seq 300); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
gone() { for i in $(seq 600); do tmux has-session -t "=attic-maps" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
down() { sudo umount $M || fail "busy"; gone; }
killed() { sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; gone; }
sudo umount -l $M 2>/dev/null; nos3; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3m "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 2
cat > $W/hold.py <<'E'
# Maps files, closes them, and compares what it sees whenever it is asked to.
import sys, os, mmap, time, hashlib
w, tag, files = sys.argv[1], sys.argv[2], sys.argv[3:]
maps = []
for p in files:
    f = os.open(p, os.O_RDONLY); n = os.fstat(f).st_size
    maps.append((p, hashlib.sha256(os.pread(f, n, 0)).digest(), mmap.mmap(f, n, mmap.MAP_SHARED, mmap.PROT_READ, trackfd=False), mmap.mmap(f, n, mmap.MAP_PRIVATE, mmap.PROT_READ | mmap.PROT_EXEC, trackfd=False)))
    os.close(f)
open(f"{w}/{tag}.ready", "w").close(); k = 0
while not os.path.exists(f"{w}/stop"):
    if os.path.exists(f"{w}/look{k}"):
        bad = 0
        for p, h, *ms in maps:
            for m in ms: bad += hashlib.sha256(m).digest() != h
        open(f"{w}/{tag}.new", "w").write(str(bad)); os.rename(f"{w}/{tag}.new", f"{w}/{tag}.look{k}"); k += 1
    time.sleep(.05)
E
K=0
hold() { python3 $W/hold.py $W $1 "${@:2}" & for i in $(seq 600); do [ -e $W/$1.ready ] && return; sleep .1; done; fail "$1 did not start"; }
look() { touch $W/look$K; for t in $TAGS; do for i in $(seq 600); do [ -e $W/$t.look$K ] && break; sleep .1; done; n=$(cat $W/$t.look$K) || fail "no answer"; [ "$n" = 0 ] || { echo "WRONG: $1: $t sees wrong content in $n maps"; BAD=1; }; done; K=$((K+1)); }
fill() { for i in 1 2 3 4 5 6; do head -c 30000000 /dev/urandom > $W/x; cp $W/x $M/$1$i || fail "fill"; cmp $W/x $M/$1$i || fail "$1$i"; sudo $BIN sync $W/cache > /dev/null; done; sleep 1; }
up; mkdir $M/d
for i in 1 2 3 4; do head -c $((i * 3000000 + 777)) /dev/urandom > $W/p$i; cp $W/p$i $M/d/p$i; done
sudo $BIN sync $W/cache > /dev/null; TAGS="one"; hold one $M/d/p1 $M/d/p2
echo "== the cache needs the room"; fill a; look "cache full"
for i in 1 2 3 4; do cmp $W/p$i $M/d/p$i || fail "p$i from the drive"; done
TAGS="one two"; echo 0 > /dev/null; rm -f $W/two.*; (cd $W; K2=$K; sed -i "s/k = 0/k = $K2/" hold.py); hold two $M/d/p3 $M/d/p4
echo "== killed"; killed; up; fill c; look "after a kill"
echo "== deleted while mapped"; rm $M/d/p3 $M/d/p1; fill e; look "after a delete"
for i in 2 4; do cmp $W/p$i $M/d/p$i || fail "p$i from the drive"; done
sudo $BIN status $W/cache; echo "really on the disk: $(sudo du -sm $W/cache/f $W/cache/small | awk '{s+=$1} END {print s}') MB"
touch $W/stop; wait; down; [ -z "$BAD" ] || fail "maps lost their content"
echo PASSED; end 0
