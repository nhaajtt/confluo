#!/usr/bin/env bash
# Counts what "Is it what it says?" says about files, and how often it is wrong in either way.
#   scripts/kind-eval.sh ordinary <per-extension-cap> <root>...   false alarms on ordinary files, each with its usual name
#   scripts/kind-eval.sh mislabelled <dir>                        finds in a set made by scripts/kind-made-up.py
# Files are only read. Roots are folders of installed open-source programs or downloaded public corpora.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
mode=$1; shift
list=$(mktemp)
if [ "$mode" = ordinary ]; then
  cap=$1; shift
  python -I "$here/scripts/kind-list.py" "$cap" "$@" > "$list"
else
  find "$1" -type f > "$list"
fi
cargo run -q --release -p confluo-engine --example kind_eval -- "$(cygpath -m "$list")" "$mode"
rm -f "$list"
