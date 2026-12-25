//! Write scalar functions for DDIR programs in Rust.
//!
//! ```
//! ddir_udf::export! {
//!     /// `(name, 3) call initials`
//!     fn initials(name: &str, most: i64) -> String {
//!         name.split(' ').filter_map(|word| word.chars().next()).take(most as usize).collect()
//!     }
//! }
//! assert_eq!(initials("ada king lovelace", 2), "ak");
//! ```
//!
//! Build a `cdylib` for `wasm32-unknown-unknown`. Elsewhere [`export!`] gives just the functions, to
//! test as usual. In WebAssembly it also exports each as a loop over a batch of columns, into
//! which the compiler can inline and vectorize the function.
//!
//! | Rust | DDIR | |
//! |---|---|---|
//! | `i64` | `int` | |
//! | `u8`, `bool` | `int` | an argument past the type fails its row |
//! | `f64` | `float` | |
//! | `&str`, `String` | `List(int)` of bytes | an argument that is not UTF-8 fails its row |
//! | `&[u8]`, `&[i64]`, `&[f64]` | `List` | an argument, borrowed from the column |
//! | `Vec<T>` | `List` | |
//! | `()`, `(A, B)` | a tuple | up to eight fields |
//! | `Option<T>`, `Result<T, E>` | the same | |
//!
//! # Literals
//!
//! For work to do once and not for every row, such as compiling a regex, write a function that
//! returns a function. The outer one takes the arguments that are literals in the program, and the
//! inner one takes the rest:
//!
//! ```
//! ddir_udf::export! {
//!     /// `([3, 5, 8], id) call one_of`
//!     fn one_of(ids: &[i64]) -> impl Fn(i64) -> bool {
//!         let ids: std::collections::HashSet<i64> = ids.iter().copied().collect();
//!         move |id| ids.contains(&id)
//!     }
//! }
//! assert!(one_of(&[3, 5, 8])(5));
//! ```
//!
//! The outer function runs about once per worker for each literal. If it panics, so do all the rows.
//! The argument may vary, but each change from one row to the next starts a new call, of about half a
//! microsecond.
//!
//! # Rules
//!
//! A panic fails the row it happens in, slowly: return an `Option` or `Result` for failures that
//! are expected. The same arguments must always give the same result, so a function may not
//! let state it keeps between rows, such as a cache, change an answer.

#[doc(hidden)]
pub mod column;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod export;

/// Define functions that DDIR programs can call. See the [crate] for the types they may use.
#[macro_export]
macro_rules! export {
    () => {};
    // A function of literals, which returns a function of rows.
    ($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> impl Fn($($row:ty),* $(,)?) -> $ret:ty $body:block $($rest:tt)*) => {
        $(#[$attr])* $vis fn $name($($arg: $ty),*) -> impl 'static + Fn($($row),*) -> $ret $body

        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::{column::{Apply, Arg, Ret}, export::{self, Lane}};
            #[export_name = concat!("ddir-type:", stringify!($name))]
            extern "C" fn describe() -> *const Lane {
                export::describe(&[<($($ty,)*) as Arg>::ty, <($($row,)*) as Arg>::ty, <$ret as Ret>::ty])
            }
            // Safety: DDIR passes the lanes of the type that `describe` gives.
            #[export_name = concat!("ddir-prepare:", stringify!($name))]
            unsafe extern "C" fn prepare(args: *const Lane) -> *const () {
                let batch = ();
                unsafe { export::prepare::<($($ty,)*), _>(&batch, args, |($($arg,)*)| $name($($arg),*)) }
            }
            // Safety: and what `prepare` gave.
            #[export_name = concat!("ddir:", stringify!($name))]
            unsafe extern "C" fn run(rows: usize, args: *const Lane, prepared: *const ()) -> *const Lane {
                let batch = ();
                let f = unsafe { export::prepared(|($($arg,)*): ($($ty,)*)| $name($($arg),*), prepared) };
                unsafe { export::run::<($($row,)*), $ret>(&batch, rows, args, |row| row.apply(f)) }
            }
        };
        $crate::export! { $($rest)* }
    };
    // A function of rows.
    ($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty $body:block $($rest:tt)*) => {
        $(#[$attr])* $vis fn $name($($arg: $ty),*) -> $ret $body

        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::{column::{Arg, Ret}, export::{self, Lane}};
            #[export_name = concat!("ddir-type:", stringify!($name))]
            extern "C" fn describe() -> *const Lane {
                export::describe(&[<($($ty,)*) as Arg>::ty, <$ret as Ret>::ty])
            }
            // Safety: DDIR passes the lanes of the type that `describe` gives.
            #[export_name = concat!("ddir:", stringify!($name))]
            unsafe extern "C" fn run(rows: usize, args: *const Lane, _prepared: *const ()) -> *const Lane {
                // Arguments borrow for as long as this local lives, so the function cannot ask to keep one.
                let batch = ();
                unsafe { export::run::<($($ty,)*), $ret>(&batch, rows, args, |($($arg,)*)| $name($($arg),*)) }
            }
        };
        $crate::export! { $($rest)* }
    };
}
