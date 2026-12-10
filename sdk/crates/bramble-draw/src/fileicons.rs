use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use core::f32::consts::SQRT_2;

use crate::{Face, Mask, PI, Raster, Rect, Surface, blend, cos, floor, font, lerp, rgb, rgba, sin, with_alpha};

type P = (f32, f32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    Pdf,
    Text,
    RichText,
    Markdown,
    Code,
    Script,
    Web,
    Data,
    Database,
    Spreadsheet,
    Presentation,
    WordDoc,
    Image,
    Vector,
    Audio,
    Video,
    Archive,
    DiskImage,
    Package,
    App,
    Executable,
    Font,
    Log,
    Config,
    Key,
    Calendar,
    Contact,
    Email,
    Grapher,
    Generic,
}

use FileKind::*;

impl FileKind {
    pub const ALL: [FileKind; 30] = [
        Pdf, Text, RichText, Markdown, Code, Script, Web, Data, Database, Spreadsheet, Presentation, WordDoc, Image, Vector, Audio,
        Video, Archive, DiskImage, Package, App, Executable, Font, Log, Config, Key, Calendar, Contact, Email, Grapher, Generic,
    ];
}

const EXTS: [(FileKind, &str); 31] = [
    (Pdf, "pdf ps xps oxps"),
    (Text, "txt text nfo rst adoc asciidoc tex ltx srt vtt diz 1st"),
    (RichText, "rtf rtfd"),
    (Markdown, "md markdown mdown mkd mkdn mdx"),
    (Code, "rs c h cc cpp cxx c++ hpp hh hxx inl m mm swift go py pyw pyi rb pl pm lua java kt kts scala groovy js mjs cjs ts tsx jsx"),
    (Code, "vue svelte php cs fs fsx vb hs ml mli ex exs erl hrl clj cljs dart zig nim d s asm inc ld mk cmake gradle r jl f f90"),
    (Code, "pas lisp el scm rkt diff patch wat glsl hlsl metal cu"),
    (Script, "sh bash zsh fish ksh csh tcsh bat cmd ps1 psm1 command tool awk"),
    (Web, "html htm xhtml shtml css scss sass less url webloc webarchive mht mhtml"),
    (Data, "json jsonl ndjson geojson xml plist xsd dtd bson proto graphql gql"),
    (Database, "db sqlite sqlite3 sql mdb accdb dbf realm"),
    (Spreadsheet, "csv tsv xls xlsx xlsm ods numbers"),
    (Presentation, "ppt pptx pps ppsx odp keynote"),
    (WordDoc, "doc docx dot dotx odt pages wpd wps"),
    (Image, "png jpg jpeg jpe jfif gif bmp tif tiff heic heif webp avif ico icns tga ppm pgm pbm pnm psd xcf raw cr2 nef dng exr hdr qoi"),
    (Vector, "svg svgz eps ai sketch fig dxf"),
    (Audio, "mp3 wav aif aiff aifc flac ogg oga opus m4a aac mid midi wma caf ape mod xm s3m it"),
    (Video, "mp4 m4v mov qt avi mkv webm mpg mpeg m2v m2ts mts wmv flv 3gp ogv vob"),
    (Archive, "zip tar gz tgz tz bz2 tbz tbz2 xz txz zst tzst lz lzma lz4 z 7z rar cab lha lzh cpio warc arj ace jar war sit sitx"),
    (DiskImage, "iso dmg img vhd vhdx vmdk vdi qcow qcow2 sparseimage sparsebundle toast cdr udf"),
    (Package, "pkg mpkg deb rpm apk ipa msi msix appx snap flatpak whl gem crate nupkg xpi vsix"),
    (App, "app appimage"),
    (Executable, "elf bin out o obj so dylib dll a lib ko wasm run exe com axf prx"),
    (Font, "ttf otf ttc otc woff woff2 dfont fon fnt pcf bdf psf pfb pfa"),
    (Log, "log logs crash ips trace"),
    (Config, "conf cfg ini toml yaml yml env properties prefs cnf config rc desktop service reg inf lock"),
    (Key, "pem key crt cer der p12 pfx pub asc gpg sig jks keystore csr p7b"),
    (Calendar, "ics ical ifb vcs"),
    (Contact, "vcf vcard"),
    (Email, "eml emlx msg mbox"),
    (Grapher, "gcx gnuplot gp plt"),
];

fn ext(name: &str) -> Option<&str> {
    let base = name.rsplit('/').next().unwrap_or(name);
    let (stem, e) = base.rsplit_once('.')?;
    (!stem.is_empty() && !e.is_empty()).then_some(e)
}

pub fn kind_for(name: &str) -> FileKind {
    if let Some(e) = ext(name) {
        return EXTS.iter().find(|(_, l)| l.split(' ').any(|x| x.eq_ignore_ascii_case(e))).map_or(Generic, |k| k.0);
    }
    let base = name.rsplit('/').next().unwrap_or(name).trim_start_matches('.').to_ascii_lowercase();
    if base.len() > 2 && (base.ends_with("rc") || base.ends_with("profile") || base.ends_with("config")) { Config } else { Generic }
}

pub fn file_icon(size: i32, name: &str) -> Surface {
    kind_icon(size, kind_for(name), ext(name).filter(|e| e.len() <= 4 && e.is_ascii()))
}

fn look(k: FileKind) -> (u32, u32, u32) {
    match k {
        Pdf => (rgb(240, 78, 66), rgb(204, 32, 28), rgb(214, 44, 36)),
        Text => (rgb(170, 172, 180), rgb(150, 152, 160), rgb(132, 134, 142)),
        RichText => (rgb(58, 130, 246), rgb(236, 72, 98), rgb(52, 110, 214)),
        Markdown => (rgb(84, 92, 108), rgb(44, 50, 62), rgb(66, 74, 90)),
        Code => (rgb(46, 50, 60), rgb(30, 33, 40), rgb(196, 202, 216)),
        Script => (rgb(52, 199, 89), rgb(36, 150, 64), rgb(36, 150, 64)),
        Web => (rgb(100, 200, 255), rgb(16, 112, 236), rgb(22, 110, 220)),
        Data => (rgb(196, 112, 246), rgb(136, 64, 200), rgb(140, 70, 204)),
        Database => (rgb(150, 146, 255), rgb(90, 86, 214), rgb(92, 88, 210)),
        Spreadsheet => (rgb(60, 205, 100), rgb(30, 158, 70), rgb(28, 140, 62)),
        Presentation => (rgb(255, 184, 64), rgb(255, 130, 0), rgb(232, 120, 0)),
        WordDoc => (rgb(74, 144, 255), rgb(30, 98, 222), rgb(34, 100, 214)),
        Image => (rgb(132, 204, 255), rgb(64, 150, 240), rgb(40, 128, 214)),
        Vector => (rgb(255, 128, 64), rgb(255, 44, 120), rgb(232, 60, 96)),
        Audio => (rgb(255, 104, 132), rgb(250, 36, 84), rgb(232, 40, 82)),
        Video => (rgb(74, 74, 82), rgb(26, 26, 30), rgb(88, 86, 214)),
        Archive => (rgb(152, 152, 160), rgb(96, 96, 104), rgb(120, 120, 128)),
        DiskImage => (rgb(244, 244, 247), rgb(192, 192, 200), rgb(120, 120, 128)),
        Package => (rgb(226, 182, 122), rgb(168, 116, 62), rgb(160, 108, 56)),
        App => (rgb(96, 182, 255), rgb(20, 108, 240), rgb(30, 106, 222)),
        Executable => (rgb(64, 64, 70), rgb(16, 16, 18), rgb(80, 80, 88)),
        Font => (rgb(44, 44, 48), rgb(20, 20, 22), rgb(80, 80, 88)),
        Log => (rgb(255, 159, 10), rgb(255, 69, 58), rgb(200, 120, 0)),
        Config => (rgb(168, 168, 176), rgb(104, 104, 112), rgb(110, 110, 118)),
        Key => (rgb(255, 210, 80), rgb(214, 148, 16), rgb(190, 130, 10)),
        Calendar => (rgb(255, 94, 84), rgb(228, 48, 42), rgb(220, 50, 44)),
        Contact => (rgb(182, 186, 196), rgb(120, 124, 136), rgb(110, 114, 126)),
        Email => (rgb(104, 196, 255), rgb(20, 116, 240), rgb(24, 112, 224)),
        Grapher => (rgb(40, 190, 200), rgb(10, 120, 230), rgb(10, 132, 180)),
        Generic => (rgb(170, 172, 180), rgb(140, 142, 150), rgb(132, 134, 142)),
    }
}

#[derive(Clone, Copy)]
enum Ink {
    Flat(u32),
    Lin(u32, u32, P, P),
}

impl Ink {
    fn at(&self, x: f32, y: f32) -> u32 {
        match *self {
            Ink::Flat(c) => c,
            Ink::Lin(a, b, p, q) => {
                let (dx, dy) = (q.0 - p.0, q.1 - p.1);
                let l2 = (dx * dx + dy * dy).max(1e-6);
                let t = (((x - p.0) * dx + (y - p.1) * dy) / l2).clamp(0.0, 1.0);
                lerp(a, b, (t * 256.0) as u32)
            }
        }
    }
}

fn rnd(x: f32) -> f32 {
    floor(x + 0.5)
}

fn dk(c: u32, t: u32) -> u32 {
    lerp(c, 0xFF00_0000, t)
}

fn area(p: &[P]) -> f32 {
    (0..p.len()).map(|i| p[i].0 * p[(i + 1) % p.len()].1 - p[(i + 1) % p.len()].0 * p[i].1).sum()
}

struct Cover {
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    a: Vec<f32>,
}

impl Cover {
    fn at(&self, x: i32, y: i32) -> f32 {
        let (cx, cy) = (x - self.left, y - self.top);
        if cx < 0 || cy < 0 || cx as usize >= self.w || cy as usize >= self.h { 0.0 } else { self.a[cy as usize * self.w + cx as usize] }
    }
}

fn cover(parts: &[Vec<P>], holes: &[Vec<P>], pad: i32) -> Option<Cover> {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in parts.iter().flatten() {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (left, top) = (floor(x0) as i32 - 1 - pad, floor(y0) as i32 - 1 - pad);
    let (w, h) = ((x1 as i32 - left + 3 + pad) as usize, (y1 as i32 - top + 3 + pad) as usize);
    let mut r = Raster::new(w, h);
    for (list, sign) in [(parts, 1.0), (holes, -1.0)] {
        for c in list.iter().filter(|c| c.len() > 2) {
            let mut l: Vec<P> = c.iter().map(|&(x, y)| (x - left as f32, y - top as f32)).collect();
            if area(&l) * sign < 0.0 {
                l.reverse();
            }
            r.polygon(&l);
        }
    }
    Some(Cover { left, top, w, h, a: r.coverage() })
}

fn draw(s: &mut Surface, parts: &[Vec<P>], holes: &[Vec<P>], ink: Ink) {
    let Some(c) = cover(parts, holes, 0) else { return };
    for row in 0..c.h {
        let y = c.top + row as i32;
        if y < 0 || y >= s.h {
            continue;
        }
        for col in 0..c.w {
            let x = c.left + col as i32;
            let a = c.a[row * c.w + col];
            if x < 0 || x >= s.w || a <= 0.0 {
                continue;
            }
            let p = &mut s.px[(y * s.w + x) as usize];
            *p = blend(*p, with_alpha(ink.at(x as f32 + 0.5, y as f32 + 0.5), (a * 255.0 + 0.5) as u32));
        }
    }
}

fn minus(s: &mut Surface, a: &[Vec<P>], b: &[Vec<P>], color: u32) {
    let (Some(ca), cb) = (cover(a, &[], 0), cover(b, &[], 0)) else { return };
    for y in ca.top.max(0)..(ca.top + ca.h as i32).min(s.h) {
        for x in ca.left.max(0)..(ca.left + ca.w as i32).min(s.w) {
            let v = ca.at(x, y) * (1.0 - cb.as_ref().map_or(0.0, |c| c.at(x, y)));
            if v > 0.0 {
                let p = &mut s.px[(y * s.w + x) as usize];
                *p = blend(*p, with_alpha(color, (v * 255.0 + 0.5) as u32));
            }
        }
    }
}

fn fill(s: &mut Surface, pts: Vec<P>, ink: Ink) {
    draw(s, &[pts], &[], ink);
}

fn clip(l: &mut Surface, parts: &[Vec<P>]) {
    let c = cover(parts, &[], 0);
    for y in 0..l.h {
        for x in 0..l.w {
            let a = c.as_ref().map_or(0.0, |c| c.at(x, y));
            let p = &mut l.px[(y * l.w + x) as usize];
            *p = with_alpha(*p, (a * 255.0 + 0.5) as u32);
        }
    }
}

fn shadow(s: &mut Surface, parts: &[Vec<P>], blur: i32, alpha: u32, dx: f32, dy: f32) {
    let Some(c) = cover(&shift(parts, dx, dy), &[], 2 * blur) else { return };
    let mut m = Mask::new(c.w as i32, c.h as i32);
    for (d, a) in m.a.iter_mut().zip(&c.a) {
        *d = (a * alpha as f32 + 0.5) as u8;
    }
    m.blur(blur);
    let b = s.bounds();
    s.mask(&m, c.left, c.top, 0xFF00_0000, b);
}

fn arc(v: &mut Vec<P>, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
    let n = if r < 0.3 { 0 } else { ((r * 0.7) as usize + 2).min(16) };
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f32 / n.max(1) as f32;
        v.push((cx + r * cos(a), cy + r * sin(a)));
    }
}

fn rr(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<P> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let mut v = Vec::new();
    arc(&mut v, x + r, y + r, r, PI, 1.5 * PI);
    arc(&mut v, x + w - r, y + r, r, 1.5 * PI, 2.0 * PI);
    arc(&mut v, x + w - r, y + h - r, r, 0.0, 0.5 * PI);
    arc(&mut v, x + r, y + h - r, r, 0.5 * PI, PI);
    v
}

fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32, rot: f32) -> Vec<P> {
    let n = ((rx.max(ry) * 1.2) as usize).clamp(12, 64);
    (0..n)
        .map(|i| {
            let a = 2.0 * PI * i as f32 / n as f32;
            let (x, y) = (rx * cos(a), ry * sin(a));
            (cx + x * cos(rot) - y * sin(rot), cy + x * sin(rot) + y * cos(rot))
        })
        .collect()
}

fn circ(cx: f32, cy: f32, r: f32) -> Vec<P> {
    ellipse(cx, cy, r, r, 0.0)
}

fn capsule(a: P, b: P, w: f32) -> Vec<P> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = crate::sqrt(dx * dx + dy * dy).max(1e-4);
    let (ux, uy) = (dx / len, dy / len);
    let h = w / 2.0;
    let mut v = Vec::with_capacity(20);
    for (c, sgn) in [(b, 1.0), (a, -1.0)] {
        for i in 0..=8 {
            let t = -PI / 2.0 + PI * i as f32 / 8.0;
            let (ct, st) = (cos(t), sin(t));
            v.push((c.0 + sgn * h * (ux * ct - uy * st), c.1 + sgn * h * (uy * ct + ux * st)));
        }
    }
    v
}

fn poly_stroke(pts: &[P], w: f32) -> Vec<Vec<P>> {
    pts.windows(2).map(|p| capsule(p[0], p[1], w)).collect()
}

fn bbox(t: &Surface) -> Option<(i32, i32, i32, i32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (t.w, t.h, -1, -1);
    for y in 0..t.h {
        for x in 0..t.w {
            if t.px[(y * t.w + x) as usize] >> 24 > 24 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    (x1 >= x0).then_some((x0, y0, x1 + 1, y1 + 1))
}

fn render(face: Face, size: f32, txt: &str) -> (Surface, i32) {
    let (asc, desc) = font::metrics(face, size);
    let tw = font::measure(face, size, txt);
    let mut t = Surface::new(tw + 8, asc + desc + 8, 0);
    let b = t.bounds();
    font::draw(&mut t, 4.0, asc + 4, face, size, txt, 0xFFFF_FFFF, b);
    (t, asc + 4)
}

fn text_width(face: Face, size: f32, txt: &str) -> f32 {
    let (t, _) = render(face, size, txt);
    bbox(&t).map_or(0.0, |b| (b.2 - b.0) as f32)
}

fn text(s: &mut Surface, txt: &str, face: Face, size: f32, cx: f32, cy: f32, ink: Ink) {
    let (t, base) = render(face, size, txt);
    let (cap, _) = render(face, size, "H");
    let (Some(b), Some(h)) = (bbox(&t), bbox(&cap)) else { return };
    let ch = (base - h.1) as f32;
    let ox = rnd(cx - (b.0 + b.2) as f32 / 2.0) as i32;
    let oy = rnd(cy + ch / 2.0) as i32 - base;
    for y in 0..t.h {
        for x in 0..t.w {
            let a = t.px[(y * t.w + x) as usize] >> 24;
            let (dx, dy) = (x + ox, y + oy);
            if a == 0 || dx < 0 || dy < 0 || dx >= s.w || dy >= s.h {
                continue;
            }
            let p = &mut s.px[(dy * s.w + dx) as usize];
            *p = blend(*p, with_alpha(ink.at(dx as f32 + 0.5, dy as f32 + 0.5), a));
        }
    }
}

fn fit(face: Face, size: f32, txt: &str, max: f32) -> f32 {
    let w = text_width(face, size, txt);
    if w > max && w > 0.0 { size * max / w } else { size }
}

#[derive(Clone, Copy)]
struct Page {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    fold: f32,
    r: f32,
    k: f32,
}

impl Page {
    fn new(f: f32) -> Page {
        let x0 = rnd(f * 0.18);
        Page { x0, y0: rnd(f * 0.06), x1: f - x0, y1: rnd(f * 0.92), fold: rnd(f * 0.18), r: f * 0.035, k: (f / 100.0).max(1.0) }
    }

    fn outline(&self, k: f32) -> Vec<P> {
        let Page { x0, y0, x1, y1, fold, r, .. } = *self;
        let c = r.max(k);
        let mut v = Vec::new();
        arc(&mut v, x0 + c, y0 + c, c - k, PI, 1.5 * PI);
        v.push((x1 - fold + k * (1.0 - SQRT_2), y0 + k));
        v.push((x1 - k, y0 + fold + k * (SQRT_2 - 1.0)));
        arc(&mut v, x1 - c, y1 - c, c - k, 0.0, 0.5 * PI);
        arc(&mut v, x0 + c, y1 - c, c - k, 0.5 * PI, PI);
        v
    }

    fn flap(&self, k: f32) -> Vec<P> {
        let (ax, cy) = (self.x1 - self.fold, self.y0 + self.fold);
        let q = 1.0 + SQRT_2;
        let c = (self.r * 0.8).max(k);
        let mut v = vec![(ax + k, self.y0 + k * q)];
        arc(&mut v, ax + c, cy - c, c - k, PI, 0.5 * PI);
        v.push((self.x1 - k * q, cy - k));
        v
    }
}

fn shift(v: &[Vec<P>], dx: f32, dy: f32) -> Vec<Vec<P>> {
    v.iter().map(|c| c.iter().map(|&(x, y)| (x + dx, y + dy)).collect()).collect()
}

fn band(w: f32, y0: f32, y1: f32) -> Vec<P> {
    vec![(-1.0, y0), (w + 1.0, y0), (w + 1.0, y1), (-1.0, y1)]
}

fn sheet(s: &mut Surface, pg: &Page, f: f32, dark: bool) {
    let out = [pg.outline(0.0)];
    shadow(s, &out, (f / 26.0) as i32 + 1, 44, 0.0, f / 40.0);
    shadow(s, &out, 1, if f < 24.0 { 34 } else { 52 }, 0.0, (f / 128.0).max(0.4));
    let (rim, top, bot, fa, fb) = match (dark, f < 24.0) {
        (true, _) => (rgb(112, 118, 132), rgb(62, 67, 80), rgb(36, 40, 50), rgb(140, 146, 162), rgb(90, 96, 112)),
        (false, true) => (rgb(168, 168, 176), rgb(255, 255, 255), rgb(246, 246, 248), rgb(236, 236, 240), rgb(206, 206, 212)),
        (false, false) => (rgb(196, 196, 202), rgb(255, 255, 255), rgb(244, 244, 247), rgb(250, 250, 252), rgb(214, 214, 220)),
    };
    let inner = pg.outline(pg.k);
    draw(s, &out, &[], Ink::Flat(rim));
    fill(s, inner.clone(), Ink::Lin(top, bot, (0.0, pg.y0), (0.0, pg.y1)));
    if f >= 24.0 {
        let mut l = Surface::new(s.w, s.h, 0);
        shadow(&mut l, &[pg.flap(0.0)], (f / 64.0) as i32 + 1, if dark { 120 } else { 60 }, -f * 0.008, f * 0.016);
        clip(&mut l, &[inner]);
        let b = s.bounds();
        s.blit(&l, 0, 0, b);
    }
    let (ax, cy) = (pg.x1 - pg.fold, pg.y0 + pg.fold);
    fill(s, pg.flap(0.0), Ink::Flat(rim));
    let k = if pg.fold > 6.0 * pg.k { pg.k } else { pg.k * 0.5 };
    fill(s, pg.flap(k), Ink::Lin(fa, fb, (ax + pg.fold * 0.5, pg.y0 + pg.fold * 0.5), (ax, cy)));
}

struct Ctx {
    f: f32,
    cx: f32,
    cy: f32,
    m: f32,
    ink: u32,
    ink2: u32,
    pg: Page,
}

impl Ctx {
    fn p(&self, x: f32, y: f32) -> P {
        (self.cx + x * self.m, self.cy + y * self.m)
    }

    fn sn(&self, v: f32) -> f32 {
        if self.f < 40.0 { rnd(v) } else { v }
    }

    fn rr(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<P> {
        let (a, b) = self.p(x, y);
        let (c, d) = self.p(x + w, y + h);
        let (a, b, c, d) = (self.sn(a), self.sn(b), self.sn(c), self.sn(d));
        rr(a, b, c - a, d - b, r * self.m)
    }

    fn pts(&self, v: &[P]) -> Vec<P> {
        v.iter().map(|&(x, y)| self.p(x, y)).collect()
    }

    fn circ(&self, x: f32, y: f32, r: f32) -> Vec<P> {
        let (cx, cy) = self.p(x, y);
        circ(cx, cy, r * self.m)
    }

    fn cap(&self, a: P, b: P, w: f32) -> Vec<P> {
        capsule(self.p(a.0, a.1), self.p(b.0, b.1), w)
    }

    fn lin(&self, a: u32, b: u32, p: P, q: P) -> Ink {
        Ink::Lin(a, b, self.p(p.0, p.1), self.p(q.0, q.1))
    }

    fn down(&self, a: u32, b: u32) -> Ink {
        self.lin(a, b, (0.0, -0.5), (0.0, 0.5))
    }

    fn w(&self, u: f32, min: f32) -> f32 {
        (u * self.m).max(min)
    }

    fn edge(&self, s: &mut Surface, shape: &[Vec<P>], color: u32) {
        let d = (self.f / 128.0).max(0.75);
        let inner: Vec<Vec<P>> = shape.iter().map(|c| inset(c, d)).collect();
        minus(s, shape, &inner, color);
    }

    fn panel(&self, s: &mut Surface, shape: Vec<P>, ink: Ink, edge: u32) {
        let sh = [shape];
        draw(s, &sh, &[], ink);
        if self.f >= 24.0 {
            minus(s, &sh, &shift(&sh, 0.0, (self.f / 96.0).max(0.6)), rgba(255, 255, 255, 70));
            self.edge(s, &sh, edge);
        }
    }

    fn layer(&self, s: &mut Surface, shape: Vec<P>, paint: impl FnOnce(&mut Surface)) {
        let mut l = Surface::new(s.w, s.h, 0);
        paint(&mut l);
        clip(&mut l, &[shape]);
        let b = s.bounds();
        s.blit(&l, 0, 0, b);
    }
}

fn inset(c: &[P], d: f32) -> Vec<P> {
    let n = c.len();
    let sgn = if area(c) > 0.0 { 1.0 } else { -1.0 };
    let norm = |p: P, r: P| {
        let (dx, dy) = (r.0 - p.0, r.1 - p.1);
        let l = crate::sqrt(dx * dx + dy * dy).max(1e-4);
        (-dy / l * sgn, dx / l * sgn)
    };
    (0..n)
        .map(|i| {
            let (a, b, q) = (c[(i + n - 1) % n], c[i], c[(i + 1) % n]);
            let (n1, n2) = (norm(a, b), norm(b, q));
            let (mx, my) = (n1.0 + n2.0, n1.1 + n2.1);
            let dot = (mx * n1.0 + my * n1.1).max(0.3);
            (b.0 + mx * d / dot, b.1 + my * d / dot)
        })
        .collect()
}

type Seg = (f32, f32, u8);
type Row<'a> = (f32, &'a [Seg]);

fn rows(s: &mut Surface, c: &Ctx, top: f32, bottom: f32, spec: &[Row], pal: &[u32]) -> Vec<f32> {
    let (f, pg) = (c.f, c.pg);
    let small = f < 40.0;
    let t = if small { 1.0 } else { f * 0.022 };
    let g = if f < 24.0 { 2.0 } else if small { 3.0 } else { f * 0.062 };
    let pad = rnd(f * 0.1);
    let left = pg.x0 + pad;
    let n = spec.len();
    let mut ys = Vec::new();
    let mut y = if small { floor(top) + 0.5 } else { top + t / 2.0 };
    while y + t / 2.0 <= bottom + 0.01 {
        let i = ys.len();
        let (mult, segs) = spec[if i < n { i } else if n > 1 { 1 + (i - 1) % (n - 1) } else { 0 }];
        let right = if y - t < pg.y0 + pg.fold + f * 0.02 { pg.x1 - pg.fold - pad * 0.5 } else { pg.x1 - pad };
        for &(a, b, ci) in segs {
            let (xa, xb) = (left + a * (right - left), left + b * (right - left));
            if small {
                let xa = rnd(xa);
                s.blend_fill(Rect::new(xa as i32, floor(y) as i32, (rnd(xb) - xa).max(1.0) as i32, 1), pal[ci as usize]);
            } else {
                let w = t * mult;
                s.line(xa + w / 2.0, y, (xb - w / 2.0).max(xa + w / 2.0), y, w, pal[ci as usize]);
            }
        }
        ys.push(y);
        y += g * if mult > 1.2 && !small { 1.35 } else { 1.0 };
    }
    ys
}

const TEXT_ROWS: [Row; 6] = [
    (1.0, &[(0.0, 0.92, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.84, 0)]),
    (1.0, &[(0.0, 0.97, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.58, 0)]),
];

const RICH_ROWS: [Row; 6] = [
    (1.7, &[(0.0, 0.62, 3)]),
    (1.0, &[(0.0, 0.3, 0), (0.36, 0.66, 1), (0.72, 1.0, 0)]),
    (1.0, &[(0.0, 0.86, 0)]),
    (1.0, &[(0.0, 0.42, 2), (0.48, 0.94, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.22, 0), (0.28, 0.6, 4), (0.66, 0.82, 0)]),
];

const LOG_ROWS: [Row; 6] = [
    (1.0, &[(0.0, 0.2, 1), (0.27, 0.9, 0)]),
    (1.0, &[(0.0, 0.2, 1), (0.27, 0.72, 0)]),
    (1.0, &[(0.0, 0.2, 2), (0.27, 1.0, 0)]),
    (1.0, &[(0.0, 0.2, 1), (0.27, 0.64, 0)]),
    (1.0, &[(0.0, 0.2, 3), (0.27, 0.86, 0)]),
    (1.0, &[(0.0, 0.2, 1), (0.27, 0.78, 0)]),
];

const CODE_ROWS: [Row; 6] = [
    (1.0, &[(0.0, 0.24, 1), (0.3, 0.66, 2)]),
    (1.0, &[(0.14, 0.42, 3), (0.48, 0.74, 4)]),
    (1.0, &[(0.14, 0.3, 2), (0.36, 0.9, 0)]),
    (1.0, &[(0.28, 0.62, 4), (0.68, 0.84, 1)]),
    (1.0, &[(0.14, 0.24, 1)]),
    (1.0, &[(0.0, 0.12, 2)]),
];

const WORD_ROWS: [Row; 11] = [
    (1.8, &[(0.0, 0.64, 1)]),
    (1.0, &[(0.4, 1.0, 0)]),
    (1.0, &[(0.4, 0.92, 0)]),
    (1.0, &[(0.4, 1.0, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.94, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.56, 0)]),
    (1.0, &[(0.0, 1.0, 0)]),
    (1.0, &[(0.0, 0.88, 0)]),
    (1.0, &[(0.0, 0.7, 0)]),
];

fn motif(s: &mut Surface, c: &Ctx, kind: FileKind, label: Option<&str>) {
    let (f, pg, ink, ink2) = (c.f, c.pg, c.ink, c.ink2);
    let (small, fine) = (f < 24.0, f >= 48.0);
    let white = Ink::Flat(0xFFFF_FFFF);
    let grey = if small { rgb(150, 152, 160) } else { rgb(178, 180, 188) };
    let top = pg.y0 + if small { 3.0 } else { f * 0.13 };
    let bottom = if label.is_some() { pg.y1 - f * 0.22 } else { pg.y1 - if small { 2.0 } else { f * 0.1 } };
    match kind {
        Text => {
            rows(s, c, top, bottom, &TEXT_ROWS, &[grey]);
        }
        RichText => {
            rows(s, c, top, bottom, &RICH_ROWS, &[grey, ink, ink2, rgb(60, 60, 68), rgb(48, 182, 92)]);
        }
        Log => {
            rows(s, c, top, bottom, &LOG_ROWS, &[grey, rgb(120, 136, 164), ink, ink2]);
        }
        WordDoc => {
            let ys = rows(s, c, top, bottom, &WORD_ROWS, &[grey, ink]);
            if ys.len() >= 4 {
                let pad = rnd(f * 0.1);
                let t = if f < 40.0 { 0.5 } else { f * 0.011 };
                let (x, w) = (pg.x0 + pad, rnd((pg.x1 - pg.x0 - 2.0 * pad) * 0.32));
                let (y0, y1) = (ys[1] - t, ys[3] + t);
                fill(s, rr(x, y0, w, y1 - y0, if f < 40.0 { 0.0 } else { f * 0.015 }), Ink::Lin(ink, ink2, (x, y0), (x + w, y1)));
            }
        }
        Pdf => {
            let bh = if label.is_some() { f * 0.17 } else { rnd(f * 0.2).max(3.0) };
            let by = if label.is_some() { pg.y1 - f * 0.08 - bh } else { rnd(pg.y1 - f * 0.12 - bh) };
            rows(s, c, top, by - if small { 1.0 } else { f * 0.06 }, &TEXT_ROWS, &[grey]);
            let (bx0, bx1) = (pg.x0 + rnd(f * 0.06), pg.x1 - rnd(f * 0.06));
            let shape = rr(bx0, by, bx1 - bx0, bh, if small { 0.5 } else { f * 0.025 });
            c.panel(s, shape, Ink::Lin(ink, ink2, (0.0, by), (0.0, by + bh)), dk(ink2, 60));
            if let Some(l) = label {
                let fs = fit(Face::Bold, f * 0.135, l, bx1 - bx0 - f * 0.08);
                text(s, l, Face::Bold, fs, (bx0 + bx1) / 2.0, by + bh / 2.0, white);
            }
        }
        Code => {
            let pal = [rgb(150, 158, 176), rgb(255, 112, 160), rgb(102, 182, 255), rgb(132, 222, 140), rgb(255, 214, 102)];
            let mut from = top;
            if fine {
                let (y, h, w, lw) = (top + f * 0.01, c.m * 0.17, f * 0.09, f * 0.032);
                let x = c.cx;
                let mut sh = poly_stroke(&[(x - w * 0.95, y), (x - w * 1.75, y + h / 2.0), (x - w * 0.95, y + h)], lw);
                sh.extend(poly_stroke(&[(x + w * 0.95, y), (x + w * 1.75, y + h / 2.0), (x + w * 0.95, y + h)], lw));
                sh.push(capsule((x + w * 0.35, y - h * 0.02), (x - w * 0.35, y + h * 1.02), lw));
                draw(s, &sh, &[], Ink::Lin(pal[2], pal[1], (x - w * 2.0, 0.0), (x + w * 2.0, 0.0)));
                from = y + h + f * 0.08;
            }
            rows(s, c, from, bottom, &CODE_ROWS, &pal);
        }
        Script => {
            let lw = c.w(0.11, 1.5);
            let mut sh = poly_stroke(&c.pts(&[(-0.38, -0.28), (-0.06, 0.0), (-0.38, 0.28)]), lw);
            sh.push(c.cap((0.06, 0.3), (0.4, 0.3), lw));
            draw(s, &sh, &[], c.down(ink, ink2));
        }
        Markdown => {
            c.panel(s, c.rr(-0.5, -0.32, 1.0, 0.64, 0.1), c.down(ink, ink2), dk(ink2, 80));
            let lw = c.w(0.085, 1.0);
            let mut sh = poly_stroke(&c.pts(&[(-0.33, 0.16), (-0.33, -0.15), (-0.19, 0.01), (-0.05, -0.15), (-0.05, 0.16)]), lw);
            sh.push(c.cap((0.2, -0.16), (0.2, 0.02), lw));
            sh.push(c.pts(&[(0.06, -0.01), (0.34, -0.01), (0.2, 0.17)]));
            draw(s, &sh, &[], white);
        }
        Web => {
            let (r, lw) = (0.44 * c.m, c.w(0.035, 0.8));
            fill(s, circ(c.cx, c.cy, r), c.lin(ink, ink2, (-0.3, -0.4), (0.3, 0.4)));
            c.layer(s, circ(c.cx, c.cy, r - 0.3), |l| {
                let mut sh = vec![c.cap((-0.5, 0.0), (0.5, 0.0), lw), c.cap((0.0, -0.5), (0.0, 0.5), lw)];
                if f >= 28.0 {
                    sh.push(c.cap((-0.5, -0.22), (0.5, -0.22), lw));
                    sh.push(c.cap((-0.5, 0.22), (0.5, 0.22), lw));
                }
                let ink = Ink::Flat(rgba(255, 255, 255, 220));
                draw(l, &sh, &[], ink);
                let rx = 0.2 * c.m;
                draw(l, &[ellipse(c.cx, c.cy, rx + lw / 2.0, r + lw, 0.0)], &[ellipse(c.cx, c.cy, rx - lw / 2.0, r + lw, 0.0)], ink);
            });
            if f >= 24.0 {
                c.edge(s, &[circ(c.cx, c.cy, r)], with_alpha(dk(ink2, 60), 160));
            }
        }
        Data => {
            text(s, "{ }", Face::Bold, c.m * 0.86, c.cx, c.cy - c.m * 0.02, c.down(ink, ink2));
        }
        Database => {
            let (w, ry, t, b) = (0.36, 0.12, -0.36, 0.36);
            let mut body = c.pts(&[(w, t), (-w, t)]);
            body.extend((0..=24).map(|i| c.p(-w * cos(PI * i as f32 / 24.0), b + ry * sin(PI * i as f32 / 24.0))));
            fill(s, body, c.lin(ink, ink2, (-w, 0.0), (w, 0.0)));
            let (tx, ty) = c.p(0.0, t);
            fill(s, ellipse(tx, ty, w * c.m, ry * c.m, 0.0), c.lin(rgb(206, 204, 255), ink, (0.0, t - ry), (0.0, t + ry)));
            if f >= 24.0 {
                for yy in [-0.12, 0.12] {
                    let arc: Vec<P> = (0..=16).map(|i| c.p(w * cos(PI * i as f32 / 16.0), yy + ry * sin(PI * i as f32 / 16.0))).collect();
                    draw(s, &poly_stroke(&arc, c.w(0.03, 0.8)), &[], Ink::Flat(rgba(255, 255, 255, 150)));
                }
            }
        }
        Spreadsheet => {
            let frame = c.rr(-0.46, -0.4, 0.92, 0.8, 0.08);
            let (x0, y0) = c.p(-0.46, -0.4);
            let (x1, y1) = c.p(0.46, 0.4);
            let (x0, y0, x1, y1) = (c.sn(x0), c.sn(y0), c.sn(x1), c.sn(y1));
            let lw = if f < 40.0 { 1.0 } else { f * 0.012 };
            let hy = c.sn(y0 + (y1 - y0) * 0.27);
            let cw = c.sn(x0 + (x1 - x0) * 0.3);
            c.layer(s, frame.clone(), |l| {
                l.fill(l.bounds(), 0xFFFF_FFFF);
                fill(l, vec![(x0, y0), (x1, y0), (x1, hy), (x0, hy)], Ink::Lin(ink, ink2, (0.0, y0), (0.0, hy)));
                fill(l, vec![(x0, hy), (cw, hy), (cw, y1), (x0, y1)], Ink::Flat(rgb(222, 244, 228)));
                let gl = Ink::Flat(rgb(170, 214, 184));
                let cols: &[f32] = if small { &[0.65] } else { &[0.3, 0.65] };
                for &u in cols {
                    let x = c.sn(x0 + (x1 - x0) * u);
                    fill(l, vec![(x - lw / 2.0, hy), (x + lw / 2.0, hy), (x + lw / 2.0, y1), (x - lw / 2.0, y1)], gl);
                }
                let n = if small { 2 } else { 3 };
                for j in 1..n {
                    let y = c.sn(hy + (y1 - hy) * j as f32 / n as f32);
                    fill(l, vec![(x0, y - lw / 2.0), (x1, y - lw / 2.0), (x1, y + lw / 2.0), (x0, y + lw / 2.0)], gl);
                }
            });
            c.edge(s, &[frame], if small { with_alpha(ink2, 170) } else { dk(ink2, 30) });
        }
        Presentation => {
            let (y, h) = if fine { (-0.4, 0.6) } else { (-0.32, 0.64) };
            if fine {
                let lw = c.w(0.05, 1.0);
                let legs = [c.cap((0.0, 0.1), (-0.2, 0.44), lw), c.cap((0.0, 0.1), (0.2, 0.44), lw), c.cap((0.0, 0.1), (0.0, 0.4), lw)];
                draw(s, &legs, &[], Ink::Flat(rgb(150, 150, 158)));
            }
            c.panel(s, c.rr(-0.5, y, 1.0, h, 0.08), c.lin(ink, ink2, (0.0, y), (0.0, y + h)), dk(ink2, 50));
            if f >= 24.0 {
                let wh = Ink::Flat(rgba(255, 255, 255, 240));
                draw(s, &[c.cap((-0.36, y + 0.13), (0.04, y + 0.13), c.w(0.06, 1.0))], &[], wh);
                for (i, bh) in [0.16, 0.26, 0.36].iter().enumerate() {
                    fill(s, c.rr(0.06 + i as f32 * 0.12, y + h - 0.1 - bh, 0.08, *bh, 0.015), wh);
                }
                if fine {
                    let tl = c.w(0.035, 1.0);
                    let lines: Vec<Vec<P>> = [(0.27, 0.26), (0.36, 0.2), (0.45, 0.24)].map(|(dy, len)| c.cap((-0.36, y + dy), (-0.36 + len, y + dy), tl)).to_vec();
                    draw(s, &lines, &[], Ink::Flat(rgba(255, 255, 255, 190)));
                }
            }
        }
        Image => {
            let frame = c.rr(-0.48, -0.38, 0.96, 0.76, 0.08);
            c.layer(s, frame.clone(), |l| {
                fill(l, band(l.w as f32, 0.0, l.h as f32), c.down(ink, ink2));
                fill(l, c.circ(0.22, -0.14, 0.1), Ink::Flat(rgb(255, 216, 76)));
                fill(l, c.pts(&[(-0.6, 0.45), (-0.14, -0.06), (0.18, 0.26), (0.3, 0.45)]), c.lin(rgb(112, 200, 110), rgb(70, 160, 80), (0.0, -0.06), (0.0, 0.4)));
                fill(l, c.pts(&[(-0.1, 0.45), (0.22, 0.06), (0.6, 0.36), (0.6, 0.45)]), c.lin(rgb(70, 170, 84), rgb(40, 130, 60), (0.0, 0.06), (0.0, 0.4)));
            });
            if f >= 24.0 {
                c.edge(s, &[frame], rgba(0, 0, 0, 50));
            }
        }
        Vector => {
            let (a, h1, h2, b) = ((-0.38, 0.26), (-0.1, -0.42), (0.1, 0.42), (0.38, -0.26));
            let curve: Vec<P> = (0..=24)
                .map(|i| {
                    let t = i as f32 / 24.0;
                    let u = 1.0 - t;
                    let (k0, k1, k2, k3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    c.p(k0 * a.0 + k1 * h1.0 + k2 * h2.0 + k3 * b.0, k0 * a.1 + k1 * h1.1 + k2 * h2.1 + k3 * b.1)
                })
                .collect();
            if fine {
                let hl = c.w(0.02, 1.0);
                draw(s, &[c.cap(a, h1, hl), c.cap(b, h2, hl)], &[], Ink::Flat(rgb(150, 150, 160)));
                draw(s, &[c.circ(h1.0, h1.1, 0.05), c.circ(h2.0, h2.1, 0.05)], &[], Ink::Flat(rgb(120, 120, 130)));
            }
            draw(s, &poly_stroke(&curve, c.w(0.09, 1.6)), &[], c.lin(ink, ink2, a, b));
            let q = if f < 40.0 { 0.2 } else { 0.15 };
            for p in [a, b] {
                let sq = c.rr(p.0 - q / 2.0, p.1 - q / 2.0, q, q, 0.02);
                if f < 40.0 {
                    fill(s, sq, Ink::Flat(ink2));
                } else {
                    fill(s, sq.clone(), white);
                    c.edge(s, &[sq], ink2);
                }
            }
        }
        Audio => {
            let (rot, rx, ry, sw, bt) = (-0.38, 0.155, 0.115, 0.075, 0.14);
            let heads = [((-0.2, 0.3), -0.24), ((0.26, 0.2), -0.36)];
            let sx = |h: P| h.0 + rx * 0.86;
            let mut sh = Vec::new();
            for (h, t) in heads {
                let (x, y) = c.p(h.0, h.1);
                sh.push(ellipse(x, y, rx * c.m, ry * c.m, rot));
                sh.push(c.pts(&[(sx(h) - sw, t), (sx(h), t), (sx(h), h.1 - 0.02), (sx(h) - sw, h.1)]));
            }
            let ((h1, t1), (h2, t2)) = (heads[0], heads[1]);
            sh.push(c.pts(&[(sx(h1) - sw, t1 - bt * 0.5), (sx(h2), t2 - bt * 0.5), (sx(h2), t2 + bt * 0.5), (sx(h1) - sw, t1 + bt * 0.5)]));
            draw(s, &sh, &[], c.lin(ink, ink2, (-0.3, -0.4), (0.3, 0.4)));
        }
        Video => {
            c.panel(s, c.rr(-0.5, -0.36, 1.0, 0.72, 0.09), c.down(ink, ink2), rgb(10, 10, 12));
            if f >= 24.0 {
                let n = if fine { 7 } else { 5 };
                let holes: Vec<Vec<P>> = (0..2 * n).map(|i| c.rr(-0.545 + ((i % n) as f32 + 0.5) / n as f32, if i < n { -0.3 } else { 0.215 }, 0.09, 0.085, 0.02)).collect();
                draw(s, &holes, &[], Ink::Flat(rgba(255, 255, 255, 190)));
            }
            let t = if small { 0.17 } else { 0.13 };
            fill(s, c.pts(&[(-t * 0.8, -t), (t * 1.2, 0.0), (-t * 0.8, t)]), white);
        }
        Archive => {
            let lo = f < 40.0;
            let cx = rnd(c.cx);
            let (th, tw) = if lo { (1.0, 1.0) } else { (f * 0.024, f * 0.055) };
            let end = rnd(pg.y0 + (bottom - pg.y0) * if label.is_some() { 0.68 } else { 0.62 });
            let mut y = pg.y0 + pg.k;
            let mut left = true;
            while y + th <= end {
                let tooth = if lo {
                    rr(if left { cx - 1.0 } else { cx }, y, 1.0, th, 0.0)
                } else if left {
                    rr(cx - tw, y + th * 0.1, tw + th * 0.3, th * 0.8, th * 0.3)
                } else {
                    rr(cx - th * 0.3, y + th * 0.1, tw + th * 0.3, th * 0.8, th * 0.3)
                };
                fill(s, tooth, Ink::Lin(ink, ink2, (0.0, y), (0.0, y + th)));
                y += th;
                left = !left;
            }
            let (sw, sh) = if small { (2.0, 4.0) } else if lo { (rnd(f * 0.13), rnd(f * 0.17)) } else { (f * 0.12, f * 0.2) };
            let x = if lo { cx - floor(sw / 2.0) } else { cx - sw / 2.0 };
            let body = rr(x, end, sw, sh, if lo { 0.5 } else { f * 0.025 });
            c.panel(s, body, Ink::Lin(rgb(206, 206, 212), rgb(120, 120, 128), (0.0, end), (0.0, end + sh)), rgb(96, 96, 104));
            if f >= 24.0 {
                let hw = sw * 0.42;
                fill(s, rr(cx - hw / 2.0, end + sh * 0.55, hw, sh * 0.3, hw * 0.5), Ink::Flat(rgb(84, 84, 92)));
            }
        }
        DiskImage => {
            let body = [c.rr(-0.48, -0.24, 0.96, 0.48, 0.1)];
            let (y0, y1) = (c.p(0.0, -0.24).1, c.p(0.0, 0.24).1);
            let by = c.sn(c.p(0.0, 0.07).1);
            c.layer(s, body[0].clone(), |l| {
                fill(l, band(l.w as f32, y0 - 1.0, y1 + 1.0), Ink::Lin(ink, ink2, (0.0, y0), (0.0, y1)));
                fill(l, band(l.w as f32, by, y1 + 1.0), Ink::Lin(rgb(150, 152, 162), rgb(106, 108, 118), (0.0, by), (0.0, y1)));
            });
            if f >= 24.0 {
                minus(s, &body, &shift(&body, 0.0, (f / 96.0).max(0.6)), rgba(255, 255, 255, 220));
                let (lx, ly) = c.p(0.34, -0.08);
                fill(s, circ(lx, ly, c.w(0.04, 0.9)), Ink::Flat(rgb(52, 199, 89)));
            }
            c.edge(s, &body, rgba(0, 0, 0, if small { 120 } else { 80 }));
        }
        Package => {
            let (t, r, b, l, dh) = ((0.0, -0.44), (0.44, -0.22), (0.0, 0.0), (-0.44, -0.22), 0.46);
            let lo = |p: P| (p.0, p.1 + dh);
            fill(s, c.pts(&[l, b, lo(b), lo(l)]), c.lin(rgb(214, 166, 104), rgb(190, 140, 82), l, lo(b)));
            fill(s, c.pts(&[b, r, lo(r), lo(b)]), c.lin(rgb(184, 132, 74), rgb(156, 106, 56), b, lo(r)));
            fill(s, c.pts(&[t, r, b, l]), c.lin(rgb(240, 208, 156), rgb(222, 180, 122), t, b));
            if f >= 24.0 {
                let (d, m1, m2) = ((0.062, 0.031), (-0.22, -0.11), (0.22, -0.33));
                let (p, q) = ((m1.0 - d.0, m1.1 - d.1), (m1.0 + d.0, m1.1 + d.1));
                fill(s, c.pts(&[p, (m2.0 - d.0, m2.1 - d.1), (m2.0 + d.0, m2.1 + d.1), q]), Ink::Flat(rgba(255, 246, 228, 150)));
                fill(s, c.pts(&[p, q, (q.0, q.1 + dh * 0.62), (p.0, p.1 + dh * 0.62)]), Ink::Flat(rgba(255, 240, 214, 110)));
                let lw = c.w(0.012, 0.6);
                draw(s, &[c.cap(l, b, lw), c.cap(b, r, lw)], &[], Ink::Flat(rgba(255, 236, 200, 140)));
                draw(s, &[c.cap(b, lo(b), lw)], &[], Ink::Flat(rgba(255, 230, 190, 90)));
            }
        }
        App => {
            c.panel(s, c.rr(-0.44, -0.44, 0.88, 0.88, 0.2), c.down(ink, ink2), dk(ink2, 50));
            let (q, g) = (0.25, 0.08);
            for i in 0..4 {
                let (x, y) = (-q - g / 2.0 + (i % 2) as f32 * (q + g), -q - g / 2.0 + (i / 2) as f32 * (q + g));
                fill(s, c.rr(x, y, q, q, 0.07), Ink::Flat(rgba(255, 255, 255, if i == 3 { 170 } else { 245 })));
            }
        }
        Executable => {
            c.panel(s, c.rr(-0.47, -0.44, 0.94, 0.88, 0.1), c.down(ink, ink2), rgb(0, 0, 0));
            let green = rgb(64, 220, 96);
            let (x, y) = c.p(-0.33, -0.18);
            if f >= 96.0 {
                let fs = c.m * 0.25;
                text(s, "exec", Face::MonoBold, fs, x + text_width(Face::MonoBold, fs, "exec") / 2.0, y, Ink::Flat(green));
                fill(s, rr(x, c.p(0.0, 0.06).1 - c.m * 0.07, c.m * 0.1, c.m * 0.15, 0.0), Ink::Flat(with_alpha(green, 220)));
            } else if f >= 40.0 {
                let lw = c.w(0.09, 1.5);
                draw(s, &[c.cap((-0.3, -0.2), (0.14, -0.2), lw)], &[], Ink::Flat(green));
                fill(s, c.rr(-0.34, 0.0, 0.09, 0.14, 0.0), Ink::Flat(with_alpha(green, 220)));
            } else {
                let (x, y, u) = (rnd(x) as i32, floor(c.p(0.0, -0.2).1) as i32, if small { 1 } else { 2 });
                s.fill(Rect::new(x, y, rnd(c.m * 0.42) as i32, 1), green);
                s.fill(Rect::new(x, y + 2, 1, u), green);
            }
        }
        Font => {
            let (t, k) = if small { ("A", 1.15) } else { ("Aa", 0.86) };
            text(s, t, Face::Bold, c.m * k, c.cx, c.cy, c.down(rgb(70, 70, 76), ink2));
        }
        Config => {
            let (ro, ri, n) = (0.42, 0.31, 8);
            let step = 2.0 * PI / n as f32;
            let gear: Vec<P> = (0..n)
                .flat_map(|i| [(ri, -0.3), (ro, -0.17), (ro, 0.17), (ri, 0.3)].map(|(r, o)| c.p(r * cos((i as f32 + o) * step), r * sin((i as f32 + o) * step))))
                .collect();
            draw(s, &[gear], &[c.circ(0.0, 0.0, 0.14)], c.lin(ink, ink2, (-0.3, -0.4), (0.3, 0.4)));
            if f >= 24.0 {
                let lw = c.w(0.03, 0.8) / c.m;
                draw(s, &[c.circ(0.0, 0.0, 0.22 + lw / 2.0)], &[c.circ(0.0, 0.0, 0.22 - lw / 2.0)], Ink::Flat(rgba(255, 255, 255, 90)));
            }
        }
        Key => {
            let rot = 0.78;
            let tf = |v: Vec<P>| -> Vec<P> { v.iter().map(|&(x, y)| c.p(x * cos(rot) - y * sin(rot), x * sin(rot) + y * cos(rot))).collect() };
            let ring = |x: f32, r: f32| -> Vec<P> { (0..40).map(|i| (x + r * cos(PI * i as f32 / 20.0), r * sin(PI * i as f32 / 20.0))).collect() };
            let bar = |x0: f32, y0: f32, x1: f32, y1: f32| vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
            let parts = [ring(-0.25, 0.2), bar(-0.1, -0.055, 0.46, 0.055), bar(0.24, 0.0, 0.31, 0.17), bar(0.36, 0.0, 0.46, 0.21)].map(tf);
            let holes = if small { vec![] } else { vec![tf(ring(-0.32, 0.075))] };
            draw(s, &parts, &holes, c.lin(ink, ink2, (-0.3, -0.3), (0.3, 0.3)));
        }
        Calendar => {
            let tile = c.rr(-0.42, -0.42, 0.84, 0.84, 0.13);
            let hy = c.sn(c.p(0.0, -0.13).1);
            c.layer(s, tile.clone(), |l| {
                l.fill(l.bounds(), 0xFFFF_FFFF);
                fill(l, band(l.w as f32, -1.0, hy), Ink::Lin(ink, ink2, (0.0, c.p(0.0, -0.42).1), (0.0, hy)));
            });
            c.edge(s, &[tile], rgba(0, 0, 0, if small { 90 } else { 60 }));
            if fine {
                text(s, "17", Face::Bold, c.m * 0.42, c.cx, (hy + c.p(0.0, 0.42).1) / 2.0, Ink::Flat(rgb(44, 44, 48)));
            } else if !small {
                let dots: Vec<Vec<P>> = (0..6).map(|i| c.circ(-0.22 + (i % 3) as f32 * 0.22, 0.05 + (i / 3) as f32 * 0.2, 0.055)).collect();
                draw(s, &dots, &[], Ink::Flat(rgb(150, 150, 158)));
            }
        }
        Contact => {
            let disc = c.circ(0.0, 0.0, 0.44);
            fill(s, disc.clone(), c.down(ink, ink2));
            c.layer(s, circ(c.cx, c.cy, 0.44 * c.m - 0.2), |l| {
                let (bx, by) = c.p(0.0, 0.4);
                draw(l, &[c.circ(0.0, -0.11, 0.16), ellipse(bx, by, 0.31 * c.m, 0.24 * c.m, 0.0)], &[], Ink::Flat(rgba(255, 255, 255, 245)));
            });
            if f >= 24.0 {
                c.edge(s, &[disc], with_alpha(dk(ink2, 40), 150));
            }
        }
        Email => {
            let env = c.rr(-0.48, -0.32, 0.96, 0.64, 0.08);
            c.panel(s, env.clone(), c.down(ink, ink2), dk(ink2, 50));
            let lw = c.w(0.05, 1.0);
            let (a, m, b) = (c.p(-0.44, -0.27), c.p(0.0, 0.06), c.p(0.44, -0.27));
            c.layer(s, env, |l| {
                fill(l, vec![(a.0 - lw, a.1 - lw * 3.0), (b.0 + lw, b.1 - lw * 3.0), b, m, a], Ink::Flat(rgba(255, 255, 255, 40)));
                draw(l, &poly_stroke(&[a, m, b], lw), &[], Ink::Flat(rgba(255, 255, 255, 235)));
                if f >= 40.0 {
                    draw(l, &[c.cap((-0.44, 0.28), (-0.12, 0.0), lw * 0.6), c.cap((0.44, 0.28), (0.12, 0.0), lw * 0.6)], &[], Ink::Flat(rgba(255, 255, 255, 110)));
                }
            });
        }
        Grapher => {
            let lw = c.w(0.025, 1.0);
            if fine {
                let grid: Vec<Vec<P>> = (-2..=2).flat_map(|i| {
                    let v = i as f32 * 0.2;
                    [c.cap((-0.46, v), (0.46, v), lw * 0.6), c.cap((v, -0.42), (v, 0.42), lw * 0.6)]
                }).collect();
                draw(s, &grid, &[], Ink::Flat(rgb(228, 230, 236)));
                let para: Vec<P> = (0..=20).map(|i| { let x = -0.36 + 0.036 * i as f32; c.p(x, 0.36 - 2.2 * x * x) }).collect();
                draw(s, &[c.cap((-0.48, 0.0), (0.48, 0.0), lw), c.cap((0.0, -0.44), (0.0, 0.44), lw)], &[], Ink::Flat(rgb(150, 150, 160)));
                draw(s, &poly_stroke(&para, c.w(0.05, 1.0)), &[], Ink::Flat(rgb(255, 149, 0)));
            } else if !small {
                draw(s, &[c.cap((-0.48, 0.0), (0.48, 0.0), lw), c.cap((0.0, -0.44), (0.0, 0.44), lw)], &[], Ink::Flat(rgb(150, 150, 160)));
            }
            let sine: Vec<P> = (0..=40).map(|i| { let x = -0.44 + 0.022 * i as f32; c.p(x, -0.3 * sin(x * 2.2 * PI)) }).collect();
            draw(s, &poly_stroke(&sine, c.w(0.075, 1.3)), &[], c.lin(ink, ink2, (-0.4, 0.0), (0.4, 0.0)));
        }
        Generic => {}
    }
}

pub fn kind_icon(size: i32, kind: FileKind, label: Option<&str>) -> Surface {
    let f = size as f32;
    let mut s = Surface::new(size, size, 0);
    let pg = Page::new(f);
    let (ink, ink2, lab) = look(kind);
    sheet(&mut s, &pg, f, kind == Code);
    let label = match label {
        Some(l) if !l.is_empty() && f >= 40.0 => Some(l.to_ascii_uppercase()),
        _ if kind == Pdf && f >= 40.0 => Some(String::from("PDF")),
        _ => None,
    };
    let has = label.is_some();
    let c = Ctx { f, cx: f * 0.5, cy: f * if has { 0.485 } else { 0.535 }, m: f * if has { 0.42 } else { 0.5 }, ink, ink2, pg };
    motif(&mut s, &c, kind, label.as_deref());
    if let Some(l) = &label
        && kind != Pdf
    {
        let fs = fit(Face::Bold, f * 0.13, l, pg.x1 - pg.x0 - f * 0.12);
        text(&mut s, l, Face::Bold, fs, f * 0.5, pg.y1 - f * 0.115, Ink::Flat(lab));
    }
    s
}
