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
    GET_PARAMETER, IMPL_ID, PIN_CTRL_SET, PWR_SET, SET_AMP, SET_STREAM_FMT,
};
use crate::hda::MAX_POWER_VERBS;

/// Largest node table the fixed-size codec description holds. A thin-client
/// analogue codec plus a display codec stay well under this.
pub const MAX_NODES: usize = 32;
/// Largest connection list held per node (ranges are expanded).
pub const MAX_CONN: usize = 8;
/// Largest pin <- (selector/mixer)* <- DAC chain.
pub const MAX_CHAIN: usize = 6;
/// Largest number of output paths kept.
pub const MAX_PATHS: usize = 16;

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

/// Decoded Audio Widget Capabilities (spec 7.3.4.6, Figure 86).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WidgetCaps {
    /// Widget type (Table 138).
    pub wtype: WidgetType,
    /// Sample delay through the widget (bits 19:16).
    pub delay: u8,
    /// Maximum channels: (ChanCountExt << 1 | ChanCountLSB) + 1.
    pub max_chans: u8,
    /// Connection list present (bit 12).
    pub conn_list: bool,
    /// Unsolicited response capable (bit 11).
    pub unsol: bool,
    /// Power state control supported (bit 10).
    pub power_cntrl: bool,
    /// Digital widget (bit 9).
    pub digital: bool,
    /// Processing widget (bit 8).
    pub proc: bool,
    /// Stripe capable (bit 7).
    pub stripe: bool,
    /// Contains its own format information (bit 6).
    pub fmt_override: bool,
    /// Contains its own amplifier parameters (bit 5).
    pub amp_override: bool,
    /// Output amplifier present (bit 4).
    pub out_amp: bool,
    /// Input amplifier present (bit 3).
    pub in_amp: bool,
    /// Stereo widget (bit 2).
    pub stereo: bool,
}

/// Decode the Audio Widget Capabilities parameter value (spec 7.3.4.6).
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
        conn_list: v & (1 << 12) != 0,
        unsol: v & (1 << 11) != 0,
        power_cntrl: v & (1 << 10) != 0,
        digital: v & (1 << 9) != 0,
        proc: v & (1 << 8) != 0,
        stripe: v & (1 << 7) != 0,
        fmt_override: v & (1 << 6) != 0,
        amp_override: v & (1 << 5) != 0,
        out_amp: v & (1 << 4) != 0,
        in_amp: v & (1 << 3) != 0,
        stereo: v & (1 << 2) != 0,
    }
}

/// Decoded Pin Capabilities (spec 7.3.4.9, Figure 89).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinCaps {
    /// High bit rate capable, HDMI pins (bit 27).
    pub hbr: bool,
    /// Display Port capable (bit 24).
    pub dp: bool,
    /// HDMI capable (bit 16).
    pub hdmi: bool,
    /// VRef levels supported (bits 15:8).
    pub vref: u8,
    /// EAPD pin controlled by this widget (bit 7).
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
        hdmi: v & (1 << 16) != 0,
        vref: ((v >> 8) & 0xFF) as u8,
        eapd: v & (1 << 7) != 0,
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

/// One node of a codec's widget graph.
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
    /// Connection list entries with ranges expanded (spec 7.1.2).
    pub conn: [u8; MAX_CONN],
    /// Number of valid entries in `conn`.
    pub conn_len: u8,
    /// Own output amplifier capabilities; `None` when the widget has no
    /// output amp or uses the function group defaults.
    pub out_amp: Option<AmpCaps>,
    /// AFG default output amplifier capabilities (spec 7.3.4.10 applies the
    /// function group defaults to widgets without their own).
    pub def_out_amp: Option<AmpCaps>,
}

/// Everything the walk learned about one codec.
#[derive(Debug, Clone, Copy)]
pub struct CodecInfo {
    /// Codec address (SDI line id, spec 5.5.3.2).
    pub cad: u8,
    /// Vendor id (root node, parameter 00h, bits 15:0).
    pub vendor: u16,
    /// Device id (root node, parameter 00h, bits 31:16).
    pub device: u16,
    /// Revision id (root node, parameter 02h).
    pub revision: u32,
    /// Implementation identification (spec 7.3.3.30).
    pub impl_id: u32,
    /// NID of the Audio Function Group, 0 when the codec has none.
    pub afg: u8,
    /// Node table; the first `n` entries are valid.
    pub nodes: [Node; MAX_NODES],
    /// Number of valid nodes.
    pub n: usize,
}

impl CodecInfo {
    /// Look up a node by NID.
    pub fn node(&self, nid: u8) -> Option<&Node> {
        self.nodes[..self.n].iter().find(|n| n.nid == nid)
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

/// Add one connection list entry, expanding a range entry against the
/// pending independent entry (spec 7.1.2). `raw` is one short-form byte or
/// one long-form half-word. Long-form node ids beyond the 7-bit node table
/// are refused; the fixed tables cannot represent them.
fn add_entry(
    node: &mut Node,
    pending: &mut Option<u8>,
    raw: u32,
    long: bool,
) -> Result<(), WalkError> {
    let range = if long { raw & (1 << 15) != 0 } else { raw & 0x80 != 0 };
    let nid_e = if long {
        let v = raw & 0x7FFF;
        if v > 0x7F {
            return Err(WalkError::TooMany);
        }
        v as u8
    } else {
        (raw & 0x7F) as u8
    };
    if range {
        let start = pending.ok_or(WalkError::BadConnList)?;
        *pending = None;
        if nid_e < start {
            return Err(WalkError::BadConnList);
        }
        let mut v = start;
        loop {
            if node.conn_len as usize >= MAX_CONN {
                return Err(WalkError::TooMany);
            }
            node.conn[node.conn_len as usize] = v;
            node.conn_len += 1;
            if v == nid_e {
                break;
            }
            v = v.wrapping_add(1);
        }
    } else {
        if let Some(p) = *pending {
            if node.conn_len as usize >= MAX_CONN {
                return Err(WalkError::TooMany);
            }
            node.conn[node.conn_len as usize] = p;
            node.conn_len += 1;
        }
        *pending = Some(nid_e);
    }
    Ok(())
}

/// Read a connection list (spec 7.3.3.3, 7.3.4.11) into `node.conn`,
/// expanding range entries (spec 7.1.2). Short form returns four entries
/// per response and the index steps by four; long form returns two entries
/// per response with the index required to be even. Entries past the end of
/// the list are padding and are not added.
fn read_conn_list<T: Transport>(
    t: &mut T,
    cad: u8,
    node: &mut Node,
) -> Result<(), WalkError> {
    let len_raw = param(t, cad, node.nid, PARAM_CONN_LEN)?;
    let long = len_raw & (1 << 7) != 0;
    let len = (len_raw & 0x7F) as usize;
    if len > MAX_CONN {
        return Err(WalkError::TooMany);
    }
    // `pending` holds the last independent entry: it becomes the start of a
    // range only when the next entry carries the range indicator (spec
    // 7.1.2).
    let mut pending: Option<u8> = None;
    let mut idx = 0usize;
    while idx < len {
        let resp = t.verb(cad, node.nid, cmd(cad, node.nid, GET_CONN_LIST, idx as u8))?;
        if long {
            if idx < len {
                add_entry(node, &mut pending, resp & 0xFFFF, true)?;
            }
            if idx + 1 < len {
                add_entry(node, &mut pending, resp >> 16, true)?;
            }
            idx += 2;
        } else {
            for k in 0..4 {
                if idx >= len {
                    break;
                }
                add_entry(node, &mut pending, (resp >> (8 * k)) & 0xFF, false)?;
                idx += 1;
            }
        }
    }
    if let Some(p) = pending {
        if node.conn_len as usize >= MAX_CONN {
            return Err(WalkError::TooMany);
        }
        node.conn[node.conn_len as usize] = p;
        node.conn_len += 1;
    }
    Ok(())
}

/// A blank node for the fixed table.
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
        conn: [0; MAX_CONN],
        conn_len: 0,
        out_amp: None,
        def_out_amp: None,
    }
}

/// Enumerate one codec (spec 7.2): root node, function groups, the audio
/// function group and its widgets, pin capabilities and Configuration
/// Defaults, connection lists and per-widget amplifier capabilities.
///
/// Only the first Audio Function Group of a codec is walked; a codec with
/// several is unusual and the wiring can extend this later.
pub fn walk<T: Transport>(t: &mut T, cad: u8) -> Result<CodecInfo, WalkError> {
    let mut info = CodecInfo {
        cad,
        vendor: 0,
        device: 0,
        revision: 0,
        impl_id: 0,
        afg: 0,
        nodes: [node_blank(); MAX_NODES],
        n: 0,
    };

    // Root node: identification and the function group list (spec 7.2.1,
    // 7.3.4.1..7.3.4.3).
    let vid = param(t, cad, 0, PARAM_VENDOR_ID)?;
    info.vendor = (vid & 0xFFFF) as u16;
    info.device = (vid >> 16) as u16;
    info.revision = param(t, cad, 0, PARAM_REVISION_ID)?;
    info.impl_id = t.verb(cad, 0, cmd(cad, 0, IMPL_ID, 0))?;
    let subs = param(t, cad, 0, PARAM_SUB_NODES)?;
    let fg_start = ((subs >> 16) & 0xFF) as usize;
    let fg_count = (subs & 0xFF) as usize;

    // Function groups: keep the first Audio Function Group (spec 7.3.4.4).
    let mut afg = 0u8;
    for i in 0..fg_count {
        let nid = (fg_start + i) as u8;
        let fgt = param(t, cad, nid, PARAM_FG_TYPE)?;
        if (fgt & 0xFF) as u8 == FG_TYPE_AUDIO && afg == 0 {
            afg = nid;
        }
    }
    if afg == 0 {
        return Err(WalkError::NoAudioFg);
    }
    info.afg = afg;

    // The function group node itself, then its widgets (spec 7.3.4.3).
    let afg_def_out = param(t, cad, afg, PARAM_OUT_AMP_CAPS)?;
    let afg_def_out = if afg_def_out != 0 {
        Some(amp_caps_decode(afg_def_out))
    } else {
        None
    };
    if info.n >= MAX_NODES {
        return Err(WalkError::TooMany);
    }
    info.nodes[info.n] = Node {
        nid: afg,
        is_afg: true,
        def_out_amp: afg_def_out,
        ..node_blank()
    };
    info.n += 1;

    let wsubs = param(t, cad, afg, PARAM_SUB_NODES)?;
    let w_start = ((wsubs >> 16) & 0xFF) as usize;
    let w_count = (wsubs & 0xFF) as usize;
    for i in 0..w_count {
        let nid = (w_start + i) as u8;
        if info.n >= MAX_NODES {
            return Err(WalkError::TooMany);
        }
        let caps_raw = param(t, cad, nid, PARAM_WIDGET_CAPS)?;
        let caps = widget_caps_decode(caps_raw);
        let mut node = Node {
            nid,
            caps,
            def_out_amp: afg_def_out,
            ..node_blank()
        };
        if caps.wtype == WidgetType::Pin {
            let pc = param(t, cad, nid, PARAM_PIN_CAPS)?;
            node.pin = Some(pin_caps_decode(pc));
            let cfg = config_default(t, cad, nid)?;
            node.config = Some(pin_config_decode(cfg));
        }
        if caps.conn_list {
            read_conn_list(t, cad, &mut node)?;
        }
        if caps.amp_override && caps.out_amp {
            let ac = param(t, cad, nid, PARAM_OUT_AMP_CAPS)?;
            node.out_amp = Some(amp_caps_decode(ac));
        }
        info.nodes[info.n] = node;
        info.n += 1;
    }
    Ok(info)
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
}

/// Selected output paths, one per output pin that reaches a DAC.
#[derive(Debug, Clone, Copy)]
pub struct PathSet {
    /// Valid entries; ordered by pin assignment priority (association,
    /// sequence, NID — spec 7.3.3.31).
    pub paths: [Path; MAX_PATHS],
    /// Number of valid entries.
    pub n: usize,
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

const MAX_CANDS: usize = 64;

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
}

impl Dfs<'_> {
    fn run(&mut self, nid: u8) {
        if self.clen as usize >= MAX_CHAIN || self.on >= MAX_CANDS {
            return;
        }
        let Some(node) = self.info.node(nid) else {
            return;
        };
        for i in 0..node.conn_len {
            let src = node.conn[i as usize];
            if self.visited[src as usize] {
                continue;
            }
            let Some(snode) = self.info.node(src) else {
                continue;
            };
            match snode.caps.wtype {
                WidgetType::Output => {
                    if self.on >= MAX_CANDS {
                        return;
                    }
                    let mut chain = [0u8; MAX_CHAIN];
                    chain[..self.clen as usize].copy_from_slice(&self.chain[..self.clen as usize]);
                    chain[self.clen as usize] = src;
                    self.out[self.on] = Cand {
                        pin: 0, // filled by the caller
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

/// Number of output pins whose candidate set contains `dac`; 1 means the
/// DAC is unshared (the preference rule of the path chooser).
fn dac_score(cands: &[Cand], nc: usize, pins: &[u8], dac: u8) -> u8 {
    let mut cnt = 0u8;
    for &p in pins {
        if cands[..nc].iter().any(|x| x.pin == p && x.dac == dac) {
            cnt += 1;
        }
    }
    cnt
}

/// Choose one output path per output pin. Pins are processed in assignment
/// priority order (Default Association, then Sequence, then NID — spec
/// 7.3.3.31: lower association values get resources first). For each pin
/// the candidate DAC used by the fewest pins wins (unshared DACs
/// preferred), then the shortest chain, then connection-list order.
pub fn select_paths(info: &CodecInfo) -> PathSet {
    let mut cands = [
        Cand {
            pin: 0,
            chain: [0; MAX_CHAIN],
            chain_len: 0,
            dac: 0,
            sel: None,
        };
        MAX_CANDS
    ];
    let mut nc = 0usize;

    // Collect output-capable pins.
    let mut pins = [0u8; MAX_PATHS];
    let mut np = 0usize;
    for node in &info.nodes[..info.n] {
        if node.caps.wtype != WidgetType::Pin {
            continue;
        }
        let Some(pc) = node.pin else { continue };
        if pc.out_cap && np < MAX_PATHS {
            pins[np] = node.nid;
            np += 1;
        }
    }
    // Assignment priority: (assoc, seq, nid), insertion sorted.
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

    // Enumerate candidate chains per pin.
    for &pin in &pins[..np] {
        let before = nc;
        let mut d = Dfs {
            info,
            chain: [0; MAX_CHAIN],
            clen: 0,
            sel: None,
            visited: [false; MAX_NODES],
            out: cands,
            on: before,
        };
        d.visited[pin as usize] = true;
        d.run(pin);
        cands = d.out;
        nc = d.on;
        for c in &mut cands[before..nc] {
            c.pin = pin;
        }
    }

    // Pick the best candidate per pin.
    let mut out = PathSet {
        paths: [Path {
            pin: 0,
            cad: 0,
            chain: [0; MAX_CHAIN],
            chain_len: 0,
            dac: 0,
            sel: None,
            score: 0,
        }; MAX_PATHS],
        n: 0,
    };
    for &pin in &pins[..np] {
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
        if let Some(k) = best && out.n < MAX_PATHS {
            {
                out.paths[out.n] = Path {
                    pin,
                    cad: info.cad,
                    chain: cands[k].chain,
                    chain_len: cands[k].chain_len,
                    dac: cands[k].dac,
                    sel: cands[k].sel,
                    score: best_key.0,
                };
                out.n += 1;
            }
        }
    }
    out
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

/// Generate the verb list that powers up `path`: function group and widget
/// power states to D0, the DAC's format and stream assignment, amplifier
/// unmute at 0 dB (the Offset step, spec 7.3.3.7), selector connection
/// choice, pin output enable (plus H-Phn enable for headphone drives) and
/// EAPD where the pin controls one.
///
/// Order is fixed and part of the contract: AFG D0, then widget D0s along
/// the chain towards the pin, then DAC format and stream/channel, then
/// amplifier gains from the DAC towards the pin, then the selector
/// connection, then pin control, then EAPD.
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

    // 2. Widgets along the chain that control their own power state, to
    //    D0, from the DAC towards the pin.
    for i in (0..path.chain_len as usize).rev() {
        let nid = path.chain[i];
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
        let gain = own
            .or(node.def_out_amp.map(|c| c.offset & 0x7F))
            .unwrap_or(0);
        push(
            cad,
            nid,
            cmd_wide(cad, nid, SET_AMP, AMP_SET_OUT_LR | gain as u16),
        )?;
    }

    // 5. Selector connection choice (spec 7.3.3.2).
    if let Some((sel_nid, idx)) = path.sel {
        push(cad, sel_nid, cmd(cad, sel_nid, CONN_SEL_SET, idx))?;
    }

    // 6. Pin output enable, plus H-Phn enable for headphone drives (spec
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

    // 7. EAPD where the pin controls an external amplifier (spec 7.3.3.16:
    //    bit 1 EAPD).
    if eapd {
        push(cad, path.pin, cmd(cad, path.pin, EAPD_SET, 1 << 1))?;
    }
    Ok(up)
}
