#!/bin/bash
# What people do with a drive, step by step, on Attic and on a plain disk. Usage: uses.sh attic|disk [rounds of the reading part]
# Needs R2=<bucket url>, ATTIC_BENCH=<folder on the SSD> for Attic's cache, DISK=<folder on the plain disk>, and the data
# that DATA points to: photos/, film.mp4, web.git (a site with a package-lock.json), npm/ (its packages), work.zip, app.db.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
WHO=$1; N=${2:-3}; S=${DATA:?}; OUT=${OUT:?}; PRE=${PRE:-uses}; C=${ATTIC_BENCH:?}/cache; export NO_UPDATE_NOTIFIER=1 ASTRO_TELEMETRY_DISABLED=1
if [ $WHO = attic ]; then D=$ATTIC_BENCH/mnt; else D=${DISK:?}; fi; mkdir -p $D
fail() { echo "FAILED: $*"; [ $WHO = attic ] && tail -3 $ATTIC_BENCH/log; exit 1; }
up() { [ $WHO = attic ] || return 0; tmux new-session -d -s attic-uses "sudo ATTIC_KEY_FILE=$HOME/.config/attic/r2.key $BIN mount ${R2:?}/$PRE $D $C 5120 2>&1 | tee -a $ATTIC_BENCH/log"; for i in $(seq 600); do mountpoint -q $D && return; sleep .05; done; fail "did not mount"; }
down() { [ $WHO = attic ] || return 0; for i in $(seq 40); do sudo umount $D 2>/dev/null && break; sleep .5; done; mountpoint -q $D && fail busy; for i in $(seq 1200); do tmux has-session -t "=attic-uses" 2>/dev/null || return 0; sleep .1; done; fail "did not stop"; }
empty() { sync; echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null; }
# The source comes from memory, so that only the target counts.
warm() { find "$@" -type f -print0 | xargs -0 cat > /dev/null; }
SRC=/dev/shm/attic-uses; trap 'rm -rf $SRC' EXIT; stage() { rm -rf $SRC; mkdir -p $SRC; cp $S/$1 $SRC/; }
t() { local n=$1 a b r; shift; a=$(date +%s%N); "$@" > $OUT/out 2> $OUT/err; r=$?; b=$(date +%s%N); [ $r = 0 ] || { echo "  error in '$n': $(tail -2 $OUT/err | cut -c1-200)"; bad=1; }; printf '%s|%s|%s|%.2f\n' $WHO "$phase" "$n" $(awk "BEGIN{print ($b - $a) / 1e9}") | tee -a $OUT/results; }
sent() { [ $WHO = attic ] && t "$1, then until the bucket has it" sudo $BIN sync $C; }
# As the file manager Folio does it: a preview of each photo on the screen, for which it reads the whole photo.
thumbs() { python3 -c "
import os, sys, threading
from concurrent.futures import ThreadPoolExecutor
def name(t, n): open(f'/proc/self/task/{t}/comm', 'w').write(n)
name(os.getpid(), 'folio')
def one(p):
    name(threading.get_native_id(), 'Thread (pooled)')
    with open(p, 'rb') as h:
        while h.read(1 << 18): pass
d = sys.argv[1]
with ThreadPoolExecutor(6) as e: list(e.map(one, [f'{d}/{x}' for x in sorted(os.listdir(d))[:23]]))" $D/photos/2026-05; }
look() { for i in $(seq 100 129); do cat $D/photos/2026-03/IMG_$i.jpg || return 1; done; }
jump() { for s in 30 400 120 250 460 75 333 199; do ffmpeg -v error -ss $s -i $D/film.mp4 -frames:v 1 -f null - || return 1; done; }
query() { python3 -c "
import random, sqlite3, sys
c = sqlite3.connect(f'file:{sys.argv[1]}?mode=ro', uri=True); r = random.Random(3)
for _ in range(200): assert c.execute('select length(b) from t where id = ?', (r.randrange(1, 300000),)).fetchone()" $D/app.db; }
edit() { python3 -c "
import random, sqlite3, sys
c = sqlite3.connect(sys.argv[1]); r = random.Random(4)
for _ in range(100): c.execute('update t set k = k || 1 where id = ?', (r.randrange(1, 300000),)); c.commit()" $D/app.db; }
reading() {
  t "Open a folder of photos (23 previews on the screen)" thumbs
  t "Look at 30 photos, 4 MB each" look
  t "Start a 1.2 GB film" ffmpeg -v error -i $D/film.mp4 -frames:v 1 -f null -
  t "Jump to 8 places in the film" jump
  t "git status in a web project" git -C $D/web status --short
  t "Search its 12,000 files for a word" rg -uuu -l -i "content collection" $D/web --no-messages
  t "Build the site" npm --prefix $D/web run build
  t "200 lookups in a 400 MB database" query
}
if [ -z "$READ_ONLY" ]; then
phase=write; sudo rm -rf $C; [ $WHO = disk ] && rm -rf $D/{photos,copy,work,work-old,web,film.mp4,cut.mp4,app.db}; up
warm $S/photos; t "Import 600 photos" cp -r $S/photos $D/; sent "Import 600 photos"
stage film.mp4; t "Save a 1.2 GB film" cp $SRC/film.mp4 $D/; sent "Save a 1.2 GB film"
stage work.zip; t "Unzip 10,000 small files and 50 photos" unzip -q $SRC/work.zip -d $D/work; sent "Unzip"
warm $S/web.git; t "git clone the web project" git clone -q $S/web.git $D/web
warm $S/npm; t "npm install, packages already downloaded" npm ci --prefix $D/web --cache $S/npm --offline --no-audit --no-fund
t "First build of the site" npm --prefix $D/web run build
stage app.db; t "Copy a 400 MB database" cp $SRC/app.db $D/; rm -rf $SRC; t "100 saved changes in the database" edit; sent "Web project and database"
t "Cut a minute out of the film" ffmpeg -v error -y -ss 60 -t 60 -i $D/film.mp4 -c copy $D/cut.mp4
t "Copy a folder of 50 photos" cp -r $D/photos/2026-02 $D/copy
t "Rename a folder with 10,000 files" mv $D/work $D/work-old
t "Delete a folder with 10,000 files" rm -rf $D/work-old
sent "The rest"; down
fi
for r in $(seq $N); do phase="here $r"; empty; up; reading; down; done
if [ $WHO = attic ]; then for r in $(seq ${COLD:-2}); do phase="first time $r"; sudo rm -rf $C; empty; up; reading; down; done; fi
[ -z "$bad" ] && echo FINISHED || echo "FINISHED, with errors"
