//! What the installer says about licences, and where each word came from.
//!
//! The specification asks for the project's own licence files and for the gaps to be listed rather
//! than filled in with invented terms, so that is what this is: the five texts the tree carries
//! under `assets/fonts`, taken at build time from those files, and then the things the tree has no
//! text for, named. Nothing here writes a licence; it quotes or it says the text is not there.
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
        text: "Bramble is a whole computer: a kernel, a window server, a desktop, apps and libraries,\
 written for the machines it runs on rather than adapted from another system.\n\n\
 This installer copies that system from the USB stick this computer started from onto one of the\
 computer's own disks. It writes a new partition table over whatever is on that disk, builds one\
 FAT32 volume the firmware can start from, and copies the kernel, the loader and the archives of\
 system files and packages. The stick is not written to and stays able to start the machine on its\
 own.\n\n\
 The sections below are the licences this build carries. The first five are the texts that came with\
 the fonts the screen is drawn with, which are the only licence texts this tree holds. After them\
 is what the tree has no text for, listed as it is rather than paraphrased.",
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
        text: "The screen draws with subsets of the fonts above, and the terminal with subsets of\
 DejaVu Sans Mono, JetBrains Mono, Fira Mono and Courier Prime. Each subset keeps the letters the\
 interface and a terminal need, without hinting or layout tables, and a few characters are built\
 from each font's own letters and strokes so the keyboard layouts type what they say.\n\n\
 Subsetting does not change what a font is licensed to allow: the text above is the licence for\
 what is installed here.",
        missing: "",
    },
    Entry {
        title: "Bramble's own terms",
        path: "LICENCE",
        text: "",
        missing: "This tree carries no licence text for Bramble itself, so there is no wording here\
 to agree to. The fonts below are the licences this build does carry.",
    },
    Entry {
        title: "Firmware specifications the drivers follow",
        path: "src/uefi, src/ahci.rs, src/usb/xhci.rs, src/nvme, src/fs/part.rs, src/fs/fat.rs",
        text: "",
        missing: "The drivers for the firmware, the disks and the ports are written to published\
 specifications: UEFI and the Platform Init interface, the GUID Partition Table format, the FAT\
 on-disk format, AHCI, xHCI, NVM Express, the SD and SD Host specifications, PCI and the USB\
 device classes. Their texts belong to the bodies that publish them and are not redistributed with\
 Bramble, so no wording from them appears here. Nothing in Bramble is copied from another\
 operating system's source.",
    },
    Entry {
        title: "Wireless firmware, on the Raspberry Pi",
        path: "boot/firmware/LICENCE.cypress",
        text: "",
        missing: "The Wi-Fi and Bluetooth firmware for the Raspberry Pi boards carries a Cypress\
 licence, and the Pi's own boot firmware a Broadcom one. Neither is part of this Wyse build and\
 neither is on this stick, so this install will not put either on the disk.",
    },
    Entry {
        title: "Packages",
        path: "sdk/package-info.txt",
        text: "",
        missing: "Software from the package repository carries its own licence, recorded with the\
 package list and shown by the Packages app and by `pkg info NAME`. This install copies the\
 packages that came on the stick and nothing else; their licences travel with them in the\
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
        format!("{}\n\nNo text: {}\n\nThis entry is listed as missing rather than described in\
 words the project has not written.", e.missing, e.path)
    } else {
        e.text.to_string()
    }
}

pub fn has_text(i: usize) -> bool {
    !ENTRIES[i.min(ENTRIES.len() - 1)].text.is_empty()
}
