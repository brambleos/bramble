//! 16-byte C+ descriptors of the RTL8111/8168 family, as four little-endian dwords.
//!
//! Layout per Realtek "RTL8111B/RTL8168B Registers Datasheet" 1.0 (2006):
//!   TX command   Table 52 (p. 55)  OWN=1: word0 flags + frame length, word1 VLAN,
//!                words 2-3 buffer address (low, high).
//!   TX status    Table 53-54 (p. 57) OWN=0 after transmit; word0 keeps EOR/FS/LS,
//!                bits 27:0 reserved, word1 echoes the VLAN control.
//!   RX command   Table 55-56 (p. 59) OWN=1: word0 flags + buffer size, word1 VLAN,
//!                words 2-3 buffer address.
//!   RX status    Table 57-58 (p. 60) OWN=0 after a packet: word0 carries the status
//!                bits and the received length, word1 the stripped VLAN tag.
//!
//! Ownership direction in this family: OWN=1 always means "the NIC owns this
//! descriptor". The driver arms a descriptor by setting OWN and the NIC clears it
//! when done. One ring, one direction: the TX ring starts all-OWN and the NIC
//! clears as it sends; the RX ring is armed by the driver and the NIC fills.

/// OWN, bit 31: NIC ownership (all four descriptor forms).
pub const OWN: u32 = 1 << 31;
/// EOR, bit 30: end of ring (all forms). After this descriptor the chip's own
/// pointer goes back to the first one, so it belongs on the last slot of the
/// ring and nowhere else. It does not mark the end of a batch: the chip stops at
/// the first descriptor it does not own.
pub const EOR: u32 = 1 << 30;
/// FS, bit 29: first segment of a packet. In single-buffer operation every
/// descriptor is both FS and LS.
pub const FS: u32 = 1 << 29;
/// LS, bit 28: last segment; the length field is meaningful only when set.
pub const LS: u32 = 1 << 28;

/// Word 0 flags for a TX command descriptor, ready to OR with the frame length
/// (Table 52). The ring arms FS|LS on every descriptor because one buffer holds
/// the whole frame; EOR is added only on the last slot by the ring code.
pub const fn tx_flags(eor: bool) -> u32 {
    OWN | FS | LS | (if eor { 1 } else { 0 }) << 30
}

/// Word 0 of a TX command descriptor: flags plus the frame length in the low
/// 16 bits (Table 52, bits 15:0).
pub const fn tx_word0(len: u16, eor: bool) -> u32 {
    tx_flags(eor) | len as u32
}

/// Word 1 of a TX command/status descriptor (Table 52): TAGC bit 17 enables the
/// 0x8100 VLAN tag insertion from the 16-bit VLAN_TAG field.
pub const fn tx_word1(tag: u16, vlan: bool) -> u32 {
    (if vlan { 1 } else { 0 }) << 17 | tag as u32
}

/// Word 0 of an RX command descriptor: OWN, EOR on the last slot, and the buffer
/// size in bytes in the low 14 bits (Table 56: multiple of 8, max 8191).
pub const fn rx_word0(buf_size: u16, eor: bool) -> u32 {
    tx_flags(eor) & (OWN | EOR) | buf_size as u32
}

/// Word 1 of an RX command descriptor: reserved (the VLAN fields are filled by
/// the NIC in the status form).
pub const fn rx_word1() -> u32 {
    0
}

/// Decode an RX status word 0 (Table 58). Only call with a descriptor whose OWN
/// bit is clear, i.e. the NIC has finished with it.
pub struct RxInfo {
    /// Frame length including the 4-byte CRC, valid when the LS bit is set
    /// (Table 58, bits 13:0).
    pub len: u16,
    /// Last segment: the length field is valid (bit 28).
    pub last: bool,
    /// First segment (bit 29).
    pub first: bool,
    /// Receive error summary: at least one of CRC, runt, watchdog, FAE (bit 21).
    pub error: bool,
    /// CRC error (bit 19).
    pub crc: bool,
    /// Runt, shorter than 64 bytes (bit 20).
    pub runt: bool,
    /// Watchdog: packet exceeded 8192 bytes (bit 22).
    pub watchdog: bool,
    /// IP / UDP / TCP checksum failed (bits 16-14).
    pub ipf: bool,
    pub udpf: bool,
    pub tcpf: bool,
    /// Protocol ID, bits 18:17: 00 non-IP, 01 TCP/IP, 10 UDP/IP, 11 IP (Table 58).
    pub pid: u8,
    /// Broadcast (bit 25) / multicast (bit 27) / unicast match (bit 26).
    pub bar: bool,
    pub pam: bool,
    pub mar: bool,
}

impl RxInfo {
    /// The bits that mean the frame is bad and must be dropped, counted as an
    /// error by the driver.
    pub fn bad(&self) -> bool {
        self.error || self.crc || self.runt || self.watchdog
    }
}

/// Decode the RX status word 0 (Table 58).
pub const fn rx_info(word: u32) -> RxInfo {
    RxInfo {
        len: (word & 0x3FFF) as u16,
        last: word & LS != 0,
        first: word & FS != 0,
        error: word & (1 << 21) != 0,
        crc: word & (1 << 19) != 0,
        runt: word & (1 << 20) != 0,
        watchdog: word & (1 << 22) != 0,
        ipf: word & (1 << 16) != 0,
        udpf: word & (1 << 15) != 0,
        tcpf: word & (1 << 14) != 0,
        pid: ((word >> 17) & 3) as u8,
        bar: word & (1 << 25) != 0,
        pam: word & (1 << 26) != 0,
        mar: word & (1 << 27) != 0,
    }
}

/// True when the descriptor is owned by the NIC (OWN bit set).
pub const fn owned(word0: u32) -> bool {
    word0 & OWN != 0
}

/// Tidy a word 0 into the owned state for re-arming: clear the status bits the
/// NIC left, keep EOR. Used when recycling an RX descriptor.
pub const fn rearm(word0: u32, rx: bool, buf_size: u16) -> u32 {
    let flags = if rx { OWN | (word0 & EOR) } else { OWN | (word0 & (EOR | FS | LS)) };
    flags | (if rx { buf_size as u32 } else { 0 })
}

/// The low 32 bits of a 64-bit DMA address for descriptor word 2.
pub const fn addr_lo(addr: u64) -> u32 {
    (addr & 0xFFFF_FFFF) as u32
}



/// The high 32 bits for descriptor word 3.
pub const fn addr_hi(addr: u64) -> u32 {
    (addr >> 32) as u32
}

/// A full 16-byte TX command descriptor, ready to store. `len` is the frame
/// length, `addr` the buffer's physical address, `eor` true on the last slot.
pub const fn tx_desc(len: u16, eor: bool, addr: u64) -> [u32; 4] {
    [tx_word0(len, eor), tx_word1(0, false), addr_lo(addr), addr_hi(addr)]
}

/// A full 16-byte RX command descriptor.
pub const fn rx_desc(buf_size: u16, eor: bool, addr: u64) -> [u32; 4] {
    [rx_word0(buf_size, eor), rx_word1(), addr_lo(addr), addr_hi(addr)]
}
