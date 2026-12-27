#!/bin/sh
# Every check of this repository. With $T3, the program of an unpacked T3 Code release, also those against a real server.
set -eu
cd "$(dirname "$0")/.."

python3 -I tools/generate.py --check
blood check
blood lint
blood test
# One build after the other: Blood stops a build when a newer one starts.
for p in t3.examples.roundtrip:roundtrip t3.examples.ask:ask t3.examples.live:live t3.cli:t3b; do
    blood build --dev "${p%:*}.main" -o "build/${p#*:}"
done
build/t3b --help | grep -q '^Drives T3 Code environments'
for seed in 1 2 3 4; do python3 -I tools/roundtrip.py build/roundtrip $seed; done
if [ -n "${T3:-}" ]; then python3 -I tools/live.py "$T3" --port "${T3_PORT:-39731}"; fi
