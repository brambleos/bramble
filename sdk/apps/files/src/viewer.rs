use std::format;
use std::string::{String, ToString};
use std::vec::Vec;

use crate::files::EntryKind;
use crate::ui::Key;
use crate::{M, art, draw_centered, picture, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb};

const MAX_TEXT: usize = 2 << 20;
const MAX_LINES: usize = 50_000;

enum Content {
    Text(Vec<String>),
    Image { full: Surface, fitted: Option<Surface> },
    Loading,
    Failed(String),
}

pub struct Viewer {
    pub name: String,
    pub path: String,
    pub quick: bool,
    content: Content,
    scroll: i32,
    view_h: i32,
    screen: Rect,
    pics: Vec<String>,
}

fn pictures_beside(path: &str) -> Vec<String> {
    let dir = path.rsplit_once('/').map_or("/", |(d, _)| if d.is_empty() { "/" } else { d });
    let mut v: Vec<String> = crate::vfs::with(|fs| {
        let Ok(id) = fs.resolve(crate::vfs::ROOT, dir) else { return Vec::new() };
        fs.children(id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| fs.node(c))
            .filter(|n| !n.is_dir() && picture::is_image(&n.name))
            .map(|n| if dir == "/" { format!("/{}", n.name) } else { format!("{dir}/{}", n.name) })
            .collect()
    })
    .unwrap_or_default();
    v.sort_by_key(|p| p.to_lowercase());
    v
}

impl Viewer {
    pub fn open(path: &str, kind: EntryKind, screen: Rect) -> Self {
        let name = picture::file_name(path).to_string();
        let pics = if kind == EntryKind::Image { pictures_beside(path) } else { Vec::new() };
        let content = match kind {
            EntryKind::Image => image_content(&name, path, screen),
            _ => match picture::read_file(path) {
                Ok(data) => text_or_fail(&name, &data),
                Err(e) => Content::Failed(format!("“{name}” can't be opened because {e}.")),
            },
        };
        let mut v = Viewer { name, path: path.to_string(), quick: false, content, scroll: 0, view_h: 0, screen, pics };
        v.retitle();
        v
    }

    fn retitle(&mut self) {
        let file = picture::file_name(&self.path).to_string();
        self.name = match self.pics.iter().position(|p| *p == self.path) {
            Some(i) if self.pics.len() > 1 => format!("{file} ({} of {})", i + 1, self.pics.len()),
            _ => file,
        };
    }

    pub fn step(&mut self, d: i32) -> bool {
        let n = self.pics.len();
        if n < 2 {
            return false;
        }
        let Some(i) = self.pics.iter().position(|p| *p == self.path) else { return false };
        let j = (i as i32 + d).rem_euclid(n as i32) as usize;
        self.path = self.pics[j].clone();
        let file = picture::file_name(&self.path).to_string();
        self.content = image_content(&file, &self.path, self.screen);
        self.scroll = 0;
        self.retitle();
        println!("files: quick look {}", self.name);
        true
    }

    pub fn loading(&self) -> bool {
        matches!(self.content, Content::Loading)
    }

    pub fn tick(&mut self) -> bool {
        if !self.loading() {
            return false;
        }
        let file = picture::file_name(&self.path).to_string();
        self.content = image_content(&file, &self.path, self.screen);
        !self.loading()
    }

    pub fn image_size(&self) -> Option<(i32, i32)> {
        match &self.content {
            Content::Image { full, .. } => Some((full.w, full.h)),
            _ => None,
        }
    }

    fn line_h(m: &M) -> i32 {
        m.p(16.0)
    }

    fn total_h(&self, m: &M) -> i32 {
        match &self.content {
            Content::Text(lines) => lines.len() as i32 * Self::line_h(m) + m.p(16.0),
            _ => 0,
        }
    }

    pub fn wheel(&mut self, m: &M, d: i32) -> bool {
        let max = (self.total_h(m) - self.view_h).max(0);
        let next = (self.scroll - d * Self::line_h(m) * 3).clamp(0, max);
        if next != self.scroll {
            self.scroll = next;
            return true;
        }
        false
    }

    pub fn key(&mut self, m: &M, k: Key) -> bool {
        if matches!(self.content, Content::Image { .. }) || !self.pics.is_empty() {
            match k {
                Key::Right | Key::Down => return self.step(1),
                Key::Left | Key::Up => return self.step(-1),
                _ => {}
            }
        }
        let page = (self.view_h - Self::line_h(m) * 2).max(Self::line_h(m));
        let before = self.scroll;
        let max = (self.total_h(m) - self.view_h).max(0);
        self.scroll = match k {
            Key::Up => self.scroll - Self::line_h(m),
            Key::Down => self.scroll + Self::line_h(m),
            Key::PageUp => self.scroll - page,
            Key::PageDown | Key::Char(' ') => self.scroll + page,
            Key::Home => 0,
            Key::End => max,
            _ => return false,
        }
        .clamp(0, max);
        self.scroll != before
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M) {
        let b = s.bounds();
        let area = b;
        self.view_h = area.h;
        match &mut self.content {
            Content::Text(lines) => {
                s.fill(b, theme::get().content);
                let lh = Self::line_h(m);
                let size = m.mono;
                let first = (self.scroll / lh).max(0) as usize;
                let mut y = area.y + m.p(8.0) + first as i32 * lh - self.scroll;
                let (asc, _) = font::metrics(Face::Mono, size);
                for line in lines.iter().skip(first) {
                    if y > area.bottom() {
                        break;
                    }
                    font::draw(s, m.f(12.0), y + asc, Face::Mono, size, line, theme::get().text, area);
                    y += lh;
                }
                let total = lines.len() as i32 * lh + m.p(16.0);
                if total > area.h {
                    let track = area.h - m.p(8.0);
                    let len = (track * area.h / total).max(m.p(30.0));
                    let max = (total - area.h).max(1);
                    let pos = area.y + m.p(4.0) + (track - len) * self.scroll / max;
                    s.rounded(Rect::new(b.w - m.p(8.0), pos, m.p(5.0), len), m.f(2.5), if theme::get().dark { crate::gfx::rgba(255, 255, 255, 70) } else { crate::gfx::rgba(0, 0, 0, 70) });
                }
            }
            Content::Image { full, fitted } => {
                s.fill(b, if theme::get().dark { rgb(38, 38, 40) } else { theme::get().window });
                let (fw, fh) = (full.w as f32, full.h as f32);
                let k = (area.w as f32 / fw).min(area.h as f32 / fh).min(1.0);
                let (w, h) = (((fw * k) as i32).max(1), ((fh * k) as i32).max(1));
                if fitted.as_ref().is_none_or(|f| f.w != w || f.h != h) {
                    *fitted = Some(art::scale(full, w, h));
                }
                if let Some(f) = fitted {
                    s.blit(f, area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, area);
                }
            }
            Content::Loading => {
                s.fill(b, if theme::get().dark { rgb(38, 38, 40) } else { theme::get().window });
                draw_centered(s, b.w / 2, area.y + area.h / 2, Face::Regular, m.font, "Loading…", theme::get().dim, area);
            }
            Content::Failed(msg) => {
                s.fill(b, theme::get().window);
                let lines = crate::wrap(msg, Face::Regular, m.font, area.w - m.p(40.0));
                let mut y = area.y + area.h / 2 - lines.len() as i32 * m.p(9.0);
                let clip = s.bounds();
                for l in &lines {
                    draw_centered(s, b.w / 2, y, Face::Regular, m.font, l, theme::get().dim, clip);
                    y += m.p(18.0);
                }
            }
        }
    }
}

fn image_content(name: &str, path: &str, screen: Rect) -> Content {
    match crate::decoder::request(path, screen.w, screen.h, false) {
        crate::decoder::Ask::Ready(Ok(p)) => Content::Image { full: p.surface, fitted: None },
        crate::decoder::Ask::Ready(Err(e)) => Content::Failed(format!("“{name}” can't be opened because {e}.")),
        crate::decoder::Ask::Waiting => Content::Loading,
    }
}

fn text_or_fail(name: &str, data: &[u8]) -> Content {
    let data = &data[..data.len().min(MAX_TEXT)];
    let binary = data.iter().take(4096).filter(|&&b| b == 0 || (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0c))).count() > 8;
    if binary {
        return Content::Failed(format!("“{name}” isn't text or a picture, so Bramble can't show it."));
    }
    let text = String::from_utf8_lossy(data);
    let lines = text.split('\n').take(MAX_LINES).map(|l| l.trim_end_matches('\r').replace('\t', "    ")).collect();
    Content::Text(lines)
}
