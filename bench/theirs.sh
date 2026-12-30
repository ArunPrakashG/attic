#!/bin/bash
# The tests that other projects publish about themselves, run in any folder. Usage: theirs.sh <test> <folder>
#   juicefs   "juicefs bench", with its own defaults, then with 4 threads and 256 MB each
#   fio       the fio runs from JuiceFS' docs, 1 GB instead of 4 GB for each run
#   mdtest    the mdtest run from the docs of JuiceFS and geesefs
#   zerofs    ZeroFS' own benchmark program, with its own defaults (1,000 operations, 4 KB)
#   programs  git clone, unpacking an archive and a cargo build, as on ZeroFS' comparison page
#   small     6,400 small files copied in and deleted, from geesefs' README
#   goofys    the goofys test set that geesefs uses, its short version, three times
E=${ATTIC_EXAMS:-$HOME/files/projects/attic/scratch/exams}; JFS=${ATTIC_RIVALS:-$HOME/files/projects/attic/scratch/rivals}/jfs/juicefs
T=${CAP_S:-900}; T="timeout -k 10 $T"
d=$2; [ -d "$d" ] || { echo "no folder $d"; exit 1; }
s() { local n=$1 a r; shift; a=$(date +%s.%N); "$@" >/dev/null 2>$E/err; r=$?; printf '%-44s %9.2f s%s\n' "$n" $(awk "BEGIN{print $(date +%s.%N) - $a}") "$([ $r = 0 ] || echo "  FAILED ($r) $(tail -1 $E/err | cut -c1-150)")"; }
f() { $T fio --directory=$d --refill_buffers --bs=4M --output-format=json "$@" 2>$E/err | python3 -Ic 'import json,sys
t=sys.stdin.read(); j=json.loads(t[t.index("{"):])["jobs"]
for k in "read","write":
    b=sum(x[k]["io_bytes"] for x in j); m=max(x[k]["runtime"] for x in j)
    if b: print("%-44s %9.0f MB/s" % (sys.argv[1], b/1e6/(m/1e3)))' "$L" || echo "$L  FAILED $(tail -1 $E/err | cut -c1-150)"; }
case $1 in
  juicefs) for p in "1" "4 --big-file-size 256M"; do echo "-- $p at once"; $T $JFS bench $d -p $p 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -E '^\|.*(file|stat|FUSE)|rror|FATAL'; done ;;
  fio) L="fio write, 1 file of 1 GB" f --name=sequential --rw=write --size=1G --end_fsync=1
       L="fio read, 1 file of 1 GB" f --name=sequential --rw=read --size=1G
       L="fio write, 16 files of 64 MB at once" f --name=multi --rw=write --size=64M --numjobs=16 --end_fsync=1
       L="fio read, 16 files of 64 MB at once" f --name=multi --rw=read --size=64M --numjobs=16 ;;
  mdtest) $T $E/ior/src/mdtest -d $d/mdtest -b 6 -I 8 -z 4 2>&1 | grep -E '^ +(Directory|File|Tree) |ERROR' | awk '/ERROR/{print; next} {printf "%-44s %9.0f a second\n", "mdtest " $1 " " $2, $4}' ;;
  zerofs) for b in sequential-writes data-modifications single-file-append empty-files empty-dirs file-moves random-reads file-deletion directory-traversal metadata-ops; do
         o=$($T $E/zbench/release/bench run -d $d/work -f csv -b $b 2>&1 | grep -E "^$b,"); [ -n "$o" ] && echo "$o" | awk -F, '{printf "%-44s %9.0f a second%s\n", "zerofs " $1, $9, ($4 > 0 ? "  FAILED " $4 " of " $2 : "")}' || echo "zerofs $b  FAILED or over the limit"; done ;;
  programs) s "git clone of ZeroFS" $T git clone -q file://$E/ZeroFS $d/ZeroFS
       cat $E/src.tar >/dev/null; s "unpack an archive of 10,000 files" $T tar xf $E/src.tar -C $d
       s "cargo build of ZeroFS' benchmark" $T cargo build --offline --release -j4 --manifest-path $d/ZeroFS/bench/Cargo.toml ;;
  small) find $E/small -type f -print0 | xargs -0 cat >/dev/null; s "copy 6,400 small files in" $T cp -r $E/small $d/small; s "delete them" $T rm -rf $d/small ;;
  goofys) for i in 1 2 3; do for t in create create_parallel io ls find; do FAST=true $T bash $E/geesefs/bench/bench.sh $d $t 2>&1 | grep -oE '^(create|rm|ls|find|write|read)_[a-z_0-9]+|^[0-9.]+$|[0-9]+\.[0-9]{3}$|.* != .*' | paste -sd' ' | sed 's/ \([a-z]\)/\n\1/g'; done; done ;;
esac
exit 0
