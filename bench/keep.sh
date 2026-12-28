#!/bin/bash
# Does a big job push out of the cache what is used every day? Prints what had to be downloaded again. Uses a local
# S3 server, and takes 3 minutes. The daily files get two visits 4 seconds apart; from the job on, the real time between visits counts.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/keep; PORT=9153; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt; BUILD=${1:-900}; APART=3
end() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-keep "sudo ATTIC_APART=$APART $BIN mount $U $M $W/cache 512 2>&1 | tee -a $W/log"; for i in $(seq 200); do mountpoint -q $M && return; sleep .05; done; fail "did not mount"; }
down() { sudo umount $M; for i in $(seq 300); do tmux has-session -t "=attic-keep" 2>/dev/null || break; sleep .1; done
  echo "$1: $(grep -a '^stopped' $W/log | tail -1 | sed -E 's/.* ([0-9]+) KB down.*kept on this PC: ([0-9]+) .*/\1 KB downloaded, \2 MB kept/')"; }
daily() { python3 - $M/daily <<'P'
import hashlib, os, sys
h = hashlib.sha1()
for d, dirs, files in os.walk(sys.argv[1]):
    dirs.sort()
    for f in sorted(files): h.update(open(os.path.join(d, f), "rb").read())
print(h.hexdigest())
P
}
sudo umount -l $M 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3k "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 2; up
python3 - $M/daily <<'P'
import os, sys
d = sys.argv[1]; os.mkdir(d)
for i in range(10): open(f"{d}/big{i}", "wb").write(os.urandom(15 << 20))
for i in range(60):
    os.mkdir(f"{d}/{i}")
    for k in range(50): open(f"{d}/{i}/{k}", "wb").write(os.urandom(20 << 10))
P
sudo $BIN sync $W/cache > /dev/null; down "made 208 MB of daily files"; up; sleep 4
was=$(daily); down "daily files, another time"; APART=1800; up
daily > /dev/null
python3 - $M/build $BUILD <<'P'
import os, random, sys
d, mb = sys.argv[1], int(sys.argv[2]); os.mkdir(d); rnd = random.Random(1); made = []
while mb > 0:  # writes parts, and joins some of the earlier ones into programs, as a build does
    n = rnd.choice([1, 1, 2, 5, 20]); p = f"{d}/{len(made)}"; mb -= n
    if made:
        for q in rnd.sample(made[-60:], min(6, len(made))): open(q, "rb").read()
    open(p, "wb").write(os.urandom(n << 20)); made.append(p)
P
sudo $BIN sync $W/cache > /dev/null; down "a job that writes $BUILD MB"; up
rm -rf $M/build; sudo $BIN sync $W/cache > /dev/null; down "its files deleted"; up
sleep 100; down "a quiet moment"; up
now=$(daily); down "daily files again"; [ "$was" = "$now" ] || fail "content"
grep -aE "cannot|panic" $W/log; echo PASSED; end 0
