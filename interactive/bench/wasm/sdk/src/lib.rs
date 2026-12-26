//! Rust authoring for DDIR scalar UDFs. See the SDK example crate for a complete module.
//! Mark one inline module with `#[ddir_udf::module]`. Its `#[scalar]` functions
//! are lifted into column loops. Its `#[vector]` functions receive whole columns.
#![forbid(unsafe_code)]
pub use ddir_udf_macros::module;

#[doc(hidden)]
pub mod abi;

/// A variable-length column represented by exclusive ends and one flat lane.
#[derive(Clone, Copy)]
pub struct Lists<'a, T> {
    pub ends: &'a [u32],
    pub values: &'a [T],
}
impl<'a, T> Lists<'a, T> {
    #[inline]
    pub fn row(&self, i: usize) -> &'a [T] {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.values[start..self.ends[i] as usize]
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'a [T]> + '_ {
        let mut start = 0;
        self.ends.iter().map(move |&end| {
            let row = &self.values[start..end as usize];
            start = end as usize;
            row
        })
    }
}

/// One List(Int) interpreted as bytes. A non-byte integer invalidates this
/// value only. The author chooses what to return in that case.
#[derive(Clone, Copy)]
pub struct Bytes<'a>(Option<&'a [u8]>);
impl<'a> From<&'a [u8]> for Bytes<'a> {
    fn from(data: &'a [u8]) -> Self {
        Self(Some(data))
    }
}
impl<'a> Bytes<'a> {
    pub fn as_slice(self) -> Option<&'a [u8]> {
        self.0
    }
}

/// Column of byte strings. Invalid values are tracked separately, never truncated.
#[derive(Clone, Copy)]
pub struct ByteLists<'a> {
    data: Lists<'a, u8>,
    invalid: &'a [u8],
}
impl<'a> From<Lists<'a, u8>> for ByteLists<'a> {
    fn from(data: Lists<'a, u8>) -> Self {
        Self { data, invalid: &[] }
    }
}
impl<'a> ByteLists<'a> {
    #[inline]
    pub fn row(&self, i: usize) -> Bytes<'a> {
        Bytes(if self.invalid.is_empty() || self.invalid[i] == 0 {
            Some(self.data.row(i))
        } else {
            None
        })
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Bytes<'a>> + '_ {
        (0..self.data.ends.len()).map(|i| self.row(i))
    }
}

/// Append-only List(List(T)) output. Call finish_row exactly once per input.
#[derive(Default)]
pub struct NestedLists<T> {
    outer: Vec<u32>,
    inner: Vec<u32>,
    values: Vec<T>,
}
impl<T: Copy> NestedLists<T> {
    /// Access the accumulated ends and values, e.g. in a native test.
    pub fn columns(&self) -> (&[u32], &[u32], &[T]) {
        (&self.outer, &self.inner, &self.values)
    }
    pub fn push_list(&mut self, values: &[T]) {
        self.values.extend_from_slice(values);
        self.inner
            .push(self.values.len().try_into().expect("list too large"));
    }
    pub fn finish_row(&mut self) {
        self.outer
            .push(self.inner.len().try_into().expect("too many lists"));
    }
}

mod layout;
