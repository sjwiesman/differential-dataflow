//! What a module exports, beside its functions: the memory that batches cross in.

use std::cell::RefCell;

pub use crate::column::Lane;
use crate::column::{Arg, Lanes, Reader, Ret};

thread_local! {
    /// What the host wrote for this batch.
    static ARGUMENTS: RefCell<Vec<Vec<u64>>> = const { RefCell::new(Vec::new()) };
    /// The last batch's result, which the host reads after the call returns.
    static RESULT: RefCell<Option<Box<dyn std::any::Any>>> = const { RefCell::new(None) };
}

#[export_name = "ddir:alloc"]
extern "C" fn alloc(bytes: usize) -> *const u8 {
    let room: Vec<u64> = Vec::with_capacity(bytes.div_ceil(8));
    let at = room.as_ptr().cast();
    ARGUMENTS.with_borrow_mut(|a| a.push(room));
    at
}

#[export_name = "ddir:reset"]
extern "C" fn reset() {
    ARGUMENTS.with_borrow_mut(Vec::clear);
    RESULT.take();
}

/// The type `A -> B -> ..`, of what each of `parts` writes.
pub fn describe(parts: &[fn(&mut String)]) -> *const Lane {
    let mut text = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 { text.push_str(" -> "); }
        part(&mut text);
    }
    finish(text.into_bytes())
}

/// # Safety
/// `args` must be the lanes of a column of `A`, of `rows` rows, that live until the next reset, and
/// `'a` must end before it.
#[inline(always)]
pub unsafe fn run<'a, A: Arg<'a>, R: Ret<Column: 'static>>(_batch: &'a (), rows: usize, args: *const Lane, f: impl Fn(A) -> R) -> *const Lane {
    let column = unsafe { A::column(&mut Reader::new(args)) };
    finish(R::collect(rows, |row| f(unsafe { A::get(&column, row) })))
}

/// Make the function that `f` returns, for as long as the instance lives.
///
/// # Safety
/// As for [`run`], of one row.
pub unsafe fn prepare<'a, A: Arg<'a>, F: 'static>(_batch: &'a (), args: *const Lane, f: impl Fn(A) -> F) -> *const () {
    let column = unsafe { A::column(&mut Reader::new(args)) };
    std::ptr::from_ref(Box::leak(Box::new(f(unsafe { A::get(&column, 0) })))).cast()
}

/// What [`prepare`] made. `F` often has no name, so its type is found from `_f`.
///
/// # Safety
/// `at` must be what [`prepare`] gave for the same function.
#[inline(always)]
pub unsafe fn prepared<A, F: 'static>(_f: impl Fn(A) -> F, at: *const ()) -> &'static F { unsafe { &*at.cast() } }

/// Keep a column until the next reset, and give its lanes.
fn finish<C: Lanes + 'static>(column: C) -> *const Lane {
    let mut lanes: Vec<Lane> = Vec::new();
    column.lanes(&mut |at, len| lanes.push((at, len)));
    let at = lanes.as_ptr();
    RESULT.set(Some(Box::new((column, lanes))));
    at
}
