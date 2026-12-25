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
//! | [`Prepared<T, A>`](Prepared) | as `A` | an argument, as a value computed once for each distinct `A` |
//! | [`Parsed<T>`](Parsed) | `List(int)` of bytes | the same, for a `T` that parses from text |
//!
//! A panic fails the row it happens in, slowly: return an `Option` or `Result` for failures that
//! are expected. The same arguments must always give the same result, so a function may not
//! let state it keeps between rows, such as a cache, change an answer.

#[doc(hidden)]
pub mod column;
mod prepared;
pub use prepared::{Parsed, Prepare, Prepared};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod export;

/// Define functions that DDIR programs can call. See the [crate] for the types they may use.
#[macro_export]
macro_rules! export {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty $body:block)*) => {$(
        $(#[$attr])* $vis fn $name($($arg: $ty),*) -> $ret $body

        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[export_name = concat!("ddir-type:", stringify!($name))]
            extern "C" fn describe() -> *const $crate::export::Lane {
                $crate::export::describe::<($($ty,)*), $ret>()
            }
            // Safety: DDIR passes the lanes of the type that `describe` gives.
            #[export_name = concat!("ddir:", stringify!($name))]
            unsafe extern "C" fn run(rows: usize, args: *const $crate::export::Lane) -> *const $crate::export::Lane {
                // Arguments borrow for as long as this local lives, so the function cannot ask to keep one.
                let batch = ();
                unsafe { $crate::export::run::<($($ty,)*), $ret>(&batch, rows, args, |($($arg,)*)| $name($($arg),*)) }
            }
        };
    )*};
}
