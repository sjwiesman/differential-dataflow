//! Hover text: a binding's inferred `(key, val)` shape and the comment above its statement.

use crate::syntax::{DefKind, Span};
use crate::Analysis;

/// The markdown to show for the name at `offset`, and the span it covers.
pub fn hover(a: &Analysis, offset: usize) -> Option<(Span, String)> {
    let o = &a.outline;
    let (span, first) = a.resolved.at(o, offset)?;
    let def = &o.defs[first];

    let keyword = match def.kind {
        DefKind::Let => "let",
        DefKind::Set => "set",
        DefKind::Var => "var",
        DefKind::Output => "output",
        DefKind::Type => "type",
        DefKind::Scope => "scope",
        DefKind::Param => "parameter",
    };
    let name = if def.kind == DefKind::Output { format!("{:?}", def.name) } else { def.name.clone() };
    let mut head = format!("{keyword} {name}");
    let shape = a.binding_shape(first);
    if let Some(shape) = shape {
        head.push_str(&format!(" : {shape}"));
    }
    if let Some(source) = a.resolved.definitions(o, first).iter().find_map(|&d| o.stmt_of(d)?.source.as_ref()) {
        head.push_str(&format!("\n-- from {}", source.written()));
    }
    let mut text = format!("```ddp\n{head}\n```");
    if shape.is_some() && a.stale {
        text.push_str("\n\n_Shape from the last version that planned._");
    }
    if let Some(doc) = a.doc(first) {
        text.push_str("\n\n");
        text.push_str(&doc);
    }
    Some((span, text))
}
