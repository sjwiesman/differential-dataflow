//! Completion: what can be written at the cursor.
//!
//! The context comes from the text before the cursor, which is usually mid-edit. A lambda being
//! written has no closing `)` yet, so it is found by walking the open brackets before the cursor:
//! the innermost `(` holding a `->` at its own depth is the lambda, and its pattern is the text
//! between its last comma before the arrow and the arrow, as ddir's `lambda_in` reads it.

use std::collections::HashSet;

use crate::resolve::visible_scope;
use crate::syntax::{self, Def, DefKind, Tok};
use crate::words;
use crate::Analysis;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Context {
    /// Where a statement starts.
    Statement,
    /// After `|`.
    PipeOps,
    /// Where a collection is expected: after `=`, `(`, `,`, `+`, `-` or `*`.
    Collections,
    /// After `a::b::`, or `::` when rooted.
    Path { segments: Vec<String>, rooted: bool },
    /// In a shape: after `input "x" :`, or in a `var`, `type` or `enum` statement.
    Shapes,
    /// In a lambda body, with the lambda's parameters.
    LambdaValues { params: Vec<String> },
    /// After `call` in a lambda body.
    Functions,
    /// Where nothing is offered, such as a new name after `let`.
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Binding,
    Scope,
    Param,
    Operator,
    Word,
    Function,
    Keyword,
    Shape,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub kind: ItemKind,
    pub detail: Option<String>,
    pub doc: Option<String>,
    /// Orders items: parameters and the nearest scope's bindings first.
    pub sort: String,
}

/// The start of the identifier being typed at `offset`.
fn prefix_start(text: &str, offset: usize) -> usize {
    let b = text.as_bytes();
    let mut i = offset.min(text.len());
    while i > 0 && syntax::is_ident_char(b[i - 1]) {
        i -= 1;
    }
    i
}

struct Frame {
    /// The opening byte: `(`, `[` or `{`.
    open: u8,
    /// Where the lambda starts: just after the opening bracket or the last comma before the arrow.
    start: usize,
    arrow: Option<usize>,
}

fn context(text: &str, offset: usize) -> Context {
    let before = &text[..prefix_start(text, offset)];
    let o = syntax::scan(before);
    let toks: Vec<&syntax::Token> = o.tokens.iter().filter(|t| t.kind != Tok::Comment).collect();
    let word = |t: &syntax::Token| &before[t.span.start..t.span.end];

    let mut stack: Vec<Frame> = Vec::new();
    for t in &toks {
        match t.kind {
            Tok::Punct(c @ (b'(' | b'[' | b'{')) => stack.push(Frame { open: c, start: t.span.end, arrow: None }),
            Tok::Punct(b')' | b']' | b'}') => {
                stack.pop();
            }
            Tok::Arrow => {
                if let Some(f) = stack.last_mut().filter(|f| f.arrow.is_none()) {
                    f.arrow = Some(t.span.start);
                }
            }
            Tok::Punct(b',') => {
                if let Some(f) = stack.last_mut().filter(|f| f.arrow.is_none()) {
                    f.start = t.span.end;
                }
            }
            _ => {}
        }
    }
    let prev = toks.last().copied();

    if let Some(f) = stack.iter().rev().find(|f| f.open == b'(' && f.arrow.is_some()) {
        let arrow = f.arrow.unwrap();
        return match prev.map(|t| (t.kind, word(t))) {
            Some((Tok::Ident, "call")) => Context::Functions,
            Some((Tok::Ident, "inject" | "branch" | "map_variant")) | Some((Tok::Punct(b'.'), _)) => Context::Nothing,
            _ => Context::LambdaValues { params: lambda_params(before, f.start, arrow, &toks) },
        };
    }

    let Some(prev) = prev else { return Context::Statement };
    // The tokens of the statement the cursor is in.
    let stmt_from = toks.iter().rposition(|t| matches!(t.kind, Tok::Punct(b';' | b'}')) || (t.kind == Tok::Punct(b'{'))).map_or(0, |i| i + 1);
    let stmt = &toks[stmt_from..];
    if in_shape(before, stmt) {
        return Context::Shapes;
    }
    match prev.kind {
        Tok::Punct(b';' | b'{' | b'}') => Context::Statement,
        Tok::Punct(b'|') => Context::PipeOps,
        Tok::Path => {
            // Walk back over `a::b::` from its last `::`. A `::` with no name before it is a root.
            let mut segments = Vec::new();
            let mut j = toks.len() - 1;
            let rooted = loop {
                if j == 0 || toks[j - 1].kind != Tok::Ident {
                    break true;
                }
                segments.push(word(toks[j - 1]).to_string());
                if j >= 2 && toks[j - 2].kind == Tok::Path {
                    j -= 2;
                } else {
                    break false;
                }
            };
            segments.reverse();
            Context::Path { segments, rooted }
        }
        Tok::Punct(b'=' | b'(' | b',' | b'+' | b'-' | b'*') => Context::Collections,
        _ => Context::Nothing,
    }
}

/// Whether the cursor is in a shape: a `var`, `type` or `enum` statement, or after the `:` that
/// follows `input "x"`, `import "x"` or `output "x"`, before any `=` or `|`.
fn in_shape(before: &str, stmt: &[&syntax::Token]) -> bool {
    let Some(first) = stmt.first() else { return false };
    if first.kind == Tok::Ident && matches!(&before[first.span.start..first.span.end], "var" | "type" | "enum") {
        return true;
    }
    let colon = stmt.windows(2).position(|w| w[0].kind == Tok::Str && w[1].kind == Tok::Punct(b':'));
    match colon {
        Some(i) => !stmt[i + 2..].iter().any(|t| matches!(t.kind, Tok::Punct(b'=' | b'|'))),
        None => false,
    }
}

/// The names a lambda binds: its pattern's, and those of corgi `let ... =` in its body so far.
fn lambda_params(before: &str, start: usize, arrow: usize, toks: &[&syntax::Token]) -> Vec<String> {
    let mut names = Vec::new();
    let mut add = |name: &str| {
        let nameable = !name.as_bytes()[0].is_ascii_uppercase() && !syntax::NON_PARAMS.contains(&name);
        if nameable && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    };
    for t in toks.iter().filter(|t| t.kind == Tok::Ident && t.span.start >= start && t.span.end <= arrow) {
        add(&before[t.span.start..t.span.end]);
    }
    let mut in_let = false;
    for t in toks.iter().filter(|t| t.span.start > arrow) {
        match t.kind {
            Tok::Ident if &before[t.span.start..t.span.end] == "let" => in_let = true,
            Tok::Ident if in_let => add(&before[t.span.start..t.span.end]),
            Tok::Punct(b'=') => in_let = false,
            _ => {}
        }
    }
    names
}

pub fn complete(a: &Analysis, offset: usize) -> Vec<Item> {
    let offset = offset.min(a.text.len());
    let word_items = |list: &[(&str, &str)], kind: ItemKind, sort: &str| -> Vec<Item> {
        list.iter()
            .map(|(name, doc)| Item { label: name.to_string(), kind, detail: Some(doc.to_string()), doc: None, sort: format!("{sort}{name}") })
            .collect()
    };
    match context(&a.text, offset) {
        Context::Statement => word_items(words::STATEMENTS, ItemKind::Keyword, "5"),
        Context::PipeOps => words::PIPE_OPS
            .iter()
            .map(|(name, form, doc)| Item {
                label: name.to_string(),
                kind: ItemKind::Operator,
                detail: Some(form.to_string()),
                doc: Some(doc.to_string()),
                sort: format!("5{name}"),
            })
            .collect(),
        Context::Functions => word_items(words::FUNCTIONS, ItemKind::Function, "5"),
        Context::Shapes => {
            let mut items = word_items(words::SHAPES, ItemKind::Shape, "5");
            let mut seen = HashSet::new();
            for d in a.outline.defs.iter().filter(|d| d.kind == DefKind::Type) {
                if seen.insert(d.name.clone()) {
                    items.push(Item { label: d.name.clone(), kind: ItemKind::Shape, detail: Some("declared type".into()), doc: None, sort: format!("0{}", d.name) });
                }
            }
            items
        }
        Context::LambdaValues { params } => {
            let mut items: Vec<Item> = params
                .into_iter()
                .map(|p| Item { label: p.clone(), kind: ItemKind::Param, detail: Some("lambda parameter".into()), doc: None, sort: format!("0{p}") })
                .collect();
            items.extend(word_items(words::LAMBDA_WORDS, ItemKind::Word, "5"));
            items
        }
        Context::Collections => {
            let scope = a.outline.scope_at(offset, a.text.len());
            let mut items = Vec::new();
            let mut seen = HashSet::new();
            // The statement the cursor is in: the last one starting before it, unless a `;` ended it.
            let stmt_start = a
                .outline
                .stmts
                .iter()
                .rfind(|s| s.span.start <= offset)
                .filter(|s| offset <= s.span.end || !a.text[..s.span.end].ends_with(';'))
                .map(|s| s.span.start);
            // The name the current statement is defining is not yet a collection to read.
            let own = |def: &Def| stmt_start.is_some_and(|st| def.span.start >= st && def.span.start <= offset);
            let mut depth = 0;
            let mut cur = Some(scope);
            while let Some(s) = cur {
                items.extend(scope_items(a, s, depth, &mut seen, own));
                depth += 1;
                cur = a.outline.scopes[s].parent;
            }
            items.extend(word_items(words::SOURCES, ItemKind::Keyword, "9"));
            items
        }
        Context::Path { segments, rooted } => {
            let o = &a.outline;
            let from = o.scope_at(offset, a.text.len());
            let mut cur = if rooted { Some(0) } else { segments.first().and_then(|first| visible_scope(o, from, first)) };
            let rest = if rooted { &segments[..] } else { segments.get(1..).unwrap_or(&[]) };
            for name in rest {
                cur = cur.and_then(|c| o.child_scope(c, name));
            }
            let Some(target) = cur else { return Vec::new() };
            scope_items(a, target, 0, &mut HashSet::new(), |_| false)
        }
        Context::Nothing => Vec::new(),
    }
}

/// The bindings and child scopes of `scope`, as items at `depth`, leaving out the definitions
/// `skip` names and any name already in `seen`.
fn scope_items(a: &Analysis, scope: usize, depth: usize, seen: &mut HashSet<String>, skip: impl Fn(&Def) -> bool) -> Vec<Item> {
    let o = &a.outline;
    let sort = |name: &str| format!("{}{name}", depth.min(9));
    let mut items = Vec::new();
    for (d, def) in o.defs.iter().enumerate() {
        if def.scope == scope && def.kind.is_binding() && !skip(def) && seen.insert(def.name.clone()) {
            let detail = a.binding_shape(d).map(str::to_string);
            items.push(Item { label: def.name.clone(), kind: ItemKind::Binding, detail, doc: a.doc(d), sort: sort(&def.name) });
        }
    }
    for &c in &o.scopes[scope].children {
        let name = &o.scopes[c].name;
        if seen.insert(name.clone()) {
            items.push(Item { label: name.clone(), kind: ItemKind::Scope, detail: Some("scope".into()), doc: None, sort: sort(name) });
        }
    }
    items
}
