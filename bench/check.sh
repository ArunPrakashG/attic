#!/bin/bash
# Checks that nothing gets lost: random work compared with a plain folder, a killed service, a full restart
# with an empty cache. Usage: check.sh [rounds] [steps]. Uses a local S3 server, or a real bucket with R2=...
# VIA=<address> goes through line.py in front of the local server, for example with uploads that are late.
HERE=$(cd "$(dirname "$0")/.." && pwd)
BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=${ATTIC_CHECK:-$B/check}
ROUNDS=${1:-4}; STEPS=${2:-1200}; MB=${CACHE_MB:-64}
sudo umount $W/mnt 2>/dev/null; sudo rm -rf $W; mkdir -p $W/{mnt,plain,s3/bucket}
if [ -n "$R2" ]; then URL=$R2/check-$(date +%s); K="ATTIC_KEY_FILE=$HOME/.config/attic/r2.key"
else URL=${VIA:-http://127.0.0.1:9123/bucket}; pkill -f "^rclone serve s3 --addr 127.0.0.1:9123 .*$W/s3"; sleep .3
  tmux new-session -d -s attic-s3 "rclone serve s3 --addr 127.0.0.1:9123 --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"
  K=; sleep 1; fi
# MARK=1 marks the drive as something that can be made again, so that its content is sent late.
# SMALL=1 makes the limits tiny, so that list commits, new listings and the removal of deleted content happen all the time.
[ -n "$SMALL" ] && K="$K ATTIC_SMALL=1"
up() { tmux new-session -d -s attic-check "sudo $K $BIN mount $URL $W/mnt $W/$1 $MB 2>&1 | tee -a $W/log"; for i in $(seq 600); do mountpoint -q $W/mnt && return; sleep .1; done; echo "FAILED: did not mount"; tail -5 $W/log; end 1; }
down() { sudo umount $W/mnt; for i in $(seq 300); do tmux has-session -t "=attic-check" 2>/dev/null || return; sleep .1; done; echo "FAILED: did not stop"; exit 1; }
end() { sudo umount -l $W/mnt 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:9123 .*$W/s3"; exit $1; }
t() { python3 $HERE/bench/torture.py $W/mnt $W/plain "$@" || { echo "FAILED: $*"; tail -5 $W/log; end 1; }; }
up cache
[ -n "$MARK" ] && for D in $W/mnt $W/plain; do echo "Signature: 8a477f597d28d172789f06886806bc55" > $D/CACHEDIR.TAG; done
for r in $(seq $ROUNDS); do
  t $r $STEPS
  case $((r % 4)) in
    1) echo "- clean restart"; down; up cache ;;
    2) echo "- killed"; sleep 1; # what was closed just before is in the journal by then, also on a busy hard disk
       sudo pkill -9 -f "^$BIN mount $URL"; sudo umount -l $W/mnt; for i in $(seq 300); do tmux has-session -t "=attic-check" 2>/dev/null || break; sleep .1; done; up cache ;;
    3) echo "- stopped by a signal while a file is open, as at shutdown"; exec 9>>$W/mnt/held; echo "round $r" >&9; echo "round $r" >>$W/plain/held
       sudo pkill -TERM -f "^$BIN mount $URL"; for i in $(seq 300); do tmux has-session -t "=attic-check" 2>/dev/null || break; sleep .1; done
       tmux has-session -t "=attic-check" 2>/dev/null && { echo "FAILED: did not stop on the signal"; end 1; }; exec 9>&-; sudo umount -l $W/mnt; up cache ;;
    0) echo "- all sent, then another PC with an empty cache"; sudo $BIN sync $W/cache; down; sudo rm -rf $W/cache; up cache ;;
  esac
  t 0 0 compare
done
sudo $BIN sync $W/cache; down; sudo rm -rf $W/cache; up cache; t 0 0 compare
down; grep -iE 'panic|error|cannot|could not' $W/log | sort | uniq -c | head; tail -1 $W/log
echo PASSED; end 0
