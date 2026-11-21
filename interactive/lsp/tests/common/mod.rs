//! Programs and helpers the test files share.
#![allow(dead_code)]

/// Every construct of the language, with a comment above each statement.
pub const TOUR: &str = include_str!("../../../examples/programs/tour.ddp");
/// A long generated program with nested scopes and `::` paths.
pub const CASCADE: &str = include_str!("../../../tests/plan_pairs/expected/ldbc_cascade.ddp");

/// A scope with a feedback variable, a binding read inside it, and a path out of it.
pub const SCOPED: &str = r#"let edges = input "edges" : ((int), (int));
let roots = input "roots" : ((int), ());
cc: {
    set labels = roots | map((n, _) -> (n, n)) + edges | min;
    let inner = labels | distinct;
}
output "parts" = cc::labels | filter((k, v) -> (k, v) eq);
"#;

pub fn offset_of(text: &str, needle: &str) -> usize {
    text.find(needle).unwrap_or_else(|| panic!("{needle:?} is in the text"))
}

/// The offset just past the first occurrence of `needle`.
pub fn after(text: &str, needle: &str) -> usize {
    offset_of(text, needle) + needle.len()
}

/// The offset of the name a declaration such as `"let scored "` ends with.
pub fn name_at(text: &str, declaration: &str) -> usize {
    let words = declaration.trim_end();
    offset_of(text, declaration) + words.rfind(' ').map_or(0, |i| i + 1)
}

/// The tour with `let scored` broken, so it does not plan.
pub fn broken_tour() -> String {
    TOUR.replacen("let scored", "let scored )", 1)
}

/// The LSP position of byte `offset` in `text`, whose columns count UTF-16 code units.
pub fn position(text: &str, offset: usize) -> serde_json::Value {
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let line = text[..line_start].matches('\n').count();
    let character = text[line_start..offset].encode_utf16().count();
    serde_json::json!({ "line": line, "character": character })
}
