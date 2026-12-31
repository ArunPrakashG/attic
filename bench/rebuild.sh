#!/bin/bash
# A day of work on a Rust project, on the drive and on a plain disk: a first build, one with nothing to do, then small
# edits with a pause after each. Shows how long each took and how much was sent. The line is a fake one (net.sh).
# Usage: rebuild.sh <git checkout> <source file to edit> [edits] [pause in seconds] [cargo arguments...]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
SRC=$1; FILE=$2; N=${3:-6}; REST=${4:-30}; shift 4; ARGS=("$@"); [ $# = 0 ] && ARGS=(build)
W=$B/rebuild; M=$W/mnt; U=http://10.231.77.2:9000/bucket/rebuild
sent() { echo $(($(cat /sys/class/net/attic0/statistics/tx_bytes) >> 20)); }
end() { sudo umount -l $M 2>/dev/null; sleep 1; sh "$HERE/bench/net.sh" down; exit $1; }
fail() { echo "FAILED: $*"; tail -5 $W/log $W/out; end 1; }
# Behind each time: the seconds of work that other programs, Attic among them, gave the processor meanwhile.
timed() { python3 - "$@" <<'P'
import resource, subprocess, sys, time
busy = lambda: sum(int(x) for i, x in enumerate(open("/proc/stat").readline().split()[1:9]) if i not in (3, 4)) / 100
name, out, *cmd = sys.argv[1:]
c, t = busy(), time.time()
r = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=open(out, "wb"), stderr=subprocess.STDOUT).returncode
t, u = time.time() - t, resource.getrusage(resource.RUSAGE_CHILDREN)
print(f"{name:<22} {t:7.1f} s, others {max(0, busy() - c - u.ru_utime - u.ru_stime):5.0f} s", end="", flush=True)
sys.exit(r != 0)
P
}
job() { local s=$(sent); cd $D/src; CARGO_TARGET_DIR=$D/target timed "$1" $W/out cargo "${ARGS[@]}" --quiet --locked -j 4 || { cd /; fail "$1"; }; cd /; sleep $2; [ $D = $M ] && printf ' %6d MB sent' $(($(sent) - s)); echo; }
sudo umount -l $M 2>/dev/null; sh "$HERE/bench/net.sh" down 2>/dev/null; sudo rm -rf --one-file-system $W $B/origin/bucket/rebuild; mkdir -p $W/{mnt,disk} $B/origin/bucket/rebuild
sh "$HERE/bench/net.sh" up 40 || exit 1
tmux new-session -d -s attic-rebuild "sudo $BIN mount $U $M $W/cache ${CACHE_MB:-5120} 2>&1 | tee $W/log"; for i in $(seq 100); do mountpoint -q $M && break; sleep .1; done; mountpoint -q $M || fail "did not mount"
for D in ${PLACES:-$M $W/disk}; do
  echo "== $D"; git clone -q $SRC $D/src || fail clone
  job "first build" $REST; job "nothing to do" 5
  for i in $(seq $N); do printf '\npub fn edit_%d_of_the_build_test() -> u32 { %d }\n' $i $i >> $D/src/$FILE; job "edit $i" $REST; done
  if [ $D = $M ]; then s=$(sent); a=$(date +%s); sudo $BIN sync $W/cache; echo "the rest: $(($(date +%s) - a)) s, $(($(sent) - s)) MB sent; $(sent) MB in all, for $(du -sm --apparent-size $M | cut -f1) MB of files, $(du -sm $B/origin/bucket/rebuild | cut -f1) MB in the bucket"; fi
done
end 0
