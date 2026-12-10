use launchd::sys;

use crate::Launchd;
use crate::job::{Domain, Spec};

pub fn start_order(mut items: Vec<(String, Spec)>) -> Vec<(String, Spec)> {
    let mut out = Vec::with_capacity(items.len());
    while !items.is_empty() {
        let pending: Vec<String> = items.iter().map(|(_, s)| s.label.clone()).collect();
        let at = items.iter().position(|(_, s)| !s.depends.iter().any(|d| d != &s.label && pending.contains(d))).unwrap_or(0);
        out.push(items.remove(at));
    }
    out
}

impl Launchd {
    fn resolve(&self, domain: Domain, label: &str) -> Option<usize> {
        let (domain, label) = match Domain::parse(label) {
            Some((d, Some(l))) => (d, l),
            _ => (domain, label.to_string()),
        };
        let at = |d: Domain| self.jobs.iter().position(|j| j.domain == d && j.spec.label == label);
        at(domain).or_else(|| if domain == Domain::System { None } else { at(Domain::System) })
    }

    pub(crate) fn depends_on(&self, k: usize, i: usize) -> bool {
        if k == i {
            return false;
        }
        (self.jobs[k].domain != Domain::System && self.jobs[i].domain == Domain::System) || self.names(k, i)
    }

    fn names(&self, k: usize, i: usize) -> bool {
        let domain = self.jobs[k].domain;
        k != i && self.jobs[k].spec.depends.iter().any(|d| self.resolve(domain, d) == Some(i))
    }

    pub(crate) fn dependents(&self, i: usize) -> Vec<String> {
        (0..self.jobs.len()).filter(|&k| self.names(k, i)).map(|k| self.jobs[k].spec.label.clone()).collect()
    }

    pub(crate) fn shutdown_wave(&mut self) {
        let running: Vec<usize> = (0..self.jobs.len()).filter(|&i| self.jobs[i].pid.is_some()).collect();
        if running.is_empty() {
            return;
        }
        let ready: Vec<usize> = running.iter().copied().filter(|&i| !self.jobs[i].stopping && !running.iter().any(|&k| self.depends_on(k, i))).collect();
        let busy = running.iter().any(|&i| self.jobs[i].stopping);
        let batch = if ready.is_empty() && !busy {
            self.note("shutting down: the jobs left depend on each other in a loop; stopping them together");
            running
        } else {
            ready
        };
        for i in batch {
            let label = self.jobs[i].spec.label.clone();
            let pid = self.jobs[i].pid;
            let wait = self.jobs[i].spec.exit_timeout.max(1);
            self.note_job(&label, pid, &format!("stopping for shutdown; SIGKILL follows in {wait} s"));
            self.stop(i, sys::SIGTERM);
        }
    }
}
