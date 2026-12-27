#!/bin/sh
# A test S3 server behind a fake long line. Usage: net.sh up <round trip ms> | down
# Only traffic to 10.231.77.2 is slowed down.
set -e
D=${ATTIC_BENCH:-$HOME/.cache/attic-bench}
case "$1" in
up)
  sudo ip netns add attic
  sudo ip link add attic0 type veth peer name attic1 netns attic
  sudo ip addr add 10.231.77.1/30 dev attic0
  sudo ip link set attic0 up
  sudo ip netns exec attic ip addr add 10.231.77.2/30 dev attic1
  sudo ip netns exec attic ip link set attic1 up
  sudo ip netns exec attic ip link set lo up
  if [ "$2" != 0 ]; then
    sudo ip netns exec attic tc qdisc add dev attic1 root netem delay $(($2 / 2))ms rate 158mbit limit 4000
    sudo tc qdisc add dev attic0 root netem delay $(($2 / 2))ms rate 278mbit limit 4000
  fi
  tmux new-session -d -s attic-s3 "sudo ip netns exec attic sudo -u $USER rclone serve s3 $D/origin --addr 10.231.77.2:9000 --vfs-cache-mode off 2>&1 | tee $D/server.log"
  sleep 2 ;;
down)
  sudo pkill -f 'rclone serve s3 .*10.231.77.2:9000' || true
  tmux kill-session -t "=attic-s3" 2>/dev/null || true
  sudo ip link del attic0 2>/dev/null || true
  sudo ip netns del attic 2>/dev/null || true ;;
esac
