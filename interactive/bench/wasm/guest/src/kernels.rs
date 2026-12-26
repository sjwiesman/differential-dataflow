//! Same scalar rules in the Wasm artifact and native controls.
pub fn score(a: &[f64], b: &[f64], out: &mut [f64]) {
    for ((x, y), dst) in a.iter().zip(b).zip(out) {
        *dst = 0.7 * x + 0.3 * y;
    }
}

// A compute-heavy control with a loop-carried dependence within each lane.
pub fn iterate(a: &[f64], out: &mut [f64]) {
    for (src, dst) in a.iter().zip(out) {
        let mut x = *src;
        for _ in 0..64 {
            x = 3.9 * x * (1.0 - x);
        }
        *dst = x;
    }
}

pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn bounds<T: Ord + Copy + Into<i64>>(xs: &[T]) -> Option<(i64, i64)> {
    let first = *xs.first()?;
    let (lo, hi) = xs
        .iter()
        .fold((first, first), |(lo, hi), &x| (x.min(lo), hi.max(x)));
    Some((lo.into(), hi.into()))
}

// Split at every ASCII space, preserving empty fields and arbitrary integers.
pub fn split<T: Copy + Into<i64>>(row: &[T], bytes: &mut Vec<T>, mut end: impl FnMut(usize)) {
    for part in row.split(|&v| v.into() == 32) {
        bytes.extend_from_slice(part);
        end(bytes.len());
    }
}

#[cfg(target_arch = "wasm32")]
pub fn matches_wide(re: &regex::bytes::Regex, xs: &[i64], scratch: &mut Vec<u8>) -> bool {
    scratch.clear();
    for &x in xs {
        let Ok(b) = u8::try_from(x) else { return false };
        scratch.push(b);
    }
    re.is_match(scratch)
}

// Independent lanes let the engine overlap the dependent multiplies in each orbit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub fn iterate_simd(a: &[f64], out: &mut [f64]) {
    use std::arch::wasm32::*;
    let (input, tail) = a.as_chunks::<16>();
    let (output, rest) = out.as_chunks_mut::<16>();
    for (xs, ys) in input.iter().zip(output) {
        let mut lanes: [v128; 8] = std::array::from_fn(|i| f64x2(xs[2 * i], xs[2 * i + 1]));
        for _ in 0..64 {
            for v in &mut lanes {
                *v = f64x2_mul(
                    f64x2_mul(f64x2_splat(3.9), *v),
                    f64x2_sub(f64x2_splat(1.), *v),
                );
            }
        }
        for (dst, v) in ys.as_chunks_mut::<2>().0.iter_mut().zip(lanes) {
            dst[0] = f64x2_extract_lane::<0>(v);
            dst[1] = f64x2_extract_lane::<1>(v);
        }
    }
    iterate(tail, rest)
}
