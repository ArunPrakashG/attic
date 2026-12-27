# Where the checks and benchmarks work: B. By default a disk image on the hard disk, to spare the SSD.
# For speed that counts, set ATTIC_BENCH to a folder on the SSD, where the cache is in daily use.
B=$ATTIC_BENCH
if [ -z "$B" ]; then
  P=${ATTIC_SCRATCH:-$HOME/files/projects/attic/scratch}; B=$P/bench
  # btrfs, because the power cut check needs copies of a disk that take no time
  [ -e $P/bench.img ] || { mkdir -p $B; truncate -s 60G $P/bench.img; mkfs.btrfs -q $P/bench.img; }
  mountpoint -q $B || { sudo mount -o loop,noatime $P/bench.img $B && sudo chown $(id -u):$(id -g) $B; } || exit 1
fi
