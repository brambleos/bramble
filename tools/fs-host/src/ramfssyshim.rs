// The system account lines init adds to /etc/passwd and /etc/group.
use crate::accounts::Account;

pub fn passwd(_taken: &[Account]) -> String {
    String::new()
}

pub fn group(_taken: &[Account]) -> String {
    String::new()
}
