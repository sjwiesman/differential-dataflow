//! Bench-only exports. No host callbacks, allocator calls, or data-dependent loops in the probes.
use super::STATE;
use bytemuck::cast_slice_mut;

#[no_mangle]
pub extern "C" fn ping() {}

#[no_mangle]
pub extern "C" fn probe(n: u32, input: u32, output: u32) -> u32 {
    n ^ input ^ output
}

// Experimental layout for (f64, f64) -> f64. All three parameters are i32
// as in eval. Result storage is the first input, owned by the guest. Passes
// 0, 1 and 2 implement projection, weighted score and a chain of two scores.
#[no_mangle]
pub extern "C" fn fixed(n: u32, base: u32, passes: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        if s.area.as_ptr() as u32 != base || passes > 2 {
            return 1;
        }
        let data: &mut [f64] = cast_slice_mut(&mut s.area[..n as usize]);
        let (a, b) = data.split_at_mut(n as usize);
        for _ in 0..passes {
            for (x, y) in a.iter_mut().zip(b.iter()) {
                *x = 0.7 * *x + 0.3 * y;
            }
        }
        0
    })
}
