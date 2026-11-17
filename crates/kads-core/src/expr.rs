//! The small condition language used by lane `when` and policy `when`/`unit_filter` fields.
//!
//! ```text
//! not policy.terra_active or lane.terra_downtime
//! unit.kind == "feature" and unit.pct < 0.5
//! account.personal.limited and lane.account in ["work", "spare"]
//! ```
//! Names are dotted paths resolved by an [`ExprContext`]; an unknown name is `missing`, which is
//! false (and is reported by `kads config check` when its root is unknown).

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Value>),
    Missing,
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::List(l) => !l.is_empty(),
            Value::Missing => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Num(n) => write!(f, "{n}"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::List(l) => {
                write!(f, "[")?;
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{v}")?;
                }
                write!(f, "]")
            }
            Value::Missing => write!(f, "missing"),
        }
    }
}

pub trait ExprContext {
    fn get(&self, path: &str) -> Option<Value>;
}

impl<F: Fn(&str) -> Option<Value>> ExprContext for F {
    fn get(&self, path: &str) -> Option<Value> {
        self(path)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(Value),
    Name(String),
    List(Vec<Expr>),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, CmpOp, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    /// `a starts_with b`: both sides strings, and `a` begins with `b` (case-sensitive).
    StartsWith,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(f64),
    LParen,
    RParen,
    LBrack,
    RBrack,
    Comma,
    Op(CmpOp),
    And,
    Or,
    Not,
    True,
    False,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let cs: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = vec![];
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => out.push(Tok::LParen),
            ')' => out.push(Tok::RParen),
            '[' => out.push(Tok::LBrack),
            ']' => out.push(Tok::RBrack),
            ',' => out.push(Tok::Comma),
            '"' | '\'' => {
                let q = c;
                let mut s = String::new();
                i += 1;
                while i < cs.len() && cs[i] != q {
                    s.push(cs[i]);
                    i += 1;
                }
                if i >= cs.len() {
                    return Err(format!("unterminated string in `{src}`"));
                }
                out.push(Tok::Str(s));
            }
            '=' | '!' | '<' | '>' => {
                let two = cs.get(i + 1) == Some(&'=');
                let op = match (c, two) {
                    ('=', true) => CmpOp::Eq,
                    ('!', true) => CmpOp::Ne,
                    ('<', true) => CmpOp::Le,
                    ('>', true) => CmpOp::Ge,
                    ('<', false) => CmpOp::Lt,
                    ('>', false) => CmpOp::Gt,
                    _ => return Err(format!("unexpected '{c}' in `{src}` (use ==, !=, <, <=, >, >=)")),
                };
                if two {
                    i += 1;
                }
                out.push(Tok::Op(op));
            }
            c if c.is_ascii_digit() || (c == '-' && cs.get(i + 1).is_some_and(|d| d.is_ascii_digit())) => {
                let st = i;
                i += 1;
                while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.') {
                    i += 1;
                }
                let s: String = cs[st..i].iter().collect();
                out.push(Tok::Num(s.parse().map_err(|_| format!("bad number '{s}'"))?));
                continue;
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let st = i;
                while i < cs.len() && (cs[i].is_ascii_alphanumeric() || "_.-".contains(cs[i])) {
                    i += 1;
                }
                let w: String = cs[st..i].iter().collect();
                out.push(match w.as_str() {
                    "and" => Tok::And,
                    "or" => Tok::Or,
                    "not" => Tok::Not,
                    "true" => Tok::True,
                    "false" => Tok::False,
                    "in" => Tok::Op(CmpOp::In),
                    "starts_with" => Tok::Op(CmpOp::StartsWith),
                    _ => Tok::Ident(w),
                });
                continue;
            }
            _ => return Err(format!("unexpected character '{c}' in `{src}`")),
        }
        i += 1;
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    p: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.t.get(self.p).cloned();
        self.p += 1;
        t
    }
    fn or(&mut self) -> Result<Expr, String> {
        let mut l = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.p += 1;
            l = Expr::Or(Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.not()?;
        while self.peek() == Some(&Tok::And) {
            self.p += 1;
            l = Expr::And(Box::new(l), Box::new(self.not()?));
        }
        Ok(l)
    }
    fn not(&mut self) -> Result<Expr, String> {
        if self.peek() == Some(&Tok::Not) {
            self.p += 1;
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Expr, String> {
        let l = self.atom()?;
        if let Some(Tok::Op(op)) = self.peek().cloned() {
            self.p += 1;
            let r = self.atom()?;
            return Ok(Expr::Cmp(Box::new(l), op, Box::new(r)));
        }
        Ok(l)
    }
    fn atom(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Tok::LParen) => {
                let e = self.or()?;
                match self.next() {
                    Some(Tok::RParen) => Ok(e),
                    _ => Err("missing ')'".into()),
                }
            }
            Some(Tok::LBrack) => {
                let mut items = vec![];
                if self.peek() == Some(&Tok::RBrack) {
                    self.p += 1;
                    return Ok(Expr::List(items));
                }
                loop {
                    items.push(self.atom()?);
                    match self.next() {
                        Some(Tok::Comma) => continue,
                        Some(Tok::RBrack) => break,
                        _ => return Err("missing ']'".into()),
                    }
                }
                Ok(Expr::List(items))
            }
            Some(Tok::Ident(n)) => Ok(Expr::Name(n)),
            Some(Tok::Str(s)) => Ok(Expr::Lit(Value::Str(s))),
            Some(Tok::Num(n)) => Ok(Expr::Lit(Value::Num(n))),
            Some(Tok::True) => Ok(Expr::Lit(Value::Bool(true))),
            Some(Tok::False) => Ok(Expr::Lit(Value::Bool(false))),
            Some(t) => Err(format!("unexpected {t:?}")),
            None => Err("unexpected end of expression".into()),
        }
    }
}

impl Expr {
    pub fn parse(src: &str) -> Result<Expr, String> {
        if src.trim().is_empty() {
            return Ok(Expr::Lit(Value::Bool(true)));
        }
        let mut p = Parser { t: lex(src)?, p: 0 };
        let e = p.or()?;
        if p.p != p.t.len() {
            return Err(format!("trailing input in `{src}`"));
        }
        Ok(e)
    }

    pub fn eval(&self, ctx: &dyn ExprContext) -> Value {
        match self {
            Expr::Lit(v) => v.clone(),
            Expr::Name(n) => ctx.get(n).unwrap_or(Value::Missing),
            Expr::List(l) => Value::List(l.iter().map(|e| e.eval(ctx)).collect()),
            Expr::Not(e) => Value::Bool(!e.eval(ctx).truthy()),
            Expr::And(a, b) => Value::Bool(a.eval(ctx).truthy() && b.eval(ctx).truthy()),
            Expr::Or(a, b) => Value::Bool(a.eval(ctx).truthy() || b.eval(ctx).truthy()),
            Expr::Cmp(a, op, b) => {
                let (x, y) = (a.eval(ctx), b.eval(ctx));
                Value::Bool(match op {
                    CmpOp::Eq => eq(&x, &y),
                    CmpOp::Ne => !eq(&x, &y),
                    CmpOp::In => match &y {
                        Value::List(l) => l.iter().any(|v| eq(&x, v)),
                        Value::Str(s) => matches!(&x, Value::Str(n) if s.contains(n.as_str())),
                        _ => false,
                    },
                    CmpOp::StartsWith => {
                        matches!((&x, &y), (Value::Str(s), Value::Str(p)) if s.starts_with(p.as_str()))
                    }
                    _ => match (num(&x), num(&y)) {
                        (Some(p), Some(q)) => match op {
                            CmpOp::Lt => p < q,
                            CmpOp::Le => p <= q,
                            CmpOp::Gt => p > q,
                            CmpOp::Ge => p >= q,
                            _ => unreachable!(),
                        },
                        _ => false,
                    },
                })
            }
        }
    }

    pub fn eval_bool(&self, ctx: &dyn ExprContext) -> bool {
        self.eval(ctx).truthy()
    }

    /// Every dotted name the expression reads.
    pub fn names(&self) -> Vec<String> {
        let mut v = vec![];
        self.walk(&mut v);
        v
    }
    fn walk(&self, out: &mut Vec<String>) {
        match self {
            Expr::Name(n) => out.push(n.clone()),
            Expr::List(l) => l.iter().for_each(|e| e.walk(out)),
            Expr::Not(e) => e.walk(out),
            Expr::And(a, b) | Expr::Or(a, b) | Expr::Cmp(a, _, b) => {
                a.walk(out);
                b.walk(out)
            }
            Expr::Lit(_) => {}
        }
    }
}

fn eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x.eq_ignore_ascii_case(y),
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Missing, Value::Missing) => true,
        _ => false,
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => s.parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Roots an expression may read.
/// `train` and `flag` are not here: nothing ever resolved them, so validation refuses them.
/// `channel`, `run`, `prev`, `now` and `step` are the roles-model gate context (DESIGN-ROLES
/// §4.1); the engine resolves them in R2, and validation accepts them now.
pub const KNOWN_ROOTS: &[&str] =
    &["policy", "lane", "unit", "signal", "account", "time", "queue", "channel", "run", "prev", "now", "step"];

#[cfg(test)]
mod tests {
    use super::*;
    fn ctx(p: &str) -> Option<Value> {
        match p {
            "policy.terra_active" => Some(Value::Bool(true)),
            "lane.terra_downtime" => Some(Value::Bool(false)),
            "lane.account" => Some(Value::Str("work".into())),
            "unit.pct" => Some(Value::Num(0.3)),
            _ => None,
        }
    }
    #[test]
    fn evaluates() {
        let e = Expr::parse("not policy.terra_active or lane.terra_downtime").unwrap();
        assert!(!e.eval_bool(&ctx));
        assert!(Expr::parse("unit.pct < 0.5 and lane.account == \"work\"").unwrap().eval_bool(&ctx));
        assert!(Expr::parse("lane.account in ['spare', 'work']").unwrap().eval_bool(&ctx));
        assert!(!Expr::parse("signal.nobody_sets_this").unwrap().eval_bool(&ctx));
        assert!(Expr::parse("").unwrap().eval_bool(&ctx));
        assert!(Expr::parse("(true and (false or true))").unwrap().eval_bool(&ctx));
        assert!(Expr::parse("a ==").is_err());
        assert!(Expr::parse("a b").is_err());
        assert_eq!(Expr::parse("x and not y.z").unwrap().names(), vec!["x", "y.z"]);
    }

    fn strs(p: &str) -> Option<Value> {
        match p {
            "unit.cluster" => Some(Value::Str("gui-menu-undo".into())),
            "unit.bare" => Some(Value::Str("gui".into())),
            "unit.upper" => Some(Value::Str("GUI-menu".into())),
            "unit.num" => Some(Value::Num(5.0)),
            "unit.flag" => Some(Value::Bool(true)),
            "unit.angle" => Some(Value::Str("gui-sweep".into())),
            _ => None,
        }
    }

    #[test]
    fn starts_with_is_a_case_sensitive_string_prefix() {
        let yes = |s: &str| Expr::parse(s).unwrap().eval_bool(&strs);
        assert!(yes(r#"unit.cluster starts_with "gui-""#));
        assert!(yes(r#"unit.cluster starts_with 'gui-menu-undo'"#)); // a string starts with itself
        assert!(yes(r#"unit.cluster starts_with """#)); // every string starts with the empty string
        assert!(!yes(r#"unit.cluster starts_with "menu""#)); // a substring is not a prefix
        assert!(!yes(r#"unit.bare starts_with "gui-""#)); // shorter than the prefix
        assert!(!yes(r#"unit.upper starts_with "gui-""#)); // case-sensitive, as Python startswith
    }

    #[test]
    fn starts_with_on_a_non_string_or_missing_name_is_false() {
        let yes = |s: &str| Expr::parse(s).unwrap().eval_bool(&strs);
        assert!(!yes(r#"unit.missing starts_with "gui-""#)); // a missing name is no prefix
        assert!(!yes(r#"unit.num starts_with "5""#)); // a number is not a string
        assert!(!yes(r#"unit.flag starts_with "tru""#)); // nor is a boolean
        assert!(!yes(r#"unit.cluster starts_with unit.num"#)); // the prefix must be a string
        assert!(!yes(r#"unit.missing starts_with unit.missing"#));
        // The negation of a false prefix test is true, as for any other false comparison.
        assert!(Expr::parse(r#"not unit.missing starts_with "gui-""#).unwrap().eval_bool(&strs));
    }

    #[test]
    fn starts_with_combines_with_the_other_operators() {
        let e = Expr::parse(r#"unit.cluster starts_with "gui-" or unit.angle == "gui-sweep""#).unwrap();
        assert!(e.eval_bool(&strs));
        assert!(Expr::parse(r#"unit.bare starts_with "x" or unit.angle == "gui-sweep""#).unwrap().eval_bool(&strs));
        assert!(!Expr::parse(r#"unit.cluster starts_with "gui-" and unit.num == 6"#).unwrap().eval_bool(&strs));
        assert_eq!(Expr::parse(r#"unit.cluster starts_with "gui-""#).unwrap().names(), vec!["unit.cluster"]);
        // A missing right side is a parse error, as for every other operator.
        assert!(Expr::parse("unit.cluster starts_with").is_err());
    }
}
