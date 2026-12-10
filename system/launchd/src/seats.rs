use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use launchd::sys;

use crate::job::Domain;
use crate::{AGENTS, Launchd, SESSIONS, read_text};

pub const WINDOW_POLL: Duration = Duration::from_millis(500);

fn agent_dirs(user: &sys::User) -> Vec<String> {
    let mut dirs: Vec<String> = AGENTS.iter().map(|d| d.to_string()).collect();
    dirs.push(format!("{}/Library/LaunchAgents", user.home.trim_end_matches('/')));
    dirs
}

struct Seats {
    all: BTreeSet<u32>,
    desktop: BTreeSet<u32>,
    ssh: BTreeSet<u32>,
}

fn seats(text: &str) -> Seats {
    let mut s = Seats { all: BTreeSet::new(), desktop: BTreeSet::new(), ssh: BTreeSet::new() };
    for line in text.lines() {
        let f: Vec<u32> = line.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        let Some(&uid) = f.first() else { continue };
        if f.get(1).is_none_or(|&n| n > 0) {
            s.all.insert(uid);
        }
        if f.get(2).is_some_and(|&n| n > 0) {
            s.desktop.insert(uid);
        }
        if f.get(3).is_some_and(|&n| n > 0) {
            s.ssh.insert(uid);
        }
    }
    s
}

impl Launchd {
    pub(crate) fn refresh_sessions(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let now = seats(&read_text(SESSIONS).unwrap_or_default());
        let gone: Vec<u32> = self.sessions.difference(&now.all).copied().collect();
        let new: Vec<u32> = now.all.difference(&self.sessions).copied().collect();
        let left: Vec<u32> = self.desktops.difference(&now.desktop).filter(|u| now.all.contains(u)).copied().collect();
        let arrived: Vec<u32> = now.desktop.difference(&self.desktops).filter(|u| !new.contains(u)).copied().collect();
        self.sessions = now.all.clone();
        self.desktops = now.desktop.clone();
        for uid in gone {
            let domain = Domain::User(uid);
            let n = self.jobs.iter().filter(|j| j.domain == domain).count();
            self.note(&format!("user {uid} logged out; stopping {n} agent(s) in {}", domain.name()));
            for i in 0..self.jobs.len() {
                if self.jobs[i].domain == domain {
                    self.jobs[i].unload = true;
                    self.stop(i, sys::SIGTERM);
                }
            }
            self.remove_unloaded();
        }
        for uid in left {
            let domain = Domain::User(uid);
            let gui: Vec<usize> = (0..self.jobs.len()).filter(|&i| self.jobs[i].domain == domain && self.needs_desktop(i)).collect();
            let n = gui.iter().filter(|&&i| self.jobs[i].pid.is_some()).count();
            self.note(&format!("user {uid} left the desktop; stopping {n} agent(s) that open windows in {}", domain.name()));
            for i in gui {
                self.jobs[i].respawn_at = None;
                self.stop(i, sys::SIGTERM);
            }
        }
        for uid in new {
            let Some(user) = sys::user_by_uid(uid) else { continue };
            let domain = Domain::User(uid);
            let how = if now.desktop.contains(&uid) {
                "on the desktop"
            } else if now.ssh.contains(&uid) {
                "over ssh"
            } else {
                "at a console"
            };
            self.note(&format!("user {} logged in {how}; loading agents in {}", user.name, domain.name()));
            self.load_dirs(domain, &agent_dirs(&user));
            let held: Vec<String> = (0..self.jobs.len()).filter(|&i| self.jobs[i].domain == domain && !self.may_start(i)).map(|i| self.jobs[i].spec.label.clone()).collect();
            if !held.is_empty() {
                self.note(&format!("{} wait(s) for a desktop login: {}", held.len(), held.join(", ")));
            }
        }
        for uid in arrived {
            let domain = Domain::User(uid);
            for j in self.jobs.iter_mut().filter(|j| j.domain == domain && j.pid.is_none() && !j.forced) {
                if fs::metadata(&j.path).is_err() {
                    j.unload = true;
                }
            }
            self.remove_unloaded();
            if let Some(user) = sys::user_by_uid(uid) {
                self.load_dirs(domain, &agent_dirs(&user));
            }
            let gui: Vec<usize> = (0..self.jobs.len()).filter(|&i| self.jobs[i].domain == domain && self.needs_desktop(i) && !self.jobs[i].unload).collect();
            self.note(&format!("user {uid} logged in on the desktop; starting agents that open windows in {}", domain.name()));
            for i in gui {
                if self.jobs[i].spec.starts_at_load() {
                    self.start(i);
                }
            }
        }
    }

    pub(crate) fn needs_desktop(&self, i: usize) -> bool {
        self.jobs[i].window || (self.jobs[i].domain != Domain::System && self.jobs[i].spec.desktop_only())
    }

    pub(crate) fn may_start(&self, i: usize) -> bool {
        !self.needs_desktop(i) || self.jobs[i].domain.uid().is_some_and(|u| self.desktops.contains(&u))
    }

    pub(crate) fn poll_windows(&mut self) {
        for i in 0..self.jobs.len() {
            let Some(pid) = self.jobs[i].pid.filter(|_| self.jobs[i].window) else { continue };
            if !sys::alive(pid) {
                let label = self.jobs[i].spec.label.clone();
                self.note_job(&label, Some(pid), "the app closed");
                self.exited(i, pid, 0);
            }
        }
    }

    pub(crate) fn open_window_app(&mut self, i: usize) -> Result<i32, String> {
        let job = &self.jobs[i];
        let Domain::User(uid) = job.domain else { return Err(format!("{} opens windows, so it can only be an agent", job.spec.program)) };
        let args: Vec<String> = job.spec.args.iter().skip(1).cloned().collect();
        let pid = sys::open_app(&job.spec.program, &args, uid)?;
        let label = job.spec.label.clone();
        let program = job.spec.program.clone();
        self.note_job(&label, Some(pid), &format!("opened {program} on the desktop"));
        Ok(pid)
    }
}
