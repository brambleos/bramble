use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::fs::{FileSystem, Ino};
use crate::sync::SpinLock;

pub const MAX_W: u32 = 4096;
pub const MAX_H: u32 = 2160;
pub const HD: (u32, u32) = (1920, 1080);
const UHD: (u32, u32) = (3840, 2160);
pub const HIDPI_WIDTH: u32 = 3000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    Auto,
    Native,
    Size(u32, u32),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    Edid,
    CommandLine,
    Firmware,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Edid => "from EDID",
            Source::CommandLine => "from the firmware's video= mode",
            Source::Firmware => "from the firmware's display size",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    pub hz: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub choice: Choice,
    pub edid: Result<Mode, &'static str>,
    pub video: Option<Mode>,
    pub firmware: Option<(u32, u32)>,
    pub native: Option<(Mode, Source)>,
    pub target: (u32, u32),
    pub capped: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub plan: Plan,
    pub got: (u32, u32),
    pub output: Option<(u32, u32)>,
    pub why: Option<&'static str>,
    pub tried: [Option<Tried>; 3],
}

pub type Tried = ((u32, u32), (u32, u32));

static REPORT: SpinLock<Option<Report>> = SpinLock::new(None);

pub fn init(r: Option<Report>) {
    *REPORT.lock() = r;
}

pub fn report() -> Option<Report> {
    *REPORT.lock()
}

pub fn default_scale(w: u32, h: u32) -> f32 {
    if w >= HIDPI_WIDTH { 2.0 } else { (h as f32 / 864.0).clamp(1.0, 2.5) }
}

fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0).filter(|w| !w.is_empty())
}

fn number(s: &[u8]) -> Option<(u32, &[u8])> {
    let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
    if n == 0 || n > 6 {
        return None;
    }
    let v = s[..n].iter().fold(0u32, |a, &c| a * 10 + (c - b'0') as u32);
    Some((v, &s[n..]))
}

fn size(s: &[u8]) -> Option<(u32, u32, &[u8])> {
    let (w, rest) = number(s)?;
    let rest = rest.strip_prefix(b"x")?;
    let (h, rest) = number(rest)?;
    (w >= 320 && h >= 200).then_some((w, h, rest))
}

pub fn parse_choice(line: &[u8]) -> Choice {
    let mut c = Choice::Auto;
    for w in words(line) {
        let Some(v) = w.strip_prefix(b"display=") else { continue };
        c = match v {
            b"native" => Choice::Native,
            b"auto" => Choice::Auto,
            b"1080p" | b"hd" => Choice::Size(HD.0, HD.1),
            b"720p" => Choice::Size(1280, 720),
            _ => match size(v) {
                Some((w, h, b"")) => Choice::Size(w, h),
                _ => c,
            },
        };
    }
    c
}

pub fn parse_video(line: &[u8]) -> Option<Mode> {
    let mut best: Option<Mode> = None;
    for w in words(line) {
        let Some(v) = w.strip_prefix(b"video=") else { continue };
        let v = match v.iter().position(|&c| c == b':') {
            Some(i) => &v[i + 1..],
            None => v,
        };
        let Some((w, h, rest)) = size(v) else { continue };
        let rest = rest.strip_prefix(b"M").unwrap_or(rest);
        let rest = rest.strip_prefix(b"R").unwrap_or(rest);
        let hz = rest.strip_prefix(b"@").and_then(number).map_or(0, |(hz, _)| hz);
        let m = Mode { w, h, hz };
        if best.is_none_or(|b| w * h > b.w * b.h) {
            best = Some(m);
        }
    }
    best
}

fn checksum_ok(b: &[u8; 128]) -> bool {
    b.iter().fold(0u8, |a, &v| a.wrapping_add(v)) == 0
}

fn timing(d: &[u8]) -> Option<Mode> {
    let clock = u16::from_le_bytes([d[0], d[1]]) as u64 * 10_000;
    if clock == 0 || d[17] & 0x80 != 0 {
        return None;
    }
    let w = d[2] as u32 | ((d[4] as u32 & 0xF0) << 4);
    let hb = d[3] as u32 | ((d[4] as u32 & 0x0F) << 8);
    let h = d[5] as u32 | ((d[7] as u32 & 0xF0) << 4);
    let vb = d[6] as u32 | ((d[7] as u32 & 0x0F) << 8);
    if w < 320 || h < 200 {
        return None;
    }
    let total = (w + hb) as u64 * (h + vb) as u64;
    let hz = (clock + total / 2).checked_div(total).unwrap_or(0) as u32;
    Some(Mode { w, h, hz })
}

pub fn preferred(base: &[u8; 128]) -> Option<Mode> {
    timing(&base[54..72])
}

fn vic(v: u8) -> Option<Mode> {
    let m = |w, h, hz| Some(Mode { w, h, hz });
    match v {
        16 => m(1920, 1080, 60),
        31 => m(1920, 1080, 50),
        63 => m(1920, 1080, 120),
        64 => m(1920, 1080, 100),
        93 | 103 => m(3840, 2160, 24),
        94 | 104 => m(3840, 2160, 25),
        95 | 105 => m(3840, 2160, 30),
        96 | 106 => m(3840, 2160, 50),
        97 | 107 => m(3840, 2160, 60),
        98 => m(4096, 2160, 24),
        99 => m(4096, 2160, 25),
        100 => m(4096, 2160, 30),
        101 => m(4096, 2160, 50),
        102 => m(4096, 2160, 60),
        _ => None,
    }
}

fn better(a: Option<Mode>, b: Mode) -> Option<Mode> {
    match a {
        Some(a) if a.w * a.h > b.w * b.h || (a.w * a.h == b.w * b.h && a.hz >= b.hz) => Some(a),
        _ => Some(b),
    }
}

pub fn parse_edid(blocks: &[[u8; 128]]) -> Result<Mode, &'static str> {
    let base = blocks.first().ok_or("no EDID block")?;
    if base[..8] != [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0] {
        return Err("the EDID header is wrong");
    }
    if !checksum_ok(base) {
        return Err("the EDID checksum is wrong");
    }
    let preferred = timing(&base[54..72]);
    let mut best = preferred;
    for d in (54..126).step_by(18) {
        if let Some(m) = timing(&base[d..d + 18]) {
            best = better(best, m);
        }
    }
    for b in blocks.iter().skip(1).filter(|b| b[0] == 0x02 && checksum_ok(b)) {
        let dtds = (b[2] as usize).clamp(4, 127);
        let mut at = 4;
        while at < dtds {
            let tag = b[at] >> 5;
            let len = (b[at] & 0x1F) as usize;
            if tag == 2 {
                for &svd in b.get(at + 1..(at + 1 + len).min(dtds)).unwrap_or(&[]) {
                    let v = if (129..=192).contains(&svd) { svd & 0x7F } else { svd };
                    if let Some(m) = vic(v) {
                        best = better(best, m);
                    }
                }
            }
            at += 1 + len;
        }
        let mut d = dtds;
        while d + 18 <= 127 {
            if let Some(m) = timing(&b[d..d + 18]) {
                best = better(best, m);
            }
            d += 18;
        }
    }
    best.ok_or("the EDID lists no usable mode")
}

#[cfg(not(feature = "virt"))]
fn read_edid() -> Result<Mode, &'static str> {
    let mut blocks = [[0u8; 128]; 4];
    let mut n = 0;
    for i in 0..4u32 {
        let mut request = crate::mailbox::Request::new();
        let at = request.tag(crate::mailbox::TAG_GET_EDID_BLOCK, &[i], 34);
        if request.send().is_err() {
            if i == 0 {
                return Err("the firmware rejected the EDID request");
            }
            break;
        }
        let (Some(block), Some(status)) = (request.value(at, 0), request.value(at, 1)) else {
            if i == 0 {
                return Err("the firmware does not answer the EDID tag");
            }
            break;
        };
        if block != i || status != 0 {
            if i == 0 {
                return Err("the firmware has no EDID for the screen");
            }
            break;
        }
        for (k, chunk) in blocks[n].as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *chunk = request.value(at, 2 + k).unwrap_or(0).to_le_bytes();
        }
        n += 1;
        if i as usize >= blocks[0][126] as usize {
            break;
        }
    }
    parse_edid(&blocks[..n])
}

#[cfg(feature = "virt")]
fn read_edid() -> Result<Mode, &'static str> {
    Err("QEMU virt has no firmware")
}

#[cfg(not(feature = "virt"))]
fn command_line(out: &mut [u8]) -> usize {
    let mut buf = crate::mailbox::LineBuf::new();
    crate::mailbox::command_line_in(&mut buf, out).unwrap_or(0)
}

#[cfg(feature = "virt")]
fn command_line(_out: &mut [u8]) -> usize {
    0
}

const COMPOSITED: bool = cfg!(any(feature = "pi3", feature = "pi5"));

pub fn plan() -> Plan {
    let mut line = [0u8; 2048];
    let n = command_line(&mut line);
    let line = &line[..n];
    let choice = parse_choice(line);
    let video = parse_video(line);
    let edid = read_edid();
    let firmware = crate::mailbox::display_size();
    let native = match (edid, video, firmware) {
        (Ok(m), _, _) => Some((m, Source::Edid)),
        (_, Some(m), _) => Some((m, Source::CommandLine)),
        (_, _, Some((w, h))) => Some((Mode { w, h, hz: 0 }, Source::Firmware)),
        _ => None,
    };
    let (mut target, capped) = target_for(choice, native.map(|(m, _)| (m.w, m.h)));
    if cfg!(feature = "pi5") && matches!(choice, Choice::Auto) && edid.is_err() && video.is_none() && target.0 < UHD.0 {
        target = UHD;
    }
    if cfg!(feature = "pi3")
        && matches!(choice, Choice::Auto)
        && let Some((w, h)) = firmware
    {
        target = (target.0.min(w), target.1.min(h));
    }
    Plan { choice, edid, video, firmware, native, target, capped }
}

fn target_for(choice: Choice, native: Option<(u32, u32)>) -> ((u32, u32), Option<&'static str>) {
    let fit = |(w, h): (u32, u32)| (w.min(MAX_W), h.min(MAX_H));
    match choice {
        Choice::Size(w, h) => (fit((w, h)), None),
        Choice::Native => (fit(native.unwrap_or(HD)), None),
        Choice::Auto => {
            let (w, h) = fit(native.unwrap_or(HD));
            if !COMPOSITED && (w > HD.0 || h > HD.1) {
                ((w.min(HD.0), h.min(HD.1)), Some("this board composites the desktop on the CPU, so Bramble keeps it at 1920x1080; display=native in cmdline.txt lifts that"))
            } else {
                ((w, h), None)
            }
        }
    }
}

const CMDLINE: &str = "cmdline.txt";
const CMDLINE_NEW: &str = "cmdline.txt.new";
const CMDLINE_MAX: u64 = 4096;

fn card<R>(f: impl FnOnce(&mut dyn FileSystem, Ino, bool) -> Result<R, String>) -> Result<R, String> {
    match crate::vfs::with(|v| v.boot_files(f)) {
        Some(Some(r)) => r,
        Some(None) => Err(String::from("there is no card with a FAT boot partition")),
        None => Err(String::from("the file system is busy; try again")),
    }
}

fn read_line(fs: &mut dyn FileSystem, root: Ino) -> Result<Vec<u8>, String> {
    let ino = match fs.lookup(root, CMDLINE) {
        Ok(i) => i,
        Err(crate::vfs::Error::NotFound) => return Ok(Vec::new()),
        Err(e) => return Err(format!("cmdline.txt: {}", e.text())),
    };
    let size = fs.meta(ino).map_err(|e| String::from(e.text()))?.size;
    if size > CMDLINE_MAX {
        return Err(String::from("cmdline.txt is larger than expected"));
    }
    let mut buf = vec![0u8; size as usize];
    let mut done = 0;
    while done < buf.len() {
        let got = fs.read(ino, done as u64, &mut buf[done..]).map_err(|e| String::from(e.text()))?;
        if got == 0 {
            break;
        }
        done += got;
    }
    buf.truncate(done);
    Ok(buf)
}

fn write_line(fs: &mut dyn FileSystem, root: Ino, data: &[u8]) -> Result<(), crate::vfs::Error> {
    let ino = match fs.lookup(root, CMDLINE_NEW) {
        Ok(i) => i,
        Err(crate::vfs::Error::NotFound) => fs.create(root, CMDLINE_NEW, false)?,
        Err(e) => return Err(e),
    };
    fs.truncate(ino, 0)?;
    let mut done = 0;
    while done < data.len() {
        let wrote = fs.write(ino, done as u64, &data[done..])?;
        if wrote == 0 {
            return Err(crate::vfs::Error::NoSpace);
        }
        done += wrote;
    }
    fs.sync()?;
    match fs.remove(root, CMDLINE) {
        Ok(()) | Err(crate::vfs::Error::NotFound) => {}
        Err(e) => return Err(e),
    }
    fs.rename(root, CMDLINE_NEW, root, CMDLINE)?;
    fs.sync()
}

pub fn with_choice(line: &[u8], word: Option<&str>) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for w in words(line).filter(|w| !w.starts_with(b"display=")) {
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(w);
    }
    if let Some(word) = word {
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(word.as_bytes());
    }
    out.push(b'\n');
    out
}

pub fn choose(native: bool) -> Result<(), String> {
    let word = match (native, COMPOSITED) {
        (true, true) => None,
        (true, false) => Some("display=native"),
        (false, _) => Some("display=1080p"),
    };
    card(|fs, root, read_only| {
        if read_only {
            return Err(String::from("the card is read-only"));
        }
        let line = read_line(fs, root)?;
        let next = with_choice(&line, word);
        write_line(fs, root, &next).map_err(|e| format!("cmdline.txt could not be written ({})", e.text()))
    })
}

pub fn text() -> String {
    let mut t = String::new();
    let r = report();
    let native = r.and_then(|r| r.plan.native).map(|(m, _)| (m.w, m.h));
    if let Some(r) = r {
        t.push_str(&format!("screen\t{}\t{}\n", r.got.0, r.got.1));
        if let Some((m, src)) = r.plan.native {
            t.push_str(&format!("native\t{}\t{}\t{}\n", m.w, m.h, src.name()));
        }
        t.push_str(&format!("report\t{}\n", r.line()));
    }
    match card(|fs, root, _| read_line(fs, root)) {
        Ok(line) => {
            let (w, h) = target_for(parse_choice(&line), native).0;
            t.push_str(&format!("next\t{w}\t{h}\n"));
        }
        Err(e) => t.push_str(&format!("card\t{e}\n")),
    }
    t
}

impl Report {
    pub fn line(&self) -> String {
        let (w, h) = self.got;
        let p = &self.plan;
        let what = match (p.native, p.choice) {
            (_, Choice::Size(..)) if self.why.is_none() => String::from("chosen by display= in cmdline.txt"),
            (Some((m, src)), _) if (m.w, m.h) == (w, h) => format!("native, {}", src.name()),
            (Some((m, src)), _) => format!("native is {}x{}, {}", m.w, m.h, src.name()),
            (None, _) => String::from("the screen's native mode is unknown"),
        };
        let mut s = format!("display: {w}x{h} ({what}), interface scale {:.2} by default", default_scale(w, h));
        if let Some(why) = self.why.or(p.capped) {
            s.push_str(&format!("; {why}"));
        }
        if let Err(e) = p.edid {
            s.push_str(&format!("; no EDID: {e}"));
        }
        if self.tried.iter().flatten().count() > 1 || self.tried.iter().flatten().any(|&(asked, got)| asked != got) {
            for &((aw, ah), (gw, gh)) in self.tried.iter().flatten() {
                if gw == 0 {
                    s.push_str(&format!("; asked the firmware for {aw}x{ah}, got no framebuffer"));
                } else {
                    s.push_str(&format!("; asked the firmware for {aw}x{ah}, got {gw}x{gh}"));
                }
            }
        }
        s
    }

    pub fn details(&self) -> String {
        let p = &self.plan;
        let mode = |m: Option<Mode>| m.map_or(String::from("none"), |m| if m.hz > 0 { format!("{}x{} at {} Hz", m.w, m.h, m.hz) } else { format!("{}x{}", m.w, m.h) });
        let size = |s: Option<(u32, u32)>| s.map_or(String::from("unknown"), |(w, h)| format!("{w}x{h}"));
        format!(
            "display setting: {}\nEDID: {}\nfirmware video= mode: {}\nfirmware display size: {}\nasked for: {}x{}\nframebuffer: {}x{}\ndisplay engine output: {}\n",
            match p.choice {
                Choice::Auto => String::from("auto (native where the display engine composites)"),
                Choice::Native => String::from("native"),
                Choice::Size(w, h) => format!("{w}x{h}"),
            },
            match p.edid {
                Ok(m) => mode(Some(m)),
                Err(e) => String::from(e),
            },
            mode(p.video),
            size(p.firmware),
            p.target.0,
            p.target.1,
            self.got.0,
            self.got.1,
            size(self.output),
        )
    }
}
