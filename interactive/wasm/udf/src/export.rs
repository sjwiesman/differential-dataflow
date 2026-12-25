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
    crate::prepared::trim();
}

pub fn describe<'a, A: Arg<'a>, R: Ret>() -> *const Lane {
    let mut text = String::new();
    A::ty(&mut text);
    text.push_str(" -> ");
    R::ty(&mut text);
    finish(text.into_bytes())
}

/// # Safety
/// `args` must be the lanes of a column of `A`, of `rows` rows, that live until the next reset, and
/// `'a` must end before it.
#[inline(always)]
pub unsafe fn run<'a, A: Arg<'a>, R: Ret<Column: 'static>>(_batch: &'a (), rows: usize, args: *const Lane, f: impl Fn(A) -> R) -> *const Lane {
    let column = unsafe { A::column(&mut Reader::new(args)) };
    // What was prepared is kept. Ask to be called again, so that no row pays for it.
    if crate::prepared::take_new() { return std::ptr::null(); }
    finish(R::collect(rows, |row| f(unsafe { A::get(&column, row) })))
}

/// Keep a column until the next reset, and give its lanes.
fn finish<C: Lanes + 'static>(column: C) -> *const Lane {
    let mut lanes: Vec<Lane> = Vec::new();
    column.lanes(&mut |at, len| lanes.push((at, len)));
    let at = lanes.as_ptr();
    RESULT.set(Some(Box::new((column, lanes))));
    at
}
