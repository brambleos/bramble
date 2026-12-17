//! Pane drawing. Each pane fills the window's own rectangle, so the app's frame is the
//! pane's frame and there is nothing between the two.
//!
//! The look is the macOS installer's: one quiet window, a wordmark or the mark up top,
//! a title, one short sentence, and the action at the bottom. Every gap in it is on one
//! scale - eight, twelve, twenty, thirty-two points - a card is the size of its content
//! and sits in the middle of the window, and a sheet is a card of its own with its own
//! buttons at the bottom right, the default one last, on the right.

#![allow(unused)]

use bramble_draw::art::{self, Glyph, Look};
use bramble_draw::brand;
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered, ellipsize};
use bramble_draw::{Face, Mask, Rect, Surface, font, mix, rgba, theme, with_alpha};

use crate::ctl::{self, Plan, Row};
use crate::licence::{self, ENTRIES};
use crate::{App, Button, Hit, Note, Sheet, Step};

/// The one scale of gaps in the window. Nothing in between is used anywhere in it.
const S8: f32 = 8.0;
const S12: f32 = 12.0;
const S20: f32 = 20.0;
const S32: f32 = 32.0;

/// The tints a note is allowed to carry: a quiet red for news the engine does not say
/// out loud, a quiet green for its good news. Never the alert red of a system error.
const BAD: u32 = 0xC05040;
const OK: u32 = 0x408060;

/// How far a pane change or a sheet drop has got, 0..1, eased so it slows as it settles.
fn slide(step: u32) -> f32 {
    let t = (step.min(crate::FADE_FRAMES) as f32 / crate::FADE_FRAMES as f32).clamp(0.0, 1.0);
    t * (2.0 - t)
}

pub fn draw(s: &mut Surface, m: &M, app: &mut App) {
    let t = theme::get();
    let b = bands(s, m);
    s.fill(b.clip, t.window);
    app.hits.clear();
    match app.step {
        Step::Welcome => welcome(s, m, app, &b),
        Step::Licence => licence_pane(s, m, app, &b),
        Step::Disk => disks(s, m, app, &b),
        Step::Running => running(s, m, app, &b),
        Step::Done => done(s, m, app, &b),
        Step::Failed => failed(s, m, app, &b),
    }
    buttons(s, m, app, &b);
    if app.sheet == Sheet::None {
        // The done and failed panes carry the engine's words in their own place, so the
        // note band stays empty under them rather than saying the same thing twice.
        if let Some(n) = &app.note {
            if !matches!(app.step, Step::Done | Step::Failed) {
                note(s, m, n, &b, false);
            }
        }
    } else {
        sheet(s, m, app, &b);
        if let Some(n) = &app.note {
            note(s, m, n, &b, true);
        }
    }
    // The pane change fades in by laying the window's own colour over it and lifting it off. Nothing
    // is drawn once the fade is through: the last frame is the plain pane.
    let a = slide(app.fade);
    if a < 0.999 {
        s.blend_fill(b.clip, with_alpha(t.window, ((1.0 - a) * 245.0) as u32));
    }
}

/// The fixed regions of the window: the brand row up top, the pane's title thirty-two
/// under it, the pane's own body, the note near the bottom, the button row below that.
struct Bands {
    clip: Rect,
    brand: Rect,
    title: i32,
    body: Rect,
    note: i32,
    buttons: i32,
}

fn bands(s: &Surface, m: &M) -> Bands {
    let clip = s.bounds();
    let brand = Rect::new(0, m.p(20.0), clip.w, m.p(56.0));
    let title = brand.bottom() + m.p(S32);
    // A pane with a second line starts its content twelve below that line, so nothing
    // touches the words above it; a pane without one starts at thirty-two, below.
    let body = Rect::new(m.p(34.0), title + m.p(49.0), clip.w - m.p(68.0), clip.h - (title + m.p(49.0)) - m.p(104.0));
    Bands { clip, brand, title, body, note: clip.h - m.p(92.0), buttons: clip.h - m.p(52.0) }
}

/// The mark, with the word only where the pane has the room for it.
fn brand_block(s: &mut Surface, m: &M, b: &Bands, words: bool) {
    let look = if theme::get().dark { Look::Dark } else { Look::Light };
    let cx = b.brand.w / 2;
    let h = b.brand.h as f32;
    if words {
        let wide = brand::LOGO.width / brand::LOGO.height;
        art::wordmark(s, cx as f32 - m.f(h) * wide / 2.0, b.brand.y as f32, h, look);
    } else {
        art::mark(s, cx as f32 - h / 2.0, b.brand.y as f32, h, look);
    }
}

/// The pane's title, and its second line when there is one: twenty under the title, and
/// the body twelve under that.
fn title(s: &mut Surface, m: &M, b: &Bands, text: &str, sub: Option<String>) {
    let t = theme::get();
    draw_centered(s, b.clip.w / 2, b.title, Face::Bold, m.f(21.0), text, t.text, b.clip);
    if let Some(line) = sub {
        let mut y = b.title + m.p(S20);
        for l in ui::wrap(&line, Face::Regular, m.small, b.body.w).iter().take(2) {
            draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, l, t.dim, b.clip);
            y += m.p(18.0);
        }
    }
}

/// The row along the bottom: the pane's own buttons, two wide with a twelve point gap,
/// and the one Return presses carries the accent. While a sheet is up the row stays
/// drawn and takes no click, because the sheet's veil has dimmed it.
fn buttons(s: &mut Surface, m: &M, app: &mut App, b: &Bands) {
    let list = app.pane_buttons();
    if list.is_empty() {
        return;
    }
    let h = m.p(30.0);
    let gap = m.p(S12);
    let width = |bt: Button| m.p(34.0) + font::measure(Face::Regular, m.small, bt.label()).max(m.p(52.0));
    let total: i32 = list.iter().map(|x| width(*x)).sum::<i32>() + gap * (list.len() as i32 - 1);
    let mut x = (b.clip.w - total) / 2;
    let y = b.buttons - h / 2;
    let def = Button::default_for(app.step, app.sheet);
    for (i, bt) in list.iter().enumerate() {
        let r = Rect::new(x, y, width(*bt), h);
        ui::button_state(s, m, r, bt.label(), def == Some(*bt), app.pressed_in(r), enabled(*bt, app));
        if enabled(*bt, app) && app.sheet == Sheet::None && app.focus == i {
            ui::focus_ring(s, m, r, m.f(7.0));
        }
        if app.sheet == Sheet::None {
            app.hits.push((r, Hit::Button(*bt)));
        }
        x += width(*bt) + gap;
    }
}

impl App {
    /// Is the button under the frame the one being held down?
    fn pressed_in(&self, r: Rect) -> bool {
        match self.pressed {
            Some(i) => self.hits.get(i).map(|(a, _)| *a == r).unwrap_or(false),
            None => false,
        }
    }
}

/// A control that would do nothing is drawn as it would be pressed rather than left out, so the
/// frame does not change under the user's hands.
/// What the gate says, so the drawn state never disagrees with what the key can press.
/// Continue stays live over a refused disk: the disk is already dimmed in the list, and
/// pressing on is how the user gets the engine's reason for it, said under the row and,
/// on the press, in the engine's own words. A dead button would leave the reason unread.
fn enabled(b: Button, app: &App) -> bool {
    match b {
        Button::Stop => app.status.can_cancel,
        Button::Continue if app.sheet == Sheet::Password => app.secret.ready(),
        _ => true,
    }
}

/// What the engine said, in the one place it can be read. Bad news is tinted, not
/// shouted. Under the sheet the note sits at the very bottom of the window, and when
/// it has two lines the lower one is the last word and the upper one comes above it.
fn note(s: &mut Surface, m: &M, n: &Note, b: &Bands, over_sheet: bool) {
    let t = theme::get();
    let color = if n.bad { mix(t.text, BAD, 215) } else { mix(t.text, OK, 195) };
    let wide = if over_sheet { b.body.w - m.p(60.0) } else { b.body.w };
    let lines: Vec<String> = ui::wrap(&n.text, Face::Regular, m.small, wide).into_iter().take(2).collect();
    let last = match lines.last() {
        Some(l) => l.clone(),
        None => return,
    };
    if over_sheet {
        let y = b.clip.h - m.p(16.0);
        if lines.len() > 1 {
            draw_centered(s, b.clip.w / 2, y - m.p(17.0), Face::Regular, m.small, &lines[0], color, b.clip);
        }
        draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, &last, color, b.clip);
        return;
    }
    let mut y = b.note;
    for l in &lines {
        draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, l, color, b.clip);
        y += m.p(17.0);
    }
}

// ---------------------------------------------------------------- panes

fn welcome(s: &mut Surface, m: &M, app: &App, b: &Bands) {
    brand_block(s, m, b, true);
    title(s, m, b, "Install Bramble OS", Some(String::from("To set up the installation of Bramble OS, click Continue.")));
}

fn licence_pane(s: &mut Surface, m: &M, app: &mut App, b: &Bands) {
    brand_block(s, m, b, false);
    title(s, m, b, "Software Licence Agreement", None);
    let t = theme::get();
    // The boxes sit thirty-two under the title: a narrow column of the licences, and
    // the scrolling text of the one chosen, with a twelve point gap between them.
    let area = Rect::new(b.body.x, b.title + m.p(S32), b.body.w, b.clip.h - (b.title + m.p(S32)) - m.p(104.0));
    let side = m.p(170.0).min(area.w / 3);
    let text_r = Rect::new(area.x + side + m.p(S12), area.y, area.w - side - m.p(S12), area.h);
    let list_r = Rect::new(area.x, area.y, side, area.h);

    // The list down the left: the licences, one line each, written for a person.
    let mut y = list_r.y + m.p(S8);
    let row_h = m.p(27.0);
    for i in 0..ENTRIES.len() {
        let r = Rect::new(list_r.x, y, list_r.w, row_h - m.p(2.0));
        if r.bottom() > list_r.bottom() {
            break;
        }
        if i == app.licence {
            s.rounded(r.grow(-m.p(2.0)), m.f(6.0), mix(t.content, theme::accent(), if t.dark { 90 } else { 52 }));
        }
        let text = ellipsize(Face::Regular, m.small, &ENTRIES[i].title, r.w - m.p(12.0));
        font::draw(s, (r.x + m.p(7.0)) as f32, r.y + m.p(17.0), Face::Regular, m.small, &text, if i == app.licence { t.text } else { t.dim }, list_r);
        app.hits.push((r, Hit::Licence(i)));
        y += row_h;
    }

    // The text, scrolled. It is laid out every frame because laying it out is two passes of a few
    // dozen lines, and the alternative is keeping a layout the moment the text changes.
    s.rounded(text_r, m.f(9.0), t.content);
    s.rounded_border(text_r, m.f(9.0), 1.0, t.card_border);
    let pad = m.p(14.0);
    let (asc, desc) = font::metrics(Face::Regular, m.small);
    let lh = asc + desc + m.p(5.0);
    app.line = lh;
    app.view = text_r.h - 2 * m.p(6.0);
    let mut height = pad;
    let mut line_y = text_r.y + pad + asc - app.scroll;
    for l in ui::wrap(ENTRIES[app.licence].title, Face::Bold, m.font, text_r.w - 2 * pad) {
        height += lh + m.p(3.0);
        if line_y + desc > text_r.y && line_y - asc < text_r.bottom() {
            font::draw(s, (text_r.x + pad) as f32, line_y, Face::Bold, m.font, &l, t.text, text_r);
        }
        line_y += lh + m.p(3.0);
    }
    // The body paragraph by paragraph. The texts hold blank lines between paragraphs, and a
    // newline is not a glyph: wrapping the whole body at once would draw a box for each one.
    for (n, para) in licence::body(app.licence).split("\n\n").enumerate() {
        if n > 0 {
            height += lh / 2;
            line_y += lh / 2;
        }
        for l in ui::wrap(para, Face::Regular, m.small, text_r.w - 2 * pad) {
            height += lh;
            if line_y + desc > text_r.y && line_y - asc < text_r.bottom() {
                font::draw(s, (text_r.x + pad) as f32, line_y, Face::Regular, m.small, &l, if licence::has_text(app.licence) { t.dim } else { t.faint }, text_r);
            }
            line_y += lh;
        }
    }
    app.content = height + pad;
    ui::scroller(s, m, text_r, app.view, app.content, app.scroll, 255);
}

fn disks(s: &mut Surface, m: &M, app: &mut App, b: &Bands) {
    brand_block(s, m, b, false);
    let t = theme::get();
    if app.rows.is_empty() {
        title(s, m, b, "Select a disk", Some(String::from("No disk in this machine can take an install.")));
        let why = if !app.list.err.is_empty() {
            app.list.err.clone()
        } else if !app.list.boot.is_empty() {
            format!("This computer started from {}, and a system is not installed over the volume it is running from.", app.list.boot)
        } else {
            String::from("The engine listed no disk an install could go on.")
        };
        let mut y = b.body.y + m.p(6.0);
        for l in ui::wrap(&why, Face::Regular, m.small, b.body.w - m.p(40.0)) {
            draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, &l, t.dim, b.clip);
            y += m.p(18.0);
        }
        return;
    }
    title(s, m, b, "Select the disk where you want to install Bramble OS.", None);
    let n = app.rows.len() as i32;
    let gap = m.p(S12);
    let tile = ((b.body.w - gap * (n - 1)) / n).min(m.p(150.0));
    let tall = m.p(148.0);
    let x0 = (b.clip.w - (tile * n + gap * (n - 1))) / 2;
    // The cards sit thirty-two below the title, and the row is the middle of the window.
    let y0 = b.title + m.p(S32);
    for (i, r) in app.rows.iter().enumerate() {
        let card = Rect::new(x0 + i as i32 * (tile + gap), y0, tile, tall);
        let chosen = i == app.chosen;
        let open = r.open();
        s.rounded(card, m.f(10.0), if chosen { mix(t.card, theme::accent(), if t.dark { 78 } else { 40 }) } else { t.card });
        let icon = m.p(56.0);
        let art = art::drive_icon(icon, r.kind == "USB");
        s.blit(&art, card.x + (card.w - icon) / 2, card.y + m.p(14.0), card);
        if !open {
            // Dimmed by laying the window over the icon, which keeps one copy of the art.
            s.blend_fill(Rect::new(card.x + (card.w - icon) / 2, card.y + m.p(14.0), icon, icon), with_alpha(t.card, 150));
        }
        let name = r.person_name();
        draw_centered(s, card.x + card.w / 2, card.y + icon + m.p(30.0), Face::Bold, m.small, &name, if open { t.text } else { t.faint }, card);
        draw_centered(s, card.x + card.w / 2, card.y + icon + m.p(49.0), Face::Regular, m.small, &r.size, if open { t.dim } else { t.faint }, card);
        // The model, in the same typeface as the size above it, and the padding it arrives with
        // left out of it. Nothing in this window needs the fixed-width face.
        if !r.model.is_empty() {
            let model = ellipsize(Face::Regular, m.small, &r.model, card.w - m.p(16.0));
            draw_centered(s, card.x + card.w / 2, card.y + icon + m.p(67.0), Face::Regular, m.small, &model, t.faint, card);
        }
        s.rounded_border(card, m.f(10.0), if chosen { m.f(2.0) } else { 1.0 }, if chosen { theme::accent() } else { t.card_border });
        app.hits.push((card, Hit::Disk(i)));
    }

    // One sentence under the row, and only for the row the buttons act on: the engine's
    // reason for a disk it will not take. It is dim, not red.
    let sel = &app.rows[app.chosen.min(app.rows.len() - 1)];
    if !sel.open() {
        let line = format!("An install cannot go on {}: {}.", sel.where_(), sel.can);
        let mut y = y0 + tall + m.p(S20);
        for l in ui::wrap(&line, Face::Regular, m.small, b.body.w).iter().take(2) {
            draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, l, t.dim, b.clip);
            y += m.p(17.0);
        }
    }
}

fn running(s: &mut Surface, m: &M, app: &App, b: &Bands) {
    brand_block(s, m, b, false);
    let t = theme::get();
    let name = app.rows.get(app.chosen).map(|r| r.person_name()).unwrap_or_else(|| String::from("the disk"));
    draw_centered(s, b.clip.w / 2, b.title, Face::Bold, m.f(21.0), &format!("Installing Bramble OS on \u{201C}{}\u{201D}", name), t.text, b.clip);
    // One thin bar, four points, the accent of the theme, and nothing else on this pane.
    let w = m.p(380.0).min(b.body.w);
    let bar = Rect::new((b.clip.w - w) / 2, b.title + m.p(S32), w, m.p(4.0));
    s.rounded(bar, m.f(2.0), t.track);
    // Where the bar has got to, never further than the engine has said.
    let p = app.shown.min(app.status.millis());
    if p > 0 {
        s.rounded_in(bar, m.f(2.0), theme::accent(), Rect::new(bar.x, bar.y, bar.w * p as i32 / 1000, bar.h));
    }
    s.rounded_border(bar, m.f(2.0), 1.0, t.card_border);
    // The estimate appears when the engine has seen enough of the disk to hold to it, and says
    // nothing at all before then.
    if let Some(text) = app.status.remaining() {
        draw_centered(s, b.clip.w / 2, bar.bottom() + m.p(S20), Face::Regular, m.small, &text, t.dim, b.clip);
    }
}

fn done(s: &mut Surface, m: &M, app: &App, b: &Bands) {
    brand_block(s, m, b, true);
    let t = theme::get();
    title(s, m, b, "The installation is complete", None);
    let cx = b.clip.w / 2;
    let mut y = b.title + m.p(S32);
    if app.left > 0 {
        draw_centered(s, cx, y, Face::Regular, m.small, &format!("Your computer will restart in {} seconds.", app.left), t.dim, b.clip);
    } else {
        draw_centered(s, cx, y, Face::Regular, m.small, "Your computer is restarting.", t.faint, b.clip);
    }
    y += m.p(18.0);
    draw_centered(s, cx, y, Face::Regular, m.small, "Remove the USB stick when the screen goes dark.", t.faint, b.clip);
}

fn failed(s: &mut Surface, m: &M, app: &App, b: &Bands) {
    brand_block(s, m, b, false);
    let t = theme::get();
    title(s, m, b, "The install did not finish", None);
    // What happened, in the engine's own words first, then what state the disk is in and
    // what to do about it: two sentences, and the buttons below say the third.
    let what = app.note.as_ref().map(|n| n.text.clone()).unwrap_or_else(|| String::from("The engine stopped without saying why."));
    let mut y = b.title + m.p(S32);
    for l in ui::wrap(&what, Face::Regular, m.small, b.body.w - m.p(40.0)).iter().take(3) {
        draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, l, t.dim, b.clip);
        y += m.p(17.0);
    }
    let state = if app.changed {
        "The disk was changed part way through, so it will not start this computer; installing on it again works and erases what is there now."
    } else {
        "The disk was left exactly as it was, and the machine will start from it as it did before; installing on it again works."
    };
    y += m.p(S12);
    for l in ui::wrap(state, Face::Regular, m.small, b.body.w - m.p(40.0)).iter().take(3) {
        draw_centered(s, b.clip.w / 2, y, Face::Regular, m.small, l, t.dim, b.clip);
        y += m.p(17.0);
    }
}

// ---------------------------------------------------------------- sheets

/// Where a sheet of this height comes to rest: centred in the window, its top edge just
/// under the title bar, its bottom edge no closer to the window's own row than seventy
/// points. A sheet does not drop in from above the window: it is this rectangle from the
/// first frame, and what moves is its bottom edge, which grows down to the height of
/// the words in it while the top stays where the title bar left it.
fn sheet_rect(m: &M, b: &Bands, h: i32) -> Rect {
    let w = m.p(420.0).min(b.clip.w - m.p(36.0));
    // Eight under the title bar, where a sheet hangs from: the title bar is the window's
    // top, and the sheet comes out of it, not out of the middle of the pane behind it.
    let top = m.p(36.0).min(b.clip.h - h - m.p(70.0));
    Rect::new((b.clip.w - w) / 2, top, w, h)
}

/// The words a sheet carries, worked out before the card is drawn so the card is the
/// size of the words and not larger than them: the head line, the body lines, the
/// detail lines an erase sheet has when it has any, and the field a password sheet does.
struct SheetWords {
    head: String,
    body: Vec<(u32, String)>,
    field: bool,
}

fn sheet_words(m: &M, app: &App, card_w: i32) -> SheetWords {
    let cw = card_w - m.p(44.0);
    let t = theme::get();
    let mut w = SheetWords { head: String::new(), body: Vec::new(), field: false };
    match app.sheet {
        Sheet::Agree => {
            w.head = String::from("Do you agree with these terms?");
            for l in ui::wrap("To continue, you must agree to the terms of the software licence agreement.", Face::Regular, m.small, cw).into_iter().take(2) {
                w.body.push((t.dim, l));
            }
            for l in ui::wrap("Nothing is written to a disk until you have chosen one and agreed to erase it.", Face::Regular, m.small, cw).into_iter().take(3) {
                w.body.push((t.dim, l));
            }
        }
        Sheet::Erase => {
            let name = app.rows.get(app.chosen).map(|r| r.person_name()).unwrap_or_else(|| String::from("the disk"));
            w.head = format!("Erase \u{201C}{}\u{201D}?", name);
            // One sentence: what erasing this disk does, in the engine's own words when
            // the engine has any and a plain one when it does not.
            let erase = if app.plan.erase.is_empty() {
                String::from("Everything on this disk will be deleted and cannot be recovered.")
            } else {
                app.plan.erase.clone()
            };
            for l in ui::wrap(&erase, Face::Regular, m.small, cw).into_iter().take(2) {
                w.body.push((t.text, l));
            }
            // Two disks can have the same name, and this is the last look before the erase:
            // the size and the model say which one it is.
            if let Some(r) = app.rows.get(app.chosen) {
                let which = [r.size.as_str(), r.model.as_str()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ");
                if !which.is_empty() {
                    w.body.push((t.dim, ellipsize(Face::Regular, m.small, &which, cw)));
                }
            }
            if !app.plan.eject.is_empty() {
                for l in ui::wrap(&format!("Its volumes are in use now and will be ejected first: {}.", app.plan.eject), Face::Regular, m.small, cw).into_iter().take(2) {
                    w.body.push((t.dim, l));
                }
            }
        }
        Sheet::Password => {
            w.head = String::from("Installer wants to make changes to this computer");
            let who = if app.account.name.is_empty() { String::from("your account") } else { app.account.name.clone() };
            for l in ui::wrap(&format!("Enter the password for {who} to allow this."), Face::Regular, m.small, cw).into_iter().take(4) {
                w.body.push((t.dim, l));
            }
            w.field = true;
        }
        Sheet::Closing => {
            w.head = String::from("Bramble OS is still being installed");
            for l in ui::wrap("If you close this window, the installation goes on. Open Install Bramble OS again to see how far it is. If you stop it, the disk will not start until you install again.", Face::Regular, m.small, cw).into_iter().take(6) {
                w.body.push((t.dim, l));
            }
        }
        Sheet::Refused => {
            w.head = String::from("That disk cannot take an install");
            for l in ui::wrap(&app.note.as_ref().map(|n| n.text.clone()).unwrap_or_default(), Face::Regular, m.small, cw).into_iter().take(4) {
                w.body.push((t.dim, l));
            }
        }
        Sheet::None => {}
    }
    w
}

/// The height of the card from the words in it: the top margin, the head, the body, the
/// field when there is one, the buttons, and the bottom margin. Nothing else is in it.
fn sheet_height(m: &M, words: &SheetWords) -> i32 {
    let mut h = m.p(30.0 + 24.0 + S12);
    h += m.p((words.body.len() as f32) * 17.0);
    if words.field {
        h += m.p(S8 + 26.0 + S12);
    }
    h += m.p(16.0 + 30.0 + 24.0);
    h
}

fn sheet(s: &mut Surface, m: &M, app: &mut App, b: &Bands) {
    let t = theme::get();
    // The veil dims everything behind the sheet, the window's own buttons included.
    s.blend_fill(b.clip, rgba(0, 0, 0, if t.dark { 145 } else { 88 }));
    let w = m.p(420.0).min(b.clip.w - m.p(36.0));
    let words = sheet_words(m, app, w);
    let rest = sheet_rect(m, b, sheet_height(m, &words));
    // The growth, over the fade: the card is born under the title bar at zero height and
    // its bottom edge comes down to the height of its words, the words already laid out
    // at their final places and revealed in order. Nothing in it moves once seen.
    let k = slide(app.fade);
    let h = (rest.h as f32 * k).round() as i32;
    let card = Rect::new(rest.x, rest.y, rest.w, h);
    // The shadow sits in a mask twice its blur wide, so the blit comes off by that whole
    // padding: less than that and the shadow runs out on one side of the card.
    let blur = m.p(8.0);
    let shadow = Mask::shadow(card.w.max(2), card.h.max(2), m.f(12.0), blur, if t.dark { 150 } else { 70 });
    let pad = blur * 2;
    s.mask(&shadow, card.x - pad, card.y - pad, rgba(0, 0, 0, 255), b.clip);
    let rad = m.f(12.0).min(card.h as f32 / 2.0);
    s.rounded_gradient(card, rad, mix(t.window, t.content, if t.dark { 40 } else { 22 }), t.window);
    s.rounded_border(card, rad, 1.0, t.card_border);
    let cx = rest.x + rest.w / 2;
    let mut cy = rest.y + m.p(30.0);
    head(s, m, card, cx, &mut cy, &words.head);
    for (color, l) in &words.body {
        draw_centered(s, cx, cy, Face::Regular, m.small, l, *color, card);
        cy += m.p(17.0);
    }
    if words.field {
        cy += m.p(S8);
        // The field is drawn only once the card has grown over it; the focus ring is its
        // announcement, so it comes with it rather than before it.
        if card.bottom() >= cy {
            let field = Rect::new(cx - m.p(130.0), cy, m.p(260.0), m.p(26.0));
            ui::text_field(s, m, field, app.secret.text(), "Password", true, true);
        }
    }
    sheet_buttons(s, m, app, &card, &rest);
}

/// The line at the top of a sheet.
fn head(s: &mut Surface, m: &M, card: Rect, cx: i32, cy: &mut i32, text: &str) {
    draw_centered(s, cx, *cy, Face::Bold, m.f(16.0), text, theme::get().text, card);
    *cy += m.p(24.0);
}

/// The sheet's own buttons, inside the card at the bottom right: the non-default one
/// first and the default one last, on the right, as a Mac sheet holds them.
fn sheet_buttons(s: &mut Surface, m: &M, app: &mut App, card: &Rect, rest: &Rect) {
    let list = app.buttons();
    if list.is_empty() {
        return;
    }
    let h = m.p(30.0);
    let gap = m.p(S12);
    let width = |bt: Button| m.p(34.0) + font::measure(Face::Regular, m.small, bt.label()).max(m.p(52.0));
    let total: i32 = list.iter().map(|x| width(*x)).sum::<i32>() + gap * (list.len() as i32 - 1);
    let mut x = rest.x + rest.w - m.p(22.0) - total;
    let y = rest.bottom() - m.p(24.0) - h;
    let def = Button::default_for(app.step, app.sheet);
    // The buttons are where they will be from the first frame, and the line about the
    // pane says so, because the pane's reader clicks and keys where the line says the
    // buttons are. What the growth hides is the drawing, not the addresses.
    let visible = card.bottom() >= y;
    for (i, bt) in list.iter().enumerate() {
        let r = Rect::new(x, y, width(*bt), h);
        if visible {
            ui::button_state(s, m, r, bt.label(), def == Some(*bt), app.pressed_in(r), enabled(*bt, app));
            if enabled(*bt, app) && app.focus == i {
                ui::focus_ring(s, m, r, m.f(7.0));
            }
        }
        app.hits.push((r, Hit::Button(*bt)));
        x += width(*bt) + gap;
    }
}
