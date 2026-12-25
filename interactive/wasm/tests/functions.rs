//! Modules written as text, so that each says exactly what it does with its lanes.

use std::panic::{catch_unwind, AssertUnwindSafe};

use corgi::{Handle, Heap, Root};
use ddir_wasm::{load, Failure, Options};
use interactive::lambda::Function;

/// A module of `functions`, `(name, type, body)`, where a body gives the function's result over
/// `$rows` rows from `$args` and `$prepared`. Its memory is one bump allocator, reset between batches.
fn module(functions: &[(&str, &str, &str)]) -> Vec<u8> { module_and("", functions) }

/// The same, with other exports.
fn module_and(exports: &str, functions: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut text = String::from(r#"(module
        (memory (export "memory") 2)
        (global $top (mut i32) (i32.const 65536))
        (global $kept (mut i32) (i32.const 0))
        (func $alloc (export "ddir:alloc") (param $n i32) (result i32) (local $at i32)
            (local.set $at (global.get $top))
            (global.set $top (i32.add (local.get $at) (i32.and (i32.add (local.get $n) (i32.const 7)) (i32.const -8))))
            (block $fits
                (br_if $fits (i32.le_u (global.get $top) (i32.mul (memory.size) (i32.const 65536))))
                (br_if $fits (i32.ge_s (memory.grow (i32.add (i32.shr_u (local.get $n) (i32.const 16)) (i32.const 1))) (i32.const 0)))
                unreachable)
            (local.get $at))
        (func (export "ddir:reset") (global.set $top (i32.const 65536)))
        ;; The address of element `i`, of eight bytes, in lane `lane`.
        (func $at (param $lanes i32) (param $lane i32) (param $i i32) (result i32)
            (i32.add (i32.load (i32.add (local.get $lanes) (i32.shl (local.get $lane) (i32.const 3)))) (i32.shl (local.get $i) (i32.const 3))))
        ;; A result of one lane, of `rows` elements of eight bytes.
        (func $one (param $rows i32) (result i32) (local $lanes i32)
            (local.set $lanes (call $alloc (i32.const 8)))
            (i32.store (local.get $lanes) (call $alloc (i32.shl (local.get $rows) (i32.const 3))))
            (i32.store offset=4 (local.get $lanes) (local.get $rows))
            (local.get $lanes))
    "#);
    for (i, (name, ty, body)) in functions.iter().enumerate() {
        let (pair, at) = (i * 1024, i * 1024 + 8);
        let bytes: String = [at, ty.len()].iter().flat_map(|&x| (x as u32).to_le_bytes()).map(|b| format!("\\{b:02x}")).collect();
        text += &format!(r#"
            (data (i32.const {pair}) "{bytes}{ty}")
            (func (export "ddir-type:{name}") (result i32) (i32.const {pair}))
            (func (export "ddir:{name}") (param $rows i32) (param $args i32) (param $prepared i32) (result i32) (local $i i32) (local $out i32) (local $n i64) {body})"#);
    }
    wat::parse_str(text + exports + ")").unwrap()
}

/// The body that sets each row of one `int` result to `expr`, in row `$i`.
fn each(expr: &str) -> String {
    format!(r#"
        (local.set $out (call $one (local.get $rows)))
        (block $done (loop $next
            (br_if $done (i32.ge_u (local.get $i) (local.get $rows)))
            (i64.store (call $at (local.get $out) (i32.const 0) (local.get $i)) {expr})
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br $next)))
        (local.get $out)"#)
}

/// Argument `k`, an `int`, of row `$i`.
fn arg(k: usize) -> String { format!("(i64.load (call $at (local.get $args) (i32.const {k}) (local.get $i)))") }

fn divide() -> Vec<u8> {
    module(&[("quotient", "(int, int) -> int", &each(&format!("(i64.div_s {} {})", arg(0), arg(1))))])
}

/// Count down from the argument: an amount of work that each row chooses.
fn work() -> Vec<u8> {
    let expr = format!(r#"(block (result i64)
        (local.set $n {})
        (loop $down (local.set $n (i64.sub (local.get $n) (i64.const 1))) (br_if $down (i64.gt_s (local.get $n) (i64.const 0))))
        (i64.const 1))"#, arg(0));
    module(&[("work", "(int) -> int", &each(&expr))])
}

fn one(wasm: &[u8], options: Options) -> Function {
    let mut functions = load(wasm, options).unwrap();
    assert_eq!(functions.len(), 1);
    functions.remove(0)
}

fn eval(f: &Function, input: impl FnOnce(&mut Heap<'_>) -> Handle) -> Root {
    corgi::build(|h| { let input = input(h); f.eval(h, input) }).unwrap()
}

fn ints(columns: &[Vec<i64>]) -> impl FnOnce(&mut Heap<'_>) -> Handle + '_ {
    move |h| { let columns: Vec<_> = columns.iter().map(|c| h.i64(c.clone())).collect(); h.prod(columns) }
}

/// An `Option(int)` column, by row.
fn options(root: &Root) -> Vec<Option<i64>> {
    let values = root.root().child(1).unwrap().ints();
    let mut values = values.iter().copied();
    let out = root.root().tags().iter().map(|&t| (t == 1).then(|| values.next().unwrap())).collect();
    assert_eq!(values.next(), None);
    out
}

fn panics(f: impl FnOnce() -> Root) -> String {
    let error = catch_unwind(AssertUnwindSafe(f)).expect_err("this should panic");
    error.downcast_ref::<String>().cloned().or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string())).unwrap()
}

/// Pseudorandom, and the same every time.
struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn column(&mut self, h: &mut Heap<'_>, shape: &corgi::Shape, rows: usize, bytes: bool) -> Handle {
        use corgi::Shape::*;
        match shape {
            // A base and a spread, to reach every width that corgi stores, a constant's included.
            Int => {
                let bits = if bytes { 8 } else { [0, 3, 8, 9, 16, 17, 32, 33, 62][self.below(9)] };
                let base = if bytes { 0 } else { [0, -100, 1 << 40, i64::MIN][self.below(4)] };
                h.i64((0..rows).map(|_| base + self.below(1usize << bits) as i64).collect())
            }
            Float => h.f64((0..rows).map(|_| [f64::from_bits(self.below(usize::MAX >> 2) as u64), -0.0, f64::INFINITY, f64::NAN][self.below(4)]).collect()),
            Unit => h.unit(rows),
            Prod(fields) => { let fields: Vec<_> = fields.iter().map(|f| self.column(h, f, rows, bytes)).collect(); h.prod(fields) }
            List(of) => {
                let most = 1 + self.below(4);
                let ends: Vec<usize> = (0..rows).scan(0, |end, _| { *end += self.below(most); Some(*end) }).collect();
                let elems = self.column(h, of, ends.last().copied().unwrap_or(0), bytes);
                h.list_from_ends(ends, elems).unwrap()
            }
            Sum(of) => {
                let tags: Vec<usize> = (0..rows).map(|_| self.below(of.len())).collect();
                let variants = of.iter().enumerate().map(|(i, s)| self.column(h, s, tags.iter().filter(|&&t| t == i).count(), bytes)).collect();
                h.sum_from_tags(tags, variants).unwrap()
            }
            Opaque(_) => unreachable!(),
        }
    }
}

/// A function that returns its own lanes gives back every type, at every width corgi stores, over
/// batches of one call and of several.
#[test]
fn every_type_crosses_and_returns() {
    let types = ["(int)", "(int, float, ())", "(byte)", "(List(byte))", "(List(List(int)), int)", "(Option(int))",
        "({int | () | List({float | (byte, int)}) | float})", "(List(Result((int, float), List(byte))), Option(Option(float)))"];
    let mut random = Random(7);
    for ty in types {
        let wasm = module(&[("same", &format!("{ty} -> {ty}"), "(local.get $args)")]);
        let f = one(&wasm, Options { failure: Failure::Panic, ..Options::default() });
        assert_eq!(f.input(), f.output());
        for rows in [1, 2, 100, 8192, 8193, 30_000] {
            for _ in 0..4 {
                let mut heap = Heap::new();
                // Bytes and other integers mix in some types, so keep those all to bytes.
                let column = random.column(&mut heap, f.input(), rows, ty.contains("byte"));
                let want = { let column = heap.share(&column); corgi::publish(&mut heap, column).unwrap() };
                let got = f.eval(&mut heap, column);
                assert_eq!(corgi::publish(&mut heap, got).unwrap(), want, "{ty}, {rows} rows");
            }
        }
    }
}

#[test]
fn no_arguments_run_once_per_row() {
    let f = one(&module(&[("seven", "() -> int", &each("(i64.const 7)"))]), Options::default());
    assert_eq!(options(&eval(&f, |h| h.unit(3))), [Some(7); 3]);
}

/// Exactly the rows that divide by zero are `None`, however the rows are batched.
#[test]
fn a_trap_fails_its_row_alone() {
    let f = one(&divide(), Options::default());
    let mut random = Random(11);
    let n = 20_000;
    let a: Vec<i64> = (0..n).map(|i| i as i64).collect();
    let b: Vec<i64> = (0..n).map(|_| if random.below(500) == 0 { 0 } else { 1 + random.below(9) as i64 }).collect();
    let want: Vec<_> = a.iter().zip(&b).map(|(a, b)| a.checked_div(*b)).collect();
    assert!(want.iter().filter(|x| x.is_none()).count() > 10);
    assert_eq!(options(&eval(&f, ints(&[a.clone(), b.clone()]))), want);
    let mut at = 0;
    while at < n {
        let end = n.min(at + 1 + random.below(3000));
        assert_eq!(options(&eval(&f, ints(&[a[at..end].to_vec(), b[at..end].to_vec()]))), want[at..end]);
        at = end;
    }
}

/// A row fails for the work it does, not for its neighbors': a batch may use far more fuel than
/// one row may, and a batch of cheap rows does not pay for a row that is over.
#[test]
fn fuel_is_each_rows_own() {
    let f = one(&work(), Options { fuel: Some(100_000), ..Options::default() });
    let limit = (0..100_000).collect::<Vec<i64>>().partition_point(|&n| options(&eval(&f, ints(&[vec![n]]))) == [Some(1)]) as i64;
    assert!((5_000..50_000).contains(&limit), "{limit}");
    // One row over, among idle ones: they leave almost all of the batch's fuel to it.
    for n in [1, 2, 3, 100, 10_000] {
        let mut rows = vec![1; n];
        rows[n / 2] = limit;
        let want: Vec<_> = rows.iter().map(|&w| (w < limit).then_some(1)).collect();
        assert_eq!(options(&eval(&f, ints(&[rows]))), want);
    }
    // Every row just within.
    assert_eq!(options(&eval(&f, ints(&[vec![limit - 1; 500]]))), [Some(1); 500]);
}

/// Spin `n` times.
fn spend(n: usize) -> String {
    format!(r#"(local.set $n (i64.const {n}))
        (loop $down (local.set $n (i64.sub (local.get $n) (i64.const 1))) (br_if $down (i64.gt_s (local.get $n) (i64.const 0))))"#)
}

/// A function `f` of one literal, where `prepare` gives an `i32` from `$literals`, and each row's result is `expr`.
fn with_literal(ty: &str, prepare: &str, body: &str) -> Vec<u8> {
    let export = format!(r#"(func (export "ddir-prepare:f") (param $literals i32) (result i32) (local $n i64) {prepare})"#);
    module_and(&export, &[("f", ty, body)])
}

/// Literals are prepared once each, across batches, and apart from the rows, which each get their own.
#[test]
fn literals_are_prepared_once() {
    // How many were prepared when this one was.
    let count = "(global.set $kept (i32.add (global.get $kept) (i32.const 1))) (global.get $kept)";
    let ty = "(int) -> (int) -> (int, int)";
    // The other argument goes back as it came, beside the count.
    let body = format!(r#"(drop (block (result i32) {}))
        (local.set $i (call $alloc (i32.const 16)))
        (i64.store (local.get $i) (i64.load (local.get $out)))
        (i64.store offset=8 (local.get $i) (i64.load (local.get $args)))
        (local.get $i)"#, each("(i64.extend_i32_s (local.get $prepared))"));
    let f = one(&with_literal(ty, count, &body), Options { failure: Failure::Panic, ..Options::default() });
    let run = |literals: Vec<i64>| {
        let others: Vec<i64> = (0..literals.len() as i64).collect();
        let out = eval(&f, ints(&[literals, others.clone()]));
        assert_eq!(*out.root().child(1).unwrap().ints(), others);
        out.root().child(0).unwrap().ints().to_vec()
    };
    assert_eq!(run(vec![5, 5, 7, 5]), [1, 1, 2, 1]);
    assert_eq!(run(vec![7, 9, 5]), [2, 3, 1]);
    assert_eq!(run(vec![5; 20_000]), [1; 20_000]);
}

/// A literal that cannot be prepared fails its own rows, and no others.
#[test]
fn a_bad_literal_fails_its_rows() {
    let prepare = "(i32.wrap_i64 (i64.div_s (i64.const 1000) (i64.load (i32.load (local.get $literals)))))";
    let body = each(&format!("(i64.div_s (i64.extend_i32_s (local.get $prepared)) {})", arg(0)));
    let wasm = with_literal("(int) -> (int) -> int", prepare, &body);
    let f = one(&wasm, Options::default());
    let mut random = Random(5);
    let literals: Vec<i64> = (0..300).flat_map(|_| { let l = random.below(4) as i64; vec![l; 1 + random.below(60)] }).collect();
    let others: Vec<i64> = literals.iter().map(|_| random.below(20) as i64).collect();
    let want: Vec<_> = literals.iter().zip(&others).map(|(&l, &x)| 1000i64.checked_div(l)?.checked_div(x)).collect();
    assert_eq!(options(&eval(&f, ints(&[literals, others]))), want);
    assert_eq!(options(&eval(&f, ints(&[vec![0; 20_000], vec![1; 20_000]]))), [None; 20_000]);

    let strict = one(&wasm, Options { failure: Failure::Panic, ..Options::default() });
    assert!(panics(|| eval(&strict, ints(&[vec![0, 0], vec![1, 1]]))).contains("divide by zero"));
}

/// Preparing is not charged to the row that came first.
#[test]
fn preparing_has_its_own_fuel() {
    let f = |once, always| {
        let body = format!("{} {}", spend(always), each("(i64.const 1)"));
        let wasm = with_literal("(int) -> () -> int", &format!("{} (i32.const 0)", spend(once)), &body);
        one(&wasm, Options { fuel: Some(100_000), ..Options::default() })
    };
    // Each part takes well over half of the fuel. Neither may take more than all of it.
    for (once, always, want) in [(9_000, 9_000, Some(1)), (50_000, 1, None), (1, 50_000, None)] {
        let f = f(once, always);
        for _ in 0..3 { assert_eq!(options(&eval(&f, ints(&[vec![3, 3]]))), [want; 2], "{once}, {always}"); }
    }
    // A function may take no literals, for work that needs none, or nothing at all.
    for (ty, input) in [("() -> (int) -> int", Some(vec![1, 2])), ("() -> () -> int", None)] {
        let four = one(&with_literal(ty, "(i32.const 4)", &each("(i64.extend_i32_s (local.get $prepared))")), Options::default());
        let got = eval(&four, |h| match input { Some(xs) => { let xs = h.i64(xs); h.prod([xs]) }, None => h.unit(2) });
        assert_eq!(options(&got), [Some(4); 2]);
    }
}

/// The same for memory: together these rows need more than one row may.
#[test]
fn memory_is_each_rows_own() {
    let wasm = module(&[("len", "(List(int)) -> int", &each("(i64.const 1)"))]);
    let f = one(&wasm, Options { memory: 1 << 20, ..Options::default() });
    let mut lens = vec![50_000; 40];
    lens[17] = 200_000;
    let want: Vec<_> = lens.iter().map(|&n| (n < 100_000).then_some(1)).collect();
    let got = eval(&f, |h| {
        let ends: Vec<usize> = lens.iter().scan(0, |end, n| { *end += n; Some(*end) }).collect();
        let elems = h.i64(vec![1; *ends.last().unwrap()]);
        let list = h.list_from_ends(ends, elems).unwrap();
        h.prod([list])
    });
    assert_eq!(options(&got), want);
}

#[test]
fn an_int_past_a_byte_fails_its_row() {
    let f = one(&module(&[("ok", "(byte) -> int", &each("(i64.const 1)"))]), Options::default());
    assert_eq!(options(&eval(&f, ints(&[vec![0, 255, 256, -1, 9]]))), [Some(1), Some(1), None, None, Some(1)]);
}

/// WebAssembly leaves open which NaN an operation gives, so a function returns only one.
#[test]
fn every_nan_returned_is_the_same() {
    let f = one(&module(&[("same", "(float) -> (float)", "(local.get $args)")]), Options { failure: Failure::Panic, ..Options::default() });
    let got = eval(&f, |h| { let xs = h.f64(vec![-f64::NAN, f64::from_bits(0x7ff8_0000_0000_0001), -0.0]); h.prod([xs]) });
    let bits: Vec<_> = got.root().child(0).unwrap().floats().iter().map(|x| x.to_bits()).collect();
    assert_eq!(bits, [f64::NAN, f64::NAN, -0.0].map(f64::to_bits));
}

#[test]
fn failure_can_panic_instead() {
    let f = one(&divide(), Options { failure: Failure::Panic, ..Options::default() });
    assert_eq!(*eval(&f, ints(&[vec![6, 9], vec![3, 3]])).root().ints(), [2, 3]);
    let error = panics(|| eval(&f, ints(&[vec![6, 9], vec![3, 0]])));
    assert!(error.contains("`quotient` failed on a row") && error.contains("divide by zero"), "{error}");
}

/// A module that breaks the interface is stopped, rather than believed or allowed to corrupt.
#[test]
fn broken_modules_are_refused() {
    let refused = |wasm: &[u8]| load(wasm, Options::default()).err().expect("a refusal");
    assert!(refused(b"not wasm").contains("magic"));
    assert!(refused(&wat::parse_str(r#"(module (import "wasi" "clock" (func)))"#).unwrap()).contains("imports `wasi.clock`"));
    assert!(refused(&wat::parse_str("(module)").unwrap()).contains("no `ddir-type:`"));
    assert!(refused(&module(&[("f", "(int) -> str", "(local.get $args)")])).contains("`f`: type"));
    // Literals, or the export that takes them, without the other.
    assert!(refused(&module(&[("f", "(int) -> (int) -> int", "(local.get $args)")])).contains("`f`: `ddir-prepare:`"));
    assert!(refused(&with_literal("(int) -> int", "(i32.const 0)", "(local.get $args)")).contains("`f`: `ddir-prepare:`"));
    let no_call = r#"(module (memory (export "memory") 1) (func (export "ddir-type:f") (result i32) (i32.const 0)))"#;
    assert!(refused(&wat::parse_str(no_call).unwrap()).contains("`f`"));

    let broken = |ty: &str, body: &str| {
        let f = one(&module(&[("f", ty, body)]), Options::default());
        panics(|| eval(&f, ints(&[vec![3, 1]])))
    };
    // Results out of memory, of the wrong length, and with ends and variants that are not.
    assert!(broken("(int) -> int", "(i32.const -4)").contains("outside its memory"));
    let store = |at: usize, value: i32| format!("(i32.store offset={at} (local.get $args) (i32.const {value}))");
    assert!(broken("(int) -> int", &format!("{} (local.get $args)", store(0, -8))).contains("outside its memory"));
    assert!(broken("(int) -> int", &format!("{} (local.get $args)", store(4, 1))).contains("1 elements for 2 rows"));
    // The argument lane is 3, 0, 1, 0 as `u32` words, and starts with the byte 3.
    assert!(broken("(int) -> List(int)", "(local.get $args)").contains("out of order"));
    assert!(broken("(int) -> {() | ()}", "(local.get $args)").contains("a variant"));
}

#[test]
fn registering_checks_every_name_first() {
    let seven = each("(i64.const 7)");
    let wasm = module(&[("lucky", "() -> int", &seven), ("fsqrt", "() -> int", &seven)]);
    assert!(ddir_wasm::register(&wasm, Options::default()).unwrap_err().contains("`fsqrt` is a builtin"));
    assert!(interactive::lambda::lookup("lucky").is_none());
}

/// A program maintains results through a function, failures included, and a retraction cancels
/// what its insertion produced though it arrives in another batch.
#[test]
fn programs_call_functions_incrementally() {
    use interactive::server::{host_time, Server};
    ddir_wasm::register(&divide(), Options::default()).unwrap();
    let source = r#"
        let pairs = input 0 : (int, (int, int));
        output "out" = pairs | map((k, (a, b)) -> (k, (a, b) call quotient match (None (_ -> -1), Some (q -> q))));
        output "failures" = pairs | filter((_, (a, b)) -> (a, b) call quotient match (None (_ -> 1), Some (_ -> 0))) | map(_ -> (0, ())) | count;
    "#;
    for workers in [1, 3] {
        timely::execute(timely::Config::process(workers), move |worker| {
            let mut program = interactive::lower::lower_tree(interactive::parse::pipe::parse(source));
            interactive::passes::optimize(&mut program);
            let mut server = Server::new();
            server.install(worker, "p", &program).unwrap();
            if worker.index() == 0 {
                for (row, time) in [("1 val=tuple(12,4)", 0), ("2 val=tuple(5,0)", 0), ("3 val=tuple(9,2)", 0),
                    ("2 val=tuple(5,0) diff=-1", 1), ("2 val=tuple(5,5)", 1), ("3 val=tuple(9,2) diff=-1", 1), ("3 val=tuple(9,0)", 1),
                    ("3 val=tuple(9,0) diff=-1", 2)] {
                    server.feed("p", &0.into(), row, time).unwrap();
                }
            }
            server.advance_input("p", &0.into(), &host_time(3)).unwrap();
            let mut read = |name: &str, time| {
                let mut rows = server.snapshot_as_of(worker, name, &host_time(time)).unwrap().rows();
                rows.sort();
                rows.into_iter().map(|(k, v, d)| format!("{k} {v} {d}")).collect::<Vec<_>>()
            };
            let got: Vec<_> = [0, 1, 2].map(|t| (read("p::out", t), read("p::failures", t))).into();
            if worker.index() == 0 {
                let want = [(vec!["1 3 1", "2 -1 1", "3 4 1"], vec!["0 1 1"]), (vec!["1 3 1", "2 1 1", "3 -1 1"], vec!["0 1 1"]), (vec!["1 3 1", "2 1 1"], vec![])];
                assert_eq!(got, want.map(|(a, b)| (a.into_iter().map(String::from).collect::<Vec<_>>(), b.into_iter().map(String::from).collect::<Vec<_>>())));
            }
        }).unwrap().join().into_iter().for_each(|r| r.unwrap());
    }
}
