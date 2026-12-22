//! File and message dialogs, drawn with egui in a window of their own.
//!
//! The thread that owns the windows shows them. Called from it, a dialog runs at once; called
//! from another thread, the request waits until the owner's loop comes to `serve`.

use egui::{Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Key, Layout, RichText, Sense, vec2};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::hub::{self, Hub, Next};
use crate::view::View;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Open,
    OpenMany,
    Folder,
    Save,
}

#[derive(Clone, Debug)]
pub struct Files {
    pub kind: Kind,
    pub title: Option<String>,
    pub directory: Option<PathBuf>,
    pub name: Option<String>,
    /// A name and the endings it stands for; "*" stands for every file.
    pub filters: Vec<(String, Vec<String>)>,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub title: String,
    pub text: String,
    /// First the one Return presses, last the one Escape presses.
    pub buttons: Vec<String>,
}

enum Request {
    Files(Files, Reply<Option<Vec<PathBuf>>>),
    Message(Message, Reply<usize>),
}

type Reply<T> = Box<dyn FnOnce(T) + Send>;

static WAITING: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());

/// Shows the dialogs other threads asked for. True when there was one.
pub fn serve(hub: &Hub) -> bool {
    let mut any = false;
    loop {
        let Some(r) = WAITING.lock().unwrap().pop_front() else { return any };
        any = true;
        match r {
            Request::Files(f, reply) => reply(run_files(hub, f)),
            Request::Message(m, reply) => reply(run_message(hub, &m)),
        }
    }
}

pub fn files_then(f: Files, reply: Reply<Option<Vec<PathBuf>>>) {
    if hub::on_owner() || !hub::has_owner() {
        return reply(run_files(&Hub::new(), f));
    }
    WAITING.lock().unwrap().push_back(Request::Files(f, reply));
    hub::wake();
}

pub fn message_then(m: Message, reply: Reply<usize>) {
    if hub::on_owner() || !hub::has_owner() {
        return reply(run_message(&Hub::new(), &m));
    }
    WAITING.lock().unwrap().push_back(Request::Message(m, reply));
    hub::wake();
}

fn sender<T: Send + 'static>(s: Sender<T>) -> Reply<T> {
    Box::new(move |v| drop(s.send(v)))
}

pub fn files(f: Files) -> Option<Vec<PathBuf>> {
    let (s, r) = channel();
    files_then(f, sender(s));
    r.recv().ok().flatten()
}

pub fn message(m: Message) -> usize {
    let last = m.buttons.len().saturating_sub(1);
    let (s, r) = channel();
    message_then(m, sender(s));
    r.recv().unwrap_or(last)
}

// ---------------------------------------------------------------------------------------------

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    let mut fonts = FontDefinitions::empty();
    for (name, file) in [("ui", "UI-Regular.ttf"), ("mono", "Mono-Regular.ttf")] {
        if let Ok(data) = std::fs::read(format!("{}/{file}", bramble_gui::ui::FONTS)) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(data)));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push(name.into());
            }
        }
    }
    if !fonts.font_data.is_empty() {
        ctx.set_fonts(fonts);
    }
    let accent = bramble_gui::ui::accent();
    let accent = Color32::from_rgb((accent >> 16) as u8, (accent >> 8) as u8, accent as u8);
    ctx.all_styles_mut(|s| {
        s.visuals.selection.bg_fill = accent;
        s.visuals.selection.stroke.color = Color32::WHITE;
        s.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.active.corner_radius = CornerRadius::same(6);
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.animation_time = 0.0;
    });
    ctx
}

/// Runs a window until `ui` gives an answer. Closing the window gives `closed`.
fn run<T>(hub: &Hub, title: &str, size: egui::Vec2, closed: T, mut ui: impl FnMut(&mut egui::Ui) -> Option<T>) -> T {
    let Ok(mut view) = View::open(title, size) else {
        log::error!("no window for the dialog \"{title}\"");
        return closed;
    };
    view.window.set_style(bramble_gui::window::DIALOG);
    let ctx = context();
    let begun = Instant::now();
    let mut until = Some(Instant::now());
    loop {
        let mut next = hub.next_for(view.id(), until);
        loop {
            match next {
                Next::Event(_, bramble_gui::Event::Close) => return closed,
                Next::Event(_, e) => view.event(e, 1.0),
                Next::Woken => {}
                Next::Time => break,
            }
            next = hub.next_for(view.id(), Some(Instant::now()));
        }
        if !view.has_input() && until.is_none_or(|t| Instant::now() < t) {
            continue;
        }
        let mut raw = view.take_input(1.0, if ctx.text_edit_focused() { crate::Keys::All } else { crate::Keys::One });
        raw.time = Some(begun.elapsed().as_secs_f64());
        let mut answer = None;
        let mut out = ctx.run_ui(raw, |root| {
            let fill = root.visuals().panel_fill;
            egui::Frame::new().fill(fill).inner_margin(16.0).show(root, |root| {
                root.set_min_size(root.available_size());
                if answer.is_none() {
                    answer = ui(root);
                }
            });
        });
        let back = ctx.global_style().visuals.panel_fill;
        view.show(&ctx, &mut out, back);
        if let Some(a) = answer {
            return a;
        }
        let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
        until = Instant::now().checked_add(delay.max(Duration::from_millis(15))).filter(|_| delay < Duration::from_secs(3600));
    }
}

fn run_message(hub: &Hub, m: &Message) -> usize {
    let last = m.buttons.len().saturating_sub(1);
    let lines = m.text.lines().map(|l| l.chars().count() / 58 + 1).sum::<usize>().clamp(1, 16);
    let size = vec2(440.0, 120.0 + lines as f32 * 18.0);
    let title = if m.title.is_empty() { "Message" } else { &m.title };
    run(hub, title, size, last, |ui| {
        let mut hit = None;
        ui.label(RichText::new(title).size(15.0).strong());
        ui.add_space(4.0);
        let room = ui.available_height() - 44.0;
        egui::ScrollArea::vertical().max_height(room).min_scrolled_height(0.0).auto_shrink([false, false]).show(ui, |ui| ui.label(&m.text));
        ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
            for (i, b) in m.buttons.iter().enumerate() {
                if choice(ui, b, i == 0).clicked() {
                    hit = Some(i);
                }
            }
        });
        if ui.input(|i| i.key_pressed(Key::Enter)) {
            hit = Some(0);
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            hit = Some(last);
        }
        hit
    })
}

fn choice(ui: &mut egui::Ui, label: &str, main: bool) -> egui::Response {
    let mut text = RichText::new(label);
    let mut b = egui::Button::new(text.clone());
    if main {
        text = text.color(Color32::WHITE);
        b = egui::Button::new(text).fill(ui.visuals().selection.bg_fill);
    }
    ui.add(b.min_size(vec2(84.0, 28.0)))
}

#[derive(Clone)]
struct Entry {
    name: String,
    folder: bool,
    size: u64,
}

struct Browser {
    f: Files,
    dir: PathBuf,
    all: Vec<Entry>,
    problem: Option<String>,
    chosen: Vec<String>,
    name: String,
    filter: usize,
    replace: Option<PathBuf>,
    new_folder: Option<String>,
    started: bool,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn list(dir: &Path) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let m = std::fs::metadata(e.path()).ok()?;
            (!name.starts_with('.')).then_some(Entry { name, folder: m.is_dir(), size: m.len() })
        })
        .collect();
    out.sort_by_key(|e| (!e.folder, e.name.to_lowercase()));
    Ok(out)
}

fn size_text(n: u64) -> String {
    match n {
        0..1000 => format!("{n} bytes"),
        1000..1_000_000 => format!("{} KB", n.div_ceil(1000)),
        _ => format!("{:.1} MB", n as f64 / 1.0e6),
    }
}

fn matches(name: &str, endings: &[String]) -> bool {
    let name = name.to_lowercase();
    // Some programs give globs with each letter in both cases, such as [dD][oO][cC][xX].
    endings.is_empty()
        || endings.iter().any(|e| {
            let e = plain(e);
            e == "*" || e.is_empty() || name.ends_with(&format!(".{e}"))
        })
}

fn plain(ending: &str) -> String {
    let mut out = String::new();
    let mut chars = ending.trim_start_matches("*.").trim_start_matches('.').chars();
    while let Some(c) = chars.next() {
        if c == '[' {
            out.extend(chars.next());
            chars.by_ref().find(|&c| c == ']');
        } else {
            out.push(c);
        }
    }
    out.to_lowercase()
}

/// The name to save as: the first ending of the filter is added when the name has none of them.
fn with_ending(name: &str, endings: &[String]) -> String {
    let first = endings.iter().map(|e| plain(e)).find(|e| e != "*" && !e.is_empty());
    match first {
        Some(e) if !matches(name, endings) => format!("{name}.{e}"),
        _ => name.to_owned(),
    }
}

impl Browser {
    fn new(f: Files) -> Browser {
        let start = f.directory.clone().filter(|d| d.is_dir()).unwrap_or_else(|| {
            let docs = home().join("Documents");
            if docs.is_dir() { docs } else { home() }
        });
        let name = f.name.clone().unwrap_or_default();
        let mut b = Browser { f, dir: PathBuf::new(), all: Vec::new(), problem: None, chosen: Vec::new(), name, filter: 0, replace: None, new_folder: None, started: false };
        b.enter(start);
        b
    }

    fn enter(&mut self, dir: PathBuf) {
        match list(&dir) {
            Ok(l) => {
                self.all = l;
                self.dir = dir;
                self.problem = None;
                self.chosen.clear();
            }
            Err(e) => self.problem = Some(format!("{} cannot be opened: {e}", dir.display())),
        }
    }

    fn endings(&self) -> &[String] {
        self.f.filters.get(self.filter).map_or(&[], |f| &f.1)
    }

    fn accept(&mut self) -> Option<Option<Vec<PathBuf>>> {
        let paths = |b: &Browser| b.chosen.iter().map(|n| b.dir.join(n)).collect::<Vec<_>>();
        match self.f.kind {
            Kind::Folder => {
                let p = paths(self);
                Some(Some(if p.is_empty() { vec![self.dir.clone()] } else { p }))
            }
            Kind::Open | Kind::OpenMany => {
                let p = paths(self);
                if let [one] = &p[..]
                    && one.is_dir()
                {
                    self.enter(one.clone());
                    return None;
                }
                let p: Vec<PathBuf> = p.into_iter().filter(|p| !p.is_dir()).collect();
                (!p.is_empty()).then_some(Some(p))
            }
            Kind::Save => {
                let name = self.name.trim();
                if name.is_empty() {
                    return None;
                }
                let typed = self.dir.join(name);
                if typed.is_dir() {
                    self.enter(typed);
                    self.name.clear();
                    return None;
                }
                let path = self.dir.join(with_ending(name, self.endings()));
                if path.exists() && self.replace.as_ref() != Some(&path) {
                    self.replace = Some(path);
                    return None;
                }
                Some(Some(vec![path]))
            }
        }
    }

    fn places(&mut self, ui: &mut egui::Ui) {
        let h = home();
        let mut list = vec![("Home".to_owned(), h.clone())];
        for d in ["Desktop", "Documents", "Downloads", "Pictures"] {
            if h.join(d).is_dir() {
                list.push((d.to_owned(), h.join(d)));
            }
        }
        if let Ok(v) = std::fs::read_dir("/Volumes") {
            list.extend(v.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())));
        }
        for (name, path) in list {
            if ui.selectable_label(self.dir == path, name).clicked() {
                self.enter(path);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) -> Option<Option<Vec<PathBuf>>> {
        let mut answer = None;
        if let Some(path) = self.replace.clone() {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            ui.label(RichText::new(format!("“{name}” already exists. Replace it?")).size(15.0).strong());
            ui.label("Its contents will be lost.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if choice(ui, "Replace", true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    answer = Some(Some(vec![path]));
                }
                if choice(ui, "Cancel", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    self.replace = None;
                }
            });
            return answer;
        }
        if self.f.kind == Kind::Save {
            ui.horizontal(|ui| {
                ui.label("Save as:");
                let r = ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                if !self.started {
                    r.request_focus();
                }
            });
        }
        ui.horizontal(|ui| {
            let up = self.dir.parent().map(Path::to_path_buf);
            if ui.add_enabled(up.is_some(), egui::Button::new("Up")).clicked()
                && let Some(p) = up
            {
                self.enter(p);
            }
            ui.label(RichText::new(self.dir.display().to_string()).strong());
        });
        let room = ui.available_height() - 44.0;
        ui.horizontal_top(|ui| {
            // Or the separator takes the height of the buttons too.
            ui.set_max_height(room);
            ui.allocate_ui_with_layout(vec2(130.0, room), Layout::top_down_justified(Align::Min), |ui| {
                ui.set_min_height(room);
                self.places(ui);
            });
            ui.separator();
            let endings = self.endings().to_vec();
            let folders = self.f.kind == Kind::Folder;
            let rows: Vec<Entry> = self.all.iter().filter(|e| e.folder || (!folders && matches(&e.name, &endings))).cloned().collect();
            egui::ScrollArea::vertical().id_salt(&self.dir).max_height(room).auto_shrink([false, false]).show_rows(ui, 22.0, rows.len(), |ui, range| {
                for e in &rows[range] {
                    if self.row(ui, e) {
                        answer = answer.take().or_else(|| self.accept());
                    }
                }
            });
        });
        if let Some(p) = &self.problem {
            ui.colored_label(ui.visuals().error_fg_color, p);
        }
        ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
            let label = match self.f.kind {
                Kind::Save => "Save",
                Kind::Folder => "Choose",
                _ => "Open",
            };
            let typing = self.new_folder.is_some();
            if choice(ui, label, true).clicked() || (!typing && ui.input(|i| i.key_pressed(Key::Enter))) {
                answer = answer.take().or_else(|| self.accept());
            }
            if choice(ui, "Cancel", false).clicked() || (!typing && ui.input(|i| i.key_pressed(Key::Escape))) {
                answer = Some(None);
            }
            if self.f.filters.len() > 1 {
                let now = self.f.filters[self.filter].0.clone();
                egui::ComboBox::from_id_salt("kind").selected_text(now).width(150.0).show_ui(ui, |ui| {
                    for (i, (name, _)) in self.f.filters.iter().enumerate() {
                        ui.selectable_value(&mut self.filter, i, name);
                    }
                });
            }
            if matches!(self.f.kind, Kind::Save | Kind::Folder) {
                self.make_folder(ui);
            }
        });
        self.started = true;
        answer
    }

    fn make_folder(&mut self, ui: &mut egui::Ui) {
        let Some(name) = &mut self.new_folder else {
            if ui.button("New Folder").clicked() {
                self.new_folder = Some(String::new());
            }
            return;
        };
        let r = ui.add(egui::TextEdit::singleline(name).hint_text("Folder name").desired_width(130.0));
        r.request_focus();
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.new_folder = None;
        } else if ui.input(|i| i.key_pressed(Key::Enter)) && !name.trim().is_empty() {
            let path = self.dir.join(name.trim());
            match std::fs::create_dir(&path) {
                Ok(()) => self.enter(path),
                Err(e) => self.problem = Some(format!("The folder was not made: {e}")),
            }
            self.new_folder = None;
        }
    }

    /// Draws a row; true when it was opened with two clicks.
    fn row(&mut self, ui: &mut egui::Ui, e: &Entry) -> bool {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
        let on = self.chosen.contains(&e.name);
        let v = ui.visuals();
        let ink = if on { Color32::WHITE } else { v.text_color() };
        let weak = if on { Color32::WHITE } else { v.weak_text_color() };
        if on {
            ui.painter().rect_filled(rect, 5.0, v.selection.bg_fill);
        } else if r.hovered() {
            ui.painter().rect_filled(rect, 5.0, v.widgets.hovered.weak_bg_fill);
        }
        let font = egui::FontId::proportional(13.5);
        let mark = egui::Rect::from_min_size(rect.min + vec2(8.0, 6.0), vec2(13.0, 10.0));
        if e.folder {
            ui.painter().rect_filled(mark, 2.0, Color32::from_rgb(84, 160, 228));
        } else {
            ui.painter().rect_stroke(mark.shrink2(vec2(2.0, 0.0)), 1.0, egui::Stroke::new(1.0, weak), egui::StrokeKind::Inside);
        }
        ui.painter().text(rect.left_center() + vec2(30.0, 0.0), egui::Align2::LEFT_CENTER, &e.name, font.clone(), ink);
        if !e.folder {
            ui.painter().text(rect.right_center() - vec2(14.0, 0.0), egui::Align2::RIGHT_CENTER, size_text(e.size), font, weak);
        }
        if r.clicked() {
            let more = self.f.kind == Kind::OpenMany && ui.input(|i| i.modifiers.command || i.modifiers.shift);
            if !more {
                self.chosen.clear();
            }
            if let Some(i) = self.chosen.iter().position(|n| *n == e.name) {
                self.chosen.remove(i);
            } else {
                self.chosen.push(e.name.clone());
            }
            if self.f.kind == Kind::Save && !e.folder {
                self.name = e.name.clone();
            }
        }
        if r.double_clicked() {
            if e.folder {
                let to = self.dir.join(&e.name);
                self.enter(to);
                return false;
            }
            self.chosen = vec![e.name.clone()];
            return true;
        }
        false
    }
}

fn run_files(hub: &Hub, f: Files) -> Option<Vec<PathBuf>> {
    let title = f.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| {
        let t = match f.kind {
            Kind::Save => "Save",
            Kind::Folder => "Choose a Folder",
            _ => "Open",
        };
        t.to_owned()
    });
    let mut b = Browser::new(f);
    run(hub, &title, vec2(640.0, 440.0), None, |ui| b.ui(ui))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endings_match_whatever_form_they_come_in() {
        for e in ["docx", ".docx", "*.docx", "[dD][oO][cC][xX]", "DOCX"] {
            let e = vec![e.to_owned()];
            assert!(matches("Letter.docx", &e) && matches("LETTER.DOCX", &e) && !matches("docx", &e) && !matches("a.doc", &e));
        }
        assert!(matches("anything", &["*".to_owned()]) && matches("anything", &[]));
    }

    #[test]
    fn a_saved_name_gets_its_ending_once() {
        let e = vec!["docx".to_owned(), "doc".to_owned()];
        assert_eq!(with_ending("Letter", &e), "Letter.docx");
        assert_eq!(with_ending("Letter.doc", &e), "Letter.doc");
        assert_eq!(with_ending("v1.2", &e), "v1.2.docx");
        assert_eq!(with_ending("Letter", &["*".to_owned()]), "Letter");
    }
}
