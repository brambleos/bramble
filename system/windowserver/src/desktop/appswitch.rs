// The Cmd+Tab app switcher.
//
// The kernel sends a record every time the last of the held Cmd keys is
// released, and this panel hangs on that record: a quick press-and-release of
// Cmd+Tab switches exactly the way it always has, while a Cmd that stays held
// opens the glass panel a short while after the first key and the release is
// what sends the selection off. Cmd+Tab and Cmd+Shift+Tab move the selection,
// as do Cmd+Left and Cmd+Right; Enter commits it, Esc abandons it, and so does
// the release.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::{prefs, solid, theme, M};
use crate::gfx::font::{self, Face};
use crate::gfx::ui::draw_centered;
use crate::gfx::{glass, rgb, with_alpha, Mask, Rect, Surface};

/// How long Cmd may stay held after a switch key before the panel opens. A
/// release before then never sees the panel at all, which is what keeps a
/// quick Cmd+Tab behaving exactly as it did before the panel existed.
pub const OPEN_US: u64 = 200_000;

/// The last resort: how long a still-held Cmd may sit with the panel running
/// and nothing more coming in before the hold ends on its own. The release
/// record is a single byte and a byte can be lost (a keyboard pulled, a
/// viewer gone that sent nothing); a minute of thinking is not a bug, but a
/// panel that never ends is. It is named in the desktop's deadline function,
/// so a quiet machine still wakes for it.
pub const LOST_US: u64 = 60_000_000;

/// The smallest icon the row will shrink to before it would rather run off
/// the screen.
const MIN_ICON: i32 = 8;

pub struct App {
    pub name: String,
    pub icon: Surface,
}

pub struct Panel {
    /// The owning apps in order of use: the focused one first, then the rest,
    /// the row `switch_app` built.
    pub row: Vec<String>,
    /// The tick the session's first key was pressed.
    pub key_at: u64,
    pub sel: usize,
    /// Which way the last walk went, for a Q or an H: the selection moves on
    /// to the neighbour in that direction, the way the hand was walking.
    pub last_back: bool,
    pub open: bool,
    pub rect: Rect,
    /// The icon size for this row: full size on a short row, shrunk on a
    /// long one until the row fits the screen.
    pub icon: i32,
    pub surface: Surface,
    pub shadow: Mask,
    pub apps: Vec<App>,
    /// The scene number the backdrop was gathered at.
    pub stamp: u64,
    /// The window count at that moment: a window appearing or leaving changes
    /// the row, and neither necessarily moves the scene number.
    pub wins: usize,
    /// The process count at that moment: the row is built from the process
    /// list, so an app that appears or dies without a window (a hung one) must
    /// also wake the rebuild.
    pub procs: usize,
    pub backdrop: Option<Arc<Surface>>,
    /// The paths a Q took down while this hold ran.  Their windows are gone
    /// from the relay's book before they leave the desktop's, so the row must
    /// not be rebuilt from them until the release, or a quit could resurrect.
    pub quit: Vec<String>,
}

impl Panel {
    /// A fresh session from the first switch key: the row built, the panel
    /// still closed, no glass gathered.
    pub fn session(row: Vec<String>, key_at: u64, sel: usize) -> Self {
        let n = row.len().saturating_sub(1);
        Panel {
            row,
            key_at,
            sel: sel.min(n),
            last_back: false,
            open: false,
            rect: Rect::default(),
            icon: 0,
            surface: Surface::new(1, 1, 0),
            shadow: Mask::new(1, 1),
            apps: Vec::new(),
            stamp: u64::MAX,
            wins: 0,
            procs: 0,
            backdrop: None,
            quit: Vec::new(),
        }
    }

    /// The one tile, in panel-local coordinates: the surface stands at its
    /// own corner, so drawing takes the offsets, and only the pointer's
    /// question (`tile_at`) adds the panel's position back on.
    pub fn tile(&self, m: &M, i: usize) -> Rect {
        let n = self.row.len().max(1);
        let pad = m.p(24.0);
        let gap = m.p(12.0);
        let tile_w = ((self.rect.w - 2 * pad - ((n - 1) as i32) * gap).max(1)) / n as i32;
        let h = self.icon.max(1) + m.p(8.0) + m.p(20.0);
        Rect::new(pad + i as i32 * (tile_w + gap), pad, tile_w.max(1), h)
    }

    /// The tile under a point of the screen, for the pointer: VNC clients can
    /// steer the switcher with the mouse while they hold Cmd, which is how the
    /// panel is exercised in a remote session.
    pub fn tile_at(&self, m: &M, x: i32, y: i32) -> Option<usize> {
        (0..self.row.len()).find(|&i| self.tile(m, i).contains(x - self.rect.x, y - self.rect.y))
    }

    /// The panel's geometry for a row of n: its rectangle and the icon size
    /// that fits it. The row never runs off the screen: a short row stands at
    /// full size, and a long one shrinks its icons, down to the floor, until
    /// it does. Pure, so the caller can cut the plate before the panel exists.
    pub fn geometry(n: usize, screen: Rect, m: &M) -> (Rect, i32) {
        let n = n.max(1);
        let pad = m.p(24.0);
        let gap = m.p(12.0);
        let margin = m.p(24.0);
        let avail = (screen.w - 2 * margin - 2 * pad - ((n - 1) as i32) * gap).max(n as i32);
        let tile_w = m.p(96.0).min(avail / n as i32).max(1);
        let icon = m.p(56.0).min(tile_w).max(MIN_ICON);
        let w = 2 * pad + n as i32 * tile_w + (n - 1) as i32 * gap;
        let h = 2 * pad + icon + m.p(8.0) + m.p(20.0);
        (
            Rect::new(((screen.w - w) / 2).max(0), ((screen.h - h) / 2 - m.p(24.0)).max(0), w, h),
            icon,
        )
    }

    /// Size the panel for its row.
    pub fn layout(&mut self, screen: Rect, m: &M) {
        (self.rect, self.icon) = Self::geometry(self.row.len(), screen, m);
        self.surface = Surface::new(self.rect.w, self.rect.h, 0);
        let r = m.f(12.0);
        self.shadow = Mask::shadow(self.rect.w, self.rect.h, r, m.p(16.0), 90);
    }

    /// The panel's pixels: the glass sheet over its own plate, or the old
    /// opaque card, then the row of icons, the selected tile's icon lit in
    /// the accent, and one name under it, the way the old switcher showed
    /// the app it was about to give you.
    pub fn paint(&mut self, m: &M) {
        let t = theme::get();
        let accent = prefs::accent();
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        let tiles: Vec<Rect> = (0..self.apps.len()).map(|i| self.tile(m, i)).collect();
        let plate = self.backdrop.as_deref();
        let on_plate = plate.is_some();
        let (sheet_ink, _) = if on_plate {
            if t.dark {
                (rgb(255, 255, 255), with_alpha(rgb(255, 255, 255), 214))
            } else {
                (rgb(0, 0, 0), with_alpha(rgb(0, 0, 0), 214))
            }
        } else {
            (t.text, t.dim)
        };
        let s = &mut self.surface;
        let b = s.bounds();
        s.px.fill(0);
        match plate {
            Some(p) => glass::sheet(s, p, b, glass::panel(m), m, &glass::ink()),
            None => {
                s.rounded(b, m.f(12.0), solid(t.menu));
                s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
            }
        }
        for (i, app) in self.apps.iter().enumerate() {
            let tr = tiles[i];
            let icon_r = Rect::new(tr.x + (tr.w - self.icon) / 2, tr.y, self.icon, self.icon);
            if i == self.sel {
                s.rounded(icon_r.grow(m.p(8.0)), m.f(14.0), accent);
            }
            s.blit(&app.icon, icon_r.x, icon_r.y, b);
        }
        // The one name, under the selected icon: it may reach past its own
        // tile, but not past the panel.
        if let Some(app) = self.apps.get(self.sel)
            && let Some(tr) = tiles.get(self.sel)
        {
            let base = tr.y + self.icon + m.p(6.0) + (m.p(20.0) + asc - desc) / 2;
            draw_centered(s, tr.x + tr.w / 2, base, Face::Regular, m.small, &app.name, sheet_ink, b);
        }
    }
}
