//! Same module, layouts, fuel and final result for each candidate.
use super::*;
use ddir_wasm_spike::{Handoff, Kernel};
pub(super) const REGEX: &str = r"[a-zA-Z]+[0-9]{3,6}:[0-9]{2,4}";

pub(super) fn cases(
    pkg: &Arc<Package>,
    name: &str,
    param: Option<&str>,
) -> Vec<(&'static str, Arc<Kernel>)> {
    use Handoff::*;
    let expr = if name == "matches" {
        "(input,0) eq"
    } else {
        "(input,0.5) gt"
    };
    [
        ("copy", Copy),
        ("borrow", Borrow),
        ("copy_direct", CopyDirect),
        ("direct", Direct),
    ]
    .into_iter()
    .map(|(label, mode)| {
        let k = pkg
            .bind_then(name, &format!("wasm_{label}"), param, expr, mode)
            .unwrap();
        assert_eq!(k.direct_comparison(), matches!(mode, Direct | CopyDirect));
        (label, k)
    })
    .collect()
}
pub fn measure(pkg: Arc<Package>) {
    println!("case,rows,path,ns_batch_median,ns_batch_p95,ns_row,percent_ordinary_throughput,lo,hi,calls,borrowed_calls");
    for (name, param) in [
        ("transfer", None),
        ("score", None),
        ("matches", Some(REGEX)),
    ] {
        let mut cases = cases(&pkg, name, param);
        cases.insert(0, ("ordinary", pkg.bind(name, "ordinary", param).unwrap()));
        let paths: Vec<_> = cases
            .iter()
            .map(|(label, k)| {
                let g = if *label == "ordinary" {
                    use corgi::{CmpOp, Pred, Scalar};
                    let mut b = corgi::Builder::default();
                    let x = b.input();
                    let y = b.add(NumOp::Host(HostOp(k.clone())), vec![x]);
                    let (pred, c) = if name == "matches" {
                        (Pred::Eq, Scalar::Int(0))
                    } else {
                        (Pred::Gt, Scalar::float(0.5))
                    };
                    let z = b.add(NumOp::Cmp(CmpOp::RelImm(pred, c)), vec![y]);
                    b.finish(z)
                } else {
                    host(k.clone())
                };
                corgi::compile(g, k.input()).unwrap().graph().clone()
            })
            .collect();
        for n in [1, 8, 128, 1024, 8192, 16385] {
            let input = dataset(name, n);
            let expected = run(&input, &paths[0], true).unwrap();
            let mut reps = Vec::new();
            for ((label, k), graph) in cases.iter().zip(&paths) {
                let before = (k.calls(), k.borrowed_calls());
                assert_eq!(run(&input, graph, true).unwrap(), expected);
                let calls = k.calls() - before.0;
                let borrowed = k.borrowed_calls() - before.1;
                assert_eq!(calls, n.div_ceil(8192) as u64);
                assert_eq!(
                    borrowed,
                    if matches!(*label, "borrow" | "direct") {
                        calls
                    } else {
                        0
                    }
                );
                let mut count = 1;
                while time(&input, graph, count) * (count as f64) < 400_000. {
                    count *= 2
                }
                reps.push((count, calls, borrowed));
            }
            let mut samples = vec![vec![]; cases.len()];
            for round in 0..31 {
                for j in 0..cases.len() {
                    let i = (round + j) % cases.len();
                    samples[i].push(time(&input, &paths[i], reps[i].0))
                }
            }
            for (i, (pct, lo, hi)) in paired(&samples).into_iter().enumerate() {
                let s = &mut samples[i];
                s.sort_by(f64::total_cmp);
                println!(
                    "{name},{n},{},{:.1},{:.1},{:.3},{pct:.1},{lo:.1},{hi:.1},{},{}",
                    cases[i].0,
                    s[15],
                    s[29],
                    s[15] / n as f64,
                    reps[i].1,
                    reps[i].2
                )
            }
        }
    }
}
