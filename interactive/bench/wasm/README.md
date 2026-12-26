# Columnar scalar Wasm UDFs in DDIR

This experiment adds Wasm scalar functions through Corgi's existing
`HostKernel` API. The [Rust SDK](sdk/README.md) generates one call per
column batch from a scalar or vector function. Try the [example plugin](sdk-example/src/lib.rs)
with the stdin driver below. A pattern supplied at import is compiled
once per guest instance and reused across batches.

**Scope.** Use trusted modules in a dedicated process. The driver can
terminate on an evaluation error. The experiment lives in its own Cargo
workspace, builds against the [local DDIR crate](../../Cargo.toml) and
leaves `ddir-server` and the main workspace dependency graph unchanged.
The [production proposal](../../WASM_UDFS.md) describes the additional
work for a shared server.

## Build and check

Use a little-endian 64-bit host with current stable Rust. Wasmtime may
require a newer toolchain than the main workspace.

```sh
cd interactive/bench/wasm
rustup target add wasm32-unknown-unknown
./run.sh --check
```

This builds the hand-written control and SDK plugin with SIMD enabled,
runs the SDK tests and checks both guests against the same DDIR and
live-server cases. The demo below uses the resulting release binaries.

## Benchmarks

| Command | Comparison |
| --- | --- |
| `./run.sh` | Native kernels, built-ins and Wasm, including DDIR updates |
| `./run.sh --sdk` | [SDK scalar and vector functions](sdk/README.md#measurements) and the hand-written guest |
| `./boundary.sh` | [Wasmtime calls, packing, copying and guest execution](BOUNDARY.md) |
| `./run.sh --borrow` | [Borrowed results and direct comparisons](BORROWED.md) |

Each benchmark runs three fresh processes and writes logs and CSV files
under `target/`. The tables summarize measurements on
[master-next at a08385c5](https://github.com/TimelyDataflow/differential-dataflow/tree/a08385c5dd00f2bbbc81dfff98e95cd428903350/interactive)
with [Corgi ade1df0e](https://github.com/frankmcsherry/WIP/tree/ade1df0e4c46c9b06b3aa2cb4bb9a07ededfec7e/corgi).
In the original kernel suite every measured Wasm implementation fell
short of 90% of native throughput at 1,024 and 8,192 rows. DDIR updates
came close for arithmetic and remained substantially slower for regex.

## Import into a running server

Run `target/release/live` for a single-client stdin server backed by
`interactive::server::Server`. The client supplies the module bytes in a
length-delimited frame. The server compiles it once for subsequent imports.
Each DDP program chooses the functions and their local aliases. The ordinary
`call` expression passes dynamic arguments. A string in the import configures
one binding, such as a pattern compiled once per instance.

This example uploads and queries a module. Leave stdin open for more requests
in the same process. [The live test](tests/live.rs) drives it interactively.

```sh
wasm=target/wasm32-unknown-unknown/release/sdk_example.wasm
{
  printf 'u1 load-wasm tools_v1 frame %s\n' "$(wc -c < "$wasm")"
  cat "$wasm"
  cat <<'DDP'
q1 load logs begin
import wasm tools_v1::matches("^cat$") as is_cat;
import wasm tools_v1::bounds as limits;
let rows = input 0 : (int, List(int));
output "out" = rows | map((k,x) -> (k,(x call is_cat,x call limits)));
logs end-load
q2 feed logs 0 1 val=list(99,97,116)
q3 seal logs 1
q4 peek logs::out
q5 drop logs
q6 drop-wasm tools_v1
q7 exit
DDP
} | target/release/live
```

The `q4` reply should contain `tuple(1,inject(1,tuple(97,116)))`.
The bytes spell `cat`, the pattern matches and the smallest and largest
byte values are 97 and 116.

`describe-wasm tools_v1` also takes a request ID. The live test uploads two
different digests (the second adds a custom section) and binds the same
alias to different patterns. It checks that both programs see their own
results, the old deletion cancels its insertion, conflicting uploads fail,
and a module can only be dropped after its users. The upgrade changes
binding configuration while keeping guest code identical.

## Negotiated layouts in the live spike

A function can advertise an optional ordered list of layout names in the
[manifest](guest/manifest.json). The [host](src/negotiated.rs) validates
known signatures and exports when loading the package. Binding selects the
first supported layout and caches the typed entry point per instance.
No extra negotiation call occurs in the evaluation loop. Missing or
unknown options use the descriptor ABI.

Offsets below are bytes relative to the exchange area. [Shared constants](sdk/src/layout.rs)
set capacity at 8,192 rows. Each function still returns a status code.

| Layout | Entry point | Host writes | Guest writes |
|---|---|---|---|
| `f64_pair_v1` | `eval_f64_pair_v1(n)` | Two dense f64 vectors at 0 and 65,536 | n f64 results at 0, reusing the private copy |
| `f64_frame_v1` | `eval_f64_frame_v1(n)` | Two dense f64 vectors at 32 and 65,568 | n f64 results at 32, with room for a host frame header |
| `bytes_to_u8_v1` | `eval_bytes_to_u8_v1(n,len)` | n u32 ends at 0, len payload bytes at 40,960 | n u8 results at 32,768 |

All paths copy input from Corgi. Ordinary calls return independently owned
results. A `then` expression can consume the output in guest memory. The byte path falls back before invocation if the physical lane
is wide or the payload exceeds the fixed slot. A trap never retries.
Tests keep the first output alive during a later call and check that the
original inputs and saved result survive reuse of the same area.

Negotiated layout runs compare the ordinary negotiated path
with the generic ABI on the same module. Median one-row score time fell
from 201 to 113 ns and regex from 425 to 343 ns. At 8,192 rows score
slowed from 15.0 to 16.1 µs in the median, with a 7–8% slowdown in all
three processes. Large regex results varied across runs. Prefer these
layouts for small calls and investigate the large numeric regression
before rollout.

## Original measurements before layout negotiation

These historical numbers use the generic ABI. The current `./run.sh`
selects negotiated layouts when available. Run `./boundary.sh` for a
side-by-side comparison on the current checkout.

Release mode, macOS arm64, rustc 1.98.1, Wasmtime 46.0.3 with Cranelift,
SIMD128, NaN canonicalization, relaxed SIMD disabled, regex 1.13.2.
The 1,330,027-byte module took 831–835 ms to load and compile with fuel.
Binding the structured regex took 0.75–0.85 ms including instantiation.
Cold observations exclude engine creation and reading the file.

### Warm Corgi evaluation

Median ns per row at 8,192 rows. The last two columns give metered Wasm
throughput as a percentage of the native Rust host kernel. Built-in controls
are compiled Corgi expressions. Dashes indicate no built-in control measured.

| Function | Native | Built-in | Wasm with fuel | Without fuel | 1,024 | 8,192 |
|---|---:|---:|---:|---:|---:|---:|
| Two floats, return first | 0.026 | 0.021 | 0.700 | 0.688 | 24.9% | 3.6% |
| Weighted score | 0.347 | 0.944 | 1.832 | 1.529 | 26.6% | 18.8% |
| 64 numeric iterations | 28.16 | — | 253.95 | 253.56 | 11.2% | 11.1% |
| Same, explicit guest SIMD | 28.03 | — | 65.39 | 59.89 | 43.2% | 42.9% |
| Dot product, 32 floats per list | 9.03 | 16.49 | 101.78 | 94.25 | 7.9% | 9.0% |
| Bounds to optional pair | 17.43 | — | 24.10 | 21.89 | 80.1% | 72.3% |
| Split into nested lists | 110.45 | 80.30 | 200.75 | 162.69 | 66.6% | 55.1% |
| Literal regex | 11.74 | — | 33.88 | 25.89 | 33.7% | 34.3% |
| Structured regex | 53.25 | — | 149.61 | 130.54 | 35.9% | 35.5% |

Kernel data cover 1, 128, 1,024 and 8,192 rows.
[The harness](src/bin/bench.rs) evaluates compiled graphs on the same
published input in a fresh heap, including import, output construction
and release. Wasm timings include packing, invocation, validation and
copying the output back. Native controls share [Rust computations](guest/src/kernels.rs)
or use the same byte regex library. All outputs must compare equal before
timing. Built-ins use projection, multiply/add, zip/map/fold and split.
The dot-product comparison uses equal lengths. The guest zips to the
shorter list for unequal lengths. Bounds uses lengths 0–16 with signed
integers. Synthetic log lines have alternating hits and misses for
`timeout` and `[a-zA-Z]+[0-9]{3,6}:[0-9]{2,4}`. Regex consumes byte lists.
Values outside 0–255 yield false.

The transfer control copies the same 192 KiB per batch as score. The guest
returns the first input descriptor without doing arithmetic. Native code
can share that field. Metered transfer alone takes 5.74 µs versus 2.85 µs
for the whole native score. Explicit SIMD sped up the numeric recurrence
3.9×. Removing fuel alone never reached parity. Unmetered transfer varied
from 5.53 to 5.65 µs across processes, so small metering differences
should be treated cautiously.

### Warm DDIR updates

Median microseconds for one insert batch followed by its exact retraction,
with a seal and a wait for the output probe after **each** feed. Each pair
made two Wasm calls, including at 8,192 rows.

| Function | Rows per feed | Native | Built-in | Wasm with fuel | Native throughput retained |
|---|---:|---:|---:|---:|---:|
| Score | 1 | 25.83 | 25.50 | 25.92 | 99.7% |
| Score | 1,024 | 40.58 | 41.21 | 44.17 | 92.0% |
| Score | 8,192 | 254.58 | 252.17 | 276.54 | 92.0% |
| Structured regex | 1 | 25.17 | — | 25.04 | 100.0% |
| Structured regex | 1,024 | 151.88 | — | 349.21 | 43.5% |
| Structured regex | 8,192 | 1,074.25 | — | 2,657.33 | 40.5% |

Server data use [one Timely worker](src/bin/bench/server.rs)
with prebuilt input columns. The harness checks equal snapshots after
insertion and empty snapshots after retraction. Installation, snapshot
reads, trimming, transport and text conversion are outside the timed window.
The ratio includes shared scheduling and arrangement work. This explains
how a slower score kernel can still approach built-in update latency.

Both tables use medians of three process medians. Each process rotates path
order for 31 measured rounds. Kernel repetitions are calibrated to roughly
0.5 ms or more per sample. Server measurements follow five warmup pairs.
CSV p95 is the 30th ordered sample, using per-batch averages for kernels.
Percentages use paired native time divided by candidate time, summarized
separately from elapsed times. The CSV `lo` and `hi` are the 10th and 22nd
ordered percentages, a conservative 95% median interval assuming independent
rounds. They omit run-to-run noise. These measurements cover one machine and
synthetic inputs. Four-worker runs check correctness only.

## What the spike establishes

* [Host](src/lib.rs) and [guest](guest/src/lib.rs) share a typed
  [manifest](guest/manifest.json). The host uses Corgi's serialized shapes
  and dispatches by numeric ID. Adding an export requires no new host opcode.
  The spike supports zero or one static string plus arbitrary supported
  column arguments. Its manifest spelling and integer regex result differ
  from the proposed public ABI.
* Generic [transfer](src/abi.rs) walks the shape in preorder. Each node has four
  little-endian u32s for count, kind, guest offset and byte length. Unit,
  i64, u8, f64, product, list and sum use kinds 0 through 6. Lists use
  exclusive u32 ends. Sums use u8 tags and compact children. Corgi's
  `unweave` exposes sum inputs. Narrow byte lanes stay narrow. Other
  integers widen to i64. Evaluation never builds host rows or calls into
  Wasm per element. SIMD within the guest depends on the kernel.
* Each binding owns one instance per participating thread. An empty input
  skips evaluation. Calls are capped at 8,192 rows. A full 5 MiB input
  area triggers smaller slices before invoking the guest. A single row
  too large fails. Output is validated against the expected shape and
  counts, then copied into owned Corgi columns.
* Tests cover malformed outputs, wide integers, optional values, nested
  and empty lists, SIMD tails, NaNs, zero arguments, batch splitting,
  one and four workers, and live module lifecycle.

## Production boundary

Use a dedicated process with trusted code. [The stdin driver](src/bin/live.rs)
serializes uploads and installs, blocks during compilation and accepts
feeds for input 0. It recognizes one import per line and rewrites calls
to up to 32 private slots in DDIR's global registry. Installed graphs
retain their bindings. Production DDIR should add scoped parser bindings,
background compilation, ordered catalog publication and coordinated worker
teardown before exposing uploads to shared clients.

The host rejects guest imports, limits module size to 16 MiB and guest
linear memory to 32 MiB, and meters preparation and each evaluation.
Guests must remain pure under partitioning and replay. The sandbox cannot
enforce that property. Corgi's host callback returns a handle directly.
A runtime failure can terminate the server. For shared service, investigate
a fallible host callback plus DDIR dataflow failure propagation. For speed,
use the [fixed layout and composition results](BOUNDARY.md) to prioritize
small-batch work and investigate guest execution for large batches.
