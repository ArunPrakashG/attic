#!/bin/bash
# The line fails at bad moments while files are written. Everything must reach the bucket in the end, seen from an empty cache.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/line; U=http://127.0.0.1:9146/bucket; M=$W/mnt; N=0; bad=0
end() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9147 .*$W/s3"; tmux kill-session -t "=attic-line-py" 2>/dev/null; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-line "sudo $BIN mount $U $M $W/$1 512 2>&1 | tee -a $W/log"; for i in $(seq 800); do mountpoint -q $M && return; sleep .05; tmux has-session -t "=attic-line" 2>/dev/null || break; done; tail -1 $W/log; return 1; }
gone() { for i in $(seq 600); do tmux has-session -t "=attic-line" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
down() { sudo umount $M || fail busy; gone; }
killed() { sudo pkill -9 -f "^$BIN mount $U"; sudo umount -l $M; gone; }
mode() { echo $1 > $W/mode.new; mv $W/mode.new $W/mode; }
# Small files, and some larger ones that take longer to send, all with content of their own.
files() { python3 -c "
import random
for i in range($1, $2):
    r = random.Random(i); open(f'$M/f{i}', 'wb').write(r.randbytes(r.choice((50, 5000, 700_000))))"; }
look() { python3 -c "
import random
bad = 0
for i in range($N):
    r = random.Random(i)
    try: bad += open(f'$M/f{i}', 'rb').read() != r.randbytes(r.choice((50, 5000, 700_000)))
    except OSError: bad += 1
print('   $1:', bad, 'of $N files missing or wrong'); raise SystemExit(bad > 0)" || bad=$((bad + 1)); }
more() { files $N $((N + $1)); N=$((N + $1)); }
# Sends the rest over a good line and compares with what a new computer would see.
check() { mode ok; timeout 200 sudo $BIN sync $W/cache | tail -2 | head -1; look "here"; down; sudo rm -rf $W/new; up new || fail "the new computer"; look "from an empty cache"; down; }
sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9147 .*$W/s3"; sleep .5; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket}; mode ok
tmux new-session -d -s attic-line-s3 "rclone serve s3 --addr 127.0.0.1:9147 --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"
tmux new-session -d -s attic-line-py "python3 $HERE/bench/line.py 9146 9147 $W/mode > $W/py.log 2>&1"
for i in $(seq 60); do sleep .5; curl -s -m 5 -o /dev/null $U && break; done
up cache || fail "first start"
echo "== files written while an upload waits for the line, then a normal stop"
for round in 1 2 3; do more 20; sleep 4; mode dead; more 60; sleep 4; more 60; sleep $((round * 2)); down; up cache || fail start; check; up cache || fail start; done
echo "== content gets through, the list does not, then a normal stop"
for round in 1 2; do sleep 31; mode slowlog; for i in $(seq 8); do more 10; sleep 1; done; sudo $BIN status $W/cache | tail -2 | head -1; down; up cache || fail start; check; up cache || fail start; done
echo "== several failed tries, then a crash"
for round in 1 2; do [ $round = 1 ] && mode dead || mode nolog; more 40; sleep 25; more 40; sleep 25; killed; up cache || fail start; check; up cache || fail start; done
echo "== the reply to an upload is lost, more files follow, the line comes back"
more 30; mode eat; sleep 45; more 30; sleep 20; check; up cache || fail start
echo "== the same with a stop and a start without a line in between"
more 30; mode eat; sleep 45; more 30; sleep 10; down; up cache || fail start; more 30; sleep 10; check; up cache || fail start
echo "== the same with a crash, and a start with a line"
more 30; mode eat; sleep 45; more 30; sleep 20; killed; mode ok; if up cache; then check; else echo "   does not start any more"; bad=$((bad + 1)); fi
cat $W/py.log; grep -aE 'panic|another computer' $W/log | sort | uniq -c | head -5
[ $bad = 0 ] || fail "$bad looks found missing files"
echo PASSED; end 0
