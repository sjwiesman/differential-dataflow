# Borrowing a Wasm result for its next consumer

**Use the direct path for a single immediate comparison. Keep the general
borrowed graph opt-in.** With one input row, a score followed by a threshold
took 293 ns using a direct comparison on guest memory, 396 ns with the
ordinary graph and 573 ns with a separate Corgi heap borrowing the guest
column. Creating that heap and importing a float frame costs more than
copying a small column. At 8,192 rows the direct score path saved 8.8%
in kernel time and 3.2% in DDIR. Regex at that size was effectively unchanged.

## Try it

From this directory, run `./run.sh --borrow`. This builds the normal guest,
runs the tests and writes three independent release runs of both suites
under `target/measurements.*`. After the build, the two benchmarks can also
be run separately with `target/release/bench --borrow` and
`target/release/bench --borrow --server`.

The live stdin driver accepts an optional `then` expression on an import.
Use the [upload example](README.md#import-into-a-running-server) to load
`tools_v1`. One example program follows.

```text
q1 load logs begin
import wasm tools_v1::matches("^cat$") then "(input,0) eq" as miss;
let rows = input 0 : (int, List(int));
output "out" = rows | map((k,x) -> (k,x call miss));
logs end-load
q2 feed logs 0 1 val=list(99,97,116)
q3 seal logs 1
q4 peek logs::out
```

The result for key 1 is 0. The quoted Corgi expression is compiled at
binding, with the Wasm result as `input`. The result of the expression
must be an integer or float leaf. The syntax is specific to the spike.
Ordinary imports and DDP expressions still work as before. Automatic
discovery of a suitable consumer in a larger graph remains future work.

## What gets copied

1. The host still packs existing input columns into the guest's negotiated
   exchange area. One metered call runs per chunk of up to 8,192 rows.
2. The host reacquires the memory slice after the call, holding the
   worker's exclusive instance borrow. The [consumer](src/consume.rs)
   reads that slice before the guest can run again. An immediate comparison
   produces the final owned mask in one pass. It handles all six comparison
   operators using Corgi's total order for floats.
3. For other expressions the adapter creates a temporary Corgi heap.
   `Heap::borrow_ints` borrows a byte mask. For `f64_frame_v1` the two inputs
   start at offsets 32 and 65,568 relative to the exchange area. The guest
   overwrites its first private input. The host supplies a 32-byte CORGIAR2
   header in the reserved prefix, then imports an aligned dense float frame
   with `ValidatedValue::load`. Both imports check pointer identity. This
   frame encoding is tied to the pinned Corgi version.
4. Only an owned final column can leave the temporary heap. This also
   applies when the expression returns its input unchanged. A saved result
   may be retained in a trace while later calls reuse the guest memory.
   Wide integers, unsupported layouts and oversized byte payloads can use
   the generic owned path. A trap never retries an evaluation.

No change to upstream Corgi or DDIR is required for these explicit
bindings. A public float-slice constructor analogous to `borrow_ints`
would remove the frame dependency. A scoped evaluator able to move
newly owned results into the parent heap would also avoid the last
materialization in the general case.

## Controlled comparison

Kernel measurements use the [compiled graph harness](src/bin/bench/borrow.rs).
The score and projection cases compare the returned float to 0.5 using
`gt`. The structured regex case checks its mask against zero using `eq`.
All paths return the same owned mask. Times include heap creation,
input import, packing, fuel reset, Wasm, downstream computation and release.

| CSV path | Treatment |
|---|---|
| ordinary | Existing negotiated Wasm kernel followed by a separate comparison node in one Corgi graph |
| copy | Explicit binding, copy the intermediate, then evaluate the compiled expression in the caller heap |
| borrow | Explicit binding, evaluate the compiled expression in a temporary heap borrowing the intermediate |
| copy_direct | Copy the intermediate and run the specialized comparison |
| direct | Run the same specialized comparison directly on the guest slice |

The four explicit paths use the same layout for each workload. Compare
`copy_direct` with `direct` to isolate the effect of avoiding the intermediate
allocation, copy and release for the same comparison implementation.
Compare `ordinary` with `direct` for the overall change to the call site.

Median **ns per batch** from three processes.

| Workload | Rows | Ordinary | Copy | Borrow | Copy direct | Direct |
|---|---:|---:|---:|---:|---:|---:|
| Projection | 1 | 399 | 486 | 580 | 396 | 294 |
| Projection | 8,192 | 7,910 | 7,992 | 7,053 | 7,633 | 6,070 |
| Score | 1 | 396 | 501 | 573 | 390 | 293 |
| Score | 128 | 724 | 820 | 837 | 697 | 527 |
| Score | 1,024 | 2,348 | 2,440 | 2,408 | 2,289 | 1,975 |
| Score | 8,192 | 17,650 | 17,634 | 17,397 | 17,613 | 16,093 |
| Regex | 1 | 674 | 773 | 744 | 666 | 552 |
| Regex | 128 | 20,345 | 20,426 | 20,383 | 20,316 | 20,270 |
| Regex | 1,024 | 164,761 | 163,250 | 163,031 | 163,938 | 163,802 |
| Regex | 8,192 | 1,271,250 | 1,274,375 | 1,277,000 | 1,277,875 | 1,271,292 |

At one row, avoiding the intermediate in the direct path saves about
97 ns for score and 114 ns for regex. At 8,192 rows the score avoids a
64 KiB intermediate copy, while the regex saves only an 8 KiB mask copy
and spends nearly all its time matching. The projection control reads
two floats and returns the first without arithmetic.

### DDIR updates

Server measurements use one worker. Times are
median **µs per insert and matching retraction together**, including one
seal and wait for the output probe after each feed. Inputs were prebuilt.
Program installation, snapshots, transport and trimming are outside the timer.

| Workload | Rows per feed | Ordinary | Copy | Borrow | Copy direct | Direct |
|---|---:|---:|---:|---:|---:|---:|
| Score | 1 | 26.04 | 25.71 | 25.96 | 25.04 | 24.83 |
| Score | 1,024 | 43.63 | 43.21 | 43.33 | 42.79 | 42.29 |
| Score | 8,192 | 217.08 | 216.96 | 212.79 | 216.33 | 210.13 |
| Regex | 1 | 25.54 | 25.33 | 25.46 | 24.75 | 24.63 |
| Regex | 1,024 | 359.79 | 359.46 | 360.13 | 359.83 | 358.63 |
| Regex | 8,192 | 2,755.63 | 2,754.50 | 2,776.79 | 2,776.29 | 2,760.96 |

The score improvement at 8,192 rows ranged from 1.0% to 3.8% over the
three runs. Regex ranged from a 0.2% slowdown to a 0.3% speedup.
Each measured pair made exactly two Wasm calls. The borrowed paths also
verified two borrowed results per pair, with zero on the controls.

### Verification and limits

The kernel suite compares complete published columns before timing,
including an uneven 16,385-row input split into three calls. The server
suite compares snapshots after insertion and checks for an empty snapshot
after retraction. Tests also cover one and four workers, live upgrades,
wide integer fallback, signed zero, NaNs, the identity expression and
retained results after subsequent calls.

Same [host and revisions](README.md) as the main experiment.
Guest SHA-256 was `bb7f045ffed7d1cb6360e16e2d8dde160e2cf346b374efb12cd03293fe9bbc30`.
Tables use the median of three process medians. Each process rotates
path order for 31 measured rounds, after calibration for the kernel or
five warmup pairs for the server. Kernel p95 is the 30th ordered block
average. CSV throughput percentages and intervals use paired ratios
as in the main experiment. Latency savings above use ratios of table
medians. The synthetic workloads do not establish native parity.
