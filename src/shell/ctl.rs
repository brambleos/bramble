use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::Info;
use super::files::Table;
use crate::accounts::{self, Account};
use crate::prefs::{self, Layout, Style, Wallpaper};
use crate::syscall::{EFAULT, EINVAL};
use crate::task::Task;
#[cfg(not(feature = "wyse"))]
use crate::{block, bluetooth, clock, heap, net, timer, vfs, wifi};
#[cfg(feature = "wyse")]
use crate::{block, clock, heap, net, timer, vfs};

const REQUEST_MAX: u64 = 4096;

pub fn call(task: &mut Task, table: &Table, user: &Account, info: &Info, [req, len, out, cap]: [u64; 4]) -> i64 {
    if len > REQUEST_MAX {
        return EINVAL;
    }
    let Some(mut raw) = task.read(req, len) else { return EFAULT };
    let reply = match core::str::from_utf8(&raw) {
        Err(_) => None,
        Ok(text) => match text.strip_prefix("files ") {
            Some(rest) => super::ctl_files::handle(rest, user, table),
            None => Some(run(text, accounts::by_uid(table.uid()).unwrap_or(*user), table, info)),
        },
    };
    for b in raw.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    let Some(reply) = reply else { return EINVAL };
    let n = reply.len().min(cap as usize);
    if n > 0 && !task.write(out, &reply.as_bytes()[..n]) {
        return EFAULT;
    }
    reply.len() as i64
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

// The answer for a settings topic whose subsystem is not on this machine
// yet; the shared format is error\t<text>, the one the other arms use. The
// reason comes from `unavail`, so every pane, command and script hears the
// same sentence about the same missing piece of this machine.
#[cfg(feature = "wyse")]
fn not_yet(what: &str, why: &str) -> String {
    format!("error\t{what}: {why}\n")
}

/// The sentence for a change that works now and will not come back at the
/// next start, in the words of the volume this machine has.
fn not_saved() -> String {
    if cfg!(feature = "wyse") {
        String::from("This could not be saved to the disk.")
    } else {
        String::from("This could not be saved to the SD card.")
    }
}

fn done(r: Result<(), String>) -> String {
    match r {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("error\t{}", clean(&e)),
    }
}

fn on(b: bool) -> u8 {
    u8::from(b)
}

fn run(text: &str, me: Account, table: &Table, info: &Info) -> String {
    run_with(text, me, info, &|path| table.may(path, false))
}

/// [`run`] with the descriptor table replaced by the one question it is
/// asked (`may_read`: may this account read that wallpaper file), so the
/// shell can put a request in through the same door a pane uses.
fn run_with(text: &str, me: Account, info: &Info, may_read: &dyn Fn(&str) -> bool) -> String {
    let mut lines = text.split('\n');
    let head = lines.next().unwrap_or("");
    let (verb, rest) = head.split_once(' ').unwrap_or((head, ""));
    let admin = me.is_admin();
    match verb {
        "whoami" => format!("name\t{}\nuid\t{}\nhome\t{}\nadmin\t{}\n", me.name, me.uid, me.home, on(admin)),
        "prefs" => prefs_text(),
        "set" => set(rest, may_read),
        "about" => about(info),
        #[cfg(not(feature = "wyse"))]
        "wifi" => wifi_text(),
        #[cfg(feature = "wyse")]
        "wifi" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "scan" => done(wifi::scan_start()),
        #[cfg(feature = "wyse")]
        "scan" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "scanned" => scanned(),
        #[cfg(feature = "wyse")]
        "scanned" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "join" => done(wifi::connect(rest, lines.next())),
        #[cfg(feature = "wyse")]
        "join" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "joined" => match wifi::join_poll() {
            None => "pending".to_string(),
            Some(r) => done(r),
        },
        #[cfg(feature = "wyse")]
        "joined" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "disconnect" => done(wifi::disconnect()),
        #[cfg(feature = "wyse")]
        "disconnect" => not_yet("wifi", super::unavail::NO_WIFI),
        #[cfg(not(feature = "wyse"))]
        "bt" => bt_text(me.uid),
        #[cfg(feature = "wyse")]
        "bt" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btpower" => done(bluetooth::set_power(rest.trim() == "1")),
        #[cfg(feature = "wyse")]
        "btpower" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btscan" => done(bluetooth::discover()),
        #[cfg(feature = "wyse")]
        "btscan" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btconnect" => done(bluetooth::connect(rest, me.uid)),
        #[cfg(feature = "wyse")]
        "btconnect" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btdisconnect" => done(bluetooth::disconnect(rest)),
        #[cfg(feature = "wyse")]
        "btdisconnect" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btforget" => done(bluetooth::forget(rest, me.uid)),
        #[cfg(feature = "wyse")]
        "btforget" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        #[cfg(not(feature = "wyse"))]
        "btanswer" => done(bluetooth::answer(rest, me.uid)),
        #[cfg(feature = "wyse")]
        "btanswer" => not_yet("bluetooth", super::unavail::NO_BLUETOOTH),
        "net" => net_text(),
        "update" => crate::update::status_text(),
        #[cfg(feature = "wyse")]
        "install" => crate::install::ctl(&me, rest),
        "packages" => super::pkg::listing(&me),
        "pkgprogress" => super::pkg::progress(),
        "dhcp" if admin => net_dhcp(rest),
        "manual" if admin => net_manual(rest, &mut lines),
        "dhcp" | "manual" => "error\tOnly an administrator can change how this computer gets its address.".to_string(),
        "firewall" => firewall_text(),
        "fwset" if admin => firewall_set(rest),
        "fwset" => "error\tOnly an administrator can change the firewall.".to_string(),
        "sshd" if rest.is_empty() => super::remote_login::state(&me),
        "sshd" if admin => super::remote_login::set(rest, info),
        "sshd" => "error\tOnly an administrator can change Remote Login.".to_string(),
        "vnc" if rest.is_empty() => super::vnc::state(&me),
        "vnc" if admin => super::vnc::set(rest, info),
        "vncpasswd" if admin => match super::vnc::set_password(lines.next().unwrap_or("")) {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("retry\tChoose another password: {e}."),
        },
        "vnc" | "vncpasswd" => "error\tOnly an administrator can change Screen Sharing.".to_string(),
        "users" => users_text(),
        #[cfg(not(feature = "wyse"))]
        "display" => crate::display::text(),
        #[cfg(feature = "wyse")]
        "display" => not_yet("display", super::unavail::NO_DISPLAY),
        #[cfg(not(feature = "wyse"))]
        "displayset" if admin => match rest.trim() {
            "native" => done(crate::display::choose(true)),
            "1080p" => done(crate::display::choose(false)),
            _ => "error\tusage: displayset native|1080p".to_string(),
        },
        #[cfg(not(feature = "wyse"))]
        "displayset" => "error\tOnly an administrator can change the resolution.".to_string(),
        #[cfg(feature = "wyse")]
        "displayset" => not_yet("display", super::unavail::NO_DISPLAY),
        // Kiosk mode is one app on the screen and a lock over it: the state,
        // the account check and the reboot are all board-independent, so the
        // Wyse answers it from the same code the Pi does.
        "kiosk" => crate::kiosk::ctl(&me, rest, &mut lines),
        #[cfg(not(feature = "wyse"))]
        "hat" => crate::hat::ctl_text(),
        #[cfg(feature = "wyse")]
        "hat" => not_yet("hat", super::unavail::NO_HAT),
        #[cfg(not(feature = "wyse"))]
        "hatset" if admin => match rest.trim() {
            "on" | "off" => done(crate::hat::change(|s| s.on = rest.trim() == "on").map(|_| ())),
            _ => "error\tusage: hatset on|off".to_string(),
        },
        #[cfg(not(feature = "wyse"))]
        "hatset" => "error\tOnly an administrator can turn the 3.5-inch screen on or off.".to_string(),
        #[cfg(feature = "wyse")]
        "hatset" => not_yet("hat", super::unavail::NO_HAT),
        // A login item is a LaunchAgent, and launchd starts one with
        // `BrambleOpenApp`, which every board answers (src/shell/app.rs), so the
        // item written here is the item that runs. What can still stop it is the
        // machine having nobody logged in on the desktop, and `add` says that in
        // so many words rather than writing a file that would never be run.
        "loginitems" => super::gui_jobs::list(&me),
        "loginitem" => match rest.split_once(' ') {
            Some(("add", path)) => done(super::gui_jobs::add(&me, path)),
            Some(("remove", path)) => done(super::gui_jobs::remove(&me, path)),
            _ => "error\tusage: loginitem add|remove PATH".to_string(),
        },
        "passwd" => passwd(me, rest, &mut lines),
        "useradd" => useradd(me, rest, &mut lines),
        "userdel" => userdel(me, rest),
        "disks" => disks_text(),
        "sound" => sound_text(),
        "eject" => eject(rest),
        #[cfg(feature = "wyse")]
        "hdmi" => not_yet("hdmi", super::unavail::NO_HDMI),
        "clock" => {
            let d: i64 = rest.trim().parse().unwrap_or(0);
            clock::set((clock::now() as i64 + d).max(0) as u64);
            crate::println!("desktop: clock set to {}", clock::now());
            "ok".to_string()
        }
        _ => "error\tunknown request".to_string(),
    }
}

/// `ctl` in the Wyse shell: the words after the command are the request line
/// a settings pane sends, asked of the same engine here, so a pane and a
/// serial line cannot drift apart. The answer comes out as the engine wrote
/// it - key and value over a tab - except that an `error` line becomes the
/// command's own failure with the reason after `ctl:`, which is what a person
/// reading a console wants. `may_read` is the descriptor table's one question
/// (may this account open that wallpaper file), answered by the shell's own
/// rule for reading a file.
#[cfg(feature = "wyse")]
pub fn command(args: &[String], me: Account, info: &Info, may_read: &dyn Fn(&str) -> bool) -> (String, i32) {
    const USAGE: &str = "usage: ctl whoami | prefs | set KEY VALUE | about | net | disks | sound | users | firewall | fwset KEY VALUE | sshd [on|off] | vnc [on|off [PORT]] | dhcp DEVICE | manual DEVICE ... | kiosk [apps|set|restart] | packages | pkgprogress | eject ID | clock SECONDS | install ...\n";
    if args.is_empty() {
        return (String::from(USAGE), 1);
    }
    let request = args.join(" ");
    let reply = run_with(&request, me, info, may_read);
    let mut text = String::new();
    let mut failed = false;
    for line in reply.lines() {
        match line.strip_prefix("error\t") {
            Some(why) => {
                failed = true;
                text.push_str(&format!("ctl: {why}\n"));
            }
            None => {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    (text, i32::from(failed))
}

fn prefs_text() -> String {
    let p = prefs::get();
    let wallpaper = match &p.wallpaper {
        Wallpaper::Theme(i) => format!("theme {i}"),
        Wallpaper::Color(i) => format!("color {i}"),
        Wallpaper::Image(path) => format!("picture {}", clean(path)),
    };
    let style = p.style.id();
    format!(
        "gen\t{}\ndark\t{}\naccent_rgb\t{:06x}\nwallpaper\t{wallpaper}\nstyle\t{style}\naccent\t{}\nappearance\t{}\ndock_size\t{:.3}\nmagnify\t{}\nmagnify_size\t{:.3}\nindicators\t{}\nshow_drives\t{}\ntracking\t{:.3}\nnatural\t{}\ndouble_click\t{:.3}\nrepeat_rate\t{:.3}\nrepeat_delay\t{:.3}\nclock_24h\t{}\nshow_date\t{}\ntz_minutes\t{}\nzone\t{}\nlayout\t{}\nscale\t{}\ndeep_idle\t{}\n",
        prefs::generation(),
        on(prefs::wants_dark(&p, crate::clock::now())),
        prefs::accent() & 0xFF_FFFF,
        p.accent,
        p.appearance,
        p.dock_size,
        on(p.magnify),
        p.magnify_size,
        on(p.indicators),
        on(p.show_drives),
        p.tracking,
        on(p.natural),
        p.double_click,
        p.repeat_rate,
        p.repeat_delay,
        on(p.clock_24h),
        on(p.show_date),
        crate::tz::offset(clock::now()) / 60,
        crate::tz::name(),
        p.layout.id(),
        p.scale,
        on(p.deep_idle),
    )
}

fn sound_text() -> String {
    let s = crate::sound::settings();
    let (outputs, active) = crate::sound::outputs();
    let mut out = format!(
        "gen\t{}\nvolume\t{:.3}\nmuted\t{}\noutput\t{}\nactive\t{}\nstartup\t{}\nalert\t{}\n",
        prefs::generation(),
        s.volume,
        on(s.muted),
        clean(&s.output),
        outputs.iter().find(|o| Some(o.id) == active).map_or(String::new(), |o| clean(&o.key)),
        on(s.startup),
        s.alert
    );
    for o in &outputs {
        out.push_str(&format!("out\t{}\t{}\t{}\n", clean(&o.key), clean(&o.name), o.rate));
    }
    if outputs.is_empty() {
        out.push_str(&format!("none\t{}\t{}\n", clean(crate::sound::why_none()), clean(crate::sound::PLUG_IN)));
    }
    for d in crate::sound::declined() {
        out.push_str(&format!("declined\t{}\n", clean(&d)));
    }
    out
}

fn set(rest: &str, may_read: &dyn Fn(&str) -> bool) -> String {
    let (key, value) = rest.split_once(' ').unwrap_or((rest, ""));
    let flag = value == "1";
    let unit = value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
    let index = value.parse::<usize>().ok();
    let wallpaper = || -> Option<Wallpaper> {
        let (kind, arg) = value.split_once(' ')?;
        match kind {
            "theme" => arg.parse().ok().filter(|i| *i < bramble_draw::art::THEMES.len()).map(Wallpaper::Theme),
            "color" => arg.parse().ok().filter(|i| *i < bramble_draw::art::COLORS.len()).map(Wallpaper::Color),
            "picture" if arg.starts_with('/') && may_read(arg) => Some(Wallpaper::Image(arg.to_string())),
            _ => None,
        }
    };
    let ok = match key {
        "wallpaper" => match wallpaper() {
            Some(w) => {
                prefs::update(|p| p.wallpaper = w);
                true
            }
            None => false,
        },
        "accent" => index.filter(|i| *i < prefs::ACCENTS.len()).map(|i| prefs::update(|p| p.accent = i)).is_some(),
        // The pane sends the number, a person types the word settings.txt uses.
        "appearance" => ["light", "dark", "auto"]
            .iter()
            .position(|w| w.eq_ignore_ascii_case(value))
            .or(index.filter(|i| *i < 3))
            .map(|i| prefs::update(|p| p.appearance = i as u8))
            .is_some(),
        "zone" => crate::tz::set(value).is_ok(),
        "layout" => Layout::from_id(value).map(|l| prefs::update(|p| p.layout = l)).is_some(),
        // The pane sends the number, a person types the name the setting reads
        // by in the file, so `set style 1`, `set style liquid glass` and the
        // short `set style glass` all land (the name has a space in it, so the
        // last word alone must be taken too).
        "style" => [Style::Classic, Style::Glass]
            .iter()
            .find(|s| {
                s.name().eq_ignore_ascii_case(value)
                    || s.id().to_string() == value
                    || s.name().rsplit(' ').next().is_some_and(|w| w.eq_ignore_ascii_case(value))
            })
            .map(|s| {
                let s = *s;
                prefs::update(|p| p.style = s)
            })
            .is_some(),
        "scale" => value.parse::<u16>().ok().filter(|v| *v == 0 || bramble_draw::metrics::offered(*v)).map(|v| prefs::update(|p| p.scale = v)).is_some(),
        #[cfg(feature = "wyse")]
        "deepidle" => matches!(value, "on" | "off")
            .then(|| {
                prefs::update(|p| p.deep_idle = value == "on");
                crate::idle::set_deep(value == "on");
            })
            .is_some(),
        "magnify" | "indicators" | "show_drives" | "natural" | "clock_24h" | "show_date" => {
            prefs::update(|p| {
                *match key {
                    "magnify" => &mut p.magnify,
                    "indicators" => &mut p.indicators,
                    "show_drives" => &mut p.show_drives,
                    "natural" => &mut p.natural,
                    "clock_24h" => &mut p.clock_24h,
                    _ => &mut p.show_date,
                } = flag
            });
            true
        }
        // The sound keys belong to the mixer, which every board builds.
        "volume" => unit.map(crate::sound::set_volume).is_some(),
        "mute" => {
            crate::sound::set_muted(flag);
            true
        }
        "startup_sound" => {
            crate::sound::set_startup(flag);
            true
        }
        "alert" => index.filter(|i| *i < crate::sound::ALERTS.len()).map(crate::sound::set_alert).is_some(),
        "sound_output" if value.len() <= 64 && !value.contains(['\t', '\n']) => {
            crate::sound::set_output(if value == "auto" { "" } else { value });
            true
        }
        "dock_size" | "magnify_size" | "tracking" | "double_click" | "repeat_rate" | "repeat_delay" => match unit {
            Some(v) => {
                prefs::update(|p| {
                    *match key {
                        "dock_size" => &mut p.dock_size,
                        "magnify_size" => &mut p.magnify_size,
                        "tracking" => &mut p.tracking,
                        "double_click" => &mut p.double_click,
                        "repeat_rate" => &mut p.repeat_rate,
                        _ => &mut p.repeat_delay,
                    } = v
                });
                true
            }
            None => false,
        },
        _ => false,
    };
    if ok { format!("ok\t{}", prefs::generation()) } else { "error\tthat setting is not valid".to_string() }
}

fn about(info: &Info) -> String {
    let (used, size) = heap::usage();
    let up = timer::ticks_to_us(timer::now().saturating_sub(info.boot)) / 1_000_000;
    let (w, h) = super::unavail::framebuffer();
    format!(
        "name\t{}\nboard\t{}\nram\t{}\nversion\t{}\nuptime\t{up}\nheap\t{used}\t{size}\nscreen\t{w}\t{h}\nsntp\t{}\nsntp_default\t{}\n",
        crate::syscall::hostname(),
        info.board,
        info.ram_bytes,
        env!("CARGO_PKG_VERSION"),
        net::sntp::last().map(|s| clean(&s)).unwrap_or_default(),
        net::sntp::DEFAULT_SERVER,
    )
}

#[cfg(not(feature = "wyse"))]
fn wifi_text() -> String {
    match wifi::status() {
        Err(e) => format!("error\t{}\n", clean(&e)),
        Ok(s) => format!(
            "chip\t{}\nmac\t{}\nrssi\t{}\nnetwork\t{}\njoining\t{}\n",
            s.chip,
            bramble_draw::ui::mac(s.mac),
            s.rssi.map(|r| r.to_string()).unwrap_or_default(),
            s.network.as_deref().map(clean).unwrap_or_default(),
            s.joining.as_deref().map(clean).unwrap_or_default(),
        ),
    }
}

#[cfg(not(feature = "wyse"))]
fn bt_text(uid: u32) -> String {
    let i = match bluetooth::info(uid) {
        Ok(i) => i,
        Err(e) => return format!("error\t{}\n", clean(&e)),
    };
    let mut out = format!(
        "state\t{}\npowered\t{}\nready\t{}\ncontroller\t{}\naddress\t{}\nsearching\t{}\nmessage\t{}\n",
        i.state,
        on(i.powered),
        on(i.ready),
        clean(&i.controller),
        i.address,
        on(i.discovering),
        i.message.as_deref().map(clean).unwrap_or_default()
    );
    match &i.ask {
        Some(bluetooth::Ask::Type(a, n, code)) => out.push_str(&format!("ask\ttype\t{a}\t{}\t{code}\n", clean(n))),
        Some(bluetooth::Ask::Enter(a, n)) => out.push_str(&format!("ask\tenter\t{a}\t{}\t\n", clean(n))),
        Some(bluetooth::Ask::Compare(a, n, v)) => out.push_str(&format!("ask\tcompare\t{a}\t{}\t{v:06}\n", clean(n))),
        None => {}
    }
    for d in bluetooth::devices(uid).unwrap_or_default() {
        out.push_str(&format!(
            "dev\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            d.addr,
            clean(&d.name),
            d.kind,
            on(d.paired),
            on(d.connected),
            on(d.busy),
            on(d.le),
            d.rssi.map(|r| r.to_string()).unwrap_or_default()
        ));
    }
    out
}

#[cfg(not(feature = "wyse"))]
fn scanned() -> String {
    match wifi::scan_poll() {
        None => "pending".to_string(),
        Some(Err(e)) => format!("error\t{}", clean(&e)),
        Some(Ok(list)) => {
            let mut out = String::from("ok\n");
            for b in list {
                if b.ssid.contains(['\t', '\n', '\r']) {
                    continue;
                }
                out.push_str(&format!("net\t{}\t{}\t{}\n", b.ssid, b.rssi, on(b.security == wifi::Security::Open)));
            }
            out
        }
    }
}

fn net_text() -> String {
    let mut out = String::new();
    for i in net::interfaces() {
        let addr = i.addr.map(|(a, p)| format!("{}/{p}", net::show(a))).unwrap_or_default();
        let dns: Vec<String> = i.dns.iter().map(|d| net::show(*d)).collect();
        out.push_str(&format!(
            "iface\t{}\nup\t{}\naddr\t{addr}\ngateway\t{}\ndns\t{}\nmac\t{}\nstats\t{}\t{}\n",
            i.name,
            on(i.up),
            i.gateway.map(net::show).unwrap_or_default(),
            dns.join(", "),
            bramble_draw::ui::mac(i.mac),
            i.stats.rx_bytes,
            i.stats.tx_bytes
        ));
        if let Some(l) = &i.speed {
            out.push_str(&format!("speed\t{}\n", net::link_text(l)));
        }
        let mut v6: Vec<&net::Addr6> = i.addrs6.iter().filter(|a| a.state.usable()).collect();
        v6.sort_by_key(|a| net::ipv6::link_local(&a.ip));
        for a in v6 {
            out.push_str(&format!("addr6\t{}/{}\n", net::ipv6::show(a.ip), a.prefix));
        }
        if !i.dns6.is_empty() {
            let dns: Vec<String> = i.dns6.iter().map(|d| net::ipv6::show(*d)).collect();
            out.push_str(&format!("dns6\t{}\n", dns.join(", ")));
        }
        if let Some(m) = &i.manual {
            let dns: Vec<String> = m.dns.iter().map(|d| net::show(*d)).collect();
            out.push_str(&format!("manual\t{}/{}\t{}\t{}\n", net::show(m.ip), m.prefix, m.gateway.map(net::show).unwrap_or_default(), dns.join(", ")));
        }
    }
    out
}

fn firewall_text() -> String {
    let fw = net::pf::firewall();
    let port = net::pf::sshd_port();
    let mut out = format!("enabled\t{}\nblockall\t{}\nstealth\t{}\n", on(fw.enabled && net::pf::enabled()), on(fw.block_all), on(fw.stealth));
    for s in &fw.services {
        out.push_str(&format!("service\t{}\t{}\t{}\t{}\n", s.spec(), on(s.allow), clean(&s.name()), s.port_text(port)));
    }
    out
}

fn firewall_set(rest: &str) -> String {
    let mut fw = net::pf::firewall();
    let words: Vec<&str> = rest.split_whitespace().collect();
    let changed = match words.as_slice() {
        ["enabled", v] => {
            fw.enabled = *v == "1";
            Ok(())
        }
        ["blockall", v] => {
            fw.block_all = *v == "1";
            Ok(())
        }
        ["stealth", v] => {
            fw.stealth = *v == "1";
            Ok(())
        }
        ["allow", spec, v] => fw.set_allow(spec, *v == "1"),
        ["add", spec] => fw.add(spec).map(|_| ()),
        ["remove", spec] => fw.remove(spec),
        _ => Err("unknown firewall setting".to_string()),
    };
    if let Err(e) = changed {
        return format!("error\t{}", clean(&e));
    }
    let saved = net::pf::set_firewall(fw.clone());
    crate::println!("firewall: {} (block all {}, stealth {})", if fw.enabled { "on" } else { "off" }, on(fw.block_all), on(fw.stealth));
    format!("ok\t{}", if saved || !net::pf::can_save() { String::new() } else { not_saved() })
}

fn title(name: &str) -> String {
    if name.starts_with("wlan") {
        format!("Wi-Fi ({name})")
    } else if name.starts_with("eth") {
        format!("Ethernet ({name})")
    } else {
        name.to_string()
    }
}

fn net_dhcp(name: &str) -> String {
    if !net::interfaces().iter().any(|i| i.name == name && i.manual.is_some()) {
        return "ok".to_string();
    }
    match net::configure(name, None, true) {
        Ok(saved) => format!("ok\t{} uses DHCP again.{}", title(name), if saved { String::new() } else { format!(" {}", not_saved()) }),
        Err(e) => format!("error\t{}", clean(&e)),
    }
}

fn net_manual<'a>(name: &str, lines: &mut impl Iterator<Item = &'a str>) -> String {
    let f: Vec<&str> = lines.take(4).map(str::trim).collect();
    let field = |i: usize| f.get(i).copied().unwrap_or("");
    let parsed = (|| {
        let ip = net::parse_ip(field(0)).ok_or("Type an IP address such as 192.0.2.50.")?;
        let mask = field(1);
        let prefix = if mask.is_empty() {
            24
        } else if let Some(p) = mask.strip_prefix('/') {
            p.parse().ok().filter(|p| (1..=32).contains(p)).ok_or("The subnet mask is not valid.")?
        } else {
            net::parse_ip(mask).and_then(net::mask_prefix).ok_or("Type a subnet mask such as 255.255.255.0.")?
        };
        let router = field(2);
        let gateway = if router.is_empty() { None } else { Some(net::parse_ip(router).ok_or("The router is not an IPv4 address.")?) };
        let mut dns = Vec::new();
        for d in field(3).split([',', ' ']).filter(|d| !d.is_empty()) {
            dns.push(net::parse_ip(d).ok_or("A DNS server is not an IPv4 address.")?);
        }
        Ok::<_, &str>(net::Manual { ip, prefix, gateway, dns })
    })();
    let m = match parsed {
        Ok(m) => m,
        Err(e) => return format!("retry\t{e}"),
    };
    let ip = net::show(m.ip);
    match net::configure(name, Some(m), true) {
        Ok(saved) => {
            // Whole sentence per board: the base text is one literal, and
            // splitting it would move bytes in the Pi's string table.
            let tail = if saved {
                String::from("Saved for the next start.")
            } else if cfg!(feature = "wyse") {
                String::from("The disk did not take it, so it lasts until restart.")
            } else {
                String::from("This could not be saved to the SD card, so it lasts until restart.")
            };
            format!("ok\t{} now uses {ip}. {tail}", title(name))
        }
        Err(e) => {
            let mut c = e.chars();
            let e: String = c.next().map(|f| f.to_ascii_uppercase()).into_iter().chain(c).collect();
            format!("retry\t{}.", clean(&e))
        }
    }
}

fn users_text() -> String {
    let mut out = format!("cansave\t{}\n", on(vfs::with(|v| v.can_save()).unwrap_or(false)));
    for a in accounts::list() {
        out.push_str(&format!("user\t{}\t{}\t{}\n", a.name, a.uid, a.home));
    }
    out
}

fn saved(r: Result<accounts::Saved, String>, done: String) -> String {
    match r {
        Ok(accounts::Saved::Card) => format!("ok\t{done}"),
        // The same sentence in both boards' words, whole per board so a Pi
        // reply keeps the bytes it has today.
        Ok(accounts::Saved::Memory) if cfg!(feature = "wyse") => {
            format!("ok\t{done} There is no disk, so this lasts until the next restart.")
        }
        Ok(accounts::Saved::Memory) => {
            format!("ok\t{done} There is no SD card, so this lasts until the next restart.")
        }
        Err(e) => format!("error\tNothing was changed: {}.", clean(&e)),
    }
}

fn wipe(s: String) {
    let mut v = s.into_bytes();
    for b in v.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn new_hash(password: &str) -> Result<String, String> {
    accounts::new_hash(password.as_bytes()).map_err(|e| format!("retry\tChoose another password: {}.", clean(&e)))
}

fn passwd<'a>(me: Account, name: &str, lines: &mut impl Iterator<Item = &'a str>) -> String {
    let Some(target) = accounts::find(name) else { return "error\tThere is no such user.".to_string() };
    let own = me.name == target.name;
    if !own && !me.is_admin() {
        return "error\tOnly root can set another user's password.".to_string();
    }
    let old = lines.next().unwrap_or("");
    let new = lines.next().unwrap_or("");
    if own && accounts::login(target.name, old.as_bytes()).is_none() {
        return "retry\tThat is not the current password.".to_string();
    }
    let h = match new_hash(new) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let name = target.name;
    saved(accounts::change(|| accounts::set_hash(name, h)), format!("The password for {name} was changed."))
}

fn useradd<'a>(me: Account, name: &str, lines: &mut impl Iterator<Item = &'a str>) -> String {
    if !me.is_admin() {
        return "error\tOnly root can add users.".to_string();
    }
    let name = name.trim();
    if !accounts::valid_name(name) {
        return "retry\tUse lower-case letters, digits, - and _ for the name, starting with a letter.".to_string();
    }
    if accounts::find(name).is_some() {
        return format!("retry\tThere is already a user called {name}.");
    }
    let password = lines.next().unwrap_or("").to_string();
    let h = new_hash(&password);
    wipe(password);
    let h = match h {
        Ok(h) => h,
        Err(e) => return e,
    };
    saved(accounts::change(|| accounts::add(name, h).map(|_| ())), format!("{name} was added, with the home folder /home/{name}."))
}

fn userdel(me: Account, name: &str) -> String {
    let Some(target) = accounts::find(name) else { return "error\tThere is no such user.".to_string() };
    if !me.is_admin() || me.name == target.name || target.is_admin() {
        return "error\tThat account can't be deleted here.".to_string();
    }
    let name = target.name;
    saved(accounts::change(|| accounts::remove(name).map(|_| ())), format!("{name} was deleted. Their home folder is kept."))
}

fn disks_text() -> String {
    let ((used, quota, _, _), all) = vfs::with(|fs| (fs.usage(), fs.volumes())).unwrap_or(((0, 0, 0, 0), Vec::new()));
    let mut out = format!("gen\t{}\nmemory\t{used}\t{quota}\n", vfs::generation());
    // The raw block devices, from the same registry Disk Utility reads, so the
    // two panes can disagree about nothing: a disk shows here whether or not a
    // file system on it is mounted.
    for d in block::list() {
        out.push_str(&format!("disk\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", d.id, clean(&d.name), clean(&d.model), u8::from(d.removable), u8::from(d.system), d.block_size, d.blocks, u8::from(d.read_only)));
    }
    for v in all {
        // The device name is last so an old reader simply ignores it: it is
        // how the Storage pane tells which disk a volume sits on, the same
        // match Disk Utility makes.
        out.push_str(&format!(
            "vol\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            v.id,
            on(v.system),
            on(v.read_only),
            v.total,
            v.free,
            v.kind,
            clean(&v.model),
            v.health.as_deref().map(clean).unwrap_or_default(),
            clean(&v.name),
            clean(&v.path),
            clean(&v.device)
        ));
    }
    out
}

fn eject(rest: &str) -> String {
    let Ok(id) = rest.trim().parse::<vfs::Id>() else { return "error\tThat disk is not known.".to_string() };
    match vfs::with(|fs| fs.eject(id)) {
        Some(Ok(_)) => "ok".to_string(),
        Some(Err(e)) => format!("error\tThe disk couldn't be ejected: {}.", e.text()),
        None => "error\tThe disk is busy. Try again in a moment.".to_string(),
    }
}
