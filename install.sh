#!/bin/bash
# Installs the drive as a service that starts with the PC.
# Usage: install.sh <bucket url> <mount point> <cache MB> [key file of the bucket] [key file of the drive]
# The last one makes a new drive encrypted. Make it first: attic new-key <file>
set -e
[ $# -ge 3 ] || { sed -n 2,4p "$0"; exit 1; }
HERE=$(cd "$(dirname "$0")" && pwd); URL=$1; M=$2; MB=$3; KEY=${4:-$HOME/.config/attic/r2.key}; SECRET=$5; CACHE=$HOME/.cache/attic
# A downloaded release has the program beside this script, a checkout has it where cargo puts it.
BIN=${ATTIC_BIN:-$HERE/attic}; [ -f "$BIN" ] || BIN=$HERE/target/release/attic
[ -f "$BIN" ] || { echo "Build it first: cargo build --release"; exit 1; }
[ "$(stat -c %a "$KEY")" = 600 ] || { echo "$KEY must exist and be readable only by you (mode 600)"; exit 1; }
UNIT=/etc/systemd/system/attic.service
# An encrypted drive stays one when this runs again without its key file.
[ -n "$SECRET" ] || ! grep -qsF "mount \"$URL\" " $UNIT || SECRET=$(sed -n 's/^Environment="ATTIC_SECRET_FILE=\(.*\)"$/\1/p' $UNIT)
[ -z "$SECRET" ] || { SECRET=$(realpath "$SECRET"); [ "$(stat -c %a "$SECRET")" = 600 ] || { echo "$SECRET must exist and be readable only by you (mode 600)"; exit 1; }; }
LOCKED=; [ -z "$SECRET" ] || LOCKED="Environment=\"ATTIC_SECRET_FILE=$SECRET\""
mkdir -p "$CACHE"
# While the drive is off, nothing can write to the empty folder, or files would land on this PC unnoticed.
mountpoint -q "$M" || { mkdir -p "$M"; [ -z "$(ls -A "$M")" ] || { echo "$M must be empty"; exit 1; }; sudo chattr +i "$M" || true; }
sudo install -m 755 "$BIN" /usr/local/bin/attic
sudo tee $UNIT > /dev/null <<E
[Unit]
Description=Attic cloud drive on $M
After=network-online.target local-fs.target
Wants=network-online.target

[Service]
Environment=ATTIC_KEY_FILE=$KEY SUDO_UID=$(id -u) SUDO_GID=$(id -g)
$LOCKED
ExecStartPre=-/usr/bin/umount -l "$M"
ExecStart=/usr/local/bin/attic mount "$URL" "$M" "$CACHE" $MB
ExecStop=-/usr/bin/umount "$M"
ExecStopPost=-/usr/bin/umount -l "$M"
TimeoutStopSec=60
Restart=on-failure
RestartSec=5
OOMScoreAdjust=-500

[Install]
WantedBy=multi-user.target
E
sudo systemctl daemon-reload
sudo systemctl enable --now attic.service
# Used space and cost in the sidebar of the file manager Folio.
if command -v folio > /dev/null; then
  P=${XDG_DATA_HOME:-$HOME/.local/share}/folio/plugins/attic; mkdir -p "$P"; install -m 644 "$HERE"/folio/{manifest.json,coin.svg} "$P"; install -m 755 "$HERE/folio/usage" "$P"
fi
sleep 2; systemctl --no-pager --lines=3 status attic.service || true
echo "Status: sudo attic status $CACHE"
[ -z "$SECRET" ] || echo "Keep a copy of $SECRET outside this PC. Without it nobody can read this drive again."
