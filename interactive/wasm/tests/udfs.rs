//! The example functions, as Rust compiles them. Needs `rustup target add wasm32-unknown-unknown`:
//! `cargo test -p ddir-wasm --test udfs -- --ignored`.

use std::process::Command;

use interactive::server::evaluate;
use interactive::{lower, parse};

#[test]
#[ignore = "builds for wasm32-unknown-unknown"]
fn example_functions_run_in_a_program() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/udfs");
    // The configuration of the outer build is for another target.
    let status = Command::new("cargo").args(["build", "--release"]).current_dir(dir).env_remove("RUSTFLAGS").env_remove("CARGO_TARGET_DIR").status().unwrap();
    assert!(status.success());
    let wasm = std::fs::read(format!("{dir}/target/wasm32-unknown-unknown/release/udfs.wasm")).unwrap();
    // Little fuel, so that the endless call ends soon.
    let options = ddir_wasm::Options { fuel: Some(20_000_000), ..Default::default() };
    let names = ddir_wasm::register(&wasm, options).unwrap();
    assert_eq!(names.len(), 8);

    let program = lower::lower_tree(parse::pipe::parse(r#"
        let pairs = input 0 : (int, (int, int));
        output "mix" = pairs | map((k, p) -> (k, p call mix));
        output "careless" = pairs | map((k, p) -> (k, p call careless));
        output "jaro" = pairs | map((k, _) -> (k, ("MARTHA", "MARHTA") call jaro_winkler));
        output "not_text" = pairs | map((k, (a, _)) -> (k, (a enlist, "x") call jaro_winkler));
        output "literal" = pairs | map((k, _) -> (k, ("^[a-z]+-\d{4}$", "order-1234") call regex_match));
        output "filtered" = pairs | map((k, (_, b)) -> (k, ((b, 0) eq, "order-1", "1-order") select)) | filter((_, l) -> ("^order-", l) call regex_match match (None (_ -> 0), Some (m -> m)));
        output "one_of" = pairs | map((k, (a, _)) -> (k, ([12, 14, 300], a) call one_of));
        output "varied" = pairs | map((k, (_, b)) -> (k, (((b, 0) gt, "^o", "(") select, "order") call regex_match));
        output "words" = pairs | map((k, _) -> (k, " Hello  WORLD " call words));
        output "peak" = pairs | map((k, _) -> (k, ([1.5, 4.5, 2.5], FLOOR) call peak));
    "#.replace("FLOOR", "(5.0, 1) branch Option map_variant None (_ -> ())").as_str()));
    let inputs = vec![vec!["1 val=tuple(12,5)".into(), "2 val=tuple(200,0)".into(), "3 val=tuple(300,-1)".into()]];
    let out = evaluate(timely::Config::process(2), &program, &inputs);
    let rows = |name: &str| {
        let mut rows: Vec<_> = out[name].rows().into_iter().map(|(_, v, d)| { assert_eq!(d, 1); v }).collect();
        rows.sort();
        rows
    };
    let some_int = |x: i64| format!("inject(1,{x})");
    let none = "inject(0,tuple())".to_string();
    let mut mix = [(12i64, 5i64), (200, 0), (300, -1)].map(|(a, b)| some_int((a.wrapping_mul(3) ^ b).wrapping_add(a >> 7)));
    mix.sort();
    assert_eq!(rows("mix"), mix);
    // Only 12/5 returns: one of the others panics, and the other never ends.
    assert_eq!(rows("careless"), [none.clone(), none.clone(), some_int(2)]);
    assert!(rows("jaro")[0].starts_with("inject(1,0.961"), "{:?}", rows("jaro"));
    // 12 is ASCII, 200 alone is not UTF-8, and 300 is not a byte.
    assert_eq!(rows("not_text").iter().filter(|v| **v == none).count(), 2);
    assert_eq!(rows("literal"), vec!["inject(1,1)"; 3]);
    assert_eq!(rows("filtered").len(), 1);
    assert_eq!(rows("one_of"), ["inject(1,0)", "inject(1,1)", "inject(1,1)"]);
    // One row's pattern matches, and the others' does not compile.
    assert_eq!(rows("varied"), [none.clone(), none.clone(), some_int(1)]);
    // Bytes: "hello" and "world".
    assert_eq!(rows("words")[0], "inject(1,list(list(104,101,108,108,111),list(119,111,114,108,100)))");
    let low: Vec<String> = "peak 4.5 is low".bytes().map(|b| b.to_string()).collect();
    assert_eq!(rows("peak")[0], format!("inject(1,inject(1,list({})))", low.join(",")));
}
