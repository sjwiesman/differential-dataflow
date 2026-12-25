//! Columns to lanes in a module's memory, and back.

use std::borrow::Cow;
use std::ops::Range;

use corgi::{with_offsets, Field, Handle, Heap, IntLane, OffsRef};

use crate::types::Type;

/// Why rows could not run: an answer about those rows, not about the function.
pub(crate) type Failed = wasmtime::Error;

/// Where argument lanes go.
pub(crate) trait Sink {
    /// Add a lane of `len` elements of `width` bytes, which `fill` writes.
    fn lane(&mut self, len: usize, width: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), Failed>) -> Result<(), Failed>;
}

/// All the lanes in a row: bytes that only equal rows of one type share.
impl Sink for Vec<u8> {
    fn lane(&mut self, len: usize, width: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), Failed>) -> Result<(), Failed> {
        self.extend_from_slice(&(len as u64).to_le_bytes());
        let start = self.len();
        self.resize(start + len * width, 0);
        fill(&mut self[start..])
    }
}

/// An argument column, borrowed, from which any range of rows can be written.
pub(crate) enum Arg<'a> {
    Int(IntLane<'a>),
    Byte(IntLane<'a>),
    Float(&'a [f64]),
    Prod(Vec<Arg<'a>>),
    List(Cow<'a, [i64]>, Box<Arg<'a>>),
    Sum(Cow<'a, [u8]>, Vec<Arg<'a>>),
}

impl<'a> Arg<'a> {
    pub(crate) fn new(field: Field<'a>, ty: &Type) -> Self {
        let all = |ts: &[Type]| ts.iter().enumerate().map(|(i, t)| Arg::new(field.child(i).unwrap(), t)).collect();
        match ty {
            Type::Int => Arg::Int(field.int_reader().lane()),
            Type::Byte => Arg::Byte(field.int_reader().lane()),
            Type::Float => Arg::Float(field.floats()),
            Type::Unit => Arg::Prod(Vec::new()),
            Type::Prod(ts) => Arg::Prod(all(ts)),
            Type::Sum(ts) => Arg::Sum(field.tags(), all(ts)),
            Type::List(t) => Arg::List(field.ends(), Box::new(Arg::new(field.child(0).unwrap(), t))),
        }
    }

    /// Write the lanes of `rows`.
    pub(crate) fn write(&self, rows: Range<usize>, sink: &mut impl Sink) -> Result<(), Failed> {
        let n = rows.len();
        match self {
            Arg::Int(lane) => sink.lane(n, 8, |out| {
                with_offsets!(lane, |xs| for (o, &x) in out.chunks_exact_mut(8).zip(&xs[rows]) {
                    o.copy_from_slice(&lane.value(x).to_le_bytes());
                });
                Ok(())
            }),
            Arg::Byte(lane) => sink.lane(n, 1, |out| {
                if let (0, OffsRef::U8(xs)) = (lane.base, lane.offs) {
                    out.copy_from_slice(&xs[rows]);
                    return Ok(());
                }
                with_offsets!(lane, |xs| for (o, &x) in out.iter_mut().zip(&xs[rows]) {
                    *o = u8::try_from(lane.value(x)).map_err(|_| Failed::msg("an integer that is not a byte"))?;
                });
                Ok(())
            }),
            Arg::Float(xs) => sink.lane(n, 8, |out| {
                for (o, x) in out.chunks_exact_mut(8).zip(&xs[rows]) { o.copy_from_slice(&x.to_le_bytes()); }
                Ok(())
            }),
            Arg::Prod(fields) => fields.iter().try_for_each(|f| f.write(rows.clone(), sink)),
            Arg::List(ends, elems) => {
                let start = if rows.start == 0 { 0 } else { ends[rows.start - 1] };
                let ends = &ends[rows];
                let end = ends.last().copied().unwrap_or(start);
                if end - start > i64::from(u32::MAX) { return Err(Failed::msg("more list elements than its memory can hold")); }
                sink.lane(n, 4, |out| {
                    for (o, e) in out.chunks_exact_mut(4).zip(ends) { o.copy_from_slice(&((e - start) as u32).to_le_bytes()); }
                    Ok(())
                })?;
                elems.write(start as usize..end as usize, sink)
            }
            Arg::Sum(tags, variants) => {
                sink.lane(n, 1, |out| { out.copy_from_slice(&tags[rows.clone()]); Ok(()) })?;
                // A variant's rows are its own, so count those before the range and in it.
                let (mut before, mut within) = ([0; 256], [0; 256]);
                for &t in &tags[..rows.start] { before[t as usize] += 1; }
                for &t in &tags[rows] { within[t as usize] += 1; }
                variants.iter().enumerate().try_for_each(|(t, v)| v.write(before[t]..before[t] + within[t], sink))
            }
        }
    }
}

/// The lanes a call returned, checked against the module's memory. An `Err` from it means that the
/// module broke the interface.
pub(crate) struct Lanes<'m> { memory: &'m [u8], at: usize }

impl<'m> Lanes<'m> {
    pub(crate) fn new(memory: &'m [u8], at: u32) -> Self { Lanes { memory, at: at as usize } }

    fn bytes(&self, at: usize, len: usize) -> Result<&'m [u8], String> {
        at.checked_add(len).and_then(|end| self.memory.get(at..end)).ok_or_else(|| format!("{len} bytes at {at} are outside its memory"))
    }

    /// The bytes of the next lane, which must have `rows` elements of `width` bytes, or any number.
    pub(crate) fn next(&mut self, rows: Option<usize>, width: usize) -> Result<&'m [u8], String> {
        let pair = self.bytes(self.at, 8)?;
        self.at += 8;
        let [ptr, len] = [0, 4].map(|i| u32::from_le_bytes(pair[i..i + 4].try_into().unwrap()) as usize);
        if rows.is_some_and(|rows| rows != len) { return Err(format!("a lane of {len} elements for {} rows", rows.unwrap())); }
        self.bytes(ptr, len.checked_mul(width).ok_or("a lane past its memory")?)
    }
}

fn words<'b, const N: usize, T>(bytes: &'b [u8], word: impl Fn([u8; N]) -> T + 'b) -> impl Iterator<Item = T> + 'b {
    bytes.chunks_exact(N).map(move |c| word(c.try_into().unwrap()))
}

/// A result column, as it accumulates.
pub(crate) enum Out {
    Int(Vec<i64>),
    Byte(Vec<u8>),
    Float(Vec<f64>),
    Unit(usize),
    Prod(Vec<Out>),
    List(Vec<usize>, Box<Out>),
    Sum(Vec<usize>, Vec<Out>),
}

impl Out {
    pub(crate) fn new(ty: &Type, rows: usize) -> Self {
        let all = |ts: &[Type], n| ts.iter().map(|t| Out::new(t, n)).collect();
        match ty {
            Type::Int => Out::Int(Vec::with_capacity(rows)),
            Type::Byte => Out::Byte(Vec::with_capacity(rows)),
            Type::Float => Out::Float(Vec::with_capacity(rows)),
            Type::Unit => Out::Unit(0),
            Type::Prod(ts) => Out::Prod(all(ts, rows)),
            Type::Sum(ts) => Out::Sum(Vec::with_capacity(rows), all(ts, 0)),
            Type::List(t) => Out::List(Vec::with_capacity(rows), Box::new(Out::new(t, 0))),
        }
    }

    /// Append `rows` rows.
    pub(crate) fn read(&mut self, rows: usize, lanes: &mut Lanes<'_>) -> Result<(), String> {
        match self {
            Out::Int(xs) => xs.extend(words(lanes.next(Some(rows), 8)?, i64::from_le_bytes)),
            Out::Byte(xs) => xs.extend_from_slice(lanes.next(Some(rows), 1)?),
            // Which NaN arithmetic gives depends on the machine, and on how the compiler ordered the
            // operands, which can differ between the vectorized rows of a batch and the last few.
            Out::Float(xs) => xs.extend(words(lanes.next(Some(rows), 8)?, |b| {
                let x = f64::from_le_bytes(b);
                if x.is_nan() { f64::NAN } else { x }
            })),
            Out::Unit(n) => *n += rows,
            Out::Prod(fields) => for f in fields { f.read(rows, lanes)?; },
            Out::List(ends, elems) => {
                let base = ends.last().copied().unwrap_or(0);
                let mut last = 0;
                for end in words(lanes.next(Some(rows), 4)?, u32::from_le_bytes) {
                    if end < last { return Err("list ends out of order".into()); }
                    last = end;
                    ends.push(base + end as usize);
                }
                elems.read(last as usize, lanes)?;
            }
            Out::Sum(tags, variants) => {
                let mut counts = [0; 256];
                for &t in lanes.next(Some(rows), 1)? {
                    counts[t as usize] += 1;
                    tags.push(t as usize);
                }
                if counts[variants.len()..].iter().any(|&n| n > 0) { return Err("a variant its type does not have".into()); }
                for (v, n) in variants.iter_mut().zip(counts) { v.read(n, lanes)?; }
            }
        }
        Ok(())
    }

    /// The column, in `heap`.
    pub(crate) fn finish(self, heap: &mut Heap<'_>) -> Handle {
        let all = |outs: Vec<Out>, h: &mut Heap<'_>| -> Vec<Handle> { outs.into_iter().map(|o| o.finish(h)).collect() };
        match self {
            Out::Int(xs) => heap.i64(xs),
            Out::Byte(xs) => heap.u8(xs),
            Out::Float(xs) => heap.f64(xs),
            Out::Unit(rows) => heap.unit(rows),
            Out::Prod(fields) => { let fields = all(fields, heap); heap.prod(fields) }
            Out::List(ends, elems) => { let elems = elems.finish(heap); heap.list_from_ends(ends, elems).unwrap() }
            Out::Sum(tags, variants) => { let variants = all(variants, heap); heap.sum_from_tags(tags, variants).unwrap() }
        }
    }
}
