//! RTL8111 (8168/8169 family) PCI BAR0 register map.
//!
//! Sources (public, non-GPL only):
//! - Realtek "RTL8111B/RTL8168B Registers Datasheet" 1.0, Track ID JATR-1076-21 (2006):
//!   register map (Table 13, pp. 2-3), IMR/ISR (Tables 5-6, pp. 5-6), TCR (Table 7, p. 8),
//!   RCR (Table 8, pp. 9-10), 9346CR (p. 11), PHYAR (p. 14), RMS/C+CR/RDSAR/MTPS
//!   (Tables 18-21, pp. 15-16), TX and RX descriptor formats (Tables 52-58, pp. 54-61),
//!   PHY registers (section 3, pp. 16-22).
//! - Realtek "RTL8169 datasheet" Rev 1.21 (2002-03-27): TCR/RCR accept-bit field layout
//!   (sections 6.8-6.9), 9346CR (6.10), PHYAR (6.13), C+CR (6.24), RDSAR (6.25), ETThR (6.26).
//! - Realtek "RTL8169SC/RTL8110SC Registers" 1.0 (2004): same map family; magic-packet and
//!   PHY details.
//! - Realtek "RTL8111G(S) datasheet" 1.5 (2012): silicon description (electrical only).
//! - OpenBSD re(4) v1.224 (2026) and rtl81x9reg.h (BSD-4-Clause): XID hardware-revision
//!   values, C+CR bit meanings, 9346 bit-bang timing, per-revision init quirks.
//!
//! Offsets are byte offsets inside BAR0, the 16KiB PCI register space. Access widths are
//! fixed per register: C+CR is word-only, RDSAR/TNPDS are 64-bit, the rest are byte/word/
//! dword as marked. Every constant below cites the table that defines it.

/// MAR0..MAR7: the 64 hash bits of the multicast filter, two dwords (8168B
/// Table 1). RCR's AM bit accepts a multicast frame only when its hash bit is
/// set here, and a reset clears them all.
pub const MAR0: u16 = 0x0008;
pub const MAR4: u16 = 0x000C;

/// Transmit Normal Priority Descriptor ring start address, 64-bit, 256-byte aligned
/// (8168B Table 13; 8169 1.21 map). Low dword first.
pub const TNPDS: u16 = 0x0020;

/// Command register (8168B Table 13; 8139-compatible layout, 8169 1.21 section 6.3).
pub const CMD: u16 = 0x0037;
/// TE: enable transmit. Bit 2 (8169 1.21 section 6.3; OpenBSD RL_CMD_TX_ENB).
pub const CMD_TE: u8 = 0x04;
/// RE: enable receive. Bit 3 (same sources).
pub const CMD_RE: u8 = 0x08;
/// RST: software reset; self-clearing (8169 1.21 section 6.3; OpenBSD RL_CMD_RESET).
pub const CMD_RST: u8 = 0x10;
/// Both engines running, the value written last in init.
pub const CMD_RUN: u8 = CMD_TE | CMD_RE;

/// Transmit priority polling, one byte (8168B Table 13; 8169 1.21 section 6.6
/// "TPPoll"; OpenBSD RL_GTXSTART). Only a bit set to 1 does anything: a write of
/// 0 is no request at all and the chip sends nothing.
pub const TP_POLL: u16 = 0x0038;
/// NPQ, bit 6: frames wait in the normal priority ring (OpenBSD RL_TXSTART_START).
/// Bit 7 is the same for the high priority ring, which this driver does not use.
pub const TP_POLL_NPQ: u8 = 0x40;

/// Miscellaneous, dword (OpenBSD RL_MISC): bit 19 holds the receiver shut on the
/// 8168G and later until a driver clears it.
pub const MISC: u16 = 0x00F0;
pub const MISC_RXDV_GATE: u32 = 1 << 19;

/// Interrupt mask register, word (8168B Table 13; bit meanings in Table 5).
pub const IMR: u16 = 0x003C;
/// Interrupt status register, word; writing 1 to a bit clears it (8168B Tables 5-6).
pub const ISR: u16 = 0x003E;

/// ISR/IMR bit 0: Rx OK (8168B Table 5).
pub const INT_RX_OK: u16 = 0x0001;
/// Bit 1: Rx error (CRC / FAE) (Table 5).
pub const INT_RX_ERR: u16 = 0x0002;
/// Bit 2: Tx OK (Table 5).
pub const INT_TX_OK: u16 = 0x0004;
/// Bit 3: Tx error, aborted packet (Table 5).
pub const INT_TX_ERR: u16 = 0x0008;
/// Bit 4: Rx descriptor unavailable (Table 5).
pub const INT_RX_DESC: u16 = 0x0010;
/// Bit 5: link changed (Table 5; 8169 1.21 lists the same bit as Rx overrun).
pub const INT_LINK: u16 = 0x0020;
/// Bit 6: Rx FIFO overflow (Table 5).
pub const INT_FIFO_OF: u16 = 0x0040;
/// Bit 7: Tx descriptor unavailable (Table 5).
pub const INT_TX_DESC: u16 = 0x0080;
/// Bit 8: software interrupt, raised by FSWINT in TPPoll (Table 5).
pub const INT_SW: u16 = 0x0100;
/// Bit 9: Rx FIFO emptied after being full (Table 5).
pub const INT_FIFO_EMP: u16 = 0x0200;
/// Bit 14: timer interrupt, TCTR reached TimerInt (Table 5; mitigation, see TCTR).
pub const INT_TIMER: u16 = 0x4000;

/// Transmit configuration, dword (8168B Table 7; 8169 1.21 section 6.8).
pub const TCR: u16 = 0x0040;
/// Hardware revision (XID): bits 30:26 and bit 23, read-only (8169 1.21 section 6.8).
pub const TCR_XID: u32 = 0x7C80_0000;
/// Inter-frame gap, bits 25:24 (with bit 19 as IFG2). The standard 96 ns / 960 ns /
/// 9.6 us gap is 011 (8168B Table 7); OpenBSD writes RL_TXCFG_IFG = 0x03000000.
pub const TCR_IFG_STD: u32 = 3 << 24;
/// CRC appended, bit 16: 1 = do not append CRC (we always append, leave 0).
pub const TCR_CRC: u32 = 1 << 16;
/// Loopback, bits 18:17 (8169 1.21 section 6.8).
pub const TCR_LBK: u32 = 3 << 17;
/// Max Tx DMA burst, bits 10:8: 001-110 = 32..1024 bytes, 111 = 2048 (8169 1.21 section
/// 6.8; 8168B Table 7; OpenBSD RL_TXDMA_*).
pub const TCR_MXDMA: u32 = 1 << 8;
/// 2048-byte bursts, the value the init list writes.
pub const TCR_MXDMA_2048: u32 = 7 << 8;

/// Receive configuration, dword (8168B Table 8; 8169 1.21 section 6.9).
pub const RCR: u16 = 0x0044;
/// Accept all physical: bit 0 (8169 1.21 section 6.9).
pub const RCR_AAP: u32 = 1 << 0;
/// Accept physical (unicast) match against IDR: bit 1.
pub const RCR_APM: u32 = 1 << 1;
/// Accept all multicast: bit 2.
pub const RCR_AM: u32 = 1 << 2;
/// Accept all broadcast: bit 3.
pub const RCR_AB: u32 = 1 << 3;
/// Accept runt (short) packets: bit 4.
pub const RCR_AR: u32 = 1 << 4;
/// Accept error (CRC/FAE) packets: bit 5.
pub const RCR_AER: u32 = 1 << 5;
/// Max Rx DMA burst, bits 10:8: 111 = unlimited (8168B Table 8).
pub const RCR_MXDMA: u32 = 1 << 8;
pub const RCR_MXDMA_UNLIM: u32 = 7 << 8;
/// Rx FIFO threshold, bits 15:13: 111 = no threshold, transfer the whole packet
/// (8168B Table 8). 010/011/100/101/110 = 64B/128B/256B/512B/1024B.
pub const RCR_RXFTH: u32 = 1 << 13;
pub const RCR_RXFTH_NONE: u32 = 7 << 13;
/// Standard filter: unicast match + all multicast + broadcast, the init-list value.
pub const RCR_ACCEPT_STD: u32 = RCR_APM | RCR_AM | RCR_AB;
/// Promiscuous: all physical added.
pub const RCR_ACCEPT_PROM: u32 = RCR_AAP | RCR_ACCEPT_STD;

/// Timer count, dword, 8 ns units at the 125 MHz PCIe clock; writing resets it
/// (8168B Table 13 and TCTR note, p. 3).
pub const TCTR: u16 = 0x0048;

/// 93C46 command: bits 7:6 are the EEM mode, bits 3:0 the EEPROM pins
/// (8169 1.21 section 6.10; 8168B p. 11).
pub const EECMD: u16 = 0x0050;
/// EEM 00: normal mode.
pub const EEM_OFF: u8 = 0x00;
/// EEM 01: auto-load the EEPROM, ~2 ms (8169 1.21 section 6.10).
pub const EEM_AUTOLOAD: u8 = 0x40;
/// EEM 10: 93C46 programming, network and host DMA disabled.
pub const EEM_PROGRAM: u8 = 0x80;
/// EEM 11: config-register write enable; required before writing IDR/CFGx.
pub const EEM_WRITECFG: u8 = 0xC0;
/// Chip select, bit 5 (OpenBSD RL_EE_SEL).
pub const EE_SEL: u8 = 0x08;
/// CS, bit 4; SCLK, bit 3; data in, bit 2; data out read, bit 0 (8169 1.21 section 6.10).
pub const EE_CS: u8 = 0x04;
pub const EE_CLK: u8 = 0x02;
pub const EE_DI: u8 = 0x01;
pub const EE_DO: u8 = 0x01;

/// Config registers, one byte each, writable only while EEM is 11 (8168B Table 13;
/// 8169 1.21 sections 6.11-6.15).
pub const CFG0: u16 = 0x0051;
pub const CFG1: u16 = 0x0052;
pub const CFG2: u16 = 0x0053;
pub const CFG3: u16 = 0x0054;
pub const CFG4: u16 = 0x0055;
pub const CFG5: u16 = 0x0056;
/// CFG1 driver-load flag, bit 5 (OpenBSD RL_CFG1_DRVLOAD).
pub const CFG1_DRVLOAD: u8 = 0x20;
/// CFG3 jumbo enable bit 0 (OpenBSD RL_CFG3_JUMBO_EN0).
pub const CFG3_JUMBO0: u8 = 0x04;
/// CFG4 jumbo enable bit 1 (OpenBSD RL_CFG4_JUMBO_EN1).
pub const CFG4_JUMBO1: u8 = 0x02;
/// 8168E puts the same enable in bit 0 instead (OpenBSD RL_CFG4_8168E_JUMBO_EN1).
pub const CFG4_JUMBO1_8168E: u8 = 0x01;
/// CFG5 PME status, bit 0; a read of 1 with PME set says wake was requested.
pub const CFG5_PME: u8 = 0x01;

/// MAC ID registers: the station address is the six bytes IDR0..IDR5 at
/// 0x0000-0x0005. Writes are permitted only as two 4-byte accesses (0x0000 and
/// 0x0004) while the 9346 is in config-write mode (8168B Table 1; OpenBSD writes
/// them with CSR_WRITE_4 to RL_IDR0/RL_IDR4 after setting EEM to WRITECFG).
pub const IDR0: u16 = 0x0000;
pub const IDR4: u16 = 0x0004;

/// PHY access register, dword (8168B Table 13; 8169 1.21 section 6.13).
/// Bit 31 is the busy flag: 0 = read pending (set when done), 1 = write pending
/// (cleared when done). Bits 20:16 are the 5-bit PHY register address, bits 15:0 the
/// 16-bit data. The internal PHY of the 8168E-H is reached through this register;
/// register addresses 0x00-0x1F are the Clause 22 / Gigabit set (8168B section 3.1).
pub const PHYAR: u16 = 0x0060;
pub const PHYAR_BUSY: u32 = 1 << 31;
pub const PHYAR_REG: u32 = 0x001F_0000;
pub const PHYAR_DATA: u32 = 0x0000_FFFF;

/// PHY status, byte, read-only (8168B Table 13, offset 006Ch; the 8169 1.21 map calls
/// the same address the GMII media status). Bits per OpenBSD RL_GMEDIASTAT_*: 0 full
/// duplex, 1 link, 2-4 speed 10/100/1000.
pub const PHY_STATUS: u16 = 0x006C;
pub const PHY_STATUS_FDX: u8 = 0x01;
pub const PHY_STATUS_LINK: u8 = 0x02;
pub const PHY_STATUS_10: u8 = 0x04;
pub const PHY_STATUS_100: u8 = 0x08;
pub const PHY_STATUS_1000: u8 = 0x10;

/// Timer interrupt, dword (8168B Table 13 and TimerInt note, p. 3): when TCTR reaches
/// the value, ISR bit 14 is set. Zero disables it. This is the family's interrupt
/// mitigation: a periodic wake instead of one interrupt per packet.
pub const TIMER_INT: u16 = 0x0058;

/// Max Rx packet size, word (8168B Table 18): must be non-zero to receive; a packet
/// above it still arrives but sets RWT/RES in the descriptor. Maximum 16000.
pub const RMS: u16 = 0x00DA;

/// C+ command, word only (8168B Table 19; 8169 1.21 section 6.24; bit meanings per
/// OpenBSD RL_CPLUSCMD_*).
pub const CPLUS: u16 = 0x00E0;
/// Enable C+ transmit mode (descriptor rings).
pub const CPLUS_TX: u16 = 0x0001;
/// Enable C+ receive mode. 8168B/C/CP instead use MACSTAT_DIS (0x0080); 8168E/F use it
/// too, 8168G/H use this (OpenBSD re_init, re_attach).
pub const CPLUS_RX: u16 = 0x0002;
/// PCI multiple read/write (one burst for the whole packet).
pub const CPLUS_MRW: u16 = 0x0008;
/// PCI dual-address cycle only when the high dword is non-zero.
pub const CPLUS_DAC: u16 = 0x0010;
/// Rx checksum offload.
pub const CPLUS_RXCSUM: u16 = 0x0020;
/// Rx VLAN tag stripping.
pub const CPLUS_VLANSTRIP: u16 = 0x0040;
/// 8168B/C/CP/E/F variant of CPLUS_RX (OpenBSD RL_CPLUSCMD_MACSTAT_DIS).
pub const CPLUS_MACSTAT_DIS: u16 = 0x0080;

/// Receive descriptor start address, 64-bit, 256-byte aligned (8168B Table 20; 8169
/// 1.21 section 6.25). Low dword at 0x00E4, high at 0x00E8.
pub const RDSAR: u16 = 0x00E4;
pub const RDSAR_HI: u16 = 0x00E8;

/// Max Tx packet size, byte (8168B Table 21): counts from 1 in 128-byte units; 0 is
/// reserved and must not be written; 0x0C covers 1522, 0x3B covers jumbo 7440.
pub const MTPS: u16 = 0x00EC;
/// 1522-byte frames (1518 or 1522 with VLAN).
pub const MTPS_1522: u8 = 0x0C;

/// XID values: the 10-bit hardware revision in TCR (OpenBSD RL_HWREV_*, BSD-licensed
/// rtl81x9reg.h; the 2006 datasheet does not print the table).
pub const XID_8168C: u32 = 0x3C00_0000;
pub const XID_8168CP: u32 = 0x3C80_0000;
pub const XID_8168D: u32 = 0x2800_0000;
pub const XID_8168DP: u32 = 0x2880_0000;
pub const XID_8168E: u32 = 0x2C00_0000;
pub const XID_8168E_VL: u32 = 0x2C80_0000;
pub const XID_8168F: u32 = 0x4800_0000;
pub const XID_8168G: u32 = 0x4C00_0000;
pub const XID_8168EP: u32 = 0x5000_0000;
pub const XID_8168GU: u32 = 0x5080_0000;
pub const XID_8168H: u32 = 0x5400_0000;
pub const XID_8168FP: u32 = 0x5480_0000;
pub const XID_8411: u32 = 0x4880_0000;
pub const XID_8411B: u32 = 0x5C80_0000;
