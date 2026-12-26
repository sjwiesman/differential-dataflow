#!/bin/sh
# From the spike workspace. Write fresh measurements below target/.
set -eu
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"
case "${1:-}" in
    ""|--check|--sdk|--borrow) ;;
    *) echo "Usage: $0 [--check|--sdk|--borrow]" >&2; exit 2 ;;
esac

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
if [ "${1:-}" = "--check" ]; then
    exit 0
fi
cargo build --release -p ddir-wasm-spike --bins
out=$(mktemp -d target/measurements.XXXXXX)
echo "Results in $out"
record() {
    name=$1
    shift
    target/release/bench "$@" > "$out/$name-$i.csv" 2> "$out/$name-$i.log"
    awk -v run="$i" 'NR==1 {if(run==1) print "run," $0; next} {print run "," $0}' "$out/$name-$i.csv" >> "$out/$name.csv"
}
for i in 1 2 3; do
    if [ "${1:-}" = "--sdk" ]; then
        record sdk --sdk
    elif [ "${1:-}" = "--borrow" ]; then
        record borrowed --borrow
        record borrowed-server --borrow --server
    else
        record kernels
        record server --server
    fi
done
