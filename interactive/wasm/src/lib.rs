//! WebAssembly scalar functions for DDIR programs.
//!
//! [`load`] compiles a module with Cranelift and gives one [`Function`](interactive::lambda::Function)
//! for each function the module exports. [`register`] makes them callable, `(a, b) call name`, in
//! programs parsed afterwards. The author writes a function of one row (see `ddir-udf`); the
//! module runs it over a whole batch of columns per call.
//!
//! # The interface a module exports
//!
//! | Export | Type | Meaning |
//! |---|---|---|
//! | `memory` | memory | where lanes are passed |
//! | `ddir:alloc` | `(bytes: i32) -> i32` | room for `bytes` bytes, 8-aligned, until the next reset |
//! | `ddir:reset` | `()` | free what the last batch allocated |
//! | `ddir-type:NAME` | `() -> i32` | the address of one `(ptr, len)` pair: the text of NAME's type |
//! | `ddir:NAME` | `(rows: i32, args: i32, prepared: i32) -> i32` | NAME over `rows` rows |
//! | `ddir-prepare:NAME` | `(literals: i32) -> i32` | only if NAME takes literals: what `ddir:NAME` gets as `prepared` |
//!
//! A type is written `(int, List(byte)) -> float`, in DDIR's notation for shapes. `byte` is an
//! `int` that crosses as one byte, so `List(byte)` is text. With literals, it is
//! `(List(byte)) -> (int) -> float`. A program passes the literals first, `("a", 1) call name`.
//! `ddir-prepare:NAME` gets them as one row, once in each instance. What it returns, any 32 bits, goes to
//! the calls of `ddir:NAME` for the rows that have those literals, along with the other arguments.
//! They need not be literals in the program, but a call takes only rows that share them.
//!
//! `args`, `literals`, and the address `ddir:NAME` returns each point at an array of `(ptr: u32, len: u32)`
//! pairs, one per lane, `len` counting elements. Lanes are little-endian and naturally aligned. A column's lanes, in order:
//!
//! | Type | Lanes |
//! |---|---|
//! | `int`, `float`, `byte` | one, of `i64`, `f64` or `u8` |
//! | `()` | none |
//! | `(A, B)` | those of `A`, then those of `B` |
//! | `List(A)` | the running end of each row, as `u32`; then those of `A`, over all the elements |
//! | `{A \| B}` | the variant of each row, as `u8`; then those of `A` over its rows, and those of `B` over its rows |
//!
//! `Option(A)` is `{() | A}`, and `Result(A, B)` is `{A | B}`. This is not how corgi stores a
//! column: it narrows integers and list ends as it sees fit. The interface names only corgi's
//! shapes, so corgi may change its storage without breaking a compiled module.
//!
//! # Determinism
//!
//! Differential dataflow retracts a call's result by calling again, in a batch of other rows, on
//! another worker, much later. The answers must be identical, failures included.
//!
//! * A module may import nothing, so it has no clock, randomness or I/O.
//! * Every NaN a function returns is the one NaN `f64::NAN`. WebAssembly leaves open which NaN an
//!   operation gives, so a function should not look at the bits of one it computed.
//! * A row fails when it traps, exceeds its [`fuel`](Options::fuel) or [`memory`](Options::memory),
//!   or holds an `int` that a `byte` cannot. Whether it fails is decided by that row alone. A batch
//!   runs under the limits of a *single* row, so a batch that succeeds shows that each of its rows
//!   would. One that fails is split and run again, down to the rows that fail by themselves, each in
//!   a fresh instance.
//!
//! What is left to the author is that the function keeps no state that changes its answers. Memory
//! outlives a call: an instance is reused until something in it fails. Work that the function does
//! once and keeps counts against the first row only, so a row within that much of its limit could fail
//! in one batch and not in another. Do such work in `ddir-prepare:NAME`, which has the limits of a
//! row to itself. If it fails, so do all the rows with those literals.

mod kernel;
mod lanes;
mod types;

pub use kernel::{load, register, Failure, Options};
