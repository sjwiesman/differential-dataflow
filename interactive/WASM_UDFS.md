# Proposal for scalar Wasm UDFs in DDIR

[The runnable spike and measurements](bench/wasm/README.md) use upstream
`master-next` at `a08385c5` and its Corgi revision `ade1df0e`. The experiment
supports live stdin uploads and columnar calls in a standalone driver.
See the [quick start](bench/wasm/README.md#build-and-check) and [SDK](bench/wasm/sdk/README.md).
The measurements miss the kernel throughput goal. The sections below
describe the proposed production interface, including features beyond
the experiment.

**Proposal.** Load a module into a running server. Import any of its
typed scalar functions into a DDP program and use the existing `call`
expression. One function maps one logical argument tuple to one result.
The execution interface takes whole columns. Every function uses the same
adapter, including functions that return variable-length or nested values.

No new dataflow operator, Corgi opcode or Corgi dependency on Wasmtime
is needed. Use the public host kernel API on the [tested revisions](bench/wasm/Cargo.toml).
Make performance a measured condition for rollout.

## Load once, import from many programs

Here is a proposed session. The upload is a header followed by the exact
contents of the client's local `tools.wasm`. The byte count is illustrative.
Wait for the upload's `ok` before submitting a dependent load.

```text
u1 load-wasm tools_v1 frame 48216
<48216 binary bytes>
u1 ok tools_v1 sha256=<digest> functions=4
u2 describe-wasm tools_v1
u2 data score(float, float) -> float
u2 data bounds(List(int)) -> Option((int, int))
u2 data tokenize(List(int)) -> List(List(int))
u2 data matches[pattern: List(int)](List(int)) -> Result(int, int)
u2 ok
```

A program chooses exports and local names. Everything after the import
declarations uses today's [lambda language](LANGUAGE.md#lambdas).

```text
q1 load reporting begin
import wasm tools_v1::score as score;
import wasm tools_v1::bounds as bounds;
import wasm tools_v1::tokenize as words;
import wasm tools_v1::matches("connection.*timeout") as timeout;

let samples = input 0 : (int, (float, float, List(int)));
let logs = input 1 : (int, List(int));

output "metrics" = samples | map((id, (x, y, xs)) ->
    (id, ((x, y) call score, xs call bounds)));
output "terms" = logs | map((id, text) -> (id, text call words));
output "checks" = logs | map((id, text) -> (id, text call timeout));
reporting end-load
```

The catalog is process-wide and in memory. A module survives disconnects
and program drops. A server restart requires reloading it. A program only
sees the exports it explicitly imports. The module name belongs to the
server catalog. The local alias belongs to the program. A second program
can bind a different pattern under the same alias.

| Proposed command | Contract |
| --- | --- |
| `load-wasm NAME frame N` | Upload N raw Wasm bytes. Return the digest after successful publication. Repeating the same name and digest succeeds. A conflicting digest fails. |
| `list-wasm` | List names, digests, ABI versions and programs using each module. |
| `describe-wasm NAME` | Show exported functions, static parameters and input and output shapes. |
| `drop-wasm NAME` | Refuse while installed programs hold the name. Otherwise remove it and release compiled code after outstanding references drain. |

**Upgrade without a restart.** Upload `tools_v2` alongside `tools_v1`.
A new program can use v2 immediately. A deletion in `reporting` must
still run v1 to cancel exactly what v1 inserted. Drop `reporting` and
any other users before dropping v1. Never replace a live implementation
under its installed calls. Printed programs pin the digest explicitly,
e.g. `import wasm tools_v1@"<sha256>"::score as score;`.

### How the running server admits a module

1. Extend [the frame parser](server/src/cmd.rs) and [transport readers](server/src/main.rs).
   Reuse the existing byte-count framing for stdin and TCP. On WebSocket
   send one binary message containing the header line and payload. Use a
   distinct frame kind so module bytes never enter the Corgi feed decoder
   or get sharded as updates. Reject grouped uploads. Bound the upload
   before allocation, drain a refused frame or close the connection, and
   reject truncated frames. Start with a configurable 16 MiB module cap.
2. Validate the manifest and module and compile off Timely workers on a
   bounded pool. Maintain session command order. Accept raw Wasm only.
   No server file paths or precompiled machine code in the protocol.
   Deduplicate compilation by digest and engine settings. A failed
   upload leaves no visible entry.
3. Submit a pending-module ticket through the [ordered control stream](server/src/loop_.rs).
   Worker 0 decides name conflicts and publishes the shared compiled module
   at that command's position. An `ok` means any session can now resolve
   the module. Competing uploads are ordered at publication. Compilation
   runs independently of previously installed dataflows.
4. Program preparation snapshots the referenced modules. At ordered
   admission, recheck the name/digest pairs and acquire their references
   atomically with respect to catalog drops. Reject a stale load. Carry
   the pinned references through worker installation and teardown. Release
   staging entries on rejection, cancellation or last claim. A disconnect
   after publication leaves the module loaded.

V1 targets the current single-process worker group. Enable upload and
removal only for operator-authorized sessions. For a first dedicated
deployment, use stdin for administration or an explicitly enabled trusted
listener. Do not expose code loading by default on an unauthenticated
network listener. Ordinary clients can use admitted functions.

## The scalar contract

For a function `f` and argument columns `A₁…Aₖ` of length N, the guest
returns a column B of length N satisfying

```text
B[i] = f(A₁[i], …, Aₖ[i])
```

This must hold under any partition, permutation, repetition, worker count
and prior invocation history. The result may itself be a tuple, a list
of any length, or a variant with a payload. A list result is one scalar
value. Only an explicit DDIR `flatmap` expands it into updates. A function
may aggregate the elements of one list argument. It cannot aggregate
across the rows of a batch. Times and diffs stay with DDIR unless passed
explicitly as data.

Support every concrete [DDIR shape](LANGUAGE.md#shapes) on either side
of a signature, including nested products, lists, sums, unit, signed
64-bit integers and 64-bit floats. Option and Result use ordinary sum
lanes. Functions choose their own result types. There is no implicit null,
error wrapper, string encoding or predicate convention in the ABI.
A filter consumes an integer, with nonzero meaning true.

| Logical argument list | DDP expression | Corgi host input |
| --- | --- | --- |
| None | `() call version` | Unit carrying N rows |
| One scalar | `x call abs` | Product of one field |
| One pair | `pair call swap` | Product containing one product |
| Two arguments | `(x, y) call score` | Product of two fields |

### Module manifest and binding

Require a single UTF-8 JSON custom section named `ddir.scalar.v1`. The
guest SDK generates it from typed declarations. The following example
uses the proposed public shape names. For the current driver, see the
[working manifest](bench/wasm/guest/manifest.json), which uses Corgi's
serialized shapes, positional parameters and an integer regex result.

```json
{
  "functions": [
    {"id": 0, "name": "score", "params": [], "args": ["float", "float"], "result": "float"},
    {"id": 1, "name": "bounds", "params": [], "args": [{"list": "int"}],
     "result": {"sum": ["unit", {"prod": ["int", "int"]}]}},
    {"id": 2, "name": "tokenize", "params": [], "args": [{"list": "int"}],
     "result": {"list": {"list": "int"}}},
    {"id": 3, "name": "matches", "params": [{"name": "pattern", "shape": {"list": "int"}}],
     "args": [{"list": "int"}], "result": {"sum": ["int", "int"]}}
  ]
}
```

Reject duplicate IDs or names, invalid identifiers, open shapes, empty
products, sums outside 1–256 lanes and excessive shape depth or node
counts. A sum's lane order is significant. Check concrete signatures
before optimization, even for unused calls. Bind each import to a
[`HostKernel`](https://github.com/frankmcsherry/WIP/blob/ade1df0e4c46c9b06b3aa2cb4bb9a07ededfec7e/corgi/src/ops/host.rs)
through [`function_word`](src/lambda.rs#L594) in the program's
[lambda scope](src/parse/pipe.rs). No global registration per query.

`params` are optional typed installation constants. Check literal arguments
against these shapes, encode one row and run `prepare` once per worker
and distinct binding. In the import syntax, JSON-escaped string literals
denote UTF-8 bytes. The pattern in the example is compiled here. Prepared arguments stay
fixed for the lifetime of the binding. Intern identical bindings
within a program by module digest, ABI, function ID and canonical parameter
values. Reuse one kernel `Arc` so Corgi can eliminate repeated calls.

## One ABI for every scalar function

Use core wasm32 with SIMD128. One private linear memory and three typed
exports cover every function in a module. A prepared instance serves
one binding. All arguments and return codes below are Wasm i32 values.
Offsets and lengths are interpreted as unsigned.

| Export | Operation |
| --- | --- |
| `reserve(bytes) -> base` | Reserve a 16-byte-aligned host exchange area. Zero means failure. Reuse until capacity must grow. |
| `prepare(id, params) -> status` | Select the function and consume its one-row parameter product. Copy persistent state out of the exchange area. |
| `eval(rows, input, output) -> status` | Read the argument product and fill the declared output descriptor table. One invocation per nonempty chunk. |

The manifest fixes the full tree of each product and result. Compile a
layout for each signature once, with one descriptor per shape node in
preorder. `params`, `input` and `output` are absolute byte offsets to these
tables. Each descriptor is four little-endian u32s
`[count, encoding, buffer_offset, buffer_bytes]`. Child positions follow
from the signature, so guests cannot redefine types or supply recursive
pointers. Align payloads to 16 bytes. Absent buffers use zero offset and
length. Shape and arity never need to be serialized per row.

| Node | Encoding | Payload and checks |
| --- | --- | --- |
| Unit | 0 | Count only |
| Int | 1 or 2 | N signed i64s or N unsigned bytes representing 0…255 |
| Float | 3 | N IEEE f64s |
| Product | 4 | No payload. Every child has N rows |
| List | 5 | N monotone u32 exclusive ends, last equal to child count, zero children for an empty column |
| Sum | 6 | N byte tags indexing the declared lanes. Each child contains its tag's payloads in occurrence order. Its count equals that tag's frequency |

Encoding is physical. Both integer encodings have identical semantics.
The SDK dispatches on width outside the inner loop. For a mixed column
that includes 300, even elements that fit in a byte retain their logical
values. A function requiring bytes defines how to handle non-byte values
per row. A guest must never change an answer because a neighbor changed
the physical encoding. Preserve input float bits and signed zeros. Define
computed NaNs canonically and use the same convention in native controls.

### What the UDF author implements

The [Rust SDK spike](bench/wasm/sdk/README.md) generates the manifest,
Wasm entry points and typed column adapters. Both styles below export
the same logical signature and use the negotiated binary float layout.
The scalar adapter loops over the columns inside Wasm. The vector
function can reuse the guest's private copy of the first column.

```rust
#[ddir_udf::module]
mod metrics {
    #[scalar]
    fn score(x: f64, y: f64) -> f64 {
        0.7 * x + 0.3 * y
    }

    #[vector(in_place)]
    fn score_batch(x: &mut [f64], y: &[f64]) {
        for (a, b) in x.iter_mut().zip(y) {
            *a = score(*a, *b);
        }
    }
}
```

See the [example plugin](bench/wasm/sdk-example/src/lib.rs) for
separate output slices, prepared regexes, optional results and nested
lists. The following builder contract describes the production target.

A fixed-width output gets a writable slice. For variable output the SDK
offers append-only builders per column, with operations to append a
primitive span, close a list and select a sum lane. The builder reuses
guest scratch across calls. No per-row objects, per-element foreign
callbacks or per-row allocations in the adapter. The SDK can inline a
pure scalar expression into a loop over typed slices. SIMD depends on
the kernel and generated code. Check generated vector instructions for
numeric examples and compare SIMD-enabled and disabled builds.

For example, tokenizing three rows into `[["a","bc"], [], ["d"]]`
produces the following three buffers in a single call.

```text
List(List(int))  count 3    ends  [2, 2, 3]
     List(int)   count 3    ends  [1, 3, 4]
          int    count 4    bytes [97, 98, 99, 100]
```

The empty middle row still has an output. For bounds over
`[[2,8], [], [-5]]`, the result instead has tags `[1,0,1]`, one unit
in lane 0 and two columns `[2,-5]` and `[8,-5]` in lane 1. Both examples
use the same host code.

### Memory, batching and validation

* Start with at most 8,192 top-level rows and a 1 MiB input payload target.
  Split only between logical rows. Rebase list ends and slice compact
  lanes by tag counts at every depth. A larger single row can run alone
  within the instance limit. Never wait to fill a batch. A singleton
  retraction runs immediately. Corgi handles zero rows from the signature.
* Place input buffers and both descriptor tables in the exchange area.
  Write directly into guest memory. Release the borrow before calling
  Wasm and reacquire it afterward. The SDK owns output payloads until
  the next guest call. It may grow buffers while evaluating. Copy results
  into owned Corgi columns before reusing the instance. See
  [Wasmtime linear memory](https://docs.wasmtime.dev/api/wasmtime/struct.Memory.html).
* Status 0 means success. Reserve status 1 during evaluation for an
  explicit SDK output-capacity refusal with no committed result. Split
  and retry a smaller batch only on that signal. A single value that
  cannot fit is a resource fault. Trap, fuel exhaustion, malformed output
  and other nonzero statuses fail execution. Never truncate a value or
  return a different logical answer on a retry.
* Validate the whole result before exposing it. Check root count, encoding
  against shape, checked offset and length arithmetic, alignment, memory
  bounds, ends, tags and child counts. Cap total decoded bytes and nested
  element counts, including unit rows and repeated references. Append
  validated chunks in order, adjusting ends and concatenating each lane
  independently. No guest pointer or partial result escapes the call.
* Each ordinary function is total on data. Recoverable failures such as
  malformed text go into a declared sum if the author wants to report them.
  Invalid installation constants fail `prepare` before rendering.

## Corgi and DDIR responsibilities

**No Corgi changes for the first experiment.** The current
[heap API](https://github.com/frankmcsherry/WIP/blob/ade1df0e4c46c9b06b3aa2cb4bb9a07ededfec7e/corgi/src/batch.rs)
can represent the entire interface. Use `field_of`, `ints`, `floats` and
`split_list`. For sum input, wrap the whole sum column in one list, run
a cached Corgi `unweave` graph and unpack its tag and lane lists. This
restores occurrence order after a selection. Build results with `unit`,
`i64`, `u8`, `f64`, `prod`, `list_from_ends` and `sum_from_tags`.
Consume or release every input handle once. This baseline can allocate
temporary columns. It never converts the batch into rows.

Measure widening, copying of list ends, sum unpacking and selection
materialization separately. [Corgi #215](https://github.com/frankmcsherry/WIP/pull/215)
exposes physical integer lanes on the revision used by this experiment.
Use the lane base when decoding offsets. Only a zero-base byte lane can
be copied directly as bytes. If measurements
justify more work, propose general borrowed list and sum views upstream.
Keep all Wasm types, module management and ABI conversion outside Corgi.

**DDIR owns the binding.** Carry the local import table through
[printing](src/lambda/print.rs), [canonicalization](src/passes/canonical.rs)
and [reducer rewrites](src/reducers.rs). Require exact graph checks for
guest calls. Skip sampled evaluation and [synthetic-row probes](src/passes/reduce_demand.rs)
on graphs containing guests, including nested bodies. Planning and typing
must not execute the data kernel.

During [program preparation](server/src/cmd.rs), create a
[store and instance](https://docs.wasmtime.dev/api/wasmtime/struct.Store.html)
per worker per distinct binding, off the worker threads. Admit an install
only after all instances prepare successfully. [Lambda serialization](src/lambda.rs)
currently loses resolved graphs. Send an ordered ticket for a process-local
prepared program instead. Each worker takes its own instances and a clone
of the bound graph. Associate kernel IDs with worker-local slots. No
global lock or function lookup by name in the batch loop. Release slots
on rollback or [program teardown](src/server/mod.rs). Multi-process
execution would need explicit artifact distribution and graph rebinding.

## Execution limits

Start with reviewed modules on a dedicated server. Reject host imports,
shared memory, threads and relaxed SIMD. Bound validation, compilation,
pending uploads, compiled code, live instances and total memory. Start
with 32 MiB per instance. Meter preparation and evaluation independently.
Include metering in benchmarks. Follow
[Wasmtime's determinism guidance](https://docs.wasmtime.dev/examples-deterministic-wasm-execution.html).
A sandbox cannot enforce independence between rows of the same column.
Caches may change cost only. Test every module under different partitions,
permutations and prior call histories.

The [shared server](src/server/mod.rs) has no per-program failure
isolation. For the dedicated experiment a runtime fault reports the
binding, digest, worker and batch sizes and stops the process. Already
delivered updates cannot be rolled back. Shared deployment requires a
fallible host-call path and coordinated failure of affected dataflows,
dependent reads and tails across workers. No silent empty batch, default
value or progress past a fault.

## What would demonstrate built-in performance?

Benchmark the same functions as native Corgi host kernels and Wasm
kernels. Where equivalent built-ins exist, measure those too. Include
packing, guest execution, validation and Corgi result construction.
Report kernel and end-to-end results separately.

| Workload | Question |
| --- | --- |
| Integer identity and two-float score | How much do calls and memory traffic cost for cheap functions? |
| Dot product of two lists | Can compute-heavy numeric kernels use SIMD effectively? |
| Bounds returning an optional pair | What do tags and compact lane construction cost? |
| Tokenization returning nested lists | Can output grow without per-row allocation or a second evaluation? |
| Prepared regex and dynamic-pattern regex | What does specialization save for early rejects and full scans? |
| A chain of two UDFs | How much does bringing an intermediate back to Corgi cost? |

For 8,192 pairs of floats the score function transfers 128 KiB in and
64 KiB out before descriptors. A native function can borrow both inputs.
Batching amortizes dispatch, while these copies scale with row count.
Time a transfer-only guest, a resident-data guest and the full adapter.
At 90% of native throughput the extra time budget is `native_time / 9`.
Use this comparison to identify which costs must move.

* **Proposed target per workload.** At least 90% of native warm throughput
  at 1,024 and 8,192 rows, and p95 latency within 10% of native for small
  updates and install/read/drop requests. Include 1, 32 and 65,536 rows,
  one and four workers, selected columns, retractions and nested maps.
  Measure cold upload/compile, warm binding, guest calls, transferred bytes,
  allocations, peak memory and latency separately. Report paired confidence
  intervals and every miss. A fast regex does not establish numeric parity.
* **If transfers dominate**, first remove avoidable widening and redundant
  copies. For chains, measure keeping single-use intermediates inside one
  guest when the module exports the composed function. If a cheap function
  still misses, record the gap. A separately registered native kernel is
  a useful alternative for that function and cannot count as a Wasm pass.
* **Correctness gates.** Compare exact result columns and consolidated
  updates across batch partitions, worker counts and optimizer settings.
  Exercise zero arguments, tuple arguments, empty and nested lists, all
  sum lanes, wide integers, float edge cases, malformed descriptors and
  capacity retries. Assert zero data calls during typing and no per-row
  boundary crossing for a batch that fits.
* **Live server gates.** Keep a tail open during upload. Race equal and
  conflicting uploads, failed compilation, disconnects, install and drop.
  Check that successful registration is visible from another session,
  failed preparation leaks no slots, in-use removal fails, and an old
  program retracts correctly after a new version loads.

## Remaining work

The experiment demonstrates the adapter, single-client module lifecycle
and Rust SDK. Before integrating uploads into `ddir-server`, implement
scoped parser bindings and coordinated installation and failure handling.
Repeat the performance matrix on representative workloads, including
mixed-width integer lists and updates with small batches.
