#!/bin/bash
# Deleted content must leave the bucket, also when the service is killed in the middle of that, and it must come to rest.
# Usage: clean.sh [rounds]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}; R=${1:-6}
. "$(dirname "$0")/place.sh"
W=$B/clean; PORT=9163; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { for i in $(seq 300); do tmux has-session -t "=attic-clean" 2>/dev/null || break; sleep .1; done; tmux new-session -d -s attic-clean "sudo ATTIC_SMALL=1 $BIN mount $U $M $W/cache 256 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
down() { sudo umount $M; for i in $(seq 600); do tmux has-session -t "=attic-clean" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
size() { du -sm --apparent-size $W/s3/bucket | cut -f1; }
sudo umount -l $M 2>/dev/null; nos3; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,plain,s3/bucket}
tmux new-session -d -s attic-s3c "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; up
cat > $W/work.py <<'E'
import os, random, sys
r, dirs = random.Random(int(sys.argv[1])), sys.argv[2:]
def both(f): [f(d) for d in dirs]
names = sorted(os.listdir(dirs[1]))
for n in names:
    x = r.random()
    if x < .6: both(lambda d: os.unlink(f"{d}/{n}"))
    elif x < .7 and n[0] == "L":
        at, data = r.randrange(4 << 20), r.randbytes(300000)
        def f(d):
            with open(f"{d}/{n}", "r+b") as o: o.seek(at); o.write(data)
        both(f)
for i in range(2500):
    n = f"{'L' if i % 100 == 0 else 's'}{r.randrange(10**9)}"
    data = r.randbytes(r.randrange(1 << 20, 4 << 20) if n[0] == "L" else r.randrange(1, 60000))
    both(lambda d: open(f"{d}/{n}", "wb").write(data))
E
for r in $(seq $R); do
  python3 $W/work.py $r $M $W/plain || fail "work"
  sudo $BIN sync $W/cache > /dev/null; a=$(size)
  for k in 1 2 3; do sleep $(python3 -c "import random; print(random.random() * 3)"); sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; sleep .3; up; done
  diff -rq $W/plain $M > $W/out || { head -5 $W/out; fail "content differs"; }
  echo "round $r: $(du -sm --apparent-size $W/plain | cut -f1) MB of files, $a MB in the bucket when sent, $(size) MB after three kills"
done
last=; for i in $(seq 60); do sleep 5; now=$(find $W/s3/bucket -type f -printf '%p %s %T@\n' | sort | md5sum); [ "$now" = "$last" ] && break; last=$now; done
[ "$now" = "$last" ] || fail "it does not come to rest"
live=$(du -sm --apparent-size $W/plain | cut -f1); echo "at rest after $((i * 5)) s: $live MB of files, $(size) MB in the bucket, $(ls $W/s3/bucket/log 2>/dev/null | wc -l) logs, $(ls $W/s3/bucket/list | wc -l) parts, $(ls $W/s3/bucket/seg | wc -l) objects"
[ $(size) -le $((live * 115 / 100 + 5)) ] || fail "deleted content stays in the bucket"
sudo $BIN status $W/cache; down; sudo rm -rf $W/cache; up
diff -rq $W/plain $M > $W/out || { head -5 $W/out; fail "content differs from an empty cache"; }
down; grep -iE 'panic|error|cannot|could not' $W/log | sort | uniq -c | head; echo PASSED; end 0
