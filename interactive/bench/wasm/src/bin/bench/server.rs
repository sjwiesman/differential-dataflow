//! Measure through the output probe, without text parsing or snapshot rendering.
use super::*;
use interactive::{
    lambda, lower, parse,
    runtime::container::Updates,
    server::{host_time, InputId, Server},
};
use timely::progress::Antichain;
pub fn measure(pkg: Arc<Package>, borrowed: bool) {
    timely::execute_directly(move |worker| {
        let baseline = if borrowed { "ordinary" } else { "native" };
        println!("case,rows,path,pair_us_median,pair_us_p95,percent_{baseline}_throughput,lo,hi,wasm_calls_per_pair,borrowed_calls_per_pair");
        for (name, param, ty, pat, arg, builtin) in [
            (
                "score",
                None,
                "(float,float)",
                "(x,y)",
                "(x,y)",
                Some("((x,0.7) mul,(y,0.3) mul) add"),
            ),
            (
                "matches",
                Some(r"[a-zA-Z]+[0-9]{3,6}:[0-9]{2,4}"),
                "List(int)",
                "x",
                "x",
                None,
            ),
        ] {
            let k = pkg.bind(name, "wasm_fn", param).unwrap();
            lambda::register(Arc::new(Native {
                name,
                input: k.input().clone(),
                output: k.output().clone(),
                re: param.map(|p| regex::bytes::Regex::new(p).unwrap()),
            }));
            lambda::register(k.clone());
            let mut paths = vec![
                ("native", format!("{arg} call {name}")),
                ("fuel", format!("{arg} call wasm_fn")),
            ];
            let mut counters = vec![k.clone(); 2];
            if borrowed {
                let expr = if name == "score" {
                    format!("({arg} call wasm_fn,0.5) gt")
                } else {
                    format!("({arg} call wasm_fn,0) eq")
                };
                paths = vec![("ordinary", expr)];
                counters.truncate(1);
                for (label, consumer) in borrow::cases(&pkg, name, param) {
                    paths.push((label, format!("{arg} call {}", consumer.name())));
                    lambda::register(consumer.clone());
                    counters.push(consumer);
                }
            } else if let Some(b) = builtin {
                paths.push(("builtin", b.into()));
                counters.push(k.clone());
            }
            for n in [1, 128, 1024, 8192] {
                let values = dataset(name, n);
                let vals = if name == "matches" {
                    let mut h = Heap::new();
                    let x = values.import(&mut h);
                    let y = h.field_of(&x, 0);
                    h.release(x);
                    corgi::publish(&mut h, y).unwrap()
                } else {
                    values
                };
                let ins = Updates {
                    keys: corgi::build(|h| h.i64((0..n as i64).collect())).unwrap(),
                    vals,
                    diffs: vec![1; n].into(),
                };
                let del = Updates {
                    diffs: vec![-1; n].into(),
                    ..ins.clone()
                };
                let mut expected = None;
                let mut times = vec![Vec::new(); paths.len()];
                let mut calls = vec![0; paths.len()];
                let mut views = vec![0; paths.len()];
                let mut servers = Vec::new();
                for (_, expr) in &paths {
                    let mut s = Server::new();
                    let ddp = format!(
                        r#"output "out" = input 0 : (int,{ty}) | map((k,{pat}) -> (k,{expr}));"#
                    );
                    let program = lower::lower_tree(parse::pipe::parse(&ddp));
                    s.install(worker, "p", &program).unwrap();
                    servers.push(s);
                }
                for i in 0..36 {
                    for j in 0..paths.len() {
                        let id = (i + j) % paths.len();
                        let s = &mut servers[id];
                        let k = &counters[id];
                        let view = k.borrowed_calls();
                        let before = k.calls();
                        let start = Instant::now();
                        for (t, updates) in [(2 * i, &ins), (2 * i + 1, &del)] {
                            s.feed_columns("p", &InputId::Number(0), updates.clone(), t as u64)
                                .unwrap();
                            s.seal(
                                "p",
                                &InputId::Number(0),
                                &Antichain::from_elem(host_time(t as u64 + 1)),
                            )
                            .unwrap();
                            s.spin(worker);
                            if i == 0 {
                                let out = s.snapshot(worker, "p::out").unwrap();
                                if t == 0 {
                                    assert_eq!(out.len(), n);
                                    assert_eq!(expected.get_or_insert_with(|| out.clone()), &out);
                                } else {
                                    assert!(out.is_empty())
                                }
                            }
                        }
                        if i >= 5 {
                            times[id].push(start.elapsed().as_secs_f64() * 1e6);
                            calls[id] += k.calls() - before;
                            views[id] += k.borrowed_calls() - view;
                        }
                        s.trim("p::out", Some(&host_time(2 * i as u64 + 1)))
                            .unwrap();
                    }
                }
                for s in &mut servers {
                    s.drop_program(worker, "p").unwrap()
                }
                let ratios = paired(&times);
                for t in &mut times {
                    t.sort_by(f64::total_cmp)
                }
                for (i, (path, _)) in paths.iter().enumerate() {
                    if borrowed {
                        assert_eq!(calls[i], 2 * 31);
                        assert_eq!(
                            views[i],
                            if matches!(*path, "borrow" | "direct") {
                                calls[i]
                            } else {
                                0
                            }
                        );
                    }
                    let t = &times[i];
                    let (pct, lo, hi) = ratios[i];
                    println!(
                        "{name},{n},{path},{:.3},{:.3},{pct:.1},{lo:.1},{hi:.1},{:.1},{:.1}",
                        t[15],
                        t[29],
                        calls[i] as f64 / 31.,
                        views[i] as f64 / 31.
                    );
                }
            }
        }
    });
}
