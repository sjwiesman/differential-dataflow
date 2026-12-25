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

const PATTERN: &str = "(jon|john|jane) [a-z]+th$";

/// `regex_match`, with its pattern compiled once. Gives only the matches, as every pattern compiles.
fn regex_match(h: &mut Heap<'_>, x: Handle) -> Handle {
    static REGEX: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(PATTERN).unwrap());
    let (a, b) = h.unpair(x);
    h.release(b);
    let (a, a_bytes) = h.split_list(a);
    let out = {
        let xs = h.mask(&a_bytes);
        let mut i = 0;
        a.ends().map(|p| REGEX.is_match(std::str::from_utf8(&xs[std::mem::replace(&mut i, p)..p]).unwrap()) as u8).collect()
    };
    h.release(a_bytes);
    h.u8(out)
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

    // What the first call for a pattern costs, and what calls would cost if none were kept.
    let first = {
        let f = load(&wasm, Options::default()).unwrap().into_iter().find(|f| f.name() == "regex_match").unwrap();
        let call = || { let mut h = Heap::new(); let x = names_and_patterns(&mut h, 1, 1); let t = Instant::now(); std::hint::black_box(f.eval(&mut h, x)); t.elapsed() };
        [call(), call()]
    };
    let compiling = Instant::now();
    #[allow(clippy::regex_creation_in_loops)]
    for _ in 0..100 { std::hint::black_box(regex::Regex::new(PATTERN).unwrap()); }
    println!("regex_match of one row: {:?}, then {:?}. Compiling natively: {:?}\n", first[0], first[1], compiling.elapsed() / 100);

    type Body = fn(&mut Heap<'_>, Handle) -> Handle;
    let natives: [(&str, Body); 4] = [("mix", mix), ("haversine", haversine), ("jaro_winkler", jaro_winkler), ("regex_match", regex_match)];
    println!("{:<14}{:>9}{:>10}{:>10}{:>10}{:>16}", "ns/row", "rows", "native", modes[0].0, modes[1].0, modes[2].0);
    for (name, body) in natives {
        let functions = modes.each_ref().map(|(_, fs)| fs.iter().find(|f| f.name() == name).unwrap());
        let native = Native { input: functions[2].input().clone(), output: functions[2].output().clone(), body };
        for rows in [1, 10, 100, 10_000, 1_000_000] {
            let input = corgi::build(|h| if name == "regex_match" { names_and_patterns(h, rows, 1) } else { column(h, native.input(), rows, 1) }).unwrap();
            // They are the same function, which is what makes the times worth comparing.
            let run = |f: &dyn HostKernel| {
                let mut heap = Heap::new();
                let x = input.import(&mut heap);
                let out = f.eval(&mut heap, x);
                corgi::publish(&mut heap, out).unwrap()
            };
            let (a, b) = (run(&native), run(&**functions[2]));
            if name == "regex_match" { assert_eq!(a.root().ints(), b.root().child(0).unwrap().ints()) }
            else if native.output == Shape::Int { assert_eq!(a, b) } else {
                assert!(a.root().floats().iter().zip(b.root().floats()).all(|(a, b)| (a - b).abs() <= 1e-9 * a.abs()));
            }
            let [x, y, z] = functions.map(|f| time(&**f, &input));
            if name == "regex_match" && rows == 10_000 {
                let varied = corgi::build(|h| names_and_patterns(h, rows, 10)).unwrap();
                println!("{:<14}{rows:>9}{:>10}{:>10.1}{:>10.1}", "  10 patterns", "", time(&**functions[0], &varied), time(&**functions[1], &varied));
            }
            println!("{name:<14}{rows:>9}{:>10.1}{x:>10.1}{y:>10.1}{z:>16.1}", time(&native, &input));
        }
    }
}

/// Names, each beside one of `patterns` patterns, that take turns.
fn names_and_patterns(h: &mut Heap<'_>, rows: usize, patterns: usize) -> Handle {
    let names = column(h, &Shape::List(Box::new(Shape::Int)), rows, 1);
    let (mut ends, mut bytes) = (Vec::new(), Vec::new());
    for i in 0..rows {
        bytes.extend_from_slice(PATTERN.as_bytes());
        // Alternatives that no name has, so that every pattern gives the same answer.
        bytes.extend(std::iter::repeat_n(b"|#".as_slice(), i % patterns).flatten());
        ends.push(bytes.len());
    }
    let texts = h.u8(bytes);
    let texts = h.list_from_ends(ends, texts).unwrap();
    h.prod([names, texts])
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
