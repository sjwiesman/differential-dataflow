#!/bin/sh
# From the spike workspace. Write fresh measurements below target/.
set -eu
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"

# Always build both guests before testing. Neither host suite should silently
# use a guest left over from an earlier checkout.
RUSTFLAGS="-C target-feature=+simd128" cargo build --release \
    -p tools-guest -p sdk-example --target wasm32-unknown-unknown
cargo test --release -p ddir-udf -p ddir-udf-macros -p sdk-example
for guest in tools_guest sdk_example; do
    echo "Testing $guest.wasm"
    DDIR_WASM_GUEST="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/$guest.wasm" \
        cargo test --release -p ddir-wasm-spike
done
