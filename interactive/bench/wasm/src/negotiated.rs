//! Optional column layouts. The module advertises per-function capabilities.
//! The host checks the logical signature and chooses an entry point once.
use super::{Consumer, Guest, Signature, AREA};
use crate::layout::{FLAGS, PAYLOAD, SECOND};
use corgi::{Handle, Heap, IntLane, OffsRef, Shape};
use wasmtime::{ensure, Instance, Module, Result, Store, StoreLimits, TypedFunc};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Layout {
    #[default]
    Generic,
    F64Pair,
    F64Frame,
    BytesToU8,
}

impl Layout {
    pub(super) fn select(sig: &Signature, module: &Module) -> Result<Self> {
        let mut selected = Self::Generic;
        for name in &sig.layouts {
            let (layout, valid, arity) = match name.as_str() {
                "f64_pair_v1" | "f64_frame_v1" => (
                    if name == "f64_pair_v1" {
                        Self::F64Pair
                    } else {
                        Self::F64Frame
                    },
                    sig.args == [Shape::Float, Shape::Float] && sig.result == Shape::Float,
                    1,
                ),
                "bytes_to_u8_v1" => (
                    Self::BytesToU8,
                    sig.args == [Shape::List(Box::new(Shape::Int))] && sig.result == Shape::Int,
                    2,
                ),
                _ => continue,
            };
            ensure!(valid, "incompatible layout {name} for {}", sig.name);
            super::check_export(module, &format!("eval_{name}"), arity)?;
            if selected == Self::Generic {
                selected = layout
            }
        }
        Ok(selected)
    }
    pub(super) fn resolve(
        self,
        instance: &Instance,
        store: &mut Store<StoreLimits>,
    ) -> Result<Entry> {
        Ok(match self {
            Self::Generic => Entry::Generic,
            Self::F64Pair => Entry::Pair(instance.get_typed_func(store, "eval_f64_pair_v1")?, 0),
            Self::F64Frame => Entry::Pair(
                instance.get_typed_func(store, "eval_f64_frame_v1")?,
                crate::layout::FRAME,
            ),
            Self::BytesToU8 => Entry::Bytes(instance.get_typed_func(store, "eval_bytes_to_u8_v1")?),
        })
    }
}
pub(super) enum Entry {
    Generic,
    Pair(TypedFunc<u32, u32>, usize),
    Bytes(TypedFunc<(u32, u32), u32>),
}
impl Guest {
    // None means the input requires the general representation. Decide
    // before calling the guest, so no batch runs twice on a trap or error.
    pub(super) fn specialized(
        &mut self,
        h: &mut Heap,
        x: &Handle,
        n: usize,
        metered: bool,
        consumer: Option<&Consumer>,
    ) -> Result<Option<Handle>> {
        let base = self.base as usize;
        match &self.entry {
            Entry::Generic => Ok(None),
            Entry::Pair(eval, skip) => {
                let area = &mut self.memory.data_mut(&mut self.store)[base..][..AREA];
                for (i, offset) in [0, SECOND].into_iter().enumerate() {
                    let field = h.field_of(x, i);
                    area[*skip + offset..][..n * 8]
                        .copy_from_slice(bytemuck::cast_slice(h.floats(&field)));
                    h.release(field);
                }
                if metered {
                    self.store.set_fuel(super::FUEL)?
                }
                let status = eval.call(&mut self.store, n as u32)?;
                self.calls += 1;
                ensure!(status == 0, "pair guest status {status}");
                // A call can grow memory. Reborrow, retaining only the offset.
                let frame = &mut self.memory.data_mut(&mut self.store)[base..][..*skip + n * 8];
                if let Some(c) = consumer.filter(|c| c.mode.borrows() && *skip != 0) {
                    let result = c.floats(h, frame, n)?;
                    self.borrowed_calls += 1;
                    return Ok(Some(result));
                }
                let y = h.f64(bytemuck::cast_slice(&frame[*skip..]).to_vec());
                Ok(Some(match consumer {
                    Some(c) => c.owned(h, y)?,
                    None => y,
                }))
            }
            Entry::Bytes(eval) => {
                let col = h.field_of(x, 0);
                let (ends, values) = h.split_list(col);
                let len = match h.int_reader(&values).lane() {
                    IntLane {
                        base: 0,
                        offs: OffsRef::U8(bytes),
                    } if bytes.len() <= AREA - PAYLOAD => {
                        let area = &mut self.memory.data_mut(&mut self.store)[base..][..AREA];
                        let dst: &mut [u32] = bytemuck::cast_slice_mut(&mut area[..4 * n]);
                        for (to, end) in dst.iter_mut().zip(ends.ends()) {
                            // Ends are bounded by the checked byte count.
                            *to = end as u32;
                        }
                        area[PAYLOAD..][..bytes.len()].copy_from_slice(bytes);
                        bytes.len()
                    }
                    _ => {
                        h.release(values);
                        return Ok(None);
                    }
                };
                h.release(values);
                if metered {
                    self.store.set_fuel(super::FUEL)?
                }
                let status = eval.call(&mut self.store, (n as u32, len as u32))?;
                self.calls += 1;
                ensure!(status == 0, "byte guest status {status}");
                let flags = &self.memory.data(&self.store)[base + FLAGS..][..n];
                if let Some(c) = consumer.filter(|c| c.mode.borrows()) {
                    let result = c.bytes(h, flags)?;
                    self.borrowed_calls += 1;
                    return Ok(Some(result));
                }
                let y = h.u8(flags.to_vec());
                Ok(Some(match consumer {
                    Some(c) => c.owned(h, y)?,
                    None => y,
                }))
            }
        }
    }
}
