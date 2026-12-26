//! Warm boundary experiments. Run with ./boundary.sh, never in the server.
use super::*;
use bytemuck::cast_slice;
use std::{hint::black_box as opaque, time::Instant};

const FUEL: u64 = 500_000_000;
fn measure(n: usize, labels: &[&str], mut block: impl FnMut(usize, usize)) {
    // Only the outer loop is timed. Rotate the order of the blocks to avoid
    // measuring all of one implementation on a hot/cold core.
    let mut time = |case, reps| {
        let start = Instant::now();
        block(case, reps);
        start.elapsed().as_secs_f64() * 1e9
    };
    let reps: Vec<_> = (0..labels.len())
        .map(|case| {
            let mut reps = 1;
            while time(case, reps) < 300_000. {
                reps *= 2
            }
            reps
        })
        .collect();
    let mut values = vec![vec![]; labels.len()];
    for round in 0..31 {
        for i in 0..labels.len() {
            let j = (i + round) % labels.len();
            values[j].push(time(j, reps[j]) / reps[j] as f64);
        }
    }
    for (i, xs) in values.iter_mut().enumerate() {
        xs.sort_by(f64::total_cmp);
        println!(
            "BOUNDARY,{},{n},{:.2},{:.2},{}",
            labels[i], xs[15], xs[29], reps[i]
        );
    }
}
#[inline(never)]
extern "C" fn native_probe(n: u32, a: u32, b: u32) -> u32 {
    n ^ a ^ b
}

fn entry(pkg: &Arc<Package>) {
    let k = pkg
        .bind_with("transfer", "transfer", None, false, None)
        .unwrap();
    let mut g = k.instantiate().unwrap();
    let ping = g
        .instance
        .get_typed_func::<(), ()>(&mut g.store, "ping")
        .unwrap();
    let probe = g
        .instance
        .get_typed_func::<(u32, u32, u32), u32>(&mut g.store, "probe")
        .unwrap();
    let mut h = Heap::new();
    let x = inputs(&mut h, 1);
    let out = k.batch(&mut g, &mut h, &x).unwrap();
    h.release(out);
    h.release(x);
    let args = (1, g.base, g.base + k.in_len as u32);
    assert_eq!(
        probe.call(&mut g.store, args).unwrap(),
        native_probe(args.0, args.1, args.2)
    );
    let names: &[&str] = if pkg.metered {
        &[
            "native_probe",
            "ping",
            "probe",
            "refill",
            "refill_probe",
            "resident_transfer",
        ]
    } else {
        &["native_probe_off", "ping_off", "probe_off"]
    };
    // Probe without refill only consumes a few instructions per invocation.
    measure(0, names, |case, reps| match case {
        0 => {
            for _ in 0..reps {
                let (n, a, b) = opaque(args);
                opaque(native_probe(n, a, b));
            }
        }
        1 => {
            for _ in 0..reps {
                ping.call(&mut g.store, ()).unwrap();
            }
        }
        2 => {
            for _ in 0..reps {
                opaque(probe.call(&mut g.store, opaque(args)).unwrap());
            }
        }
        3 => {
            for _ in 0..reps {
                g.store.set_fuel(opaque(FUEL)).unwrap();
            }
        }
        4 => {
            for _ in 0..reps {
                g.store.set_fuel(FUEL).unwrap();
                opaque(probe.call(&mut g.store, opaque(args)).unwrap());
            }
        }
        5 => {
            for _ in 0..reps {
                g.store.set_fuel(FUEL).unwrap();
                assert_eq!(g.eval.call(&mut g.store, opaque(args)).unwrap(), 0);
            }
        }
        _ => unreachable!(),
    });
}

fn inputs(h: &mut Heap, n: usize) -> Handle {
    let a = h.f64((0..n).map(|i| (i + 1) as f64 / 1024.).collect());
    let b = h.f64((0..n).map(|i| (2 * i + 7) as f64 / 1024.).collect());
    h.prod([a, b])
}

fn transfer(pkg: &Arc<Package>) {
    let k = pkg
        .bind_with("transfer", "transfer", None, false, None)
        .unwrap();
    let mut g = k.instantiate().unwrap();
    let end = k.in_len + k.out_len;
    let offset = g.base as usize;
    let mut h = Heap::new();
    for n in [1, 8, 32, 128, 1024, 8192] {
        let x = inputs(&mut h, n);
        let out = k.batch(&mut g, &mut h, &x).unwrap();
        let a = h.field_of(&x, 0);
        assert_eq!(h.floats(&out), h.floats(&a));
        h.release(out);
        // Pack and unpack operate on the same valid descriptor table. Raw
        // copy controls use disjoint storage at the end of the guest area.
        let mut dst = vec![0u8; n * 8];
        let mut source = vec![0u8; n * 16];
        let first: &[u8] = cast_slice(h.floats(&a));
        source[..first.len()].copy_from_slice(first);
        h.release(a);
        let (front, back) = g
            .memory
            .data_mut(&mut g.store)
            .split_at_mut(offset + AREA / 2);
        back[..n * 16].copy_from_slice(&source);
        measure(
            n,
            &["copy_in", "copy_out", "pack", "unpack", "full_transfer"],
            |case, reps| match case {
                0 => {
                    for _ in 0..reps {
                        opaque(&mut back[..n * 16]).copy_from_slice(opaque(&source))
                    }
                }
                1 => {
                    for _ in 0..reps {
                        opaque(&mut dst[..]).copy_from_slice(opaque(&back[..n * 8]))
                    }
                }
                2 => {
                    for _ in 0..reps {
                        abi::Writer {
                            memory: opaque(&mut front[offset..]),
                            base: g.base,
                            pos: end,
                            next: 0,
                        }
                        .column(&mut h, opaque(&x), &k.input)
                        .unwrap()
                    }
                }
                // All offsets point into the front half, relative to the start of memory.
                3 => {
                    for _ in 0..reps {
                        let result = abi::Reader {
                            memory: opaque(&front[..]),
                            next: offset + k.in_len,
                            remaining: 16 << 20,
                        }
                        .column(&mut h, &k.sig.result, n)
                        .unwrap();
                        h.release(opaque(result));
                    }
                }
                4 => {
                    for _ in 0..reps {
                        let arg = h.share(&x);
                        let y = k.eval(&mut h, arg);
                        h.release(opaque(y))
                    }
                }
                _ => unreachable!(),
            },
        );
        h.release(x);
    }
}

type Eval = TypedFunc<(u32, u32, u32), u32>;
// Same worker slot, fuel refill, and Corgi input/output ownership as Kernel.
// The signature is prechecked and all result bit patterns are valid f64s.
fn fixed(k: &Kernel, f: &Eval, h: &mut Heap, x: Handle, passes: u32) -> Handle {
    let mut slot = k.local().unwrap().borrow_mut();
    let g = &mut *slot;
    let n = h.rows(&x);
    assert!(n <= MAX_ROWS);
    let base = g.base as usize;
    let area = &mut g.memory.data_mut(&mut g.store)[base..][..16 * n];
    for i in 0..2 {
        let field = h.field_of(&x, i);
        area[i * n * 8..][..n * 8].copy_from_slice(cast_slice(h.floats(&field)));
        h.release(field);
    }
    g.store.set_fuel(FUEL).unwrap();
    let status = f.call(&mut g.store, (n as u32, g.base, passes)).unwrap();
    g.calls += 1;
    assert_eq!(status, 0);
    let bytes = &g.memory.data(&g.store)[base..][..8 * n];
    let result = h.f64(cast_slice(bytes).to_vec());
    h.release(x);
    result
}
fn native(h: &mut Heap, x: Handle) -> Handle {
    let a = h.field_of(&x, 0);
    let b = h.field_of(&x, 1);
    let mut out = vec![0.; h.rows(&x)];
    for ((x, y), dst) in h.floats(&a).iter().zip(h.floats(&b)).zip(&mut out) {
        *dst = 0.7 * x + 0.3 * y;
    }
    h.release(a);
    h.release(b);
    h.release(x);
    h.f64(out)
}
fn score(pkg: &Arc<Package>) {
    let k = pkg.bind_with("score", "score", None, false, None).unwrap();
    let f = {
        let mut g = k.local().unwrap().borrow_mut();
        let instance = g.instance;
        instance
            .get_typed_func::<(u32, u32, u32), u32>(&mut g.store, "fixed")
            .unwrap()
    };
    let selected = pkg.bind("score", "selected", None).unwrap();
    let mut h = Heap::new();
    for n in [1, 2, 4, 8, 16, 32, 128, 1024, 8192] {
        let x = inputs(&mut h, n);
        let plain = |h: &mut Heap, x| k.eval(h, x);
        let fast = |h: &mut Heap, x| selected.eval(h, x);
        let fused = |h: &mut Heap, x| fixed(&k, &f, h, x, 2);
        let labels = [
            "native",
            "generic",
            "negotiated",
            "native_twice",
            "generic_twice",
            "negotiated_twice",
            "fixed_fused",
        ];
        // Every two-stage case computes score(score(a,b), b).
        fn run(
            h: &mut Heap,
            x: &Handle,
            twice: bool,
            call: impl Fn(&mut Heap, Handle) -> Handle,
        ) -> Handle {
            let input = h.share(x);
            let y = call(h, input);
            if !twice {
                return y;
            }
            let b = h.field_of(x, 1);
            let arg = h.prod([y, b]);
            call(h, arg)
        }
        let mut block = |case: usize, reps: usize| {
            let check = |h: &mut Heap, v: Handle| {
                if reps == 0 {
                    let expected = run(h, &x, case >= 3, native);
                    assert_eq!(h.floats(&expected), h.floats(&v));
                    h.release(expected);
                }
                h.release(opaque(v));
            };
            // The generic versions are monomorphized so no per-call timer or
            // benchmark dispatch is included in the hot loop.
            macro_rules! repeat {
                ($twice:expr,$method:expr) => {{
                    for _ in 0..reps.max(1) {
                        let v = run(&mut h, opaque(&x), $twice, $method);
                        check(&mut h, v)
                    }
                }};
            }
            match case {
                0 => repeat!(false, native),
                1 => repeat!(false, plain),
                2 => repeat!(false, fast),
                3 => repeat!(true, native),
                4 => repeat!(true, plain),
                5 => repeat!(true, fast),
                6 => repeat!(false, fused),
                _ => unreachable!(),
            }
        };
        for i in 0..labels.len() {
            block(i, 0)
        }
        measure(n, &labels, block);
        h.release(x);
    }
}

#[test]
#[ignore = "requires the separate guest probe build from boundary.sh"]
fn boundary_cost() {
    let bytes =
        std::fs::read("target/boundary-build/wasm32-unknown-unknown/release/tools_guest.wasm")
            .unwrap();
    for fuel in [true, false] {
        let p = Package::load(&engine(fuel).unwrap(), &bytes).unwrap();
        entry(&p);
        if fuel {
            transfer(&p);
            score(&p);
            regex_cases(&p);
        }
    }
}

fn regex_cases(pkg: &Arc<Package>) {
    const PATTERN: &str = r"[a-zA-Z]+[0-9]{3,6}:[0-9]{2,4}";
    let k = pkg
        .bind_with("matches", "flags", Some(PATTERN), false, None)
        .unwrap();
    let selected = pkg.bind("matches", "selected", Some(PATTERN)).unwrap();
    let mut resident = k.instantiate().unwrap();
    let re = regex::bytes::Regex::new(PATTERN).unwrap();
    let mut h = Heap::new();
    for n in [1, 8, 32, 128, 1024, 8192] {
        let mut data = Vec::new();
        let mut ends = Vec::new();
        let mut expected = Vec::new();
        for i in 0..n {
            let status = if i % 2 == 0 {
                "timeout on worker921:431"
            } else {
                "success on worker921:abc"
            };
            let line = format!(
                "2026-07-08 req={i:08} connection from proxy reached remote endpoint {status}"
            );
            expected.push(re.is_match(line.as_bytes()) as i64);
            data.extend_from_slice(line.as_bytes());
            ends.push(data.len());
        }
        let data = h.u8(data);
        let lists = h.list_from_ends(ends, data).unwrap();
        let x = h.prod([lists]);
        let input = h.share(&x);
        let fast = selected.eval(&mut h, input);
        let input = h.share(&x);
        let normal = k.eval(&mut h, input);
        let cached = k.batch(&mut resident, &mut h, &x).unwrap();
        for result in [fast, normal, cached] {
            assert_eq!(&*h.ints(&result), expected);
            h.release(result)
        }
        let args = (n as u32, resident.base, resident.base + k.in_len as u32);
        measure(
            n,
            &["regex_generic", "regex_negotiated", "regex_resident"],
            |case, reps| match case {
                0 => {
                    for _ in 0..reps {
                        let arg = h.share(&x);
                        let y = k.eval(&mut h, arg);
                        h.release(opaque(y))
                    }
                }
                1 => {
                    for _ in 0..reps {
                        let arg = h.share(&x);
                        let y = selected.eval(&mut h, arg);
                        h.release(opaque(y))
                    }
                }
                2 => {
                    for _ in 0..reps {
                        resident.store.set_fuel(FUEL).unwrap();
                        assert_eq!(
                            resident
                                .eval
                                .call(&mut resident.store, opaque(args))
                                .unwrap(),
                            0
                        )
                    }
                }
                _ => unreachable!(),
            },
        );
        h.release(x);
    }
}
