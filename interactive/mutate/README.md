# Mutation testing DDP programs

`ddir-mutate` edits one operator at a time in a DDP program. Run the
same tests against the original and each edited program. A surviving
mutant suggests a missing input, a weak assertion, or an edit that has
no observable effect. Check the surviving edits before adding tests.

## Try it

Run from the differential-dataflow workspace root. The CLI only needs
Rust. The optional test runner uses Python 3.10+ on POSIX.

```sh
cargo build -p ddir-mutate -p ddir-server
example=interactive/mutate/example
target/debug/ddir-mutate list --validate "$example/keep.ddp"
python3 interactive/mutate/run.py "$example/keep.ddp" "$example/tests.json" --coverage
```

The example keeps distinct rows with positive values. The boundary test
feeds zero and catches a deleted filter or a change from `gt` to `ge`.
The duplicates test feeds a row twice and catches a deleted `distinct`.
Expect three killed mutants. Remove the boundary entry from a copy of
the manifest to see two survivors.

## Choose a scope

Start with a single binding. Expand to its feedback cycle when a change
involves several collections. Use release builds for large programs.
Each selected mutant requires a fresh plan.

```sh
tool=target/debug/ddir-mutate
$tool list --binding output::kept --operators comparison "$example/keep.ddp"
$tool list --changed-since HEAD --scope scc program.ddp
$tool list --function decide --operators membership,retraction program.ddp
$tool list --json --validate program.ddp
$tool emit --id 88527bcff33a9127-1 "$example/keep.ddp" > mutant.ddp
$tool prepare --out new-directory program.ddp > catalog.jsonl
```

* Supply a single self-contained program with scalar root time and
  typed inputs. The planner uses its default passes and no external
  trace providers. For generated programs, assemble the source first.
* Select all bindings (default), an exact `--binding` path, a
  `--function` or scope prefix, or `--changed-since REV`. Paths include
  enclosing functions and loops, e.g. `decide::rounds::holding`.
  Quoted exports use `output::NAME`. Named outputs use the binding name.
  Git selection compares the working file with REV. Untracked files,
  deletion-only hunks and changes to declarations outside bindings
  can widen selection to the entire file.
* `--scope binding` keeps the selection. `scc` adds bindings mutually
  reachable from each seed. `neighbors` adds direct inputs and consumers.
  These are source dependencies before optimization. A call depends on
  its arguments and the function body. A mutation in a shared function
  affects all calls. The graph does not specialize individual calls.
* `--operators` restricts candidate families. Choose a comma-separated list.

| Family | Edit |
| --- | --- |
| comparison | Swap gt/ge, lt/le, or eq/ne |
| arithmetic | Swap add/sub or change mul to add |
| boolean | Swap all/any |
| distinct, filter | Drop the named stage |
| retraction | Drop negate or flip a collection + or - |
| contribution | Drop a concatenated or subtracted operand |
| membership | Swap positive and negative membership in a fragment |
| time | Drop delay or flip half_join strictness |
| reduction | Change sum to count or min to distinct |

The pipe parser records original byte ranges. Within scalar bodies the
scanner targets postfix words following a closing parenthesis and skips
comments and quoted text. It does not enumerate every scalar graph node.
IDs use the binding path, family, old and new text, and occurrence among
identical edits. Inserting unrelated lines leaves IDs stable. Reordering
identical sites or changing the edited text can change them.

`list` reports candidates. `--json` prints one JSON object per line
with one-based line and character column and a zero-based half-open byte
span. `emit` prints a single raw edit, even if invalid. `list --validate`
and `prepare` reject invalid plans and interface changes, mark matches
with the baseline's final plan as `unchanged`, and mark repeated plans
as `duplicate` when DDP emission finds a match and the planner confirms it.
Other candidates are `ready`. Comparisons are structural and can miss
semantically equivalent edits. `prepare` creates a fresh directory and
writes only ready mutants as ID.ddp.

## Connect your tests

Supply a trusted JSON object mapping each test name to an argument array.
See [the example manifest](example/tests.json) and [adapter](example/check.py).
Commands start in the runner's working directory without a shell. Each must
load the file named by **DDIR_PROGRAM** (an absolute path), start with clean
state and exit with 0 for success, 1 for an assertion failure or 2+ for a
harness error. Translate infrastructure failures in your adapter so they
cannot count as kills. Use isolated test data and no production side effects.

`run.py` first requires every test to pass against the original. It accepts
the same scope and operator filters, plus these options.

* `--coverage` runs a second baseline with native inspect stages. Forward
  server stderr to the test's stderr. The runner uses binding hits to
  prioritize tests. Empty results can produce no hits, so every remaining
  test still runs until the first failure. Inspect prints row contents to
  stderr. The runner only reports matching test names. Use small fixtures.
* `--history FILE` remembers the last killing test per ID and prioritizes
  it on subsequent runs. Every mutant is retested. Ties favor faster tests.
* `--jobs N` runs independent mutants concurrently (default 1). Give each
  test private ports and scratch space. `--timeout SECONDS` limits each test
  including its server process group (default 30). Timeouts and harness
  errors end that mutant's run as inconclusive.
* `--tool PATH` chooses the binary. The example adapter also accepts
  `DDIR_SERVER` for the path to the server binary.

The runner prints JSON Lines on stdout and a summary on stderr. Exit 0
means no survivors or execution errors, including an empty selection.
Exit 1 indicates survivors. Exit 2 indicates an inconclusive run or setup
failure. Inspect counts and reproduce individual edits with `emit`.

Run the CLI and runner tests with `cargo test -p ddir-mutate` and
`python3 interactive/mutate/test_run.py` after building the debug binaries.
