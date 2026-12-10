use crate::doc;
use crate::equation::{self, Form};
use crate::expr::{self, SLOTS};
use crate::plot::{self, Frame, View};
use crate::png;
use crate::pretty::pretty;

fn at(src: &str, x: f64) -> f64 {
    let mut v = [0.0; SLOTS];
    v[0] = x;
    v[1] = 2.0;
    v[2] = x;
    v[3] = 1.5;
    v[4] = -2.0;
    v[5] = 0.5;
    expr::compile(src).unwrap_or_else(|e| panic!("{src}: {e}")).eval(&v)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * (1.0 + b.abs())
}

#[test]
fn arithmetic_and_precedence() {
    assert!(close(at("1 + 2 * 3", 0.0), 7.0));
    assert!(close(at("(1 + 2) * 3", 0.0), 9.0));
    assert!(close(at("2^3^2", 0.0), 512.0));
    assert!(close(at("-2^2", 0.0), -4.0));
    assert!(close(at("2^-1", 0.0), 0.5));
    assert!(close(at("10 / 4 / 5", 0.0), 0.5));
    assert!(close(at("7 - 2 - 1", 0.0), 4.0));
    assert!(close(at("--3", 0.0), 3.0));
    assert!(close(at("+4", 0.0), 4.0));
    assert!(close(at("1.5e3 + .5", 0.0), 1500.5));
    assert!(close(at("2e-2", 0.0), 0.02));
}

#[test]
fn implicit_multiplication() {
    assert!(close(at("2x", 3.0), 6.0));
    assert!(close(at("3sin(x)", 1.0), 3.0 * 1f64.sin()));
    assert!(close(at("2(x+1)", 2.0), 6.0));
    assert!(close(at("(x+1)(x-1)", 3.0), 8.0));
    assert!(close(at("x y", 3.0), 6.0));
    assert!(close(at("xy", 3.0), 6.0));
    assert!(close(at("2pi", 0.0), 2.0 * std::f64::consts::PI));
    assert!(close(at("2e", 0.0), 2.0 * std::f64::consts::E));
    assert!(close(at("x^2y", 3.0), 18.0));
    assert!(close(at("a x^2", 2.0), 6.0));
    assert!(close(at("sin 2x", 0.3), (0.6f64).sin()));
    assert!(close(at("sin x cos x", 0.3), 0.3f64.sin() * 0.3f64.cos()));
    assert!(close(at("sin^2 x + cos^2 x", 0.7), 1.0));
    assert!(close(at("sin(x)^2", 0.7), 0.7f64.sin().powi(2)));
    assert!(close(at("1/2x", 4.0), 2.0));
    assert!(close(at("xe^x", 1.0), std::f64::consts::E));
    assert!(close(at("e^-x^2", 1.0), (-1f64).exp()));
}

#[test]
fn functions_and_constants() {
    let x: f64 = 0.4;
    for (src, want) in [
        ("sin(x)", x.sin()),
        ("cos(x)", x.cos()),
        ("tan(x)", x.tan()),
        ("asin(x)", x.asin()),
        ("acos(x)", x.acos()),
        ("atan(x)", x.atan()),
        ("sinh(x)", x.sinh()),
        ("cosh(x)", x.cosh()),
        ("tanh(x)", x.tanh()),
        ("exp(x)", x.exp()),
        ("ln(x)", x.ln()),
        ("log(x)", x.log10()),
        ("sqrt(x)", x.sqrt()),
        ("abs(-x)", x),
        ("floor(x*10)", 4.0),
        ("ceil(x*10)", 4.0),
        ("min(x, 1, -2)", -2.0),
        ("max(x, 1)", 1.0),
        ("pi", std::f64::consts::PI),
        ("e", std::f64::consts::E),
        ("π/2", std::f64::consts::FRAC_PI_2),
        ("a + b + c", 0.0),
        ("x²", x * x),
        ("x³", x * x * x),
        ("2 × 3 ÷ 4 − 1", 0.5),
    ] {
        assert!(close(at(src, x), want), "{src} = {} not {want}", at(src, x));
    }
}

#[test]
fn odd_roots_of_negatives() {
    assert!(close(at("x^(1/3)", -8.0), -2.0));
    assert!(close(at("x^(2/3)", -8.0), 4.0));
    assert!(at("x^0.5", -4.0).is_nan());
    assert!(at("sqrt(x)", -1.0).is_nan());
}

#[test]
fn errors_are_reported() {
    for (src, msg) in [
        ("", "Empty"),
        ("2 +", "Incomplete"),
        ("sinn(x)", "Unknown name"),
        ("z + 1", "Unknown name"),
        ("(1 + 2))", "Unmatched )"),
        ("sin()", "needs a value"),
        ("sin(1, 2)", "one value"),
        ("3 $ 4", "not allowed"),
        ("*2", "Missing a value"),
    ] {
        match expr::compile(src) {
            Ok(_) => panic!("{src} should not parse"),
            Err(e) => assert!(e.message.contains(msg), "{src}: {}", e.message),
        }
    }
    assert!(expr::compile("sin(x").is_ok());
}

#[test]
fn constants_for_ranges() {
    assert!(close(expr::constant("2pi").unwrap(), std::f64::consts::TAU));
    assert!(close(expr::constant("-3/2").unwrap(), -1.5));
    assert!(expr::constant("x").is_err());
}

#[test]
fn forms_are_detected() {
    let f = |s: &str| equation::parse(s).unwrap_or_else(|e| panic!("{s}: {e}")).form;
    assert_eq!(f("y = sin(x)"), Form::Function);
    assert_eq!(f("sin(x) = y"), Form::Function);
    assert_eq!(f("x^2"), Form::Function);
    assert_eq!(f("y = 3"), Form::Function);
    assert_eq!(f("x = y^2"), Form::Inverse);
    assert_eq!(f("x = 2"), Form::Inverse);
    assert_eq!(f("r = 1 + cos(θ)"), Form::Polar);
    assert_eq!(f("r = 1 + cos(theta)"), Form::Polar);
    assert_eq!(f("r = 2"), Form::Polar);
    assert_eq!(f("(cos(t), sin(t))"), Form::Parametric);
    assert_eq!(f("x = cos t, y = sin t"), Form::Parametric);
    assert_eq!(f("x^2 + y^2 = 4"), Form::Implicit);
    assert_eq!(f("y = y^2 + x"), Form::Implicit);
    assert_eq!(f("x*y - 1"), Form::Implicit);
    let e = equation::parse("y = a*x^2 + c").unwrap();
    assert_eq!(e.params, (1 << 5) | (1 << 7));
    assert!(equation::parse("y = t").is_err());
    assert!(equation::parse("y = 1 = 2").is_err());
    assert!(equation::parse("r = x").is_err());
    assert!(equation::parse("y = ").is_err());
    assert!(equation::parse("(t, t, t)").is_err());
}

fn frame() -> Frame {
    Frame { view: View::new(0.0, 0.0, 0.025), w: 800.0, h: 500.0 }
}

fn max_jump(lines: &[plot::Line]) -> f64 {
    lines.iter().flat_map(|l| l.windows(2)).filter(|s| {
        let on = |p: (f64, f64)| p.1 > 0.0 && p.1 < 500.0;
        on(s[0]) && on(s[1])
    }).map(|s| (s[1].1 - s[0].1).abs()).fold(0.0, f64::max)
}

#[test]
fn tan_breaks_at_asymptotes() {
    let eq = equation::parse("y = tan(x)").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &frame(), (0.0, 0.0), 3.0);
    assert!(lines.len() >= 6, "tan gave {} pieces", lines.len());
    for l in &lines {
        for s in l.windows(2) {
            let crosses = (s[0].1 < 0.0 && s[1].1 > 500.0) || (s[1].1 < 0.0 && s[0].1 > 500.0);
            assert!(!crosses, "tan drew a vertical line at {:?}", s);
        }
    }
    assert!(max_jump(&lines) < 40.0);
}

#[test]
fn floor_and_reciprocal_break() {
    let fr = frame();
    let eq = equation::parse("y = floor(x)").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &fr, (0.0, 0.0), 3.0);
    assert!(lines.len() >= 15, "floor gave {} pieces", lines.len());
    for l in &lines {
        for s in l.windows(2) {
            assert!((s[1].1 - s[0].1).abs() < 2.0 || (s[1].0 - s[0].0).abs() > 0.5, "floor joined a step at {:?}", s);
        }
    }
    let eq = equation::parse("y = 1/x").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &fr, (0.0, 0.0), 3.0);
    assert_eq!(lines.len(), 2);
}

#[test]
fn sin_is_one_smooth_piece() {
    let eq = equation::parse("y = sin(x)").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &frame(), (0.0, 0.0), 3.0);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].len() > 50);
    let ys: Vec<f64> = lines[0].iter().map(|p| p.1).collect();
    let (lo, hi) = (ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max));
    assert!((lo - (250.0 - 40.0)).abs() < 0.6 && (hi - (250.0 + 40.0)).abs() < 0.6, "{lo} {hi}");
}

#[test]
fn sqrt_reaches_its_edge() {
    let eq = equation::parse("y = sqrt(x)").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &frame(), (0.0, 0.0), 3.0);
    assert_eq!(lines.len(), 1);
    let first = lines[0][0];
    assert!((first.0 - 400.0).abs() < 0.01 && (first.1 - 250.0).abs() < 1.0, "{first:?}");
}

#[test]
fn circle_by_marching_squares() {
    let eq = equation::parse("x^2 + y^2 = 4").unwrap();
    let fr = frame();
    let lines = plot::lines(&eq, [1.0; 3], &fr, (0.0, 0.0), 3.0);
    assert!(lines.len() > 50);
    for l in &lines {
        for &(px, py) in l {
            let (x, y) = fr.view.data(px, py, fr.w, fr.h);
            assert!(((x * x + y * y).sqrt() - 2.0).abs() < 0.01, "point {x} {y} is off the circle");
        }
    }
}

#[test]
fn cardioid_and_parametric() {
    let fr = frame();
    let eq = equation::parse("r = 1 + cos(θ)").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &fr, (0.0, std::f64::consts::TAU), 3.0);
    assert_eq!(lines.len(), 1);
    let b = plot::bounds(&eq, [1.0; 3], &fr.view, fr.w, fr.h, (0.0, std::f64::consts::TAU)).unwrap();
    assert!((b.x1 - 2.0).abs() < 1e-3 && (b.x0 + 0.25).abs() < 0.01, "{b:?}");
    let eq = equation::parse("(cos(t), sin(t))").unwrap();
    let lines = plot::lines(&eq, [1.0; 3], &fr, (0.0, std::f64::consts::TAU), 3.0);
    assert_eq!(lines.len(), 1);
    let l = &lines[0];
    let (a, z) = (l[0], l[l.len() - 1]);
    assert!((a.0 - z.0).abs() < 1e-6 && (a.1 - z.1).abs() < 1e-6);
}

#[test]
fn parameters_move_the_curve() {
    let fr = frame();
    let eq = equation::parse("y = a*x^2").unwrap();
    let b1 = plot::bounds(&eq, [1.0, 0.0, 0.0], &View::new(0.0, 0.0, 0.0025), fr.w, fr.h, (0.0, 0.0)).unwrap();
    let b2 = plot::bounds(&eq, [-2.0, 0.0, 0.0], &View::new(0.0, 0.0, 0.0025), fr.w, fr.h, (0.0, 0.0)).unwrap();
    assert!(b1.y0 >= -1e-9 && b1.y1 > 0.9);
    assert!(b2.y1 <= 1e-9 && b2.y0 < -1.8);
}

#[test]
fn view_zooms_toward_a_point() {
    let mut v = View::new(0.0, 0.0, 0.02);
    let before = v.data(600.0, 100.0, 800.0, 500.0);
    v.zoom(0.5, 600.0, 100.0, 800.0, 500.0);
    let after = v.data(600.0, 100.0, 800.0, 500.0);
    assert!(close(before.0, after.0) && close(before.1, after.1));
    assert!(close(v.ux, 0.01));
}

#[test]
fn ticks_adapt_to_zoom() {
    assert_eq!(plot::nice_step(20.0, 800.0, 90.0).0, 2.0);
    assert_eq!(plot::nice_step(2.0, 800.0, 90.0).0, 0.2);
    assert_eq!(plot::nice_step(2000.0, 800.0, 90.0).0, 200.0);
    assert_eq!(plot::nice_step(0.05, 800.0, 90.0).0, 0.005);
    assert_eq!(plot::ticks(-1.0, 1.0, 0.5), vec![-1.0, -0.5, 0.0, 0.5, 1.0]);
    assert_eq!(plot::label(0.2 * 3.0, 0.2), "0.6");
    assert_eq!(plot::label(-4.0, 2.0), "−4");
    assert_eq!(plot::label(0.0, 2.0), "0");
    assert_eq!(plot::label(3e6, 1e6), "3×10^6");
    assert_eq!(plot::label(1e-5, 1e-6), "10^−5");
    assert_eq!(plot::coord(1.23456, 0.025), "1.235");
    assert_eq!(plot::coord(-0.0001, 0.025), "0");
}

#[test]
fn fit_bounds() {
    let fr = frame();
    let eq = equation::parse("y = sin(x)").unwrap();
    let b = plot::bounds(&eq, [1.0; 3], &fr.view, fr.w, fr.h, (0.0, 0.0)).unwrap();
    assert!((b.y0 + 1.0).abs() < 1e-3 && (b.y1 - 1.0).abs() < 1e-3);
    let eq = equation::parse("x^2 + y^2 = 4").unwrap();
    let b = plot::bounds(&eq, [1.0; 3], &fr.view, fr.w, fr.h, (0.0, 0.0)).unwrap();
    assert!((b.x0 + 2.0).abs() < 0.1 && (b.y1 - 2.0).abs() < 0.1, "{b:?}");
    let eq = equation::parse("y = tan(x)").unwrap();
    let b = plot::bounds(&eq, [1.0; 3], &fr.view, fr.w, fr.h, (0.0, 0.0)).unwrap();
    assert!(b.y1 < 200.0, "{b:?}");
}

#[test]
fn pretty_equations() {
    let p = pretty("y = a*x^2 - 3");
    assert_eq!(p.len(), 3);
    assert_eq!(p[0].text, "y = a·x");
    assert_eq!((p[1].text.as_str(), p[1].level), ("2", 1));
    assert_eq!(p[2].text, " − 3");
    let p = pretty("r = 1 + cos(theta)");
    assert_eq!(p[0].text, "r = 1 + cos(θ)");
    let p = pretty("y = e^(-x^2/2)");
    assert_eq!(p[0].text, "y = e");
    assert_eq!(p[1].text, "−x");
    assert_eq!(p[2].level, 2);
    let p = pretty("y = 2pi x^");
    assert_eq!(p[0].text, "y = 2π x^");
    let p = pretty("x^2+y^2=4");
    let flat: Vec<(&str, u8)> = p.iter().map(|p| (p.text.as_str(), p.level)).collect();
    assert_eq!(flat, vec![("x", 0), ("2", 1), (" + y", 0), ("2", 1), (" = 4", 0)]);
    assert_eq!(pretty("y=-x+1")[0].text, "y = −x + 1");
    assert_eq!(pretty("(cos(t),sin(2t))")[0].text, "(cos(t), sin(2t))");
    assert_eq!(pretty("y = 2e^-x")[1].text, "−x");
}

#[test]
fn documents_round_trip() {
    let d = doc::Doc {
        entries: vec![
            doc::Entry { text: "y = sin(x)".into(), colour: "Blue".into(), shown: true, from: String::new(), to: String::new() },
            doc::Entry { text: "(cos(t), sin(2t))".into(), colour: "Red".into(), shown: false, from: "0".into(), to: "2pi".into() },
        ],
        x: Some((-10.0, 10.0)),
        y: Some((-6.25, 6.5)),
        params: [1.5, -2.0, 0.25],
        grid: false,
    };
    let text = doc::to_text(&d);
    assert!(text.contains("text = y = sin(x)"));
    assert_eq!(doc::from_text(&text).unwrap(), d);
    assert!(doc::from_text("hello").is_err());
}

fn inflate_stored_or_fixed(z: &[u8]) -> Vec<u8> {
    struct R<'a> {
        d: &'a [u8],
        pos: usize,
        bit: u32,
    }
    impl R<'_> {
        fn bits(&mut self, n: u32) -> u32 {
            let mut v = 0;
            for i in 0..n {
                let b = (self.d[self.pos] >> self.bit) & 1;
                v |= (b as u32) << i;
                self.bit += 1;
                if self.bit == 8 {
                    self.bit = 0;
                    self.pos += 1;
                }
            }
            v
        }
        fn huff(&mut self) -> u32 {
            let mut code = 0u32;
            for len in 1..=9 {
                code = (code << 1) | self.bits(1);
                match len {
                    7 if code <= 0b0010111 => return code + 256,
                    8 if (0x30..=0xBF).contains(&code) => return code - 0x30,
                    8 if (0xC0..=0xC7).contains(&code) => return code - 0xC0 + 280,
                    9 if code >= 0x190 => return code - 0x190 + 144,
                    _ => {}
                }
            }
            panic!("bad code");
        }
    }
    let mut r = R { d: &z[2..], pos: 0, bit: 0 };
    assert_eq!(r.bits(1), 1);
    assert_eq!(r.bits(2), 1);
    let base = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    let extra = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    let mut out = Vec::new();
    loop {
        let s = r.huff();
        if s < 256 {
            out.push(s as u8);
        } else if s == 256 {
            break;
        } else {
            let i = (s - 257) as usize;
            let len = base[i] + r.bits(extra[i]);
            let mut d = 0;
            for _ in 0..5 {
                d = (d << 1) | r.bits(1);
            }
            assert_eq!(d, 0);
            for _ in 0..len {
                out.push(*out.last().unwrap());
            }
        }
    }
    out
}

#[test]
fn png_encodes_and_round_trips() {
    let (w, h) = (37u32, 23u32);
    let px: Vec<u32> = (0..w * h).map(|i| if (i / w) % 5 == 0 { 0xFF20_4080 } else if i % 7 == 0 { 0xFFFF_0000 } else { 0xFFFF_FFFF }).collect();
    let png = png::encode(w, h, &px);
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let ihdr_len = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
    assert_eq!(ihdr_len, 13);
    assert_eq!(png::crc32(b"IEND"), 0xAE42_6082);
    let idat_at = 8 + 12 + 13;
    let idat_len = u32::from_be_bytes(png[idat_at..idat_at + 4].try_into().unwrap()) as usize;
    let z = &png[idat_at + 8..idat_at + 8 + idat_len];
    let raw = inflate_stored_or_fixed(z);
    assert_eq!(raw.len(), (w as usize * 3 + 1) * h as usize);
    assert_eq!(png::adler32(&raw).to_be_bytes(), z[z.len() - 4..]);
    let stride = w as usize * 3;
    let mut prev = vec![0u8; stride];
    for y in 0..h as usize {
        let f = raw[y * (stride + 1)];
        let line = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let mut cur = vec![0u8; stride];
        for i in 0..stride {
            let a = if i >= 3 { cur[i - 3] } else { 0 };
            let b = prev[i];
            let c = if i >= 3 { prev[i - 3] } else { 0 };
            let pred = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                _ => {
                    let p = a as i16 + b as i16 - c as i16;
                    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                }
            };
            cur[i] = line[i].wrapping_add(pred);
        }
        for x in 0..w as usize {
            let p = px[y * w as usize + x];
            assert_eq!(&cur[x * 3..x * 3 + 3], &[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        prev = cur;
    }
    if let Ok(dir) = std::env::var("GRAPHER_PNG_OUT") {
        std::fs::write(format!("{dir}/test.png"), &png).unwrap();
    }
}
