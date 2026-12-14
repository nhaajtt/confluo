#!/usr/bin/env bash
# The tests that need a small volume and a FAT32 volume (Linux, as root, loop devices).
#   scripts/volumes-test.sh
# Makes a 4 MiB tmpfs and a FAT32 image, runs the ignored tests of confluo-engine
# against them, and removes both.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(id -u)" = 0 ] || { echo "run as root (it mounts volumes)"; exit 1; }
work=$(mktemp -d)
tiny="$work/tiny"; fat="$work/fat"; img="$work/fat32.img"
mkdir "$tiny" "$fat"
cleanup() { umount "$tiny" 2>/dev/null || true; umount "$fat" 2>/dev/null || true; rm -rf "$work"; }
trap cleanup EXIT
mount -t tmpfs -o size=4m tmpfs "$tiny"
truncate -s 6G "$img"
mkfs.vfat -F 32 "$img" >/dev/null
mount -o loop "$img" "$fat"
CONFLUO_TINY_DIR="$tiny" CONFLUO_FAT32_DIR="$fat" \
  cargo test -p confluo-engine --test faults -- --ignored --test-threads=1
