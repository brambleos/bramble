use alloc::vec::Vec;

use super::display::{self, Buffer};
use super::{Desktop, Drag, Mode, Shared, bands};
use crate::gfx::{Rect, Surface, rgb, rgba};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Layer {
    Window(u32),
    Dock,
    Anim,
    Banner,
    Tooltip,
    Menubar,
    Menu,
    Spot,
    Alert,
    Ghost,
}

pub(super) const OVERLAYS: [Layer; 9] = [Layer::Dock, Layer::Anim, Layer::Banner, Layer::Tooltip, Layer::Menubar, Layer::Menu, Layer::Spot, Layer::Alert, Layer::Ghost];

pub(super) struct PlaneImage {
    layer: Layer,
    rect: Rect,
    key: u64,
    img: Option<Buffer>,
    fresh: bool,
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
            self.add_damage(r);
        }
    }

    fn popup_rect(&self, rect: Rect, surface: &Surface, shadow: &crate::gfx::Mask, blur: i32, dy: i32) -> Rect {
        Rect::new(rect.x, rect.y, surface.w, surface.h).union(&Rect::new(rect.x - 2 * blur, rect.y - 2 * blur + dy, shadow.w, shadow.h))
    }

    fn layer_rect(&self, l: Layer) -> Option<Rect> {
        let m = &self.m;
        let r = match l {
            Layer::Window(id) => {
                let w = self.windows.iter().find(|w| w.id == id && !w.hidden() && !self.veiled(id))?;
                self.shadow_active.bounds(w.frame).union(&self.shadow_inactive.bounds(w.frame)).union(&w.frame)
            }
            Layer::Dock => Rect::new(self.dock_area.x, self.dock_area.y, self.dock_surface.w, self.dock_surface.h),
            Layer::Anim => self.anim.as_ref()?.bbox,
            Layer::Banner => {
                let (r, s, _) = self.banner.as_ref()?;
                Rect::new(r.x, r.y, s.w, s.h).union(&Rect::new(r.x + m.p(2.0), r.bottom(), r.w - m.p(4.0), m.p(2.0)))
            }
            Layer::Tooltip => {
                let (r, s) = self.tooltip.as_ref()?;
                Rect::new(r.x, r.y, s.w, s.h)
            }
            Layer::Menubar => {
                if self.pad.is_some() {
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
                    let rect = rect.offset(-ox, -oy);
                    if !rect.grow(2 * m.p(8.0)).intersect(&r).is_empty() {
                        s.blend_fill(Rect::new(rect.x + m.p(2.0), rect.bottom(), rect.w - m.p(4.0), m.p(2.0)).intersect(&r), rgba(0, 0, 0, 30));
                        s.blit(b, rect.x, rect.y, r);
                    }
                }
            }
            Layer::Tooltip => {
                if let Some((rect, t)) = &self.tooltip {
                    s.blit(t, rect.x - ox, rect.y - oy, r);
                }
            }
            Layer::Menubar => {
                if self.pad.is_none() {
                    s.copy_from(&self.menubar, -ox, -oy, r);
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
            Layer::Alert => {
                if let Some(a) = &self.alert {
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

    fn plan(&self) -> Vec<(Layer, Rect)> {
        let mut out = Vec::new();
        if matches!(self.mode, Mode::Desktop) {
            if self.pad.is_none()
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

    fn layer_key(&self, _l: Layer) -> u64 {
        0
    }

    pub(super) fn draw_base(&mut self, rects: &[Rect], floated: &[Layer]) {
        if rects.is_empty() {
            return;
        }
        let Some(mut back) = self.back.take() else { return };
        let bands = bands(rects, crate::pool::online());
        {
            let me = Shared(self as *const Desktop);
            let out = Shared(&mut *back as *mut Surface as *const Surface);
            crate::pool::parallel(bands.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), bands[i], floated) });
        }
        display::flush(&back, rects);
        self.back = Some(back);
    }

    fn render_plane(&self, p: &mut PlaneImage, rects: &[Rect]) {
        let Some(img) = p.img.as_mut() else { return };
        for r in rects {
            let local = r.intersect(&p.rect).offset(-p.rect.x, -p.rect.y);
            if local.is_empty() {
                continue;
            }
            img.fill(local, 0);
            self.draw_layer(p.layer, img, p.rect.x, p.rect.y, local);
            p.fresh = true;
        }
    }

    pub(super) fn gpu_off(&mut self, why: &str) {
        display::engine_off();
        crate::println!("desktop: back to CPU compositing: {why}");
        self.gpu = false;
        self.planes.clear();
        self.plane_damage.clear();
        self.add_damage(self.screen);
    }

    pub(super) fn frame_planes(&mut self) {
        if let Err(why) = display::engine_health() {
            self.gpu_off(&why);
            return;
        }
        let want = self.plan();
        let live: Vec<Layer> = self.planes.iter().map(|p| p.layer).collect();
        let kept: Vec<Layer> = want.iter().map(|w| w.0).filter(|l| live.contains(l)).collect();
        let promoted: Vec<Rect> = want.iter().filter(|w| !live.contains(&w.0)).map(|w| w.1).collect();
        let mut changed = !promoted.is_empty();
        let mut old = core::mem::take(&mut self.planes);
        let redo = core::mem::take(&mut self.plane_damage);
        for p in &old {
            if !kept.contains(&p.layer) {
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
        if !promoted.is_empty() {
            for &r in &promoted {
                self.add_damage(r);
            }
        }
        self.draw_base(&rects, &kept);
        let mut images = Vec::with_capacity(want.len());
        for &(layer, rect) in &want {
            let key = self.layer_key(layer);
            let mut p = match old.iter().position(|p| p.layer == layer) {
                Some(i) => old.swap_remove(i),
                None => PlaneImage { layer, rect, key, img: None, fresh: false },
            };
            p.fresh = false;
            if p.img.as_ref().is_none_or(|i| i.w != rect.w || i.h != rect.h) || p.key != key {
                p.img = Buffer::new(rect.w, rect.h);
                if p.img.is_none() {
                    self.gpu_off("there is no memory for a display plane");
                    return;
                }
                p.rect = rect;
                p.key = key;
                self.render_plane(&mut p, &[rect]);
                changed = true;
            } else {
                if p.rect != rect {
                    p.rect = rect;
                    changed = true;
                }
                self.render_plane(&mut p, &dirty);
            }
            images.push(p);
        }
        drop(old);
        if changed || images.iter().any(|p| p.fresh) {
            let planes: Vec<display::Plane> = images
                .iter()
                .filter_map(|p| {
                    let img = p.img.as_ref()?;
                    let flags = if p.layer == Layer::Menubar { display::OPAQUE } else { 0 } | if p.fresh { display::FRESH } else { 0 };
                    Some(display::Plane { buffer: img.id, flags, rect: p.rect })
                })
                .collect();
            if let Err(why) = display::show(&planes) {
                self.gpu_off(&why);
                return;
            }
        }
        if !promoted.is_empty() {
            let all: Vec<Layer> = want.iter().map(|w| w.0).collect();
            let again = self.damage.take();
            self.draw_base(&again, &all);
        }
        self.sim_dirty = true;
        self.planes = images;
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
