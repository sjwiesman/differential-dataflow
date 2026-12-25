//! The types of a function's arguments and result, as its module states them.

use corgi::Shape;

/// A [`Shape`], and how each integer in it crosses.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Type { Int, Byte, Float, Unit, Prod(Vec<Type>), Sum(Vec<Type>), List(Box<Type>) }

impl Type {
    pub(crate) fn shape(&self) -> Shape {
        let all = |ts: &[Type]| ts.iter().map(Type::shape).collect();
        match self {
            Type::Int | Type::Byte => Shape::Int,
            Type::Float => Shape::Float,
            Type::Unit => Shape::Unit,
            Type::Prod(ts) => Shape::Prod(all(ts)),
            Type::Sum(ts) => Shape::Sum(all(ts)),
            Type::List(t) => Shape::List(Box::new(t.shape())),
        }
    }
}

/// Read `arguments -> result`. The arguments are a tuple, or `()`.
pub(crate) fn parse(text: &str) -> Result<(Type, Type), String> {
    let mut p = Parser { rest: text.trim_start(), depth: 0 };
    let parsed = (|| {
        let args = p.ty()?;
        if !matches!(args, Type::Unit | Type::Prod(_)) { return Err("the arguments must be in parentheses".into()); }
        p.expect("->")?;
        let result = p.ty()?;
        if p.rest.is_empty() { Ok((args, result)) } else { Err(format!("unexpected `{}`", p.rest)) }
    })();
    parsed.map_err(|e: String| format!("type `{text}`: {e}"))
}

struct Parser<'a> { rest: &'a str, depth: usize }

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        let Some(rest) = self.rest.strip_prefix(token) else { return false };
        self.rest = rest.trim_start();
        true
    }
    fn expect(&mut self, token: &str) -> Result<(), String> {
        if self.eat(token) { Ok(()) } else { Err(format!("expected `{token}` before `{}`", self.rest)) }
    }
    /// One or more types, up to `close`.
    fn many(&mut self, separator: &str, close: &str) -> Result<Vec<Type>, String> {
        let mut types = vec![self.ty()?];
        while !self.eat(close) {
            self.expect(separator)?;
            types.push(self.ty()?);
        }
        Ok(types)
    }
    fn ty(&mut self) -> Result<Type, String> {
        // The text is the module's, and everything that walks a type recurses.
        if self.depth == 32 { return Err("nested too deeply".into()); }
        self.depth += 1;
        let ty = self.ty_inner()?;
        self.depth -= 1;
        Ok(ty)
    }
    fn ty_inner(&mut self) -> Result<Type, String> {
        if self.eat("(") {
            return if self.eat(")") { Ok(Type::Unit) } else { self.many(",", ")").map(Type::Prod) };
        }
        if self.eat("{") {
            let variants = self.many("|", "}")?;
            // A variant crosses as a byte.
            return if variants.len() <= 256 { Ok(Type::Sum(variants)) } else { Err("more than 256 variants".into()) };
        }
        let end = self.rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest.trim_start();
        match word {
            "int" => Ok(Type::Int),
            "byte" => Ok(Type::Byte),
            "float" => Ok(Type::Float),
            "List" | "Option" | "Result" => {
                self.expect("(")?;
                let mut of = self.many(",", ")")?;
                match (word, of.len()) {
                    ("List", 1) => Ok(Type::List(Box::new(of.remove(0)))),
                    ("Option", 1) => Ok(Type::Sum(vec![Type::Unit, of.remove(0)])),
                    ("Result", 2) => Ok(Type::Sum(of)),
                    (_, n) => Err(format!("`{word}` of {n} types")),
                }
            }
            _ => Err(format!("expected a type, found `{word}{}`", self.rest)),
        }
    }
}

#[test]
fn types_parse() {
    use Type::*;
    let text = || List(Box::new(Byte));
    assert_eq!(parse("(int, List(byte)) -> float").unwrap(), (Prod(vec![Int, text()]), Float));
    assert_eq!(parse("()->{int|()|(float)}").unwrap(), (Unit, Sum(vec![Int, Unit, Prod(vec![Float])])));
    assert_eq!(parse("(Option(int)) -> Result(int, List(byte))").unwrap(), (Prod(vec![Sum(vec![Unit, Int])]), Sum(vec![Int, text()])));
    for bad in ["", "int -> int", "(int)", "(int) -> int int", "(int,) -> int", "(int) -> List(int, int)", "(str) -> int", "(int -> int", "({}) -> int"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(parse(&format!("({}int) -> int", "(".repeat(100_000))).unwrap_err().ends_with("nested too deeply"));
}
