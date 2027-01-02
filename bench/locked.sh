#!/bin/bash
# An encrypted drive: nothing readable in the bucket, no start without the right key, and never wrong content when
# somebody changes what is stored. Uses a local S3 server, whose files it can look into and change.
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
unset LOCKED # it brings keys of its own
. "$(dirname "$0")/place.sh"
W=$B/locked; U=http://127.0.0.1:9149/bucket; M=$W/mnt; S=$W/s3/bucket
quit() { sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9149 .*$W/s3"; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; quit 1; }
gone() { for i in $(seq 600); do tmux has-session -t "=attic-locked" 2>/dev/null || return; sleep .1; done; fail "did not stop"; }
# up <cache> <key, or - for none> [drive]
up() { local k=; [ $2 = - ] || k="ATTIC_SECRET_FILE=$W/$2"; : > $W/now
  tmux new-session -d -s attic-locked "sudo $k $BIN mount $U$3 $M $W/$1 512 2>&1 | tee -a $W/log $W/now"
  for i in $(seq 800); do mountpoint -q $M && return; sleep .05; tmux has-session -t "=attic-locked" 2>/dev/null || return 1; done; fail "neither starts nor stops"; }
down() { sudo umount $M || fail busy; gone; }
no() { local why=$1; shift; up "$@" && fail "started, but should not have: $*"; grep -q "$why" $W/now || { cat $W/now; fail "stopped for another reason than '$why'"; }; echo "   refused: $(sed 's/.*error: "//; s/" }$//' $W/now | tail -1)"; }
sudo umount -l $M 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9149 .*$W/s3"; sleep .5; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket}
# The server remembers what it saw in a folder, so it starts anew after every change behind its back.
serve() { pkill -f "^rclone serve s3 --addr 127.0.0.1:9149 .*$W/s3"; while tmux has-session -t "=attic-locked-s3" 2>/dev/null; do sleep .1; done
  tmux new-session -d -s attic-locked-s3 "rclone serve s3 --addr 127.0.0.1:9149 --vfs-cache-mode off $W/s3 >> $W/s3.log 2>&1"; sleep 1.5; }
serve

echo "== the key file"
$BIN new-key $W/key | head -1; $BIN new-key $W/other > /dev/null
[ "$(stat -c %a $W/key)" = 600 ] || fail "others can read the key"
before=$(sha256sum < $W/key); $BIN new-key $W/key 2>/dev/null && fail "wrote over a key"; [ "$before" = "$(sha256sum < $W/key)" ] || fail "changed a key"
python3 -c "
t = open('$W/key').read().split(); k = t[1]
open('$W/typo', 'w').write(' '.join([t[0], k[:5] + ('0' if k[5] != '0' else '1') + k[6:], t[2]]))
open('$W/open', 'w').write(' '.join(t)); open('$W/junk', 'w').write('hello')"; chmod 600 $W/typo $W/junk; chmod 644 $W/open
no "mistake" c0 typo; no "chmod 600" c0 open; no "not the key" c0 junk; no "No such file" c0 missing
[ -z "$(find $S -type f)" ] || fail "a refused start left something in the bucket"

echo "== nothing readable in the bucket"
fill() { python3 -c "
import os, random
r = random.Random(${2:-5}); d = '$M/holiday-plans-marker'; os.mkdir(d)
open(d + '/letter-marker.txt', 'w').write('the secret sentence marker ' * 3)
open(d + '/noise', 'wb').write(r.randbytes(9_000_000))
open(d + '/lines', 'w').write(''.join(f'line {i} of the marker\n' for i in range(400_000)))
for i in range(300): open(f'{d}/small-marker-{i}', 'wb').write(r.randbytes(r.randrange(1, 9000)))
os.symlink('letter-marker.txt', d + '/link')
"; (cd $M && find . -type f | sort | xargs sha256sum) > $W/$1; }
# Counts what can be found: the words themselves, also inside anything that unpacks, and pieces of the noise.
find_it() { python3 -c "
import os, random
from compression import zstd
noise = random.Random(5).randbytes(9_000_000); found = set()
for at, _, names in os.walk('$S$1'):
    for n in names:
        v = open(os.path.join(at, n), 'rb').read()
        if v.startswith(b'ATTIC002'): found.add('objects that are not encrypted')
        if b'marker' in v or b'marker' in n.encode(): found.add('words')
        if any(noise[i:i + 24] in v for i in range(0, len(noise), 500_000)): found.add('noise')
        i = v.find(b'\x28\xb5\x2f\xfd')
        while i >= 0:
            try:
                if b'marker' in zstd.ZstdDecompressor().decompress(v[i:]): found.add('words after unpacking')
            except zstd.ZstdError: pass
            i = v.find(b'\x28\xb5\x2f\xfd', i + 1)
print(', '.join(sorted(found)) or 'nothing')"; }
up plain - /plain || fail start; fill plain.sum; sudo $BIN sync $W/plain > /dev/null; down
up c1 key /safe || fail start; fill sum; sudo $BIN sync $W/c1 | grep -q "encrypted before upload" || fail "the status does not say it"; down
control=$(find_it /plain); echo "   a drive without a key: $control"; [[ $control == *noise*not\ encrypted*words* ]] || fail "this search finds too little to count"
locked=$(find_it /safe); echo "   the encrypted drive: $locked"; [ "$locked" = nothing ] || fail "readable"
cmp $W/sum $W/plain.sum || fail "not the same files"

echo "== starts with the wrong key or none"
no "must name the file" c2 - /safe; no "another drive" c2 other /safe; no "must name the file" c1 - /safe; no "another drive" c1 other /safe
no "not encrypted" c2 key /plain; no "not encrypted" plain key /plain
sudo rm $W/c1/bucket; no "must name the file" c1 - /safe

same() { (cd $M && sha256sum --quiet -c $W/sum) || fail "$1"; }
echo "== an empty cache with the right key"
up c3 key /safe || fail start; python3 -c "
import random
f = open('$M/holiday-plans-marker/noise', 'rb', buffering=0); want = random.Random(5).randbytes(9_000_000)
for i in range(60):
    at = random.randrange(9_000_000); n = random.choice((1, 4096, 200_000)); f.seek(at); got = f.read(n)
    assert want[at:at + len(got)] == got and got, at" || fail "parts of a file"
same "whole files"; down

echo "== somebody changes the bucket"
cp -a $S/safe $W/good
# Reads everything with an empty cache: what cannot be trusted must be an error and never other content.
look() { serve; sudo rm -rf $W/c4; if up c4 key /safe; then python3 -c "
import hashlib
ok = err = 0
for l in open('$W/sum'):
    h, n = l.rstrip('\n').split('  ', 1)
    try: v = open('$M/' + n, 'rb').read()
    except OSError: err += 1; continue
    if hashlib.sha256(v).hexdigest() != h: raise SystemExit('wrong content in ' + n)
    ok += 1
print('   $1:', ok, 'files right,', err, 'refused'); raise SystemExit(0 if err else 'nobody noticed')" || fail "$1"; down
  else echo "   $1: $(sed 's/.*error: "//; s/" }$//' $W/now | tail -1)"; grep -q "does not open\|not encrypted\|another drive" $W/now || fail "$1"; fi
  sudo rm -rf $S/safe; cp -a $W/good $S/safe; }
change() { python3 -c "
import glob, os
seg = sorted(glob.glob('$S/safe/seg/*'), key=os.path.getsize); big = seg[-1]
listing = sorted(glob.glob('$S/safe/log/*') + glob.glob('$S/safe/list/*'))
def swap(f, a, b, n):
    v = bytearray(open(f, 'rb').read()); v[a:a + n], v[b:b + n] = v[b:b + n], v[a:a + n]; open(f, 'wb').write(v)
$1" || fail "could not change the bucket"; }
P=$((131072 + 28))
change "
for f in seg:
    v = bytearray(open(f, 'rb').read()); v[len(v) // 2] ^= 1; open(f, 'wb').write(v)"; look "one bit in every object with content"
change "
swap(big, 0, $P, $P)"; look "two pieces of an object changed places"
change "
a, b = seg[-1], seg[-2]; n = os.path.getsize(a); os.rename(a, a + 'x'); os.rename(b, a); os.rename(a + 'x', b)
os.truncate(a, n) # filled up with zeros, because one that is too short is asked for again and again, like a broken line"; look "two objects changed places"
change "
v = bytearray(open(listing[0], 'rb').read()); v[-1] ^= 1; open(listing[0], 'wb').write(v)"; look "one bit in the listing"
cp $S/plain/index $S/safe/index; look "a listing that is not encrypted"
change "
a, b = listing[0], '$S/safe/own/00000001'; os.rename(a, a + 'x'); os.rename(b, a); os.rename(a + 'x', b)"; look "a log and a claim changed places"
up twin key /twin || fail start; fill twin.sum 6; sudo $BIN sync $W/twin > /dev/null; down
for f in $S/twin/seg/*; do t=$S/safe/seg/${f##*/}; n=$(stat -c %s $t 2>/dev/null || echo 0); cp $f $t; [ $(stat -c %s $t) -ge $n ] || truncate -s $n $t; done # as long as before, see above
look "content of another drive with the same key"
cp $S/twin/log/00000001 $S/safe/log/; look "a log of another drive with the same key"

echo "== an older state, and a claim that is gone"
serve; up c1 key /safe || fail start; echo new > $M/new; sudo $BIN sync $W/c1 > /dev/null; down
rm -rf $S/safe; cp -a $W/good $S/safe; serve
up c1 key /safe || fail start; echo newer > $M/newer; timeout 8 sudo $BIN sync $W/c1 > /dev/null; grep -m1 -o "the bucket is back in an older state.*" $W/now | sed 's/^/   /' | grep . || fail "sent on top of an older state"
[ "$(cat $M/new $M/newer | tr '\n' ' ')" = "new newer " ] || fail "the files of this computer"; down
up c5 key /safe || fail start; echo five > $M/five; sudo $BIN sync $W/c5 > /dev/null; down
rm $(ls $S/safe/own/0* | tail -1); serve; no "is missing" c6 key /safe
rm -rf $S/safe; cp -a $W/good $S/safe
serve; up c4 key /safe || fail "start with everything back in place"; same "everything back in place"; down
echo PASSED; quit 0
