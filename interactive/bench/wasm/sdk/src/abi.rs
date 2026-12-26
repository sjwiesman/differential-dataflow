//! Implementation details shared by generated adapters. A worker instance binds
//! one export. All slices point into its exchange area or reusable buffers.
use crate::{layout, ByteLists, Lists, NestedLists};
use bytemuck::{cast_slice, cast_slice_mut, Pod};

pub type Desc = [u32; 4]; // count, kind, address, byte length
fn desc<T>(kind: u32, xs: &[T]) -> Desc {
    [
        xs.len() as u32,
        kind,
        if xs.is_empty() { 0 } else { xs.as_ptr() as u32 },
        std::mem::size_of_val(xs) as u32,
    ]
}

#[derive(Default)]
pub struct Scratch {
    ints: Vec<i64>,
    bytes: Vec<u8>,
    invalid: Vec<u8>,
}

pub struct Cursor<'a> {
    area: &'a [u8],
    table: &'a [Desc],
}
impl<'a> Cursor<'a> {
    fn new(area: &'a [u8], input: u32, count: usize) -> Self {
        let start = input as usize - area.as_ptr() as usize;
        // Skip the enclosing product (or unit for a nullary export).
        Self {
            area,
            table: cast_slice(&area[start + 16..start + 16 * count]),
        }
    }
    fn take<T: Pod>(&mut self, kind: u32) -> &'a [T] {
        let [_, tag, ptr, len] = self.table[0];
        self.table = &self.table[1..];
        assert_eq!(tag, kind);
        if len == 0 {
            return &[];
        }
        let i = ptr as usize - self.area.as_ptr() as usize;
        cast_slice(&self.area[i..i + len as usize])
    }
    pub fn floats(&mut self) -> &'a [f64] {
        self.take(3)
    }
    pub fn ints(&mut self, s: &'a mut Scratch) -> &'a [i64] {
        if self.table[0][1] == 1 {
            return self.take(1);
        }
        s.ints.clear();
        s.ints
            .extend(self.take::<u8>(2).iter().map(|&x| i64::from(x)));
        &s.ints
    }
    pub fn float_lists(&mut self) -> Lists<'a, f64> {
        Lists {
            ends: self.take(5),
            values: self.floats(),
        }
    }
    pub fn int_lists(&mut self, s: &'a mut Scratch) -> Lists<'a, i64> {
        Lists {
            ends: self.take(5),
            values: self.ints(s),
        }
    }
    pub fn options(&mut self, s: &'a mut Scratch) -> impl Iterator<Item = Option<i64>> + 'a {
        let tags = self.take::<u8>(6);
        self.take::<u8>(0);
        let mut present = self.ints(s).iter();
        tags.iter()
            .map(move |&tag| (tag == 1).then(|| *present.next().unwrap()))
    }
    pub fn bytes(&mut self, s: &'a mut Scratch) -> ByteLists<'a> {
        let ends = self.take(5);
        if self.table[0][1] == 2 {
            return ByteLists {
                data: Lists {
                    ends,
                    values: self.take(2),
                },
                invalid: &[],
            };
        }
        let wide = Lists {
            ends,
            values: self.take::<i64>(1),
        };
        s.bytes.clear();
        s.invalid.clear();
        for row in wide.iter() {
            let mut invalid = 0;
            for &x in row {
                invalid |= u8::try_from(x).is_err() as u8;
                s.bytes.push(x as u8);
            }
            s.invalid.push(invalid);
        }
        ByteLists {
            data: Lists {
                ends,
                values: &s.bytes,
            },
            invalid: &s.invalid,
        }
    }
}

// A scalar result is appended straight to its leaf columns. Neither tuples
// nor nullable values ever become a Vec of records.
pub trait Column: Default {
    type Item;
    fn reset(&mut self);
    fn put(&mut self, value: Self::Item);
    fn emit(&self, d: &mut Vec<Desc>);
}
macro_rules! lane {
    ($t:ty,$kind:literal) => {
        impl Column for Vec<$t> {
            type Item = $t;
            fn reset(&mut self) {
                self.clear()
            }
            fn put(&mut self, x: $t) {
                self.push(x)
            }
            fn emit(&self, d: &mut Vec<Desc>) {
                d.push(desc($kind, self))
            }
        }
    };
}
lane!(i64, 1);
lane!(u8, 2);
lane!(f64, 3);

#[derive(Default)]
pub struct Nullable<C> {
    tags: Vec<u8>,
    present: C,
    missing: u32,
}
impl<C: Column> Column for Nullable<C> {
    type Item = Option<C::Item>;
    fn reset(&mut self) {
        self.tags.clear();
        self.present.reset();
        self.missing = 0
    }
    #[inline]
    fn put(&mut self, v: Self::Item) {
        self.tags.push(v.is_some() as u8);
        if let Some(x) = v {
            self.present.put(x)
        } else {
            self.missing += 1
        }
    }
    fn emit(&self, d: &mut Vec<Desc>) {
        d.push(desc(6, &self.tags));
        d.push([self.missing, 0, 0, 0]);
        self.present.emit(d);
    }
}
#[derive(Default)]
pub struct Pair<A, B>(A, B, u32);
impl<A: Column, B: Column> Column for Pair<A, B> {
    type Item = (A::Item, B::Item);
    fn reset(&mut self) {
        self.0.reset();
        self.1.reset();
        self.2 = 0
    }
    #[inline]
    fn put(&mut self, (x, y): Self::Item) {
        self.0.put(x);
        self.1.put(y);
        self.2 += 1
    }
    fn emit(&self, d: &mut Vec<Desc>) {
        d.push([self.2, 4, 0, 0]);
        self.0.emit(d);
        self.1.emit(d);
    }
}
impl NestedLists<i64> {
    #[doc(hidden)]
    pub fn reset(&mut self) {
        self.outer.clear();
        self.inner.clear();
        self.values.clear()
    }
    #[doc(hidden)]
    pub fn emit(&self, d: &mut Vec<Desc>) {
        assert_eq!(
            self.outer.last().copied().unwrap_or(0) as usize,
            self.inner.len(),
            "unfinished list"
        );
        d.push(desc(5, &self.outer));
        d.push(desc(5, &self.inner));
        d.push(desc(1, &self.values));
    }
}
pub struct Slot<P, O, const N: usize> {
    pub prepared: P,
    pub out: O,
    pub scratch: [Scratch; N],
}
impl<P, O: Default, const N: usize> Slot<P, O, N> {
    pub fn new(prepared: P) -> Self {
        Self {
            prepared,
            out: O::default(),
            scratch: std::array::from_fn(|_| Scratch::default()),
        }
    }
}

pub struct Runtime<B> {
    area: Vec<u128>, // 16 byte alignment
    pub binding: Option<B>,
    desc: Vec<Desc>,
}
impl<B> Default for Runtime<B> {
    fn default() -> Self {
        Self {
            area: Vec::new(),
            binding: None,
            desc: Vec::new(),
        }
    }
}
impl<B> Runtime<B> {
    pub fn reserve(&mut self, size: u32) -> u32 {
        self.area.resize((size as usize).div_ceil(16), 0);
        self.area.as_ptr() as u32
    }
    pub fn config(&self, params: u32) -> Option<&str> {
        let mut c = Cursor::new(cast_slice(&self.area), params, 3);
        c.take::<u32>(5);
        std::str::from_utf8(c.take(2)).ok()
    }
    pub fn eval(
        &mut self,
        n: u32,
        input: u32,
        output: u32,
        f: impl for<'a> FnOnce(&'a mut B, &mut Cursor<'a>, usize, &mut Vec<Desc>),
    ) -> u32 {
        if n as usize > layout::MAX_ROWS {
            return 1;
        }
        let Some(b) = &mut self.binding else { return 4 };
        let mut c = Cursor::new(
            cast_slice(&self.area),
            input,
            ((output - input) / 16) as usize,
        );
        self.desc.clear();
        f(b, &mut c, n as usize, &mut self.desc);
        if self.desc[0][0] != n {
            return 5;
        }
        let i = (output as usize - self.area.as_ptr() as usize) / 16;
        cast_slice_mut::<_, Desc>(&mut self.area)[i..][..self.desc.len()]
            .copy_from_slice(&self.desc);
        0
    }
    pub fn pair(
        &mut self,
        n: u32,
        frame: bool,
        f: impl FnOnce(&mut B, &mut [f64], &[f64]) -> u32,
    ) -> u32 {
        let n = n as usize;
        if n > layout::MAX_ROWS {
            return 1;
        }
        let Some(b) = &mut self.binding else { return 4 };
        let skip = if frame { layout::FRAME / 16 } else { 0 };
        let data: &mut [f64] = cast_slice_mut(&mut self.area[skip..]);
        let (x, y) = data.split_at_mut(layout::SECOND / 8);
        f(b, &mut x[..n], &y[..n])
    }
    pub fn bytes(
        &mut self,
        n: u32,
        len: u32,
        f: impl FnOnce(&mut B, ByteLists<'_>, &mut [u8]) -> u32,
    ) -> u32 {
        let n = n as usize;
        if n > layout::MAX_ROWS {
            return 1;
        }
        let Some(b) = &mut self.binding else { return 4 };
        let (head, payload) = cast_slice_mut::<_, u8>(&mut self.area).split_at_mut(layout::PAYLOAD);
        let (ends, mask) = head.split_at_mut(layout::FLAGS);
        let data = Lists {
            ends: cast_slice(&ends[..4 * n]),
            values: &payload[..len as usize],
        };
        let out = &mut mask[..n];
        out.fill(0);
        f(b, ByteLists { data, invalid: &[] }, out)
    }
}
