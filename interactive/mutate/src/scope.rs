//! Select bindings before doing any per-mutant planning.
use interactive::parse::pipe::located::Binding;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

type Set = BTreeSet<usize>;

#[derive(Default)]
pub enum Selector {
    #[default]
    All,
    Binding(String),
    Function(String),
    Changed(String),
}

pub fn select(
    source: &str,
    file: &str,
    bindings: &[Binding],
    selector: &Selector,
    scope: &str,
) -> Result<Set, String> {
    let names: BTreeMap<_, _> = bindings
        .iter()
        .enumerate()
        .map(|(i, b)| (b.path.join("::"), i))
        .collect();
    if names.len() != bindings.len() {
        return Err("ambiguous binding names in source".into());
    }
    let seeds = match selector {
        Selector::All => (0..bindings.len()).collect(),
        Selector::Binding(name) => [*names
            .get(name)
            .ok_or_else(|| format!("unknown binding {name}"))?]
        .into(),
        Selector::Function(name) => {
            let prefix = format!("{name}::");
            let hits: Set = names
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .map(|(_, i)| *i)
                .collect();
            if hits.is_empty() {
                return Err(format!("unknown or empty function/scope {name}"));
            }
            hits
        }
        Selector::Changed(rev) => changed(source, file, bindings, rev)?,
    };
    if scope == "binding" || seeds.len() == bindings.len() {
        return Ok(seeds);
    }
    let mut inputs = vec![Set::new(); bindings.len()];
    let mut users = inputs.clone();
    for (i, b) in bindings.iter().enumerate() {
        let mut link = |j| {
            inputs[i].insert(j);
            users[j].insert(i);
        };
        for read in &b.reads {
            let root = usize::from(b.in_function);
            let depth = if read.starts_with("::") {
                root
            } else {
                b.path.len() - 1
            };
            let read = read.trim_start_matches("::");
            for n in (root..=depth).rev() {
                let path = b.path[..n]
                    .iter()
                    .map(String::as_str)
                    .chain([read])
                    .collect::<Vec<_>>()
                    .join("::");
                // A qualified reference can name an output of a call.
                let call = path
                    .rsplit_once("::")
                    .and_then(|(p, _)| names.get(p))
                    .filter(|&&j| bindings[j].call.is_some());
                if let Some(&j) = names.get(&path).or(call) {
                    link(j);
                    break;
                }
            }
        }
        // A call can depend on any binding in its definition.
        if let Some(func) = &b.call {
            for (j, inner) in bindings.iter().enumerate() {
                if inner.in_function && &inner.path[0] == func {
                    link(j)
                }
            }
        }
    }
    let mut selected = seeds.clone();
    for i in seeds {
        if scope == "neighbors" {
            selected.extend(inputs[i].union(&users[i]).copied());
        } else {
            let upstream = reachable(i, &inputs);
            selected.extend(reachable(i, &users).intersection(&upstream).copied());
        }
    }
    Ok(selected)
}

fn reachable(start: usize, edges: &[Set]) -> Set {
    let mut seen = Set::new();
    let mut todo = vec![start];
    while let Some(i) = todo.pop() {
        if seen.insert(i) {
            todo.extend(&edges[i]);
        }
    }
    seen
}

fn changed(source: &str, file: &str, bindings: &[Binding], rev: &str) -> Result<Set, String> {
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .arg("--literal-pathspecs")
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        if !result.status.success() {
            return Err(String::from_utf8_lossy(&result.stderr).to_string());
        }
        String::from_utf8(result.stdout).map_err(|e| e.to_string())
    };
    let commit = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ])?;
    if git(&["ls-files", "--", file])?.is_empty() {
        return Ok((0..bindings.len()).collect());
    }
    let diff = git(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--unified=0",
        commit.trim(),
        "--",
        file,
    ])?;
    hunks(source, bindings, &diff)
}

fn hunks(source: &str, bindings: &[Binding], diff: &str) -> Result<Set, String> {
    let starts: Vec<_> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut selected = Set::new();
    for line in diff.lines().filter(|l| l.starts_with("@@ ")) {
        let error = || format!("unexpected git hunk: {line}");
        let range = line
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.strip_prefix('+'))
            .ok_or_else(error)?;
        let (first, count) = range.split_once(',').unwrap_or((range, "1"));
        let first: usize = first.parse().map_err(|_| error())?;
        let count: usize = count.parse().map_err(|_| error())?;
        // A deletion or a change outside a binding (e.g. type declarations)
        // can affect arbitrary uses. Widen rather than silently miss them.
        if count == 0 {
            return Ok((0..bindings.len()).collect());
        }
        for n in first - 1..first - 1 + count {
            let begin = starts[n];
            let end = starts.get(n + 1).copied().unwrap_or(source.len());
            let mut matched = false;
            for (i, b) in bindings.iter().enumerate() {
                if b.span.start < end && b.span.end > begin {
                    selected.insert(i);
                    matched = true;
                }
            }
            let text = source[begin..end].trim();
            if !matched && !text.is_empty() && !text.starts_with("--") {
                return Ok((0..bindings.len()).collect());
            }
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use interactive::parse::pipe::located::bindings;

    #[test]
    fn diff_uses_new_line_ranges_and_widens_for_declarations_and_deletions() {
        let text =
            "type A = int;\nlet x = input 0 : (A, int);\nlet y = x\n | distinct;\noutput z = y;\n";
        let b = bindings(text);
        let pick = |s| hunks(text, &b, s).unwrap();
        assert_eq!(pick("@@ -4 +4 @@"), [1].into());
        assert_eq!(pick("@@ -3 +3,2 @@\n@@ -5 +5 @@"), [1, 2].into());
        assert_eq!(pick("@@ -1 +1 @@"), [0, 1, 2].into());
        assert_eq!(pick("@@ -2 +1,0 @@"), [0, 1, 2].into());
        assert!(pick("").is_empty());
    }
}
