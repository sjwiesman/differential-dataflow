//! How Rust types read and write columns, as lanes: slices of one element type.

use std::marker::PhantomData;

/// The address of a lane, and its length in elements.
pub type Lane = (*const u8, usize);

/// Steps through the lanes of a column that lives for `'a`, in the order `ddir-wasm` describes. It
/// holds a pointer and not a slice, as only the types that read it know how many lanes there are.
pub struct Reader<'a> { next: *const Lane, column: PhantomData<&'a [u8]> }

impl<'a> Reader<'a> {
    pub fn new(lanes: *const Lane) -> Self { Reader { next: lanes, column: PhantomData } }

    /// # Safety
    /// There must be a next lane, which holds elements of type `T`, valid for `'a`.
    unsafe fn next<T>(&mut self) -> &'a [T] {
        let (at, len) = unsafe { self.next.read() };
        self.next = unsafe { self.next.add(1) };
        if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(at.cast(), len) } }
    }
}

/// A type an argument can have.
pub trait Arg<'a>: Sized {
    type Column;
    /// Write the type as DDIR does.
    fn ty(out: &mut String);
    /// # Safety
    /// The lanes must be those of a column of this type.
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column;
    /// # Safety
    /// `row` must be one of the column's rows.
    unsafe fn get(column: &Self::Column, row: usize) -> Self;
}

/// A type a result can have.
pub trait Ret: Sized {
    type Column: Lanes;
    fn ty(out: &mut String);
    /// An empty column with room for `rows` rows.
    fn column(rows: usize) -> Self::Column;
    fn put(self, column: &mut Self::Column);
    fn collect(rows: usize, mut get: impl FnMut(usize) -> Self) -> Self::Column {
        let mut column = Self::column(rows);
        for row in 0..rows { get(row).put(&mut column); }
        column
    }
}

/// A finished column's lanes, each passed to `each` as its address and length.
pub trait Lanes { fn lanes(&self, each: &mut impl FnMut(*const u8, usize)); }

impl<T: Copy> Lanes for Vec<T> { fn lanes(&self, each: &mut impl FnMut(*const u8, usize)) { each(self.as_ptr().cast(), self.len()) } }

/// The end of row `row - 1`, where row `row` starts.
///
/// # Safety
/// `row` must be less than `ends.len()`, and the ends in order.
unsafe fn span(ends: &[u32], row: usize) -> std::ops::Range<usize> {
    let start = if row == 0 { 0 } else { unsafe { *ends.get_unchecked(row - 1) } };
    let end = unsafe { *ends.get_unchecked(row) };
    start as usize..end as usize
}

macro_rules! leaf {
    ($($t:ty, $name:literal;)*) => {$(
        impl<'a> Arg<'a> for $t {
            type Column = &'a [$t];
            fn ty(out: &mut String) { out.push_str($name) }
            unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { lanes.next() } }
            #[inline(always)]
            unsafe fn get(column: &Self::Column, row: usize) -> Self { unsafe { *column.get_unchecked(row) } }
        }
        impl<'a> Arg<'a> for &'a [$t] {
            type Column = (&'a [u32], &'a [$t]);
            fn ty(out: &mut String) { out.push_str(concat!("List(", $name, ")")) }
            unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { (lanes.next(), lanes.next()) } }
            #[inline(always)]
            unsafe fn get((ends, elems): &Self::Column, row: usize) -> Self { unsafe { elems.get_unchecked(span(ends, row)) } }
        }
        impl Ret for $t {
            type Column = Vec<$t>;
            fn ty(out: &mut String) { out.push_str($name) }
            fn column(rows: usize) -> Self::Column { Vec::with_capacity(rows) }
            #[inline(always)]
            fn put(self, column: &mut Self::Column) { column.push(self) }
            // The length is known, so there is no check per row, and the loop can vectorize.
            #[inline(always)]
            fn collect(rows: usize, get: impl FnMut(usize) -> Self) -> Self::Column { (0..rows).map(get).collect() }
        }
    )*};
}
leaf! { i64, "int"; f64, "float"; u8, "byte"; }

impl<'a> Arg<'a> for bool {
    type Column = &'a [u8];
    fn ty(out: &mut String) { <u8 as Arg>::ty(out) }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { lanes.next() } }
    #[inline(always)]
    unsafe fn get(column: &Self::Column, row: usize) -> Self { unsafe { *column.get_unchecked(row) != 0 } }
}
impl Ret for bool {
    type Column = Vec<u8>;
    fn ty(out: &mut String) { <u8 as Ret>::ty(out) }
    fn column(rows: usize) -> Self::Column { Vec::with_capacity(rows) }
    fn put(self, column: &mut Self::Column) { column.push(self as u8) }
    #[inline(always)]
    fn collect(rows: usize, mut get: impl FnMut(usize) -> Self) -> Self::Column { (0..rows).map(|row| get(row) as u8).collect() }
}

impl<'a> Arg<'a> for &'a str {
    type Column = <&'a [u8] as Arg<'a>>::Column;
    fn ty(out: &mut String) { <&[u8] as Arg>::ty(out) }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { <&[u8] as Arg>::column(lanes) } }
    #[inline(always)]
    unsafe fn get(column: &Self::Column, row: usize) -> Self {
        std::str::from_utf8(unsafe { <&[u8] as Arg>::get(column, row) }).expect("text that is UTF-8")
    }
}
impl<'a> Arg<'a> for String {
    type Column = <&'a str as Arg<'a>>::Column;
    fn ty(out: &mut String) { <&str as Arg>::ty(out) }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { <&str as Arg>::column(lanes) } }
    unsafe fn get(column: &Self::Column, row: usize) -> Self { unsafe { <&str as Arg>::get(column, row) }.to_owned() }
}
impl Ret for String {
    type Column = (Vec<u32>, Vec<u8>);
    fn ty(out: &mut String) { <Vec<u8> as Ret>::ty(out) }
    fn column(rows: usize) -> Self::Column { (Vec::with_capacity(rows), Vec::new()) }
    fn put(self, (ends, bytes): &mut Self::Column) {
        bytes.extend_from_slice(self.as_bytes());
        ends.push(bytes.len() as u32);
    }
}

impl<'a, T: Arg<'a>> Arg<'a> for Vec<T> {
    type Column = (&'a [u32], T::Column);
    fn ty(out: &mut String) { out.push_str("List("); T::ty(out); out.push(')'); }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { (lanes.next(), T::column(lanes)) } }
    unsafe fn get((ends, elems): &Self::Column, row: usize) -> Self {
        unsafe { span(ends, row) }.map(|i| unsafe { T::get(elems, i) }).collect()
    }
}
impl<T: Ret> Ret for Vec<T> {
    type Column = (Vec<u32>, T::Column);
    fn ty(out: &mut String) { out.push_str("List("); T::ty(out); out.push(')'); }
    fn column(rows: usize) -> Self::Column { (Vec::with_capacity(rows), T::column(0)) }
    fn put(self, (ends, elems): &mut Self::Column) {
        ends.push(ends.last().copied().unwrap_or(0) + self.len() as u32);
        for x in self { x.put(elems); }
    }
}

/// The variant of each row, and which of that variant's rows it is.
pub struct Tags<'a> { tags: &'a [u8], at: Vec<u32> }

impl<'a> Tags<'a> {
    unsafe fn new(lanes: &mut Reader<'a>) -> Self {
        let tags: &[u8] = unsafe { lanes.next() };
        let mut counts = [0; 2];
        let at = tags.iter().map(|&t| { counts[t as usize] += 1; counts[t as usize] - 1 }).collect();
        Tags { tags, at }
    }
    #[inline(always)]
    unsafe fn get(&self, row: usize) -> (u8, usize) { unsafe { (*self.tags.get_unchecked(row), *self.at.get_unchecked(row) as usize) } }
}

impl<'a, T: Arg<'a>> Arg<'a> for Option<T> {
    type Column = (Tags<'a>, T::Column);
    fn ty(out: &mut String) { out.push_str("Option("); T::ty(out); out.push(')'); }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { (Tags::new(lanes), T::column(lanes)) } }
    unsafe fn get((tags, some): &Self::Column, row: usize) -> Self {
        let (tag, at) = unsafe { tags.get(row) };
        (tag == 1).then(|| unsafe { T::get(some, at) })
    }
}
impl<T: Ret> Ret for Option<T> {
    type Column = (Vec<u8>, T::Column);
    fn ty(out: &mut String) { out.push_str("Option("); T::ty(out); out.push(')'); }
    fn column(rows: usize) -> Self::Column { (Vec::with_capacity(rows), T::column(0)) }
    fn put(self, (tags, some): &mut Self::Column) {
        tags.push(self.is_some() as u8);
        if let Some(x) = self { x.put(some); }
    }
}

impl<'a, T: Arg<'a>, E: Arg<'a>> Arg<'a> for Result<T, E> {
    type Column = (Tags<'a>, T::Column, E::Column);
    fn ty(out: &mut String) { out.push_str("Result("); T::ty(out); out.push_str(", "); E::ty(out); out.push(')'); }
    unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { (Tags::new(lanes), T::column(lanes), E::column(lanes)) } }
    unsafe fn get((tags, ok, err): &Self::Column, row: usize) -> Self {
        let (tag, at) = unsafe { tags.get(row) };
        if tag == 0 { Ok(unsafe { T::get(ok, at) }) } else { Err(unsafe { E::get(err, at) }) }
    }
}
impl<T: Ret, E: Ret> Ret for Result<T, E> {
    type Column = (Vec<u8>, T::Column, E::Column);
    fn ty(out: &mut String) { out.push_str("Result("); T::ty(out); out.push_str(", "); E::ty(out); out.push(')'); }
    fn column(rows: usize) -> Self::Column { (Vec::with_capacity(rows), T::column(0), E::column(0)) }
    fn put(self, (tags, ok, err): &mut Self::Column) {
        tags.push(self.is_err() as u8);
        match self { Ok(x) => x.put(ok), Err(e) => e.put(err) }
    }
}

impl<'a> Arg<'a> for () {
    type Column = ();
    fn ty(out: &mut String) { out.push_str("()") }
    unsafe fn column(_: &mut Reader<'a>) -> Self::Column {}
    unsafe fn get(_: &Self::Column, _: usize) -> Self {}
}
impl Ret for () {
    type Column = ();
    fn ty(out: &mut String) { out.push_str("()") }
    fn column(_: usize) -> Self::Column {}
    fn put(self, _: &mut Self::Column) {}
}
impl Lanes for () { fn lanes(&self, _: &mut impl FnMut(*const u8, usize)) {} }

/// A row of arguments, to give to a function.
pub trait Apply<Func> {
    type Out;
    fn apply(self, f: &Func) -> Self::Out;
}
impl<Out, Func: Fn() -> Out> Apply<Func> for () {
    type Out = Out;
    #[inline(always)]
    fn apply(self, f: &Func) -> Out { f() }
}

macro_rules! tuple {
    ($($T:ident $i:tt),+) => {
        impl<Out, $($T,)+ Func: Fn($($T),+) -> Out> Apply<Func> for ($($T,)+) {
            type Out = Out;
            #[inline(always)]
            fn apply(self, f: &Func) -> Out { f($(self.$i),+) }
        }
        impl<'a, $($T: Arg<'a>),+> Arg<'a> for ($($T,)+) {
            type Column = ($($T::Column,)+);
            fn ty(out: &mut String) { fields(out, &[$($T::ty),+]) }
            unsafe fn column(lanes: &mut Reader<'a>) -> Self::Column { unsafe { ($($T::column(lanes),)+) } }
            #[inline(always)]
            unsafe fn get(column: &Self::Column, row: usize) -> Self { unsafe { ($($T::get(&column.$i, row),)+) } }
        }
        impl<$($T: Ret),+> Ret for ($($T,)+) {
            type Column = ($($T::Column,)+);
            fn ty(out: &mut String) { fields(out, &[$($T::ty),+]) }
            fn column(rows: usize) -> Self::Column { ($($T::column(rows),)+) }
            #[inline(always)]
            fn put(self, column: &mut Self::Column) { $(self.$i.put(&mut column.$i);)+ }
        }
        impl<$($T: Lanes),+> Lanes for ($($T,)+) {
            fn lanes(&self, each: &mut impl FnMut(*const u8, usize)) { $(self.$i.lanes(each);)+ }
        }
    };
}
tuple!(A 0);
tuple!(A 0, B 1);
tuple!(A 0, B 1, C 2);
tuple!(A 0, B 1, C 2, D 3);
tuple!(A 0, B 1, C 2, D 3, E 4);
tuple!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

fn fields(out: &mut String, types: &[fn(&mut String)]) {
    for (i, ty) in types.iter().enumerate() {
        out.push_str(if i == 0 { "(" } else { ", " });
        ty(out);
    }
    out.push(')');
}

/// Every type through its lanes and back, natively.
#[test]
fn columns_round_trip() {
    fn check<T>(ty: &str, values: Vec<T>)
    where T: for<'a> Arg<'a> + Ret + Clone + PartialEq + std::fmt::Debug {
        let texts = [<T as Arg>::ty, <T as Ret>::ty].map(|f| { let mut out = String::new(); f(&mut out); out });
        assert_eq!(texts, [ty, ty]);
        let column = T::collect(values.len(), |i| values[i].clone());
        let mut lanes = Vec::new();
        column.lanes(&mut |at, len| lanes.push((at, len)));
        let mut reader = Reader::new(lanes.as_ptr());
        let read = unsafe { <T as Arg>::column(&mut reader) };
        assert_eq!(reader.next, lanes.as_ptr_range().end);
        let got: Vec<T> = (0..values.len()).map(|i| unsafe { T::get(&read, i) }).collect();
        assert_eq!(got, values);
    }
    check("int", vec![1i64, -2, i64::MIN]);
    check("(int, float, byte)", vec![(1i64, 2.5f64, 3u8), (4, -0.0, 255)]);
    check("byte", vec![true, false]);
    check("List(byte)", vec![String::new(), "naïve".into(), "x".into()]);
    check("List(List(float))", vec![vec![vec![1.0], vec![]], vec![], vec![vec![2.0, 3.0]]]);
    check("List(Option(int))", vec![vec![Some(1i64), None], vec![], vec![None, Some(2)]]);
    check("Result(int, (List(byte), ()))", vec![Ok(1i64), Err(("no".to_string(), ())), Ok(2), Err((String::new(), ()))]);
    check("Option((int, Option(byte)))", vec![None, Some((1i64, None)), Some((2, Some(9u8)))]);
    check("()", vec![(), ()]);
    check::<Vec<i64>>("List(int)", vec![]);
}
