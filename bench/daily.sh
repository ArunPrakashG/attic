#!/bin/bash
# Ordinary programs on the drive, then the line drops while files are written, then a power cut is imitated.
HERE=$(cd "$(dirname "$0")/.." && pwd)
BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=${ATTIC_CHECK:-$B/daily}; MB=${CACHE_MB:-2048}; PORT=9133
U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
s3() { tmux new-session -d -s attic-s3d "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1; }
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; sleep 1; sudo umount $W/img $W/img2 2>/dev/null; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
up() { tmux new-session -d -s attic-daily "sudo $2 $BIN mount $U $M $W/$1 $MB 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
down() { sudo umount $M || fail "busy"; for i in $(seq 300); do tmux has-session -t "=attic-daily" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
took() { local a=$(date +%s.%N); "${@:2}" > $W/out 2>&1 || { tail -5 $W/out; fail "$1"; }; printf '%-46s %7.2f s\n' "$1" $(python3 -c "print($(date +%s.%N) - $a)"); }
sudo umount -l $M 2>/dev/null; nos3; sudo umount $W/img $W/img2 2>/dev/null; mountpoint -q $W/img && exit 1; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket,disk}; s3; up cache
git clone -q --bare ${REPO:-$HOME/projects/current/sfx-synth} $W/repo.git # a copy, because someone may commit to it between the two runs
for D in $W/disk $M; do
  echo "== $D"
  took "git clone of a real project" git clone -q --no-hardlinks $W/repo.git $D/repo
  took "git status, log, fsck" bash -c "cd $D/repo && git status --short && git log --oneline | wc -l && git fsck --no-progress"
  took "git switch to an old commit and back" bash -c "cd $D/repo && git checkout -q HEAD~5 && git checkout -q - && git diff --quiet"
  took "sqlite, 300 commits and a check" python3 -c "
import sqlite3
c = sqlite3.connect('$D/t.db'); c.execute('create table t(a integer primary key, b blob)')
for i in range(300):
    c.execute('insert into t(b) values(randomblob(5000))'); c.commit()
assert c.execute('pragma integrity_check').fetchone()[0] == 'ok'"
  took "sqlite with a write-ahead log" python3 -c "
import sqlite3
c = sqlite3.connect('$D/w.db'); assert c.execute('pragma journal_mode=wal').fetchone()[0] == 'wal'; c.execute('create table t(b blob)')
for i in range(300):
    c.execute('insert into t(b) values(randomblob(5000))'); c.commit()
assert c.execute('pragma integrity_check').fetchone()[0] == 'ok'"
  took "5,000 small files written" python3 -c "
import os
for i in range(5000):
    if i % 100 == 0: os.mkdir(f'$D/s{i//100}')
    open(f'$D/s{i//100}/{i}', 'wb').write(os.urandom(3000))"
  took "1 GB file written" dd if=/dev/zero of=$D/big bs=1M count=1024 conv=fsync
  took "tar of it all" bash -c "tar cf - -C $D repo s0 s1 | wc -c"
  took "cargo build of a small program" bash -c "mkdir -p $D/rs && cd $D/rs && cargo init -q --name x . && CARGO_TARGET_DIR=$D/rs/target cargo build -q && $D/rs/target/debug/x"
  took "delete the small files" bash -c "rm -rf $D/s?*"
done
echo "== all sent, then compared from an empty cache"
sudo $BIN sync $W/cache; down; sudo rm -rf $W/cache; up cache
git -C $M/repo fsck --no-progress && git -C $M/repo diff --quiet || fail "the repo is damaged"
diff -r --no-dereference -x .git $W/disk/repo $M/repo > $W/out || { head -3 $W/out; fail "repo differs"; }
cmp $W/disk/big $M/big || fail "big differs"
echo "== the line drops while files are written"
nos3; sleep .3
python3 -c "
import os
for i in range(300): open(f'$M/off{i}', 'wb').write(bytes([i % 256]) * (i * 5000))"
sleep 6; sudo $BIN status $W/cache
for i in 7 150 299; do [ $(stat -c %s $M/off$i) = $((i*5000)) ] || fail "off$i"; done
down; up cache; echo "started without a line"; sudo $BIN status $W/cache | head -1
s3; sudo $BIN sync $W/cache; down; sudo rm -rf $W/cache; up cache
python3 -c "
for i in range(300): assert open(f'$M/off{i}', 'rb').read() == bytes([i % 256]) * (i * 5000), i" || fail "content after the line came back"
echo "== a power cut: files saved with fsync must survive, from what the disk held at that moment"
# The cache sits on its own disk image, and a clone of the image holds only what had really been written.
down; mkdir -p $W/{img,img2}; truncate -s 4G $W/disk.img; mkfs.ext4 -q $W/disk.img; sudo mount -o loop $W/disk.img $W/img; sudo chown $USER $W/img
up img/cache
python3 - $M $W <<'PY' || fail "writer"
import os, subprocess, sys
m, w = sys.argv[1:]
for i in range(400):
    with open(f"{m}/safe{i}", "wb") as h:
        h.write(bytes([i % 251]) * (i * 4001 % 1_500_000 + 1)); h.flush(); os.fsync(h.fileno())
    open(f"{m}/unsafe{i}", "wb").write(b"x" * 200_000)
PY
cp --reflink=always $W/disk.img $W/cut.img || fail "clone"
sudo umount -l $M; sudo pkill -9 -f "^$BIN mount $U"; sleep .5; sudo umount $W/img
sudo mount -o loop $W/cut.img $W/img2; up img2/cache ATTIC_BOOT=abc
python3 -c "
bad = 0
for i in range(400): assert open(f'$M/safe{i}', 'rb').read() == bytes([i % 251]) * (i * 4001 % 1_500_000 + 1), i
for i in range(400):
    try: bad += open(f'$M/unsafe{i}', 'rb').read() != b'x' * 200_000
    except FileNotFoundError: bad += 1
print('all 400 saved files are intact,', bad, 'of 400 unsaved ones lost')" || fail "a saved file was lost"
down
grep -aiE 'panic|has no blocks|cannot' $W/log | sort | uniq -c | head -5
echo PASSED; end 0
