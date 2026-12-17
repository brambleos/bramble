use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::files::Table;
use super::users::wipe;
use crate::accounts::{self, Account};
use crate::app::{PERM_DRIVES, PERM_SEALED};
use crate::prefs;
#[cfg(not(feature = "wyse"))]
use crate::winserver::assoc;
use crate::netfs::{self, Error, Kind, Options, Owner, Proto, Url, Wait, keychain};
use crate::sync::SpinLock;
use crate::{net, timer, vfs};

const JOBS_MAX: usize = 16;
const KEEP_US: u64 = 120_000_000;

enum Work {
    Connect { url: Url, opts: Options, remember: bool },
    Shares { url: Url },
}

struct Job {
    id: u64,
    uid: u32,
    owner: Owner,
    work: Option<Work>,
    cancel: bool,
    result: Option<String>,
    at: u64,
}

static JOBS: SpinLock<Vec<Job>> = SpinLock::new(Vec::new());
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn flag(on: bool) -> u8 {
    u8::from(on)
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c.is_control() { ' ' } else { c }).collect()
}

fn volumes() -> String {
    let mut out = String::new();
    for v in vfs::with(|fs| fs.volumes()).unwrap_or_default() {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            clean(&v.path),
            clean(&v.name),
            clean(v.kind),
            clean(&v.model),
            clean(&v.device),
            v.total,
            v.free,
            flag(v.read_only),
            flag(v.system),
            v.health.as_deref().map(clean).unwrap_or_default(),
            v.checked.as_deref().map(clean).unwrap_or_default()
        ));
    }
    out
}

fn disks() -> String {
    let mut out = String::new();
    for d in crate::block::list() {
        out.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", d.id, clean(&d.name), clean(&d.model), flag(d.removable), flag(d.system), d.block_size, d.blocks, flag(d.read_only)));
    }
    out
}

fn volume(path: &str) -> Option<vfs::Id> {
    vfs::with(|fs| fs.volumes().into_iter().find(|v| v.path == path).map(|v| v.id)).flatten()
}

fn apps(path: &str, home: &str) -> String {
    // The app associations live with the window server, which this
    // machine does not have yet; there is nothing to list.
    #[cfg(feature = "wyse")]
    { let _ = (path, home); String::new() }
    #[cfg(not(feature = "wyse"))]
    {
        let all = assoc::apps(Some(home));
        let e = assoc::ext(path);
        let def = assoc::default_for(&all, &e).map(|a| a.path.clone());
        let mut out = String::new();
        let handlers: Vec<&assoc::AppEntry> = assoc::handlers(&all, &e);
        let picked = assoc::chosen(&e).and_then(|p| all.iter().find(|a| a.window && a.path == p && !handlers.iter().any(|h| h.path == a.path)));
        for a in handlers.iter().copied().chain(picked) {
            out.push_str(&format!("{}\t{}\t{}\n", clean(&a.path), clean(&a.title), flag(def.as_deref() == Some(a.path.as_str()))));
        }
        out
    }
}

fn eject(path: &str, uid: u32) -> String {
    let point = path.trim_end_matches('/');
    if netfs::mounts().iter().any(|m| m.point == point) {
        return match netfs::unmount(point, uid) {
            Ok(at) => format!("ok\t{} was disconnected", clean(&at)),
            Err(e) if e.kind == Kind::Denied => String::from("err\tPermission"),
            Err(e) if e.kind == Kind::Busy => String::from("err\tBusy"),
            Err(_) => String::from("err\tIo"),
        };
    }
    match volume(path).map(|id| vfs::with(|fs| fs.eject(id))) {
        Some(Some(Ok(msg))) => format!("ok\t{}", clean(&msg)),
        Some(Some(Err(e))) => format!("err\t{e:?}"),
        Some(None) => String::from("err\tBusy"),
        None => String::from("err\tNotFound"),
    }
}

fn failed(e: &Error) -> String {
    format!("err\t{:?}\t{}", e.kind, clean(&e.text))
}

fn scrub(url: &mut Url) {
    if let Some(p) = url.password.take() {
        wipe(p);
    }
}

fn start(arg: &str, me: &Account, connect: bool) -> String {
    let mut lines = arg.split('\n');
    let target = lines.next().unwrap_or("").trim();
    let name = lines.next().unwrap_or("").trim();
    let secret = lines.next().unwrap_or("");
    let flags: Vec<&str> = lines.next().unwrap_or("").split(',').map(str::trim).collect();
    let mut url = match netfs::parse_url(target) {
        Ok(u) => u,
        Err(e) => return failed(&e),
    };
    let mut opts = Options::default();
    if flags.contains(&"guest") {
        scrub(&mut url);
        url.user = None;
        url.domain.clear();
        opts.guest = true;
    } else {
        if !name.is_empty() {
            let (domain, user) = name.split_once(['\\', ';']).unwrap_or(("", name));
            url.domain = domain.to_string();
            url.user = Some(user.to_string());
        }
        if !secret.is_empty() {
            scrub(&mut url);
            url.password = Some(secret.to_string());
        }
    }
    let now = timer::now();
    let keep = timer::us_to_ticks(KEEP_US);
    let mut jobs = JOBS.lock();
    jobs.retain(|j| j.result.is_none() || now.saturating_sub(j.at) < keep);
    if jobs.len() >= JOBS_MAX {
        drop(jobs);
        scrub(&mut url);
        return String::from("err\tBusy\ttoo many connections are waiting; try again in a moment");
    }
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    let work = if connect { Work::Connect { url, opts, remember: flags.contains(&"remember") } } else { Work::Shares { url } };
    jobs.push(Job { id, uid: me.uid, owner: Owner::of(me), work: Some(work), cancel: false, result: None, at: now });
    format!("job\t{id}")
}

fn shares_text(url: &Url, owner: &Owner, w: Wait) -> Result<String, Error> {
    let mut out = String::from("ok\n");
    match url.proto {
        Proto::Smb => {
            for s in netfs::shares_with(url, owner, w)? {
                out.push_str(&format!("share\t{}\t{}\t{}\t{}\n", clean(&s.name), s.kind_name(), clean(&s.comment), flag(s.hidden() || !s.disk())));
            }
        }
        Proto::Nfs => {
            let mut o = Options::default();
            o.apply(&url.query)?;
            for (dir, groups) in netfs::exports(&url.host, o.rpc_port, w)? {
                let who = if groups.is_empty() { String::from("Everyone") } else { groups.join(" ") };
                out.push_str(&format!("share\t{}\tExport\t{}\t0\n", clean(&dir), clean(&who)));
            }
        }
    }
    Ok(out)
}

fn run(work: Work, owner: &Owner, w: Wait) -> String {
    match work {
        Work::Connect { mut url, opts, remember } => {
            let r = netfs::connect_with(&url, &opts, owner, remember, w);
            scrub(&mut url);
            match r {
                Ok(point) => format!("ok\t{}", clean(&point)),
                Err(e) => failed(&e),
            }
        }
        Work::Shares { mut url } => {
            let r = shares_text(&url, owner, w);
            scrub(&mut url);
            r.unwrap_or_else(|e| failed(&e))
        }
    }
}

pub fn step(tick: &mut dyn FnMut(u64)) {
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let next = JOBS.lock().iter_mut().find(|j| j.work.is_some() && !j.cancel).and_then(|j| Some((j.id, j.owner.clone(), j.work.take()?)));
    if let Some((id, owner, work)) = next {
        let mut wait = |until: u64| {
            tick(until);
            JOBS.lock().iter().find(|j| j.id == id).is_none_or(|j| j.cancel)
        };
        let result = run(work, &owner, &mut wait);
        let now = timer::now();
        if let Some(j) = JOBS.lock().iter_mut().find(|j| j.id == id) {
            j.result = Some(result);
            j.at = now;
        }
    }
    RUNNING.store(false, Ordering::Release);
}

fn job_id(arg: &str) -> u64 {
    arg.trim().parse().unwrap_or(0)
}

fn poll(arg: &str, uid: u32) -> String {
    let id = job_id(arg);
    let mut jobs = JOBS.lock();
    let Some(i) = jobs.iter().position(|j| j.id == id && j.uid == uid) else { return String::from("err\tGone\tthe request is no longer known") };
    match jobs[i].result.take() {
        Some(r) => {
            jobs.remove(i);
            r
        }
        None => String::from("pending"),
    }
}

fn cancel(arg: &str, uid: u32) -> String {
    let id = job_id(arg);
    let mut jobs = JOBS.lock();
    let Some(j) = jobs.iter_mut().find(|j| j.id == id && j.uid == uid) else { return String::from("err") };
    j.cancel = true;
    if let Some(work) = j.work.take() {
        let (Work::Connect { mut url, .. } | Work::Shares { mut url }) = work;
        scrub(&mut url);
        j.result = Some(String::from("err\tInterrupted\tcancelled"));
        j.at = timer::now();
    }
    String::from("ok")
}

fn network() -> String {
    let mut out = String::new();
    for s in netfs::browse_now() {
        let services: Vec<String> = s.services.iter().map(|(k, p)| format!("{k}:{p}")).collect();
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            clean(&s.name),
            clean(&s.host),
            s.addr.map(net::show).unwrap_or_default(),
            s.port,
            services.join(","),
            s.model.as_deref().map(clean).unwrap_or_default(),
            s.path.as_deref().map(clean).unwrap_or_default()
        ));
    }
    out
}

fn saved(arg: &str, me: &Account) -> String {
    let Ok(url) = netfs::parse_url(arg) else { return String::new() };
    let server = url.server();
    let list = keychain::list(&Owner::of(me)).unwrap_or_default();
    list.into_iter().filter(|(s, _)| *s == server).map(|(_, u)| format!("{}\n", clean(&u))).collect()
}

fn forget(arg: &str, me: &Account) -> String {
    let (target, user) = arg.split_once('\n').unwrap_or((arg, ""));
    let url = match netfs::parse_url(target) {
        Ok(u) => u,
        Err(e) => return failed(&e),
    };
    let user = user.trim();
    match keychain::forget(&Owner::of(me), &url.server(), (!user.is_empty()).then_some(user)) {
        Ok(n) => format!("ok\t{n}"),
        Err(e) => format!("err\tIo\t{}", clean(e)),
    }
}

fn mount_info(point: &str) -> String {
    let point = point.trim_end_matches('/');
    let Some(m) = netfs::mounts().into_iter().find(|m| m.point == point) else { return String::new() };
    let owner = accounts::by_uid(m.owner).map_or_else(|| m.owner.to_string(), |a| a.name.to_string());
    let parts: Vec<&str> = m.detail.split(", ").collect();
    format!(
        "url\t{}\nproto\t{}\nuser\t{}\nowner\t{}\nonline\t{}\nprotocol\t{}\nsigned\t{}\nencrypted\t{}\nguest\t{}\ndetail\t{}\n",
        clean(&m.url),
        if m.proto == Proto::Smb { "smb" } else { "nfs" },
        clean(&m.user),
        clean(&owner),
        flag(m.online),
        clean(parts.first().copied().unwrap_or("")),
        flag(parts.contains(&"signed")),
        flag(parts.contains(&"encrypted")),
        flag(parts.contains(&"guest") || (m.proto == Proto::Smb && m.user.is_empty())),
        clean(&m.detail)
    )
}

pub fn handle(req: &str, user: &Account, table: &Table) -> Option<String> {
    let (verb, arg) = req.split_once(' ').unwrap_or((req, ""));
    let me = accounts::by_uid(table.uid()).unwrap_or(*user);
    let shares = table.permissions & PERM_DRIVES != 0 && table.permissions & PERM_SEALED == 0;
    let may = |p: &str, w: bool| table.may(p, w);
    Some(match verb {
        "gen" => format!("{}", vfs::generation()),
        "volumes" => volumes(),
        "disks" => disks(),
        "usage" => {
            let (a, b, c, d) = vfs::with(|fs| fs.usage()).unwrap_or_default();
            format!("{a} {b} {c} {d}")
        }
        "clock" => String::from(if prefs::get().clock_24h { "24" } else { "12" }),
        "eject" if may(arg, false) => eject(arg, me.uid),
        "firstaid" if may(arg, false) => match volume(arg).map(|id| vfs::with(|fs| fs.first_aid(id))) {
            Some(Some(Ok(report))) => format!("ok\t{report}"),
            Some(Some(Err(e))) => format!("err\t{e}"),
            Some(None) => String::from("err\tthe disk is busy"),
            None => String::from("err\tthe disk is gone"),
        },
        "attach" if shares => match arg.parse::<u32>().ok() {
            Some(id) => match vfs::attach(id) {
                Ok(where_) => format!("ok\tdisk {id} is mounted at {where_}"),
                Err(e) => format!("err\t{e}"),
            },
            None => String::from("err\tusage: files attach DISK-ID"),
        },
        "apps" => apps(arg, user.home),
        // Without the window server there are no associations to remember.
        #[cfg(not(feature = "wyse"))]
        "always" => {
            let (e, app) = arg.split_once('\t')?;
            assoc::remember(e, app);
            crate::println!("desktop: .{e} files now open with {app}");
            String::new()
        }
        "wallpaper" if may(arg, false) => {
            prefs::update(|p| p.wallpaper = prefs::Wallpaper::Image(String::from(arg)));
            String::new()
        }
        "network" if shares => network(),
        "connect" if shares => start(arg, &me, true),
        "shares" if shares => start(arg, &me, false),
        "job" if shares => poll(arg, me.uid),
        "cancel" if shares => cancel(arg, me.uid),
        "saved" if shares => saved(arg, &me),
        "forget" if shares => forget(arg, &me),
        "mount" => mount_info(arg),
        _ => return None,
    })
}
