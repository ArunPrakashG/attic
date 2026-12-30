#!/bin/bash
# A real Rust project built on the drive, with a cache too small for it, and then once more on a plain disk at the same
# path. Every file that the compiler made has to be the same. Usage: build.sh <git checkout> [cache MB] [cargo arguments...]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
SRC=$1; MB=${2:-1024}; shift 2; ARGS=("$@"); [ $# = 0 ] && ARGS=(test --workspace --no-run)
W=$B/build; PORT=9151; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; sleep 1; nos3; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log; end 1; }
build() { local a=$(date +%s); git clone -q $SRC $M/src || fail "clone"; cd $M/src; CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$M/target cargo "${ARGS[@]}" --quiet --locked -j 4 > $W/$1.out 2>&1; local c=$?; cd $W; echo "$1: exit $c, $(($(date +%s)-a)) s"; [ $c = 0 ] || { grep -E "^error|SIGSEGV|panicked" $W/$1.out | cut -c1-200 | head; [ $1 = plain ] && fail "it does not build on a plain disk either"; BAD=1; }; }
sums() { (cd $M/target && find . -type f \( -name '*.rlib' -o -name '*.rmeta' -o -name '*.so' -o -name '*.o' -o -name '*.a' -o -perm -100 \) -print0 | sort -z | xargs -0 sha256sum) > $W/$1.sums; echo "$1: $(wc -l < $W/$1.sums) files"; }
sudo umount -l $M 2>/dev/null; nos3; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,plain,s3/bucket}
tmux new-session -d -s attic-s3b "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 2
tmux new-session -d -s attic-build "sudo $BIN mount $U $M $W/cache $MB 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && break; sleep .1; done; mountpoint -q $M || fail "did not mount"
build attic; sums attic; sudo $BIN sync $W/cache; echo "really on the disk: $(sudo du -sm $W/cache/f $W/cache/small | awk '{s+=$1} END {print s}') MB"
sudo umount $M || fail "busy"; for i in $(seq 600); do tmux has-session -t "=attic-build" 2>/dev/null || break; sleep .1; done
sudo mount --bind $W/plain $M; build plain; sums plain; sudo umount $M
if ! cmp -s $W/attic.sums $W/plain.sums; then diff $W/attic.sums $W/plain.sums | grep '^[<>]' | awk '{print $3}' | sort -u > $W/different; echo "$(wc -l < $W/different) files are not the same:"; head -20 $W/different; BAD=1; fi
grep -iE 'panic|could not|cannot' $W/log | sort | uniq -c | sort -rn | head -5
[ -z "$BAD" ] || fail "the build differs"
echo PASSED; end 0
