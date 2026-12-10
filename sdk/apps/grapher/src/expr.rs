use std::fmt;

pub const SLOTS: usize = 6;
pub const X: usize = 0;
pub const Y: usize = 1;
pub const T: usize = 2;
pub const A: usize = 3;
pub const B: usize = 4;
pub const C: usize = 5;
const STACK: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Var {
    X,
    Y,
    T,
    Theta,
    R,
    A,
    B,
    C,
}

impl Var {
    pub fn bit(self) -> u32 {
        1 << self as u32
    }

    pub fn name(self) -> &'static str {
        match self {
            Var::X => "x",
            Var::Y => "y",
            Var::T => "t",
            Var::Theta => "θ",
            Var::R => "r",
            Var::A => "a",
            Var::B => "b",
            Var::C => "c",
        }
    }

    fn slot(self) -> usize {
        match self {
            Var::X => X,
            Var::Y => Y,
            Var::T | Var::Theta | Var::R => T,
            Var::A => A,
            Var::B => B,
            Var::C => C,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Func {
    Sin,
    Cos,
    Tan,
    Sec,
    Csc,
    Cot,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Exp,
    Ln,
    Log,
    Sqrt,
    Abs,
    Floor,
    Ceil,
    Min,
    Max,
}

impl Func {
    pub fn name(self) -> &'static str {
        match self {
            Func::Sin => "sin",
            Func::Cos => "cos",
            Func::Tan => "tan",
            Func::Sec => "sec",
            Func::Csc => "csc",
            Func::Cot => "cot",
            Func::Asin => "asin",
            Func::Acos => "acos",
            Func::Atan => "atan",
            Func::Sinh => "sinh",
            Func::Cosh => "cosh",
            Func::Tanh => "tanh",
            Func::Exp => "exp",
            Func::Ln => "ln",
            Func::Log => "log",
            Func::Sqrt => "sqrt",
            Func::Abs => "abs",
            Func::Floor => "floor",
            Func::Ceil => "ceil",
            Func::Min => "min",
            Func::Max => "max",
        }
    }

    fn variadic(self) -> bool {
        matches!(self, Func::Min | Func::Max)
    }

    pub fn apply(self, v: f64) -> f64 {
        match self {
            Func::Sin => v.sin(),
            Func::Cos => v.cos(),
            Func::Tan => v.tan(),
            Func::Sec => 1.0 / v.cos(),
            Func::Csc => 1.0 / v.sin(),
            Func::Cot => v.cos() / v.sin(),
            Func::Asin => v.asin(),
            Func::Acos => v.acos(),
            Func::Atan => v.atan(),
            Func::Sinh => v.sinh(),
            Func::Cosh => v.cosh(),
            Func::Tanh => v.tanh(),
            Func::Exp => v.exp(),
            Func::Ln => v.ln(),
            Func::Log => v.log10(),
            Func::Sqrt => v.sqrt(),
            Func::Abs => v.abs(),
            Func::Floor => v.floor(),
            Func::Ceil => v.ceil(),
            Func::Min | Func::Max => v,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Name {
    Var(Var),
    Func(Func),
    Const(f64),
}

const FUNCS: [Func; 21] = [
    Func::Sin,
    Func::Cos,
    Func::Tan,
    Func::Sec,
    Func::Csc,
    Func::Cot,
    Func::Asin,
    Func::Acos,
    Func::Atan,
    Func::Sinh,
    Func::Cosh,
    Func::Tanh,
    Func::Exp,
    Func::Ln,
    Func::Log,
    Func::Sqrt,
    Func::Abs,
    Func::Floor,
    Func::Ceil,
    Func::Min,
    Func::Max,
];

fn names() -> Vec<(&'static str, Name)> {
    let mut v: Vec<(&'static str, Name)> = FUNCS.iter().map(|f| (f.name(), Name::Func(*f))).collect();
    v.extend([
        ("arcsin", Name::Func(Func::Asin)),
        ("arccos", Name::Func(Func::Acos)),
        ("arctan", Name::Func(Func::Atan)),
        ("theta", Name::Var(Var::Theta)),
        ("θ", Name::Var(Var::Theta)),
        ("pi", Name::Const(std::f64::consts::PI)),
        ("π", Name::Const(std::f64::consts::PI)),
        ("tau", Name::Const(std::f64::consts::TAU)),
        ("e", Name::Const(std::f64::consts::E)),
        ("x", Name::Var(Var::X)),
        ("y", Name::Var(Var::Y)),
        ("t", Name::Var(Var::T)),
        ("r", Name::Var(Var::R)),
        ("a", Name::Var(Var::A)),
        ("b", Name::Var(Var::B)),
        ("c", Name::Var(Var::C)),
    ]);
    v.sort_by_key(|a| std::cmp::Reverse(a.0.chars().count()));
    v
}

pub fn split_letters(run: &str) -> Result<Vec<(String, Name)>, String> {
    let lower: Vec<char> = run.chars().flat_map(|c| c.to_lowercase()).collect();
    let table = names();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lower.len() {
        let hit = table.iter().find(|(n, _)| {
            let k: Vec<char> = n.chars().collect();
            lower.len() - i >= k.len() && lower[i..i + k.len()] == k[..]
        });
        match hit {
            Some((n, name)) => {
                let k = n.chars().count();
                out.push((lower[i..i + k].iter().collect(), *name));
                i += k;
            }
            None => {
                let rest: String = lower[i..].iter().collect();
                return Err(format!("Unknown name “{rest}”"));
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Node {
    Num(f64),
    Var(Var),
    Neg(Box<Node>),
    Bin(Bin, Box<Node>, Box<Node>),
    Call(Func, Vec<Node>),
}

impl Node {
    pub fn vars(&self) -> u32 {
        match self {
            Node::Num(_) => 0,
            Node::Var(v) => v.bit(),
            Node::Neg(a) => a.vars(),
            Node::Bin(_, a, b) => a.vars() | b.vars(),
            Node::Call(_, args) => args.iter().fold(0, |m, a| m | a.vars()),
        }
    }

    pub fn is_var(&self, v: Var) -> bool {
        matches!(self, Node::Var(w) if *w == v)
    }

    pub fn minus(a: Node, b: Node) -> Node {
        Node::Bin(Bin::Sub, Box::new(a), Box::new(b))
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Error {
    pub message: String,
    pub at: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

fn err<T>(message: impl Into<String>, at: usize) -> Result<T, Error> {
    Err(Error { message: message.into(), at })
}

#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Num(f64),
    Name(Name, String),
    Op(char),
    Open,
    Close,
    Comma,
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    at: usize,
}

fn tokenize(src: &str) -> Result<Vec<Token>, Error> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let at = i;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let sign = chars.get(i + 1).is_some_and(|c| *c == '+' || *c == '-');
                let digit_at = if sign { i + 2 } else { i + 1 };
                if chars.get(digit_at).is_some_and(|d| d.is_ascii_digit()) {
                    s.push('e');
                    if sign {
                        s.push(chars[i + 1]);
                    }
                    i = digit_at;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
            }
            match s.parse::<f64>() {
                Ok(v) => out.push(Token { tok: Tok::Num(v), at }),
                Err(_) => return err(format!("“{s}” is not a number"), at),
            }
            continue;
        }
        if c.is_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_alphabetic() {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            let mut pos = start;
            for (text, name) in split_letters(&run).map_err(|m| Error { message: m, at: start })? {
                let n = text.chars().count();
                out.push(Token { tok: Tok::Name(name, text), at: pos });
                pos += n;
            }
            continue;
        }
        let tok = match c {
            '+' => Tok::Op('+'),
            '-' | '−' | '–' => Tok::Op('-'),
            '*' | '·' | '×' | '⋅' => Tok::Op('*'),
            '/' | '÷' => Tok::Op('/'),
            '^' => Tok::Op('^'),
            '(' | '[' | '{' => Tok::Open,
            ')' | ']' | '}' => Tok::Close,
            ',' => Tok::Comma,
            '²' | '³' => {
                out.push(Token { tok: Tok::Op('^'), at });
                Tok::Num(if c == '²' { 2.0 } else { 3.0 })
            }
            '=' => return err("Use only one =", at),
            _ => return err(format!("“{c}” is not allowed here"), at),
        };
        out.push(Token { tok, at });
        i += 1;
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.tok)
    }

    fn at(&self) -> usize {
        self.toks.get(self.pos).map_or(self.end, |t| t.at)
    }

    fn starts_factor(&self) -> bool {
        matches!(self.peek(), Some(Tok::Num(_) | Tok::Name(..) | Tok::Open))
    }

    fn expr(&mut self) -> Result<Node, Error> {
        let mut n = self.term()?;
        while let Some(Tok::Op(op @ ('+' | '-'))) = self.peek() {
            let op = if *op == '+' { Bin::Add } else { Bin::Sub };
            self.pos += 1;
            let r = self.term()?;
            n = Node::Bin(op, Box::new(n), Box::new(r));
        }
        Ok(n)
    }

    fn term(&mut self) -> Result<Node, Error> {
        let mut n = self.unary()?;
        loop {
            match self.peek() {
                Some(Tok::Op(op @ ('*' | '/'))) => {
                    let op = if *op == '*' { Bin::Mul } else { Bin::Div };
                    self.pos += 1;
                    let r = self.unary()?;
                    n = Node::Bin(op, Box::new(n), Box::new(r));
                }
                _ if self.starts_factor() => {
                    let r = self.power()?;
                    n = Node::Bin(Bin::Mul, Box::new(n), Box::new(r));
                }
                _ => break,
            }
        }
        Ok(n)
    }

    fn unary(&mut self) -> Result<Node, Error> {
        match self.peek() {
            Some(Tok::Op('-')) => {
                self.pos += 1;
                Ok(Node::Neg(Box::new(self.unary()?)))
            }
            Some(Tok::Op('+')) => {
                self.pos += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Result<Node, Error> {
        let base = self.primary()?;
        if let Some(Tok::Op('^')) = self.peek() {
            self.pos += 1;
            let exp = self.unary()?;
            return Ok(Node::Bin(Bin::Pow, Box::new(base), Box::new(exp)));
        }
        Ok(base)
    }

    fn close(&mut self) -> Result<(), Error> {
        match self.peek() {
            Some(Tok::Close) => {
                self.pos += 1;
                Ok(())
            }
            None => Ok(()),
            _ => err("Expected )", self.at()),
        }
    }

    fn primary(&mut self) -> Result<Node, Error> {
        let at = self.at();
        let Some(tok) = self.peek().cloned() else { return err("Incomplete expression", at) };
        self.pos += 1;
        match tok {
            Tok::Num(v) => Ok(Node::Num(v)),
            Tok::Name(Name::Const(v), _) => Ok(Node::Num(v)),
            Tok::Name(Name::Var(v), _) => Ok(Node::Var(v)),
            Tok::Name(Name::Func(f), _) => self.call(f, at),
            Tok::Open => {
                if let Some(Tok::Close) = self.peek() {
                    return err("Empty brackets", at);
                }
                let n = self.expr()?;
                if let Some(Tok::Comma) = self.peek() {
                    return err("A comma only separates values in min, max or (x(t), y(t))", self.at());
                }
                self.close()?;
                Ok(n)
            }
            Tok::Close => err("Unmatched )", at),
            Tok::Comma => err("Unexpected comma", at),
            Tok::Op(c) => err(format!("Missing a value before {c}"), at),
        }
    }

    fn call(&mut self, f: Func, at: usize) -> Result<Node, Error> {
        let mut power = None;
        if let Some(Tok::Op('^')) = self.peek() {
            self.pos += 1;
            power = Some(self.primary()?);
        }
        let mut args = Vec::new();
        if let Some(Tok::Open) = self.peek() {
            self.pos += 1;
            if let Some(Tok::Close) = self.peek() {
                return err(format!("{} needs a value", f.name()), at);
            }
            args.push(self.expr()?);
            while let Some(Tok::Comma) = self.peek() {
                self.pos += 1;
                args.push(self.expr()?);
            }
            self.close()?;
        } else {
            if self.peek().is_none() {
                return err(format!("{} needs a value", f.name()), at);
            }
            let mut a = self.unary()?;
            while self.starts_factor() && !matches!(self.peek(), Some(Tok::Name(Name::Func(_), _))) {
                let r = self.power()?;
                a = Node::Bin(Bin::Mul, Box::new(a), Box::new(r));
            }
            args.push(a);
        }
        if !f.variadic() && args.len() != 1 {
            return err(format!("{} takes one value", f.name()), at);
        }
        let mut node = Node::Call(f, args);
        if let Some(p) = power {
            node = Node::Bin(Bin::Pow, Box::new(node), Box::new(p));
        }
        Ok(node)
    }
}

pub fn parse(src: &str) -> Result<Node, Error> {
    let toks = tokenize(src)?;
    let end = src.chars().count();
    if toks.is_empty() {
        return err("Empty expression", 0);
    }
    let mut p = Parser { toks, pos: 0, end };
    let n = p.expr()?;
    if p.pos < p.toks.len() {
        let at = p.at();
        return match p.peek() {
            Some(Tok::Close) => err("Unmatched )", at),
            Some(Tok::Comma) => err("Unexpected comma", at),
            _ => err("Unexpected text", at),
        };
    }
    Ok(n)
}

pub fn split_top(src: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in src.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if c == sep && depth == 0 => {
                out.push(&src[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&src[start..]);
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Num(f64),
    Var(u8),
    Neg,
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Square,
    PowI(i32),
    Call(Func),
    Min,
    Max,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    ops: Vec<Op>,
    pub vars: u32,
}

pub fn pow(b: f64, e: f64) -> f64 {
    if b < 0.0 && e.fract() != 0.0 {
        for d in [3.0, 5.0, 7.0, 9.0] {
            let n = e * d;
            if (n - n.round()).abs() < 1e-9 {
                let m = (-b).powf(e);
                return if (n.round() as i64) % 2 != 0 { -m } else { m };
            }
        }
    }
    b.powf(e)
}

fn fold(n: Node) -> Node {
    match n {
        Node::Neg(a) => match fold(*a) {
            Node::Num(v) => Node::Num(-v),
            a => Node::Neg(Box::new(a)),
        },
        Node::Bin(op, a, b) => match (fold(*a), fold(*b)) {
            (Node::Num(x), Node::Num(y)) => Node::Num(match op {
                Bin::Add => x + y,
                Bin::Sub => x - y,
                Bin::Mul => x * y,
                Bin::Div => x / y,
                Bin::Pow => pow(x, y),
            }),
            (a, b) => Node::Bin(op, Box::new(a), Box::new(b)),
        },
        Node::Call(f, args) => {
            let args: Vec<Node> = args.into_iter().map(fold).collect();
            if args.iter().all(|a| matches!(a, Node::Num(_))) {
                let vals: Vec<f64> = args.iter().map(|a| if let Node::Num(v) = a { *v } else { 0.0 }).collect();
                let v = match f {
                    Func::Min => vals.iter().cloned().fold(f64::INFINITY, f64::min),
                    Func::Max => vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                    _ => f.apply(vals[0]),
                };
                return Node::Num(v);
            }
            Node::Call(f, args)
        }
        n => n,
    }
}

fn emit(n: &Node, ops: &mut Vec<Op>) {
    match n {
        Node::Num(v) => ops.push(Op::Num(*v)),
        Node::Var(v) => ops.push(Op::Var(v.slot() as u8)),
        Node::Neg(a) => {
            emit(a, ops);
            ops.push(Op::Neg);
        }
        Node::Bin(Bin::Pow, a, b) => {
            emit(a, ops);
            match **b {
                Node::Num(2.0) => ops.push(Op::Square),
                Node::Num(e) if e.fract() == 0.0 && e.abs() <= 64.0 => ops.push(Op::PowI(e as i32)),
                _ => {
                    emit(b, ops);
                    ops.push(Op::Pow);
                }
            }
        }
        Node::Bin(op, a, b) => {
            emit(a, ops);
            emit(b, ops);
            ops.push(match op {
                Bin::Add => Op::Add,
                Bin::Sub => Op::Sub,
                Bin::Mul => Op::Mul,
                _ => Op::Div,
            });
        }
        Node::Call(f, args) => {
            for (i, a) in args.iter().enumerate() {
                emit(a, ops);
                if i > 0 {
                    ops.push(if *f == Func::Min { Op::Min } else { Op::Max });
                }
            }
            if !f.variadic() {
                ops.push(Op::Call(*f));
            }
        }
    }
}

impl Program {
    pub fn compile(n: &Node) -> Result<Program, Error> {
        let vars = n.vars();
        let n = fold(n.clone());
        let mut ops = Vec::new();
        emit(&n, &mut ops);
        let mut depth = 0i32;
        let mut most = 0;
        for op in &ops {
            depth += match op {
                Op::Num(_) | Op::Var(_) => 1,
                Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Pow | Op::Min | Op::Max => -1,
                _ => 0,
            };
            most = most.max(depth);
        }
        if most as usize > STACK {
            return err("The expression is too deeply nested", 0);
        }
        Ok(Program { ops, vars })
    }

    pub fn constant(&self) -> Option<f64> {
        match self.ops.as_slice() {
            [Op::Num(v)] => Some(*v),
            _ => None,
        }
    }

    pub fn eval(&self, v: &[f64; SLOTS]) -> f64 {
        let mut s = [0.0f64; STACK];
        let mut n = 0usize;
        for op in &self.ops {
            match *op {
                Op::Num(x) => {
                    s[n] = x;
                    n += 1;
                }
                Op::Var(i) => {
                    s[n] = v[i as usize];
                    n += 1;
                }
                Op::Neg => s[n - 1] = -s[n - 1],
                Op::Square => s[n - 1] *= s[n - 1],
                Op::PowI(e) => s[n - 1] = s[n - 1].powi(e),
                Op::Call(f) => s[n - 1] = f.apply(s[n - 1]),
                op => {
                    n -= 1;
                    let (a, b) = (s[n - 1], s[n]);
                    s[n - 1] = match op {
                        Op::Add => a + b,
                        Op::Sub => a - b,
                        Op::Mul => a * b,
                        Op::Div => a / b,
                        Op::Pow => pow(a, b),
                        Op::Min => a.min(b),
                        _ => a.max(b),
                    };
                }
            }
        }
        if n == 1 { s[0] } else { f64::NAN }
    }
}

pub fn compile(src: &str) -> Result<Program, Error> {
    Program::compile(&parse(src)?)
}

pub fn constant(src: &str) -> Result<f64, Error> {
    let n = parse(src)?;
    let vars = n.vars();
    if vars != 0 {
        let names: Vec<&str> = [Var::X, Var::Y, Var::T, Var::Theta, Var::R, Var::A, Var::B, Var::C].iter().filter(|v| vars & v.bit() != 0).map(|v| v.name()).collect();
        return err(format!("Use a number here, not {}", names.join(", ")), 0);
    }
    let v = Program::compile(&n)?.eval(&[0.0; SLOTS]);
    if v.is_finite() { Ok(v) } else { err("This is not a finite number", 0) }
}
