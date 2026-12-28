#!/bin/bash
# Hard links as real programs use them, on a drive that is mounted. Usage: links.sh <folder on the drive>
D=$1/links-test; rm -rf $D; mkdir -p $D/{a,b}; cd $D || exit 1
fail() { echo "FAILED: $*"; exit 1; }
n() { stat -c %h "$1"; }
echo one > a/x; ln a/x b/y; [ $(n a/x) = 2 ] && [ $(n b/y) = 2 ] || fail count
echo two > b/y; [ "$(cat a/x)" = two ] || fail "a write through the other name"
i=$(stat -c %i a/x); rm a/x; [ $(n b/y) = 1 ] && [ "$(cat b/y)" = two ] && [ $(stat -c %i b/y) = $i ] || fail "the first name goes"
ln b/y a/z; mv a/z b/y; [ -e a/z ] || echo "(mv removed the second name of the same file)"
head -c 30000000 /dev/urandom > a/big; ln a/big b/big; cmp a/big b/big || fail big; rm a/big; ln b/big a/big; s=$(sha1sum < b/big); rm b/big; [ "$(sha1sum < a/big)" = "$s" ] || fail "big after the first name went"
exec 8<a/big; rm a/big; [ "$(sha1sum <&8)" = "$s" ] || fail "open file without a name"; exec 8<&-
ln a 2>/dev/null b/dir && fail "a folder got a second name"
ln -s nowhere a/s; ln -P a/s b/s; [ "$(readlink b/s)" = nowhere ] || fail "a link to a symbolic link"
echo "== a folder full of second names, deleted while it is read"
mkdir w; python3 - w <<'P' || fail walk
import os, sys
w = sys.argv[1]
for i in range(3000):
    open(f"{w}/{i:05}", "w").write(str(i))
    for k in ("a", "zz")[: i % 3]: os.link(f"{w}/{i:05}", f"{w}/{k}{i:05}")
want = len(os.listdir(w)); seen = []
for e in os.scandir(w): seen.append(e.name); os.unlink(e.path)
left = os.listdir(w)
print(want, "names,", len(seen), "seen,", len(set(seen)), "different,", len(left), "left")
sys.exit(want != len(seen) or bool(left))
P
echo "== programs"
git init -q r && (cd r && for i in $(seq 300); do echo $i > f$i; done && git add . && git -c user.name=t -c user.email=t@example.com commit -qm x && git clone -q . ../r2 && cd ../r2 && git fsck 2>&1 | grep -v '^Checking' ) ; find r2/.git/objects -links +1 -type f | wc -l | sed 's/$/ objects shared by git clone/'
cp -al r r3 && diff -r r r3 && rm -rf r && (cd r3 && git status --short | head -3 && git fsck 2>&1 | grep -v '^Checking'); cd /; rm -rf $D && echo PASSED
