#!/bin/sh
# From the spike workspace. Write fresh measurements below target/.
set -eu
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"
RUSTFLAGS="-C target-feature=+simd128" cargo build --release \
    -p tools-guest --target wasm32-unknown-unknown
cargo test --release -p ddir-wasm-spike
