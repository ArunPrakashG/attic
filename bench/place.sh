# Where the checks and benchmarks work: B. By default a disk image on the hard disk, to spare the SSD.
# For speed that counts, set ATTIC_BENCH to a folder on the SSD, where the cache is in daily use.
B=$ATTIC_BENCH
if [ -z "$B" ]; then
  P=${ATTIC_SCRATCH:-$HOME/files/projects/attic/scratch}; B=$P/bench
  # btrfs, because the power cut check needs copies of a disk that take no time
  [ -e $P/bench.img ] || { mkdir -p $B; truncate -s 60G $P/bench.img; mkfs.btrfs -q $P/bench.img; }
  mountpoint -q $B || { sudo mount -o loop,noatime $P/bench.img $B && sudo chown $(id -u):$(id -g) $B; } || exit 1
fi
# LOCKED=1 runs any of them on an encrypted drive.
if [ -n "$LOCKED" ]; then
  REAL=$(realpath "${BIN:-$ATTIC_BIN}"); [ -e $B/drive.key ] || "$REAL" new-key $B/drive.key > /dev/null
  printf '#!/bin/bash\nexport ATTIC_SECRET_FILE=%q; exec -a "$0" %q "$@"\n' "$B/drive.key" "$REAL" > $B/attic-locked; chmod 755 $B/attic-locked
  BIN=$B/attic-locked; export ATTIC_BIN=$BIN
fi
