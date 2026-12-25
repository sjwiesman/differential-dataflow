//! Nanoseconds per row of the example functions: in WebAssembly, and as native host kernels.
//!
//! `(cd interactive/wasm/examples/udfs && cargo build --release)`, then
//! `cargo run --release -p ddir-wasm --example bench`.

use std::time::{Duration, Instant};

use corgi::{Handle, Heap, HostKernel, Shape, ValidatedValue};
use ddir_wasm::{load, Failure, Options};

struct Native { input: Shape, output: Shape, body: fn(&mut Heap<'_>, Handle) -> Handle }
impl HostKernel for Native {
    fn name(&self) -> &str { "native" }
    fn input(&self) -> &Shape { &self.input }
    fn output(&self) -> &Shape { &self.output }
    fn eval(&self, h: &mut Heap<'_>, x: Handle) -> Handle { (self.body)(h, x) }
}

fn mix(h: &mut Heap<'_>, x: Handle) -> Handle {
    let (a, b) = h.unpair(x);
    let out = h.ints(&a).iter().zip(h.ints(&b).iter()).map(|(&a, &b)| (a.wrapping_mul(3) ^ b).wrapping_add(a >> 7)).collect();
    h.release(a);
    h.release(b);
    h.i64(out)
}

fn haversine(h: &mut Heap<'_>, x: Handle) -> Handle {
    let (a, b) = h.unpair(x);
    let ((a0, a1), (b0, b1)) = (h.unpair(a), h.unpair(b));
    let [p, q, r, s] = [&a0, &a1, &b0, &b1].map(|v| h.floats(v));
    let half = |from: f64, to: f64| ((to - from).to_radians() / 2.0).sin().powi(2);
    let out = (0..p.len()).map(|i| {
        let chord = half(p[i], r[i]) + p[i].to_radians().cos() * r[i].to_radians().cos() * half(q[i], s[i]);
        2.0 * 6371.0 * chord.sqrt().asin()
    }).collect();
    for v in [a0, a1, b0, b1] { h.release(v); }
    h.f64(out)
}

fn jaro_winkler(h: &mut Heap<'_>, x: Handle) -> Handle {
    let (a, b) = h.unpair(x);
    let ((a, a_bytes), (b, b_bytes)) = (h.split_list(a), h.split_list(b));
    let out = {
        let (xs, ys) = (h.mask(&a_bytes), h.mask(&b_bytes));
        let (mut i, mut j) = (0, 0);
        a.ends().zip(b.ends()).map(|(p, q)| {
            let (s, t) = (&xs[std::mem::replace(&mut i, p)..p], &ys[std::mem::replace(&mut j, q)..q]);
            strsim::jaro_winkler(std::str::from_utf8(s).unwrap(), std::str::from_utf8(t).unwrap())
        }).collect()
    };
    h.release(a_bytes);
    h.release(b_bytes);
    h.f64(out)
}

/// The fastest of several timings of `f` over `input`, per row.
fn time(f: &dyn HostKernel, input: &ValidatedValue<'_>) -> f64 {
    let mut best = Duration::MAX;
    let start = Instant::now();
    let mut runs = 0;
    while runs < 5 || start.elapsed() < Duration::from_millis(250) {
        let mut heap = Heap::new();
        let x = input.import(&mut heap);
        let t = Instant::now();
        let out = std::hint::black_box(f.eval(&mut heap, x));
        best = best.min(t.elapsed());
        heap.release(out);
        runs += 1;
    }
    best.as_nanos() as f64 / input.len() as f64
}

fn main() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/udfs/target/wasm32-unknown-unknown/release/udfs.wasm");
    let wasm = std::fs::read(path).expect("build examples/udfs first");
    let start = Instant::now();
    let modes = [
        ("wasm", Options::default()),
        ("no fuel", Options { fuel: None, ..Options::default() }),
        ("no fuel, panic", Options { fuel: None, failure: Failure::Panic, ..Options::default() }),
    ].map(|(name, options)| (name, load(&wasm, options).unwrap()));
    println!("compiled {} KiB in {:?} a time\n", wasm.len() >> 10, start.elapsed() / 3);

    let natives: [(&str, fn(&mut Heap<'_>, Handle) -> Handle); 3] = [("mix", mix), ("haversine", haversine), ("jaro_winkler", jaro_winkler)];
    println!("{:<14}{:>9}{:>10}{:>10}{:>10}{:>16}", "ns/row", "rows", "native", modes[0].0, modes[1].0, modes[2].0);
    for (name, body) in natives {
        let functions = modes.each_ref().map(|(_, fs)| fs.iter().find(|f| f.name() == name).unwrap());
        let native = Native { input: functions[2].input().clone(), output: functions[2].output().clone(), body };
        for rows in [1, 10, 100, 10_000, 1_000_000] {
            let input = corgi::build(|h| column(h, native.input(), rows, 1)).unwrap();
            // They are the same function, which is what makes the times worth comparing.
            let run = |f: &dyn HostKernel| {
                let mut heap = Heap::new();
                let x = input.import(&mut heap);
                let out = f.eval(&mut heap, x);
                corgi::publish(&mut heap, out).unwrap()
            };
            let (a, b) = (run(&native), run(&**functions[2]));
            if native.output == Shape::Int { assert_eq!(a, b) } else {
                assert!(a.root().floats().iter().zip(b.root().floats()).all(|(a, b)| (a - b).abs() <= 1e-9 * a.abs()));
            }
            let [x, y, z] = functions.map(|f| time(&**f, &input));
            println!("{name:<14}{rows:>9}{:>10.1}{x:>10.1}{y:>10.1}{z:>16.1}", time(&native, &input));
        }
    }
}

/// Integers under a million, coordinates, and names.
fn column(h: &mut Heap<'_>, shape: &Shape, rows: usize, seed: usize) -> Handle {
    let mix = |i: usize| (i + seed).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 20;
    match shape {
        Shape::Int => h.i64((0..rows).map(|i| (mix(i) % 1_000_000) as i64).collect()),
        Shape::Float => h.f64((0..rows).map(|i| (mix(i) % 170_000) as f64 / 1000.0 - 85.0).collect()),
        Shape::Prod(fields) => { let fields: Vec<_> = fields.iter().enumerate().map(|(i, f)| column(h, f, rows, seed * 10 + i)).collect(); h.prod(fields) }
        Shape::List(_) => {
            let names = ["jon smith", "john smith", "jane doe", "maria hernandez", "wei zhang", "alexandra papadopoulos"];
            let (mut ends, mut bytes) = (Vec::new(), Vec::new());
            for i in 0..rows { bytes.extend_from_slice(names[mix(i) % names.len()].as_bytes()); ends.push(bytes.len()); }
            let bytes = h.u8(bytes);
            h.list_from_ends(ends, bytes).unwrap()
        }
        other => unreachable!("{other}"),
    }
}
