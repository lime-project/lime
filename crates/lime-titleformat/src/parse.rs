//! Tolerant single-pass parser. Never fails: malformed constructs degrade to
//! literal text.

use crate::{Node, Script};

pub fn compile(src: &str) -> Script {
    // Drop `//` comment lines, then remove line breaks.
    let mut cleaned = String::with_capacity(src.len());
    for line in src.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with("//") {
            continue;
        }
        cleaned.extend(line.chars().filter(|&c| c != '\r'));
    }
    let chars: Vec<char> = cleaned.chars().collect();
    let mut p = Parser { s: &chars, i: 0 };
    let nodes = p.seq(Stop::Eof);
    Script(nodes)
}

#[derive(Clone, Copy, PartialEq)]
enum Stop {
    Eof,
    Bracket,
    Arg,
}

struct Parser<'a> {
    s: &'a [char],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn seq(&mut self, stop: Stop) -> Vec<Node> {
        let mut nodes = Vec::new();
        let mut lit = String::new();
        let mut paren_depth = 0usize; // plain parens inside an argument
        let flush = |lit: &mut String, nodes: &mut Vec<Node>| {
            if !lit.is_empty() {
                nodes.push(Node::Lit(std::mem::take(lit)));
            }
        };
        while let Some(c) = self.peek() {
            match c {
                ']' if stop == Stop::Bracket => break,
                ',' if stop == Stop::Arg && paren_depth == 0 => break,
                ')' if stop == Stop::Arg && paren_depth == 0 => break,
                '(' if stop == Stop::Arg => {
                    paren_depth += 1;
                    lit.push(c);
                    self.i += 1;
                }
                ')' if stop == Stop::Arg => {
                    paren_depth -= 1;
                    lit.push(c);
                    self.i += 1;
                }
                '\'' => {
                    self.i += 1;
                    if self.peek() == Some('\'') {
                        lit.push('\'');
                        self.i += 1;
                        continue;
                    }
                    while let Some(q) = self.peek() {
                        self.i += 1;
                        if q == '\'' {
                            if self.peek() == Some('\'') {
                                lit.push('\'');
                                self.i += 1;
                                continue;
                            }
                            break;
                        }
                        lit.push(q);
                    }
                }
                '%' => {
                    let start = self.i + 1;
                    match self.s[start..].iter().position(|&x| x == '%') {
                        Some(len) => {
                            flush(&mut lit, &mut nodes);
                            nodes.push(Node::Field(self.s[start..start + len].iter().collect()));
                            self.i = start + len + 1;
                        }
                        None => {
                            lit.extend(&self.s[self.i..]);
                            self.i = self.s.len();
                        }
                    }
                }
                '[' => {
                    self.i += 1;
                    let inner = self.seq(Stop::Bracket);
                    if self.peek() == Some(']') {
                        self.i += 1;
                    }
                    flush(&mut lit, &mut nodes);
                    nodes.push(Node::Cond(inner));
                }
                '$' => match self.call() {
                    Some(n) => {
                        flush(&mut lit, &mut nodes);
                        nodes.push(n);
                    }
                    None => {
                        lit.push('$');
                        self.i += 1;
                    }
                },
                _ => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
        flush(&mut lit, &mut nodes);
        nodes
    }

    /// `$name(args)`; on failure restores position and returns None.
    fn call(&mut self) -> Option<Node> {
        let save = self.i;
        self.i += 1;
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_') {
            self.i += 1;
        }
        let name: String = self.s[start..self.i].iter().collect();
        if name.is_empty() || self.peek() != Some('(') {
            self.i = save;
            return None;
        }
        self.i += 1;
        let mut args = Vec::new();
        if self.peek() == Some(')') {
            self.i += 1;
            return Some(Node::Call { name, args });
        }
        loop {
            args.push(self.seq(Stop::Arg));
            match self.peek() {
                Some(',') => self.i += 1,
                Some(')') => {
                    self.i += 1;
                    break;
                }
                _ => break, // unterminated: close implicitly
            }
        }
        Some(Node::Call { name, args })
    }
}
