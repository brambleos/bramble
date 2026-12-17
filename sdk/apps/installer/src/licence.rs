//! What the installer says about licences, and where each word came from.
//!
//! The specification asks for the project's own licence files and for the gaps to be listed rather
//! than filled in with invented terms, so that is what this is: the five texts the tree carries
//! under `assets/fonts`, taken at build time from those files, and then the things the tree has no
//! text for, named. Nothing here writes a licence; it quotes or it says the text is not there.
//!
//! The texts are continued string literals. A continuation eats the newline and every space that
//! follows it, so a space a join needs sits before the backslash, not after it; the tests at the
//! end of this file keep that true.
#![allow(unused)]

/// One entry of the list. `text` is empty when the tree has no text for it, and `missing` says what
/// is missing instead; `path` is where the text is in the tree, or where it would be.
pub struct Entry {
    pub title: &'static str,
    pub path: &'static str,
    pub text: &'static str,
    pub missing: &'static str,
}

pub const ENTRIES: &[Entry] = &[
    Entry {
        title: "What is on this disk",
        path: "README.md",
        // Written for the person installing, not the people who keep the tree: what is copied,
        // what the chosen disk loses, what the stick keeps, and what the list on the left is.
        text: "This installer copies Bramble from the USB stick onto the disk you choose: the kernel, \
 the window server, the desktop, the apps and the packages. The disk you choose is erased before \
 the copy begins. The stick is never written to and keeps its own copy of Bramble. The list on \
 the left is every licence this software carries, and the places it has no text for.",
        missing: "",
    },
    Entry {
        title: "Inter",
        path: "assets/fonts/Inter-OFL.txt",
        text: include_str!("../../../../assets/fonts/Inter-OFL.txt"),
        missing: "",
    },
    Entry {
        title: "DejaVu Sans Mono",
        path: "assets/fonts/DejaVu-LICENSE.txt",
        text: include_str!("../../../../assets/fonts/DejaVu-LICENSE.txt"),
        missing: "",
    },
    Entry {
        title: "JetBrains Mono",
        path: "assets/fonts/JetBrainsMono-OFL.txt",
        text: include_str!("../../../../assets/fonts/JetBrainsMono-OFL.txt"),
        missing: "",
    },
    Entry {
        title: "Fira Mono",
        path: "assets/fonts/FiraMono-OFL.txt",
        text: include_str!("../../../../assets/fonts/FiraMono-OFL.txt"),
        missing: "",
    },
    Entry {
        title: "Courier Prime",
        path: "assets/fonts/CourierPrime-OFL.txt",
        text: include_str!("../../../../assets/fonts/CourierPrime-OFL.txt"),
        missing: "",
    },
    Entry {
        title: "The fonts as they are shipped",
        path: "assets/fonts/README.md",
        text: "The screen draws with subsets of the fonts above, and the terminal with subsets of \
 DejaVu Sans Mono, JetBrains Mono, Fira Mono and Courier Prime. Each subset keeps the letters the \
 interface and a terminal need, without hinting or layout tables, and a few characters are built \
 from each font's own letters and strokes so the keyboard layouts type what they say.\n\n\
 Subsetting does not change what a font is licensed to allow: the text above is the licence for \
 what is installed here.",
        missing: "",
    },
    Entry {
        title: "Bramble's own terms",
        path: "LICENCE",
        text: "",
        missing: "This tree carries no licence text for Bramble itself, so there is no wording here \
 to agree to. The fonts above are the licences this install does carry.",
    },
    Entry {
        title: "Firmware specifications the drivers follow",
        path: "src/uefi, src/ahci.rs, src/usb/xhci.rs, src/nvme, src/fs/part.rs, src/fs/fat.rs",
        text: "",
        missing: "The drivers for the firmware, the disks and the ports are written to published \
 specifications: UEFI and the Platform Init interface, the GUID Partition Table format, the FAT \
 on-disk format, AHCI, xHCI, NVM Express, the SD and SD Host specifications, PCI and the USB \
 device classes. Their texts belong to the bodies that publish them and are not redistributed with \
 Bramble, so no wording from them appears here. Nothing in Bramble is copied from another \
 operating system's source.",
    },
    Entry {
        title: "Wireless firmware, on the Raspberry Pi",
        path: "boot/firmware/LICENCE.cypress",
        text: "",
        missing: "The Wi-Fi and Bluetooth firmware for the Raspberry Pi boards carries a Cypress \
 licence, and the Pi's own boot firmware a Broadcom one. Neither is part of this Wyse build and \
 neither is on this stick, so this install will not put either on the disk.",
    },
    Entry {
        title: "Packages",
        path: "sdk/package-info.txt",
        text: "",
        missing: "Software from the package repository carries its own licence, recorded with the \
 package list and shown by the Packages app and by `pkg info NAME`. This install copies the \
 packages that came on the stick and nothing else; their licences travel with them in the \
 package metadata on the new disk.",
    },
];

/// The title of one entry, for the list down the side of the pane.
pub fn title(i: usize) -> &'static str {
    ENTRIES[i.min(ENTRIES.len() - 1)].title
}

/// The body of one entry: its text, or the words that say what is missing.
pub fn body(i: usize) -> String {
    let e = &ENTRIES[i.min(ENTRIES.len() - 1)];
    if e.text.is_empty() {
        format!("{}\n\nNo text: {}\n\nThis entry is listed as missing rather than described in \
 words the project has not written.", e.missing, e.path)
    } else {
        e.text.to_string()
    }
}

pub fn has_text(i: usize) -> bool {
    !ENTRIES[i.min(ENTRIES.len() - 1)].text.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts are continued string literals, and a continuation eats the newline and every
    /// space after it. A line that ends in a backslash must therefore keep its joining space
    /// before the backslash, or end in a \n escape where no space is wanted; otherwise the
    /// printed words run together, "libraries,written".
    #[test]
    fn every_joined_line_keeps_its_space() {
        for src in [
            include_str!("main.rs"),
            include_str!("pane.rs"),
            include_str!("ctl.rs"),
            include_str!("licence.rs"),
        ] {
            for (n, line) in src.lines().enumerate() {
                let t = line.trim_end();
                // A line that ends in an escaped backslash is not a continuation.
                if !t.ends_with('\\') || t.ends_with("\\\\") {
                    continue;
                }
                let before = t.as_bytes()[t.len() - 2];
                assert!(
                    before == b' ' || before == b'n',
                    "line {}: the join of {:?} loses its space",
                    n + 1,
                    t
                );
            }
        }
    }

    /// The texts as they print: a lower case never runs into a capital (that is a join that lost
    /// its space), and a comma or semicolon never runs into a letter. The capitals the font
    /// licences do carry are allowed by name.
    #[test]
    fn the_printed_text_joins_no_words() {
        let allowed = ["aV", "rP", "sM", "tB", "xH"];
        for i in 0..ENTRIES.len() {
            let text = body(i);
            let b = text.as_bytes();
            for (n, w) in b.windows(2).enumerate() {
                let a = w[0] as char;
                let c = w[1] as char;
                let near = text
                    [n.saturating_sub(16)..(n + 20).min(text.len())]
                    .to_string()
                    .replace('\n', " ");
                if a.is_ascii_lowercase() && c.is_ascii_uppercase() {
                    let pair: String = [a, c].iter().collect();
                    assert!(
                        allowed.contains(&pair.as_str()),
                        "{}: {near}",
                        ENTRIES[i].title
                    );
                }
                if (a == ',' || a == ';') && c.is_ascii_alphabetic() {
                    panic!("{}: {near}", ENTRIES[i].title);
                }
            }
        }
    }
}
