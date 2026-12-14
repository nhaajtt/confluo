#!/usr/bin/env bash
# Does remembering what worked per server beat the present tuner? Runs the real tuner against made-up servers
# in virtual time. Usage: scripts/tuner-sweep.sh <first seed> <number of servers> [visits per server]
# The numbers in docs/tuner-learning.md come from: scripts/tuner-sweep.sh 1000000 1000 6
set -euo pipefail
cd "$(dirname "$0")/.."
cargo run -q --release -p confluo-engine --example tuner_sweep -- "$@"
