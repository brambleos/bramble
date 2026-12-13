use crate::job::Domain;
use crate::{DAEMONS, Launchd};

impl Launchd {
    pub(crate) fn load_enabled(&mut self, domain: Domain, label: &str) -> Option<usize> {
        if domain != Domain::System || !self.known.iter().any(|k| k.domain == domain && k.label == label) {
            return None;
        }
        self.note(&format!("loading {label}, enabled since the launch daemon folders were read"));
        self.load_dirs(domain, &DAEMONS.iter().map(|d| d.to_string()).collect::<Vec<_>>());
        self.find(domain, label)
    }
}
