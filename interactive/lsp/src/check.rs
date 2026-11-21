//! Diagnostics and binding shapes from ddir's own planner.
//!
//! `interactive::plan::report_at` parses, lowers and infers shapes as install does, but its
//! messages carry no source positions. A parse or lowering failure is placed by planning growing
//! prefixes of the program until one fails, then narrowed to a name the message quotes. A shape
//! problem names an item path such as `root/n12`, which the lowered program's statement labels
//! turn into a statement name.

use std::cell::Cell;
use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use corgi::Shape;
use interactive::scope_ir::{Item, Scope};
use interactive::shapes::{ItemShapes, ScopeShapes};

use crate::syntax::{is_ident_char, DefKind, Outline, Span, Tok};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub span: Span,
    pub severity: Severity,
    pub message: String,
}

/// The inferred `(key, val)` shape of each named collection, in DDP shape syntax, by the names of
/// its enclosing scopes and its own name. Outputs are keyed `output "name"`.
pub type ShapeTable = HashMap<(Vec<String>, String), String>;

pub struct Checked {
    pub diags: Vec<Diag>,
    /// `None` when the program did not plan.
    pub shapes: Option<ShapeTable>,
    /// The shape of each lambda variable that has one, by definition index; empty when the
    /// program did not plan.
    pub param_shapes: HashMap<usize, String>,
}

pub fn check(src: &str, o: &Outline) -> Checked {
    let src = &placeholders_as_integers(src);
    let passes = interactive::passes::Config::parse("none").unwrap_or_default();
    // No other program is planned alongside this one, so no import has a provider.
    let source = |_: &str| None;
    let report = quietly(|| interactive::plan::report_at(src, &source, &passes, 0));
    let report = match report {
        Ok(report) => report,
        Err(message) => return Checked { diags: vec![locate_failure(src, o, &message)], shapes: None, param_shapes: HashMap::new() },
    };
    let Some(lowered) = report.stages.first() else {
        return Checked { diags: Vec::new(), shapes: None, param_shapes: HashMap::new() };
    };
    let mut shapes = ShapeTable::new();
    shape_table(&lowered.program.root, &lowered.shapes, &mut Vec::new(), &mut shapes);
    // The first stage is the program as lowered, before any pass rewrites a lambda.
    let slots = interactive::shapes::written_slots(&lowered.program, &lowered.shapes);
    let param_shapes = crate::params::param_shapes(src, o, &slots);

    let mut diags = Vec::new();
    for problem in &lowered.problems {
        diags.push(locate_problem(src, o, &lowered.program.root, problem));
    }
    for name in &report.unresolved {
        let span = o.stmts.iter().filter_map(|s| s.source.as_ref()).find(|s| s.import && s.name == *name).map(|s| s.span);
        diags.push(Diag {
            span: span.unwrap_or_else(|| first_line(src)),
            severity: Severity::Info,
            message: format!("no program publishes `{name}` here; its shape is the one declared"),
        });
    }
    Checked { diags, shapes: Some(shapes), param_shapes }
}

/// `src` with each `@NAME@` placeholder written as an integer padded with spaces to its length.
/// A host templating a program replaces these with integers before installing it, and only their
/// shape matters here; the padding keeps every byte offset where the outline has it.
fn placeholders_as_integers(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'@' {
            let name = b[i + 1..].iter().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || **c == b'_').count();
            if name > 0 && b.get(i + 1 + name) == Some(&b'@') {
                out.push('1');
                out.push_str(&" ".repeat(name + 1));
                i += name + 2;
                continue;
            }
        }
        let c = src[i..].chars().next().expect("i is on a char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Run `f` with panic messages suppressed on this thread. ddir reports errors by panicking and
/// catches them itself; without this, each would print to stderr.
pub fn quietly<T>(f: impl FnOnce() -> T) -> T {
    thread_local!(static QUIET: Cell<bool> = const { Cell::new(false) });
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !QUIET.with(Cell::get) {
                previous(info);
            }
        }));
    });
    let was = QUIET.with(|q| q.replace(true));
    let out = f();
    QUIET.with(|q| q.set(was));
    out
}

fn shape_table(scope: &Scope, shapes: &ScopeShapes, path: &mut Vec<String>, table: &mut ShapeTable) {
    for (name, r) in &scope.names {
        if let Some(c) = shapes.of(r) {
            table.insert((path.clone(), name.clone()), row(&c.key, &c.val));
        }
    }
    // A feedback variable, whether or not a `var` declared it, is read before its `set`.
    for (var, shape) in scope.vars.iter().zip(&shapes.vars) {
        if let Some(c) = shape {
            table.entry((path.clone(), var.name.clone())).or_insert_with(|| row(&c.key, &c.val));
        }
    }
    if path.is_empty() {
        for (export, shape) in scope.exports.iter().zip(&shapes.exports) {
            if let Some(c) = shape {
                table.insert((Vec::new(), format!("output {:?}", export.name)), row(&c.key, &c.val));
            }
        }
    }
    for (item, item_shapes) in scope.items.iter().zip(&shapes.items) {
        if let (Item::Sub(child), ItemShapes::Sub(child_shapes)) = (item, item_shapes) {
            path.push(child.name.clone());
            shape_table(child, child_shapes, path, table);
            path.pop();
        }
    }
}

/// A collection shape as DDP writes it: `(key, val)`.
fn row(key: &Shape, val: &Shape) -> String {
    format!("({}, {})", shape(key), shape(val))
}

pub fn shape(s: &Shape) -> String {
    match s {
        Shape::Int => "int".into(),
        Shape::Float => "float".into(),
        Shape::Unit => "()".into(),
        Shape::Prod(fields) if fields.len() == 1 => format!("({})", shape(&fields[0])),
        Shape::Prod(fields) => format!("({})", fields.iter().map(shape).collect::<Vec<_>>().join(", ")),
        Shape::Sum(lanes) => format!("{{{}}}", lanes.iter().map(shape).collect::<Vec<_>>().join(" | ")),
        Shape::List(inner) => format!("List({})", shape(inner)),
        Shape::Ref(inner) => format!("Ref({})", shape(inner)),
    }
}

fn first_line(src: &str) -> Span {
    Span::new(0, src.find('\n').unwrap_or(src.len()))
}

/// Whether ddir parses and lowers `src` without panicking.
fn plans(src: &str) -> bool {
    panic::catch_unwind(AssertUnwindSafe(|| {
        interactive::lower::lower_tree(interactive::parse::pipe::parse(src));
    }))
    .is_ok()
}

/// Place a message from a program that failed to parse or lower. Planning fails for every prefix
/// that includes the faulty statement, so the first failing prefix is found by bisection.
fn locate_failure(src: &str, o: &Outline, message: &str) -> Diag {
    let prefix = |k: usize| {
        let (end, open) = o.ends[k];
        let mut text = src[..end].to_string();
        text.push_str(&"}".repeat(open));
        text
    };
    let (mut lo, mut hi) = (0, o.ends.len());
    quietly(|| {
        while lo < hi {
            let mid = (lo + hi) / 2;
            if plans(&prefix(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    });
    let from = if lo == 0 { 0 } else { o.ends[lo - 1].0 };
    let to = o.ends.get(lo).map_or(src.len(), |e| e.0);
    let range = trim(o, Span::new(from, to)).unwrap_or_else(|| first_line(src));
    Diag { span: narrow(src, o, range, message), severity: Severity::Error, message: plain(message) }
}

/// A panic message without Rust's `assert_eq!` wrapping: `Expected Eq, got RParen`, not
/// ``assertion `left == right` failed: Expected Eq, got RParen`` and its `left:`/`right:` lines.
fn plain(message: &str) -> String {
    match message.strip_prefix("assertion `left == right` failed: ") {
        Some(rest) => rest.lines().next().unwrap_or(rest).to_string(),
        None => message.to_string(),
    }
}

/// `range` from its first token that is not a comment, or `None` when it has none.
fn trim(o: &Outline, range: Span) -> Option<Span> {
    let first = o.tokens.iter().find(|t| t.kind != Tok::Comment && t.span.start >= range.start && t.span.start < range.end)?;
    let last = o.tokens.iter().rev().find(|t| t.kind != Tok::Comment && t.span.end <= range.end && t.span.start >= range.start)?;
    Some(Span::new(first.span.start, last.span.end.max(first.span.end)))
}

/// The first name `message` quotes (in backticks, or as `Ident("x")`) that occurs in `range`
/// outside a comment, or `range` itself.
fn narrow(src: &str, o: &Outline, range: Span, message: &str) -> Span {
    for name in quoted(message) {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b':') {
            continue;
        }
        let text = &src[range.start..range.end];
        let mut from = 0;
        while let Some(i) = text[from..].find(&name) {
            let start = range.start + from + i;
            let end = start + name.len();
            let b = src.as_bytes();
            let bounded = (start == 0 || !is_ident_char(b[start - 1])) && (end >= b.len() || !is_ident_char(b[end]));
            let commented = o.tokens.iter().any(|t| t.kind == Tok::Comment && t.span.start <= start && end <= t.span.end);
            if bounded && !commented {
                return Span::new(start, end);
            }
            from += i + name.len();
        }
    }
    range
}

fn quoted(message: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut parts = message.split('`');
    parts.next();
    while let Some(inside) = parts.next() {
        names.push(inside.to_string());
        parts.next();
    }
    for marker in ["Ident(\"", "Str(\""] {
        let mut rest = message;
        while let Some(i) = rest.find(marker) {
            rest = &rest[i + marker.len()..];
            if let Some(j) = rest.find('"') {
                names.push(rest[..j].to_string());
            }
        }
    }
    names
}

/// Place a shape problem. Its message starts with the item path it is about, such as
/// `root/n3/n7: ...`: a child scope by index, then an item whose statement label names it.
fn locate_problem(src: &str, o: &Outline, root: &Scope, problem: &str) -> Diag {
    let severity = if problem.contains("has no shape") { Severity::Warning } else { Severity::Error };
    let Some((at, rest)) = problem.split_once(": ").filter(|(at, _)| at.starts_with("root")) else {
        return Diag { span: first_line(src), severity, message: problem.to_string() };
    };
    let mut scope = root;
    let mut names = Vec::new();
    let mut label = None;
    for segment in at.split('/').skip(1) {
        let Some(i) = segment.strip_prefix('n').and_then(|n| n.parse::<usize>().ok()) else { break };
        match scope.items.get(i) {
            Some(Item::Sub(child)) => {
                names.push(child.name.clone());
                scope = child;
            }
            Some(Item::Op(_)) => {
                if scope.labels.len() == scope.items.len() {
                    label = Some(scope.labels[i].clone());
                }
                break;
            }
            None => break,
        }
    }
    let ours = o.scope_by_path(&names);
    let in_scope = |name: &str| {
        let s = ours?;
        o.defs.iter().find(|d| d.scope == s && d.name == name && (d.kind.is_binding() || d.kind == DefKind::Output)).map(|d| d.span)
    };
    let named = quoted(rest).into_iter().find_map(|n| in_scope(&n));
    let labelled = label.as_deref().and_then(in_scope);
    let scope_label = ours.and_then(|s| o.defs.iter().find(|d| d.child == Some(s)).map(|d| d.span));
    let span = named.or(labelled).or(scope_label).unwrap_or_else(|| first_line(src));
    Diag { span, severity, message: rest.to_string() }
}
