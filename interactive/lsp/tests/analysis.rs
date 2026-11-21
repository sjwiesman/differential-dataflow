mod common;

use std::path::{Path, PathBuf};

use common::{after, broken_tour, name_at, offset_of, CASCADE, SCOPED, TOUR};
use ddp_lsp::check::Severity;
use ddp_lsp::inlay::{hints, MAX_LABEL};
use ddp_lsp::symbols::{symbols, Symbol};
use ddp_lsp::syntax::{DefKind, Span};
use ddp_lsp::Analysis;

fn errors(a: &Analysis) -> Vec<(&str, &str)> {
    a.diags.iter().filter(|d| d.severity == Severity::Error).map(|d| (&a.text[d.span.start..d.span.end], d.message.as_str())).collect()
}

fn hover(a: &Analysis, offset: usize) -> String {
    ddp_lsp::hover::hover(a, offset).unwrap_or_else(|| panic!("hover at {offset}")).1
}

/// The label of the hint just past the first occurrence of `needle`, if there is one.
fn hint_after(a: &Analysis, needle: &str) -> Option<String> {
    let at = after(&a.text, needle);
    hints(a, Span::new(0, a.text.len())).into_iter().find(|h| h.at == at).map(|h| h.label)
}

/// Each hint as the name it follows and its label.
fn hint_labels(a: &Analysis) -> Vec<(String, String)> {
    hints(a, Span::new(0, a.text.len()))
        .into_iter()
        .map(|h| {
            let name_start = a.text[..h.at].rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '"')).map_or(0, |i| i + 1);
            (a.text[name_start..h.at].to_string(), h.label)
        })
        .collect()
}

fn ddp_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            ddp_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "ddp") {
            out.push(path);
        }
    }
}

fn flatten(symbols: Vec<Symbol>, out: &mut Vec<Symbol>) {
    for mut s in symbols {
        flatten(std::mem::take(&mut s.children), out);
        out.push(s);
    }
}

#[test]
fn example_and_bench_programs_check_without_errors() {
    let mut files = Vec::new();
    for dir in ["../examples", "../bench"] {
        ddp_files(Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).as_path(), &mut files);
    }
    assert!(files.len() > 50, "{} programs", files.len());
    for file in files {
        let a = Analysis::new(std::fs::read_to_string(&file).unwrap(), None);
        assert!(a.diags.iter().all(|d| d.severity == Severity::Info), "{}: {:?}", file.display(), a.diags);
    }
}

#[test]
fn scan_survives_every_prefix() {
    for text in [TOUR, CASCADE] {
        for end in (0..text.len()).step_by(7).filter(|&e| text.is_char_boundary(e)) {
            let o = ddp_lsp::syntax::scan(&text[..end]);
            ddp_lsp::resolve::resolve(&o);
        }
    }
}

#[test]
fn check_survives_prefixes() {
    for text in [TOUR, CASCADE] {
        for end in (0..text.len()).step_by(997).filter(|&e| text.is_char_boundary(e)) {
            Analysis::new(text[..end].to_string(), None);
        }
    }
}

#[test]
fn every_let_is_in_the_outline_at_its_name() {
    for text in [TOUR, CASCADE] {
        let mut all = Vec::new();
        flatten(symbols(&Analysis::new(text.to_string(), None)), &mut all);
        let lets: Vec<_> = all.iter().filter(|s| s.kind == DefKind::Let).collect();
        assert_eq!(lets.len(), text.lines().filter(|l| l.trim_start().starts_with("let ")).count());
        for s in lets {
            assert_eq!(&text[s.selection.start..s.selection.end], s.name);
            assert!(text[..s.selection.start].ends_with("let "), "{} follows `let `", s.name);
        }
    }
}

#[test]
fn symbols_nest_scopes() {
    let a = Analysis::new(SCOPED.to_string(), None);
    let symbols = symbols(&a);
    let names: Vec<_> = symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["edges", "roots", "cc", "parts"]);
    assert_eq!(symbols[2].children.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["labels", "inner"]);
    assert_eq!(symbols[0].detail.as_deref(), Some("input \"edges\" ((int), (int))"));
}

#[test]
fn missing_semicolon_is_placed_on_its_statement() {
    let broken = TOUR.replacen("(n, -99) eq, 0) eq);", "(n, -99) eq, 0) eq)", 1);
    assert_ne!(broken, TOUR);
    let a = Analysis::new(broken.clone(), None);
    let errors: Vec<_> = a.diags.iter().filter(|d| d.severity == Severity::Error).collect();
    assert_eq!(errors.len(), 1, "{:?}", a.diags);
    let at = offset_of(&broken, "let scored");
    assert!(errors[0].span.start <= at && at < errors[0].span.end, "{:?} covers `let scored`", errors[0]);
}

#[test]
fn misspelled_name_is_placed_on_the_name() {
    let broken = TOUR.replacen("join(edges,", "join(edgs,", 1);
    let a = Analysis::new(broken, None);
    let errors = errors(&a);
    assert_eq!(errors.len(), 1, "{:?}", a.diags);
    assert_eq!(errors[0].0, "edgs");
    assert!(errors[0].1.contains("edgs"));
}

#[test]
fn shape_conflict_is_placed_on_its_binding() {
    let text = r#"let a = input "a" : ((int), (int));
let b = input "b" : ((int, int), ());
let c = a | join(b, (k, x, y) -> (k, x));
output "c" = c;
"#;
    let a = Analysis::new(text.to_string(), None);
    let errors = errors(&a);
    assert!(!errors.is_empty(), "{:?}", a.diags);
    assert_eq!(errors[0].0, "c");
}

#[test]
fn hover_shows_shape_and_comment() {
    let a = Analysis::new(TOUR.to_string(), None);
    let text = hover(&a, name_at(TOUR, "let scored "));
    assert!(text.contains("let scored : (int, (int, int, int, int))"), "{text}");
    assert!(text.contains("Scalars: arithmetic"), "{text}");

    let text = hover(&a, name_at(TOUR, "let edges "));
    assert!(text.contains("from input 0"), "{text}");

    // A feedback variable with no `var` has the shape inferred for it.
    let text = hover(&a, name_at(TOUR, "set reach "));
    assert!(text.contains("set reach : (int, ())"), "{text}");
}

#[test]
fn placeholders_check_as_integers() {
    let text = "let a = input \"a\" : (int, int);\nlet b = a | filter((k, v) -> (v, @LIMIT@) lt);\n";
    let a = Analysis::new(text.to_string(), None);
    assert!(a.diags.is_empty(), "{:?}", a.diags);
    assert!(hover(&a, name_at(text, "let b ")).contains("let b : (int, int)"));
}

#[test]
fn shapes_carry_over_while_broken() {
    let good = Analysis::new(TOUR.to_string(), None);
    let broken = Analysis::new(broken_tour(), Some(&good));
    let text = hover(&broken, name_at(&broken.text, "let folded "));
    assert!(text.contains("(int, (int, int))") && text.contains("last version that planned"), "{text}");
}

#[test]
fn lambda_variables_take_the_shapes_of_their_slots_rows() {
    let a = Analysis::new(TOUR.to_string(), None);
    assert_eq!(hint_after(&a, "map((n").as_deref(), Some(": int"));
    assert_eq!(hint_after(&a, "join(edges, (_, _, dst").as_deref(), Some(": int"));
    assert_eq!(hint_after(&a, "map((k, f").as_deref(), Some(": float"));
    assert_eq!(hint_after(&a, "map((a, s").as_deref(), Some(": {int | int}"));
    // A whole-row pattern, and the names of the body's `let ... in` chain.
    assert_eq!(hint_after(&a, "flatmap(row").as_deref(), Some(": (int, int)"));
    assert_eq!(hint_after(&a, "row -> let (a").as_deref(), Some(": int"));
    assert_eq!(hint_after(&a, "row -> let (a, b").as_deref(), Some(": int"));
    assert_eq!(hint_after(&a, "= row in let l").as_deref(), Some(": List(int)"));
}

#[test]
fn names_of_nested_lambdas_have_no_hint() {
    let a = Analysis::new(TOUR.to_string(), None);
    // The `fold` step `(acc, x) -> ...` and the `match` arm `(a, x) -> ...`.
    for needle in ["fold ((acc", "fold ((acc, x", "Fwd ((a", "Fwd ((a, x"] {
        assert_eq!(hint_after(&a, needle), None, "{needle}");
    }
}

#[test]
fn value_and_delay_lambdas_have_hints() {
    let text = "let p = input 0 : (int, int) | value((a, b) -> (a, b) add) | delay((_, s) -> s);\n";
    let a = Analysis::new(text.to_string(), None);
    assert_eq!(hint_after(&a, "value((a").as_deref(), Some(": int"));
    assert_eq!(hint_after(&a, "delay((_, s").as_deref(), Some(": int"));
}

#[test]
fn hints_skip_shapes_the_text_already_writes() {
    let text = r#"let e = input "e" : ((int), (int));
let f = e | map((k, v) -> (v, k));
loop: {
    var r : ((int), (int));
    set r = e + r | distinct;
    set q = f + q | distinct;
}
output "a" = f;
output "b" : ((int), (int)) = f;
"#;
    let a = Analysis::new(text.to_string(), None);
    assert!(a.diags.is_empty(), "{:?}", a.diags);
    let expected = [("f", ": ((int), (int))"), ("k", ": (int)"), ("v", ": (int)"), ("q", ": ((int), (int))"), ("\"a\"", ": ((int), (int))")];
    assert_eq!(hint_labels(&a), expected.map(|(n, l)| (n.to_string(), l.to_string())));
}

#[test]
fn a_var_without_a_shape_is_hinted_at_the_var() {
    let text = "let e = input \"e\" : ((int), ());\nloop: {\n    var r;\n    set r = e + r | distinct;\n}\n";
    let a = Analysis::new(text.to_string(), None);
    assert!(a.diags.is_empty(), "{:?}", a.diags);
    assert_eq!(hint_labels(&a), [("r".to_string(), ": ((int), ())".to_string())]);
}

#[test]
fn long_hints_are_cut_and_whole_in_the_tooltip() {
    let text = "let w = input \"w\" : ((int, int, int, int, int, int), (int, int, int, int, int, int)) | map((k, v) -> (k, v));\n";
    let a = Analysis::new(text.to_string(), None);
    let hints = hints(&a, Span::new(0, text.len()));
    let w = &hints[0];
    assert_eq!(w.label.chars().count(), MAX_LABEL);
    assert!(w.label.starts_with(": ((int, int") && w.label.ends_with("..."), "{}", w.label);
    assert_eq!(w.tooltip.as_deref(), Some("((int, int, int, int, int, int), (int, int, int, int, int, int))"));
    // `k` fits.
    assert_eq!(hints[1].label, ": (int, int, int, int, int, int)");
    assert_eq!(hints[1].tooltip, None);
}

#[test]
fn a_program_that_stops_planning_keeps_collection_hints_only() {
    let good = Analysis::new(TOUR.to_string(), None);
    let broken = Analysis::new(broken_tour(), Some(&good));
    let hints = hints(&broken, Span::new(0, broken.text.len()));
    assert!(hints.iter().all(|h| !h.param), "{hints:?}");
    let folded = after(&broken.text, "let folded");
    let hint = hints.iter().find(|h| h.at == folded).expect("folded keeps its hint");
    assert_eq!(hint.label, ": (int, (int, int))");
    assert!(hint.tooltip.as_deref().is_some_and(|t| t.contains("last version that planned")), "{hint:?}");
}
