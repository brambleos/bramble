#[allow(dead_code)]
#[path = "../../../../apps/player/src/look.rs"]
mod look;
#[allow(dead_code)]
#[path = "../../../../apps/player/src/panel.rs"]
mod panel;

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use bramble_gui::ui::{self, Fonts};
use bramble_gui::window::{self, CMD, Event, Key, Wake};

use panel::{Action, Panel};

const VLC: &str = "/usr/bin/vlc";

fn play(file: &str) -> ! {
    println!("vlc: playing {file}");
    let err = Command::new(VLC).args(["--intf=dummy", "--play-and-exit", "--"]).arg(file).exec();
    eprintln!("vlc: cannot start {VLC}: {err}; run pkg install vlc");
    std::process::exit(127)
}

fn first(list: &str) -> Option<String> {
    list.lines().map(str::trim).find(|l| !l.is_empty()).map(String::from)
}

fn main() {
    if !Path::new(VLC).is_file() {
        eprintln!("vlc: {VLC} is missing; run pkg install vlc");
    }
    let start = std::env::args().nth(1).filter(|a| !a.starts_with('-')).or_else(|| window::opened().as_deref().and_then(first));
    if let Some(file) = start {
        play(&file);
    }
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("vlc: cannot load the system fonts");
        std::process::exit(1);
    };
    ui::sync_appearance();
    let mut p = match Panel::open(&[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("vlc: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    p.win.set_title("Open a file with VLC");
    p.draw(&mut fonts);
    println!("vlc: showing the open panel");
    loop {
        let Wake::Event(id, e) = window::wait(1000, &[]) else { continue };
        if id != p.win.id {
            continue;
        }
        let e = e.shortcut();
        if matches!(e, Event::Open | Event::Drop { .. }) {
            if let Some(file) = window::opened().as_deref().and_then(first) {
                p.win.close();
                play(&file);
            }
            continue;
        }
        if let Event::Key { key: Key::Char('w' | 'q'), mods } = e
            && mods & CMD != 0
        {
            return;
        }
        p.win.apply(&e);
        match p.event(e) {
            Action::Nothing => {}
            Action::Redraw => p.draw(&mut fonts),
            Action::Open(path) => {
                p.win.close();
                play(&path.to_string_lossy());
            }
            Action::Cancel => return,
        }
    }
}
