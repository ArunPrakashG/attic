#!/bin/bash
# Real commands on a big drive that is still in the bucket. Every job starts with an empty cache.
# Usage: R2=https://<account>.r2.cloudflarestorage.com/<bucket> work.sh [jobs...]   Fill it first: attic pack <folder> $R2/work1
# WHERE=<folder> runs the same commands on a plain folder instead, for the time they take by themselves.
HERE=$(cd "$(dirname "$0")/.." && pwd)
A=${ATTIC_BIN:-$HERE/target/release/attic}; D=${ATTIC_BENCH:-$HOME/.cache/attic-bench}; M=$D/mnt-w; C=$D/cache-w; S=attic-work
export ATTIC_KEY_FILE=${ATTIC_KEY_FILE:-$HOME/.config/attic/r2.key}
mkdir -p $M
stop() { for i in 1 2 3 4 5; do mountpoint -q $M || break; sudo umount $M 2>/dev/null; sleep .5; done; for i in $(seq 100); do tmux has-session -t "=$S" 2>/dev/null || return 0; sleep .1; done; tmux kill-session -t "=$S"; }
start() { stop; [ "$1" = learn ] && sudo find $C -mindepth 1 -maxdepth 1 ! -name reads -exec rm -rf {} + || sudo rm -rf $C
  tmux new-session -d -s $S "sudo ATTIC_KEY_FILE=$ATTIC_KEY_FILE $A mount $R2/${PREFIX:-work1} $M $C ${CACHE_MB:-5120} 2>&1 | tee -a $D/work.log"
  for i in $(seq 300); do mountpoint -q $M && return; sleep .1; done; echo "no mount"; exit 1; }
T=${WHERE:-$M}
export NODE_OPTIONS= ASTRO_TELEMETRY_DISABLED=1 PYTHONDONTWRITEBYTECODE=1
run() { case $1 in
  gitstatus) git -c safe.directory='*' -C $T/twistgrip status --short ;;
  gitlog) git -c safe.directory='*' -C $T/twistgrip log -150 --stat ;;
  grep) rg -c --hidden 'TODO' $T/twistgrip -g '!.git' ;;
  greppkgs) rg -c --no-ignore 'use strict' $T/docs-site/node_modules -g '*.js' ;;
  python) python3 -I -S -c "import sys; sys.path[:]=['$T/python','$T/python/lib-dynload']; import asyncio, http.server, email.mime.text, json, unittest, xml.dom.minidom, concurrent.futures, urllib.request, argparse, decimal, logging.config, multiprocessing.pool" ;;
  build) cd $T/docs-site && rm -rf dist .astro && node node_modules/astro/bin/astro.mjs build ;;
  scattered) (cd $T && xargs -a $D/work-300.txt -d '\n' -P32 -n10 cat) ;;
  inorder) (cd $T && while IFS= read -r f; do cat "$f"; done < $D/work-large.txt) ;;
  browse) (cd $T && head -25 $D/work-300.txt | while IFS= read -r f; do sleep .3; cat "$f"; done) ;;
esac; }
[ -s $D/work-300.txt ] || (cd ${WORK:-$HOME/files/projects/attic/scratch/work} && find . -type f -size +0 -size -512k | LC_ALL=C sort | shuf -n 300 --random-source=<(yes) > $D/work-300.txt)
[ -s $D/work-large.txt ] || (cd ${WORK:-$HOME/files/projects/attic/scratch/work} && find . -type f -size +1M -size -8M | LC_ALL=C sort | head -60 > $D/work-large.txt)
for j in ${*:-gitstatus gitlog grep greppkgs python build scattered inorder browse}; do
  for s in ${SESSIONS:-first}; do
    [ -n "$WHERE" ] || start $([ $s = second ] && echo learn)
    a=$(date +%s.%N); (run $j) >/dev/null 2>$D/work.err; e=$?; b=$(date +%s.%N)
    printf '%-10s %-7s %7.2f s  exit %s' $j $s $(awk "BEGIN{print $b-$a}") $e
    [ -n "$WHERE" ] && echo || { sudo $A status $C 2>/dev/null | tr '\n' ';' | cut -c1-260; echo; }
  done
done
[ -n "$WHERE" ] || stop
