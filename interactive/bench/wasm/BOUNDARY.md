# What does it cost to enter Wasm and come back?

These tables record the initial prototype. The [current spike](README.md#negotiated-layouts-in-the-live-spike)
also measures the negotiated paths in the same run.

**About 20 ns per warm batch** for the spike's cached Wasmtime call on
macOS arm64. At 128 rows that is 0.16 ns per row. At 8,192 rows it is
0.0025 ns per row. One call per row would pay the full 20 ns every time.

The rest of the adapter matters more for small batches. A one-row
projection of the first of two float columns took 128 ns including the
host adapter. The highest leverage change in this experiment was to keep
a single-use intermediate inside the guest. That saved one call, repeated
copies, a Corgi result column and the construction of a second input tuple.

## Isolating the crossing

Each row is a separate experiment. Values are median ns per invocation.
A round trip includes entry, return and the loop used to time calls.

| Control | ns |
|---|---:|
| Native non-inlined function, three u32 arguments and an XOR result | 1.16 |
| Cached Wasmtime empty function without parameters or results | 17.39 |
| Cached Wasmtime XOR, same signature as eval, fuel disabled | 18.49 |
| Same XOR with fuel enabled | 19.90 |
| Reset fuel only | 1.53 |
| Reset fuel plus metered XOR | 20.71 |
| Reset fuel plus real projection eval with descriptors and data already resident | 44.97 |

The native XOR is a control for loop, argument and return work. The
metered call adds about 19 ns over that control. Removing fuel saves
roughly 2 ns on the signature probe including the reset. Keep metering.
A fuel-consuming loop inside a guest can have a different cost.

The 45 ns resident case invokes the regular guest dispatcher and writes
one result descriptor pointing at the first input. The host leaves both
the inputs and output in linear memory. It exercises real guest bookkeeping
without measuring the host's input and output conversion.

## Column movement

The projection consumes two f64 columns and produces one f64 column.
Copy controls move 16 bytes in and 8 bytes out per row, using preallocated
buffers. Packing includes descriptor writes and input copies. Unpacking
includes validation, allocation, copying to a Corgi result and release.

| Rows | Raw copy in | Raw copy out | Pack | Unpack | Full projection |
|---:|---:|---:|---:|---:|---:|
| 1 | 3.45 | 3.06 | 33.89 | 36.21 | 128.43 |
| 8 | 3.38 | 3.00 | 33.29 | 37.18 | 131.74 |
| 128 | 29.53 | 15.74 | 67.35 | 72.35 | 235.05 |
| 1,024 | 224.87 | 130.90 | 324.30 | 186.71 | 623.21 |
| 8,192 | 1,648.60 | 816.73 | 1,784.83 | 1,011.47 | 5,681.64 |

All values are ns per batch. The full path also acquires the worker slot,
resets fuel, invokes Wasm and manages input ownership. The columns overlap
in scope. A repeated isolated copy can have different cache behavior from
alternating loads and stores across a full call. Do not sum these columns
or attribute their residual to Wasmtime.

## Which changes helped?

Two experiments use a predetermined memory layout with a checked size,
one metered call, and no recursive descriptors. The numeric guest takes
two contiguous f64 columns and overwrites the first with its answer.
The byte-list guest takes u32 ends and bytes and writes one byte per row
immediately after the payload. Both copy the final result to Corgi.
The numeric chain computes score(score(a,b),b). The combined guest runs
both column loops in one call. It retains the second input and the first
result, avoiding an intermediate exchange.

Median ns per batch, measured directly on Corgi handles.

| Work | Rows | Generic ABI | Fixed layout | Fixed layout in one combined call |
|---|---:|---:|---:|---:|
| Score | 1 | 167 | 103 | — |
| Two scores | 1 | 342 | 218 | 113 |
| Two scores | 8 | 309 | 206 | 106 |
| Two scores | 128 | 796 | 654 | 462 |
| Two scores | 1,024 | 3,526 | 3,390 | 2,977 |
| Two scores | 8,192 | 29,466 | 29,346 | 26,893 |

A single native score took 49 ns at one row. Two separate native scores
took 111 ns. Combined Wasm reached 113 ns on that tiny input. This compares
against two separate native calls. A fused native version could also avoid
the intermediate. At 8,192 rows the two native calls took 8,118 ns, so
combining Wasm calls alone cannot recover parity. The fixed code changes
guest bookkeeping and output storage alongside descriptor handling. These
savings cannot be assigned solely to descriptor decoding.

### Prepared byte regex

The resident control repeats the ordinary guest regex kernel over previously
copied columns, still including the fuel reset, Wasm call and guest output
writes. It skips host packing, validation and result construction. Every
path was checked against native regex results on the same synthetic logs.

| Rows | Generic ABI (ns) | Fixed byte layout (ns) | Resident (ns) |
|---:|---:|---:|---:|
| 1 | 432 | 354 | 226 |
| 8 | 1,679 | 1,467 | 1,396 |
| 128 | 19,990 | 19,638 | 19,456 |
| 1,024 | 161,042 | 158,292 | 154,083 |
| 8,192 | 1,285,542 | 1,250,292 | 1,257,834 |

At 8,192 rows the resident median was within 2.2% of the generic path.
Run-to-run variation overlaps the small differences between layouts. Focus
large-batch regex work on the matcher inside Wasm. A useful follow-up is
a precompiled automaton for the static pattern, benchmarked against the
same pattern and corpus with identical byte semantics.

## Proposed integration

1. Keep one cached typed invocation per column batch with per-worker
   instances. Avoid a host callback per element. A cached pointer into
   linear memory must never survive guest memory growth.
2. At bind time negotiate an optional fixed ABI for common signatures.
   Precompute the capacities and result offsets from validated sizes.
   For byte lists, guard the physical byte lane at runtime and fall back
   to the generic ABI on wide integers. Retain descriptor validation for
   arbitrary nested outputs.
3. Start composition with explicit multi-stage exports for pure functions
   in the same guest. Combine only when the intermediate has a single
   consumer, the configuration is pinned and the combined execution fits
   the memory and fuel budget. Measure before adding any planner rewrite.
   This experiment used a hand-written composition. No Corgi changes were
   required.

## Reproduce

Run `./boundary.sh` here. [Host controls](src/boundary.rs) are compiled
only for tests. The [guest probes](guest/src/boundary.rs) use a separate
build directory and Cargo feature. The live server now uses negotiated layouts where available. The
benchmark forces the generic ABI for its controls. Each run writes `boundary.csv` under `target/boundary.*`. See also
[the broader DDIR benchmarks](README.md).

Same DDIR, Corgi, Rust and Wasmtime versions as the main experiment.
Three independent release processes, each with 31 rotating rounds per
case after calibration. Tables use medians of process medians. Each CSV
p95 is the 30th ordered block average, not single-call tail latency. Rows
of zero indicate a crossing control with no host payload movement. The
resident projection there uses one preloaded row. The ordinary zero-row
adapter skips Wasm entirely. The timer excludes module loading, preparation,
input construction, graph evaluation and Timely scheduling. The benchmark
reuses a Corgi heap. The broader benchmarks time different scopes.
