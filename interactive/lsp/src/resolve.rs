//! Which definition each written name refers to, by the visibility rules in the header of ddir's
//! `parse/pipe.rs`.
//!
//! A bare name is a binding (`let`, `set` or `var`) of its scope or an enclosing one. A path's
//! first component is a visible scope: the current scope, an ancestor, or a child of one of these;
//! a leading `::` starts at the root instead. Each later component but the last is a child scope,
//! and the last is a binding of the scope reached. A name in a lambda body is a parameter of that
//! lambda; corgi bodies are closed, so enclosing lambdas are not searched.

use std::collections::HashMap;

use crate::syntax::{DefKind, Outline, Span};

/// The namespace a definition lives in, and where. Definitions with one key are one binding:
/// a `var` and the `set` that binds it, or a name a pattern repeats.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Binding(usize, String),
    Scope(usize),
    Output(String),
    Type(String),
    Param(usize, String),
}

#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub span: Span,
    /// The first definition of the binding the name refers to.
    pub def: usize,
}

#[derive(Debug, Default)]
pub struct Resolved {
    pub links: Vec<Link>,
    /// The definitions of each binding, in source order.
    bindings: HashMap<Key, Vec<usize>>,
}

pub fn key(o: &Outline, d: usize) -> Key {
    let def = &o.defs[d];
    match def.kind {
        DefKind::Let | DefKind::Set | DefKind::Var => Key::Binding(def.scope, def.name.clone()),
        DefKind::Scope => Key::Scope(def.child.unwrap_or(usize::MAX)),
        DefKind::Output => Key::Output(def.name.clone()),
        DefKind::Type => Key::Type(def.name.clone()),
        DefKind::Param => Key::Param(def.lambda.unwrap_or(usize::MAX), def.name.clone()),
    }
}

pub fn resolve(o: &Outline) -> Resolved {
    let mut bindings: HashMap<Key, Vec<usize>> = HashMap::new();
    for d in 0..o.defs.len() {
        bindings.entry(key(o, d)).or_default().push(d);
    }
    let first = |k: &Key| bindings.get(k).map(|ds| ds[0]);
    let mut links = Vec::new();

    for p in &o.paths {
        let (last, prefix) = p.segments.split_last().expect("a path has a segment");
        let mut cur = Some(if p.rooted { 0 } else { p.scope });
        if !prefix.is_empty() {
            let mut rest = prefix;
            if !p.rooted {
                let (name, span) = &prefix[0];
                cur = visible_scope(o, p.scope, name);
                if let Some(s) = cur.and_then(|s| first(&Key::Scope(s))) {
                    links.push(Link { span: *span, def: s });
                }
                rest = &prefix[1..];
            }
            for (name, span) in rest {
                cur = cur.and_then(|c| o.child_scope(c, name));
                if let Some(s) = cur.and_then(|s| first(&Key::Scope(s))) {
                    links.push(Link { span: *span, def: s });
                }
            }
            if let Some(d) = cur.and_then(|c| first(&Key::Binding(c, last.0.clone()))) {
                links.push(Link { span: last.1, def: d });
            }
        } else {
            let mut scope = cur;
            while let Some(s) = scope {
                if let Some(d) = first(&Key::Binding(s, last.0.clone())) {
                    links.push(Link { span: last.1, def: d });
                    break;
                }
                scope = o.scopes[s].parent;
            }
        }
    }

    for u in &o.params {
        if let Some(d) = first(&Key::Param(u.lambda, u.name.clone())) {
            links.push(Link { span: u.span, def: d });
        }
    }

    links.sort_by_key(|l| l.span);
    Resolved { links, bindings }
}

/// The scope named `name` visible from `from`: `from` or an ancestor, or a child of one of these.
pub(crate) fn visible_scope(o: &Outline, from: usize, name: &str) -> Option<usize> {
    let mut scope = Some(from);
    while let Some(s) = scope {
        if s != 0 && o.scopes[s].name == name {
            return Some(s);
        }
        if let Some(c) = o.child_scope(s, name) {
            return Some(c);
        }
        scope = o.scopes[s].parent;
    }
    None
}

impl Resolved {
    /// The name at `offset` and the binding it names, as its first definition: a name that refers
    /// to a binding, or a definition itself.
    pub fn at(&self, o: &Outline, offset: usize) -> Option<(Span, usize)> {
        if let Some(l) = self.links.iter().find(|l| l.span.touches(offset)) {
            return Some((l.span, l.def));
        }
        let d = o.defs.iter().position(|d| d.span.touches(offset))?;
        Some((o.defs[d].span, self.bindings.get(&key(o, d))?[0]))
    }

    /// Every definition of the binding whose first definition is `def`.
    pub fn definitions(&self, o: &Outline, def: usize) -> &[usize] {
        self.bindings.get(&key(o, def)).map_or(&[], Vec::as_slice)
    }

    /// Every span naming the binding whose first definition is `def`: its definitions and uses,
    /// in source order.
    pub fn references(&self, o: &Outline, def: usize) -> Vec<Span> {
        let mut spans: Vec<Span> = self.definitions(o, def).iter().map(|&d| o.defs[d].span).collect();
        spans.extend(self.links.iter().filter(|l| l.def == def).map(|l| l.span));
        spans.sort();
        spans.dedup();
        spans
    }
}
