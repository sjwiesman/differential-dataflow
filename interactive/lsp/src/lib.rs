//! A language server for differential dataflow ddir programs (`.ddp`).
//!
//! [`Analysis`] is everything the server knows about one version of a document: the scan
//! ([`syntax`]), name resolution ([`resolve`]), ddir's own diagnostics and shapes ([`check`]),
//! and the shapes of lambda variables ([`params`]). The editor features read it by byte offset;
//! [`server`] converts to LSP positions.

pub mod check;
pub mod complete;
pub mod hover;
pub mod inlay;
pub mod lines;
pub mod params;
pub mod resolve;
pub mod server;
pub mod symbols;
pub mod syntax;
pub mod words;

use std::collections::HashMap;

use check::{Diag, ShapeTable};
use resolve::Resolved;
use syntax::Outline;

pub struct Analysis {
    pub text: String,
    pub outline: Outline,
    pub resolved: Resolved,
    pub diags: Vec<Diag>,
    pub shapes: ShapeTable,
    /// Whether `shapes` come from an earlier version, because this one did not plan.
    pub stale: bool,
    /// The shape of each lambda variable that has one, by definition index. These are positions
    /// in this version's text, so they never carry over: a version that does not plan has none.
    pub param_shapes: HashMap<usize, String>,
}

impl Analysis {
    /// Analyze `text`. When it does not plan, shapes carry over from `previous`.
    pub fn new(text: String, previous: Option<&Analysis>) -> Self {
        let outline = syntax::scan(&text);
        let resolved = resolve::resolve(&outline);
        let checked = check::check(&text, &outline);
        let (shapes, stale) = match checked.shapes {
            Some(shapes) => (shapes, false),
            None => previous.map_or_else(|| (ShapeTable::new(), false), |p| (p.shapes.clone(), !p.shapes.is_empty())),
        };
        Analysis { text, outline, resolved, diags: checked.diags, shapes, stale, param_shapes: checked.param_shapes }
    }

    /// The inferred shape of definition `d`, when it names a collection.
    pub fn shape_of(&self, d: usize) -> Option<&str> {
        let def = &self.outline.defs[d];
        let path = self.outline.scope_path(def.scope);
        let name = match def.kind {
            k if k.is_binding() => def.name.clone(),
            syntax::DefKind::Output => format!("output {:?}", def.name),
            _ => return None,
        };
        self.shapes.get(&(path, name)).map(String::as_str)
    }

    /// The shape of the binding whose first definition is `first`, from the first of its
    /// definitions that has one.
    pub fn binding_shape(&self, first: usize) -> Option<&str> {
        self.resolved.definitions(&self.outline, first).iter().find_map(|&d| self.shape_of(d))
    }

    /// The comment above the binding whose first definition is `first`: above a scope's label, or
    /// above the first of its statements that has one.
    pub fn doc(&self, first: usize) -> Option<String> {
        let o = &self.outline;
        self.resolved.definitions(o, first).iter().find_map(|&d| {
            let start = match o.defs[d].kind {
                syntax::DefKind::Scope => o.defs[d].span.start,
                _ => o.stmt_of(d)?.span.start,
            };
            o.doc_above(&self.text, start)
        })
    }
}
