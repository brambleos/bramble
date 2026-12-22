use alloc::vec::Vec;

use super::display::{self, Buffer};
use super::{Desktop, Drag, Mode, Shared, bands};
use crate::gfx::{Rect, Surface, rgb};
use crate::timer;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Layer {
    Window(u32),
    Intro,
    PadBack,
    Pad,
    Dock,
    Anim,
    Banner,
    Tooltip,
    Menubar,
    Menu,
    Spot,
    AppSwitch,
    Alert,
    Ghost,
}

pub(super) const OVERLAYS: [Layer; 10] = [Layer::Dock, Layer::Anim, Layer::Banner, Layer::Tooltip, Layer::Menubar, Layer::Menu, Layer::Spot, Layer::AppSwitch, Layer::Alert, Layer::Ghost];
pub(super) const RETRY_US: u64 = 2_000;
const STEP: i32 = 128;
const POOL_MOST: usize = 4;
const BIG: i64 = 1 << 18;
const HEALTH_US: u64 = 100_000;

type Pool = Vec<(Buffer, u64)>;

fn class(n: i32) -> i32 {
    (n.max(1) + STEP - 1) / STEP * STEP
}

fn area(w: i32, h: i32) -> i64 {
    w as i64 * h as i64
}

fn transient(l: Layer) -> bool {
    matches!(l, Layer::Window(_) | Layer::Anim)
}

fn take_buffer(pool: &mut Pool, w: i32, h: i32, live: &mut Option<u64>) -> Option<Buffer> {
    let (cw, ch) = (class(w), class(h));
    let now = *live.get_or_insert_with(|| display::live().unwrap_or(u64::MAX));
    let best = pool
        .iter()
        .enumerate()
        .filter(|(_, (b, after))| *after <= now && b.w >= cw && b.h >= ch && area(b.w, b.h) <= 2 * area(cw, ch))
        .min_by_key(|(_, (b, _))| area(b.w, b.h))
        .map(|(i, _)| i);
    match best {
        Some(i) => Some(pool.remove(i).0),
        None => Buffer::new(cw, ch).or_else(|| {
            pool.clear();
            Buffer::new(cw, ch)
        }),
    }
}

fn keep_buffers(pool: &mut Pool, retired: Vec<Buffer>, after: u64, screen: Rect, whole: bool) {
    pool.extend(retired.into_iter().map(|b| (b, after)));
    if !whole {
        pool.retain(|(b, _)| 10 * area(b.w, b.h) < 9 * area(screen.w, screen.h));
    }
    while pool.len() > POOL_MOST || pool.iter().map(|(b, _)| area(b.w, b.h)).sum::<i64>() > 2 * area(screen.w, screen.h) {
        pool.remove(0);
    }
}

pub(super) struct PlaneImage {
    layer: Layer,
    rect: Rect,
    key: u64,
    img: Option<Buffer>,
    spare: Option<Buffer>,
    free_at: u64,
    age: Vec<Rect>,
    fresh: bool,
    swapped: bool,
    flags: u32,
}

enum Drawn {
    Nothing,
    Fresh,
    Later,
    NoMemory,
}

impl Desktop {
    pub(super) fn floated(&self, l: Layer) -> bool {
        self.planes.iter().any(|p| p.layer == l)
    }

    pub(super) fn layer_damage(&mut self, l: Layer, r: Rect) {
        if self.floated(l) {
            self.plane_damage.push(r);
            self.planes_dirty = true;
        } else {
            self.add_surface_damage(l, r);
        }
    }

    /// Damage by who made it. The layers that are themselves glass - the bar, the
    /// Dock, the menus, the Apps view, Spotlight, a banner - only alter their own
    /// ink, and what is behind them has not moved, so they leave the scene number
    /// alone and the plates under them stay fresh. Everything else is the desktop
    /// changing and does move it, because that is what the glass has to gather
    /// again. A glass surface that shows its own backdrop - an open menu, a tile
    /// panel - damages the scene itself, before it asks for the plate.
    fn add_surface_damage(&mut self, l: Layer, r: Rect) {
        let ink_only = matches!(l, Layer::Menubar | Layer::Dock | Layer::Menu | Layer::Pad | Layer::PadBack | Layer::Spot | Layer::AppSwitch | Layer::Banner);
        if ink_only {
            self.damage.add_ink(r, self.screen);
        } else {
            self.add_scene_damage(r);
        }
    }

    fn popup_rect(&self, rect: Rect, surface: &Surface, shadow: &crate::gfx::Mask, blur: i32, dy: i32) -> Rect {
        Rect::new(rect.x, rect.y, surface.w, surface.h).union(&Rect::new(rect.x - 2 * blur, rect.y - 2 * blur + dy, shadow.w, shadow.h))
    }

    fn layer_rect(&self, l: Layer) -> Option<Rect> {
        let m = &self.m;
        let r = match l {
            Layer::Intro => {
                self.intro.as_ref()?;
                self.screen
            }
            Layer::PadBack => {
                self.pad_plane()?;
                self.screen
            }
            Layer::Pad => {
                self.pad_plane().filter(|lp| lp.grid_shown())?;
                self.screen
            }
            Layer::Window(id) => {
                let w = self.windows.iter().find(|w| w.id == id && !w.hidden() && !self.veiled(id))?;
                self.shadow_active.bounds(w.frame).union(&self.shadow_inactive.bounds(w.frame)).union(&w.frame)
            }
            Layer::Dock => Rect::new(self.dock_area.x, self.dock_area.y, self.dock_surface.w, self.dock_surface.h),
            Layer::Anim => self.anim.as_ref()?.bbox,
            Layer::Banner => {
                let (r, s, _) = self.banner.as_ref()?;
                let e = (s.w - r.w) / 2;
                Rect::new(r.x - e, r.y - e, s.w, s.h)
            }
            Layer::Tooltip => {
                let (r, s) = self.tooltip.as_ref()?;
                Rect::new(r.x, r.y, s.w, s.h)
            }
            Layer::Menubar => {
                if self.pad_covers() {
                    return None;
                }
                Rect::new(0, 0, self.menubar.w, self.menubar.h)
            }
            Layer::Menu => {
                let menu = self.menu.as_ref()?;
                self.popup_rect(menu.rect, &menu.surface, &menu.shadow, m.p(9.0), m.p(4.0))
            }
            Layer::Spot => {
                let sp = self.spot.as_ref()?;
                self.popup_rect(sp.rect, &sp.surface, &sp.shadow, m.p(16.0), m.p(8.0))
            }
            Layer::AppSwitch => {
                let p = self.appswitch.as_ref().filter(|p| p.open)?;
                self.popup_rect(p.rect, &p.surface, &p.shadow, m.p(16.0), m.p(8.0))
            }
            Layer::Alert => {
                let a = self.alert.as_ref()?;
                self.popup_rect(a.rect, &a.surface, &a.shadow, m.p(16.0), m.p(8.0))
            }
            Layer::Ghost => {
                let g = self.ghost.as_ref()?;
                Rect::new(g.rect.x, g.rect.y, g.surface.w, g.surface.h)
            }
        };
        (!r.is_empty() && !r.intersect(&self.screen).is_empty()).then_some(r)
    }

    pub(super) fn draw_layer(&self, l: Layer, s: &mut Surface, ox: i32, oy: i32, r: Rect) {
        let m = &self.m;
        match l {
            Layer::Intro => {
                if let Some(i) = &self.intro {
                    i.paint(s, r);
                }
            }
            Layer::PadBack => {
                if let Some(lp) = self.pad_plane() {
                    lp.paint_under(s, r);
                }
            }
            Layer::Pad => {
                if let Some(lp) = self.pad_plane() {
                    lp.paint_grid(s, r);
                }
            }
            Layer::Window(id) => {
                let Some(w) = self.windows.iter().find(|w| w.id == id) else { return };
                let focused = self.windows.iter().rev().find(|w| !w.hidden()).map(|w| w.id);
                let shadow = if Some(id) == focused { &self.shadow_active } else { &self.shadow_inactive };
                let f = w.frame.offset(-ox, -oy);
                shadow.draw(s, f, r, self.corners.size, w.opaque());
                self.corners.blit(s, &w.surface, f, r, w.opaque());
            }
            Layer::Dock => s.blit(&self.dock_surface, self.dock_area.x - ox, self.dock_area.y - oy, r),
            Layer::Anim => {
                if let Some(a) = &self.anim {
                    a.draw(s, ox, oy, r);
                }
            }
            Layer::Banner => {
                if let Some((rect, b, _)) = &self.banner {
                    let e = (b.w - rect.w) / 2;
                    s.blit(b, rect.x - e - ox, rect.y - e - oy, r);
                }
            }
            Layer::Tooltip => {
                if let Some((rect, t)) = &self.tooltip {
                    s.blit(t, rect.x - ox, rect.y - oy, r);
                }
            }
            Layer::Menubar => {
                if !self.pad_covers() {
                    // In the old style the bar is a finished band of frost, so the
                    // base plane takes its pixels as they are. In glass the bar
                    // leaves the backdrop open at the wallpaper behind it, and the
                    // bar's pixels have to be blended over the base instead.
                    if self.glass() {
                        s.blit(&self.menubar, -ox, -oy, r);
                    } else {
                        s.copy_from(&self.menubar, -ox, -oy, r);
                    }
                }
            }
            Layer::Menu => {
                if let Some(menu) = &self.menu {
                    let blur = m.p(9.0);
                    s.mask(&menu.shadow, menu.rect.x - 2 * blur - ox, menu.rect.y - 2 * blur + m.p(4.0) - oy, rgb(0, 0, 0), r);
                    s.blit(&menu.surface, menu.rect.x - ox, menu.rect.y - oy, r);
                }
            }
            Layer::Spot => {
                if let Some(sp) = &self.spot {
                    let blur = m.p(16.0);
                    s.mask(&sp.shadow, sp.rect.x - 2 * blur - ox, sp.rect.y - 2 * blur + m.p(8.0) - oy, rgb(0, 0, 0), r);
                    s.blit(&sp.surface, sp.rect.x - ox, sp.rect.y - oy, r);
                }
            }
            Layer::AppSwitch => {
                if let Some(p) = self.appswitch.as_ref().filter(|p| p.open) {
                    let blur = m.p(16.0);
                    s.mask(&p.shadow, p.rect.x - 2 * blur - ox, p.rect.y - 2 * blur + m.p(8.0) - oy, rgb(0, 0, 0), r);
                    s.blit(&p.surface, p.rect.x - ox, p.rect.y - oy, r);
                }
            }
            Layer::Alert => {
                // The Force Quit panel shares this plane with the alert; the
                // two never coexist (Force Quit only opens with no alert).
                if let Some(fq) = &self.force_quit {
                    let blur = m.p(16.0);
                    s.mask(&fq.shadow, fq.rect.x - 2 * blur - ox, fq.rect.y - 2 * blur + m.p(8.0) - oy, rgb(0, 0, 0), r);
                    s.blit(&fq.surface, fq.rect.x - ox, fq.rect.y - oy, r);
                } else if let Some(a) = &self.alert {
                    let blur = m.p(16.0);
                    s.mask(&a.shadow, a.rect.x - 2 * blur - ox, a.rect.y - 2 * blur + m.p(8.0) - oy, rgb(0, 0, 0), r);
                    s.blit(&a.surface, a.rect.x - ox, a.rect.y - oy, r);
                }
            }
            Layer::Ghost => {
                if let Some(g) = &self.ghost {
                    s.blit(&g.surface, g.rect.x - ox, g.rect.y - oy, r);
                }
            }
        }
    }

    pub(super) fn pad_plane(&self) -> Option<&super::launchpad::Launchpad> {
        if !self.gpu || self.pad_planes_off || self.shot.is_some() || !matches!(self.mode, Mode::Desktop) {
            return None;
        }
        match (&self.pad, &self.pad_out) {
            (Some(lp), None) | (None, Some(lp)) if !lp.floats() && lp.split().is_some() => Some(lp),
            _ => None,
        }
    }

    /// The Apps view of the old style takes the whole screen, the menu bar with
    /// it. The one in glass leaves the desktop where it is.
    pub(super) fn pad_covers(&self) -> bool {
        self.pad.as_ref().is_some_and(|lp| !lp.floats())
    }

    fn pad_layer(l: Layer) -> bool {
        matches!(l, Layer::PadBack | Layer::Pad)
    }

    fn in_base(&self, l: Layer, wanted: &[(Layer, Rect)]) -> bool {
        match l {
            Layer::PadBack | Layer::Pad => self.pad_in_base || ((self.pad.is_some() || self.pad_out.is_some()) && !wanted.iter().any(|w| w.0 == Layer::PadBack)),
            Layer::Intro => self.intro.is_some(),
            _ => true,
        }
    }

    fn pad_failed(&mut self) {
        crate::println!("desktop: no memory for the Launchpad planes, so the CPU draws it");
        self.pad_planes_off = true;
        self.planes_dirty = true;
        self.add_damage(self.screen);
    }

    fn layer_flags(&self, l: Layer) -> u32 {
        match l {
            // Glass leaves the bar open at the wallpaper behind it, so this
            // plane has to be blended rather than swapped in.
            Layer::Menubar => if self.glass() { 0 } else { display::OPAQUE },
            Layer::Intro => match self.intro.as_ref().map_or(0, |i| i.alpha()) {
                255 => display::OPAQUE,
                a => display::OPAQUE | display::fade(a),
            },
            Layer::PadBack => match self.pad_plane().map_or(0, |lp| lp.alpha()) {
                255 => display::OPAQUE,
                a => display::OPAQUE | display::fade(a),
            },
            _ => 0,
        }
    }

    fn plan(&self) -> Vec<(Layer, Rect)> {
        let mut out = Vec::new();
        if matches!(self.mode, Mode::Login(_)) && self.intro.is_some() {
            out.push((Layer::Intro, self.screen));
        }
        if let Some(lp) = self.pad_plane() {
            out.push((Layer::PadBack, self.screen));
            if lp.grid_shown() {
                out.push((Layer::Pad, self.screen));
            }
        }
        if matches!(self.mode, Mode::Desktop) {
            if self.pad.is_none()
                && self.pad_out.is_none()
                && self.drag_moved
                && let Some(Drag::Move { id, .. }) = self.drag
                && self.windows.iter().rev().find(|w| !w.hidden()).map(|w| w.id) == Some(id)
                && let Some(r) = self.layer_rect(Layer::Window(id))
                && r.area() * 5 <= self.screen.area() * 3
            {
                out.push((Layer::Window(id), r));
            }
            for l in OVERLAYS {
                if let Some(r) = self.layer_rect(l) {
                    out.push((l, r));
                }
            }
        }
        out
    }

    fn layer_key(&self, l: Layer) -> u64 {
        match l {
            Layer::PadBack => self.pad_plane().map_or(0, |lp| lp.under_key()),
            _ => 0,
        }
    }

    pub(super) fn draw_base(&mut self, rects: &[Rect], floated: &[Layer]) {
        if rects.is_empty() {
            return;
        }
        let Some(mut back) = self.back.take() else { return };
        if (self.pad.is_some() || self.pad_out.is_some()) && matches!(self.mode, Mode::Desktop) && !floated.contains(&Layer::PadBack) {
            self.pad_in_base = true;
        } else if rects.iter().any(|r| r.intersect(&self.screen) == self.screen) {
            self.pad_in_base = false;
        }
        let bands = bands(rects, crate::pool::online());
        {
            let me = Shared(self as *const Desktop);
            let out = Shared(&mut *back as *mut Surface as *const Surface);
            crate::pool::parallel(bands.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), bands[i], floated) });
        }
        display::flush(&back, rects);
        self.back = Some(back);
    }

    fn draw_base_plane(&mut self, rects: &[Rect], floated: &[Layer], promoted: &[Rect], all: &[Layer]) -> Option<bool> {
        if rects.is_empty() && promoted.is_empty() {
            return Some(false);
        }
        let spare = if self.base_front.is_none() {
            let Some(b) = Buffer::new(self.screen.w, self.screen.h) else {
                self.base_failed = true;
                crate::println!("desktop: there is no memory for a second screen buffer; the display engine shows the framebuffer");
                return None;
            };
            Some(b)
        } else {
            None
        };
        let Some(mut back) = self.back.take() else { return Some(false) };
        let mut drawn = rects.to_vec();
        drawn.extend_from_slice(promoted);
        let stale: Vec<Rect> = core::mem::take(&mut self.base_age).into_iter().filter(|a| !drawn.iter().any(|r| r.intersect(a) == *a)).collect();
        let cores = crate::pool::online();
        let out = Shared(&mut *back as *mut Surface as *const Surface);
        if let Some(front) = self.base_front.as_deref() {
            let jobs = bands(&stale, cores);
            let from = Shared(front as *const Surface);
            crate::pool::parallel(jobs.len(), &|i| unsafe { (*(out.get() as *mut Surface)).copy_from(&*from.get(), 0, 0, jobs[i]) });
        }
        for (list, layers) in [(rects, floated), (promoted, all)] {
            if list.is_empty() {
                continue;
            }
            if (self.pad.is_some() || self.pad_out.is_some()) && matches!(self.mode, Mode::Desktop) && !layers.contains(&Layer::PadBack) {
                self.pad_in_base = true;
            } else if list.iter().any(|r| r.intersect(&self.screen) == self.screen) {
                self.pad_in_base = false;
            }
            let jobs = bands(list, cores);
            let me = Shared(self as *const Desktop);
            crate::pool::parallel(jobs.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), jobs[i], layers) });
        }
        let mut touched = drawn.clone();
        touched.extend_from_slice(&stale);
        clean(&back, &touched);
        let old = self.base_front.replace(back);
        self.base_age = if old.is_some() { drawn } else { alloc::vec![self.screen] };
        self.back = old.or(spare);
        Some(true)
    }

    fn paint(&self, layer: Layer, at: Rect, img: &mut Surface, local: &[Rect]) {
        let hull = local.iter().fold(Rect::default(), |h, r| if h.is_empty() { *r } else { h.union(r) });
        if hull.area() >= BIG && hull.area() <= 2 * local.iter().map(|r| r.area()).sum::<i64>() {
            let jobs = bands(&[hull], crate::pool::online());
            let me = Shared(self as *const Desktop);
            let out = Shared(img as *mut Surface as *const Surface);
            crate::pool::parallel(jobs.len(), &|i| unsafe {
                let s = &mut *(out.get() as *mut Surface);
                s.fill(jobs[i], 0);
                (*me.get()).draw_layer(layer, s, at.x, at.y, jobs[i]);
            });
            return;
        }
        for &r in local {
            img.fill(r, 0);
            self.draw_layer(layer, img, at.x, at.y, r);
        }
    }

    fn render_plane(&self, p: &mut PlaneImage, at: Rect, rects: &[Rect], live: &mut Option<u64>, pool: &mut Pool) -> Drawn {
        let local: Vec<Rect> = rects.iter().map(|r| r.intersect(&at).offset(-at.x, -at.y)).filter(|r| !r.is_empty()).collect();
        let Some((w, h)) = p.img.as_ref().map(|i| (i.w, i.h)) else { return Drawn::Nothing };
        if local.is_empty() {
            return Drawn::Nothing;
        }
        if p.spare.as_ref().is_none_or(|s| s.w < at.w || s.h < at.h) {
            p.spare = take_buffer(pool, at.w, at.h, live);
            if p.spare.is_none() {
                return Drawn::NoMemory;
            }
            p.age = alloc::vec![Rect::new(0, 0, w, h)];
        } else if *live.get_or_insert_with(|| display::live().unwrap_or(u64::MAX)) < p.free_at {
            return Drawn::Later;
        }
        let (Some(front), Some(back)) = (p.img.as_ref(), p.spare.as_mut()) else { return Drawn::Nothing };
        let mut touched = local.clone();
        for a in &p.age {
            if !local.iter().any(|l| l.intersect(a) == *a) {
                back.copy_from(front, 0, 0, *a);
                touched.push(*a);
            }
        }
        self.paint(p.layer, at, back, &local);
        clean(back, &touched);
        core::mem::swap(&mut p.img, &mut p.spare);
        p.age = local;
        p.swapped = true;
        Drawn::Fresh
    }

    pub(super) fn gpu_off(&mut self, why: &str) {
        if let Some(front) = &self.base_front {
            display::flush(front, &[self.screen]);
        }
        display::engine_off();
        crate::println!("desktop: back to CPU compositing: {why}");
        self.gpu = false;
        self.planes.clear();
        self.plane_pool.clear();
        self.plane_damage.clear();
        self.base_front = None;
        self.base_age.clear();
        self.base_free_at = 0;
        self.health_at = 0;
        self.add_damage(self.screen);
    }

    pub(super) fn frame_planes(&mut self) {
        let now = timer::now();
        if now >= self.health_at {
            if let Err(why) = display::engine_health() {
                self.gpu_off(&why);
                return;
            }
            self.health_at = now + timer::us_to_ticks(HEALTH_US);
        }
        let want = self.plan();
        let live: Vec<Layer> = self.planes.iter().map(|p| p.layer).collect();
        let kept: Vec<Layer> = want.iter().map(|w| w.0).filter(|l| live.contains(l)).collect();
        let promoted: Vec<Rect> = want.iter().filter(|w| !live.contains(&w.0) && (!Self::pad_layer(w.0) || self.pad_in_base)).map(|w| w.1).collect();
        let redraw = !promoted.is_empty() || !self.damage.rects.is_empty() || live.iter().any(|l| !kept.contains(l));
        if redraw && self.base_front.is_some() && display::live().is_some_and(|live| live < self.base_free_at) {
            self.planes_dirty = true;
            self.plane_retry = true;
            return;
        }
        let mut changed = want.iter().any(|w| !live.contains(&w.0));
        let mut old = core::mem::take(&mut self.planes);
        let mut pool = core::mem::take(&mut self.plane_pool);
        let mut retired: Vec<Buffer> = Vec::new();
        let redo = core::mem::take(&mut self.plane_damage);
        for p in &old {
            if !kept.contains(&p.layer) {
                changed = true;
                if !self.in_base(p.layer, &want) {
                    continue;
                }
                self.add_damage(p.rect);
                if let Some(r) = self.layer_rect(p.layer) {
                    self.add_damage(r);
                }
                for &r in &redo {
                    self.add_damage(r);
                }
                changed = true;
            }
        }
        let rects = self.damage.take();
        let mut dirty = rects.clone();
        dirty.extend_from_slice(&redo);
        let mut skip = kept.clone();
        if !self.pad_in_base && want.iter().any(|w| w.0 == Layer::PadBack) && !skip.contains(&Layer::PadBack) {
            skip.push(Layer::PadBack);
        }
        let all: Vec<Layer> = want.iter().map(|w| w.0).collect();
        let swapped = if self.base_failed { None } else { self.draw_base_plane(&rects, &skip, &promoted, &all) };
        let promoted = if swapped.is_some() { Vec::new() } else { promoted };
        if swapped.is_none() {
            for &r in &promoted {
                self.add_damage(r);
            }
            self.draw_base(&rects, &skip);
        }
        let swapped = swapped.unwrap_or(false);
        let mut images = Vec::with_capacity(want.len());
        let mut live = None;
        for &(layer, rect) in &want {
            let key = self.layer_key(layer);
            let mut p = match old.iter().position(|p| p.layer == layer) {
                Some(i) => old.swap_remove(i),
                None => PlaneImage { layer, rect, key, img: None, spare: None, free_at: 0, age: Vec::new(), fresh: false, swapped: false, flags: 0 },
            };
            p.fresh = false;
            p.swapped = false;
            let flags = self.layer_flags(layer);
            if p.flags != flags {
                p.flags = flags;
                changed = true;
            }
            let fits = p.key == key && p.img.as_ref().is_some_and(|i| i.w >= rect.w && i.h >= rect.h && (transient(layer) || area(i.w, i.h) <= 4 * area(class(rect.w), class(rect.h))));
            if !fits {
                retired.extend(p.img.take());
                retired.extend(p.spare.take());
                p.age.clear();
                p.img = take_buffer(&mut pool, rect.w, rect.h, &mut live);
                let Some(img) = p.img.as_mut() else {
                    if Self::pad_layer(layer) {
                        self.pad_failed();
                        continue;
                    }
                    self.gpu_off("there is no memory for a display plane");
                    return;
                };
                p.rect = rect;
                p.key = key;
                self.paint(layer, rect, img, &[Rect::new(0, 0, rect.w, rect.h)]);
                clean(img, &[Rect::new(0, 0, rect.w, rect.h)]);
                p.fresh = true;
                changed = true;
            } else if (p.rect.w, p.rect.h) != (rect.w, rect.h) {
                match self.render_plane(&mut p, rect, &[rect], &mut live, &mut pool) {
                    Drawn::Fresh => {
                        p.rect = rect;
                        p.fresh = true;
                        changed = true;
                    }
                    Drawn::Later => {
                        self.planes_dirty = true;
                        self.plane_retry = true;
                    }
                    Drawn::Nothing => {}
                    Drawn::NoMemory if Self::pad_layer(layer) => {
                        self.pad_failed();
                        retired.extend(p.img.take());
                        continue;
                    }
                    Drawn::NoMemory => {
                        self.gpu_off("there is no memory for a display plane");
                        return;
                    }
                }
            } else {
                if p.rect != rect {
                    p.rect = rect;
                    changed = true;
                }
                match self.render_plane(&mut p, rect, &dirty, &mut live, &mut pool) {
                    Drawn::Nothing => {}
                    Drawn::Fresh => p.fresh = true,
                    Drawn::Later => {
                        self.plane_damage.extend(dirty.iter().map(|r| r.intersect(&rect)).filter(|r| !r.is_empty()));
                        self.planes_dirty = true;
                        self.plane_retry = true;
                    }
                    Drawn::NoMemory if Self::pad_layer(layer) => {
                        self.pad_failed();
                        retired.extend(p.img.take());
                        continue;
                    }
                    Drawn::NoMemory => {
                        self.gpu_off("there is no memory for a display plane");
                        return;
                    }
                }
            }
            images.push(p);
        }
        for p in old {
            retired.extend(p.img);
            retired.extend(p.spare);
        }
        let mut after = u64::MAX;
        if changed || swapped || images.iter().any(|p| p.fresh) {
            let screen = self.screen;
            let covered = images.iter().any(|p| p.flags & display::OPAQUE != 0 && p.flags & display::FADE == 0 && p.rect.intersect(&screen) == screen);
            let base = self.base_front.as_ref().filter(|_| !covered).map(|b| display::Plane { buffer: b.id, flags: display::OPAQUE, rect: screen });
            let planes: Vec<display::Plane> = base
                .into_iter()
                .chain(images.iter().filter_map(|p| {
                    let img = p.img.as_ref()?;
                    Some(display::Plane { buffer: img.id, flags: p.flags, rect: p.rect })
                }))
                .collect();
            match display::show(&planes) {
                Ok(seq) => {
                    for p in images.iter_mut().filter(|p| p.swapped) {
                        p.free_at = seq;
                    }
                    if swapped {
                        self.base_free_at = seq;
                    }
                    after = seq;
                }
                Err(why) => {
                    self.gpu_off(&why);
                    return;
                }
            }
        }
        let whole = images.iter().any(|p| 10 * p.rect.area() >= 9 * self.screen.area());
        keep_buffers(&mut pool, retired, after, self.screen, whole);
        self.plane_pool = pool;
        if !promoted.is_empty() {
            let all: Vec<Layer> = want.iter().map(|w| w.0).collect();
            let again = self.damage.take();
            self.draw_base(&again, &all);
        }
        self.sim_dirty = true;
        self.planes = images;
    }

    pub(super) fn sim_fade(&mut self) {
        let fading = self.pad.as_ref().or(self.pad_out.as_ref()).is_some_and(|lp| lp.animating() && (0.3..0.7).contains(&lp.level()));
        if self.gpu && !self.plane_retry && !self.planes_dirty && self.fade_checks < 4 && self.floated(Layer::PadBack) && fading {
            self.fade_checks += 1;
            self.sim_dirty = true;
            self.sim_idle();
        }
    }

    pub(super) fn sim_idle(&mut self) {
        if !self.gpu || !self.sim_dirty || matches!(&self.mode, Mode::Login(l) if l.shaking) {
            return;
        }
        self.sim_dirty = false;
        let screen = self.screen;
        if self.check.as_ref().is_none_or(|c| c.w != screen.w || c.h != screen.h) {
            self.check = Buffer::new(screen.w, screen.h);
        }
        let Some(mut check) = self.check.take() else { return };
        let bands = bands(&[screen], crate::pool::online());
        {
            let me = Shared(self as *const Desktop);
            let out = Shared(&mut *check as *mut Surface as *const Surface);
            crate::pool::parallel(bands.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), bands[i], &[]) });
        }
        display::sim_check(&check);
        self.check = Some(check);
    }
}

fn clean(s: &Surface, rects: &[Rect]) {
    let jobs = bands(rects, crate::pool::online());
    let at = Shared(s as *const Surface);
    crate::pool::parallel(jobs.len(), &|i| unsafe { display::clean(&*at.get(), jobs[i]) });
}
