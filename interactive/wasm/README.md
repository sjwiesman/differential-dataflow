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

## Literals

To compile a regex or build a table once and not for every row, write a function that returns a
function. The outer one takes the literals:

```rust
ddir_udf::export! {
    pub fn regex_match(pattern: &str) -> impl Fn(&str) -> bool {
        let regex = Regex::new(pattern).unwrap();
        move |text| regex.is_match(text)
    }
}
```

```
let orders = lines | filter((_, l) -> ("^order-", l) call regex_match match (None (_ -> 0), Some (m -> m)));
```

The outer function runs about once per worker for each literal. If it fails, so do all the rows.
The argument may vary, but each change from one row to the next starts a new call, of about half a
microsecond.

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
| `regex_match`, a literal pattern and a name | 100 | 31 | 85 | 78 |
| | 10,000 | 30 | 61 | 54 |
| | 1,000,000 | 32 | 71 | 64 |
| the same, with a pattern that changes at every row | 10,000 | | 630 | 574 |

* A call costs one to two microseconds before its first row, which is most of the cost of a batch of a few rows.
* Counting fuel adds about 5% to `mix`, 20% to `jaro_winkler` and 45% to `haversine`. Without it (`fuel: None`), a row that never ends holds its worker.
* The first call with a pattern took 270 microseconds, and the next 11. The regex takes 20 to compile natively.
* Each batch is copied into the module's memory and its results out of it.

## Limits

* A module may import nothing, WASI included.
* The server loads modules only when it starts, with the default options.
* Nothing checks that a function is pure. One that keeps state between rows can give answers that do
  not cancel.
* Wasmtime is held at 36, a long-term support release, by the workspace's Rust version.
