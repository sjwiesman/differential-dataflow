//! The shapes of lambda variables: a slot's pattern names, and the names its body binds with a
//! corgi `let ... in` chain.
//!
//! ddir types a slot as a whole, at the rows it reads (`interactive::shapes::written_slots`). The
//! shape of one name is the shape of a probe that reads the slot's input as the slot does and
//! then gives that name: `let <pattern> = input in <name>` for a pattern name, and
//! `let <pattern> = input in <body through the name's let ... in> <name>` for a `let` name. corgi
//! types the probe, so a name's shape follows corgi's own rules.
//!
//! Names of a lambda nested in a body (`fold ((acc, x) -> ...)`, a `match` arm) read their
//! combinator's input, not the slot's, and get no shape. Nor does a `let` off the body's
//! top-level chain, such as one inside parentheses.

use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};

use interactive::shapes::WrittenSlot;

use crate::check::{quietly, shape};
use crate::syntax::{DefKind, Outline, Span, Tok};

/// The shape of each lambda variable that has one, by definition index. `src` is the text the
/// slots were planned from, byte for byte where `o` was scanned.
pub fn param_shapes(src: &str, o: &Outline, slots: &[WrittenSlot]) -> HashMap<usize, String> {
    let by_at: HashMap<usize, &WrittenSlot> = slots.iter().map(|s| (s.at, s)).collect();
    let mut out = HashMap::new();
    for (l, lambda) in o.lambdas.iter().enumerate() {
        if lambda.parent.is_some() {
            continue;
        }
        let written = &src[lambda.pattern.start..lambda.pattern.end];
        let at = lambda.pattern.start + (written.len() - written.trim_start().len());
        let Some(slot) = by_at.get(&at) else { continue };
        let pattern = uncommented(src, o, lambda.pattern);
        let params = |range: Span| {
            o.defs.iter().enumerate().filter(move |(_, d)| {
                d.kind == DefKind::Param && d.lambda == Some(l) && range.start <= d.span.start && d.span.end <= range.end
            })
        };
        let mut probes: Vec<(usize, String)> =
            params(lambda.pattern).map(|(d, def)| (d, format!("let {pattern} = input in {}", def.name))).collect();
        for (names, through) in let_chain(src, o, l, lambda.body) {
            let prefix = uncommented(src, o, Span::new(lambda.body.start, through));
            probes.extend(params(names).map(|(d, def)| (d, format!("let {pattern} = input in {prefix} {}", def.name))));
        }
        for (d, probe) in probes {
            let typed = quietly(|| panic::catch_unwind(AssertUnwindSafe(|| slot.shape_of(&probe))));
            if let Ok(Ok(s)) = typed {
                out.insert(d, shape(&s));
            }
        }
    }
    out
}

/// The `let`s on the top-level chain of lambda `l`'s body, `let p = e in let q = f in ...`: for
/// each, the span of its pattern, and the end of its `in`.
fn let_chain(src: &str, o: &Outline, l: usize, body: Span) -> Vec<(Span, usize)> {
    let tokens: Vec<_> = o
        .tokens
        .iter()
        .filter(|t| t.lambda == Some(l) && !t.pattern && t.kind != Tok::Comment && body.start <= t.span.start && t.span.end <= body.end)
        .collect();
    let word = |i: usize, w: &str| tokens.get(i).is_some_and(|t| t.kind == Tok::Ident && &src[t.span.start..t.span.end] == w);
    let mut chain = Vec::new();
    let mut i = 0;
    while word(i, "let") {
        let start = tokens[i].span.end;
        let (mut depth, mut lets, mut eq, mut end) = (0i32, 1usize, None, None);
        let mut j = i + 1;
        while j < tokens.len() {
            match tokens[j].kind {
                Tok::Punct(b'(' | b'[' | b'{') => depth += 1,
                Tok::Punct(b')' | b']' | b'}') => depth -= 1,
                Tok::Punct(b'=') if depth == 0 && lets == 1 && eq.is_none() => eq = Some(tokens[j].span.start),
                Tok::Ident if depth == 0 && word(j, "let") => lets += 1,
                Tok::Ident if depth == 0 && word(j, "in") => {
                    lets -= 1;
                    if lets == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let (Some(eq), Some(end)) = (eq, end) else { break };
        chain.push((Span::new(start, eq), tokens[end].span.end));
        i = end + 1;
    }
    chain
}

/// The text of `span` with each comment in it blanked, so a DDP `--` comment never reaches corgi.
fn uncommented(src: &str, o: &Outline, span: Span) -> String {
    let mut text = src[span.start..span.end].to_string();
    for t in o.tokens.iter().filter(|t| t.kind == Tok::Comment && span.start <= t.span.start && t.span.end <= span.end) {
        let (from, to) = (t.span.start - span.start, t.span.end - span.start);
        text.replace_range(from..to, &" ".repeat(to - from));
    }
    text
}
