//! The words a `install` command carries, checked against the same list the
//! kernel's `COPIED` carries: the parsing the user's shell runs must read every
//! value exactly once, glued or as the following word.

use crate::cmd::parse_cmd;
use alloc::string::String;
use alloc::vec::Vec;

/// The copied payload names, as the kernel's `COPIED` lists them.
const COPIED: &[&str] = &["bramble-firmware.cpio", "bramble-packages.cpio", "bramble-wyse.img", "EFI/BOOT/BOOTX64.EFI"];

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(|w| w.to_string()).collect()
}

/// The shape the usage line shows. This is the case the old parser broke: each
/// value stood alone, after its option, and was dropped.
#[test]
fn separate_word_values_are_all_read() {
    let (c, bad) = parse_cmd(&words("-e 2 -y TOKEN123 -n MyName"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert!(c.erase);
    assert_eq!(c.disk, Some(2));
    assert_eq!(c.confirm.as_deref(), Some("TOKEN123"));
    assert_eq!(c.name.as_deref(), Some("MyName"));
    assert_eq!(c.format.as_deref(), None);
}

/// The glued form the old parser understood must still work.
#[test]
fn glued_values_still_work() {
    let (c, bad) = parse_cmd(&words("-e2 -yTOKEN -nNAME"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert!(c.erase);
    assert_eq!(c.disk, Some(2));
    assert_eq!(c.confirm.as_deref(), Some("TOKEN"));
    assert_eq!(c.name.as_deref(), Some("NAME"));
}

/// `-f` and `-n` each take their value as the following word too.
#[test]
fn format_and_name_take_the_next_word() {
    let (c, bad) = parse_cmd(&words("-e 2 -y TOKEN -f exfat -n Scratch"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert_eq!(c.format.as_deref(), Some("exfat"));
    assert_eq!(c.name.as_deref(), Some("Scratch"));
}

/// The install run takes the same value options.
#[test]
fn run_uses_the_same_value_options() {
    let (c, bad) = parse_cmd(&words("-r 3 -y CONFIRMWORD"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert!(c.run);
    assert_eq!(c.disk, Some(3));
    assert_eq!(c.confirm.as_deref(), Some("CONFIRMWORD"));
}

/// The long forms flag the action; `--yes` is a bare flag, so the token is a
/// plain word read as the positional confirmation (the short `-y CONFIRM` is
/// the documented shape, but both must parse).
#[test]
fn long_form_flags() {
    let (c, bad) = parse_cmd(&words("--erase 2 --yes DEADBEEFCAFE1234"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert!(c.erase);
    assert_eq!(c.disk, Some(2));
    assert!(c.yes);
    assert_eq!(c.confirm.as_deref(), Some("DEADBEEFCAFE1234"));
}

/// The first mistake is reported; a word that is wrong only because of it does
/// not overwrite it.
#[test]
fn the_first_error_is_the_one_reported() {
    let (_, bad) = parse_cmd(&words("-e 2 -z NOSPHERE"), COPIED);
    let e = bad.expect("an unknown option is a mistake worth naming");
    assert!(e.contains("-z"), "{e}");
}

/// With no `-n` the name is left to be defaulted - read as `None`, not as an
/// empty string, so the plan and the run agree on the default.
#[test]
fn missing_name_is_none_not_empty() {
    let (c, bad) = parse_cmd(&words("-e 2 -y TOKEN"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert_eq!(c.name.as_deref(), None);
}

/// The original `install DISK CONFIRM` shape: a token-shaped word, read only
/// where a run or erase was asked for.
#[test]
fn confirmation_word_is_a_positional() {
    let (c, bad) = parse_cmd(&words("-e 2 DEADBEEFCAFE1234"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert_eq!(c.disk, Some(2));
    assert_eq!(c.confirm.as_deref(), Some("DEADBEEFCAFE1234"));
}

#[test]
fn help_flag() {
    let (c, bad) = parse_cmd(&words("-h"), COPIED);
    assert!(bad.is_none(), "bad: {bad:?}");
    assert!(c.help);
}

/// A copied payload named where a disk was wanted is reported as one, not
/// tried as a number and not silently dropped.
#[test]
fn a_copied_payload_name_is_not_a_disk() {
    let (_, bad) = parse_cmd(&words("-e bramble-wyse.img"), COPIED);
    let e = bad.expect("a copied payload named as a disk is a mistake worth naming");
    assert!(e.contains("part of the system being copied"), "{e}");
}
