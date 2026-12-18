//! The `igd` command: a root-only, read-only look at the Intel display engine
//! on the Wyse board, and a dry run of the writes the first adoption would
//! make.  The display is the Gemini Lake IGD at `0000:00:02.0`; the module is
//! Wyse-only, like the command row that calls it.
//!
//! `igd probe` reads the engine without writing a register, prints the dump
//! and the summary, runs the Phase-1 dry run into the same output, and saves
//! it all to `igd-probe.log` — one command, one file.  `igd plan` shows just
//! the dry run.  Both refuse to do anything but read the device, and the
//! dry run's writes go to a recording window, so the first real flip can be
//! checked by eye first.

use super::commands::{Ctx, Out};
use crate::console;
use crate::framebuffer::Framebuffer;
use crate::igd;
use crate::pci;
use crate::vfs;
use alloc::format;
use alloc::string::{String, ToString};

/// `igd probe | plan | try` — read the display engine, preview the writes the
/// first flip makes, or run the display trial that makes them.
pub fn igd(ctx: &mut Ctx, args: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    if ctx.user.uid != 0 {
        ctx.emit(out, b"igd: must be root\n");
        return 1;
    }
    let Some(sub) = args.first() else {
        ctx.emit(
            out,
            b"usage: igd probe | plan | try [cursor|flip|all] [SECONDS]\n  probe  read the engine's registers (root), save the result\n  plan   preview the writes the first flip makes (root), without making them\n  try    move the pointer and flip pictures for real (root), then give the screen back\n",
        );
        return 1;
    };
    match sub.as_str() {
        "probe" => probe(ctx, out),
        "plan" => plan(ctx, out),
        "try" => trial(ctx, out, &args[1..]),
        other => {
            ctx.emit(out, format!("igd: unknown subcommand {other}\n").as_bytes());
            1
        }
    }
}

/// The display engine, ready to read: the MMIO window over BAR0 (the MMIO and
/// GGTT alias both live in its 16 MB), its device id and revision, and the
/// GMADR (BAR2) window the framebuffer is addressed through — `None` when the
/// board left BAR2 unassigned.
struct Ready {
    mmio: igd::Mmio,
    dev: u16,
    revision: u8,
    gmadr: Option<igd::Gmadr>,
}

/// Find the display at 0000:00:02.0 and prove it is the one this driver reads,
/// or say why not.  The device id and revision come straight from the config
/// space that discovery already read, so nothing is read twice.
fn find(ctx: &mut Ctx, out: &mut Out) -> Option<Ready> {
    // The IGD sits at 0000:00:02.0 on the Wyse board; take the display-class
    // function at that slot with the Intel vendor, if the scan found it.
    let Some(f) = pci::find_class(0x03)
        .find(|f| f.bus == 0 && f.dev == 2 && f.func == 0 && f.vendor == 0x8086)
    else {
        ctx.emit(out, b"igd: no Intel display at 0000:00:02.0\n");
        return None;
    };
    let vendor = f.vendor;
    let device = f.device;
    let class = f.class;
    let dev = match igd::check_device(vendor, device, class) {
        igd::DeviceCheck::Ok(id) => id,
        igd::DeviceCheck::NotGeminiLake(id) => {
            ctx.emit(
                out,
                format!("igd: the display at 0000:00:02.0 is 8086:{:04x}, not a Gemini Lake (0x3184/0x3185); refusing\n", id).as_bytes(),
            );
            return None;
        }
        igd::DeviceCheck::None => {
            ctx.emit(out, b"igd: the function at 0000:00:02.0 is not an Intel display device\n");
            return None;
        }
    };

    let bar = &f.bars[0];
    if !bar.memory() || !bar.assigned() || bar.size == 0 {
        ctx.emit(out, b"igd: the display BAR0 is not assigned; cannot read the engine\n");
        return None;
    }
    if !pci::map_window(bar.addr, bar.size) {
        ctx.emit(out, b"igd: the display BAR0 is not mapped; cannot read the engine\n");
        return None;
    }
    // BAR2 (GMADR) is the window the framebuffer is addressed through; the
    // plane holds an offset from its base, not the physical address.  Kept
    // 64-bit, since a window above 4 GB must not be cut to 32 bits.
    let gmadr = f.bars
        .get(2)
        .filter(|b| b.memory() && b.assigned() && b.size != 0)
        .map(|b| igd::Gmadr { base: b.addr, size: b.size });
    // Safety: `map_window` just proved the window is mapped, uncached and
    // reachable; BAR0's first 2 MB are the display engine's MMIO registers.
    let mmio = unsafe { igd::Mmio::new(bar.addr as usize) };
    Some(Ready { mmio, dev, revision: f.revision, gmadr })
}

/// The kernel's own picture memory as the summary compares it against the
/// plane the firmware scans out; the physical base is kept 64-bit.
fn fb_geom(fb: &Framebuffer) -> Option<igd::FbGeom> {
    (fb.width != 0).then_some(igd::FbGeom {
        addr: fb.base as u64,
        width: fb.width as u16,
        height: fb.height as u16,
        stride: fb.pitch as u32,
    })
}

/// `igd try [cursor|flip|all] [SECONDS]`: the trial, the one subcommand that writes.
/// Default `all` and 20 seconds.  Nothing at boot reaches this line, and nothing the
/// arguments do not ask for happens: the driver refuses, tells you why, and gives back
/// whatever it took.  The report is printed and saved by the driver, from here.
fn trial(ctx: &mut Ctx, out: &mut Out, args: &[String]) -> i32 {
    use crate::igd::kern;
    use crate::igd::trial::{DEFAULT_SECONDS, MAX_SECONDS, Want};
    let mut want = Want { cursor: true, flip: true, seconds: DEFAULT_SECONDS };
    let mut bad: Option<String> = None;
    let mut rest = args.iter().peekable();
    // The first argument is the half to run, unless it is a number of seconds, in
    // which case it is that and the half is `all`.  Anything else is the user's
    // mistake and is said as one line.
    if let Some(first) = rest.next() {
        match first.as_str() {
            "cursor" => want.flip = false,
            "flip" => want.cursor = false,
            "all" => {}
            other => match other.parse::<u64>() {
                Ok(n) => want.seconds = n,
                Err(_) => bad = Some(first.clone()),
            },
        }
    }
    if let Some(second) = rest.next() {
        match (bad.is_none(), second.parse::<u64>()) {
            (true, Ok(n)) => want.seconds = n,
            (true, Err(_)) => {
                bad = Some(second.clone());
            }
            _ => {}
        }
    }
    if rest.next_if(|_| true).is_some() {
        bad = Some("too many arguments".to_string());
    }
    if bad.is_none() && (want.seconds == 0 || want.seconds > MAX_SECONDS) {
        bad = Some(format!("{}, which is not between 1 and {MAX_SECONDS} seconds", want.seconds));
    }
    if !want.cursor && !want.flip {
        bad = Some("neither the pointer nor the flips".to_string());
    }
    if let Some(bad) = bad {
        ctx.emit(out, format!("igd try: `{bad}` is not cursor, flip, all, or a number of seconds\n").as_bytes());
        return 1;
    }
    // Both jobs go through one borrow of the shell's context, which is what
    // `kern::Pump` is for.
    let mut pump = Pump { ctx, out };
    kern::run(want, &mut pump)
}

/// The command's output and its wait, as the trial asked for them.  A ^C asks the trial
/// to stop; it does not perform the restore, which was never the command's job — the
/// timer interrupt does that, with or without this loop.
struct Pump<'a, 'b> {
    ctx: &'a mut Ctx<'b>,
    out: &'a mut Out,
}

impl crate::igd::kern::Pump for Pump<'_, '_> {
    fn say(&mut self, text: &str) {
        self.ctx.emit(self.out, text.as_bytes());
    }

    fn sleep_to(&mut self, until: u64) {
        self.ctx.sleep_until(until);
        if self.ctx.interrupted {
            crate::igd::kern::stop();
        }
    }
}

/// `igd probe`: read the engine, print the dump and the summary, run the
/// Phase-1 dry run into the same output, and save it all to `igd-probe.log`.
/// One command and one file: what the firmware is doing and what the first
/// flip would change.
fn probe(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let Some(mut ready) = find(ctx, out) else {
        return 1;
    };
    let fb_geom = fb_geom(&console::framebuffer());

    let mut text = String::new();
    let ok = igd::probe(&mut ready.mmio, &mut text).is_ok()
        && igd::summary(
            &mut ready.mmio,
            ready.dev,
            ready.revision,
            fb_geom.as_ref(),
            ready.gmadr.as_ref(),
            &mut text,
        )
        .is_ok();
    if !ok {
        ctx.emit(out, b"igd: the probe could not be written\n");
        return 1;
    }

    // The Phase-1 dry run, into the same output, after the summary.  The
    // plane's new address is the graphics address: the framebuffer's offset
    // from the GMADR base, not the physical one.
    match (fb_geom, ready.gmadr) {
        (Some(fb), Some(g)) => match igd::gmadr_offset(&fb, &g) {
            Some(new_surf) => {
                let mut rec = igd::Rec::new(&mut ready.mmio);
                let params = igd::PlanParams { new_surf, cursor_base: 0, cursor_pos: (0, 0), events: None };
                let _ = igd::plan(&mut rec, &params, &mut text);
            }
            None => {
                text.push_str(
                    "igd plan: the kernel framebuffer is outside the GMADR window; the first flip would need a GGTT mapping, which Phase 1 does not do yet\n",
                );
            }
        },
        (Some(_), None) => {
            text.push_str("igd plan: the GMADR (BAR2) window is not assigned; cannot address the picture\n");
        }
        (None, _) => {
            text.push_str("igd plan: no kernel framebuffer attached; nothing to adopt\n");
        }
    }

    ctx.emit(out, text.as_bytes());

    // Saved the way the boot log is, in the system folder of the volume this
    // machine started from, and named as another computer shows it.
    let saved = vfs::with(|v| v.save("igd-probe.log", text.as_bytes())).unwrap_or(Err(vfs::Error::NotFound));
    match saved {
        Ok(()) => {
            let label = vfs::boot_label();
            let disk = if label.is_empty() { "the disk Bramble started from" } else { label.as_str() };
            ctx.emit(out, format!("igd: saved as {}/igd-probe.log on {disk}\n", vfs::SYSTEM_DIR).as_bytes());
            0
        }
        Err(e) => {
            ctx.emit(out, format!("igd: igd-probe.log was not saved: {}\n", e.text()).as_bytes());
            1
        }
    }
}

/// `igd plan`: preview, without making, the writes the first adoption would.
/// The plane's new address is the graphics address (the framebuffer's offset
/// from the GMADR base); when the framebuffer is outside that window the first
/// flip would need a GGTT mapping, which Phase 1 does not do yet — refuse with
/// the reason.
fn plan(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let Some(mut ready) = find(ctx, out) else {
        return 1;
    };
    let Some(fb) = fb_geom(&console::framebuffer()) else {
        ctx.emit(out, b"igd plan: no kernel framebuffer attached; nothing to adopt\n");
        return 1;
    };
    let Some(g) = ready.gmadr else {
        ctx.emit(out, b"igd plan: the GMADR (BAR2) window is not assigned; cannot address the picture\n");
        return 1;
    };
    let Some(new_surf) = igd::gmadr_offset(&fb, &g) else {
        ctx.emit(
            out,
            format!(
                "igd plan: the kernel framebuffer (phys {:#x}) is outside the GMADR window (BAR2 {:#x}, size {:#x}); the first flip would need a GGTT mapping, which Phase 1 does not do yet\n",
                fb.addr, g.base, g.size
            )
            .as_bytes(),
        );
        return 1;
    };
    let mut rec = igd::Rec::new(&mut ready.mmio);
    let params = igd::PlanParams { new_surf, cursor_base: 0, cursor_pos: (0, 0), events: None };
    let mut text = String::new();
    let rc = igd::plan(&mut rec, &params, &mut text);
    ctx.emit(out, text.as_bytes());
    match rc {
        Ok(()) => 0,
        Err(_) => 1,
    }
}
