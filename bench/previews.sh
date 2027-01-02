#!/bin/bash
# Previews of photos and videos: made while the files are here, kept on the drive, and found by a file manager when nothing
# is here. Usage: previews.sh. Uses a local S3 server, ImageMagick and ffmpeg, and the desktop's own preview programs.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/previews; M=$W/mnt; PORT=9125; C=$W/cache
fail() { echo "FAILED: $*"; tail -5 $W/log; stop; exit 1; }
stop() { sudo pkill -9 -f "^[^ ]*attic[^ ]* mount http://127.0.0.1:$PORT/bucket $M"; sleep .3; sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; sleep .2; }
up() { tmux new-session -d -s attic-previews "sudo ATTIC_SMALL=1 XDG_CACHE_HOME=$1 $BIN mount http://127.0.0.1:$PORT/bucket $M $C 1024 2>&1 | tee -a $W/log"; for i in $(seq 200); do mountpoint -q $M && return; sleep .1; done; fail "did not mount"; }
down() { for i in $(seq 60); do sudo umount $M 2>/dev/null && break; sleep .5; done; for i in $(seq 1200); do tmux has-session -t "=attic-previews" 2>/dev/null || return 0; sleep .1; done; fail "did not stop"; }
made() { ls $M/.attic-previews 2>/dev/null | grep -c 'png$'; }
wait_for() { for i in $(seq 120); do [ "$(made)" = $1 ] && return; sleep .5; done; fail "$(made) previews, not $1"; }
# Does what Folio does: reads the folder, then looks for a preview of each picture and checks its date.
look() { python3 - "$1" "$2" "$3" <<'P'
import hashlib, os, struct, sys
from urllib.parse import quote
d, cache, want = sys.argv[1], sys.argv[2], int(sys.argv[3]); open('/proc/self/comm', 'w').write('folio'); good = 0
for x in sorted(os.listdir(d)):
    u = 'file://' + quote(f'{d}/{x}', safe="-._~!$&'()*+,;=:@/")
    for size in 'normal', 'large':
        p = f'{cache}/thumbnails/{size}/{hashlib.md5(u.encode()).hexdigest()}.png'
        if not os.path.exists(p): continue
        v = open(p, 'rb').read(); w, h = struct.unpack('>II', v[16:24])
        assert v[:4] == b'\x89PNG' and max(w, h) == 256, (x, w, h)
        assert b'Thumb::MTime\0%d' % os.stat(f'{d}/{x}').st_mtime in v, x
        good += size == 'large'
if good != want: sys.exit(f'{good} previews found in {d}, not {want}')
P
}
stop; sudo rm -rf $W; mkdir -p $M $W/s3/bucket $W/{one,two}
tmux new-session -d -s attic-previews-s3 "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1
echo "== made for photos and videos, and for nothing else"
up $W/one; mkdir -p $M/photos "$M/o d(d) é" $M/build
for i in $(seq 12); do magick -size 1600x1200 plasma: -seed $i -quality 95 $W/p.jpg; cp $W/p.jpg $M/photos/$i.jpg; done
cp $W/p.jpg "$M/o d(d) é/a#b [1]%.JPG"; ffmpeg -v error -f lavfi -i testsrc2=d=8:s=1280x720:r=30 -b:v 4M -y "$M/o d(d) é/film.mp4"
cp $W/p.jpg $M/x.part; mv $M/x.part $M/x.jpg # as a browser saves a download
echo 'Signature: 8a477f597d28d172789f06886806bc55' > $M/build/CACHEDIR.TAG; cp $W/p.jpg $M/build/x.jpg
magick -size 20x20 xc:red $M/tiny.png; head -c 400000 /dev/urandom > $M/broken.jpg; cp $W/p.jpg $M/notes.txt
wait_for 15; sleep 8; [ $(made) = 15 ] || fail "$(made) previews, not 15"; [ $(ls $M/.attic-previews | wc -l) = 15 ] || fail "something is left over"
[ "$(stat -c %U $M/.attic-previews/*.png | sort -u)" = "$(id -un)" ] || fail "not the owner's"; look $M/photos $W/one 12 || fail look
sudo $BIN sync $C > /dev/null; down
echo "== found when nothing is here, and the photos stay where they are"
sudo rm -rf $C; up $W/two; look $M/photos $W/two 12 && look "$M/o d(d) é" $W/two 2 && look $M $W/two 1 || fail look
echo "== gone with the photo, made again after a change, still right after a move"
rm $M/photos/1.jpg; cp $M/photos/2.jpg $W/q.jpg; sleep 1; cat $W/q.jpg > $M/photos/3.jpg; mv "$M/o d(d) é" $M/moved; sleep 12; wait_for 14; look $M/photos $W/two 11 && look $M/moved $W/two 2 || fail look
echo "== the whole folder of previews may go"
rm -rf $M/.attic-previews; cat $M/x.jpg > /dev/null; wait_for 1; down
K=$(grep -o '[0-9]* KB down' $W/log | tail -1); echo "  $K"; grep -E "panicked|WRONG ORDER" $W/log && fail log
stop; echo PASSED
