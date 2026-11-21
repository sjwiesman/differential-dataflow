mod common;

use common::{after, SCOPED, TOUR};
use ddp_lsp::complete::{complete, Item, ItemKind};
use ddp_lsp::Analysis;

/// Insert `typed` after the first occurrence of `needle` in `base`, and complete at its end. As
/// in the server, the edit is analyzed with `base` as the previous version, so shapes carry over
/// while the edit does not plan.
fn complete_after(base: &str, needle: &str, typed: &str) -> Vec<Item> {
    let at = after(base, needle);
    let text = format!("{}{typed}{}", &base[..at], &base[at..]);
    let previous = Analysis::new(base.to_string(), None);
    complete(&Analysis::new(text, Some(&previous)), at + typed.len())
}

/// Complete at the end of `text`.
fn complete_at_end(text: &str) -> Vec<Item> {
    complete(&Analysis::new(text.to_string(), None), text.len())
}

/// The labels in the order an editor sorts them.
fn labels(items: &[Item]) -> Vec<&str> {
    let mut sorted: Vec<&Item> = items.iter().collect();
    sorted.sort_by(|a, b| a.sort.cmp(&b.sort));
    sorted.into_iter().map(|i| i.label.as_str()).collect()
}

#[test]
fn after_a_pipe_offers_operators() {
    let items = complete_after(TOUR, "let counted = edges", " | ");
    let names = labels(&items);
    assert!(names.contains(&"map") && names.contains(&"join") && names.contains(&"sum"), "{names:?}");
    assert!(items.iter().all(|i| i.kind == ItemKind::Operator));
}

#[test]
fn a_join_argument_offers_bindings_with_shapes() {
    let items = complete_after(TOUR, "let proposals = reach | join(", "sc");
    let scored = items.iter().find(|i| i.label == "scored").expect("scored is offered");
    assert_eq!(scored.detail.as_deref(), Some("(int, (int, int, int, int))"));
    assert!(scored.doc.as_deref().is_some_and(|d| d.contains("Scalars: arithmetic")), "{scored:?}");
    // The scope's own variable comes first, with its shape.
    let reach = items.iter().find(|i| i.label == labels(&items)[0]).unwrap();
    assert_eq!((reach.label.as_str(), reach.detail.as_deref()), ("reach", Some("(int, ())")));
    assert!(items.iter().any(|i| i.label == "input" && i.kind == ItemKind::Keyword));
}

#[test]
fn an_unclosed_lambda_offers_its_parameters_first() {
    let items = complete_at_end("let a = input \"a\" : ((int), (int));\nlet b = a | map((k, (v)) -> (k, ");
    let names = labels(&items);
    assert_eq!(&names[..2], ["k", "v"], "{names:?}");
    assert!(names.contains(&"eq") && names.contains(&"cap_list"), "{names:?}");
}

#[test]
fn a_join_lambda_pattern_starts_after_the_last_comma() {
    let items = complete_at_end("let a = input \"a\" : ((int), (int));\nlet b = a | join(a, (k, x, y) -> (k, (x, y) ");
    let names = labels(&items);
    assert_eq!(&names[..3], ["k", "x", "y"], "{names:?}");
    assert!(!names.contains(&"a"), "the join's other side is not a parameter: {names:?}");
}

#[test]
fn corgi_let_names_are_parameters() {
    let items = complete_at_end("let b = a | map((k, v) -> let w = (v, 1) add in (k, ");
    let names = labels(&items);
    assert_eq!(&names[..3], ["k", "v", "w"], "{names:?}");
}

#[test]
fn after_call_offers_functions() {
    let items = complete_at_end("let b = a | map((k, v) -> (k, v call f");
    let names = labels(&items);
    assert!(names.contains(&"fsqrt") && names.contains(&"bit_length"), "{names:?}");
    assert!(!names.contains(&"k"), "{names:?}");
}

#[test]
fn a_path_offers_that_scopes_bindings() {
    assert_eq!(labels(&complete_after(SCOPED, "}\n", "output \"o\" = cc::")), ["inner", "labels"]);
    let rooted = format!("{SCOPED}output \"o\" = ::cc::");
    assert_eq!(labels(&complete_at_end(&rooted)), ["inner", "labels"]);
}

#[test]
fn a_shape_offers_shapes() {
    for text in ["let a = input \"a\" : ((", "var x : (List("] {
        let items = complete_at_end(text);
        let names = labels(&items);
        assert!(names.contains(&"int") && names.contains(&"List"), "{text}: {names:?}");
    }
    // After a declared output shape, the value is a collection.
    let items = complete_at_end("let a = input \"a\" : ((int), ());\noutput \"o\" : ((int), ()) = ");
    let names = labels(&items);
    assert!(names.contains(&"a") && !names.contains(&"int"), "{names:?}");
}

#[test]
fn a_new_statement_offers_keywords() {
    let items = complete_after(SCOPED, "((int), ());\n", "");
    let names = labels(&items);
    assert!(names.contains(&"let") && names.contains(&"output"), "{names:?}");
    // A name being defined offers nothing.
    assert!(complete_at_end("let ne").is_empty());
}

#[test]
fn bindings_are_offered_where_visible() {
    // Inside the scope: its own bindings, nearest first, then the root's.
    let items = complete_after(SCOPED, "let inner = labels | distinct;\n", "    let more = ");
    let names = labels(&items);
    assert_eq!(&names[..2], ["inner", "labels"], "{names:?}");
    assert!(names.contains(&"edges"));
    assert!(!names.contains(&"more"), "the name being defined is not offered: {names:?}");

    // At the root, the scope's bindings are reached by a path only.
    let items = complete_after(SCOPED, "}\n", "output \"o\" = ");
    let names = labels(&items);
    assert!(names.contains(&"cc") && names.contains(&"edges"), "{names:?}");
    assert!(!names.contains(&"labels"), "{names:?}");
}
