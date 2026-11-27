//! Title-formatting language: compile once, evaluate against a [`Context`].
//!
//! Every node evaluates to *text* plus a *truth* flag ("found something");
//! truth drives `[...]` sections and the conditional functions.
#![forbid(unsafe_code)]

mod funcs;
mod parse;
pub mod track;

use std::cell::RefCell;
use std::collections::HashMap;

pub use parse::compile;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Lit(String),
    Field(String),
    Call { name: String, args: Vec<Vec<Node>> },
    Cond(Vec<Node>),
}

/// A compiled script.
#[derive(Debug, Clone, PartialEq)]
pub struct Script(pub(crate) Vec<Node>);

/// Supplies fields and metadata to the evaluator.
pub trait Context {
    /// Resolve `%name%`. `name` is passed lower-cased. `None` = absent.
    fn field(&self, name: &str) -> Option<String>;
    /// All values of a tag (for `$meta`, `$meta_sep`, …). `name` lower-cased.
    fn meta(&self, _name: &str) -> Option<Vec<String>> {
        None
    }
    /// Technical-info value for `$info(name)`.
    fn info(&self, _name: &str) -> Option<String> {
        None
    }
}

/// Context with no fields at all.
pub struct Empty;
impl Context for Empty {
    fn field(&self, _: &str) -> Option<String> {
        None
    }
}

pub(crate) struct Eval<'a> {
    pub ctx: &'a dyn Context,
    pub vars: RefCell<HashMap<String, String>>,
}

impl Script {
    /// Evaluate; returns (text, truth).
    pub fn eval(&self, ctx: &dyn Context) -> (String, bool) {
        let ev = Eval { ctx, vars: RefCell::new(HashMap::new()) };
        let mut out = String::new();
        let t = ev.seq(&self.0, &mut out);
        (out, t)
    }

    pub fn format(&self, ctx: &dyn Context) -> String {
        self.eval(ctx).0
    }
}

impl Eval<'_> {
    pub fn seq(&self, nodes: &[Node], out: &mut String) -> bool {
        let mut truth = false;
        for n in nodes {
            truth |= self.node(n, out);
        }
        truth
    }

    /// Evaluate a sequence into a fresh string.
    pub fn arg(&self, nodes: &[Node]) -> (String, bool) {
        let mut s = String::new();
        let t = self.seq(nodes, &mut s);
        (s, t)
    }

    fn node(&self, n: &Node, out: &mut String) -> bool {
        match n {
            Node::Lit(s) => {
                out.push_str(s);
                false
            }
            Node::Field(name) => match self.ctx.field(&name.to_ascii_lowercase()) {
                Some(v) => {
                    out.push_str(&v);
                    true
                }
                None => false,
            },
            Node::Cond(inner) => {
                let (s, t) = self.arg(inner);
                if t {
                    out.push_str(&s);
                }
                t
            }
            Node::Call { name, args } => funcs::call(self, &name.to_ascii_lowercase(), args, out),
        }
    }
}

/// Parse a number with C `atoll` rules: leading whitespace, optional sign,
/// digits until the first non-digit; no digits → 0; saturates on overflow.
pub fn atoll(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        let d = (b - b'0') as i64;
        v = match v.checked_mul(10).and_then(|x| if neg { x.checked_sub(d) } else { x.checked_add(d) }) {
            Some(x) => x,
            None => return if neg { i64::MIN } else { i64::MAX },
        };
    }
    v
}

#[cfg(test)]
mod tests;
