//! Generate single-site edits in original source coordinates. Replanning
//! the edited source rebinds scalar slots in their original type scope.
use crate::program::Program;
use interactive::parse::pipe::located::{Binding, Operator};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ops::Range;

pub const FAMILIES: &[&str] = &[
    "comparison",
    "arithmetic",
    "boolean",
    "distinct",
    "filter",
    "retraction",
    "contribution",
    "membership",
    "time",
    "reduction",
];

#[derive(Debug, Serialize)]
pub struct Site {
    pub id: String,
    pub binding: String,
    pub family: &'static str,
    /// The file, with a line, column and span relative to it.
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub span: Range<usize>,
    pub before: String,
    pub after: String,
    pub probe: String,
    #[serde(skip)]
    pub edit: [(Range<usize>, String); 1],
}

impl Site {
    pub fn apply(&self, program: &Program) -> String {
        program.edit(&self.edit)
    }
}

// Fixed FNV-1a for reproducible names across machines and compiler releases.
// Catalog construction checks for collisions. No byte offset enters the id.
pub fn fingerprint(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

fn probe(binding: &str) -> String {
    format!("ddirmut_{}", fingerprint(binding))
}

/// Hashed name of a binding. Unlike the displayed path, it separates a
/// function from a loop of the same name.
fn identity(binding: &Binding) -> String {
    let kind = if binding.in_function { "func " } else { "" };
    format!("{kind}{}", binding.path.join("::"))
}

pub fn enumerate(program: &Program, binding: &Binding) -> Result<Vec<Site>, String> {
    let source = program.text.as_str();
    let (file, base) = program.locate(&binding.span)?;
    let name = binding.path.join("::");
    let identity = identity(binding);
    let mut sites = Vec::new();
    let mut counts = BTreeMap::new();
    let mut edit = |family: &'static str, span: Range<usize>, after: &str| {
        let before = &source[span.clone()];
        let key = format!("{identity}/{family}/{before}/{after}");
        let count = counts.entry(key.clone()).or_insert(0);
        *count += 1;
        let prefix = &source[base..span.start];
        sites.push(Site {
            id: format!("{}-{count}", fingerprint(&key)),
            binding: name.clone(),
            family,
            file: file.to_string(),
            line: 1 + prefix.bytes().filter(|&b| b == b'\n').count(),
            column: 1 + prefix.rsplit('\n').next().unwrap().chars().count(),
            span: span.start - base..span.end - base,
            before: before.to_string(),
            after: after.to_string(),
            probe: probe(&identity),
            edit: [(span, after.to_string())],
        });
    };
    for operator in &binding.operators {
        match operator {
            Operator::Stage { span, word, strict } => match &source[word.clone()] {
                "filter" => edit("filter", span.clone(), ""),
                "distinct" => edit("distinct", span.clone(), ""),
                "delay" => edit("time", span.clone(), ""),
                "min" => edit("reduction", word.clone(), "distinct"),
                "sum" => edit("reduction", word.clone(), "count"),
                "negate" => edit("retraction", span.clone(), ""),
                "-" | "+" => {
                    edit(
                        "retraction",
                        word.clone(),
                        if &source[word.clone()] == "-" {
                            "+"
                        } else {
                            "-"
                        },
                    );
                    edit("contribution", span.clone(), "");
                }
                "half_join" => {
                    if let Some(bit) = strict {
                        edit(
                            "time",
                            bit.clone(),
                            if &source[bit.clone()] == "0" {
                                "1"
                            } else {
                                "0"
                            },
                        );
                    }
                }
                _ => (),
            },
            Operator::Membership(span) => edit(
                "membership",
                span.clone(),
                if &source[span.clone()] == "!" {
                    "?"
                } else {
                    "!"
                },
            ),
            Operator::Scalar(span) => scalar(source, span.clone(), &mut edit),
        }
    }
    sites.sort_by_key(|s| s.edit[0].0.start);
    Ok(sites)
}

/// The position after a comment or string at `at`, if one starts there.
fn skip(bytes: &[u8], at: usize, end: usize) -> Option<usize> {
    let find = |from: usize, c| (from..end).find(|&i| bytes[i] == c);
    match bytes[at] {
        b'#' => Some(find(at, b'\n').unwrap_or(end)),
        b'-' if bytes.get(at + 1) == Some(&b'-') => Some(find(at, b'\n').unwrap_or(end)),
        b'"' => Some(find(at + 1, b'"').map_or(end, |i| i + 1)),
        _ => None,
    }
}

// Only postfix operations on tuples. An identical spelling in a pattern,
// field access, string, comment, or longer identifier is not an operator.
fn scalar(
    source: &str,
    span: Range<usize>,
    edit: &mut impl FnMut(&'static str, Range<usize>, &str),
) {
    let bytes = source.as_bytes();
    let mut at = span.start;
    let mut tuple = false;
    while at < span.end {
        let start = at;
        let c = bytes[at];
        at += 1;
        if c.is_ascii_whitespace() {
            continue;
        }
        if let Some(next) = skip(bytes, start, span.end) {
            at = next;
            if c != b'"' {
                continue;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while at < span.end && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            if tuple {
                let replacement = match &source[start..at] {
                    "gt" => Some(("comparison", "ge")),
                    "ge" => Some(("comparison", "gt")),
                    "lt" => Some(("comparison", "le")),
                    "le" => Some(("comparison", "lt")),
                    "eq" => Some(("comparison", "ne")),
                    "ne" => Some(("comparison", "eq")),
                    "add" => Some(("arithmetic", "sub")),
                    "sub" => Some(("arithmetic", "add")),
                    "mul" => Some(("arithmetic", "add")),
                    "all" => Some(("boolean", "any")),
                    "any" => Some(("boolean", "all")),
                    _ => None,
                };
                if let Some((family, after)) = replacement {
                    edit(family, start..at, after);
                }
            }
        }
        tuple = c == b')';
    }
}

/// Inspect input and output of pipe stages, and the final value of each
/// expression. Missing hits can mean an empty result, so they only rank tests.
pub fn instrument(bindings: &[Binding]) -> Vec<(Range<usize>, String)> {
    let mut insertions = BTreeMap::new();
    for binding in bindings {
        let label = probe(&identity(binding));
        if binding.call.is_none() {
            insertions.insert(binding.span.end - 1, format!(" | inspect({label}_out) "));
        }
        for op in &binding.operators {
            if let Operator::Stage { span, .. } = op {
                insertions.insert(span.start, format!(" | inspect({label}_in) "));
            }
        }
    }
    insertions
        .into_iter()
        .map(|(at, text)| (at..at, text))
        .collect()
}
