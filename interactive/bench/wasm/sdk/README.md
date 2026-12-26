# Rust SDK for DDIR scalar UDFs

Start with a scalar function. Switch to a vector function when you need
control over traversal, SIMD or variable-length output. Both styles
export ordinary scalar DDIR functions. Each call from the host processes
one **column batch**, even when the Rust signature describes one value.

## Write a plugin

Create a Rust library with the following Cargo settings. Adjust the path
if the crate lives outside this spike workspace.

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
ddir-udf = { path = "../sdk" }
```

Put one inline module in `src/lib.rs`. Only marked functions are exported.
Helpers and unit tests work like ordinary Rust.

```rust
#[ddir_udf::module]
mod metrics {
    #[scalar]
    fn score(x: f64, y: f64) -> f64 {
        0.7 * x + 0.3 * y
    }

    #[vector]
    fn score_into(x: &[f64], y: &[f64], out: &mut [f64]) {
        for ((a, b), dst) in x.iter().zip(y).zip(out) {
            *dst = score(*a, *b);
        }
    }

    #[vector(in_place)]
    fn score_batch(x: &mut [f64], y: &[f64]) {
        for (a, b) in x.iter_mut().zip(y) {
            *a = score(*a, *b);
        }
    }
}
```

Each example has logical signature `(Float, Float) -> Float`. A plugin
can ship just one. All three names are separate exports here so we can
measure them side by side. A vector kernel must produce the same result
for each position regardless of batch size, order, neighbors or worker.
DDIR can replay a deletion in a different batch from its insertion.
This contract also applies to any state prepared at bind time. The SDK
cannot enforce purity.

## Build and load

The [example crate](../sdk-example/src/lib.rs) includes the functions
above. From `interactive/bench/wasm`, run the following commands.

```sh
rustup target add wasm32-unknown-unknown
RUSTFLAGS="-C target-feature=+simd128" cargo build --release -p sdk-example --target wasm32-unknown-unknown
cargo build --release -p ddir-wasm-spike --bin live
```

Use the [live upload example](../README.md#import-into-a-running-server)
with `wasm=target/wasm32-unknown-unknown/release/sdk_example.wasm`.
A running spike server accepts the same framed upload. The query chooses
the implementation by name, for example `import wasm tools_v1::score_batch as score;`.
No SDK or Wasmtime types appear in a DDP expression such as `(x, y) call score`.

## Prepared functions and lists

A prepared function takes a shared reference as its first argument. The
SDK calls the named constructor with the import's static UTF-8 string
once per guest instance. A constructor error rejects the binding. Workers
can own separate instances. Here `import wasm tools_v1::matches("^cat$") as cat;`
creates a function with a single dynamic argument.

```rust
use ddir_udf::Bytes;
use regex::bytes::{Regex, RegexBuilder};

fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).size_limit(2 << 20).build()
}

#[scalar(prepare = compile)]
fn matches(re: &Regex, text: Bytes<'_>) -> bool {
    text.as_slice().is_some_and(|s| re.is_match(s))
}
```

This snippet belongs inside the marked module and uses the `regex` crate.
`Bytes` interprets a `List(Int)` as a byte string. A row containing an
integer outside 0 through 255 returns `None` from `as_slice()`. The
example treats it as a nonmatch. Empty byte strings are valid.

| Logical input | Scalar argument | Vector argument |
| --- | --- | --- |
| Float or Int | `f64` or `i64` | `&[f64]` or `&[i64]` |
| List(Float) or List(Int) | `&[f64]` or `&[i64]` | `Lists<'_, f64>` or `Lists<'_, i64>` |
| List(Int) interpreted as bytes | `Bytes<'_>` | `ByteLists<'_>` |
| Sum(Unit, Int) | `Option<i64>` | Scalar adapter only |

`Lists` exposes flat `values` and exclusive `ends`. Iteration borrows each
subslice. A scalar dot product takes two `&[f64]` arguments. Its batch
equivalent takes two `Lists<'_, f64>` arguments and `&mut [f64]`.

Scalar results can be `f64`, `i64`, `u8`, `bool`, `Option<i64>`,
`(i64, i64)` or `Option<(i64, i64)>`. Booleans become integer flags.
Nullable and pair results go directly to tag and child columns.
A vector function writes a final `&mut [f64]`, `&mut [i64]` or `&mut [u8]`
slice, initialized to zero. For `List(List(Int))` output use
`&mut NestedLists<i64>`. Append each sublist with `push_list` and call
`finish_row` exactly once per input, including rows with no sublists.
See `tokenize` in the example. The host validates returned columns.

## Execution and limits

* The [macro](../sdk-macros/src/lib.rs) derives IDs, the `ddir.scalar.v1`
  manifest, layout capabilities and Wasm entry points at compile time.
  IDs are local to a module build. Import by name.
* The host selects a layout at bind time. The [runtime](src/abi.rs)
  dispatches once per chunk. Scalar code runs inside a typed loop over
  borrowed columns. Dense results use pre-sized slices. Compact results
  append into reusable buffers. No row array or per-value host callback
  is involved. Rust may inline scalar calls. SIMD is a separate choice.
* Binary float functions use `f64_pair_v1` or `f64_frame_v1`. Scalar
  and in-place kernels can overwrite the private guest copy of the first
  input. A separate output slice requires scratch space and a copy back
  to that slot. `in_place` currently supports only this binary float case.
* Byte predicates support `bytes_to_u8_v1`. Wide integer input falls back
  to the generic descriptor path, which converts the column in scratch.
  Other shapes use generic descriptors. Requesting `i64` on a narrow
  integer column widens it. Nested integer output currently uses i64.
* The host still transfers input into Wasm. A [borrowed consumer](../BORROWED.md)
  can avoid copying certain outputs back. The host skips empty inputs
  and splits at 8,192 rows or the 5 MiB exchange limit.
* This prototype recognizes the concrete type spellings above. Import
  SDK types into the module. Type aliases, arbitrary nested schemas,
  multiple static parameters and per-row Rust `Result` are future work.
  Use one module per Wasm library with the default dependency name.

## Measurements

Fresh raw results go to `target/measurements.*/sdk.csv`.

Run `./run.sh --sdk` in the spike workspace. This builds both Wasm
modules, runs native unit tests and runs the same DDIR and live server
tests against each module. The [benchmark](../src/bin/bench.rs) checks
the SDK layout against the manual guest, compares published results with
native Rust and asserts exactly one guest evaluation per measured input.
The sizes are 1, 128, 1,024 and 8,192 rows. The chunking tests separately
cover oversized and empty inputs.

Median nanoseconds per value at 8,192 rows, lower is faster.
The hand-written column uses the [original Wasm guest](../guest/src/lib.rs).
Native runs the Rust control as a Corgi host kernel.

| Kernel | Native | Hand-written Wasm | SDK scalar | SDK vector |
| --- | ---: | ---: | ---: | ---: |
| Weighted score | 0.35 | 1.95 | 1.59 | 1.89 in place |
| 64 dependent iterations | 28.1 | 253.7 | 253.4 | 65.2 SIMD |
| Dot product, 32 elements | 9.09 | 102.6 | 101.4 | 109.3 |
| Prepared regex | 53.9 | 153.4 | 152.7 | 152.7 |
| Nullable bounds | 17.6 | 23.6 | 27.3 | — |
| Tokenize | 109.9 | 201.4 | — | 291.2 |

* For a one-row score, the hand-written guest took 286 ns per batch,
  SDK scalar 293 ns, in-place vector 293 ns and separate output 296 ns.
  These include Corgi, data transfer and fuel. The [empty-call measurement](../BOUNDARY.md)
  isolates the runtime transition. The separate output scored 2.20 ns
  per value at 8,192 rows. Run-to-run variation overlaps for the two
  fastest SDK score paths, so prefer the simpler scalar version.
* The 64-iteration vector kernel uses explicit SIMD and interleaves
  independent lanes. The same SIMD code behind the hand-written ABI took
  65.7 ns per value. The speedup comes from the implementation. Merely
  changing an annotation cannot produce it.
* Native parity remains open. In particular the tokenization control
  preserves byte-width input and output. The SDK example requests i64
  for both, expanding data on this workload. A useful next extension is
  to specialize one list kernel for both integer widths at batch entry.
  The timing includes the entire kernel and does not isolate conversion.

The runs summarized here used macOS arm64, rustc 1.98.1, release mode,
`+simd128` and Wasmtime 46.0.3 with fuel on. The table takes the median
of three process medians. Each process rotates paths for 31 rounds
after calibrating repetitions. These are warm in-process kernel times.
Compilation, binding, server transport and dataflow scheduling are excluded.
