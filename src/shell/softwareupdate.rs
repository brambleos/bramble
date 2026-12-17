use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::Action;
use super::commands::{Ctx, Out, usage_error};
use super::net;
use crate::update::plan::{self, Phase, Release, State};
use crate::update::{self, Download};
use crate::{println, vfs};

const USAGE: &str = "usage: softwareupdate -l | -i [-a] [--restart] | --restart | --status";
const SIG_MAX: usize = 1024;
const SPARE: u64 = 1 << 20;
const STEP: u64 = 1 << 20;

fn say(ctx: &mut Ctx, out: &mut Out, s: &str) {
    if !ctx.emit(out, s.as_bytes()) {
        crate::print!("{s}");
    }
}

fn human(n: u64) -> String {
    if n >= 1 << 20 { format!("{:.1} MB", n as f32 / (1 << 20) as f32) } else { format!("{} KB", n.div_ceil(1024)) }
}

fn base(url: &str) -> String {
    if url.ends_with('/') { url.to_string() } else { format!("{url}/") }
}

fn root_only(ctx: &Ctx, what: &str) -> bool {
    if ctx.ids().0 == 0 {
        return true;
    }
    println!("softwareupdate: only root can {what}; try sudo softwareupdate");
    false
}

fn fetch_release(ctx: &mut Ctx, out: &mut Out, board: &str) -> Result<Release, String> {
    let (url, key) = super::pkg::repo();
    if url.is_empty() {
        return Err(String::from("no repository is set; run pkg repo URL"));
    }
    let at = format!("{}system/{board}/", base(&url));
    say(ctx, out, &format!("Fetching {at}index\n"));
    let index = net::fetch(ctx, &format!("{at}index"), plan::INDEX_MAX).map_err(|e| if e.contains(" 404 ") { format!("the repository has no system releases for {board}") } else { e })?;
    let sig = net::fetch(ctx, &format!("{at}index.sig"), SIG_MAX)?;
    plan::verify_index(&index, &sig, &key, board)
}

fn describe(r: &Release) -> String {
    let notes = if r.notes.is_empty() { String::new() } else { format!(": {}", r.notes) };
    format!("Bramble {} for {} ({}){notes}", r.version, r.board, human(r.total()))
}

fn packages(ctx: &mut Ctx, out: &mut Out) {
    let refresh = ctx.ids().0 == 0;
    match super::pkg::upgradable(ctx, out, refresh) {
        Ok(list) if list.is_empty() => say(ctx, out, "Packages are up to date.\n"),
        Ok(list) => say(ctx, out, &format!("* {} package upgrade{}: {}\n  Install with softwareupdate -i -a, or pkg upgrade.\n", list.len(), if list.len() == 1 { "" } else { "s" }, list.join(", "))),
        Err(e) => say(ctx, out, &format!("Packages: {e}\n")),
    }
}

fn list(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let run = update::running();
    let mut code = 0;
    match update::board() {
        None => say(ctx, out, &format!("Bramble {} starts from QEMU here, not from a card, so there is no system update to look for.\n", run.version)),
        Some(board) => {
            #[cfg(feature = "wyse")]
            let from = match update::record() {
                Ok(Some(r)) => update::slot_word(r.good).to_string(),
                Ok(None) => update::slot_word(plan::Slot::Factory).to_string(),
                Err(e) => e,
            };
            #[cfg(not(feature = "wyse"))]
            let from = update::config().and_then(|c| plan::committed(&c, board)).map_or_else(|e| e, |s| update::slot_word(s).to_string());
            say(ctx, out, &format!("Bramble {} on {board}, started from {from}.\n", run.version));
            let state = update::state().filter(|s| s.board == board);
            if let Some(s) = state.as_ref().filter(|s| s.phase == Phase::Ready) {
                say(ctx, out, &format!("Bramble {} is downloaded and waiting; restart into it with softwareupdate --restart.\n", s.version));
            }
            match fetch_release(ctx, out, board) {
                Ok(r) => {
                    if state.as_ref().is_some_and(|s| r.serial < s.seen) {
                        say(ctx, out, &format!("The repository sent an older system index (serial {}); ignoring it.\n", r.serial));
                        code = 1;
                    } else if plan::newer(&r.version, &run.version) {
                        say(ctx, out, &format!("Software Update found:\n* {}\n  Install with sudo softwareupdate -i --restart.\n", describe(&r)));
                    } else {
                        say(ctx, out, &format!("Bramble {} is up to date.\n", run.version));
                    }
                }
                Err(e) => {
                    if e != "interrupted" {
                        println!("softwareupdate: {e}");
                    }
                    code = 1;
                }
            }
        }
    }
    packages(ctx, out);
    ctx.end(code)
}

fn download(ctx: &mut Ctx, out: &mut Out, url: &str, f: &plan::File, name: &str) -> Result<plan::Staged, String> {
    say(ctx, out, &format!("Downloading the {} ({})", f.role.word(), human(f.size)));
    let mut d = Download::begin(name)?;
    let mut shown = 0u64;
    let r = net::fetch_into(ctx, &format!("{}{}", base(url), f.path), f.size, &mut |ctx, data| {
        d.push(data, &mut || ctx.poll())?;
        if d.size - shown >= STEP {
            shown = d.size;
            let _ = ctx.emit(out, b".");
        }
        Ok(())
    });
    match r {
        Ok(_) => {}
        Err(e) => {
            say(ctx, out, "\n");
            d.abandon();
            return Err(e);
        }
    }
    let staged = d.finish(f, &mut || ctx.poll());
    say(ctx, out, if staged.is_ok() { " verified.\n" } else { "\n" });
    staged
}

fn install(ctx: &mut Ctx, out: &mut Out) -> Result<bool, String> {
    let board = update::board().ok_or(if cfg!(feature = "wyse") {
        "Bramble starts from QEMU here, not from a disk, so there is no system update to install"
    } else {
        "Bramble starts from QEMU here, not from a card, so there is no system update to install"
    })?;
    update::can_try()?;
    let _lock = update::lock()?;
    let before = update::saved_state()?.filter(|s| s.board == board);
    let run = update::running();
    let release = fetch_release(ctx, out, board)?;
    #[cfg(not(feature = "wyse"))]
    let config = update::config()?;
    #[cfg(feature = "wyse")]
    let planned = plan::plan_install_record(update::record()?.as_ref(), before.as_ref(), &release, &run, board);
    #[cfg(not(feature = "wyse"))]
    let planned = plan::plan_install(&config, before.as_ref(), &release, &run, board);
    let slot = match planned {
        Ok(s) => s,
        Err(e) if e.ends_with("is up to date") => {
            say(ctx, out, &format!("{e}.\n"));
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    let free = update::free()?;
    if free < release.total() + SPARE {
        return Err(format!("the {} has {} free but the update needs {}", if cfg!(feature = "wyse") { "disk" } else { "card" }, human(free), human(release.total() + SPARE)));
    }
    say(ctx, out, &format!("Installing Bramble {} for {board} into {} ({}).\n", release.version, update::slot_word(slot), human(release.total())));
    #[cfg(not(feature = "wyse"))]
    if before.as_ref().is_some_and(|s| s.phase == Phase::Ready) {
        update::remove(plan::TRYBOOT)?;
    }
    let (url, _) = super::pkg::repo();
    let mut files = Vec::new();
    for f in &release.files {
        #[cfg(feature = "wyse")]
        let name = slot.wyse_name(f.role);
        #[cfg(not(feature = "wyse"))]
        let name = slot.name(f.role, board);
        files.push(download(ctx, out, &url, f, &name)?);
    }
    #[cfg(not(feature = "wyse"))]
    {
        let tryboot = plan::retarget(&config, board, slot)?;
        update::write(plan::TRYBOOT, tryboot.as_bytes())?;
    }
    let state = State {
        board: board.to_string(),
        phase: Phase::Ready,
        slot,
        version: release.version.clone(),
        serial: release.serial,
        from: run.version.clone(),
        seen: before.as_ref().map_or(0, |s| s.seen).max(release.serial),
        files,
        note: String::new(),
    };
    update::save_state(&state)?;
    say(ctx, out, &format!("Bramble {} is ready. Restart into it with softwareupdate --restart; if it does not start, the {} goes back to Bramble {} by itself.\n", release.version, if cfg!(feature = "wyse") { "disk" } else { "card" }, run.version));
    Ok(true)
}

fn restart(ctx: &mut Ctx, out: &mut Out) -> Result<(), String> {
    let board = update::board().ok_or("Bramble starts from QEMU here, not from a card")?;
    update::can_try()?;
    let _lock = update::lock()?;
    let s = update::saved_state()?.filter(|s| s.board == board && s.phase == Phase::Ready).ok_or("no update is waiting; run softwareupdate -i first")?;
    say(ctx, out, &format!("Checking Bramble {} on the {}...", s.version, if cfg!(feature = "wyse") { "disk" } else { "card" }));
    if let Err(e) = update::staged_ok(&s, board, &mut || ctx.poll()) {
        say(ctx, out, "\n");
        return Err(e);
    }
    say(ctx, out, " ok.\n");
    #[cfg(feature = "wyse")]
    // Arm the slot record now: from this write to the restart the record is
    // the one-shot, and the loader checks the trial against it before it
    // starts the trial. Written before the state; a power cut in between still
    // tries the update once, and `on_boot_slot` knows that start for a trial.
    {
        let k = s.files.iter().find(|f| f.name.ends_with(plan::WYSE_KERNEL)).ok_or("the update has no record of its kernel")?;
        let c = s.files.iter().find(|f| f.name.ends_with(plan::WYSE_CPIO)).ok_or("the update has no record of its firmware")?;
        update::write(plan::RECORD, update::record()?.unwrap_or(plan::Record::fresh()).arm(s.slot, k, c).text().as_bytes())?;
    }
    let trying = State { phase: Phase::Trying, ..s.clone() };
    update::save_state(&trying)?;
    if let Err(e) = update::tryboot() {
        update::save_state(&s)?;
        return Err(e);
    }
    vfs::with(|v| v.sync_all());
    say(ctx, out, &format!("Restarting to try Bramble {}.\n", s.version));
    ctx.action = Some(Action::Reboot);
    Ok(())
}

pub fn softwareupdate(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let (mut do_list, mut do_install, mut all, mut do_restart, mut status) = (false, false, false, false, false);
    for w in a {
        match w.as_str() {
            "-l" | "--list" => do_list = true,
            "-i" | "--install" => do_install = true,
            "-a" | "--all" => all = true,
            "-r" | "--restart" => do_restart = true,
            "--status" => status = true,
            "-ia" | "-ai" => (do_install, all) = (true, true),
            _ => {
                usage_error("softwareupdate", &format!("unknown option {w}"));
                return 2;
            }
        }
    }
    if !(do_list || do_install || do_restart || status) || (all && !do_install) || (do_list && (do_install || do_restart)) {
        println!("{USAGE}");
        return 2;
    }
    if status {
        let t = update::status_text();
        say(ctx, out, &t);
        if !(do_list || do_install || do_restart) {
            return ctx.end(0);
        }
    }
    if do_list {
        return list(ctx, out);
    }
    if !root_only(ctx, if do_install { "install updates" } else { "restart into an update" }) {
        return 1;
    }
    let fail = |ctx: &Ctx, why: &str| {
        if !why.is_empty() && why != "interrupted" {
            println!("softwareupdate: {why}");
        }
        ctx.end(1)
    };
    let mut staged = false;
    if do_install {
        match install(ctx, out) {
            Ok(s) => staged = s,
            Err(e) => return fail(ctx, &e),
        }
        if all {
            say(ctx, out, "Upgrading packages.\n");
            let code = super::pkg::pkg(ctx, &[String::from("upgrade")], None, out);
            if code != 0 {
                return ctx.end(code);
            }
        }
    }
    if do_restart
        && (staged || !do_install || update::state().is_some_and(|s| s.phase == Phase::Ready))
        && let Err(e) = restart(ctx, out)
    {
        return fail(ctx, &e);
    }
    ctx.end(0)
}
