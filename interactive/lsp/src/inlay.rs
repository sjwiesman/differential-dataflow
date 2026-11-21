//! Inlay hints: each name's inferred shape, written after it as `: shape`.
//!
//! A collection gets one at its first definition, unless that statement already writes the shape:
//! `var x : shape`, `output "x" : shape`, or a `let` that is only a source
//! (`let e = input 0 : shape;`). A lambda variable gets one wherever [`crate::params`] has its
//! shape.

use crate::syntax::{DefKind, Span, Tok, Token};
use crate::Analysis;

/// A label longer than this many characters is cut, and the tooltip has it whole.
pub const MAX_LABEL: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    /// The byte offset the hint is shown at: just past the name.
    pub at: usize,
    pub label: String,
    pub tooltip: Option<String>,
    /// Whether it is a lambda variable's, rather than a collection's.
    pub param: bool,
}

/// The hints at offsets in `range`, in text order.
pub fn hints(a: &Analysis, range: Span) -> Vec<Hint> {
    let o = &a.outline;
    let mut out = Vec::new();
    for (d, def) in o.defs.iter().enumerate() {
        let (at, shape, param) = match def.kind {
            DefKind::Param => match a.param_shapes.get(&d) {
                Some(shape) => (def.span.end, shape.as_str(), true),
                None => continue,
            },
            DefKind::Let | DefKind::Set | DefKind::Var | DefKind::Output => {
                let Some(shape) = a.shape_of(d).filter(|_| collection_hinted(a, d)) else { continue };
                // An output's span is its name inside the quotes; the hint goes after the quote.
                let at = if def.kind == DefKind::Output { def.span.end + 1 } else { def.span.end };
                (at.min(a.text.len()), shape, false)
            }
            DefKind::Type | DefKind::Scope => continue,
        };
        if !range.touches(at) {
            continue;
        }
        let full = format!(": {shape}");
        let cut = full.chars().count() > MAX_LABEL;
        let label = if cut { format!("{}...", full.chars().take(MAX_LABEL - 3).collect::<String>()) } else { full };
        let mut tooltip = cut.then(|| shape.to_string());
        if a.stale && !param {
            let note = "Shape from the last version that planned.";
            tooltip = Some(tooltip.map_or_else(|| note.to_string(), |t| format!("{t}\n\n{note}")));
        }
        out.push(Hint { at, label, tooltip, param });
    }
    out.sort_by_key(|h| h.at);
    out
}

/// Whether collection definition `d` gets a hint: it is its binding's first definition, and its
/// statement does not write the shape.
fn collection_hinted(a: &Analysis, d: usize) -> bool {
    let o = &a.outline;
    let first = a.resolved.definitions(o, d).first() == Some(&d);
    let writes_shape = match o.defs[d].kind {
        DefKind::Let => bare_source(a, d),
        DefKind::Var | DefKind::Output => colon_after_name(a, d),
        DefKind::Set => false,
        DefKind::Type | DefKind::Scope | DefKind::Param => true,
    };
    first && !writes_shape
}

/// The collection-level tokens of definition `d`'s statement, comments left out.
fn top_tokens(a: &Analysis, d: usize) -> impl Iterator<Item = &Token> {
    let span = a.outline.stmt_of(d).map_or(Span::new(0, 0), |s| s.span);
    a.outline.tokens.iter().filter(move |t| t.lambda.is_none() && t.kind != Tok::Comment && span.start <= t.span.start && t.span.end <= span.end)
}

/// Whether `d`'s statement is only an `input` or `import`, with no operator after it.
fn bare_source(a: &Analysis, d: usize) -> bool {
    let sourced = a.outline.stmt_of(d).is_some_and(|s| s.source.is_some());
    sourced && !top_tokens(a, d).any(|t| matches!(t.kind, Tok::Punct(b'|' | b'+')))
}

/// Whether a `:` follows `d`'s name, as in `var x : shape` and `output "x" : shape`.
fn colon_after_name(a: &Analysis, d: usize) -> bool {
    let name_end = a.outline.defs[d].span.end;
    top_tokens(a, d).find(|t| t.span.start >= name_end).is_some_and(|t| t.kind == Tok::Punct(b':'))
}
