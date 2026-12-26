//! In-process Corgi benchmark. Every path imports the same published columns.
#[path = "bench/borrow.rs"]
mod borrow;
#[path = "../../guest/src/kernels.rs"]
mod kernels;
#[path = "bench/server.rs"]
mod server;
use corgi::{Graph, Handle, Heap, HostKernel, HostOp, IntLane, NumOp, OffsRef, Root, Shape};
use ddir_wasm_spike::{engine, Package};
use std::{hint::black_box, sync::Arc, time::Instant};

struct Native {
    name: &'static str,
    input: Shape,
    output: Shape,
    re: Option<regex::bytes::Regex>,
}

fn slices<'a, T>(
    ends: impl Iterator<Item = usize> + 'a,
    data: &'a [T],
) -> impl Iterator<Item = &'a [T]> {
    let mut start = 0;
    ends.map(move |z| {
        let part = &data[start..z];
        start = z;
        part
    })
}

impl HostKernel for Native {
    fn name(&self) -> &str {
        self.name
    }
    fn input(&self) -> &Shape {
        &self.input
    }
    fn output(&self) -> &Shape {
        &self.output
    }
    fn eval(&self, h: &mut Heap, x: Handle) -> Handle {
        let n = h.rows(&x);
        let a = h.field_of(&x, 0);
        let out = match self.name {
            "transfer" => a,
            "score" | "iterate" | "iterate_simd" => {
                let mut v = vec![0.; n];
                if self.name == "score" {
                    let b = h.field_of(&x, 1);
                    kernels::score(h.floats(&a), h.floats(&b), &mut v);
                    h.release(b);
                } else {
                    kernels::iterate(h.floats(&a), &mut v)
                }
                h.release(a);
                h.f64(v)
            }
            "dot" => {
                let b = h.field_of(&x, 1);
                let (i, u) = h.split_list(a);
                let (j, v) = h.split_list(b);
                let l = slices(i.ends(), h.floats(&u));
                let r = slices(j.ends(), h.floats(&v));
                let result = l.zip(r).map(|(l, r)| kernels::dot(l, r)).collect();
                h.release(u);
                h.release(v);
                h.f64(result)
            }
            "bounds" => {
                let (ends, data) = h.split_list(a);
                let (mut tags, mut lo, mut hi) = (
                    Vec::with_capacity(n),
                    Vec::with_capacity(n),
                    Vec::with_capacity(n),
                );
                let ints = h.ints(&data);
                for row in slices(ends.ends(), &ints) {
                    let bounds = kernels::bounds(row);
                    tags.push(bounds.is_some() as usize);
                    if let Some((l, r)) = bounds {
                        lo.push(l);
                        hi.push(r)
                    }
                }
                h.release(data);
                let empty = h.unit(n - lo.len());
                let lo = h.i64(lo);
                let hi = h.i64(hi);
                let pair = h.prod([lo, hi]);
                h.sum_from_tags(tags, vec![empty, pair]).unwrap()
            }
            "tokenize" | "matches" => {
                let (ends, data) = h.split_list(a);
                let IntLane {
                    base: 0,
                    offs: OffsRef::U8(bytes),
                } = h.int_reader(&data).lane()
                else {
                    panic!("benchmark requires a byte lane")
                };
                let rows = slices(ends.ends(), bytes);
                let y = if let Some(re) = &self.re {
                    let flags = rows.map(|row| re.is_match(row) as u8).collect();
                    h.u8(flags)
                } else {
                    let (mut bytes, mut inner, mut outer) = (
                        Vec::with_capacity(bytes.len()),
                        Vec::new(),
                        Vec::with_capacity(n),
                    );
                    for row in rows {
                        kernels::split(row, &mut bytes, |z| inner.push(z));
                        outer.push(inner.len());
                    }
                    let flat = h.u8(bytes);
                    let lists = h.list_from_ends(inner, flat).unwrap();
                    h.list_from_ends(outer, lists).unwrap()
                };
                h.release(data);
                y
            }
            _ => unreachable!(),
        };
        h.release(x);
        out
    }
}

fn dataset(name: &str, n: usize) -> Root {
    let mut h = Heap::new();
    let floats = |len, offset| {
        (0..len)
            .map(|i| ((i * 53 + offset) % 1024) as f64 / 1024.)
            .collect()
    };
    let x = match name {
        "transfer" | "score" | "iterate" | "iterate_simd" => {
            let a = h.f64(floats(n, 1));
            if matches!(name, "score" | "transfer") {
                let b = h.f64(floats(n, 9));
                h.prod([a, b])
            } else {
                h.prod([a])
            }
        }
        "dot" => {
            let a = h.f64(floats(32 * n, 1));
            let b = h.f64(floats(32 * n, 9));
            let a = h.list_stride(32, n, a).unwrap();
            let b = h.list_stride(32, n, b).unwrap();
            h.prod([a, b])
        }
        "bounds" => {
            let mut data = Vec::new();
            let mut ends = Vec::new();
            for i in 0..n {
                data.extend((0..(i + 8) % 17).map(|j| ((i * 337 + j * 31) % 10000) as i64 - 5000));
                ends.push(data.len());
            }
            let a = h.i64(data);
            let a = h.list_from_ends(ends, a).unwrap();
            h.prod([a])
        }
        _ => {
            let mut bytes = Vec::new();
            let mut ends = Vec::new();
            for i in 0..n {
                let status = if i % 2 == 0 {
                    "timeout on worker921:431"
                } else {
                    "success on worker921:abc"
                };
                bytes.extend_from_slice(format!("2026-07-08 req={i:08} connection from proxy reached remote endpoint {status}").as_bytes());
                ends.push(bytes.len());
            }
            let a = h.u8(bytes);
            let a = h.list_from_ends(ends, a).unwrap();
            h.prod([a])
        }
    };
    corgi::publish(&mut h, x).unwrap()
}
type G = Graph<NumOp>;
fn host(k: Arc<dyn HostKernel>) -> G {
    let mut b = corgi::Builder::default();
    let i = b.input();
    let v = b.add(NumOp::Host(HostOp(k)), vec![i]);
    b.finish(v)
}
fn run(input: &Root, g: &G, check: bool) -> Option<Root> {
    let mut h = Heap::new();
    let x = input.import(&mut h);
    let out = black_box(h.eval(g, x).unwrap());
    if check {
        Some(corgi::publish(&mut h, out).unwrap())
    } else {
        h.release(out);
        None
    }
}
fn time(input: &Root, g: &G, reps: usize) -> f64 {
    let start = Instant::now();
    for _ in 0..reps {
        run(black_box(input), g, false);
    }
    start.elapsed().as_secs_f64() * 1e9 / reps as f64
}
// Paired throughput ratios. 10th and 22nd order statistics give a
// conservative median interval for 31 independent pairs (sign test).
fn paired(samples: &[Vec<f64>]) -> Vec<(f64, f64, f64)> {
    samples
        .iter()
        .map(|times| {
            let mut ratios = samples[0]
                .iter()
                .zip(times)
                .map(|(x, y)| 100. * x / y)
                .collect::<Vec<_>>();
            assert_eq!(ratios.len(), 31);
            ratios.sort_by(f64::total_cmp);
            (ratios[15], ratios[9], ratios[21])
        })
        .collect()
}
fn main() {
    let bytes = std::fs::read("target/wasm32-unknown-unknown/release/tools_guest.wasm").unwrap();
    let borrowed = std::env::args().any(|s| s == "--borrow");
    if std::env::args().any(|s| s == "--server") {
        return server::measure(
            Package::load(&engine(true).unwrap(), &bytes).unwrap(),
            borrowed,
        );
    }
    if borrowed {
        return borrow::measure(Package::load(&engine(true).unwrap(), &bytes).unwrap());
    }
    let sdk = std::env::args().any(|s| s == "--sdk").then(|| {
        let bytes =
            std::fs::read("target/wasm32-unknown-unknown/release/sdk_example.wasm").unwrap();
        Package::load(&engine(true).unwrap(), &bytes).unwrap()
    });
    let packages = [true, false].map(|fuel| {
        let engine = engine(fuel).unwrap();
        let now = Instant::now();
        let p = Package::load(&engine, &bytes).unwrap();
        eprintln!(
            "fuel={fuel} sha256={} compile={:?}",
            p.digest,
            now.elapsed()
        );
        p
    });
    println!("case,rows,path,ns_batch_median,ns_batch_p95,ns_row,percent_native_throughput,lo,hi,reps_per_sample");
    for (label, name, param, builtin) in [
        ("transfer", "transfer", None, Some("input.0")),
        (
            "score",
            "score",
            None,
            Some("((input.0, 0.7) mul, (input.1, 0.3) mul) add"),
        ),
        ("iterate64", "iterate", None, None),
        ("simd64", "iterate_simd", None, None),
        (
            "dot32",
            "dot",
            None,
            Some("input zip map ((x,y) -> (x,y) mul) fold_add"),
        ),
        ("bounds", "bounds", None, None),
        ("tokenize", "tokenize", None, Some(r#"input.0 split " ""#)),
        ("literal", "matches", Some("timeout"), None),
        (
            "regex",
            "matches",
            Some(r"[a-zA-Z]+[0-9]{3,6}:[0-9]{2,4}"),
            None,
        ),
    ] {
        let start = Instant::now();
        let k = packages[0].bind(name, "udf", param).unwrap();
        eprintln!("{label} metered bind={:?}", start.elapsed());
        let shape = k.input().clone();
        let rust = Native {
            name,
            input: shape.clone(),
            output: k.output().clone(),
            re: param.map(|p| regex::bytes::Regex::new(p).unwrap()),
        };
        let mut paths = vec![("native", host(Arc::new(rust))), ("fuel", host(k.clone()))];
        let mut checks = Vec::new();
        if let Some(sdk) = &sdk {
            let mut add = |label, export| {
                let adapter = sdk.bind(export, "udf", param).unwrap();
                assert_eq!(k.layout(), adapter.layout());
                paths.push((label, host(adapter.clone())));
                checks.push(adapter);
            };
            if matches!(name, "iterate_simd" | "tokenize") {
                add("sdk_vector", name);
            } else {
                add("sdk_scalar", name);
                match name {
                    "score" => {
                        add("sdk_vector", "score_batch");
                        add("sdk_separate", "score_into");
                    }
                    "dot" => add("sdk_vector", "dot_batch"),
                    "matches" => add("sdk_vector", "matches_batch"),
                    "iterate" => add("sdk_vector", "iterate_simd"),
                    _ => {}
                }
            }
        } else {
            paths.push((
                "unmetered",
                host(packages[1].bind(name, "udf", param).unwrap()),
            ));
            if let Some(ml) = builtin {
                paths.push(("builtin", corgi::parse_ml(ml).unwrap()))
            }
        }
        for (_, g) in &mut paths {
            *g = corgi::compile(g.clone(), &shape).unwrap().graph().clone()
        }
        for n in [1, 128, 1024, 8192] {
            let input = dataset(name, n);
            let expected = run(&input, &paths[0].1, true).unwrap();
            for (adapter, (_, graph)) in checks.iter().zip(&paths[2..]) {
                let before = adapter.calls();
                assert!(
                    run(&input, graph, true).unwrap() == expected,
                    "{label} {n} SDK result"
                );
                assert_eq!(adapter.calls() - before, 1, "{label} {n} calls");
            }
            let mut reps = Vec::new();
            for (path, g) in &paths {
                assert!(
                    run(&input, g, true).unwrap() == expected,
                    "{label} {path} {n}"
                );
                let mut count = 1;
                while time(&input, g, count) * (count as f64) < 500_000. {
                    count *= 2
                }
                reps.push(count);
            }
            let mut samples = vec![vec![]; paths.len()];
            for round in 0..31 {
                for j in 0..paths.len() {
                    let i = (round + j) % paths.len();
                    samples[i].push(time(&input, &paths[i].1, reps[i]));
                }
            }
            let ratios = paired(&samples);
            for s in &mut samples {
                s.sort_by(f64::total_cmp)
            }
            for (i, (path, _)) in paths.iter().enumerate() {
                let s = &samples[i];
                let (pct, lo, hi) = ratios[i];
                println!(
                    "{label},{n},{path},{:.1},{:.1},{:.3},{pct:.1},{lo:.1},{hi:.1},{}",
                    s[15],
                    s[29],
                    s[15] / n as f64,
                    reps[i]
                );
            }
        }
    }
}
