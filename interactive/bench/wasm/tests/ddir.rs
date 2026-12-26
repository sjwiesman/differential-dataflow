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
