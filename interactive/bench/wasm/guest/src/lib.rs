//! Core wasm32 guest with optional pre-negotiated entry points.
#![cfg(target_arch = "wasm32")]

mod kernels;
#[path = "../../sdk/src/layout.rs"]
mod layout;
use bytemuck::{cast_slice, cast_slice_mut, Pod};
use regex::bytes::{Regex, RegexBuilder};
use std::cell::RefCell;

#[used]
#[link_section = "ddir.scalar.v1"]
static MANIFEST: [u8; include_bytes!("../manifest.json").len()] =
    *include_bytes!("../manifest.json");

type Desc = [u32; 4];
#[derive(Default)]
struct State {
    area: Vec<u128>, // 16-byte alignment
    id: u32,
    re: Option<Regex>,
    floats: Vec<f64>,
    ints: Vec<i64>,
    highs: Vec<i64>,
    bytes: Vec<u8>,
    inner: Vec<u32>,
    outer: Vec<u32>,
    scratch: Vec<u8>,
}
thread_local! {static STATE: RefCell<State> = RefCell::default();}

#[no_mangle]
pub extern "C" fn reserve(size: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        s.area.resize((size as usize).div_ceil(16), 0);
        s.area.as_ptr() as u32
    })
}

struct Frame<'a>(&'a [u8]);
impl Frame<'_> {
    fn index(&self, offset: u32) -> usize {
        offset as usize - self.0.as_ptr() as usize
    }
    fn table(&self, at: u32, count: usize) -> &[Desc] {
        let i = self.index(at);
        cast_slice(&self.0[i..i + 16 * count])
    }
    fn read<T: Pod>(&self, d: Desc) -> &[T] {
        if d[3] == 0 {
            return &[];
        }
        let i = self.index(d[2]);
        cast_slice(&self.0[i..i + d[3] as usize])
    }
}
fn desc<T>(kind: u32, v: &[T]) -> Desc {
    [
        v.len() as u32,
        kind,
        if v.is_empty() { 0 } else { v.as_ptr() as u32 },
        std::mem::size_of_val(v) as u32,
    ]
}
fn rows<'a, T>(ends: &'a [u32], xs: &'a [T]) -> impl Iterator<Item = &'a [T]> {
    let mut start = 0;
    ends.iter().map(move |&z| {
        let row = &xs[start..z as usize];
        start = z as usize;
        row
    })
}

#[no_mangle]
pub extern "C" fn prepare(id: u32, params: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        s.id = id;
        if id == 5 {
            let f = Frame(cast_slice(&s.area));
            let bytes = f.read::<u8>(f.table(params, 3)[2]);
            let Ok(pattern) = std::str::from_utf8(bytes) else {
                return 2;
            };
            let Ok(re) = RegexBuilder::new(pattern).size_limit(2 << 20).build() else {
                return 3;
            };
            s.re = Some(re);
        }
        0
    })
}

#[no_mangle]
pub extern "C" fn eval(n: u32, input: u32, output: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        let f = Frame(cast_slice(&s.area));
        let o = f.index(output);
        let a = f.table(input, ((output - input) / 16) as usize);
        let mut d = [[0u32; 4]; 5];
        s.ints.clear();
        s.highs.clear();
        s.bytes.clear();
        s.inner.clear();
        s.outer.clear();
        macro_rules! int_rows {
            ($t:ty,$buf:ident,$kind:literal) => {{
                let rs = rows(f.read(a[1]), f.read::<$t>(a[2]));
                if s.id == 3 {
                    for row in rs {
                        let b = kernels::bounds(row);
                        s.bytes.push(b.is_some() as u8);
                        if let Some((lo, hi)) = b {
                            s.ints.push(lo);
                            s.highs.push(hi);
                        }
                    }
                    d[0] = desc(6, &s.bytes);
                    d[1] = [n - s.ints.len() as u32, 0, 0, 0];
                    d[2] = [s.ints.len() as u32, 4, 0, 0];
                    d[3] = desc(1, &s.ints);
                    d[4] = desc(1, &s.highs);
                    5
                } else {
                    for row in rs {
                        kernels::split(row, &mut s.$buf, |z| s.inner.push(z as u32));
                        s.outer.push(s.inner.len() as u32);
                    }
                    d[0] = desc(5, &s.outer);
                    d[1] = desc(5, &s.inner);
                    d[2] = desc($kind, &s.$buf);
                    3
                }
            }};
        }
        let count = match s.id {
            0..=2 | 8 => {
                s.floats.resize(n as usize, 0.);
                match s.id {
                    0 => kernels::score(f.read(a[1]), f.read(a[2]), &mut s.floats),
                    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                    8 => kernels::iterate_simd(f.read(a[1]), &mut s.floats),
                    1 => kernels::iterate(f.read(a[1]), &mut s.floats),
                    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                    8 => kernels::iterate(f.read(a[1]), &mut s.floats),
                    _ => {
                        let x = rows(f.read(a[1]), f.read(a[2]));
                        let y = rows(f.read(a[3]), f.read(a[4]));
                        for ((lhs, rhs), dst) in x.zip(y).zip(&mut s.floats) {
                            *dst = kernels::dot(lhs, rhs)
                        }
                    }
                }
                d[0] = desc(3, &s.floats);
                1
            }
            3 | 4 => {
                if a[2][1] == 2 {
                    int_rows!(u8, bytes, 2)
                } else {
                    int_rows!(i64, ints, 1)
                }
            }
            5 => {
                let re = s.re.as_ref().unwrap();
                if a[2][1] == 2 {
                    for row in rows(f.read(a[1]), f.read(a[2])) {
                        s.bytes.push(re.is_match(row) as u8)
                    }
                } else {
                    for row in rows(f.read(a[1]), f.read(a[2])) {
                        s.bytes
                            .push(kernels::matches_wide(re, row, &mut s.scratch) as u8)
                    }
                }
                d[0] = desc(2, &s.bytes);
                1
            }
            6 => {
                let mut j = 0;
                for &tag in f.read::<u8>(a[1]) {
                    s.ints.push(if tag == 0 {
                        0
                    } else {
                        j += 1;
                        if a[3][1] == 2 {
                            f.read::<u8>(a[3])[j - 1] as i64
                        } else {
                            f.read::<i64>(a[3])[j - 1]
                        }
                    });
                }
                d[0] = desc(1, &s.ints);
                1
            }
            9 => {
                d[0] = a[1];
                1
            }
            7 => {
                s.bytes.resize(n as usize, 1);
                d[0] = desc(2, &s.bytes);
                1
            }
            _ => return 4,
        };
        let bytes: &mut [u8] = cast_slice_mut(&mut s.area);
        bytes[o..o + 16 * count].copy_from_slice(cast_slice(&d[..count]));
        0
    })
}

#[cfg(feature = "boundary")]
mod boundary;

// The first column doubles as result storage. The host has already made a
// private copy of the input, so this never changes a borrowed Corgi column.
#[no_mangle]
pub extern "C" fn eval_f64_pair_v1(n: u32) -> u32 {
    pair(n, 0)
}

#[no_mangle]
pub extern "C" fn eval_f64_frame_v1(n: u32) -> u32 {
    pair(n, layout::FRAME)
}

fn pair(n: u32, skip: usize) -> u32 {
    STATE.with_borrow_mut(|s| {
        let n = n as usize;
        if n > layout::MAX_ROWS {
            return 1;
        }
        match s.id {
            9 => 0,
            0 => {
                let data: &mut [f64] = cast_slice_mut(&mut s.area[skip / 16..]);
                let (a, b) = data.split_at_mut(layout::SECOND / 8);
                for (x, y) in a[..n].iter_mut().zip(&b[..n]) {
                    *x = 0.7 * *x + 0.3 * y;
                }
                0
            }
            _ => 4,
        }
    })
}

#[no_mangle]
pub extern "C" fn eval_bytes_to_u8_v1(n: u32, len: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        let n = n as usize;
        if n > layout::MAX_ROWS {
            return 1;
        }
        let Some(re) = &s.re else { return 4 };
        let area: &mut [u8] = cast_slice_mut(&mut s.area);
        let (head, payload) = area.split_at_mut(layout::PAYLOAD);
        let (ends, mask) = head.split_at_mut(layout::FLAGS);
        let rows = rows(cast_slice(&ends[..4 * n]), &payload[..len as usize]);
        for (flag, row) in mask[..n].iter_mut().zip(rows) {
            *flag = re.is_match(row) as u8;
        }
        0
    })
}
