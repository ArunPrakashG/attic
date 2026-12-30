#!/bin/bash
# Everyday use on macOS: files, folders, links, git, and a new start with an empty cache. Usage: mac.sh <bucket url>
# Unmounts only when nothing is in use, and kills nothing: macOS can get stuck otherwise.
U=${1:?bucket url}; HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
W=${ATTIC_WORK:-$HOME/attic-bench}; M=$W/mnt; C=$W/cache; X=$W/plain; BAD=0
export PATH=/opt/homebrew/bin:$PATH; mkdir -p "$W" "$M" "$X"; rm -rf "$C" "$X"/*; : > "$W/log"
now() { python3 -c 'import time; print(time.time())'; }
T=$(now); ok() { local r=$1 n=$(now); printf '%-7s %6.1f s  %s\n' "$([ "$r" = 0 ] && echo ok || echo WRONG)" "$(python3 -c "print($n-$T)")" "$2"; [ "$r" = 0 ] || BAD=1; T=$(now); }
up() { tmux new-session -d -s attic-mac "'$BIN' mount '$U' '$M' '$C' 300 >> '$W/log' 2>&1"; for i in $(seq 100); do mount | grep -q " on $M " && return; sleep .2; done; echo "did not mount"; tail -5 "$W/log"; exit 1; }
down() { "$BIN" sync "$C" > /dev/null; for i in 1 2 3 4 5 6; do "$BIN" unmount "$C" | grep -q ^unmounted && break; sleep 2; done; for i in $(seq 150); do tmux has-session -t "=attic-mac" 2>/dev/null || return; sleep .2; done; echo "still running after the unmount"; exit 1; }
same() { python3 - "$X" "$M" <<'P'
import os, sys
def look(r):
    o = {}
    for d, ds, fs in os.walk(r):
        ds[:] = [x for x in ds if not x.startswith('.')]
        for f in fs:
            if f.startswith(('._', '.DS')): continue
            p = os.path.join(d, f); s = os.lstat(p)
            o[os.path.relpath(p, r)] = os.readlink(p) if os.path.islink(p) else (s.st_mode & 0o777, open(p, 'rb').read())
        for x in ds: o[os.path.relpath(os.path.join(d, x), r)] = 'folder'
    return o
a, b = look(sys.argv[1]), look(sys.argv[2])
bad = [k for k in set(a) | set(b) if a.get(k) != b.get(k)]
if bad: print('       ', len(bad), 'differ:', sorted(bad)[:5])
sys.exit(bool(bad))
P
}
up; echo "mounted"
python3 - "$X" <<'P'
import os, random, sys
r = sys.argv[1]; random.seed(5)
for i in range(1500):
    d = f'{r}/small/{i % 20}'; os.makedirs(d, exist_ok=True); open(f'{d}/f{i}', 'wb').write(random.randbytes(random.randrange(1, 40000)))
for i in range(3): open(f'{r}/big{i}', 'wb').write(random.randbytes(30_000_000 + i))
os.makedirs(f'{r}/names'); [open(f'{r}/names/{n}', 'w').write(n) for n in ('café', 'മലയാളം', 'a b c', "it's", '日本')]
os.symlink('../big0', f'{r}/names/link'); os.chmod(f'{r}/big1', 0o755)
P
T=$(now); cp -R "$X"/* "$M"/; ok $? "copy 1500 small files and 3 of 30 MB"
same; ok $? "all the same"
[ "$(ls "$M/small/3" | wc -l)" -eq 75 ]; ok $? "a listing has every file"
ln "$M/big0" "$M/hard" && [ "$(stat -f %i "$M/big0")" = "$(stat -f %i "$M/hard")" ] && [ "$(stat -f %l "$M/hard")" = 2 ]; ok $? "a hard link"
printf more >> "$M/hard"; cp "$X/big0" "$X/hard"; printf more >> "$X/hard"; cmp "$X/hard" "$M/big0"; ok $? "both names show what was written"
rm "$M/big0" && cmp "$X/hard" "$M/hard"; ok $? "the other name stays"; rm "$X/big0"
[ "$(ls "$M" | sort | tr '\n' ' ')" = "big1 big2 hard names small " ]; ok $? "the listing after that"
mkdir "$M/many" && python3 -c "
import os
for i in range(3000): open('$M/many/%d' % i, 'w').close()
for n in os.scandir('$M/many'): os.unlink(n.path)" && rmdir "$M/many"; ok $? "deleting 3000 files while reading the folder"
mv "$M/small" "$M/moved" && mv "$X/small" "$X/moved"; ok $? "rename a folder"
python3 -c "
import os
for r in ('$X', '$M'):
    f = open(r + '/big2', 'r+b'); f.seek(12_345_678); f.write(b'x' * 5_000_000); f.truncate(20_000_000); f.flush(); os.fsync(f.fileno()); f.close()"; ok $? "write into a file and cut it"
python3 -c "
import mmap
f = open('$M/big1', 'r+b'); m = mmap.mmap(f.fileno(), 0); m[1000:1005] = b'hello'; m.flush(); m.close(); f.close()
f = open('$X/big1', 'r+b'); f.seek(1000); f.write(b'hello'); f.close()"; ok $? "write through mapped memory"
( cd "$M" && git init -q repo && cd repo && cp -R ../moved/1 ../moved/2 . && git add -A && git -c user.name=t -c user.email=t@t commit -qm one && git gc -q && git fsck 2>&1 | grep -v "^notice" ; git status --porcelain | wc -l | grep -qw 0 ); ok $? "git: add, commit, gc, fsck, status"
rm -rf "$M/repo"; ok $? "delete the repository"
same; ok $? "all the same"
"$BIN" status "$C" | sed 's/^/        /'
T=$(now); down; ok 0 "send the rest and stop"; up; ok 0 "start"; same; ok $? "all the same after a new start"
down; rm -rf "$C"; up; T=$(now); same; ok $? "all the same with an empty cache"
T=$(now); down; ok 0 "stop"; grep -i "panic\|error" "$W/log" | head -5; tail -1 "$W/log" | cut -c1-200
[ $BAD = 0 ] && echo PASSED || echo FAILED
