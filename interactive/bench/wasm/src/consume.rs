//! Evaluate a row-local Corgi continuation before the guest can be reused.
//! Only the final, owned leaf can escape this scope.
use corgi::{CmpOp, NodeRef, Pred, Scalar};
use corgi::{Graph, Handle, Heap, IntLane, Limits, NumOp, OffsRef, Shape, ValidatedValue};
use wasmtime::{ensure, Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// Copy the guest result into the caller's heap before evaluating the expression.
    Copy,
    /// Evaluate against guest memory if the layout supports a scoped borrow.
    Borrow,
    /// Lower immediate comparisons directly over the borrowed slice.
    Direct,
    /// The same lowering after copying, to isolate the cost of ownership.
    CopyDirect,
}
impl Handoff {
    pub(crate) fn borrows(self) -> bool {
        matches!(self, Self::Borrow | Self::Direct)
    }
}

pub(super) struct Consumer {
    pub mode: Handoff,
    graph: Graph<NumOp>,
    pub(super) comparison: Option<(Pred, Scalar)>,
    pub output: Shape,
}

impl Consumer {
    pub fn new(input: &Shape, ml: &str, mode: Handoff) -> Result<Self> {
        let g = corgi::parse_ml(ml).map_err(Error::msg)?;
        let graph = corgi::compile(g, input)
            .map_err(Error::msg)?
            .graph()
            .clone();
        let output = corgi::shape_of(&graph, input).map_err(Error::msg)?;
        ensure!(
            matches!(output, Shape::Int | Shape::Float),
            "continuation must return a scalar numeric leaf"
        );
        // Match the compiled Corgi instruction, never the source spelling.
        let comparison = if matches!(mode, Handoff::Direct | Handoff::CopyDirect)
            && graph.node_count() == 2
            && graph.output() == 1
        {
            let mut nodes = graph.nodes();
            match (nodes.next(), nodes.next()) {
                (
                    Some(NodeRef::Input),
                    Some(NodeRef::Op(NumOp::Cmp(CmpOp::RelImm(pred, c)), 0)),
                ) => Some((*pred, *c)),
                _ => None,
            }
        } else {
            None
        };
        Ok(Self {
            comparison,
            mode,
            graph,
            output,
        })
    }
    pub fn owned(&self, h: &mut Heap, x: Handle) -> Result<Handle> {
        if let Some((pred, c)) = self.comparison {
            let mask = match c {
                Scalar::Int(bound) => match h.int_reader(&x).lane() {
                    IntLane {
                        base: 0,
                        offs: OffsRef::U8(bytes),
                    } => compare_bytes(bytes, pred, bound),
                    _ => return h.eval(&self.graph, x).map_err(Error::msg),
                },
                Scalar::Float(_) => compare_float(h.floats(&x), pred, c.as_float().unwrap()),
            };
            h.release(x);
            return Ok(h.u8(mask));
        }
        h.eval(&self.graph, x).map_err(Error::msg)
    }
    pub fn bytes(&self, outer: &mut Heap, bytes: &[u8]) -> Result<Handle> {
        if let Some((pred, Scalar::Int(c))) = self.comparison {
            return Ok(outer.u8(compare_bytes(bytes, pred, c)));
        }
        let mut h = Heap::new();
        let x = h.borrow_ints(IntLane {
            base: 0,
            offs: OffsRef::U8(bytes),
        });
        ensure!(
            matches!(h.int_reader(&x).lane().offs,OffsRef::U8(xs) if xs.as_ptr()==bytes.as_ptr()),
            "mask import copied"
        );
        self.scoped(outer, &mut h, x)
    }
    pub fn floats(&self, outer: &mut Heap, frame: &mut [u8], n: usize) -> Result<Handle> {
        // The host supplies trusted metadata after the call. Only the payload
        // is guest data. An aligned dense frame imports into Corgi by reference.
        let (header, data) = frame.split_at_mut(crate::layout::FRAME);
        if let Some((pred, c)) = self.comparison {
            return Ok(outer.u8(compare_float(
                bytemuck::cast_slice(data),
                pred,
                c.as_float().unwrap(),
            )));
        }
        header.copy_from_slice(bytemuck::cast_slice(&[
            u64::from_le_bytes(*b"CORGIAR2"),
            n as u64,
            0,
            2,
        ]));
        let addr = data.as_ptr();
        let value = ValidatedValue::load(
            frame,
            Limits {
                input_bytes: frame.len(),
                nodes: 1,
                rows: n,
                loaded_bytes: frame.len() + 4096,
                depth: 1,
            },
        )
        .map_err(Error::msg)?;
        let mut h = Heap::new();
        let x = value.import(&mut h);
        ensure!(
            h.floats(&x).as_ptr().cast::<u8>() == addr,
            "float import copied"
        );
        self.scoped(outer, &mut h, x)
    }
    fn scoped(&self, outer: &mut Heap, h: &mut Heap, x: Handle) -> Result<Handle> {
        let result = self.owned(h, x)?;
        // This also covers projections of the original borrowed input.
        // No handle from the short-lived heap may enter the caller's heap.
        let owned = match self.output {
            Shape::Float => outer.f64(h.floats(&result).to_vec()),
            Shape::Int => match h.int_reader(&result).lane() {
                IntLane {
                    base: 0,
                    offs: OffsRef::U8(bytes),
                } => outer.u8(bytes.to_vec()),
                _ => outer.i64(h.ints(&result).into_owned()),
            },
            _ => unreachable!(),
        };
        h.release(result);
        Ok(owned)
    }
}

// Dispatch once per column so LLVM can vectorize each comparison.
// Float keys follow Corgi's total order, including NaN payloads and signed zero.
fn compare<T: Ord + Copy>(xs: impl Iterator<Item = T>, pred: Pred, c: T) -> Vec<u8> {
    match pred {
        Pred::Eq => xs.map(|x| (x == c) as u8).collect(),
        Pred::Ne => xs.map(|x| (x != c) as u8).collect(),
        Pred::Lt => xs.map(|x| (x < c) as u8).collect(),
        Pred::Le => xs.map(|x| (x <= c) as u8).collect(),
        Pred::Gt => xs.map(|x| (x > c) as u8).collect(),
        Pred::Ge => xs.map(|x| (x >= c) as u8).collect(),
    }
}
fn compare_float(xs: &[f64], pred: Pred, c: f64) -> Vec<u8> {
    let key = |x: f64| {
        let bits = x.to_bits();
        bits ^ (((bits as i64 >> 63) as u64) | (1 << 63))
    };
    compare(xs.iter().copied().map(key), pred, key(c))
}
fn compare_bytes(xs: &[u8], pred: Pred, c: i64) -> Vec<u8> {
    compare(xs.iter().copied().map(i64::from), pred, c)
}
