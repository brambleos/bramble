use bramble_draw::keymap::{self, LAYOUTS, Layout};

#[test]
fn polish_programmers_altgr_letters() {
    let pl = Layout::Polish;
    let row: String = [0x04, 0x06, 0x08, 0x0F, 0x11, 0x12, 0x16, 0x1B, 0x1D].iter().map(|&u| keymap::option(pl, u, false).unwrap()).collect();
    assert_eq!(row, "ąćęłńóśźż");
    let caps: String = [0x04, 0x06, 0x08, 0x0F, 0x11, 0x12, 0x16, 0x1B, 0x1D].iter().map(|&u| keymap::option(pl, u, true).unwrap()).collect();
    assert_eq!(caps, "ĄĆĘŁŃÓŚŹŻ");
    assert_eq!(keymap::option(pl, 0x18, false), Some('€'));
    assert_eq!(keymap::option(pl, 0x05, false), None);
    assert_eq!(keymap::base(pl, 0x20, true), None);
    assert!(!pl.both_alts());
}

#[test]
fn british_pc_keys() {
    let gb = Layout::British;
    assert_eq!(keymap::base(gb, 0x1F, true), Some('"'));
    assert_eq!(keymap::base(gb, 0x20, true), Some('£'));
    assert_eq!(keymap::base(gb, 0x34, true), Some('@'));
    assert_eq!(keymap::base(gb, 0x34, false), None);
    assert_eq!(keymap::base(gb, 0x32, false), Some('#'));
    assert_eq!(keymap::base(gb, 0x32, true), Some('~'));
    assert_eq!(keymap::base(gb, 0x64, false), Some('\\'));
    assert_eq!(keymap::base(gb, 0x35, true), Some('¬'));
    assert_eq!(keymap::option(gb, 0x21, false), Some('€'));
    assert_eq!(keymap::option(gb, 0x08, true), Some('É'));
    assert!(!gb.both_alts());
}

#[test]
fn british_apple_keeps_the_old_layout() {
    let mac = Layout::BritishApple;
    assert_eq!(keymap::base(mac, 0x20, true), Some('£'));
    assert_eq!(keymap::option(mac, 0x20, false), Some('#'));
    assert_eq!(keymap::option(mac, 0x1F, false), Some('€'));
    assert_eq!(keymap::base(mac, 0x64, false), Some('§'));
    assert_eq!(keymap::base(mac, 0x64, true), Some('±'));
    assert_eq!(keymap::base(mac, 0x32, true), Some('|'));
    assert_eq!(keymap::option(mac, 0x2D, true), Some('—'));
    assert_eq!(keymap::option(mac, 0x04, false), None);
    assert!(mac.both_alts());
}

#[test]
fn us_layout() {
    let us = Layout::Us;
    assert_eq!(keymap::option(us, 0x20, false), Some('£'));
    assert_eq!(keymap::option(us, 0x1F, true), Some('€'));
    for u in 0x04..=0x38 {
        assert_eq!(keymap::base(us, u, false), None);
        assert_eq!(keymap::base(us, u, true), None);
    }
}

#[test]
fn ids_round_trip_and_old_name_still_loads() {
    for l in LAYOUTS {
        assert_eq!(Layout::from_id(l.id()), Some(l));
        assert_eq!(Layout::from_index(l.index()), l);
        assert!(!l.summary().is_empty());
    }
    assert_eq!(Layout::from_id("british"), Some(Layout::BritishApple));
    assert_eq!(Layout::from_id("US"), Some(Layout::Us));
    assert_eq!(Layout::from_id("klingon"), None);
}
