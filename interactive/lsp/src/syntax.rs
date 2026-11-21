//! A tolerant scan of a `.ddp` program into tokens, scopes, statements, definitions and lambdas,
//! each with byte spans.
//!
//! The scan follows the lexing rules of ddir's `parse/pipe.rs`, including how it finds a lambda:
//! a paren group holding a `->` outside any nested bracket, starting after the last comma before
//! the arrow. Unlike ddir it never fails, so it has an answer for text that does not parse.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    /// Whether a cursor at `offset` touches this span, counting the position just past its end.
    pub fn touches(&self, offset: usize) -> bool {
        self.start <= offset && offset <= self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Ident,
    Number,
    Str,
    Comment,
    Arrow,
    /// `::`
    Path,
    Punct(u8),
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Tok,
    pub span: Span,
    /// The innermost lambda the token is in, if any.
    pub lambda: Option<usize>,
    /// Whether the token is in that lambda's pattern.
    pub pattern: bool,
}

#[derive(Clone, Debug)]
pub struct Lambda {
    pub parent: Option<usize>,
    pub pattern: Span,
    pub body: Span,
}

/// The root (index 0) or a named `name: { ... }` block.
#[derive(Clone, Debug)]
pub struct Scope {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// From the label to the closing brace; the whole text for the root.
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefKind {
    Let,
    Set,
    Var,
    Output,
    Type,
    Scope,
    Param,
}

impl DefKind {
    /// Whether the definition names a collection that `name` and paths can refer to.
    pub fn is_binding(self) -> bool {
        matches!(self, DefKind::Let | DefKind::Set | DefKind::Var)
    }
}

#[derive(Clone, Debug)]
pub struct Def {
    pub name: String,
    pub span: Span,
    pub kind: DefKind,
    /// The scope the name is defined in. A scope label belongs to its parent scope.
    pub scope: usize,
    /// For a lambda parameter, its lambda.
    pub lambda: Option<usize>,
    /// The statement that defines it.
    pub stmt: Option<usize>,
    /// For a scope label, the scope it opens.
    pub child: Option<usize>,
}

/// A name written where a collection is expected: one name, or a path `a::b::x`.
#[derive(Clone, Debug)]
pub struct PathUse {
    pub segments: Vec<(String, Span)>,
    /// Written with a leading `::`.
    pub rooted: bool,
    pub scope: usize,
}

/// A name used in a lambda body.
#[derive(Clone, Debug)]
pub struct ParamUse {
    pub name: String,
    pub span: Span,
    pub lambda: usize,
}

/// Where a statement's collection comes from, when it is `input "name"` or `import "name"`.
#[derive(Clone, Debug)]
pub struct Source {
    pub import: bool,
    /// The name without its quotes, or the number of a numbered input (`input 0`).
    pub name: String,
    pub numbered: bool,
    pub span: Span,
}

impl Source {
    /// The source as the program writes it: `input "edges"`, `import "graph::person"`, `input 0`.
    pub fn written(&self) -> String {
        let word = if self.import { "import" } else { "input" };
        if self.numbered { format!("{word} {}", self.name) } else { format!("{word} {:?}", self.name) }
    }
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub span: Span,
    pub scope: usize,
    pub source: Option<Source>,
}

#[derive(Clone, Debug, Default)]
pub struct Outline {
    pub tokens: Vec<Token>,
    pub lambdas: Vec<Lambda>,
    pub scopes: Vec<Scope>,
    pub defs: Vec<Def>,
    pub paths: Vec<PathUse>,
    pub params: Vec<ParamUse>,
    pub stmts: Vec<Stmt>,
    /// Every place a prefix of the program can end: the byte just past each statement's `;` and
    /// each scope's `}`, with the number of scopes still open there.
    pub ends: Vec<(usize, usize)>,
}

/// Words the collection language reserves or uses as operator names, and the words of shapes.
const COLLECTION_WORDS: &[&str] = &[
    "let", "var", "set", "output", "type", "enum", "input", "import", "map", "join", "min", "distinct",
    "count", "collect", "arrange", "negate", "filter", "inspect", "lift_iter", "flatmap", "value",
    "reduce", "half_join", "delay", "lift", "join_function", "limit", "int", "float",
];

/// Words in a lambda that are never a parameter: corgi's keywords and the shapes.
pub(crate) const NON_PARAMS: &[&str] = &["let", "in", "input", "enum", "int", "float", "_"];

/// Corgi stages whose next identifier names a function, variant or enum, not a value.
const NAMING_STAGES: &[&str] = &["call", "inject", "branch", "map_variant", "match"];

pub fn scan(src: &str) -> Outline {
    let mut scanner = Scanner { src, out: Outline::default() };
    scanner.lex(0, src.len(), None, false);
    scanner.structure();
    scanner.lambda_names();
    scanner.out
}

struct Scanner<'a> {
    src: &'a str,
    out: Outline,
}

/// The lambda that ends the paren group starting at byte `from` (just after its `(`), as ddir's
/// `lambda_in` finds it, without reading past `to`: its start, its arrow, and the group's `)`.
fn lambda_in(b: &[u8], from: usize, to: usize) -> Option<(usize, usize, usize)> {
    let (mut depth, mut start, mut arrow) = (0usize, from, None);
    let mut i = from;
    while i < to {
        match b[i] {
            b'"' => {
                i = string_end(b, i, to);
                continue;
            }
            c if starts_comment(b, i, c) => {
                i = line_end(b, i, to);
                continue;
            }
            b'-' if b.get(i + 1) == Some(&b'>') && depth == 0 && arrow.is_none() => {
                arrow = Some(i);
                i += 1;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => return arrow.map(|a| (start, a, i)),
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 && arrow.is_none() => start = i + 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether a comment, `--` or `#`, starts at `i`, where the byte is `c`.
fn starts_comment(b: &[u8], i: usize, c: u8) -> bool {
    c == b'#' || (c == b'-' && b.get(i + 1) == Some(&b'-'))
}

/// The end of the string literal whose opening quote is at `i`: just past its closing quote, or
/// `to` when it is not closed.
fn string_end(b: &[u8], i: usize, to: usize) -> usize {
    let mut i = i + 1;
    while i < to && b[i] != b'"' {
        if b[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    (i + 1).min(to)
}

/// The end of the line containing `i`: the offset of its `\n`, or `to`.
fn line_end(b: &[u8], i: usize, to: usize) -> usize {
    b[i..to].iter().position(|&c| c == b'\n').map_or(to, |n| i + n)
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

pub(crate) fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The statement being read: where it starts, the definitions it makes, and its source.
#[derive(Default)]
struct Open {
    start: Option<usize>,
    defs: Vec<usize>,
    source: Option<Source>,
}

impl Scanner<'_> {
    fn push(&mut self, kind: Tok, start: usize, end: usize, lambda: Option<usize>, pattern: bool) {
        self.out.tokens.push(Token { kind, span: Span::new(start, end), lambda, pattern });
    }

    /// Tokenize `from..to`, in `lambda` (and its pattern when `pattern`). Tokens are pushed in
    /// source order: a lambda's pattern, its arrow, then its body.
    fn lex(&mut self, from: usize, to: usize, lambda: Option<usize>, pattern: bool) {
        let b = self.src.as_bytes();
        let mut i = from;
        while i < to {
            let c = b[i];
            match c {
                b' ' | b'\t' | b'\n' | b'\r' => i += 1,
                c if starts_comment(b, i, c) => {
                    let end = line_end(b, i, to);
                    self.push(Tok::Comment, i, end, lambda, pattern);
                    i = end;
                }
                b'-' if b.get(i + 1) == Some(&b'>') => {
                    self.push(Tok::Arrow, i, i + 2, lambda, pattern);
                    i += 2;
                }
                b'"' => {
                    let end = string_end(b, i, to);
                    self.push(Tok::Str, i, end, lambda, pattern);
                    i = end;
                }
                b':' if b.get(i + 1) == Some(&b':') => {
                    self.push(Tok::Path, i, i + 2, lambda, pattern);
                    i += 2;
                }
                b'(' => {
                    self.push(Tok::Punct(b'('), i, i + 1, lambda, pattern);
                    i += 1;
                    if pattern {
                        continue;
                    }
                    if let Some((start, arrow, close)) = lambda_in(b, i, to) {
                        self.lex(i, start, lambda, false);
                        let id = self.out.lambdas.len();
                        self.out.lambdas.push(Lambda {
                            parent: lambda,
                            pattern: Span::new(start, arrow),
                            body: Span::new(arrow + 2, close),
                        });
                        self.lex(start, arrow, Some(id), true);
                        self.push(Tok::Arrow, arrow, arrow + 2, Some(id), false);
                        self.lex(arrow + 2, close, Some(id), false);
                        self.push(Tok::Punct(b')'), close, close + 1, lambda, pattern);
                        i = close + 1;
                    }
                }
                c if c.is_ascii_digit() => {
                    let s = i;
                    while i < to && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    if lambda.is_some() && i + 1 < to && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                        i += 1;
                        while i < to && b[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    self.push(Tok::Number, s, i, lambda, pattern);
                }
                c if is_ident_start(c) => {
                    let s = i;
                    while i < to && is_ident_char(b[i]) {
                        i += 1;
                    }
                    self.push(Tok::Ident, s, i, lambda, pattern);
                }
                c if c.is_ascii() => {
                    self.push(Tok::Punct(c), i, i + 1, lambda, pattern);
                    i += 1;
                }
                _ => {
                    // Not ASCII: skip the whole character.
                    i += self.src[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
        }
    }

    /// Read the collection-level tokens: scopes, statements, definitions and paths.
    fn structure(&mut self) {
        let src = self.src;
        let text = move |span: Span| &src[span.start..span.end];
        self.out.scopes.push(Scope { name: String::new(), parent: None, children: Vec::new(), span: Span::new(0, src.len()) });
        let top: Vec<Token> = self.out.tokens.iter().copied().filter(|t| t.lambda.is_none() && t.kind != Tok::Comment).collect();
        let kind = |j: usize| top.get(j).map(|t| t.kind);
        let (mut cur, mut depth) = (0usize, 0usize);
        let mut open = Open::default();
        let mut last_end = 0usize;
        let mut j = 0;
        while j < top.len() {
            let t = top[j];
            let word = text(t.span);
            if t.kind == Tok::Punct(b'}') {
                self.finish(&mut open, last_end, cur);
                if let Some(p) = self.out.scopes[cur].parent {
                    self.out.scopes[cur].span.end = t.span.end;
                    cur = p;
                    depth -= 1;
                }
                self.out.ends.push((t.span.end, depth));
                last_end = t.span.end;
                j += 1;
                continue;
            }
            open.start.get_or_insert(t.span.start);
            last_end = t.span.end;
            match t.kind {
                Tok::Punct(b';') => {
                    self.finish(&mut open, last_end, cur);
                    self.out.ends.push((t.span.end, depth));
                }
                Tok::Ident => {
                    let next = top.get(j + 1).copied();
                    let def_kind = match word {
                        "let" => Some(DefKind::Let),
                        "set" => Some(DefKind::Set),
                        "var" => Some(DefKind::Var),
                        "type" | "enum" => Some(DefKind::Type),
                        _ => None,
                    };
                    if let (Some(k), Some(n)) = (def_kind, next.filter(|n| n.kind == Tok::Ident)) {
                        open.defs.push(self.def(text(n.span).to_string(), n.span, k, cur));
                        last_end = n.span.end;
                        j += 2;
                        continue;
                    }
                    if let Some(n) = next.filter(|n| n.kind == Tok::Str && matches!(word, "output" | "input" | "import")) {
                        let inner = Span::new(n.span.start + 1, (n.span.end - 1).max(n.span.start + 1));
                        let name = text(inner).to_string();
                        if word == "output" {
                            open.defs.push(self.def(name, inner, DefKind::Output, cur));
                        } else {
                            open.source = Some(Source { import: word == "import", name, numbered: false, span: inner });
                        }
                        last_end = n.span.end;
                        j += 2;
                        continue;
                    }
                    if let Some(n) = next.filter(|n| n.kind == Tok::Number && word == "input") {
                        open.source = Some(Source { import: false, name: text(n.span).to_string(), numbered: true, span: n.span });
                        last_end = n.span.end;
                        j += 2;
                        continue;
                    }
                    if kind(j + 1) == Some(Tok::Punct(b':')) && kind(j + 2) == Some(Tok::Punct(b'{')) {
                        let child = self.out.scopes.len();
                        let brace = top[j + 2].span;
                        self.out.scopes.push(Scope { name: word.to_string(), parent: Some(cur), children: Vec::new(), span: Span::new(t.span.start, brace.end) });
                        self.out.scopes[cur].children.push(child);
                        let d = self.def(word.to_string(), t.span, DefKind::Scope, cur);
                        self.out.defs[d].child = Some(child);
                        cur = child;
                        depth += 1;
                        open.start = None;
                        j += 3;
                        continue;
                    }
                    let after_pipe = j > 0 && kind(j - 1) == Some(Tok::Punct(b'|'));
                    let inspect_label = j > 1 && kind(j - 1) == Some(Tok::Punct(b'(')) && text(top[j - 2].span) == "inspect";
                    let capitalized = word.as_bytes()[0].is_ascii_uppercase();
                    if after_pipe || inspect_label || capitalized || COLLECTION_WORDS.contains(&word) {
                        j += 1;
                        continue;
                    }
                    j = self.path(&top, j, false, cur);
                    continue;
                }
                Tok::Path if kind(j + 1) == Some(Tok::Ident) => {
                    j = self.path(&top, j + 1, true, cur);
                    continue;
                }
                _ => {}
            }
            j += 1;
        }
        self.finish(&mut open, last_end, cur);
        while let Some(p) = self.out.scopes[cur].parent {
            self.out.scopes[cur].span.end = src.len();
            cur = p;
        }
    }

    /// Read the path starting at `top[j]`, and return the index after it.
    fn path(&mut self, top: &[Token], mut j: usize, rooted: bool, scope: usize) -> usize {
        let mut segments = Vec::new();
        loop {
            let span = top[j].span;
            segments.push((self.src[span.start..span.end].to_string(), span));
            let sep = top.get(j + 1).map(|t| t.kind);
            let after = top.get(j + 2).map(|t| t.kind);
            if sep == Some(Tok::Path) && after == Some(Tok::Ident) {
                j += 2;
            } else {
                break;
            }
        }
        self.out.paths.push(PathUse { segments, rooted, scope });
        j + 1
    }

    fn def(&mut self, name: String, span: Span, kind: DefKind, scope: usize) -> usize {
        self.out.defs.push(Def { name, span, kind, scope, lambda: None, stmt: None, child: None });
        self.out.defs.len() - 1
    }

    /// Close the statement `open`, which ends at `end`, if one was started.
    fn finish(&mut self, open: &mut Open, end: usize, scope: usize) {
        let Open { start, defs, source } = std::mem::take(open);
        if let Some(s) = start {
            let id = self.out.stmts.len();
            self.out.stmts.push(Stmt { span: Span::new(s, end.max(s)), scope, source });
            for d in defs {
                self.out.defs[d].stmt = Some(id);
            }
        }
    }

    /// Record lambda parameters (pattern names and corgi `let ... =` names) and their uses.
    fn lambda_names(&mut self) {
        let src = self.src;
        let n = self.out.lambdas.len();
        // Per lambda: whether its last `let` is still before its `=`, and its last token.
        let mut in_let = vec![false; n];
        let mut previous: Vec<Option<Token>> = vec![None; n];
        for i in 0..self.out.tokens.len() {
            let t = self.out.tokens[i];
            let Some(l) = t.lambda else { continue };
            if t.kind == Tok::Comment {
                continue;
            }
            let text = &src[t.span.start..t.span.end];
            let prev = previous[l].replace(t);
            if t.kind == Tok::Punct(b'=') {
                in_let[l] = false;
                continue;
            }
            if t.kind != Tok::Ident {
                continue;
            }
            let lower = !text.as_bytes()[0].is_ascii_uppercase();
            let nameable = lower && !NON_PARAMS.contains(&text);
            if t.pattern || in_let[l] {
                if nameable {
                    let scope = self.out.scope_at(t.span.start, src.len());
                    let d = self.def(text.to_string(), t.span, DefKind::Param, scope);
                    self.out.defs[d].lambda = Some(l);
                }
                continue;
            }
            if text == "let" {
                in_let[l] = true;
                continue;
            }
            let named = prev.is_some_and(|p| p.kind == Tok::Ident && NAMING_STAGES.contains(&&src[p.span.start..p.span.end]));
            let field = i > 0 && self.out.tokens[i - 1].kind == Tok::Punct(b'.');
            if nameable && !named && !field {
                self.out.params.push(ParamUse { name: text.to_string(), span: t.span, lambda: l });
            }
        }
    }
}

impl Outline {
    /// The names of the scopes from the root down to `scope`, the root excluded.
    pub fn scope_path(&self, mut scope: usize) -> Vec<String> {
        let mut path = Vec::new();
        while let Some(p) = self.scopes[scope].parent {
            path.push(self.scopes[scope].name.clone());
            scope = p;
        }
        path.reverse();
        path
    }

    /// The scope at `path` (names from the root down), if the outline has one.
    pub fn scope_by_path(&self, path: &[String]) -> Option<usize> {
        path.iter().try_fold(0, |cur, name| self.child_scope(cur, name))
    }

    /// The child of `scope` named `name`.
    pub fn child_scope(&self, scope: usize, name: &str) -> Option<usize> {
        self.scopes[scope].children.iter().copied().find(|&c| self.scopes[c].name == name)
    }

    /// The statement that defines definition `d`.
    pub fn stmt_of(&self, d: usize) -> Option<&Stmt> {
        self.stmts.get(self.defs[d].stmt?)
    }

    /// The innermost scope whose block contains `offset`, in a text `len` bytes long. A scope left
    /// open runs to the end of the text, and contains the end itself. Scopes are in source order and
    /// siblings do not overlap, so the last scope containing `offset` is the innermost.
    pub fn scope_at(&self, offset: usize, len: usize) -> usize {
        let inside = |s: &Scope| s.span.start < offset && (offset < s.span.end || (s.span.end == len && offset == len));
        (1..self.scopes.len()).rev().find(|&i| inside(&self.scopes[i])).unwrap_or(0)
    }

    /// The `--` comment lines directly above the statement starting at `offset`, without their
    /// dashes. A blank line, or code on a comment's line before it, ends the block.
    pub fn doc_above(&self, src: &str, offset: usize) -> Option<String> {
        let first = self.tokens.partition_point(|t| t.span.start < offset);
        let mut lines = Vec::new();
        let mut next_start = offset;
        for t in self.tokens[..first].iter().rev() {
            if t.kind != Tok::Comment || t.lambda.is_some() {
                break;
            }
            let gap = &src[t.span.end..next_start];
            if gap.matches('\n').count() > 1 || !gap.trim().is_empty() {
                break;
            }
            let line_start = src[..t.span.start].rfind('\n').map_or(0, |n| n + 1);
            if !src[line_start..t.span.start].trim().is_empty() {
                break;
            }
            let text = &src[t.span.start..t.span.end];
            let text = text.strip_prefix("--").or_else(|| text.strip_prefix('#')).unwrap_or(text);
            lines.push(text.strip_prefix(' ').unwrap_or(text).to_string());
            next_start = t.span.start;
        }
        if lines.is_empty() {
            return None;
        }
        lines.reverse();
        Some(lines.join("\n"))
    }
}
