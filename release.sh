#!/bin/bash
# Makes the download for a release in <output folder>. Needs cargo-zigbuild and zig, so that the program also runs on
# Linux versions with an older C library (glibc 2.28 and newer).
# Usage: release.sh <output folder>
set -e
[ $# = 1 ] || { sed -n 2,4p "$0"; exit 1; }
cd "$(dirname "$0")"; mkdir -p "$1"; OUT=$(cd "$1" && pwd)
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1); T=x86_64-unknown-linux-gnu; N=attic-$V-x86_64-linux
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target} CARGO_PROFILE_RELEASE_STRIP=true
# No folder names of this PC in the program.
MAPS=("$PWD=/attic" "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$(rustc --print sysroot)=/rust" "$CARGO_TARGET_DIR=/target")
for m in "${MAPS[@]}"; do RUSTFLAGS+=" --remap-path-prefix=$m"; CFLAGS+=" -ffile-prefix-map=$m"; done
export RUSTFLAGS CFLAGS
cargo zigbuild --release --locked --target $T.2.28
D=$OUT/$N; rm -rf "$D"; mkdir -p "$D/folio"
install -m 755 "$CARGO_TARGET_DIR/$T/release/attic" install.sh "$D"; install -m 644 README.md LICENSE "$D"
install -m 644 folio/{manifest.json,coin.svg} "$D/folio"; install -m 755 folio/usage "$D/folio"
if strings "$D/attic" | grep -F "$HOME"; then echo "The program names folders of this PC"; exit 1; fi
# The licences of the libraries inside the program ask to be passed on with it.
{
  echo "Attic contains the libraries below, each under its own licence, and the Rust standard library (MIT or Apache-2.0)."
  cargo metadata --format-version 1 --locked --filter-platform $T | jq -r '.packages | sort_by(.name)[] | select(.name != "attic") | [.name, .version, .license // "see below", .repository // "", .manifest_path] | @tsv' |
  while IFS=$'\t' read -r name version licence repo path; do
    printf '\n%s\n%s %s (%s) %s\n' "$(printf '=%.0s' {1..80})" "$name" "$version" "$licence" "$repo"
    find "$(dirname "$path")" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'notice*' -o -iname 'copyright*' \) | sort | while read -r f; do printf '\n--- %s\n\n' "$(basename "$f")"; cat "$f"; done
  done
} > "$D/THIRD-PARTY-LICENSES.txt"
tar -C "$OUT" --sort=name --owner=0 --group=0 --numeric-owner -czf "$OUT/$N.tar.gz" "$N"
(cd "$OUT" && sha256sum "$N.tar.gz" > "$N.tar.gz.sha256" && cat "$N.tar.gz.sha256")
