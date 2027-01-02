#!/bin/bash
# Tags on files (extended attributes) as real programs use them, on a drive that is mounted. Usage: tags.sh <folder on the drive>
D=$1/tags-test; rm -rf $D; mkdir -p $D; cd $D || exit 1
T=$(mktemp -d -p "$HOME" .attic-tags-XXXX); trap 'rm -rf "$T"' EXIT # a plain disk to compare with
fail() { echo "FAILED: $*"; exit 1; }
tags() { (cd "$1" && getfattr -R -h -d -m '^user\.' -e hex . 2>&1 | sort); }
echo one > a; setfattr -n user.colour -v green a; setfattr -n user.empty a; mkdir d; setfattr -n user.on.folder -v yes d
[ "$(getfattr --only-values -n user.colour a)" = green ] || fail "a tag does not read back"
setfattr -n user.colour -v red a; [ "$(getfattr --only-values -n user.colour a)" = red ] || fail "a tag does not change"
setfattr -x user.nothing a 2>/dev/null && fail "took off a tag that is not there"
getfattr -n user.nothing a >/dev/null 2>&1 && fail "a tag that is not there reads"
python3 - <<'P' || fail limits
import errno, os
def no(want, f, *a):
    try: f(*a)
    except OSError as x: assert x.errno == want, x
    else: raise SystemExit(f"should have been refused: {f.__name__} {str(a)[:60]}")
no(errno.EEXIST, os.setxattr, "a", "user.colour", b"x", os.XATTR_CREATE)
no(errno.ENODATA, os.setxattr, "a", "user.new", b"x", os.XATTR_REPLACE)
no(errno.EOPNOTSUPP, os.getxattr, "a", "security.selinux")
open("big", "w").close()
os.setxattr("big", "user.b0", b"0" * 65536); assert os.getxattr("big", "user.b0") == b"0" * 65536
no(errno.ENOSPC, lambda: [os.setxattr("big", f"user.b{i}", b"1" * 65000) for i in range(1, 5)])
assert os.getxattr("big", "user.b0") == b"0" * 65536 and len(os.listxattr("big")) == 2, os.listxattr("big")
os.setxattr("big", "user.b0", b"small"); os.setxattr("big", "user." + "n" * 250, b"long name")
assert len(os.listxattr("big")) == 3
P
echo "== names of one file share its tags, and a new file has none"
ln a b; rm a; [ "$(getfattr --only-values -n user.colour b)" = red ] || fail "gone with the first name"
setfattr -n user.from -v b b; ln b c; [ "$(getfattr --only-values -n user.from c)" = b ] || fail "a further name has no tags"
rm b c; echo new > a; [ -z "$(getfattr -d a)" ] || fail "a new file has old tags"
echo "== programs carry them"
mkdir s; for i in $(seq 200); do echo $i > s/$i; setfattr -n user.xdg.origin.url -v "https://example.com/$i" s/$i; done; setfattr -n user.n -v 1 s; tags s > $T/want
cp -a s s2; tags s2 | diff -q - $T/want >/dev/null || fail "cp -a"
rsync -aX s/ s3/ && tags s3 | diff -q - $T/want >/dev/null || fail "rsync -X"
tar --xattrs -cf s.tar s && mkdir t && tar --xattrs -xf s.tar -C t && tags t/s | diff -q - $T/want >/dev/null || fail tar
cp -a s $T/out && tags $T/out | diff -q - $T/want >/dev/null || fail "a copy to a plain disk"
mv $T/out back && tags back | diff -q - $T/want >/dev/null || fail "moved in from a plain disk"
mv s moved && tags moved | diff -q - $T/want >/dev/null || fail "moved on the drive"
echo "== the owner's rights that a program lends out end when somebody writes to it"
for how in "echo more >> x" "truncate -s 1 x" "fallocate -l 9000 x"; do
  cp /usr/bin/true x; chmod 6755 x; [ $(stat -c %a x) = 6755 ] || fail "chmod"; eval "$how"; for i in $(seq 20); do [ $(stat -c %a x) = 755 ] && break; sleep .1; done
  [ $(stat -c %a x) = 755 ] || fail "$how left $(stat -c %a x)"; done
cd /; rm -rf $D && echo PASSED
