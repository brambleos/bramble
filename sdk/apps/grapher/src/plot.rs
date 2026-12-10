use crate::equation::{Equation, Form};
use crate::expr::{Program, SLOTS, T, X, Y};

pub type Line = Vec<(f64, f64)>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub cx: f64,
    pub cy: f64,
    pub ux: f64,
    pub uy: f64,
}

pub const LIMIT: f64 = 1.0e5;

impl View {
    pub fn new(cx: f64, cy: f64, u: f64) -> View {
        View { cx, cy, ux: u, uy: u }
    }

    pub fn px(&self, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
        (w / 2.0 + (x - self.cx) / self.ux, h / 2.0 - (y - self.cy) / self.uy)
    }

    pub fn data(&self, px: f64, py: f64, w: f64, h: f64) -> (f64, f64) {
        (self.cx + (px - w / 2.0) * self.ux, self.cy - (py - h / 2.0) * self.uy)
    }

    pub fn x_range(&self, w: f64) -> (f64, f64) {
        (self.cx - w / 2.0 * self.ux, self.cx + w / 2.0 * self.ux)
    }

    pub fn y_range(&self, h: f64) -> (f64, f64) {
        (self.cy - h / 2.0 * self.uy, self.cy + h / 2.0 * self.uy)
    }

    pub fn zoom(&mut self, k: f64, px: f64, py: f64, w: f64, h: f64) {
        let (x, y) = self.data(px, py, w, h);
        self.ux = (self.ux * k).clamp(1e-12, 1e12);
        self.uy = (self.uy * k).clamp(1e-12, 1e12);
        self.cx = x - (px - w / 2.0) * self.ux;
        self.cy = y + (py - h / 2.0) * self.uy;
    }

    pub fn from_ranges(x0: f64, x1: f64, y0: f64, y1: f64, w: f64, h: f64) -> View {
        View { cx: (x0 + x1) / 2.0, cy: (y0 + y1) / 2.0, ux: ((x1 - x0) / w.max(1.0)).max(1e-12), uy: ((y1 - y0) / h.max(1.0)).max(1e-12) }
    }
}

fn clamp(v: f64) -> f64 {
    v.clamp(-LIMIT, LIMIT)
}

struct Pen {
    lines: Vec<Line>,
    cur: Line,
    evals: usize,
    budget: usize,
}

impl Pen {
    fn new(budget: usize) -> Pen {
        Pen { lines: Vec::new(), cur: Vec::new(), evals: 0, budget }
    }

    fn up(&mut self) {
        if self.cur.len() >= 2 {
            self.lines.push(std::mem::take(&mut self.cur));
        } else {
            self.cur.clear();
        }
    }

    fn to(&mut self, p: (f64, f64)) {
        let p = (clamp(p.0), clamp(p.1));
        if self.cur.last() != Some(&p) {
            self.cur.push(p);
        }
    }

    fn start(&mut self, p: (f64, f64)) {
        if self.cur.is_empty() {
            self.to(p);
        }
    }

    fn finish(mut self) -> Vec<Line> {
        self.up();
        self.lines
    }

    fn spent(&self) -> bool {
        self.evals >= self.budget
    }
}

fn off_same_side(a: (f64, f64), b: (f64, f64), w: f64, h: f64) -> bool {
    let m = 4.0;
    (a.0 < -m && b.0 < -m) || (a.0 > w + m && b.0 > w + m) || (a.1 < -m && b.1 < -m) || (a.1 > h + m && b.1 > h + m)
}

const DEPTH: u32 = 14;

struct Curve<F: FnMut(f64) -> Option<(f64, f64)>> {
    f: F,
    w: f64,
    h: f64,
}

impl<F: FnMut(f64) -> Option<(f64, f64)>> Curve<F> {
    fn eval(&mut self, pen: &mut Pen, t: f64) -> Option<(f64, f64)> {
        pen.evals += 1;
        (self.f)(t).filter(|p| p.0.is_finite() && p.1.is_finite())
    }

    fn edge(&mut self, pen: &mut Pen, mut good: f64, mut bad: f64, mut gp: (f64, f64)) -> (f64, f64) {
        for _ in 0..18 {
            let m = (good + bad) / 2.0;
            match self.eval(pen, m) {
                Some(p) => {
                    good = m;
                    gp = p;
                }
                None => bad = m,
            }
        }
        gp
    }

    fn span(&mut self, pen: &mut Pen, t0: f64, p0: Option<(f64, f64)>, t1: f64, p1: Option<(f64, f64)>, depth: u32) {
        match (p0, p1) {
            (None, None) => {
                if depth < 3 && !pen.spent() {
                    let tm = (t0 + t1) / 2.0;
                    let pm = self.eval(pen, tm);
                    if pm.is_some() {
                        self.span(pen, t0, None, tm, pm, depth + 1);
                        self.span(pen, tm, pm, t1, None, depth + 1);
                    }
                }
            }
            (Some(a), None) => {
                pen.start(a);
                let e = self.edge(pen, t0, t1, a);
                pen.to(e);
                pen.up();
            }
            (None, Some(b)) => {
                pen.up();
                let e = self.edge(pen, t1, t0, b);
                pen.to(e);
                pen.to(b);
            }
            (Some(a), Some(b)) => {
                pen.start(a);
                if off_same_side(a, b, self.w, self.h) {
                    pen.to(b);
                    return;
                }
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = (dx * dx + dy * dy).sqrt();
                if len < 0.5 {
                    pen.to(b);
                    return;
                }
                if pen.spent() || depth >= DEPTH {
                    if len > 6.0 && depth >= DEPTH {
                        pen.up();
                        pen.to(b);
                    } else {
                        pen.to(b);
                    }
                    return;
                }
                let tm = (t0 + t1) / 2.0;
                let pm = self.eval(pen, tm);
                if let Some(m) = pm {
                    let (ex, ey) = (m.0 - (a.0 + b.0) / 2.0, m.1 - (a.1 + b.1) / 2.0);
                    let off = (ex * ex + ey * ey).sqrt();
                    let ahead = (m.0 - a.0) * dx + (m.1 - a.1) * dy >= 0.0 && (b.0 - m.0) * dx + (b.1 - m.1) * dy >= 0.0;
                    if off < 0.25 && ahead && (len < 3.0 || depth >= 2) {
                        pen.to(b);
                        return;
                    }
                }
                self.span(pen, t0, Some(a), tm, pm, depth + 1);
                self.span(pen, tm, pm, t1, Some(b), depth + 1);
            }
        }
    }

    fn run(&mut self, t0: f64, t1: f64, n: usize, budget: usize) -> Vec<Line> {
        let mut pen = Pen::new(budget);
        let mut prev_t = t0;
        let mut prev = self.eval(&mut pen, t0);
        for i in 1..=n {
            let t = t0 + (t1 - t0) * i as f64 / n as f64;
            let p = self.eval(&mut pen, t);
            self.span(&mut pen, prev_t, prev, t, p, 0);
            prev_t = t;
            prev = p;
        }
        pen.finish()
    }
}

pub struct Frame {
    pub view: View,
    pub w: f64,
    pub h: f64,
}

fn vars(params: [f64; 3]) -> [f64; SLOTS] {
    let mut v = [0.0; SLOTS];
    v[3] = params[0];
    v[4] = params[1];
    v[5] = params[2];
    v
}

pub fn function(p: &Program, params: [f64; 3], fr: &Frame, swap: bool) -> Vec<Line> {
    let mut v = vars(params);
    let View { cx, cy, ux, uy } = fr.view;
    let (w, h) = (fr.w, fr.h);
    let f = move |u: f64| -> Option<(f64, f64)> {
        if swap {
            v[Y] = cy - (u - h / 2.0) * uy;
            let x = p.eval(&v);
            Some((w / 2.0 + (x - cx) / ux, u))
        } else {
            v[X] = cx + (u - w / 2.0) * ux;
            let y = p.eval(&v);
            Some((u, h / 2.0 - (y - cy) / uy))
        }
    };
    let span = if swap { h } else { w };
    let n = (span / 2.0).ceil().max(8.0) as usize;
    Curve { f, w, h }.run(-2.0, span + 2.0, n, 60_000)
}

pub fn curve(eq: &Equation, params: [f64; 3], fr: &Frame, t0: f64, t1: f64) -> Vec<Line> {
    let mut v = vars(params);
    let View { cx, cy, ux, uy } = fr.view;
    let (w, h) = (fr.w, fr.h);
    let polar = eq.form == Form::Polar;
    let progs = &eq.progs;
    let f = move |t: f64| -> Option<(f64, f64)> {
        v[T] = t;
        let (x, y) = if polar {
            let r = progs[0].eval(&v);
            (r * t.cos(), r * t.sin())
        } else {
            (progs[0].eval(&v), progs[1].eval(&v))
        };
        Some((w / 2.0 + (x - cx) / ux, h / 2.0 - (y - cy) / uy))
    };
    let n = (((t1 - t0).abs() / std::f64::consts::TAU) * 720.0).clamp(240.0, 4000.0) as usize;
    Curve { f, w, h }.run(t0, t1, n, 80_000)
}

pub fn implicit(p: &Program, params: [f64; 3], fr: &Frame, cell: f64) -> Vec<Line> {
    let mut v = vars(params);
    let View { cx, cy, ux, uy } = fr.view;
    let (w, h) = (fr.w, fr.h);
    let nx = (w / cell).ceil() as usize + 1;
    let ny = (h / cell).ceil() as usize + 1;
    let mut f = |px: f64, py: f64| -> f64 {
        v[X] = cx + (px - w / 2.0) * ux;
        v[Y] = cy - (py - h / 2.0) * uy;
        p.eval(&v)
    };
    let mut grid = vec![0.0f64; (nx + 1) * (ny + 1)];
    for j in 0..=ny {
        for i in 0..=nx {
            grid[j * (nx + 1) + i] = f(i as f64 * cell - cell / 2.0, j as f64 * cell - cell / 2.0);
        }
    }
    let at = |i: usize, j: usize| (i as f64 * cell - cell / 2.0, j as f64 * cell - cell / 2.0);
    let mut out = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let c = [grid[j * (nx + 1) + i], grid[j * (nx + 1) + i + 1], grid[(j + 1) * (nx + 1) + i + 1], grid[(j + 1) * (nx + 1) + i]];
            if c.iter().any(|v| !v.is_finite()) {
                continue;
            }
            let mut idx = 0;
            for (k, val) in c.iter().enumerate() {
                if *val > 0.0 {
                    idx |= 1 << k;
                }
            }
            if idx == 0 || idx == 15 {
                continue;
            }
            let corners = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
            let cross = |e: usize, f: &mut dyn FnMut(f64, f64) -> f64| -> Option<(f64, f64)> {
                let (a, b) = (e, (e + 1) % 4);
                let (va, vb) = (c[a], c[b]);
                let (pa, pb) = (corners[a], corners[b]);
                let mut s = va / (va - vb);
                let mut p = (pa.0 + (pb.0 - pa.0) * s, pa.1 + (pb.1 - pa.1) * s);
                let vm = f(p.0, p.1);
                if !vm.is_finite() || vm.abs() > va.abs().max(vb.abs()) {
                    return None;
                }
                if vm != 0.0 {
                    let (lo, vlo, hi, vhi) = if (vm > 0.0) == (va > 0.0) { (s, vm, 1.0, vb) } else { (0.0, va, s, vm) };
                    s = lo + (hi - lo) * (vlo / (vlo - vhi));
                    p = (pa.0 + (pb.0 - pa.0) * s, pa.1 + (pb.1 - pa.1) * s);
                }
                Some(p)
            };
            let pairs: &[(usize, usize)] = match idx {
                1 | 14 => &[(3, 0)],
                2 | 13 => &[(0, 1)],
                3 | 12 => &[(3, 1)],
                4 | 11 => &[(1, 2)],
                6 | 9 => &[(0, 2)],
                7 | 8 => &[(2, 3)],
                5 | 10 => {
                    let centre = f(corners[0].0 + cell / 2.0, corners[0].1 + cell / 2.0);
                    let joined = (centre > 0.0) == (idx == 5);
                    if joined { &[(3, 2), (0, 1)] } else { &[(3, 0), (1, 2)] }
                }
                _ => &[],
            };
            for &(e0, e1) in pairs {
                if let (Some(a), Some(b)) = (cross(e0, &mut f), cross(e1, &mut f)) {
                    out.push(vec![a, b]);
                }
            }
        }
    }
    out
}

pub fn lines(eq: &Equation, params: [f64; 3], fr: &Frame, range: (f64, f64), cell: f64) -> Vec<Line> {
    match eq.form {
        Form::Function => function(&eq.progs[0], params, fr, false),
        Form::Inverse => function(&eq.progs[0], params, fr, true),
        Form::Polar | Form::Parametric => curve(eq, params, fr, range.0, range.1),
        Form::Implicit => implicit(&eq.progs[0], params, fr, cell),
    }
}

pub fn nearest(lines: &[Line], x: f64, y: f64) -> Option<(f64, (f64, f64))> {
    let mut best: Option<(f64, (f64, f64))> = None;
    for l in lines {
        for s in l.windows(2) {
            let (a, b) = (s[0], s[1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 { (((x - a.0) * dx + (y - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let p = (a.0 + dx * t, a.1 + dy * t);
            let d = ((p.0 - x).powi(2) + (p.1 - y).powi(2)).sqrt();
            if best.is_none_or(|b| d < b.0) {
                best = Some((d, p));
            }
        }
    }
    best
}

pub fn nice_step(span: f64, pixels: f64, target: f64) -> (f64, u32) {
    let raw = (span / pixels.max(1.0) * target).abs().max(1e-300);
    let p = 10f64.powf(raw.log10().floor());
    let m = raw / p;
    let (k, minor) = if m < 1.5 {
        (1.0, 5)
    } else if m < 3.5 {
        (2.0, 4)
    } else if m < 7.5 {
        (5.0, 5)
    } else {
        (10.0, 5)
    };
    (k * p, minor)
}

pub fn ticks(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    if step.is_nan() || step <= 0.0 || !lo.is_finite() || !hi.is_finite() || (hi - lo) / step > 10_000.0 {
        return Vec::new();
    }
    let first = (lo / step).ceil() as i64;
    let last = (hi / step).floor() as i64;
    (first..=last).map(|k| k as f64 * step).collect()
}

pub fn label(v: f64, step: f64) -> String {
    if v.abs() < step * 1e-6 {
        return String::from("0");
    }
    let mag = v.abs();
    let s = if mag >= 1e6 || step < 1e-5 {
        let e = mag.log10().floor() as i32;
        let m = v / 10f64.powi(e);
        let digits = ((-(step / 10f64.powi(e)).log10()).ceil().max(0.0) as usize).min(6);
        let ms = format!("{m:.digits$}");
        let ms = trim_zeros(&ms);
        if ms == "1" || ms == "-1" { format!("{}10^{e}", if v < 0.0 { "-" } else { "" }) } else { format!("{ms}×10^{e}") }
    } else {
        let decimals = (-step.log10().floor()).max(0.0) as usize;
        format!("{v:.decimals$}")
    };
    s.replace('-', "−")
}

fn trim_zeros(s: &str) -> String {
    if !s.contains('.') {
        return s.to_string();
    }
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub fn coord(v: f64, unit: f64) -> String {
    let decimals = ((-unit.log10()).ceil() + 1.0).clamp(0.0, 10.0) as usize;
    if v.abs() >= 1e7 || (v != 0.0 && v.abs() < 1e-6 && unit < 1e-7) {
        return format!("{v:.4e}").replace('-', "−");
    }
    let s = format!("{v:.decimals$}");
    let s = trim_zeros(&s);
    if s == "-0" { String::from("0") } else { s.replace('-', "−") }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
}

impl Bounds {
    pub fn union(self, o: Bounds) -> Bounds {
        Bounds { x0: self.x0.min(o.x0), x1: self.x1.max(o.x1), y0: self.y0.min(o.y0), y1: self.y1.max(o.y1) }
    }
}

fn spread(mut vals: Vec<f64>) -> Option<(f64, f64)> {
    vals.retain(|v| v.is_finite());
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = vals.len();
    let full = (vals[0], vals[n - 1]);
    let k = n / 50;
    let trimmed = (vals[k], vals[n - 1 - k]);
    let fs = full.1 - full.0;
    let ts = trimmed.1 - trimmed.0;
    Some(if fs > 8.0 * ts.max(1e-12) { trimmed } else { full })
}

pub fn bounds(eq: &Equation, params: [f64; 3], view: &View, w: f64, h: f64, range: (f64, f64)) -> Option<Bounds> {
    let mut v = vars(params);
    match eq.form {
        Form::Function | Form::Inverse => {
            let swap = eq.form == Form::Inverse;
            let (lo, hi) = if swap { view.y_range(h) } else { view.x_range(w) };
            let n = 600;
            let mut out = Vec::with_capacity(n + 1);
            for i in 0..=n {
                let u = lo + (hi - lo) * i as f64 / n as f64;
                v[if swap { Y } else { X }] = u;
                out.push(eq.progs[0].eval(&v));
            }
            let (a, b) = spread(out)?;
            Some(if swap { Bounds { x0: a, x1: b, y0: lo, y1: hi } } else { Bounds { x0: lo, x1: hi, y0: a, y1: b } })
        }
        Form::Polar | Form::Parametric => {
            let n = 1500;
            let (mut xs, mut ys) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
            for i in 0..=n {
                let t = range.0 + (range.1 - range.0) * i as f64 / n as f64;
                v[T] = t;
                let (x, y) = if eq.form == Form::Polar {
                    let r = eq.progs[0].eval(&v);
                    (r * t.cos(), r * t.sin())
                } else {
                    (eq.progs[0].eval(&v), eq.progs[1].eval(&v))
                };
                if x.is_finite() && y.is_finite() {
                    xs.push(x);
                    ys.push(y);
                }
            }
            let (x0, x1) = spread(xs)?;
            let (y0, y1) = spread(ys)?;
            Some(Bounds { x0, x1, y0, y1 })
        }
        Form::Implicit => {
            let span = ((w * view.ux).max(h * view.uy) * 4.0).max(1e-9);
            let big = View { cx: view.cx, cy: view.cy, ux: span / 240.0, uy: span / 240.0 };
            let fr = Frame { view: big, w: 240.0, h: 240.0 };
            let lines = implicit(&eq.progs[0], params, &fr, 2.0);
            let mut b: Option<Bounds> = None;
            for l in &lines {
                for &(px, py) in l {
                    let (x, y) = big.data(px, py, 240.0, 240.0);
                    let p = Bounds { x0: x, x1: x, y0: y, y1: y };
                    b = Some(b.map_or(p, |b| b.union(p)));
                }
            }
            b
        }
    }
}
