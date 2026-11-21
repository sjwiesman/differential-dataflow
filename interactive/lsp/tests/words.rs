//! The editor grammars highlight every word the server completes.

use std::collections::HashSet;
use std::path::Path;

use ddp_lsp::words;

/// The identifiers in a grammar file, read as plain text.
fn grammar_words(path: &str) -> HashSet<String> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).map(str::to_string).collect()
}

#[test]
fn each_grammar_has_every_word() {
    let pairs = [words::STATEMENTS, words::SOURCES, words::SHAPES, words::LAMBDA_WORDS, words::FUNCTIONS];
    let all: Vec<&str> = words::PIPE_OPS.iter().map(|w| w.0).chain(pairs.iter().flat_map(|list| list.iter().map(|w| w.0))).collect();
    for grammar in ["../editors/vim/syntax/ddp.vim", "../editors/vscode/syntaxes/ddp.tmLanguage.json"] {
        let known = grammar_words(grammar);
        let missing: Vec<&str> = all.iter().copied().filter(|w| !known.contains(*w)).collect();
        assert!(missing.is_empty(), "{grammar} does not highlight {missing:?}");
    }
}
