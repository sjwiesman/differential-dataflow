//! Values computed from arguments once, and kept.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;
use std::str::FromStr;

use crate::column::{Arg, Reader, Tags};

/// A value that is worth computing once from an argument `A`, for the rows that share it.
pub trait Prepare<A>: 'static {
    fn prepare(argument: A) -> Self;
}

/// What a text parses to, or why it does not.
impl<T: FromStr<Err = E> + 'static, E: 'static> Prepare<String> for Result<T, E> {
    fn prepare(text: String) -> Self { text.parse() }
}

/// An argument `A`, as the `T` that [`Prepare`] computes from it: a set from a list, a table from
/// some parameters, a matcher from a pattern and its options.
///
/// Each distinct argument is prepared once and kept, across batches, for as long as the module's
/// instance lives: about once per worker, for a literal in the program. The argument need not be a
/// literal: when it varies by row, only new ones are prepared. An instance is replaced, and prepares
/// again, after a row fails in it or its memory grows past what the host keeps. It also starts over
/// once it holds more than 256 values.
///
/// ```
/// use std::collections::HashSet;
/// use ddir_udf::{Prepare, Prepared};
///
/// pub struct Ids(HashSet<i64>);
/// impl Prepare<Vec<i64>> for Ids {
///     fn prepare(ids: Vec<i64>) -> Self { Ids(ids.into_iter().collect()) }
/// }
/// ddir_udf::export! {
///     /// `(id, [3, 5, 8]) call one_of`
///     fn one_of(id: i64, ids: Prepared<Ids, Vec<i64>>) -> bool { ids.0.contains(&id) }
/// }
/// assert!(one_of(5, Prepared::new(&Ids::prepare(vec![3, 5, 8]))));
/// ```
///
/// `A` is any owned argument type: numbers, `String`, `Vec`, `Option`, `Result`, and tuples of them.
/// Preparing has the fuel of one row to itself, apart from the fuel of the rows that use the value.
/// If it panics, every row with that argument fails, slowly and in every batch, so prepare a
/// [`Result`] if an argument can be wrong.
pub struct Prepared<'a, T, A = String> { value: &'a T, argument: std::marker::PhantomData<fn(A)> }

/// A text argument as the `T` it parses to, or the error: `Parsed<Regex>`, for one.
///
/// ```
/// # use std::net::Ipv4Addr;
/// use ddir_udf::Parsed;
/// ddir_udf::export! {
///     fn is_host(address: &str, host: Parsed<Ipv4Addr>) -> Result<bool, String> {
///         let host = host.as_ref().map_err(|e| e.to_string())?;
///         Ok(address.parse() == Ok(*host))
///     }
/// }
/// assert_eq!(is_host("10.0.0.1", Parsed::new(&"10.0.0.1".parse())), Ok(true));
/// assert!(is_host("10.0.0.1", Parsed::new(&"ten".parse())).is_err());
/// ```
pub type Parsed<'a, T> = Prepared<'a, Result<T, <T as FromStr>::Err>>;

impl<'a, T, A> Prepared<'a, T, A> {
    /// To call a function directly, as in a test.
    pub fn new(value: &'a T) -> Self { Prepared { value, argument: std::marker::PhantomData } }
}
impl<T, A> Clone for Prepared<'_, T, A> { fn clone(&self) -> Self { *self } }
impl<T, A> Copy for Prepared<'_, T, A> {}
impl<T, A> Deref for Prepared<'_, T, A> {
    type Target = T;
    fn deref(&self) -> &T { self.value }
}

/// The most values to keep from one batch to the next.
const KEPT: usize = 256;

/// The values of one `T` from one `A`, each a `T`, by the argument's [`Key::key`].
type Values = HashMap<Box<[u8]>, Rc<dyn Any>>;

thread_local! {
    static CACHE: RefCell<HashMap<TypeId, Values>> = RefCell::new(HashMap::new());
    /// Whether anything was prepared since the last [`take_new`].
    static NEW: Cell<bool> = const { Cell::new(false) };
}

/// Whether anything was prepared since this was last asked.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn take_new() -> bool { NEW.take() }

/// Forget every value once there are too many. No [`Prepared`] of this instance may be live.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn trim() {
    CACHE.with_borrow_mut(|cache| if cache.values().map(HashMap::len).sum::<usize>() > KEPT { cache.clear() });
}

/// The value kept under `key`, from `argument` if there is none.
///
/// # Safety
/// `'a` must end before the next [`trim`].
unsafe fn keep<'a, T: Prepare<A>, A: 'static>(key: &[u8], argument: impl FnOnce() -> A) -> Prepared<'a, T, A> {
    let id = TypeId::of::<(T, A)>();
    let kept = CACHE.with_borrow(|cache| cache.get(&id).and_then(|values| values.get(key)).map(Rc::as_ptr));
    let kept = kept.unwrap_or_else(|| {
        let value: Rc<dyn Any> = Rc::new(T::prepare(argument()));
        NEW.set(true);
        let at = Rc::as_ptr(&value);
        CACHE.with_borrow_mut(|cache| cache.entry(id).or_default().insert(key.into(), value));
        at
    });
    // Safety: the cache holds the `Rc` until `trim`, and never replaces it.
    Prepared::new(unsafe { &*kept }.downcast_ref().expect("a value of this type"))
}

/// A column of prepared values.
pub enum Column<'a, T, A> { Same(Prepared<'a, T, A>), Each(Vec<Prepared<'a, T, A>>) }

impl<'a, T: Prepare<A>, A: for<'b> Key<'b> + 'static> Arg<'a> for Prepared<'a, T, A> {
    type Column = Column<'a, T, A>;
    fn ty(out: &mut String) { A::ty(out) }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column {
        let column = unsafe { A::column(lanes) };
        let mut key = Vec::new();
        // A column that does not know its rows holds only units.
        let rows = A::rows(&column).unwrap_or(1);
        if rows > 0 && A::repeats(&column, 1) {
            unsafe { A::key(&column, 0, &mut key) };
            return Column::Same(unsafe { keep(&key, || A::get(&column, 0)) });
        }
        let (mut last, mut value) = (Vec::new(), None);
        Column::Each((0..rows).map(|row| {
            key.clear();
            unsafe { A::key(&column, row, &mut key) };
            // Runs of one argument are common, as rows are sorted.
            match value {
                Some(value) if key == last => value,
                _ => {
                    std::mem::swap(&mut key, &mut last);
                    *value.insert(unsafe { keep(&last, || A::get(&column, row)) })
                }
            }
        }).collect())
    }
    #[inline(always)]
    unsafe fn get(column: &Self::Column, row: usize) -> Self {
        match column { Column::Same(value) => *value, Column::Each(all) => unsafe { *all.get_unchecked(row) } }
    }
}

/// An argument type whose rows can be compared. The comparison is of bits, so it tells apart
/// floats that are equal but not the same.
pub trait Key<'a>: Arg<'a> {
    /// The number of rows, unless no lane says.
    fn rows(column: &Self::Column) -> Option<usize>;
    /// Whether every row is the same as the one `period` rows later. For a period of one, whether
    /// all rows are the same: this compares lanes whole, much faster than row by row.
    fn repeats(column: &Self::Column, period: usize) -> bool;
    /// Append bytes that no other value of this type gives.
    ///
    /// # Safety
    /// `row` must be one of the column's rows.
    unsafe fn key(column: &Self::Column, row: usize, out: &mut Vec<u8>);
}

/// Numbers whose every bit is part of the value.
trait Bits: Copy {}
impl Bits for i64 {}
impl Bits for f64 {}
impl Bits for u8 {}

fn bytes<T: Bits>(xs: &[T]) -> &[u8] {
    // Safety: `Bits` types have no padding.
    unsafe { std::slice::from_raw_parts(xs.as_ptr().cast(), size_of_val(xs)) }
}

fn lane_repeats<T: Bits>(xs: &[T], period: usize) -> bool {
    period >= xs.len() || bytes(&xs[period..]) == bytes(&xs[..xs.len() - period])
}

/// Whether row lengths repeat, and the elements in a period of them.
fn ends_repeat(ends: &[u32], period: usize) -> Option<usize> {
    let elems = if period == 0 { 0 } else { *ends.get(period - 1).or(ends.last()).unwrap_or(&0) };
    let later = ends.get(period..).unwrap_or(&[]);
    ends.iter().zip(later).all(|(&a, &b)| b == a + elems).then_some(elems as usize)
}

fn span(ends: &[u32], row: usize) -> std::ops::Range<usize> {
    let start = if row == 0 { 0 } else { ends[row - 1] };
    start as usize..ends[row] as usize
}

macro_rules! leaf_key {
    ($($t:ty)*) => {$(
        impl<'a> Key<'a> for $t {
            fn rows(column: &Self::Column) -> Option<usize> { Some(column.len()) }
            fn repeats(column: &Self::Column, period: usize) -> bool { lane_repeats(column, period) }
            unsafe fn key(column: &Self::Column, row: usize, out: &mut Vec<u8>) { out.extend_from_slice(bytes(&column[row..row + 1])) }
        }
    )*};
}
leaf_key!(i64 f64 u8 bool);

impl<'a> Key<'a> for String {
    fn rows((ends, _): &Self::Column) -> Option<usize> { Some(ends.len()) }
    fn repeats((ends, text): &Self::Column, period: usize) -> bool { ends_repeat(ends, period).is_some_and(|n| lane_repeats(text, n)) }
    unsafe fn key((ends, text): &Self::Column, row: usize, out: &mut Vec<u8>) {
        let text = &text[span(ends, row)];
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text);
    }
}

impl<'a, T: Key<'a>> Key<'a> for Vec<T> {
    fn rows((ends, _): &Self::Column) -> Option<usize> { Some(ends.len()) }
    fn repeats((ends, elems): &Self::Column, period: usize) -> bool { ends_repeat(ends, period).is_some_and(|n| T::repeats(elems, n)) }
    unsafe fn key((ends, elems): &Self::Column, row: usize, out: &mut Vec<u8>) {
        let span = span(ends, row);
        out.extend_from_slice(&(span.len() as u32).to_le_bytes());
        for i in span { unsafe { T::key(elems, i, out) } }
    }
}

/// Whether variants repeat, and how many rows of `variant` are in a period of them.
fn tags_repeat(tags: &Tags<'_>, period: usize, variant: u8) -> Option<usize> {
    let count = tags.tags.iter().take(period).filter(|&&t| t == variant).count();
    lane_repeats(tags.tags, period).then_some(count)
}

impl<'a, T: Key<'a>> Key<'a> for Option<T> {
    fn rows((tags, _): &Self::Column) -> Option<usize> { Some(tags.tags.len()) }
    fn repeats((tags, some): &Self::Column, period: usize) -> bool { tags_repeat(tags, period, 1).is_some_and(|n| T::repeats(some, n)) }
    unsafe fn key((tags, some): &Self::Column, row: usize, out: &mut Vec<u8>) {
        let (tag, at) = unsafe { tags.get(row) };
        out.push(tag);
        if tag == 1 { unsafe { T::key(some, at, out) } }
    }
}

impl<'a, T: Key<'a>, E: Key<'a>> Key<'a> for Result<T, E> {
    fn rows((tags, ..): &Self::Column) -> Option<usize> { Some(tags.tags.len()) }
    fn repeats((tags, ok, err): &Self::Column, period: usize) -> bool {
        tags_repeat(tags, period, 0).is_some_and(|n| T::repeats(ok, n)) && tags_repeat(tags, period, 1).is_some_and(|n| E::repeats(err, n))
    }
    unsafe fn key((tags, ok, err): &Self::Column, row: usize, out: &mut Vec<u8>) {
        let (tag, at) = unsafe { tags.get(row) };
        out.push(tag);
        if tag == 0 { unsafe { T::key(ok, at, out) } } else { unsafe { E::key(err, at, out) } }
    }
}

impl<'a> Key<'a> for () {
    fn rows(_: &Self::Column) -> Option<usize> { None }
    fn repeats(_: &Self::Column, _: usize) -> bool { true }
    unsafe fn key(_: &Self::Column, _: usize, _: &mut Vec<u8>) {}
}

macro_rules! tuple_key {
    ($($T:ident $i:tt),+) => {
        impl<'a, $($T: Key<'a>),+> Key<'a> for ($($T,)+) {
            fn rows(column: &Self::Column) -> Option<usize> { None$(.or($T::rows(&column.$i)))+ }
            fn repeats(column: &Self::Column, period: usize) -> bool { $($T::repeats(&column.$i, period))&&+ }
            unsafe fn key(column: &Self::Column, row: usize, out: &mut Vec<u8>) { $(unsafe { $T::key(&column.$i, row, out) };)+ }
        }
    };
}
tuple_key!(A 0);
tuple_key!(A 0, B 1);
tuple_key!(A 0, B 1, C 2);
tuple_key!(A 0, B 1, C 2, D 3);
tuple_key!(A 0, B 1, C 2, D 3, E 4);
tuple_key!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::column::{Lane, Lanes, Ret};

    thread_local! { static PREPARES: Cell<usize> = const { Cell::new(0) } }

    /// Any argument, as itself, counting how often it is prepared.
    struct Itself<A>(A);
    impl<A: 'static> Prepare<A> for Itself<A> {
        fn prepare(argument: A) -> Self { PREPARES.set(PREPARES.get() + 1); Itself(argument) }
    }

    /// Prepare a column of `arguments`: how many were prepared, and whether they were seen to be
    /// all the same.
    fn check<A>(arguments: &[A]) -> (usize, bool)
    where A: for<'b> Key<'b> + Ret + Clone + std::fmt::Debug + 'static {
        let column = A::collect(arguments.len(), |i| arguments[i].clone());
        let mut lanes: Vec<Lane> = Vec::new();
        column.lanes(&mut |at, len| lanes.push((at, len)));
        let read = unsafe { Prepared::<Itself<A>, A>::column(&mut Reader::new(lanes.as_ptr())) };
        for (i, a) in arguments.iter().enumerate() {
            // By text, as a NaN is not equal to itself.
            assert_eq!(format!("{:?}", unsafe { Prepared::get(&read, i) }.0), format!("{a:?}"));
        }
        assert_eq!(take_new(), PREPARES.get() > 0);
        (PREPARES.take(), matches!(read, Column::Same(_)))
    }

    fn strings(texts: &[&str]) -> Vec<String> { texts.iter().map(|t| t.to_string()).collect() }

    #[test]
    fn arguments_are_prepared_once() {
        let check = |texts: &[&str]| check(&strings(texts));
        assert_eq!(check(&["ab"; 5]), (1, true));
        assert_eq!(check(&["ab"; 9]), (0, true));
        assert_eq!(check(&["ab", "ac", "ab", "x", "x"]), (2, false));
        assert_eq!(check(&["x"]), (0, true));
        assert_eq!(check(&["", "", ""]), (1, true));
        // The same bytes, or the same lengths, are not the same texts.
        assert_eq!(check(&["a", "aa"]), (2, false));
        assert_eq!(check(&["ab", "ab", "ac"]), (0, false));
        assert_eq!(check(&[]), (0, false));
        // They last until there are too many.
        trim();
        assert_eq!(check(&["ab"]), (0, true));
        let many: Vec<String> = (0..=KEPT).map(|i| i.to_string()).collect();
        assert_eq!(super::tests::check(&many), (KEPT + 1, false));
        trim();
        assert_eq!(check(&["ab"]), (1, true));
    }

    /// Every type can be prepared from, and tells its values apart.
    #[test]
    fn any_argument_can_be_prepared() {
        /// Every pair of `values`, as a constant column and a varying one.
        fn distinct<A>(values: Vec<A>)
        where A: for<'b> Key<'b> + Ret + Clone + std::fmt::Debug + 'static {
            for (i, a) in values.iter().enumerate() {
                assert_eq!(check(&vec![a.clone(); 4]), (1, true), "{a:?}");
                for b in &values[..i] {
                    // Each period and phase in which a difference could hide.
                    for column in [vec![a, b], vec![a, a, b], vec![b, a, a], vec![a, b, a, b], vec![a, a, b, b]] {
                        assert_eq!(check(&column.into_iter().cloned().collect::<Vec<_>>()), (0, false), "{a:?}, {b:?}");
                    }
                }
            }
        }
        distinct(vec![0i64, 1, -1, 256]);
        distinct(vec![0.0f64, -0.0, 1.5, f64::NAN]);
        distinct(vec![false, true]);
        distinct(vec![vec![], vec![0i64], vec![0, 0], vec![1, 0], vec![0, 1]]);
        distinct(vec![strings(&[]), strings(&[""]), strings(&["", ""]), strings(&["ab"]), strings(&["a", "b"]), strings(&["", "ab"])]);
        distinct(vec![None, Some(0i64), Some(1)]);
        distinct(vec![vec![], vec![None], vec![Some(0u8)], vec![None, Some(0)], vec![Some(0), None]]);
        distinct(vec![Ok(0i64), Ok(1), Err(0i64), Err(1)]);
        distinct(vec![(0i64, "a".to_string()), (0, "b".to_string()), (1, "a".to_string())]);
        distinct(vec![("ab".to_string(), "c".to_string()), ("a".to_string(), "bc".to_string())]);
        assert_eq!(check(&[((), 1i64), ((), 1)]), (1, true));
        assert_eq!(check(&[(), ()]), (1, true));
    }

    /// Two preparations from one argument do not mix, nor do two arguments with one key.
    #[test]
    fn types_are_kept_apart() {
        assert_eq!(check(&[7i64]), (1, true));
        assert_eq!(check(&[f64::from_bits(7)]), (1, true));
        assert_eq!(check(&[7i64]), (0, true));
    }
}
