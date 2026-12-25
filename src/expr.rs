//! Tiny expression language used by `filter`, `set` and `assert`.
//!
//! `pop > 1e6 and country in ("KG", "KZ") and not name ~ "old"`

use std::cmp::Ordering;

use serde_json::{Number, Value};

use crate::model::{Feature, Layer, Res, anchor, kind};
use crate::ops;

#[derive(Debug, Clone)]
pub enum Expr {
    Lit(Value),
    Field(String),
    Var(Var),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
    In(Box<Expr>, Vec<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Var {
    Area,
    Length,
    Lon,
    Lat,
    Type,
    Count,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Quoted(String),
    Var(String),
    Sym(&'static str),
}

const SYMBOLS: [&str; 16] = [
    "==", "!=", "<=", ">=", "&&", "||", "<", ">", "=", "~", "+", "-", "*", "/", "(", ")",
];

fn lex(src: &str) -> Res<Vec<Tok>> {
    let mut toks = Vec::new();
    let mut rest = src.trim_start();
    while let Some(c) = rest.chars().next() {
        let taken = if c == '"' || c == '\'' || c == '`' {
            let end = rest[1..]
                .find(c)
                .ok_or_else(|| format!("unclosed {c} in `{src}`"))?;
            let body = rest[1..=end].to_string();
            toks.push(if c == '`' {
                Tok::Quoted(body)
            } else {
                Tok::Str(body)
            });
            end + 2
        } else if c.is_ascii_digit()
            || (c == '.' && rest[1..].starts_with(|d: char| d.is_ascii_digit()))
        {
            let len = number_len(rest);
            let n = rest[..len]
                .parse()
                .map_err(|_| format!("bad number `{}`", &rest[..len]))?;
            toks.push(Tok::Num(n));
            len
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = c.len_utf8();
            let len = start
                + rest[start..]
                    .find(|d: char| !(d.is_alphanumeric() || d == '_' || d == ':' || d == '.'))
                    .unwrap_or(rest.len() - start);
            let word = &rest[..len];
            toks.push(match word.strip_prefix('$') {
                Some(v) => Tok::Var(v.to_string()),
                None => Tok::Ident(word.to_string()),
            });
            len
        } else if c == ',' {
            toks.push(Tok::Sym(","));
            1
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            toks.push(Tok::Sym(s));
            s.len()
        } else {
            return Err(format!("unexpected `{c}` in `{src}`"));
        };
        rest = rest[taken..].trim_start();
    }
    Ok(toks)
}

/// Length of a number such as `12`, `0.5` or `1e6` at the start of `s`.
fn number_len(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        i += 1;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            return j;
        }
    }
    i
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
}

/// Deep nesting would overflow the stack, so it is rejected early.
const MAX_DEPTH: usize = 200;

pub fn parse(src: &str) -> Res<Expr> {
    let toks = lex(src)?;
    if toks.is_empty() {
        return Err("expression is empty".into());
    }
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
    };
    let e = p.or()?;
    match p.peek() {
        None => Ok(e),
        Some(t) => Err(format!("unexpected {t:?} in `{src}`")),
    }
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn sym(&mut self, options: &[&'static str]) -> Option<&'static str> {
        if let Some(Tok::Sym(s)) = self.peek()
            && options.contains(s)
        {
            let s = *s;
            self.pos += 1;
            return Some(s);
        }
        None
    }

    fn word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Ident(i)) if i.eq_ignore_ascii_case(w));
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn or(&mut self) -> Res<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("expression is nested too deeply".into());
        }
        let mut left = self.and()?;
        while self.word("or") || self.sym(&["||"]).is_some() {
            left = bin(Op::Or, left, self.and()?);
        }
        self.depth -= 1;
        Ok(left)
    }

    fn and(&mut self) -> Res<Expr> {
        let mut left = self.not()?;
        while self.word("and") || self.sym(&["&&"]).is_some() {
            left = bin(Op::And, left, self.not()?);
        }
        Ok(left)
    }

    fn not(&mut self) -> Res<Expr> {
        let mut negate = false;
        while self.word("not") {
            negate = !negate;
        }
        let e = self.cmp()?;
        Ok(if negate { Expr::Not(Box::new(e)) } else { e })
    }

    fn cmp(&mut self) -> Res<Expr> {
        let left = self.add()?;
        if self.word("in") {
            self.sym(&["("]).ok_or("expected `(` after `in`")?;
            let mut items = vec![self.add()?];
            while self.sym(&[","]).is_some() {
                items.push(self.add()?);
            }
            self.sym(&[")"]).ok_or("expected `)` to close `in (...)`")?;
            return Ok(Expr::In(Box::new(left), items));
        }
        let op = match self.sym(&["==", "=", "!=", "<=", ">=", "<", ">", "~"]) {
            Some("==" | "=") => Op::Eq,
            Some("!=") => Op::Ne,
            Some("<=") => Op::Le,
            Some(">=") => Op::Ge,
            Some("<") => Op::Lt,
            Some(">") => Op::Gt,
            Some("~") => Op::Contains,
            _ => return Ok(left),
        };
        Ok(bin(op, left, self.add()?))
    }

    fn add(&mut self) -> Res<Expr> {
        let mut left = self.mul()?;
        while let Some(s) = self.sym(&["+", "-"]) {
            let op = if s == "+" { Op::Add } else { Op::Sub };
            left = bin(op, left, self.mul()?);
        }
        Ok(left)
    }

    fn mul(&mut self) -> Res<Expr> {
        let mut left = self.unary()?;
        while let Some(s) = self.sym(&["*", "/"]) {
            let op = if s == "*" { Op::Mul } else { Op::Div };
            left = bin(op, left, self.unary()?);
        }
        Ok(left)
    }

    fn unary(&mut self) -> Res<Expr> {
        let mut negate = false;
        while self.sym(&["-"]).is_some() {
            negate = !negate;
        }
        let e = self.primary()?;
        Ok(if negate { Expr::Neg(Box::new(e)) } else { e })
    }

    fn primary(&mut self) -> Res<Expr> {
        let tok = self.peek().cloned().ok_or("expression ends too early")?;
        self.pos += 1;
        Ok(match tok {
            Tok::Num(n) => Expr::Lit(num(n)),
            Tok::Str(s) => Expr::Lit(Value::String(s)),
            Tok::Quoted(f) => Expr::Field(f),
            Tok::Ident(w) => match w.to_ascii_lowercase().as_str() {
                "true" => Expr::Lit(Value::Bool(true)),
                "false" => Expr::Lit(Value::Bool(false)),
                "null" => Expr::Lit(Value::Null),
                _ => Expr::Field(w),
            },
            Tok::Var(v) => Expr::Var(match v.as_str() {
                "area" => Var::Area,
                "length" => Var::Length,
                "lon" => Var::Lon,
                "lat" => Var::Lat,
                "type" => Var::Type,
                "count" => Var::Count,
                _ => {
                    return Err(format!(
                        "unknown variable `${v}`; use $area $length $lon $lat $type $count"
                    ));
                }
            }),
            Tok::Sym("(") => {
                let e = self.or()?;
                self.sym(&[")"]).ok_or("missing `)`")?;
                e
            }
            Tok::Sym(s) => return Err(format!("unexpected `{s}`")),
        })
    }
}

fn bin(op: Op, a: Expr, b: Expr) -> Expr {
    Expr::Bin(op, Box::new(a), Box::new(b))
}

/// Whole numbers stay integers in the output (`12`, not `12.0`).
pub fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::from(n as i64)
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// Numeric view of a value; numeric text such as `"12"` counts as a number.
pub fn to_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok().filter(|n: &f64| n.is_finite()),
        _ => None,
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (to_num(a), to_num(b)) {
        return x.partial_cmp(&y);
    }
    match (a, b) {
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        _ => compare(a, b) == Some(Ordering::Equal),
    }
}

impl Expr {
    /// Checks every referenced field against the layer before any row is evaluated.
    pub fn check(&self, layer: &Layer) -> Res<()> {
        match self {
            Expr::Field(f) => layer.require_field(f),
            Expr::Lit(_) | Expr::Var(_) => Ok(()),
            Expr::Not(e) | Expr::Neg(e) => e.check(layer),
            Expr::Bin(_, a, b) => a.check(layer).and_then(|()| b.check(layer)),
            Expr::In(e, items) => {
                e.check(layer)?;
                items.iter().try_for_each(|i| i.check(layer))
            }
        }
    }

    pub fn eval(&self, f: &Feature, count: usize) -> Value {
        match self {
            Expr::Lit(v) => v.clone(),
            Expr::Field(name) => f.props.get(name).cloned().unwrap_or(Value::Null),
            Expr::Var(v) => eval_var(*v, f, count),
            Expr::Not(e) => Value::Bool(!truthy(&e.eval(f, count))),
            Expr::Neg(e) => to_num(&e.eval(f, count)).map_or(Value::Null, |n| num(-n)),
            Expr::In(e, items) => {
                let v = e.eval(f, count);
                Value::Bool(items.iter().any(|i| equal(&v, &i.eval(f, count))))
            }
            Expr::Bin(op, a, b) => {
                let x = a.eval(f, count);
                // Short-circuit keeps `x != null and x > 1` cheap.
                match op {
                    Op::And if !truthy(&x) => return Value::Bool(false),
                    Op::Or if truthy(&x) => return Value::Bool(true),
                    _ => {}
                }
                eval_bin(*op, &x, &b.eval(f, count))
            }
        }
    }
}

fn eval_var(v: Var, f: &Feature, count: usize) -> Value {
    if v == Var::Count {
        return Value::from(count);
    }
    let Some(g) = f.geom.as_ref() else {
        return Value::Null;
    };
    match v {
        Var::Area => num(ops::area_km2(g)),
        Var::Length => num(ops::length_km(g)),
        Var::Lon => anchor(g).map_or(Value::Null, |p| num(p.x())),
        Var::Lat => anchor(g).map_or(Value::Null, |p| num(p.y())),
        Var::Type => Value::from(kind(g)),
        Var::Count => unreachable!("handled above"),
    }
}

fn eval_bin(op: Op, x: &Value, y: &Value) -> Value {
    let ord = |want: fn(Ordering) -> bool| Value::Bool(compare(x, y).is_some_and(want));
    let math = |f: fn(f64, f64) -> f64| match (to_num(x), to_num(y)) {
        (Some(a), Some(b)) => num(f(a, b)),
        _ => Value::Null,
    };
    match op {
        Op::And | Op::Or => Value::Bool(truthy(y)),
        Op::Eq => Value::Bool(equal(x, y)),
        Op::Ne => Value::Bool(!equal(x, y)),
        Op::Lt => ord(Ordering::is_lt),
        Op::Le => ord(Ordering::is_le),
        Op::Gt => ord(Ordering::is_gt),
        Op::Ge => ord(Ordering::is_ge),
        Op::Contains => match (x, y) {
            (Value::String(a), Value::String(b)) => {
                Value::Bool(a.to_lowercase().contains(&b.to_lowercase()))
            }
            _ => Value::Bool(false),
        },
        Op::Add => match (x, y) {
            (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
            _ => math(|a, b| a + b),
        },
        Op::Sub => math(|a, b| a - b),
        Op::Mul => math(|a, b| a * b),
        Op::Div => math(|a, b| a / b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn eval(src: &str) -> Value {
        let props = json!({"pop": 1_200_000, "name": "Osh", "code": "12", "empty": null});
        let f = Feature {
            geom: None,
            props: props.as_object().unwrap().clone(),
        };
        parse(src).unwrap().eval(&f, 7)
    }

    #[test]
    fn precedence_and_logic() {
        assert_eq!(eval("1 + 2 * 3"), json!(7));
        assert_eq!(eval("(1 + 2) * 3"), json!(9));
        assert_eq!(eval("-2 - -3"), json!(1));
        assert_eq!(eval("pop > 1e6 and name == \"Osh\""), json!(true));
        assert_eq!(eval("not pop > 1e6 or false"), json!(false));
        assert_eq!(eval("name in ('Osh', 'Naryn')"), json!(true));
        assert_eq!(eval("name ~ 'OS'"), json!(true));
        assert_eq!(eval("$count >= 7"), json!(true));
    }

    #[test]
    fn numbers_text_and_null() {
        assert_eq!(eval("code == 12"), json!(true));
        assert_eq!(eval("empty > 0"), json!(false));
        assert_eq!(eval("empty == null"), json!(true));
        assert_eq!(eval("pop / 0"), Value::Null);
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        for src in [
            "",
            "pop >",
            "(1",
            "name in 'a'",
            "$nope",
            "1 2",
            "\"open",
            "a # b",
        ] {
            assert!(parse(src).is_err(), "{src}");
        }
        assert!(parse(&"(".repeat(5000)).is_err());
    }
}
