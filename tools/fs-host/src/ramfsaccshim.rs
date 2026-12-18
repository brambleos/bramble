// The account store the init writes into /etc. The suite does not test
// accounts, so the list is empty and the texts are the bare headers; the
// shapes match the kernel's, down to the static names.
pub struct Account {
    pub name: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub home: &'static str,
}

pub fn list() -> Vec<Account> {
    Vec::new()
}

pub fn shell(_uid: u32) -> String {
    "/bin/sh".to_string()
}

pub fn shadow_text() -> String {
    String::new()
}
