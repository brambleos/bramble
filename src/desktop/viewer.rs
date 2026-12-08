use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::files::EntryKind;
use super::ui::Key;
use super::{M, art, draw_centered, picture, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb};

const MAX_TEXT: usize = 2 << 20;
const MAX_LINES: usize = 50_000;

enum Content {
    Text(Vec<String>),
    Image { full: Surface, fitted: Option<Surface> },
    Failed(String),
}

pub struct Viewer {
    pub name: String,
    pub path: String,
    pub quick: bool,
    content: Content,
    scroll: i32,
    view_h: i32,
}

impl Viewer {
    pub fn open(path: &str, kind: EntryKind, screen: Rect) -> Self {
        let name = picture::file_name(path).to_string();
        let content = match kind {
            EntryKind::Image => match picture::load(path, screen.w, screen.h, false) {
                Ok(s) => Content::Image { full: s, fitted: None },
                Err(e) => Content::Failed(format!("“{name}” can't be opened because {e}.")),
            },
            _ => match picture::read_file(path) {
                Ok(data) => text_or_fail(&name, &data),
                Err(e) => Content::Failed(format!("“{name}” can't be opened because {e}.")),
            },
        };
        Viewer { name, path: path.to_string(), quick: false, content, scroll: 0, view_h: 0 }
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
        let area = Rect::new(0, m.title_h, b.w, b.h - m.title_h);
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
                s.fill(b, rgb(38, 38, 40));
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
            Content::Failed(msg) => {
                s.fill(b, theme::get().window);
                let lines = super::wrap(msg, Face::Regular, m.font, area.w - m.p(40.0));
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
