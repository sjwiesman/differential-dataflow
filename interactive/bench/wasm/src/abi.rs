//! Recursive column transfer. The manifest fixes the descriptor preorder.
use bytemuck::{bytes_of, cast_slice, cast_slice_mut, try_cast_slice};
use corgi::{Handle, Heap, IntLane, NumOp, OffsRef, Shape};
use wasmtime::{bail, ensure, Error, Result};

#[cfg(not(target_endian = "little"))]
compile_error!("The spike requires a little-endian host");

pub const TABLE: usize = 16;
type Desc = [u32; 4];
#[derive(Debug)]
pub struct Full;
impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("exchange area full")
    }
}
impl std::error::Error for Full {}

pub fn nodes(s: &Shape) -> Result<usize> {
    Ok(match s {
        Shape::Opaque(_) => bail!("opaque shape"),
        Shape::List(elem) => 1 + nodes(elem)?,
        Shape::Prod(fs) | Shape::Sum(fs) => {
            ensure!(!fs.is_empty() && fs.len() <= 256, "invalid arity");
            fs.iter().try_fold(1, |n, f| nodes(f).map(|m| m + n))?
        }
        _ => 1,
    })
}

pub fn unweave(h: &mut Heap, x: Handle) -> Handle {
    static GRAPH: std::sync::OnceLock<corgi::Graph<NumOp>> = std::sync::OnceLock::new();
    let g = GRAPH.get_or_init(|| corgi::parse_ml("input unweave").unwrap());
    let list = h.list_stride(h.rows(&x), 1, x).unwrap();
    h.eval(g, list).unwrap()
}

pub struct Writer<'a> {
    pub memory: &'a mut [u8],
    pub base: u32,
    pub pos: usize,
    pub next: usize,
}
impl Writer<'_> {
    fn buffer(&mut self, n: usize) -> Result<&mut [u8]> {
        let start = self.pos;
        self.pos = (start + n).next_multiple_of(16);
        self.memory
            .get_mut(start..start + n)
            .ok_or_else(|| Error::new(Full))
    }
    fn child(&mut self, h: &mut Heap, x: Handle, s: &Shape) -> Result<()> {
        let r = self.column(h, &x, s);
        h.release(x);
        r
    }
    pub fn column(&mut self, h: &mut Heap, x: &Handle, shape: &Shape) -> Result<()> {
        let n = h.rows(x);
        let offset = self.pos;
        let idx = self.next;
        self.next += TABLE;
        let (kind, len) = match shape {
            Shape::Unit => (0, 0),
            Shape::Float => {
                self.buffer(n * 8)?.copy_from_slice(cast_slice(h.floats(x)));
                (3, n * 8)
            }
            Shape::Int => {
                let lane = h.int_reader(x).lane();
                match lane {
                    IntLane {
                        base: 0,
                        offs: OffsRef::U8(bytes),
                    } => {
                        self.buffer(n)?.copy_from_slice(bytes);
                        (2, n)
                    }
                    _ => {
                        let words: &mut [i64] = cast_slice_mut(self.buffer(n * 8)?);
                        corgi::with_offsets!(lane, |xs| {
                            for (dst, &v) in words.iter_mut().zip(xs) {
                                *dst = lane.value(v)
                            }
                        });
                        (1, n * 8)
                    }
                }
            }
            Shape::Prod(fs) => {
                for (i, s) in fs.iter().enumerate() {
                    let child = h.field_of(x, i);
                    self.child(h, child, s)?;
                }
                (4, 0)
            }
            Shape::List(elem) => {
                let dst: &mut [u32] = cast_slice_mut(self.buffer(n * 4)?);
                let copy = h.share(x);
                let (ends, values) = h.split_list(copy);
                for (to, end) in dst.iter_mut().zip(ends.ends()) {
                    *to = end.try_into()?
                }
                self.child(h, values, elem)?;
                (5, n * 4)
            }
            Shape::Sum(fs) => {
                let dst = self.buffer(n)?;
                let copy = h.share(x);
                let unpack = unweave(h, copy);
                let tag_list = h.field_of(&unpack, 0);
                let (_, tags) = h.split_list(tag_list);
                for (to, &tag) in dst.iter_mut().zip(h.ints(&tags).iter()) {
                    *to = tag.try_into()?
                }
                h.release(tags);
                for (i, s) in fs.iter().enumerate() {
                    let child = h.field_of(&unpack, i + 1);
                    let (_, values) = h.split_list(child);
                    if let Err(error) = self.child(h, values, s) {
                        h.release(unpack);
                        return Err(error);
                    }
                }
                h.release(unpack);
                (6, n)
            }
            _ => bail!("invalid input"),
        };
        let d: Desc = [
            n.try_into()?,
            kind,
            if len == 0 {
                0
            } else {
                self.base + offset as u32
            },
            len.try_into()?,
        ];
        self.memory[idx..idx + TABLE].copy_from_slice(bytes_of(&d));
        Ok(())
    }
}

pub struct Reader<'a> {
    pub memory: &'a [u8],
    pub next: usize,
    pub remaining: usize,
}
impl Reader<'_> {
    pub fn column(&mut self, h: &mut Heap, shape: &Shape, expected: usize) -> Result<Handle> {
        let raw = self
            .memory
            .get(self.next..self.next + TABLE)
            .ok_or_else(|| Error::msg("missing result descriptor"))?;
        let [count, kind, offset, len]: Desc = bytemuck::pod_read_unaligned(raw);
        self.next += TABLE;
        let (n, start, len) = (count as usize, offset as usize, len as usize);
        ensure!(n == expected, "incorrect result count {n} != {expected}");
        ensure!(n <= self.remaining, "too many decoded elements");
        self.remaining -= n;
        let b = self
            .memory
            .get(start..start + len)
            .ok_or_else(|| Error::msg("invalid guest buffer"))?;
        let malformed = || Error::msg("misaligned guest buffer");
        Ok(match (shape, kind) {
            (Shape::Unit, 0) if len == 0 => h.unit(n),
            (Shape::Int, 1) if len == 8 * n => {
                h.i64(try_cast_slice(b).map_err(|_| malformed())?.to_vec())
            }
            (Shape::Int, 2) if len == n => h.u8(b.to_vec()),
            (Shape::Float, 3) if len == 8 * n => {
                h.f64(try_cast_slice(b).map_err(|_| malformed())?.to_vec())
            }
            (Shape::Prod(fs), 4) if len == 0 => {
                let fields = fs
                    .iter()
                    .map(|s| self.column(h, s, n))
                    .collect::<Result<Vec<_>>>()?;
                h.prod(fields)
            }
            (Shape::List(elem), 5) if len == 4 * n => {
                let xs: &[u32] = try_cast_slice(b).map_err(|_| malformed())?;
                ensure!(xs.is_sorted(), "decreasing list ends");
                let child = self.column(h, elem, xs.last().copied().unwrap_or(0) as usize)?;
                h.list_from_ends(xs.iter().map(|&x| x as usize).collect(), child)
                    .map_err(Error::msg)?
            }
            (Shape::Sum(fs), 6) if len == n => {
                let mut counts = vec![0; fs.len()];
                for &t in b {
                    *counts
                        .get_mut(t as usize)
                        .ok_or_else(|| Error::msg("invalid tag"))? += 1;
                }
                let lanes = fs
                    .iter()
                    .zip(counts)
                    .map(|(s, k)| self.column(h, s, k))
                    .collect::<Result<Vec<_>>>()?;
                h.sum_from_tags(b.iter().map(|&x| x as usize).collect(), lanes)
                    .map_err(Error::msg)?
            }
            _ => bail!("bad result encoding {kind} or length {len} for {shape}"),
        })
    }
}

#[test]
fn reject_invalid_results() {
    let mut h = Heap::new();
    let mut reject = |shape: Shape, frame: &[u32]| {
        let mut r = Reader {
            memory: cast_slice(frame),
            next: 0,
            remaining: 100,
        };
        assert!(r.column(&mut h, &shape, 2).is_err());
    };
    reject(Shape::Int, &[1, 2, 16, 1, 0]); // count
    reject(Shape::Int, &[2, 2, u32::MAX, 2]); // pointer
    reject(Shape::Float, &[2, 1, 16, 16, 0, 0, 0, 0]); // type
    reject(Shape::Sum(vec![Shape::Unit, Shape::Int]), &[2, 6, 16, 2, 2]); // tag
    reject(Shape::List(Box::new(Shape::Int)), &[2, 5, 16, 8, 2, 1]); // decreasing ends
}
