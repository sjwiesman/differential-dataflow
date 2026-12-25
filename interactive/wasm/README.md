# WebAssembly functions for DDIR

Scalar functions written in any language that compiles to WebAssembly, called from DDIR lambdas, and
run over whole corgi columns by code that Cranelift compiles. This is a prototype.

```rust
ddir_udf::export! {
    pub fn jaro_winkler(a: &str, b: &str) -> f64 { strsim::jaro_winkler(a, b) }
}
```

```
let scored = pairs | map((k, (a, b)) -> (k, (a, b) call jaro_winkler));   -- an Option(float)
```

| Directory | Contents |
|---|---|
| `src` | `ddir-wasm`: load a module and register its functions. Its documentation defines the interface. |
| `udf` | `ddir-udf`: write functions in Rust. |
| `examples/udfs` | Example functions. A crate to copy. |

## Work done once

An argument that is the same for many rows, such as a pattern, a list of ids or some parameters, can
be turned once into a value that is quicker to use:

```rust
pub struct Ids(HashSet<i64>);
impl Prepare<Vec<i64>> for Ids {
    fn prepare(ids: Vec<i64>) -> Self { Ids(ids.into_iter().collect()) }
}
ddir_udf::export! {
    /// `(id, [3, 5, 8]) call one_of`
    pub fn one_of(id: i64, ids: Prepared<Ids, Vec<i64>>) -> bool { ids.0.contains(&id) }

    /// `Parsed<T>` is for any `T: FromStr`: `(text, "^a+$") call regex_match`
    pub fn regex_match(text: &str, pattern: Parsed<Regex>) -> Result<bool, String> {
        Ok(pattern.as_ref().map_err(|e| e.to_string())?.is_match(text))
    }
}
```

Each distinct argument is prepared once per instance of the module, of which there is about one per
worker, and kept across batches. It does not have to be a literal.

## Try it

```sh
rustup target add wasm32-unknown-unknown
(cd interactive/wasm/examples/udfs && cargo build --release)
DDIR_WASM=interactive/wasm/examples/udfs/target/wasm32-unknown-unknown/release/udfs.wasm \
    cargo run --release -p ddir-server --features wasm
```

An embedding program calls `ddir_wasm::register(&bytes, Options::default())` before it parses the
programs that use the functions.

## Failure

A result is an `Option`, `None` where the function traps, runs out of fuel or memory, or gets an
`int` that does not fit a `byte` argument. Which rows fail does not depend on how rows are batched,
so retractions cancel. Finding a failed row costs a millisecond or so, and one that never ends costs
its fuel about 14 times over, so return an `Option` or `Result` for failures that are expected. With
`Failure::Panic` the result is bare, and a failure stops the worker.

## Cost

Nanoseconds per row, from `cargo run --release -p ddir-wasm --example bench` on one x86-64 machine.
"Native" is the same Rust function as a host kernel.

| Function | Rows a batch | Native | Default | `fuel: None` |
|---|---|---|---|---|
| `mix`, integer arithmetic | 100 | 2.7 | 14 | 14 |
| | 10,000 | 1.7 | 3.4 | 3.2 |
| | 1,000,000 | 4.9 | 6.5 | 5.8 |
| `haversine`, over two pairs of floats | 100 | 39 | 75 | 56 |
| | 10,000 | 40 | 62 | 43 |
| | 1,000,000 | 43 | 73 | 53 |
| `jaro_winkler`, over two names | 100 | 219 | 482 | 411 |
| | 10,000 | 221 | 486 | 410 |
| | 1,000,000 | 252 | 520 | 436 |
| `regex_match`, a name and one pattern | 100 | 31 | 127 | 96 |
| | 10,000 | 30 | 103 | 75 |
| | 1,000,000 | 32 | 129 | 102 |
| the same, with 10 patterns that take turns | 10,000 | | 268 | 209 |

* A call costs one to two microseconds before its first row, which is most of the cost of a batch of a few rows.
* Counting fuel adds about 5% to `mix`, 20% to `jaro_winkler` and 45% to `haversine`. Without it (`fuel: None`), a row that never ends holds its worker.
* The first call with a pattern took 220 microseconds, and the next 9. The regex takes 22 to compile natively.
* Each batch is copied into the module's memory and its results out of it.

## Limits

* A module may import nothing, WASI included.
* The server loads modules only when it starts, with the default options.
* Nothing checks that a function is pure. One that keeps state between rows can give answers that do
  not cancel.
* Wasmtime is held at 36, a long-term support release, by the workspace's Rust version.
