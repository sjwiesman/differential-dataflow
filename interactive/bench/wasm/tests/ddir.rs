mod common;
use corgi::HostKernel;
use ddir_wasm_spike::{engine, Package};
use interactive::{lambda, lower, parse, server};
use std::sync::{Arc, OnceLock};

fn package() -> &'static Arc<Package> {
    static P: OnceLock<Arc<Package>> = OnceLock::new();
    P.get_or_init(|| Package::load(&engine(true).unwrap(), &common::guest()).unwrap())
}

#[test]
fn preparation_is_static_and_scoped_to_one_binding() {
    let pkg = package();
    assert!(pkg.bind("matches", "missing", None).is_err());
    assert!(pkg.bind("version", "extra", Some("unused")).is_err());
    let cat = pkg.bind("matches", "cat", Some("^cat$")).unwrap();
    let dog = pkg.bind("matches", "dog", Some("^dog$")).unwrap();
    let mut h = corgi::Heap::new();
    for (k, expected) in [(&cat, [1, 0]), (&dog, [0, 1]), (&cat, [1, 0])] {
        let bytes = h.u8(b"catdog".to_vec());
        let rows = h.list_stride(3, 2, bytes).unwrap();
        let input = h.prod([rows]);
        let result = k.eval(&mut h, input);
        assert_eq!(&*h.ints(&result), &expected);
        h.release(result);
    }
    assert_eq!((cat.calls(), dog.calls()), (2, 1));
}

#[test]
fn chunks() {
    let k = package().bind("version", "ver", None).unwrap();
    let mut h = corgi::Heap::new();
    let x = h.unit(0);
    let y = k.eval(&mut h, x);
    assert_eq!(h.rows(&y), 0);
    h.release(y);
    assert_eq!(k.calls(), 0);
    let x = h.unit(16385);
    let y = k.eval(&mut h, x);
    assert!(h.ints(&y).iter().eq(vec![1; 16385].iter()));
    h.release(y);
    assert_eq!(k.calls(), 3);
}
#[test]
fn sums() {
    let k = package().bind("unwrap_zero", "unwrap_z", None).unwrap();
    let mut h = corgi::Heap::new();
    let vals = h.i64(vec![9, -8000]);
    let units = h.unit(2);
    let opt = h
        .sum_from_tags(vec![1, 0, 0, 1], vec![units, vals])
        .unwrap();
    let x = h.prod([opt]);
    let y = k.eval(&mut h, x);
    assert_eq!(&*h.ints(&y), &[9, 0, 0, -8000]);
    h.release(y);
}
#[test]
fn ddir() {
    assert!(package().bind("matches", "cat", Some("(")).is_err());
    let mut bindings = Vec::new();
    for (f, name, p) in [
        ("matches", "cat_flag", Some("^cat$")),
        ("bounds", "limits", None),
        ("tokenize", "words_udf", None),
    ] {
        let binding = package().bind(f, name, p).unwrap();
        lambda::register(binding.clone());
        bindings.push(binding);
    }
    let ddp = r#"let logs = input 0 : (int, List(int));
    output "flags" = logs | map((k,x) -> (k, x call cat_flag));
    output "ranges" = logs | map((k,x) -> (k, x call limits));
    output "terms" = logs | map((k,x) -> (k, x call words_udf));"#;
    let program = lower::lower_tree(parse::pipe::parse(ddp));
    assert!(bindings.iter().all(|k| k.calls() == 0));
    let rows = [
        "1 val=list(99,97,116)",
        "2 val=list(355,97,116)",
        "3 val=list()",
        "4 val=list(32,97,32,32)",
    ]
    .map(String::from);
    for n in [1, 4] {
        let out = server::evaluate(timely::Config::process(n), &program, &[rows.to_vec()]);
        for (name, values) in [
            ("flags", ["1", "0", "0", "0"]),
            (
                "ranges",
                [
                    "inject(1,tuple(97,116))",
                    "inject(1,tuple(97,355))",
                    "inject(0,tuple())",
                    "inject(1,tuple(32,97))",
                ],
            ),
            (
                "terms",
                [
                    "list(list(99,97,116))",
                    "list(list(355,97,116))",
                    "list(list())",
                    "list(list(),list(97),list(),list())",
                ],
            ),
        ] {
            let mut actual = out[name].rows();
            actual.sort();
            let expected = values
                .iter()
                .enumerate()
                .map(|(i, s)| ((i + 1).to_string(), s.to_string(), 1))
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn split_before_entering_guest() {
    let k = package().bind("matches", "yes", Some("^a+$")).unwrap();
    let mut h = corgi::Heap::new();
    let bytes = h.u8(vec![97; 6 << 20]);
    let lists = h.list_stride(3 << 20, 2, bytes).unwrap();
    let x = h.prod([lists]);
    let result = k.run(&mut h, x).unwrap();
    assert_eq!(&*h.ints(&result), &[1, 1]);
    h.release(result);
    assert_eq!(k.calls(), 2);
    let bytes = h.u8(vec![97; 6 << 20]);
    let list = h.list_stride(6 << 20, 1, bytes).unwrap();
    let x = h.prod([list]);
    assert!(k.run(&mut h, x).is_err());
    assert_eq!(k.calls(), 2);
}
#[test]
fn float_and_simd_tail() {
    let k = package().bind("iterate_simd", "orbit", None).unwrap();
    let mut h = corgi::Heap::new();
    let data: Vec<_> = (0..19)
        .map(|i| i as f64 / 20.)
        .chain([-0.0, f64::INFINITY, f64::NAN])
        .collect();
    let floats = h.f64(data.clone());
    let x = h.prod([floats]);
    let y = k.eval(&mut h, x);
    for (&observed, mut x) in h.floats(&y).iter().zip(data) {
        for _ in 0..64 {
            x = 3.9 * x * (1.0 - x)
        }
        assert!(observed.to_bits() == x.to_bits() || observed.is_nan() && x.is_nan());
    }
    h.release(y);
}

#[test]
fn negotiated_storage_and_fallback() {
    use ddir_wasm_spike::Layout;
    let score = package().bind("score", "score_fn", None).unwrap();
    let flags = package().bind("matches", "flags", Some("^cat$")).unwrap();
    assert_eq!(score.layout(), Layout::F64Pair);
    assert_eq!(flags.layout(), Layout::BytesToU8);
    assert_eq!(
        package()
            .bind("bounds", "bounds_fn", None)
            .unwrap()
            .layout(),
        Layout::Generic
    );
    let mut h = corgi::Heap::new();
    let a = h.f64(vec![2.; 8193]);
    let b = h.f64(vec![12.; 8193]);
    let x = h.prod([a, b]);
    let saved = h.share(&x);
    let first = score.eval(&mut h, x);
    let a = h.f64(vec![0.; 3]);
    let b = h.f64(vec![0.; 3]);
    let x = h.prod([a, b]);
    let second = score.eval(&mut h, x);
    assert_eq!(h.floats(&second), [0.; 3]);
    assert!(h.floats(&first).iter().eq(vec![5.; 8193].iter()));
    let original = h.field_of(&saved, 0);
    assert!(h.floats(&original).iter().all(|&x| x == 2.));
    for v in [original, saved, first, second] {
        h.release(v)
    }
    assert_eq!((score.calls(), score.generic_calls()), (3, 0));

    let data = h.u8(b"catdog".to_vec());
    let rows = h.list_stride(3, 2, data).unwrap();
    let x = h.prod([rows]);
    let first = flags.eval(&mut h, x);
    assert_eq!((flags.calls(), flags.generic_calls()), (1, 0));
    let data = h.i64(vec![355, 97, 116, 99, 97, 116]);
    let rows = h.list_stride(3, 2, data).unwrap();
    let x = h.prod([rows]);
    let second = flags.eval(&mut h, x);
    assert_eq!((flags.calls(), flags.generic_calls()), (2, 1));
    assert_eq!(&*h.ints(&first), &[1, 0]);
    assert_eq!(&*h.ints(&second), &[0, 1]);
    h.release(first);
    h.release(second);
}

#[test]
fn borrowed_float_chain_and_identity() {
    use ddir_wasm_spike::Handoff::*;
    let mut h = corgi::Heap::new();
    for ml in ["(input,0.5) gt", "input", "(input,2.0) mul"] {
        let k = package()
            .bind_then("score", "consume", None, ml, Borrow)
            .unwrap();
        let control = package()
            .bind_then("score", "baseline", None, ml, Copy)
            .unwrap();
        let empty = h.empty_for(k.input());
        let out = k.run(&mut h, empty).unwrap();
        assert_eq!(h.logical_shape(&out), *k.output());
        h.release(out);
        let mut saved = Vec::new();
        for n in [1, 8193, 17] {
            let a = h.f64((0..n).map(|i| ((i + n) % 5) as f64 * 0.25).collect());
            let b = h.f64(vec![0.5; n]);
            let x = h.prod([a, b]);
            let y = h.share(&x);
            let expected = control.run(&mut h, y).unwrap();
            let actual = k.run(&mut h, x).unwrap();
            saved.push((actual, expected));
        }
        assert_eq!(
            (k.calls(), k.borrowed_calls(), control.borrowed_calls()),
            (4, 4, 0)
        );
        for (v, expected) in saved {
            assert_eq!(
                corgi::publish(&mut h, v).unwrap(),
                corgi::publish(&mut h, expected).unwrap()
            );
        }
    }
    assert!(package()
        .bind_then("score", "bad", None, "(input,input)", Borrow)
        .is_err());
}
#[test]
fn borrowed_bytes_and_generic_fallback() {
    use ddir_wasm_spike::Handoff::Borrow;
    let k = package()
        .bind_then("matches", "miss", Some("^cat$"), "(input,0) eq", Borrow)
        .unwrap();
    let mut h = corgi::Heap::new();
    let data = h.u8(b"catdog".to_vec());
    let lists = h.list_stride(3, 2, data).unwrap();
    let x = h.prod([lists]);
    let hit = k.run(&mut h, x).unwrap();
    let data = h.i64(vec![355, 97, 116, 99, 97, 116]);
    let lists = h.list_stride(3, 2, data).unwrap();
    let x = h.prod([lists]);
    let miss = k.run(&mut h, x).unwrap();
    assert_eq!(
        (k.calls(), k.borrowed_calls(), k.generic_calls()),
        (2, 1, 1)
    );
    assert_eq!(&*h.ints(&hit), &[0, 1]);
    assert_eq!(&*h.ints(&miss), &[1, 0]);
    h.release(hit);
    h.release(miss);
    let version = package()
        .bind_then("version", "v", None, "(input,1000) add", Borrow)
        .unwrap();
    let x = h.unit(3);
    let y = version.run(&mut h, x).unwrap();
    assert_eq!(&*h.ints(&y), &[1001; 3]);
    h.release(y);
}

#[test]
fn direct_predicates_preserve_corgi_order() {
    use ddir_wasm_spike::Handoff::*;
    let mut h = corgi::Heap::new();
    let data = [
        -0.,
        0.,
        1.,
        -1.,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        -f64::NAN,
    ];
    for pred in ["gt", "lt", "le", "ge", "eq", "ne"] {
        let ml = format!("(input,0.0) {pred}");
        let mut reference = None;
        for mode in [Copy, Borrow, CopyDirect, Direct] {
            let k = package()
                .bind_then("transfer", "p", None, &ml, mode)
                .unwrap();
            assert_eq!(k.direct_comparison(), matches!(mode, CopyDirect | Direct));
            let a = h.f64(data.to_vec());
            let b = h.f64(vec![1.; data.len()]);
            let x = h.prod([a, b]);
            let y = k.run(&mut h, x).unwrap();
            let result = h.ints(&y).into_owned();
            assert_eq!(&result, reference.get_or_insert_with(|| result.clone()));
            h.release(y);
        }
    }
}

#[test]
fn borrowed_expression_across_workers() {
    use ddir_wasm_spike::Handoff;
    let k = package()
        .bind_then(
            "score",
            "above_half",
            None,
            "(input,0.5) gt",
            Handoff::Borrow,
        )
        .unwrap();
    lambda::register(k.clone());
    let program = lower::lower_tree(parse::pipe::parse(
        r#"
      output "answer" = input 0 : (int,(float,float))
        | map((i,(a,b)) -> (i,(a,b) call above_half));
    "#,
    ));
    assert_eq!(k.calls(), 0);
    for workers in [1, 4] {
        let rows = (0..16)
            .map(|i| format!("{i} val=tuple({}.0,0.0)", i % 2))
            .collect();
        let out = server::evaluate(timely::Config::process(workers), &program, &[rows]);
        let mut result = out["answer"].rows();
        result.sort();
        let mut expected = (0..16)
            .map(|i| (i.to_string(), (i % 2).to_string(), 1))
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(result, expected);
    }
}
