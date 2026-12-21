//! Codec enumeration, Configuration Default decode, output path selection
//! and the power-up verb list.
//!
//! Enumeration follows the top-down scheme of spec 7.2: the root node (NID
//! 0) reports the function groups through the Subordinate Node Count
//! parameter (spec 7.3.4.3); each Audio Function Group (Function Group Type
//! 01h, spec 7.3.4.4) reports its widgets the same way; every widget is
//! described by the Audio Widget Capabilities parameter (spec 7.3.4.6).
//! Pin widgets carry Pin Capabilities (spec 7.3.4.9) and a Configuration
//! Default register (spec 7.3.3.31). Widgets with inputs carry a
//! Connection List (spec 7.1.2, 7.3.4.11) read back with Get Connection
//! List Entry (spec 7.3.3.3), short form four entries per response and long
//! form two.
//!
//! The walk runs over a [`Transport`]: one verb in, one response out. The
//! real driver implements Transport on top of the CORB/RIRB pair from
//! [`crate::hda::corb`] (a batch, one doorbell, completion by the RIRB
//! interrupt); host tests implement it against a simulated codec.

use crate::hda::corb::{
    cmd, cmd_wide, CONFIG_DEFAULT, CONN_SEL_SET, CONV_CTRL_SET, EAPD_SET, GET_CONN_LIST,
    ELD_GET, GET_PARAMETER, IMPL_ID, PIN_CTRL_SET, PIN_SENSE, PWR_SET, SET_AMP, SET_STREAM_FMT,
    UNSOL_SET,
};
use crate::hda::MAX_POWER_VERBS;

/// Nodes held per codec: the whole addressable node space.
///
/// The size is the specification's, not a guess at a part. Spec 7.1.2 gives a
/// NID seven bits in short form and fifteen in long form, and spec 7.1.2 with
/// Figure 52 gives the verb field for it seven bits with bit 27 reserved for
/// an indirect scheme the same section leaves "to be specified": 128 nodes is
/// therefore the largest codec a driver can address at all, however many the
/// Subordinate Node Count parameter claims (its count field is eight bits, so
/// a function group may report up to 255). The table is indexed by NID, so a
/// full-size desktop part - the Realtek at address 0 of the Wyse has over
/// forty widgets - is walked whole and nothing is refused for being large.
pub const MAX_NODES: usize = 128;
/// Connection list entries kept per codec, in one arena rather than one array
/// per widget. Spec 7.3.4.11: the length is a seven-bit integer, so a widget
/// may name up to 127 entries, and spec 7.1.2 lets two of those name a range
/// that expands to as many as 128 distinct nodes - so a per-widget array big
/// enough for one list would cost 128 * 128 bytes per codec. The lists of a
/// real desktop codec together run to about a hundred entries; 512 leaves
/// several times that, and a codec that needs more has its lists cut short
/// and said so in `CodecInfo::notes`.
pub const MAX_CONN: usize = 512;
/// The most entries kept for one widget: every addressable NID (spec 7.1.2,
/// Figure 51: a list of 127 entries whose pairs are ranges covers the node
/// space and no more).
pub const MAX_CONN_LIST: usize = 128;
/// Largest pin <- (selector/mixer)* <- DAC chain. The specification bounds
/// nothing here; eight intermediate widgets is deeper than any desktop part
/// routes, and a chain that would be deeper is dropped and noted.
pub const MAX_CHAIN: usize = 8;
/// Largest number of output paths kept. Output pins beyond this are dropped
/// in the order spec 7.3.3.31 gives them - lowest Default Association and
/// Sequence first - and the drop is noted.
pub const MAX_PATHS: usize = 16;
/// Output-capable pins looked at before the best `MAX_PATHS` are kept, so a
/// codec with more jacks than paths cannot lose the one that matters by
/// being enumerated late.
pub const MAX_PINS: usize = MAX_NODES;
/// What the walk records about one codec.
pub const MAX_NOTES: usize = 8;

/// Widget type, the Type field of Audio Widget Capabilities (spec 7.3.4.6,
/// Table 138).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetType {
    /// Audio output converter (DAC or digital formatter).
    Output,
    /// Audio input converter (ADC).
    Input,
    /// Mixer (summing amp).
    Mixer,
    /// Selector (multiplexer).
    Selector,
    /// Pin complex.
    Pin,
    /// Power widget.
    Power,
    /// Volume knob widget.
    VolKnob,
    /// Beep generator widget.
    Beep,
    /// Vendor defined audio widget (type Fh).
    Vendor,
}

/// Node type from the Function Group Type parameter (spec 7.3.4.4, Table
/// 137): only 01h is an Audio Function Group.
pub const FG_TYPE_AUDIO: u8 = 0x01;

/// Parameter ids (spec 7.3.4).
pub const PARAM_VENDOR_ID: u8 = 0x00;
/// Revision id (spec 7.3.4.2).
pub const PARAM_REVISION_ID: u8 = 0x02;
/// Subordinate node count (spec 7.3.4.3).
pub const PARAM_SUB_NODES: u8 = 0x04;
/// Function group type (spec 7.3.4.4).
pub const PARAM_FG_TYPE: u8 = 0x05;
/// Audio function group capabilities (spec 7.3.4.5).
pub const PARAM_AFG_CAPS: u8 = 0x08;
/// Audio widget capabilities (spec 7.3.4.6).
pub const PARAM_WIDGET_CAPS: u8 = 0x09;
/// Pin capabilities (spec 7.3.4.9).
pub const PARAM_PIN_CAPS: u8 = 0x0C;
/// Input amplifier capabilities (spec 7.3.4.10).
pub const PARAM_IN_AMP_CAPS: u8 = 0x0D;
/// Output amplifier capabilities (spec 7.3.4.10).
pub const PARAM_OUT_AMP_CAPS: u8 = 0x12;
/// Connection list length (spec 7.3.4.11).
pub const PARAM_CONN_LEN: u8 = 0x0E;
/// Supported PCM size and rates (spec 7.3.4.7): bits 11:0 the sample rates, bits
/// 20:16 the sample widths.
pub const PARAM_PCM_SIZES_SUPP: u8 = 0x0A;

/// Decoded Audio Widget Capabilities (spec 7.3.4.6, Figure 86).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WidgetCaps {
    /// Widget type (Table 138).
    pub wtype: WidgetType,
    /// Sample delay through the widget (bits 19:16).
    pub delay: u8,
    /// Maximum channels: (ChanCountExt << 1 | ChanCountLSB) + 1.
    pub max_chans: u8,
    /// Connection list present (bit 8).
    pub conn_list: bool,
    /// Unsolicited response capable (bit 7).
    pub unsol: bool,
    /// Power state control supported (bit 10).
    pub power_cntrl: bool,
    /// Digital widget (bit 9).
    pub digital: bool,
    /// Processing widget (bit 6).
    pub proc: bool,
    /// Stripe capable (bit 5).
    pub stripe: bool,
    /// Contains its own format information (bit 4).
    pub fmt_override: bool,
    /// Contains its own amplifier parameters (bit 3).
    pub amp_override: bool,
    /// Output amplifier present (bit 2).
    pub out_amp: bool,
    /// Input amplifier present (bit 1).
    pub in_amp: bool,
    /// Stereo widget (bit 0, the low bit of the channel count).
    pub stereo: bool,
}

/// Decode the Audio Widget Capabilities parameter value (spec 7.3.4.6): type in
/// bits 23:20, delay in 19:16, channel count in 15:13 and 0, then one bit each
/// for content protection 12, swap 11, power 10, digital 9, connection list 8,
/// unsolicited 7, processing 6, stripe 5, format 4, amplifier override 3, output
/// amplifier 2 and input amplifier 1. Two real words to check a change against:
/// a Realtek DAC answers 0x41d, its headphone pin 0x40058d.
pub const fn widget_caps_decode(v: u32) -> WidgetCaps {
    let wtype = match (v >> 20) & 0xF {
        0 => WidgetType::Output,
        1 => WidgetType::Input,
        2 => WidgetType::Mixer,
        3 => WidgetType::Selector,
        4 => WidgetType::Pin,
        5 => WidgetType::Power,
        6 => WidgetType::VolKnob,
        7 => WidgetType::Beep,
        0xF => WidgetType::Vendor,
        _ => WidgetType::Vendor,
    };
    WidgetCaps {
        wtype,
        delay: ((v >> 16) & 0xF) as u8,
        max_chans: ((((v >> 13) & 0x7) << 1) | (v & 1)) as u8 + 1,
        conn_list: v & (1 << 8) != 0,
        unsol: v & (1 << 7) != 0,
        power_cntrl: v & (1 << 10) != 0,
        digital: v & (1 << 9) != 0,
        proc: v & (1 << 6) != 0,
        stripe: v & (1 << 5) != 0,
        fmt_override: v & (1 << 4) != 0,
        amp_override: v & (1 << 3) != 0,
        out_amp: v & (1 << 2) != 0,
        in_amp: v & (1 << 1) != 0,
        stereo: v & 1 != 0,
    }
}

/// Decoded Pin Capabilities (spec 7.3.4.9, Figure 89).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinCaps {
    /// High bit rate capable, HDMI pins (bit 27).
    pub hbr: bool,
    /// Display Port capable (bit 24).
    pub dp: bool,
    /// HDMI capable (bit 7).
    pub hdmi: bool,
    /// VRef levels supported (bits 15:8).
    pub vref: u8,
    /// EAPD pin controlled by this widget (bit 16).
    pub eapd: bool,
    /// Balanced pins (bit 6).
    pub balanced: bool,
    /// Input capable (bit 5).
    pub in_cap: bool,
    /// Output capable (bit 4).
    pub out_cap: bool,
    /// Headphone drive capable (bit 3).
    pub hp_drive: bool,
    /// Presence detect capable (bit 2).
    pub presence: bool,
    /// Impedance measurement trigger required (bit 1).
    pub trigger: bool,
    /// Impedance sense capable (bit 0).
    pub impedance: bool,
}

/// Decode a Pin Capabilities parameter value (spec 7.3.4.9).
pub const fn pin_caps_decode(v: u32) -> PinCaps {
    PinCaps {
        hbr: v & (1 << 27) != 0,
        dp: v & (1 << 24) != 0,
        hdmi: v & (1 << 7) != 0,
        vref: ((v >> 8) & 0xFF) as u8,
        eapd: v & (1 << 16) != 0,
        balanced: v & (1 << 6) != 0,
        in_cap: v & (1 << 5) != 0,
        out_cap: v & (1 << 4) != 0,
        hp_drive: v & (1 << 3) != 0,
        presence: v & (1 << 2) != 0,
        trigger: v & (1 << 1) != 0,
        impedance: v & 1 != 0,
    }
}
/// Decoded Configuration Default (spec 7.3.3.31, Figure 74).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinConfig {
    /// Port connectivity, bits 31:30 (Table 109): 0 jack, 1 none, 2 fixed
    /// device, 3 jack plus internal device.
    pub port_conn: u8,
    /// Location, bits 29:24 (Table 110): bits 29:28 gross location, bits
    /// 27:24 geometric location.
    pub location: u8,
    /// Default device, bits 23:20 (Table 111): 0 line out, 1 speaker, 2 HP
    /// out, 4 SPDIF out, 5 digital other out, 9 AUX, 10 (Ah) mic in, ...
    pub device: u8,
    /// Connection type, bits 19:16 (Table 112): 1 is a 1/8" jack, 6 other
    /// digital, ...
    pub conn_type: u8,
    /// Jack color, bits 15:12 (Table 113).
    pub color: u8,
    /// Misc, bits 11:8 (Table 114): bit 0 set means no presence detect.
    pub misc: u8,
    /// Default association, bits 7:4: 0 reserved, 15 lowest priority.
    pub assoc: u8,
    /// Sequence within the association, bits 3:0.
    pub seq: u8,
}

/// Decode a Configuration Default register value (spec 7.3.3.31).
pub const fn pin_config_decode(v: u32) -> PinConfig {
    PinConfig {
        port_conn: ((v >> 30) & 0x3) as u8,
        location: ((v >> 24) & 0x3F) as u8,
        device: ((v >> 20) & 0xF) as u8,
        conn_type: ((v >> 16) & 0xF) as u8,
        color: ((v >> 12) & 0xF) as u8,
        misc: ((v >> 8) & 0xF) as u8,
        assoc: ((v >> 4) & 0xF) as u8,
        seq: (v & 0xF) as u8,
    }
}

/// Default device encodings used by path selection (spec 7.3.3.31, Table
/// 111).
pub const DEV_LINE_OUT: u8 = 0;
/// Speaker (spec 7.3.3.31, Table 111).
pub const DEV_SPEAKER: u8 = 1;
/// Headphone out (spec 7.3.3.31, Table 111).
pub const DEV_HP_OUT: u8 = 2;
/// Mic in (spec 7.3.3.31, Table 111).
pub const DEV_MIC_IN: u8 = 0xA;

/// Decoded amplifier capabilities (spec 7.3.4.10, Figure 91).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AmpCaps {
    /// Mute capable (bit 31).
    pub mute: bool,
    /// Step size in 0.25 dB units (bits 22:16).
    pub step: u8,
    /// Number of steps minus 1 (bits 14:8).
    pub steps: u8,
    /// The step that yields 0 dB (bits 6:0).
    pub offset: u8,
}

/// Decode an amplifier capabilities parameter value (spec 7.3.4.10).
pub const fn amp_caps_decode(v: u32) -> AmpCaps {
    AmpCaps {
        mute: v & (1 << 31) != 0,
        step: ((v >> 16) & 0x7F) as u8,
        steps: ((v >> 8) & 0x7F) as u8,
        offset: (v & 0x7F) as u8,
    }
}

/// What the walk had to give up on, and where. The tables above are sized to
/// the biggest codec the specification allows a driver to address, so one of
/// these is a codec reporting something illegal or a machine with an unusual
/// part - never a size the driver chose to refuse. Enumeration carries on
/// around every one of them: an odd widget costs itself, not the codec.
impl core::fmt::Display for Limit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Limit::Widgets => "node count past the addressable space",
            Limit::ConnList => "connection list past the per-widget table",
            Limit::ConnArena => "connection arena full",
            Limit::LongForm => "long-form node id the verb cannot reach",
            Limit::RangePair => "range entry with nothing to range from",
            Limit::Depth => "route deeper than the chain table",
            Limit::Candidates => "candidate routes full",
            Limit::Paths => "output pins past the path table",
            Limit::Absent => "node answering nothing",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// A function group reported more nodes than the addressable node space
    /// holds; `want` is what it reported, `got` what was walked.
    Widgets,
    /// A connection list longer than `MAX_CONN_LIST` after range expansion;
    /// the first `got` of `want` entries are kept.
    ConnList,
    /// The codec's connection-list arena was full at this widget; the list is
    /// kept up to the entries that fit.
    ConnArena,
    /// A long-form entry named a node beyond `MAX_NODES`, which the verb
    /// format cannot address; the entry is dropped.
    LongForm,
    /// The range indicator was set on the first entry, or on two sequential
    /// entries (spec 7.1.2 forbids both); the entry is taken as independent.
    RangePair,
    /// A chain deeper than `MAX_CHAIN`; the route through it is not offered.
    Depth,
    /// The candidate-route table was full; routes past it are not offered.
    Candidates,
    /// More output pins than `MAX_PATHS`; the lowest-priority ones are
    /// dropped.
    Paths,
    /// A widget that answers the Audio Widget Capabilities query with zero:
    /// the NID is not implemented, and a verb hole inside a reported range
    /// must not be read as a mono output converter.
    Absent,
}

/// One limit met at one node.
#[derive(Debug, Clone, Copy)]
pub struct Note {
    /// Widget the walk was reading, 0 for the root node.
    pub nid: u8,
    /// What was given up on.
    pub what: Limit,
    /// What the codec asked for.
    pub want: u16,
    /// What was kept.
    pub got: u16,
}

/// One node of a codec's widget graph. `CodecInfo::nodes` is indexed by NID
/// and `CodecInfo::present` says which rows are live, so a lookup is one bit
/// test and one load rather than a scan of the table.
#[derive(Debug, Clone, Copy)]
pub struct Node {
    /// Node id.
    pub nid: u8,
    /// True for the Audio Function Group node itself.
    pub is_afg: bool,
    /// Widget capabilities (valid for widget nodes).
    pub caps: WidgetCaps,
    /// Pin capabilities (pin widgets).
    pub pin: Option<PinCaps>,
    /// Configuration Default (pin widgets).
    pub config: Option<PinConfig>,
    /// Start of this widget's connection list in `CodecInfo::conn`.
    pub conn_off: u16,
    /// Entries kept, after range expansion (spec 7.1.2) and after any
    /// truncation a note records.
    pub conn_len: u8,
    /// Entries the widget reported, before expansion: the difference between
    /// the two is what a range cost.
    pub conn_seen: u8,
    /// The list came back in long form (spec 7.3.4.11, bit 7).
    pub conn_long: bool,
    /// Own output amplifier capabilities; `None` when the widget has no
    /// output amp or uses the function group defaults.
    pub out_amp: Option<AmpCaps>,
    /// The same for the input amplifiers a mixer or a selector has, one per
    /// connection, which share one set of capabilities.
    pub in_amp: Option<AmpCaps>,
}

/// Everything the walk learned about one codec.
#[derive(Debug, Clone, Copy)]
pub struct CodecInfo {
    /// Codec address (SDI line id, spec 5.5.3.2).
    pub cad: u8,
    /// Vendor id (root node, parameter 00h, bits 31:16).
    pub vendor: u16,
    /// Device id (root node, parameter 00h, bits 15:0).
    pub device: u16,
    /// Revision id (root node, parameter 02h).
    pub revision: u32,
    /// Implementation identification (spec 7.3.3.30).
    pub impl_id: u32,
    /// NID of the first Audio Function Group, 0 when the codec has none.
    pub afg: u8,
    /// Every Audio Function Group's node, as a bitmask over the addressable
    /// NIDs: a codec with a modem group and an audio group has widgets in
    /// both, and the power-up list needs the audio group's NID to speak of
    /// the function as a whole.
    pub audio_fgs: [u64; MAX_NODES / 64],
    /// AFG default output amplifier capabilities (spec 7.3.4.10 applies the
    /// function group defaults to widgets without their own). Held once: it
    /// is one answer that applies to every widget without its own.
    pub def_out_amp: Option<AmpCaps>,
    /// AFG default input amplifier capabilities, held the same way.
    pub def_in_amp: Option<AmpCaps>,
    /// Node table, indexed by NID; `present` says which rows describe a
    /// widget. Stale rows are never read, which is what lets `reset` clear
    /// two words instead of the table.
    pub nodes: [Node; MAX_NODES],
    /// One bit per addressable NID.
    pub present: [u64; MAX_NODES / 64],
    /// Number of live rows in `nodes`, for the report.
    pub n: usize,
    /// The connection lists of every widget, end to end.
    pub conn: [u8; MAX_CONN],
    /// Next free entry in `conn`.
    pub conn_used: u16,
    /// What the walk gave up on, oldest first.
    pub notes: [Note; MAX_NOTES],
    /// Number of live entries in `notes`.
    pub n_notes: usize,
    /// Widgets dropped because the notes were full, so a report can say the
    /// list it shows is not the whole list.
    pub notes_lost: u16,
    /// NIDs inside a reported widget range that answered the Audio Widget
    /// Capabilities query with zero: a hole in the node numbers, not a widget.
    /// Counted rather than noted, because a codec with an unpopulated run of
    /// NIDs would otherwise spend every note slot on them.
    pub holes: u16,
}

impl CodecInfo {
    /// An empty table for one codec address.
    pub const fn new(cad: u8) -> Self {
        let mut info = CodecInfo {
            cad,
            vendor: 0,
            device: 0,
            revision: 0,
            impl_id: 0,
            afg: 0,
            audio_fgs: [0; MAX_NODES / 64],
            def_out_amp: None,
            def_in_amp: None,
            nodes: [node_blank(); MAX_NODES],
            present: [0; MAX_NODES / 64],
            n: 0,
            conn: [0; MAX_CONN],
            conn_used: 0,
            notes: [Note {
                nid: 0,
                what: Limit::Widgets,
                want: 0,
                got: 0,
            }; MAX_NOTES],
            n_notes: 0,
            notes_lost: 0,
            holes: 0,
        };
        info.cad = cad;
        info
    }

    /// Clear the table for a fresh walk. Two words and a counter, not a
    /// memset of six kilobytes: the interrupt-driven walk replays itself
    /// after every response, and a walk of a full-size codec is over a
    /// hundred replays (see [`crate::hda::kern`]).
    pub fn reset(&mut self, cad: u8) {
        self.cad = cad;
        self.vendor = 0;
        self.device = 0;
        self.revision = 0;
        self.impl_id = 0;
        self.afg = 0;
        self.audio_fgs = [0; MAX_NODES / 64];
        self.def_out_amp = None;
        self.def_in_amp = None;
        self.present = [0; MAX_NODES / 64];
        self.n = 0;
        self.conn_used = 0;
        self.n_notes = 0;
        self.notes_lost = 0;
        self.holes = 0;
    }

    /// Look up a node by NID: a bit test and an index, no scan.
    pub fn node(&self, nid: u8) -> Option<&Node> {
        let i = nid as usize;
        if i >= MAX_NODES || self.present[i / 64] & (1u64 << (i % 64)) == 0 {
            return None;
        }
        Some(&self.nodes[i])
    }

    /// The connection list of one node (spec 7.1.2, ranges expanded).
    pub fn conn(&self, node: &Node) -> &[u8] {
        let start = node.conn_off as usize;
        let end = (start + node.conn_len as usize).min(MAX_CONN);
        &self.conn[start..end]
    }

    /// Record that a limit was met. The first `MAX_NOTES` are kept and the
    /// rest count `notes_lost`.
    pub fn note(&mut self, nid: u8, what: Limit, want: u16, got: u16) {
        if self.n_notes < MAX_NOTES {
            self.notes[self.n_notes] = Note { nid, what, want, got };
            self.n_notes += 1;
        } else {
            self.notes_lost += 1;
        }
    }

    /// Mark a node live. The row must already hold the node.
    fn insert(&mut self, node: Node) {
        let i = node.nid as usize;
        let bit = 1u64 << (i % 64);
        if self.present[i / 64] & bit == 0 {
            self.n += 1;
        }
        self.present[i / 64] |= bit;
        self.nodes[i] = node;
    }

    /// Append one connection list entry to the codec's arena, false when
    /// there is no room left for it.
    fn push_conn(&mut self, nid: u8) -> bool {
        if self.conn_used as usize >= MAX_CONN {
            return false;
        }
        self.conn[self.conn_used as usize] = nid;
        self.conn_used += 1;
        true
    }
}

/// Verb transport for the enumeration walk: one command in, one response
/// out. The production implementation batches through CORB and waits for
/// the RIRB interrupt; tests answer from a simulated codec.
pub trait Transport {
    /// Send `cmd` (already encoded with codec address and NID) to the codec
    /// and return its 32-bit response.
    fn verb(&mut self, cad: u8, nid: u8, cmd: u32) -> Result<u32, WalkError>;
}

/// Errors from enumeration and path selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkError {
    /// The transport could not deliver a verb or obtain a response.
    Verb,
    /// The codec has no Audio Function Group (spec 7.3.4.4).
    NoAudioFg,
    /// A node or connection count overflowed the fixed tables.
    TooMany,
    /// A connection list used a reserved encoding (range on the first or
    /// on two sequential entries, spec 7.1.2).
    BadConnList,
}

/// Read one parameter (spec 7.3.3.1).
fn param<T: Transport>(t: &mut T, cad: u8, nid: u8, id: u8) -> Result<u32, WalkError> {
    t.verb(cad, nid, cmd(cad, nid, GET_PARAMETER, id))
}

/// Read the Configuration Default (spec 7.3.3.31).
fn config_default<T: Transport>(t: &mut T, cad: u8, nid: u8) -> Result<u32, WalkError> {
    t.verb(cad, nid, cmd(cad, nid, CONFIG_DEFAULT, 0))
}

/// The range indicator of a connection list entry (spec 7.1.2, Figure 51):
/// bit 7 of a short-form entry, bit 15 of a long-form one.
const fn entry_range(raw: u32, long: bool) -> bool {
    if long {
        raw & (1 << 15) != 0
    } else {
        raw & 0x80 != 0
    }
}

/// The node id a connection list entry names. Long form carries fifteen bits;
/// a value beyond the addressable node space cannot be spoken to at all, since
/// the verb format gives the node seven bits and reserves the eighth for an
/// indirect scheme the specification never defined (spec 7.1.2, Figure 52).
const fn entry_nid(raw: u32, long: bool) -> u32 {
    if long {
        raw & 0x7FFF
    } else {
        raw & 0x7F
    }
}

/// Keep one expanded entry for `node`, noting the limit that stopped it. False
/// means the list should stop here rather than ask for entries that cannot be
/// kept; the read loop takes that as the end of the widget's list.
fn keep_entry(info: &mut CodecInfo, node: &mut Node, nid: u8) -> bool {
    if node.conn_len as usize >= MAX_CONN_LIST {
        info.note(node.nid, Limit::ConnList, node.conn_seen as u16, node.conn_len as u16);
        return false;
    }
    if !info.push_conn(nid) {
        info.note(node.nid, Limit::ConnArena, node.conn_seen as u16, node.conn_len as u16);
        return false;
    }
    node.conn_len += 1;
    true
}

/// Read a connection list (spec 7.3.3.3, 7.3.4.11) into the codec's arena,
/// expanding range entries (spec 7.1.2). Short form returns four entries per
/// response and the index steps by four; long form returns two entries per
/// response with the index required to be even. Entries past the end of the
/// list are padding and are not added.
///
/// Nothing the list can do to the walk stops the walk. A range indicator on
/// the first entry or on two sequential entries is illegal (spec 7.1.2), so
/// the entry is taken as the independent node it names and noted; a long-form
/// entry beyond the addressable node space is dropped and noted; a list the
/// tables cannot hold is cut short and noted. The widget that asked for it
/// still describes what was read, and every other widget of the codec is
/// still enumerated.
fn read_conn_list<T: Transport>(
    t: &mut T,
    cad: u8,
    info: &mut CodecInfo,
    node: &mut Node,
) -> Result<(), WalkError> {
    let len_raw = param(t, cad, node.nid, PARAM_CONN_LEN)?;
    let long = len_raw & (1 << 7) != 0;
    let len = (len_raw & 0x7F) as usize;
    node.conn_long = long;
    node.conn_seen = len.min(u8::MAX as usize) as u8;
    node.conn_off = info.conn_used;
    // `pending` holds the last independent entry: it becomes the start of a
    // range only when the next entry carries the range indicator (spec
    // 7.1.2). An entry held pending is not in the arena yet.
    let mut pending: Option<u8> = None;
    let mut stopped = false;
    let mut idx = 0usize;
    while idx < len && !stopped {
        let resp = t.verb(cad, node.nid, cmd(cad, node.nid, GET_CONN_LIST, idx as u8))?;
        let step = if long { 2 } else { 4 };
        for k in 0..step {
            if idx + k >= len {
                break;
            }
            let word = if long {
                if k == 0 {
                    resp & 0xFFFF
                } else {
                    resp >> 16
                }
            } else {
                (resp >> (8 * k)) & 0xFF
            };
            idx += 1;
            let nid = entry_nid(word, long);
            if !entry_range(word, long) {
                if let Some(p) = pending.take() {
                    stopped = !keep_entry(info, node, p);
                }
                if stopped {
                    break;
                }
                if nid >= MAX_NODES as u32 {
                    // Long form can name 32768 nodes; the verb cannot reach
                    // past 128 of them.
                    info.note(node.nid, Limit::LongForm, nid as u16, 0);
                    continue;
                }
                pending = Some(nid as u8);
                continue;
            }
            // A range entry. It is illegal on the first entry of the list and
            // on an entry following another range entry (spec 7.1.2), and
            // both cases leave nothing to take as the start.
            let Some(start) = pending.take() else {
                info.note(node.nid, Limit::RangePair, nid as u16, 0);
                if nid < MAX_NODES as u32 {
                    pending = Some(nid as u8);
                }
                continue;
            };
            let end = (nid as u8).min((MAX_NODES - 1) as u8);
            if nid >= MAX_NODES as u32 {
                info.note(node.nid, Limit::LongForm, nid as u16, u16::from(end));
            }
            if end < start {
                info.note(node.nid, Limit::RangePair, u16::from(end), u16::from(start));
                stopped = !keep_entry(info, node, start);
                continue;
            }
            let mut v = start;
            loop {
                stopped = !keep_entry(info, node, v);
                if stopped || v == end {
                    break;
                }
                v += 1;
            }
            if stopped {
                break;
            }
        }
    }
    if !stopped
        && let Some(p) = pending
    {
        keep_entry(info, node, p);
    }
    Ok(())
}

/// A blank node: an Audio Function Group row, or a slot the walk has not
/// filled. Only a row `CodecInfo::present` marks is ever read.
const fn node_blank() -> Node {
    Node {
        nid: 0,
        is_afg: false,
        caps: WidgetCaps {
            wtype: WidgetType::Vendor,
            delay: 0,
            max_chans: 0,
            conn_list: false,
            unsol: false,
            power_cntrl: false,
            digital: false,
            proc: false,
            stripe: false,
            fmt_override: false,
            amp_override: false,
            out_amp: false,
            in_amp: false,
            stereo: false,
        },
        pin: None,
        config: None,
        conn_off: 0,
        conn_len: 0,
        conn_seen: 0,
        conn_long: false,
        out_amp: None,
        in_amp: None,
    }
}

/// Enumerate one codec (spec 7.2): root node, function groups, every Audio
/// Function Group and its widgets, pin capabilities and Configuration
/// Defaults, connection lists and per-widget amplifier capabilities.
///
/// Every Audio Function Group is walked, not only the first: the Subordinate
/// Node Count parameter's count field is eight bits (spec 7.3.4.3), so a
/// codec may report up to 255 function groups and a modem plus an audio group
/// is ordinary. The tables hold the whole addressable node space, so the
/// widgets of several groups share them without any of them being refused.
///
/// A read that the transport cannot answer stops the walk: that is the
/// controller or the link failing, not the codec being large, and the caller
/// cannot tell a half-read table from an empty one. Everything the codec
/// itself does wrong is a note.
pub fn walk<T: Transport>(t: &mut T, cad: u8) -> Result<CodecInfo, WalkError> {
    let mut info = CodecInfo::new(cad);
    walk_into(t, cad, &mut info)?;
    Ok(info)
}

/// `walk` over a table the caller owns. The interrupt-driven walk in
/// [`crate::hda::kern`] replays the enumeration after every response, so it
/// must not put six kilobytes of table on a handler's stack; `walk` is the
/// same walk for a caller that can afford the frame.
pub fn walk_into<T: Transport>(
    t: &mut T,
    cad: u8,
    info: &mut CodecInfo,
) -> Result<(), WalkError> {
    info.reset(cad);

    // Root node: identification and the function group list (spec 7.2.1,
    // 7.3.4.1..7.3.4.3).
    let vid = param(t, cad, 0, PARAM_VENDOR_ID)?;
    info.vendor = (vid >> 16) as u16;
    info.device = (vid & 0xFFFF) as u16;
    info.revision = param(t, cad, 0, PARAM_REVISION_ID)?;
    info.impl_id = t.verb(cad, 0, cmd(cad, 0, IMPL_ID, 0))?;
    let subs = param(t, cad, 0, PARAM_SUB_NODES)?;
    let fg_start = ((subs >> 16) & 0xFF) as usize;
    let fg_count = (subs & 0xFF) as usize;

    // Function groups (spec 7.3.4.4). A group whose NID is beyond the node
    // space cannot be addressed, so the scan stops at the space rather than
    // at the count the root claims.
    let scan = fg_count.min(MAX_NODES.saturating_sub(fg_start));
    if scan != fg_count {
        info.note(0, Limit::Widgets, fg_count as u16, scan as u16);
    }
    for i in 0..scan {
        let nid = (fg_start + i) as u8;
        let fgt = param(t, cad, nid, PARAM_FG_TYPE)?;
        if (fgt & 0xFF) as u8 != FG_TYPE_AUDIO {
            continue;
        }
        info.audio_fgs[nid as usize / 64] |= 1u64 << (nid as usize % 64);
        if info.afg == 0 {
            info.afg = nid;
        }
        walk_fg(t, cad, info, nid)?;
    }
    if info.afg == 0 {
        return Err(WalkError::NoAudioFg);
    }
    Ok(())
}

/// One Audio Function Group and the widgets it owns (spec 7.2.2, 7.3.4.3).
fn walk_fg<T: Transport>(
    t: &mut T,
    cad: u8,
    info: &mut CodecInfo,
    afg: u8,
) -> Result<(), WalkError> {
    // The function group's default output amplifier caps apply to every
    // widget of it that does not carry its own (spec 7.3.4.10).
    let def = param(t, cad, afg, PARAM_OUT_AMP_CAPS)?;
    let def = if def != 0 { Some(amp_caps_decode(def)) } else { None };
    if info.def_out_amp.is_none() {
        info.def_out_amp = def;
    }
    let def = param(t, cad, afg, PARAM_IN_AMP_CAPS)?;
    if info.def_in_amp.is_none() && def != 0 {
        info.def_in_amp = Some(amp_caps_decode(def));
    }
    info.insert(Node {
        nid: afg,
        is_afg: true,
        ..node_blank()
    });

    let subs = param(t, cad, afg, PARAM_SUB_NODES)?;
    let start = ((subs >> 16) & 0xFF) as usize;
    let count = (subs & 0xFF) as usize;
    let scan = count.min(MAX_NODES.saturating_sub(start));
    if scan != count {
        info.note(afg, Limit::Widgets, count as u16, scan as u16);
    }
    for i in 0..scan {
        let nid = (start + i) as u8;
        let caps_raw = param(t, cad, nid, PARAM_WIDGET_CAPS)?;
        if caps_raw == 0 {
            // The NID is inside the reported range and answers nothing: a
            // hole. Zero caps would otherwise decode as a mono output
            // converter, and a phantom DAC is how a driver ends up binding a
            // stream to a widget that has no path to any pin.
            info.holes += 1;
            if info.holes == 1 {
                info.note(nid, Limit::Absent, 0, 0);
            }
            continue;
        }
        let caps = widget_caps_decode(caps_raw);
        let mut node = Node {
            nid,
            caps,
            ..node_blank()
        };
        if caps.wtype == WidgetType::Pin {
            let pc = param(t, cad, nid, PARAM_PIN_CAPS)?;
            node.pin = Some(pin_caps_decode(pc));
            let cfg = config_default(t, cad, nid)?;
            node.config = Some(pin_config_decode(cfg));
        }
        if caps.conn_list {
            read_conn_list(t, cad, info, &mut node)?;
        }
        if caps.amp_override && caps.out_amp {
            let ac = param(t, cad, nid, PARAM_OUT_AMP_CAPS)?;
            node.out_amp = Some(amp_caps_decode(ac));
        }
        // Only the widgets an output path can run through: an input converter's
        // or a microphone pin's gain is nothing this driver sets.
        if caps.amp_override
            && caps.in_amp
            && matches!(caps.wtype, WidgetType::Mixer | WidgetType::Selector)
        {
            let ac = param(t, cad, nid, PARAM_IN_AMP_CAPS)?;
            node.in_amp = Some(amp_caps_decode(ac));
        }
        info.insert(node);
    }
    Ok(())
}

/// What a pin is for, read off its Configuration Default (spec 7.3.3.31,
/// Tables 109 and 111) and its Pin Capabilities (spec 7.3.4.9).
///
/// The order of the variants is the order this driver prefers them in: the
/// headphone socket first, because it is the one the user can plug something
/// into; then a fixed internal speaker, which is sound without anybody doing
/// anything; then a line output; then the digital pins, which are only sound
/// at all when a sink is attached and has said what it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    /// Default Device 2h.
    Headphone,
    /// Default Device 1h.
    Speaker,
    /// Default Device 0h.
    LineOut,
    /// Default Device 4h, or 5h, or an optical or other digital connector.
    SpdifOut,
    /// A Digital Display Pin Complex: Pin Capabilities bit 24 (DisplayPort)
    /// or bit 7 (HDMI). Needs Presence Detect and valid ELD to be sound.
    DigitalDisplay,
    /// Output capable, and none of the above.
    OtherOut,
    /// Port Connectivity 01b - no physical connection (spec 7.3.3.31, Table
    /// 109) - or not an output at all.
    Dead,
}

impl Port {
    /// Lower is preferred. [`Port::Dead`] is never offered.
    pub const fn rank(self) -> u8 {
        match self {
            Port::Headphone => 0,
            Port::Speaker => 1,
            Port::LineOut => 2,
            Port::SpdifOut => 3,
            Port::DigitalDisplay => 4,
            Port::OtherOut => 5,
            Port::Dead => u8::MAX,
        }
    }
}

/// Port Connectivity, "No physical connection for Port" (spec 7.3.3.31,
/// Table 109, 01b).
pub const PC_NONE: u8 = 1;
/// Connection Type: Optical (spec 7.3.3.31, Table 112).
pub const CT_OPTICAL: u8 = 5;
/// Connection Type: Other Digital (spec 7.3.3.31, Table 112).
pub const CT_OTHER_DIGITAL: u8 = 6;
/// Default Device: SPDIF Out (spec 7.3.3.31, Table 111).
pub const DEV_SPDIF_OUT: u8 = 4;
/// Default Device: Digital Other Out (spec 7.3.3.31, Table 111).
pub const DEV_DIG_OTHER_OUT: u8 = 5;

/// Classify one widget from what the walk read.
///
/// A pin whose Configuration Default says it has no physical connection is dead
/// whatever it is wired to, because that field says the wiring is board
/// internals and not an output anybody can use. A digital display pin outranks
/// its Default Device, because on these parts the device field says "digital
/// other out" for every one of them and the capability bits are the only thing
/// that tells an HDMI socket from a headphone jack.
pub fn port_role(node: &Node) -> Port {
    let Some(pin) = node.pin else {
        return Port::Dead;
    };
    let Some(cfg) = node.config else {
        return Port::Dead;
    };
    if !pin.out_cap || cfg.port_conn == PC_NONE {
        return Port::Dead;
    }
    if pin.hdmi || pin.dp {
        return Port::DigitalDisplay;
    }
    match cfg.device {
        DEV_HP_OUT => Port::Headphone,
        DEV_SPEAKER => Port::Speaker,
        DEV_LINE_OUT => Port::LineOut,
        DEV_SPDIF_OUT | DEV_DIG_OTHER_OUT => Port::SpdifOut,
        _ if cfg.conn_type == CT_OPTICAL || cfg.conn_type == CT_OTHER_DIGITAL => Port::SpdifOut,
        _ => Port::OtherOut,
    }
}

/// One candidate output path: pin <- (selector/mixer)* <- DAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Path {
    /// Pin complex NID.
    pub pin: u8,
    /// Codec address the path lives on.
    pub cad: u8,
    /// NIDs from the pin's immediate source to the DAC, inclusive.
    pub chain: [u8; MAX_CHAIN],
    /// Number of valid entries in `chain`.
    pub chain_len: u8,
    /// The output converter (DAC) at the end of the chain.
    pub dac: u8,
    /// When the chain contains a selector: its NID and the index of the
    /// chosen input within that selector's connection list.
    pub sel: Option<(u8, u8)>,
    /// Output pins listing this DAC among their candidates; 1 means the DAC
    /// is unshared and preferred.
    pub score: u8,
    /// What the pin is (spec 7.3.3.31, Tables 109 and 111).
    pub role: Port,
    /// The pin is behind a jack the user can reach, so what is on it can
    /// change under the driver (spec 7.3.3.31, Table 109, 00b and 11b).
    pub jack: bool,
    /// The pin can say whether something is in it (spec 7.3.4.9, bit 2).
    pub presence: bool,
    /// The pin can raise the unsolicited response that says its state
    /// changed (spec 7.3.4.6, bit 7), which is how a hot-plug is told rather
    /// than polled.
    pub unsol: bool,
    /// The pin controls an external amplifier (spec 7.3.4.9, bit 16).
    pub eapd: bool,
}

/// Selected output paths, one per output pin that reaches a DAC.
#[derive(Debug, Clone, Copy)]
pub struct PathSet {
    /// Valid entries, in the order this driver prefers them: role first
    /// ([`Port::rank`]), then pin assignment priority - Default Association,
    /// Sequence, NID (spec 7.3.3.31).
    pub paths: [Path; MAX_PATHS],
    /// Number of valid entries.
    pub n: usize,
    /// Connected output pins there were room for no path of, so a short list
    /// can be told apart from a codec with nothing on it.
    pub pins_lost: u8,
    /// The first table limit a route search met, against the pin it was for:
    /// a chain deeper than [`MAX_CHAIN`], or a candidate table full. The
    /// search kept what it had found and the driver says this.
    pub limit: Option<(u8, Limit)>,
}

/// A candidate chain before scoring.
#[derive(Debug, Clone, Copy)]
struct Cand {
    pin: u8,
    chain: [u8; MAX_CHAIN],
    chain_len: u8,
    dac: u8,
    sel: Option<(u8, u8)>,
}

const MAX_CANDS: usize = 128;

/// Depth-first walk from a widget's connection list towards DACs. The
/// mutable walk state lives in one struct so the recursion stays within the
/// argument-count limit.
struct Dfs<'a> {
    info: &'a CodecInfo,
    chain: [u8; MAX_CHAIN],
    clen: u8,
    sel: Option<(u8, u8)>,
    visited: [bool; MAX_NODES],
    out: [Cand; MAX_CANDS],
    on: usize,
    /// The pin whose routes these are, so a route the search gave up on can
    /// be named by the pin that lost it.
    pin: u8,
    /// The first table limit the search met, if any.
    limit: Option<Limit>,
}

impl Dfs<'_> {
    fn run(&mut self, nid: u8) {
        if self.clen as usize >= MAX_CHAIN {
            if self.limit.is_none() {
                self.limit = Some(Limit::Depth);
            }
            return;
        }
        if self.on >= MAX_CANDS {
            if self.limit.is_none() {
                self.limit = Some(Limit::Candidates);
            }
            return;
        }
        let Some(node) = self.info.node(nid) else {
            return;
        };
        let conns = self.info.conn(node);
        for i in 0..node.conn_len {
            let src = conns[i as usize];
            if src as usize >= MAX_NODES || self.visited[src as usize] {
                continue;
            }
            let Some(snode) = self.info.node(src) else {
                continue;
            };
            match snode.caps.wtype {
                WidgetType::Output => {
                    if self.on >= MAX_CANDS {
                        if self.limit.is_none() {
                            self.limit = Some(Limit::Candidates);
                        }
                        return;
                    }
                    let mut chain = [0u8; MAX_CHAIN];
                    chain[..self.clen as usize].copy_from_slice(&self.chain[..self.clen as usize]);
                    chain[self.clen as usize] = src;
                    self.out[self.on] = Cand {
                        pin: self.pin,
                        chain,
                        chain_len: self.clen + 1,
                        dac: src,
                        sel: self.sel,
                    };
                    self.on += 1;
                }
                WidgetType::Mixer | WidgetType::Selector => {
                    if snode.caps.wtype == WidgetType::Selector {
                        // The selector closest to the pin wins; deeper
                        // selectors are not supported by the single-select
                        // power-up list.
                        self.sel = Some((src, i));
                    }
                    self.visited[src as usize] = true;
                    self.chain[self.clen as usize] = src;
                    self.clen += 1;
                    self.run(src);
                    self.clen -= 1;
                    self.visited[src as usize] = false;
                }
                _ => {}
            }
        }
    }
}

/// Number of output pins whose candidate set contains `dac`; 1 means the DAC
/// is unshared (the preference rule of the path chooser).
fn dac_score(cands: &[Cand], nc: usize, pins: &[u8], dac: u8) -> u8 {
    let mut cnt = 0u8;
    for &p in pins {
        if cands[..nc].iter().any(|x| x.pin == p && x.dac == dac) {
            cnt += 1;
        }
    }
    cnt
}

impl core::fmt::Display for Port {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Port::Headphone => "headphone jack",
            Port::Speaker => "internal speaker",
            Port::LineOut => "line out",
            Port::SpdifOut => "digital out",
            Port::DigitalDisplay => "digital display",
            Port::OtherOut => "other output",
            Port::Dead => "no output",
        };
        f.write_str(s)
    }
}

/// The order paths are kept and offered in: preferred role, then Default
/// Association, then Sequence, then NID. Association 0 is the reserved "not
/// properly initialised" value and 15 the explicit lowest priority (spec
/// 7.3.3.31), so both sort after the numbered associations.
fn path_key(info: &CodecInfo, p: &Path) -> (u8, u8, u8, u8) {
    let cfg = info
        .node(p.pin)
        .and_then(|n| n.config)
        .unwrap_or_default();
    let assoc = match cfg.assoc {
        0 => 16,
        15 => 17,
        a => a,
    };
    (p.role.rank(), assoc, cfg.seq, p.pin)
}

/// A dead path for the fixed table.
const PATH_DEAD: Path = Path {
    pin: 0,
    cad: 0,
    chain: [0; MAX_CHAIN],
    chain_len: 0,
    dac: 0,
    sel: None,
    score: 0,
    role: Port::Dead,
    jack: false,
    presence: false,
    unsol: false,
    eapd: false,
};

/// Choose one output path per output pin, in the order this driver prefers.
///
/// Every connected output pin is looked at, however many the codec has, and
/// the `MAX_PATHS` kept are the best of them by [`path_key`]: a part with
/// twenty jacks cannot lose the front headphone jack because of the order the
/// widgets happen to be numbered in. A pin whose Configuration Default says it
/// has no physical connection is not offered at all. For each pin kept, the
/// candidate DAC used by the fewest pins wins (unshared DACs preferred), then
/// the shortest chain, then connection-list order.
/// The rank of the best output a walked codec offers ([`Port::rank`], lower is
/// better), or `u8::MAX` when it offers none. When a controller carries several
/// codecs the driver keeps the one this ranks first, so an analogue codec with a
/// headphone jack is not replaced by the display codec walked after it.
pub fn best_rank(info: &CodecInfo) -> u8 {
    let set = select_paths(info);
    set.paths[..set.n].iter().map(|p| p.role.rank()).min().unwrap_or(u8::MAX)
}

/// Whether a codec just walked, whose best output ranks `walked`, replaces the
/// one kept so far, ranked `kept` (`u8::MAX` for none). Only a strictly better
/// rank replaces it, so on a tie the codec walked first - the lower address -
/// stays, and a codec with no output never replaces anything.
pub const fn keeps(walked: u8, kept: u8) -> bool {
    walked < kept
}

pub fn select_paths(info: &CodecInfo) -> PathSet {
    let mut cands = [Cand {
        pin: 0,
        chain: [0; MAX_CHAIN],
        chain_len: 0,
        dac: 0,
        sel: None,
    }; MAX_CANDS];
    let mut nc = 0usize;
    let mut out = PathSet {
        paths: [PATH_DEAD; MAX_PATHS],
        n: 0,
        pins_lost: 0,
        limit: None,
    };

    // Collect the connected output-capable pins: all of them, in table order,
    // which is NID order.
    let mut pins = [0u8; MAX_PINS];
    let mut np = 0usize;
    for i in 0..MAX_NODES {
        let Some(node) = info.node(i as u8) else {
            continue;
        };
        if node.caps.wtype != WidgetType::Pin || port_role(node) == Port::Dead {
            continue;
        }
        if np < MAX_PINS {
            pins[np] = node.nid;
            np += 1;
        } else {
            out.pins_lost = out.pins_lost.saturating_add(1);
        }
    }
    // Pin assignment priority: (assoc, seq, nid), insertion sorted. This is
    // the order resources are offered in (spec 7.3.3.31: "Lower Default
    // Association values would be higher in priority").
    let key = |nid: u8| -> (u8, u8, u8) {
        info.node(nid)
            .and_then(|n| n.config)
            .map(|c| (c.assoc, c.seq, nid))
            .unwrap_or((0, 0, nid))
    };
    for i in 1..np {
        let v = pins[i];
        let kv = key(v);
        let mut j = i;
        while j > 0 && key(pins[j - 1]) > kv {
            pins[j] = pins[j - 1];
            j -= 1;
        }
        pins[j] = v;
    }

    // The codec's only output converter, if it has exactly one. Used by the
    // hard-wired fallback below.
    let mut ndacs = 0usize;
    let mut only_dac = 0u8;
    for i in 0..MAX_NODES {
        if let Some(node) = info.node(i as u8)
            && node.caps.wtype == WidgetType::Output
        {
            ndacs += 1;
            only_dac = node.nid;
        }
    }
    let only_dac = (ndacs == 1).then_some(only_dac);

    // Enumerate candidate chains per pin.
    for &pin in &pins[..np] {
        // Fallback for codecs that hard-wire the path. Spec 7.3.4.6 defines no
        // implied input for a pin widget whose ConnList bit is 0: the bit
        // "must be a 1 for Input Converters, Sum Widgets, and Selector
        // Widgets", and a 0 is only sanctioned for output converters whose
        // sole connection is the link. A pin with no connection list is
        // therefore wired internally by the codec designer and the wiring is
        // not discoverable. For such codecs pair the pin with the codec's
        // single DAC - the only unambiguous case; with several DACs the wiring
        // cannot be known and no path is offered.
        if let Some(node) = info.node(pin)
            && node.conn_len == 0
            && let Some(dac) = only_dac
        {
            if nc < MAX_CANDS {
                cands[nc] = Cand {
                    pin,
                    chain: [dac, 0, 0, 0, 0, 0, 0, 0],
                    chain_len: 1,
                    dac,
                    sel: None,
                };
                nc += 1;
            }
            continue;
        }
        let before = nc;
        let mut d = Dfs {
            info,
            chain: [0; MAX_CHAIN],
            clen: 0,
            sel: None,
            visited: [false; MAX_NODES],
            out: cands,
            on: before,
            pin,
            limit: None,
        };
        d.visited[pin as usize] = true;
        d.run(pin);
        cands = d.out;
        nc = d.on;
        if out.limit.is_none() {
            out.limit = d.limit.map(|l| (pin, l));
        }
    }

    // Pick the best candidate per pin and put it where its role and
    // association say it belongs.
    for &pin in &pins[..np] {
        let Some(node) = info.node(pin) else {
            continue;
        };
        let role = port_role(node);
        let pin_caps = node.pin.unwrap_or_default();
        let caps = node.caps;
        let mut best: Option<usize> = None;
        let mut best_key = (u8::MAX, u8::MAX);
        for k in 0..nc {
            if cands[k].pin != pin {
                continue;
            }
            let score = dac_score(&cands, nc, &pins[..np], cands[k].dac);
            let k2 = (score, cands[k].chain_len);
            if best.is_none() || k2 < best_key {
                best = Some(k);
                best_key = k2;
            }
        }
        let Some(k) = best else { continue };
        let p = Path {
            pin,
            cad: info.cad,
            chain: cands[k].chain,
            chain_len: cands[k].chain_len,
            dac: cands[k].dac,
            sel: cands[k].sel,
            score: best_key.0,
            role,
            // The user can plug this one: Port Connectivity 00b or 11b (spec
            // 7.3.3.31, Table 109). 11b is a jack sharing a widget with an
            // internal device, where the spec says the presence bit reflects
            // the jack, so it counts as a jack too.
            jack: node
                .config
                .map(|c| c.port_conn == 0 || c.port_conn == 3)
                .unwrap_or(false),
            presence: pin_caps.presence,
            unsol: caps.unsol,
            eapd: pin_caps.eapd,
        };
        let key = path_key(info, &p);
        let at = out.paths[..out.n]
            .iter()
            .position(|x| path_key(info, x) > key)
            .unwrap_or(out.n);
        if at >= MAX_PATHS || out.n >= MAX_PATHS {
            // Full, and nothing kept is worse than this: dropped by priority.
            out.pins_lost = out.pins_lost.saturating_add(1);
            continue;
        }
        let mut i = out.n;
        while i > at {
            out.paths[i] = out.paths[i - 1];
            i -= 1;
        }
        out.paths[at] = p;
        out.n += 1;
    }
    out
}

/// What Get Pin Sense says about one pin (spec 7.3.3.15): bit 31 Presence
/// Detect, and for a digital display pin bit 30 ELD Valid.
#[derive(Debug, Clone, Copy)]
pub struct Sense {
    /// Node id the answer belongs to.
    pub nid: u8,
    /// The response word, whole, so a caller can read the impedance too.
    pub resp: u32,
}

impl Sense {
    /// Bit 31: something is in the socket, or on the display cable.
    pub const fn present(&self) -> bool {
        self.resp & (1 << 31) != 0
    }

    /// Bit 30, digital display pins: the sink's ELD is in the codec and
    /// readable (spec 7.3.3.34).
    pub const fn eld_valid(&self) -> bool {
        self.resp & (1 << 30) != 0
    }

    /// Bits 29:0 on an analog pin: the impedance measured, in 1/120 kohm.
    pub const fn impedance(&self) -> u32 {
        self.resp & 0x3FFF_FFFF
    }
}

/// Enable bit of Set Unsolicited Response (spec 7.3.3.14, Figure 68: bit 7
/// Enable, bits 5:0 Tag).
pub const UNSOL_ENABLE: u8 = 1 << 7;
/// The tag field of the same control: six bits, opaque to the codec and
/// returned in bits 31:26 of every unsolicited response the widget sends.
pub const UNSOL_TAG_MASK: u8 = 0x3F;

/// A pin's presence answer, ready to hand [`choose_path`] alongside the paths
/// it might rule out. A pin not in the list is a pin whose sense the driver
/// has not read, which is not the same as a pin read unplugged.
pub fn sense_of(list: &[Sense; MAX_PATHS], nid: u8) -> Option<Sense> {
    list.iter().find(|s| s.nid == nid).copied()
}

/// The path to drive now.
///
/// A jack that says something is in it comes first, the headphone socket before
/// the line output: a plug is the user's answer, and a fixed speaker, which can
/// never be read empty, would otherwise win over loudspeakers on the line jack.
/// After that in role order, skipping a pin that can report its own state and has been
/// read saying it is empty, and a digital display pin that has no presence or
/// no valid ELD - a display pin with nothing on the cable is not an output,
/// and one with a monitor whose ELD names no audio formats never will be. If
/// every reportable pin reads empty, the best-ranked path is still returned:
/// the alternative is silence on a machine that has an amplifier and a cable,
/// and a codec whose presence pin is not wired is exactly that machine.
pub fn choose_path<'a>(set: &'a PathSet, sense: &[Sense; MAX_PATHS]) -> Option<&'a Path> {
    let plugged = set.paths[..set.n].iter().find(|p| {
        p.jack
            && matches!(p.role, Port::Headphone | Port::LineOut | Port::Speaker)
            && sense_of(sense, p.pin).is_some_and(|s| s.present())
    });
    if plugged.is_some() {
        return plugged;
    }
    let mut fallback: Option<&Path> = None;
    for p in &set.paths[..set.n] {
        let s = sense_of(sense, p.pin);
        let usable = match p.role {
            Port::Dead => false,
            Port::DigitalDisplay => matches!(s, Some(x) if x.present() && x.eld_valid()),
            _ => match s {
                Some(x) => x.present() || !p.jack,
                None => true,
            },
        };
        if usable {
            return Some(p);
        }
        if fallback.is_none() {
            fallback = Some(p);
        }
    }
    fallback
}

/// The four header bytes of a display sink's ELD, as far as this driver reads it
/// (spec 7.3.3.34, Figure 78 and Table 118; the baseline block's first bytes are
/// Figure 79's). Get ELD Data is answered one byte per verb, so the header costs
/// four verbs and says everything about a sink this driver acts on: whether the
/// data is valid at all, how many short audio descriptors the sink declared, and
/// what kind of connector it is behind.
///
/// The descriptors themselves are not decoded. This output plays 48 kHz stereo
/// 16-bit PCM, which is what the CEA baseline asks a sink to carry; a sink that
/// declares none is reported here rather than guessed around.
#[derive(Debug, Clone, Copy, Default)]
pub struct Eld {
    /// Bit 31 of the answer: the codec has the sink's ELD in its memory.
    pub valid: bool,
    /// ELD_Ver, bits 4:0 of byte 0. `0b11111` is a canned ELD whose fields other
    /// than the canned one mean nothing (Table 118).
    pub ver: u8,
    /// Baseline_ELD_Len, byte 2, in doublewords.
    pub baseline_dw: u8,
    /// CEA_EDID_Ver, bits 7:5 of byte 4 (Table 120).
    pub cea_ver: u8,
    /// MNL, bits 4:0 of byte 4: the length of the monitor name string in bytes,
    /// 0 for none (Table 119).
    pub mnl: u8,
    /// SAD_Count, bits 7:5 of byte 5.
    pub sad_count: u8,
    /// Conn_Type, bits 4:2 of byte 5 (Table 121).
    pub conn_type: u8,
    /// S_AI, bit 1 of byte 5: an audio INSType packet is wanted.
    pub ai: bool,
    /// HDCP, bit 0 of byte 5.
    pub hdcp: bool,
}

/// The offsets of the four header bytes the driver reads.
pub const ELD_BYTES: [u8; 4] = [0, 2, 4, 5];

/// The verbs that read a display pin's ELD header: four Get ELD Data verbs, one
/// per byte, all answering with bit 31 as the valid flag (spec 7.3.3.34). The
/// order is the order of [`ELD_BYTES`], which is what [`Eld::decode`] assumes.
pub fn eld_verbs(cad: u8, pin: u8) -> [u32; 4] {
    core::array::from_fn(|i| cmd(cad, pin, ELD_GET, ELD_BYTES[i]))
}

impl Eld {
    /// Decode the four answers, in [`ELD_BYTES`] order. Only the valid flag of the
    /// first is looked at: it is the same bit on every one of them.
    pub fn decode(ans: &[u32; 4]) -> Eld {
        // Figure 79 lays byte 4 out as CEA_EDID_Ver in the top three bits and MNL
        // below them, and Table 119 gives MNL as a five-bit length, so the two
        // fields share this byte at 3+5 bits and the reserved values above 16 are
        // read as no string at all.
        let mnl = (ans[2] & 0x1F) as u8;
        Eld {
            valid: ans[0] >> 31 != 0,
            ver: (ans[0] & 0x1F) as u8,
            baseline_dw: (ans[1] & 0xFF) as u8,
            cea_ver: (ans[2] >> 5) as u8,
            mnl: if mnl > 16 { 0 } else { mnl },
            sad_count: (ans[3] >> 5) as u8,
            conn_type: ((ans[3] >> 2) & 7) as u8,
            ai: ans[3] & 2 != 0,
            hdcp: ans[3] & 1 != 0,
        }
    }

    /// Byte offset of the first short audio descriptor: the baseline block's
    /// monitor-name string sits between (Figure 79), so the descriptors start at
    /// 20 plus the string's length.
    pub const fn sad_start(&self) -> u16 {
        20 + self.mnl as u16
    }

    /// What the sink is, as the report line wants it: version 2 is the CEA-861D
    /// structure, and 0b11111 is a codec's own placeholder rather than a sink.
    pub fn canned(&self) -> bool {
        self.ver == 0b11111
    }
}

/// What the driver armed, and how to read an answer back. One entry per pin
/// whose reporting was turned on, in tag order: an unsolicited response carries
/// only the tag the widget was given (spec 7.3.3.14), so the driver keeps the
/// mapping rather than guessing it from the order of the path table.
#[derive(Debug, Clone, Copy)]
pub struct Report {
    /// The verbs to send, in batches of two: Enable Unsolicited, then Get Pin
    /// Sense, so the first answer needs no second round trip.
    pub cmds: [u32; MAX_PATHS * 2],
    /// Verbs in `cmds`.
    pub n: usize,
    /// Pin armed with tag `tag_base + i`, `0` for a tag not used.
    pub tag_pin: [u8; MAX_PATHS],
    /// Tag base the pins were numbered from.
    pub tag_base: u8,
}

/// The verbs that let the pins of `set` tell the driver about a jack: Enable
/// Unsolicited on each pin that can (spec 7.3.3.14, Figure 68: bit 7 Enable,
/// bits 5:0 Tag), and Get Pin Sense on each of those so the state that is now
/// being reported is known without a second trip (spec 7.3.3.15). `tag_base`
/// numbers the tags; the driver's own tag for the Nth armed pin is
/// `tag_base + N`, and [`Report::pin_of`] reads an answer back.
///
/// A pin that cannot report is not armed and not in the mapping; a pin already
/// powered keeps its state, because these verbs change only the reporting.
pub fn report_verbs(info: &CodecInfo, set: &PathSet, tag_base: u8) -> Report {
    let mut r = Report {
        cmds: [0; MAX_PATHS * 2],
        n: 0,
        tag_pin: [0; MAX_PATHS],
        tag_base,
    };
    for p in &set.paths[..set.n] {
        if r.n + 2 > r.cmds.len() || (r.n / 2) as u8 >= MAX_PATHS as u8 {
            break;
        }
        let Some(node) = info.node(p.pin) else {
            continue;
        };
        if !node.caps.unsol {
            continue;
        }
        let tag = (r.n / 2) as u8;
        r.tag_pin[tag as usize] = p.pin;
        r.cmds[r.n] = cmd(
            info.cad,
            p.pin,
            UNSOL_SET,
            UNSOL_ENABLE | ((tag_base + tag) & UNSOL_TAG_MASK),
        );
        r.cmds[r.n + 1] = cmd(info.cad, p.pin, PIN_SENSE, 0);
        r.n += 2;
    }
    r
}

impl Report {
    /// The pin an unsolicited response came from: the tag is bits 31:26 of the
    /// response word and the sub tag - 0 for a presence or ELD event - is bits
    /// 25:21 (spec 7.3.3.14, Figure 69). `None` is a message from a widget this
    /// driver never armed, which includes a sticky bit left by the BIOS.
    pub fn pin_of(&self, resp: u32) -> Option<u8> {
        if (resp >> 21) & 0x1F != 0 {
            return None;
        }
        let tag = (resp >> 26) as u8;
        if tag < self.tag_base {
            return None;
        }
        match self.tag_pin[(tag - self.tag_base) as usize] {
            0 => None,
            pin => Some(pin),
        }
    }

    /// How many sense answers to expect behind these verbs: one per pair.
    pub fn senses(&self) -> usize {
        self.n / 2
    }
}


/// [`report_verbs`] used: the tag is bits 31:26 of the response word (spec
/// 7.3.3.14, Figure 69) and the sub tag - 0 for a presence or ELD event - is
/// bits 25:21. `None` is a message from a widget this driver never armed.
pub fn unsol_pin(resp: u32, tag_base: u8, set: &PathSet) -> Option<&Path> {
    if (resp >> 21) & 0x1F != 0 {
        return None;
    }
    let tag = (resp >> 26) as u8;
    if tag < tag_base {
        return None;
    }
    let at = (tag - tag_base) as usize;
    if at < set.n {
        Some(&set.paths[at])
    } else {
        None
    }
}

/// One verb of a power-up sequence: codec address, node id and the encoded
/// command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerVerb {
    /// Codec address.
    pub cad: u8,
    /// Node id.
    pub nid: u8,
    /// Encoded 32-bit command.
    pub cmd: u32,
}

/// The exact verb list that powers up one chosen output path.
#[derive(Debug, Clone, Copy)]
pub struct PowerUp {
    /// Verbs in order.
    pub verbs: [PowerVerb; MAX_POWER_VERBS],
    /// Number of valid entries.
    pub n: usize,
}

/// Amplifier payload bits for Set Amplifier Gain/Mute (spec 7.3.3.7,
/// Figure 64): set output amp, left and right, no index, unmuted.
const AMP_SET_OUT_LR: u16 = (1 << 15) | (1 << 13) | (1 << 12);
/// The same for an input amplifier; the connection it belongs to goes in bits 11:8.
const AMP_SET_IN_LR: u16 = (1 << 14) | (1 << 13) | (1 << 12);

/// Generate the verb list that powers up `path`: function group and widget
/// power states to D0, the DAC's format and stream assignment, amplifier
/// unmute at 0 dB (the Offset step, spec 7.3.3.7), connection choices, pin
/// output enable (plus H-Phn enable for headphone drives) and EAPD where the
/// pin controls one.
///
/// Order is fixed and part of the contract: AFG D0, then widget D0s from the
/// DAC to the pin, then DAC format and stream/channel, then output amplifiers
/// from the DAC to the pin, then the input amplifiers of the mixers and
/// selectors between them, then the connection choices, then pin control, then
/// EAPD. Every widget on the way counts: one mixer input left muted, or a pin
/// left listening to another converter, is silence with a stream running.
///
/// `fmt` is the stream format word (spec 3.7.1) and `stream`/`chan` the
/// link stream and first channel (spec 7.3.3.11).
pub fn power_upverbs(
    info: &CodecInfo,
    path: &Path,
    fmt: u16,
    stream: u8,
    chan: u8,
) -> Result<PowerUp, WalkError> {
    let cad = info.cad;
    let mut up = PowerUp {
        verbs: [
            PowerVerb {
                cad: 0,
                nid: 0,
                cmd: 0,
            };
            MAX_POWER_VERBS
        ],
        n: 0,
    };
    let mut push = |cad: u8, nid: u8, cmd: u32| -> Result<(), WalkError> {
        if up.n >= MAX_POWER_VERBS {
            return Err(WalkError::TooMany);
        }
        up.verbs[up.n] = PowerVerb { cad, nid, cmd };
        up.n += 1;
        Ok(())
    };

    // 1. Audio function group to D0 (spec 7.3.3.10, PS-Set 000b).
    push(cad, info.afg, cmd(cad, info.afg, PWR_SET, 0))?;

    // The path from the pin to the DAC: `hop(0)` is the pin, `hop(len)` the DAC.
    let len = path.chain_len as usize;
    let hop = |i: usize| if i == 0 { path.pin } else { path.chain[i - 1] };
    // Which connection of `hop(i)` leads to the next one, where it has a list.
    let input = |i: usize| -> Option<u8> {
        let node = info.node(hop(i))?;
        let at = info.conn(node).iter().position(|c| *c == hop(i + 1))?;
        u8::try_from(at).ok()
    };

    // 2. Widgets on the path that control their own power state, to D0, from
    //    the DAC to the pin.
    for i in (0..=len).rev() {
        let nid = hop(i);
        if let Some(node) = info.node(nid) && node.caps.power_cntrl {
            push(cad, nid, cmd(cad, nid, PWR_SET, 0))?;
        }
    }

    // 3. DAC format and stream assignment (spec 7.3.3.8, 7.3.3.11).
    push(cad, path.dac, cmd_wide(cad, path.dac, SET_STREAM_FMT, fmt))?;
    push(
        cad,
        path.dac,
        cmd(cad, path.dac, CONV_CTRL_SET, (stream << 4) | (chan & 0xF)),
    )?;

    // 4. Amplifier unmute at 0 dB from the DAC towards the pin (spec
    //    7.3.3.7): chain intermediates from the DAC, then the pin. The
    //    chain already ends at the DAC, so no separate entry is needed.
    let amp_nodes = (0..path.chain_len as usize)
        .rev()
        .map(|i| path.chain[i])
        .chain([path.pin]);
    for nid in amp_nodes {
        let Some(node) = info.node(nid) else { continue };
        if !node.caps.out_amp {
            continue;
        }
        // Widgets with their own caps use them; the rest take the function
        // group default output amplifier caps (spec 7.3.4.10).
        let own = node.out_amp.map(|c| c.offset & 0x7F);
        let gain = own.or(info.def_out_amp.map(|c| c.offset & 0x7F)).unwrap_or(0);
        push(
            cad,
            nid,
            cmd_wide(cad, nid, SET_AMP, AMP_SET_OUT_LR | gain as u16),
        )?;
    }

    // 5. The input amplifier of the one connection used, on every mixer and
    //    selector that has them (spec 7.3.3.7: the index is the connection's).
    //    They come out of reset muted.
    for i in (1..len).rev() {
        let nid = hop(i);
        let Some(node) = info.node(nid) else { continue };
        let Some(idx) = input(i).filter(|x| *x < 16) else { continue };
        if !node.caps.in_amp {
            continue;
        }
        let gain = node.in_amp.or(info.def_in_amp).map_or(0, |c| c.offset & 0x7F);
        push(
            cad,
            nid,
            cmd_wide(cad, nid, SET_AMP, AMP_SET_IN_LR | u16::from(idx) << 8 | u16::from(gain)),
        )?;
    }

    // 6. Connection choices (spec 7.3.3.2), from the DAC to the pin: every
    //    selector, and a pin that can listen to more than one widget. A mixer
    //    hears all of its inputs and has nothing to choose.
    for i in (0..len).rev() {
        let nid = hop(i);
        let Some(node) = info.node(nid) else { continue };
        let Some(idx) = input(i) else { continue };
        let choose = match node.caps.wtype {
            WidgetType::Selector => true,
            WidgetType::Pin => node.conn_len > 1,
            _ => false,
        };
        if choose {
            push(cad, nid, cmd(cad, nid, CONN_SEL_SET, idx))?;
        }
    }

    // 7. Pin output enable, plus H-Phn enable for headphone drives (spec
    //    7.3.3.13, Figure 67: bit 6 Out Enable, bit 7 H-Phn Enable).
    let mut pctnl: u8 = 1 << 6;
    let mut eapd = false;
    if let Some(node) = info.node(path.pin) && let Some(pc) = node.pin {
        if pc.hp_drive {
            pctnl |= 1 << 7;
        }
        eapd = pc.eapd;
    }
    push(cad, path.pin, cmd(cad, path.pin, PIN_CTRL_SET, pctnl))?;

    // 8. EAPD where the pin controls an external amplifier (spec 7.3.3.16:
    //    bit 1 EAPD).
    if eapd {
        push(cad, path.pin, cmd(cad, path.pin, EAPD_SET, 1 << 1))?;
    }
    Ok(up)
}

/// The sample rate a supported-rates bit names (spec 7.3.4.7). Zero for the
/// positions the specification leaves unassigned.
pub const fn pcm_size_hz(bit: u32) -> u32 {
    match bit {
        0 => 8_000,
        1 => 11_025,
        2 => 16_000,
        3 => 22_050,
        4 => 32_000,
        5 => 44_100,
        6 => 48_000,
        7 => 88_200,
        8 => 96_000,
        9 => 176_400,
        10 => 192_000,
        11 => 384_000,
        _ => 0,
    }
}

/// Whether a supported-rates answer names `hz` (spec 7.3.4.7). An answer of zero
/// names nothing and is not a refusal: 48 kHz is the rate every converter has to
/// take, and some codecs leave the parameter empty.
pub fn rate_ok(mask: u32, hz: u32) -> bool {
    mask & 0xFFF == 0 || (0..12).any(|b| mask & (1 << b) != 0 && pcm_size_hz(b) == hz)
}
