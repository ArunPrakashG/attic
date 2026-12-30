#!/bin/bash
# Runs one contestant through the same jobs. Usage: race.sh attic|rclone|juicefs|zerofs|geesefs|disk [jobs...]
# juicefs and zerofs have their own data formats: run the "load" job once first.
# Every cold job starts with a new mount and an empty cache.
. "$(dirname "$0")/place.sh"
D=$B
HERE=$(cd "$(dirname "$0")/.." && pwd)
URL=http://10.231.77.2:9000; KEY=; RPATH=plain
# R2=https://<account>.r2.cloudflarestorage.com/<bucket> runs against a real bucket, with the key in ~/.config/attic/r2.key
if [ -n "$R2" ]; then URL=$R2; KEY=$HOME/.config/attic/r2.key; RPATH=${R2##*/}/plain; fi
W=$1; shift; ATTIC_BIN=${ATTIC_BIN:-$HERE/target/release/attic}
RIV=${ATTIC_RIVALS:-$HOME/files/projects/attic/scratch/rivals}
JFS=$RIV/jfs/juicefs; ZFS=$RIV/zfs/zerofs-linux-amd64-pgo; GEE=$RIV/geesefs-linux-amd64
awsenv="AWS_ACCESS_KEY_ID=\$(sed -n 1p $KEY) AWS_SECRET_ACCESS_KEY=\$(sed -n 2p $KEY) AWS_REGION=auto"
JOBS=${*:-list first serial1k parallel random random2 random32 bighead bigfull bigseek warm}
M=$D/mnt-$W; C=$D/cache-$W
[ $W = disk ] && M=$D/origin/plain
mkdir -p $M
now() { date +%s.%N; }
stop() { [ $W = disk ] && return; for i in 1 2 3 4 5; do mountpoint -q $M || break; sudo umount $M 2>/dev/null; sleep .5; done; for i in $(seq 50); do tmux has-session -t "=race-$W" 2>/dev/null || break; sleep .1; done; tmux kill-session -t "=race-$W" 2>/dev/null; tmux kill-session -t "=race-$W-m" 2>/dev/null; true; }
rcenv() { # settings for rclone; the key is read inside the new shell, so it never shows in a process list
  if [ -n "$KEY" ]; then echo "RCLONE_CONFIG_T_TYPE=s3 RCLONE_CONFIG_T_PROVIDER=Cloudflare RCLONE_CONFIG_T_ENDPOINT=${URL%/*} RCLONE_CONFIG_T_ACCESS_KEY_ID=\$(sed -n 1p $KEY) RCLONE_CONFIG_T_SECRET_ACCESS_KEY=\$(sed -n 2p $KEY)"
  else echo "RCLONE_CONFIG_T_TYPE=s3 RCLONE_CONFIG_T_PROVIDER=Rclone RCLONE_CONFIG_T_ENDPOINT=$URL RCLONE_CONFIG_T_ACCESS_KEY_ID=x RCLONE_CONFIG_T_SECRET_ACCESS_KEY=x"; fi
}
start() { # start [keep]
  [ $W = disk ] && return
  stop
  mountpoint -q $M && { echo "old mount is still there, stopping"; exit 1; }
  if [ "$1" = learn ]; then # a second session: what was learned stays, all cached content goes
    if [ $W = attic ]; then sudo find $C -mindepth 1 -maxdepth 1 ! -name reads -exec rm -rf {} +; else sudo rm -rf $C; fi; elif [ "$1" != keep ]; then sudo rm -rf $C; fi
  if [ $W = juicefs ]; then
    tmux new-session -d -s race-$W "export $awsenv; $JFS mount --no-usage-report ${LOAD:+--writeback} --cache-dir $C --cache-size 4096 --attr-cache 3600 --entry-cache 3600 --dir-entry-cache 3600 --readdir-cache --open-cache 3600 --max-uploads 50 sqlite3://$D/juicefs.db $M 2>&1 | tee -a $D/$W.log"
  elif [ $W = zerofs ]; then
    mkdir -p $C
    cat > $D/zerofs.toml <<E
[cache]
dir = "$C"
disk_size_gb = 4.0
memory_size_gb = 0.5
[storage]
url = "s3://${URL##*/}/zerofs"
encryption_password = "bench-only"
[servers.ninep]
unix_socket = "$D/zerofs.sock"
[servers.rpc]
unix_socket = "$D/zerofs-rpc.sock"
[aws]
access_key_id = "\${AWS_ACCESS_KEY_ID}"
secret_access_key = "\${AWS_SECRET_ACCESS_KEY}"
endpoint = "${URL%/*}"
default_region = "auto"
[telemetry]
enabled = false
E
    rm -f $D/zerofs.sock $D/zerofs-rpc.sock
    tmux new-session -d -s race-$W "export $awsenv; $ZFS run -c $D/zerofs.toml 2>&1 | tee -a $D/$W.log"
    for i in $(seq 300); do [ -S $D/zerofs.sock ] && break; sleep .1; done
    tmux new-session -d -s race-$W-m "$ZFS mount unix:$D/zerofs.sock $M 2>&1 | tee -a $D/$W.log"
  elif [ $W = geesefs ]; then
    tmux new-session -d -s race-$W "export $awsenv; $GEE -f --cache $C --memory-limit 1000 --entry-limit 200000 --stat-cache-ttl 1h --endpoint ${URL%/*} --region auto --list-type 2 ${URL##*/}:plain $M 2>&1 | tee -a $D/$W.log"
  elif [ $W = attic ]; then
    tmux new-session -d -s race-$W "sudo ${KEY:+ATTIC_KEY_FILE=$KEY} ${ATTIC_TRACE:+ATTIC_TRACE=1} $PIN $ATTIC_BIN mount $URL/${ATTIC_PREFIX:-attic5} $M $C 4096 2>&1 | tee -a $D/$W.log"
  else
    tmux new-session -d -s race-$W "$(rcenv) rclone mount T:$RPATH $M --read-only --vfs-cache-mode full --vfs-cache-max-size 4G --cache-dir $C --dir-cache-time 1h --attr-timeout 1h --use-server-modtime --vfs-fast-fingerprint --vfs-read-chunk-size 4M --vfs-read-chunk-streams 8 --transfers 32 2>&1 | tee -a $D/$W.log"
  fi
  for i in $(seq 300); do mountpoint -q $M && break; sleep .1; done
}
t() { local n=$1 a b; shift; a=$(now); "$@" >/dev/null 2>$D/err; b=$(now); [ -s $D/err ] && echo "  error: $(head -1 $D/err)"; printf '%s %-34s %8.2f s\n' $W "$n" $(awk "BEGIN{print $b - $a}") | tee -a $D/results.txt; }
rss() { local p k=0; for p in $(pgrep -u root,$USER -f "^(rclone|$JFS|$ZFS|$GEE|$ATTIC_BIN) "); do k=$((k + $(awk '/^RssAnon/{print $2}' /proc/$p/status))); done; echo "$W service memory: $((k / 1024)) MB"; }
cd $D/origin/plain
find src -type f | sort > $D/all.txt
sed -n 4001,5000p $D/all.txt > $D/1k.txt
shuf -n 300 --random-source=<(yes) $D/all.txt > $D/rnd.txt
CAP="timeout ${CAP_S:-300}" # no job may take longer than this
serial() { $CAP bash -c 'cd "$1" && while read -r f; do cat "$f"; done < "$2"' - $M $1; }
seek() { for k in 401 13 333 77 250 498 160 45 290 120; do dd if=$M/big.bin bs=64k count=1 skip=$((k * 16 + 5)) status=none; done; }
pall() { $CAP sh -c "cd $M && tr '\n' '\0' < $D/all.txt | xargs -0 -P32 -n16 cat"; }
for j in $JOBS; do case $j in
  load) # copies the test data in, then waits until all of it is in the bucket
    [ $W = juicefs ] && [ ! -e $D/juicefs.db ] && ( eval "export $awsenv"; $JFS format --storage s3 --bucket $URL --compress zstd --trash-days 0 sqlite3://$D/juicefs.db juicefs 2>&1 | grep -iE 'error|fatal|formatted' )
    LOAD=1 start; t "copy everything in" cp -r $D/origin/plain/. $M/
    a=$(now); if [ $W = juicefs ]; then while [ "$(awk '/^juicefs_staging_blocks /{print $2}' $M/.stats)" != 0 ]; do sleep 1; done; elif [ $W = zerofs ]; then ( eval "export $awsenv"; $ZFS flush -c $D/zerofs.toml ); elif [ $W = attic ]; then sudo $ATTIC_BIN sync $C; else sync -f $M; fi
    echo "$W then until all is in the bucket: $(awk "BEGIN{print $(now) - $a}") s"; rss; echo "$W holds $(find $M -type f | wc -l) files" ;;
  save) # copies the test data into a new folder of a drive that is in use, waits until the bucket has it, then removes it
    LOAD=1 start; S=save-$(date +%s); want=$(find $D/origin/plain/ -type f -printf '%s\n' | awk '{s+=$1} END{print s}')
    find $D/origin/plain/ -type f -print0 | xargs -0 cat >/dev/null; mkdir $M/$S; b0=$(now); t "save 10,000 files and 512 MB" cp -r $D/origin/plain/. $M/$S/
    case $W in
      juicefs) while [ "$(awk '/^juicefs_staging_blocks /{print $2}' $M/.stats)" != 0 ]; do sleep .5; done ;;
      zerofs) ( eval "export $awsenv"; $ZFS flush -c $D/zerofs.toml ) ;;
      attic) sudo $ATTIC_BIN sync $C ;;
      geesefs) ( eval "export $(rcenv)"; for i in $(seq 300); do [ "$(rclone size --json T:$RPATH/$S | sed 's/.*"bytes":\([0-9]*\).*/\1/')" -ge $want ] && break; sleep 1; done ) ;;
    esac
    printf '%s %-34s %8.2f s\n' $W "save, until the bucket has it" $(awk "BEGIN{print $(now) - $b0}") | tee -a $D/results.txt; rss
    [ "$(find $M/$S -type f | wc -l)" = "$(find $D/origin/plain/ -type f | wc -l)" ] || echo "  error: files are missing"
    rm -rf "${M:?}/${S:?}"; [ $W = attic ] && sudo $ATTIC_BIN sync $C ;;
  theirs-*) # one of the tests in theirs.sh, in a new folder of a drive that is in use. WB=1: JuiceFS sends in the background, as Attic does
    LOAD=$WB start; S=exam-$(date +%s); mkdir $M/$S || exit 1; bash $HERE/bench/theirs.sh ${j#theirs-} $M/$S; rss
    timeout 120 rm -rf "${M:?}/${S:?}"; [ $W = attic ] && sudo $ATTIC_BIN sync $C ;;
  list) start; t "list every folder" $CAP ls -lR $M ;;
  first) start; t "open one small file" cat "$M/$(sed -n 7000p $D/all.txt)" ;;
  serial1k) start; t "1,000 small files, one by one" serial $D/1k.txt ;;
  serial) start; t "10,000 small files, one by one" serial $D/all.txt ;;
  parallel) start; t "10,000 small files, 32 at once" $CAP sh -c "cd $M && tr '\n' '\0' < $D/all.txt | xargs -0 -P32 -n16 cat"; rss ;;
  random) start; t "300 scattered files" serial $D/rnd.txt ;;
  random2) start; serial $D/rnd.txt >/dev/null; start learn; t "300 scattered files, second session" serial $D/rnd.txt ;;
  random32) start; t "300 scattered files, 32 at once" $CAP sh -c "cd $M && tr '\n' '\0' < $D/rnd.txt | xargs -0 -P32 -n10 cat" ;;
  bighead) start; t "first 1 MB of a 512 MB file" head -c 1M $M/big.bin ;;
  bigfull) start; t "whole 512 MB file" cat $M/big.bin ; rss ;;
  bigseek) start; t "10 jumps inside the big file" seek ;;
  kept) # everything is in the cache on this PC; memory is emptied before each job, so it all comes from the cache's disk
    [ $W = disk ] || { start; cat $M/big.bin >/dev/null; sh -c "cd $M && tr '\n' '\0' < $D/all.txt | xargs -0 -P32 -n16 cat" >/dev/null; }
    for r in 1 2 3; do for k in "list every folder:$CAP ls -lR $M" "open one small file:cat $M/$(sed -n 7000p $D/all.txt)" "1,000 small files, one by one:serial $D/1k.txt" "10,000 small files, 32 at once:pall" "300 scattered files:serial $D/rnd.txt" "first 1 MB of a 512 MB file:head -c 1M $M/big.bin" "whole 512 MB file:cat $M/big.bin" "10 jumps inside the big file:seek"; do
      start keep; sync; echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null; sleep 1; t "kept: ${k%%:*}" ${k#*:}; done; done; rss ;;
  warm) [ $W = geesefs ] && continue # it writes a file to disk only after several reads, so there is nothing to measure
    start; cat $M/big.bin >/dev/null; sh -c "cd $M && tr '\n' '\0' < $D/all.txt | xargs -0 -P32 -n16 cat" >/dev/null; start keep
    t "cached: 512 MB file" cat $M/big.bin; t "cached: 10,000 small files" serial $D/all.txt; t "cached: list every folder" $CAP ls -lR $M; rss ;;
esac; done
stop
exit 0
