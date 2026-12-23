# Mutation testing DDP programs

`ddir-mutate` edits one operator at a time in a DDP program. Run the
same tests against the original and each edited program. A surviving
mutant suggests a missing input, a weak assertion, or an edit that has
no observable effect. Check the surviving edits before adding tests.

## Try it

Run from the differential-dataflow workspace root. The CLI only needs
Rust.

```sh
cargo build -p ddir-mutate
example=interactive/mutate/example
target/debug/ddir-mutate list --validate "$example/keep.ddp"
```

The example keeps distinct rows with positive values.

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
