//! The document outline: each scope's definitions, with child scopes nested inside their parent.

use crate::syntax::{DefKind, Span};
use crate::Analysis;

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: DefKind,
    /// Whether a `let` binds an `input` or `import`.
    pub source: bool,
    /// The whole statement or scope block.
    pub span: Span,
    /// The name.
    pub selection: Span,
    pub detail: Option<String>,
    pub children: Vec<Symbol>,
}

pub fn symbols(a: &Analysis) -> Vec<Symbol> {
    scope_symbols(a, 0)
}

fn scope_symbols(a: &Analysis, scope: usize) -> Vec<Symbol> {
    let o = &a.outline;
    let mut out = Vec::new();
    for (d, def) in o.defs.iter().enumerate() {
        if def.scope != scope || def.kind == DefKind::Param {
            continue;
        }
        // A `var` and its `set` are one entry, at the `set`.
        if def.kind == DefKind::Var && a.resolved.definitions(o, d).iter().any(|&e| o.defs[e].kind == DefKind::Set) {
            continue;
        }
        let stmt = o.stmt_of(d);
        let source = stmt.and_then(|s| s.source.as_ref());
        let (span, children) = match def.child {
            Some(child) => (o.scopes[child].span, scope_symbols(a, child)),
            None => (stmt.map_or(def.span, |s| s.span), Vec::new()),
        };
        let detail = match (source, a.shape_of(d)) {
            (Some(s), Some(shape)) => Some(format!("{} {shape}", s.written())),
            (Some(s), None) => Some(s.written()),
            (None, shape) => shape.map(str::to_string),
        };
        out.push(Symbol { name: def.name.clone(), kind: def.kind, source: source.is_some(), span, selection: def.span, detail, children });
    }
    out
}
