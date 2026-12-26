#!/bin/sh
# One build, three independent probes. Keep the extra exports out of the live guest.
set -eu
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"
RUSTFLAGS="-C target-feature=+simd128" cargo build --release --target wasm32-unknown-unknown \
    --target-dir target/boundary-build -p tools-guest --features boundary
out=$(mktemp -d target/boundary.XXXXXX)
echo "Results in $out"
echo 'run,case,rows,median_ns,p95_ns,reps' > "$out/boundary.csv"
for i in 1 2 3; do
    cargo test --release -p ddir-wasm-spike --lib boundary_cost -- --ignored --nocapture > "$out/$i.log"
    awk -v run="$i" '/^BOUNDARY,/ {sub(/^BOUNDARY/,run);print;found++} END{if(!found)exit 1}' "$out/$i.log" >> "$out/boundary.csv"
done
