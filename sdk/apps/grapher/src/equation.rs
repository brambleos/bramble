use crate::expr::{self, Node, Program, Var};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Function,
    Inverse,
    Polar,
    Parametric,
    Implicit,
}

impl Form {
    pub const ALL: [Form; 5] = [Form::Function, Form::Inverse, Form::Polar, Form::Parametric, Form::Implicit];

    pub fn label(self) -> &'static str {
        match self {
            Form::Function => "Function of x",
            Form::Inverse => "Function of y",
            Form::Polar => "Polar",
            Form::Parametric => "Parametric",
            Form::Implicit => "Implicit",
        }
    }

    pub fn pattern(self) -> &'static str {
        match self {
            Form::Function => "y = f(x)",
            Form::Inverse => "x = g(y)",
            Form::Polar => "r = f(θ)",
            Form::Parametric => "(x(t), y(t))",
            Form::Implicit => "f(x, y) = 0",
        }
    }

    pub fn template(self) -> &'static str {
        match self {
            Form::Function => "y = ",
            Form::Inverse => "x = ",
            Form::Polar => "r = ",
            Form::Parametric => "",
            Form::Implicit => "",
        }
    }

    pub fn ranged(self) -> bool {
        matches!(self, Form::Polar | Form::Parametric)
    }

    pub fn range_var(self) -> &'static str {
        if self == Form::Polar { "θ" } else { "t" }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Equation {
    pub form: Form,
    pub progs: Vec<Program>,
    pub params: u32,
}

const PARAMS: u32 = (1 << Var::A as u32) | (1 << Var::B as u32) | (1 << Var::C as u32);

fn names(bits: u32) -> String {
    let all = [Var::X, Var::Y, Var::T, Var::Theta, Var::R];
    let v: Vec<&str> = all.iter().filter(|v| bits & v.bit() != 0).map(|v| v.name()).collect();
    match v.len() {
        0 => String::new(),
        1 => v[0].to_string(),
        n => format!("{} and {}", v[..n - 1].join(", "), v[n - 1]),
    }
}

fn check(n: &Node, allowed: u32, what: &str) -> Result<(), String> {
    let bad = n.vars() & !allowed & !PARAMS;
    if bad != 0 {
        return Err(format!("{what} cannot use {}", names(bad)));
    }
    Ok(())
}

fn prog(n: &Node) -> Result<Program, String> {
    Program::compile(n).map_err(|e| e.message)
}

fn parse_node(s: &str) -> Result<Node, String> {
    expr::parse(s).map_err(|e| e.message)
}

fn wrapped(text: &str) -> Option<&str> {
    let t = text.trim();
    if !t.starts_with('(') || !t.ends_with(')') {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    let mut depth = 0i32;
    for c in inner.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some(inner)
}

fn parametric(xs: &str, ys: &str) -> Result<Equation, String> {
    let (x, y) = (parse_node(xs)?, parse_node(ys)?);
    let t = Var::T.bit();
    check(&x, t, "x(t)")?;
    check(&y, t, "y(t)")?;
    let params = (x.vars() | y.vars()) & PARAMS;
    Ok(Equation { form: Form::Parametric, progs: vec![prog(&x)?, prog(&y)?], params })
}

pub fn parse(text: &str) -> Result<Equation, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(String::from("Type an equation"));
    }
    let eqs = text.matches('=').count();
    if eqs == 0
        && let Some(inner) = wrapped(text)
    {
        let parts = expr::split_top(inner, ',');
        if parts.len() == 2 {
            return parametric(parts[0], parts[1]);
        }
        if parts.len() > 2 {
            return Err(String::from("A parametric curve has two parts: (x(t), y(t))"));
        }
    }
    let parts = expr::split_top(text, ',');
    if parts.len() == 2 && eqs == 0 {
        return Err(String::from("Put a parametric curve in brackets: (x(t), y(t))"));
    }
    if parts.len() == 2 {
        let mut xs = None;
        let mut ys = None;
        for p in &parts {
            if let Some((l, r)) = p.split_once('=') {
                match l.trim() {
                    "x" => xs = Some(r),
                    "y" => ys = Some(r),
                    _ => {}
                }
            }
        }
        return match (xs, ys) {
            (Some(x), Some(y)) => parametric(x, y),
            _ => Err(String::from("Write a parametric curve as (x(t), y(t))")),
        };
    }
    if parts.len() > 2 {
        return Err(String::from("Too many commas"));
    }
    if eqs > 1 {
        return Err(String::from("Use only one ="));
    }
    let Some((ls, rs)) = text.split_once('=') else {
        let n = parse_node(text)?;
        let v = n.vars();
        if v & (Var::Theta.bit() | Var::R.bit()) != 0 && v & (Var::X.bit() | Var::Y.bit()) == 0 {
            check(&n, Var::Theta.bit() | Var::T.bit(), "r = f(θ)")?;
            return Ok(Equation { form: Form::Polar, params: v & PARAMS, progs: vec![prog(&n)?] });
        }
        if v & Var::Y.bit() != 0 {
            check(&n, Var::X.bit() | Var::Y.bit(), "f(x, y)")?;
            return Ok(Equation { form: Form::Implicit, params: v & PARAMS, progs: vec![prog(&n)?] });
        }
        check(&n, Var::X.bit(), "y = f(x)")?;
        return Ok(Equation { form: Form::Function, params: v & PARAMS, progs: vec![prog(&n)?] });
    };
    if ls.trim().is_empty() || rs.trim().is_empty() {
        return Err(String::from(if rs.trim().is_empty() { "Type what it equals after =" } else { "Type something before =" }));
    }
    let (l, r) = (parse_node(ls)?, parse_node(rs)?);
    let (lv, rv) = (l.vars(), r.vars());
    let pick = |var: Var| -> Option<Node> {
        if l.is_var(var) && rv & var.bit() == 0 {
            Some(r.clone())
        } else if r.is_var(var) && lv & var.bit() == 0 {
            Some(l.clone())
        } else {
            None
        }
    };
    if let Some(f) = pick(Var::Y) {
        check(&f, Var::X.bit(), "y = f(x)")?;
        return Ok(Equation { form: Form::Function, params: f.vars() & PARAMS, progs: vec![prog(&f)?] });
    }
    if let Some(g) = pick(Var::X) {
        check(&g, Var::Y.bit(), "x = g(y)")?;
        return Ok(Equation { form: Form::Inverse, params: g.vars() & PARAMS, progs: vec![prog(&g)?] });
    }
    if let Some(f) = pick(Var::R) {
        check(&f, Var::Theta.bit() | Var::T.bit(), "r = f(θ)")?;
        return Ok(Equation { form: Form::Polar, params: f.vars() & PARAMS, progs: vec![prog(&f)?] });
    }
    let n = Node::minus(l, r);
    let v = n.vars();
    if v & (Var::R.bit() | Var::Theta.bit()) != 0 {
        return Err(String::from("Write a polar curve as r = f(θ)"));
    }
    check(&n, Var::X.bit() | Var::Y.bit(), "f(x, y) = 0")?;
    Ok(Equation { form: Form::Implicit, params: v & PARAMS, progs: vec![prog(&n)?] })
}
