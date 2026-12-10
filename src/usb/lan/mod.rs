pub mod frames;

use frames::Chip;

use super::{Bus, Data, Error, Host, Setup, Speed};
use crate::net::{Mac, hwaddr, mii};
use crate::timer;

const VENDOR_MICROCHIP: u16 = 0x0424;

const REQ_WRITE: u8 = 0xA0;
const REQ_READ: u8 = 0xA1;

const ID_REV: u16 = 0x000;
const PHY_ADDRESS: u32 = 1;
const MII_BUSY: u32 = 1 << 0;
const MII_WRITE: u32 = 1 << 1;
const E2P_BUSY: u32 = 1 << 31;
const E2P_TIMEOUT: u32 = 1 << 10;
const E2P_SIGNATURE: u8 = 0xA5;
const PMT_READY: u32 = 1 << 7;
const PMT_PHY_RESET: u32 = 1 << 4;

const L95_HW_CFG: u16 = 0x014;
const L95_INT_STS: u16 = 0x008;
const L95_TX_CFG: u16 = 0x010;
const L95_PMT_CTL: u16 = 0x020;
const L95_LED_GPIO_CFG: u16 = 0x024;
const L95_E2P_CMD: u16 = 0x030;
const L95_E2P_DATA: u16 = 0x034;
const L95_BURST_CAP: u16 = 0x038;
const L95_MAC_CR: u16 = 0x100;
const L95_ADDRH: u16 = 0x104;
const L95_ADDRL: u16 = 0x108;
const L95_MII_ACCESS: u16 = 0x114;
const L95_MII_DATA: u16 = 0x118;

const L95_HW_LRST: u32 = 1 << 3;
const L95_HW_BCE: u32 = 1 << 1;
const L95_HW_MEF: u32 = 1 << 5;
const L95_HW_DRP: u32 = 1 << 6;
const L95_HW_RXDOFF: u32 = 3 << 9;
const L95_HW_BIR: u32 = 1 << 12;
const L95_TX_ON: u32 = 1 << 2;
const L95_LED_FIELDS: u32 = 0x0333_0000;
const L95_LED_ON: u32 = 0x0111_0000;
const L95_MAC_RXEN: u32 = 1 << 2;
const L95_MAC_TXEN: u32 = 1 << 3;
const L95_MAC_PROMISCUOUS: u32 = 1 << 18;
const L95_MAC_ALL_MULTICAST: u32 = 1 << 19;
const L95_MAC_FULL_DUPLEX: u32 = 1 << 20;

const L78_INT_STS: u16 = 0x00C;
const L78_HW_CFG: u16 = 0x010;
const L78_PMT_CTL: u16 = 0x014;
const L78_E2P_CMD: u16 = 0x040;
const L78_E2P_DATA: u16 = 0x044;
const L78_USB_CFG0: u16 = 0x080;
const L78_BURST_CAP: u16 = 0x090;
const L78_RFE_CTL: u16 = 0x0B0;
const L78_FCT_RX_CTL: u16 = 0x0C0;
const L78_FCT_TX_CTL: u16 = 0x0C4;
const L78_MAC_CR: u16 = 0x100;
const L78_MAC_RX: u16 = 0x104;
const L78_MAC_TX: u16 = 0x108;
const L78_RX_ADDRH: u16 = 0x118;
const L78_RX_ADDRL: u16 = 0x11C;
const L78_MII_ACCESS: u16 = 0x120;
const L78_MII_DATA: u16 = 0x124;
const L78_ADDR_FILT0: u16 = 0x400;

const L78_HW_LRST: u32 = 1 << 1;
const L78_HW_MEF: u32 = 1 << 4;
const L78_HW_LED0: u32 = 1 << 20;
const L78_HW_LED1: u32 = 1 << 21;
const L78_USB_BCE: u32 = 1 << 5;
const L78_USB_BIR: u32 = 1 << 6;
const L78_RFE_PERFECT: u32 = 1 << 1;
const L78_RFE_MULTICAST: u32 = 1 << 9;
const L78_RFE_BROADCAST: u32 = 1 << 10;
const L78_FCT_ENABLE: u32 = 1 << 31;
const L78_MAC_AUTO_SPEED: u32 = 1 << 11;
const L78_MAC_AUTO_DUPLEX: u32 = 1 << 12;
const L78_MAC_RX_STRIP_FCS: u32 = 1 << 4;
const L78_MAC_RX_ENABLE: u32 = 1 << 0;
const L78_MAC_TX_ENABLE: u32 = 1 << 0;
const L78_FILTER_VALID: u32 = 1 << 31;

const RESET_US: u64 = 200_000;
const MII_US: u64 = 50_000;
const EEPROM_US: u64 = 50_000;

pub fn chip(vendor: u16, product: u16) -> Option<Chip> {
    match (vendor, product) {
        (VENDOR_MICROCHIP, 0xEC00 | 0x9500 | 0x9E00) => Some(Chip::Lan95),
        (VENDOR_MICROCHIP, 0x7800) => Some(Chip::Lan78),
        _ => None,
    }
}

pub fn name(chip: Chip) -> &'static str {
    match chip {
        Chip::Lan95 => "LAN95xx 10/100",
        Chip::Lan78 => "LAN78xx gigabit",
    }
}

fn packet_unit(speed: Speed) -> usize {
    match speed {
        Speed::Super => 1024,
        Speed::High => 512,
        _ => 64,
    }
}

struct Regs {
    mii_access: u16,
    mii_data: u16,
    e2p_cmd: u16,
    e2p_data: u16,
    mac_low: u16,
    mac_high: u16,
}

fn regs(chip: Chip) -> Regs {
    match chip {
        Chip::Lan95 => Regs {
            mii_access: L95_MII_ACCESS,
            mii_data: L95_MII_DATA,
            e2p_cmd: L95_E2P_CMD,
            e2p_data: L95_E2P_DATA,
            mac_low: L95_ADDRL,
            mac_high: L95_ADDRH,
        },
        Chip::Lan78 => Regs {
            mii_access: L78_MII_ACCESS,
            mii_data: L78_MII_DATA,
            e2p_cmd: L78_E2P_CMD,
            e2p_data: L78_E2P_DATA,
            mac_low: L78_RX_ADDRL,
            mac_high: L78_RX_ADDRH,
        },
    }
}

pub struct Started {
    pub mac: Mac,
    pub how: &'static str,
    pub id: u32,
}

impl<H: Host> Bus<H> {
    fn csr_read(&mut self, index: usize, addr: u16) -> Result<u32, Error> {
        let mut b = [0u8; 4];
        let setup = Setup { request_type: 0xC0, request: REQ_READ, value: 0, index: addr, length: 4 };
        if self.control(index, setup, Data::In(&mut b))? < 4 {
            return Err(Error::Protocol);
        }
        Ok(u32::from_le_bytes(b))
    }

    fn csr_write(&mut self, index: usize, addr: u16, value: u32) -> Result<(), Error> {
        let setup = Setup { request_type: 0x40, request: REQ_WRITE, value: 0, index: addr, length: 4 };
        self.control(index, setup, Data::Out(&value.to_le_bytes())).map(|_| ())
    }

    fn csr_update(&mut self, index: usize, addr: u16, clear: u32, set: u32) -> Result<(), Error> {
        let v = self.csr_read(index, addr)?;
        self.csr_write(index, addr, (v & !clear) | set)
    }

    fn csr_wait(&mut self, index: usize, addr: u16, mask: u32, want: u32, us: u64) -> Result<u32, Error> {
        let end = timer::deadline_us(us);
        loop {
            let v = self.csr_read(index, addr)?;
            if v & mask == want {
                return Ok(v);
            }
            if timer::now() > end {
                return Err(Error::Timeout);
            }
            timer::delay_us(500);
        }
    }

    fn mii(&mut self, index: usize, chip: Chip, reg: u8, write: Option<u16>) -> Result<u16, Error> {
        let r = regs(chip);
        self.csr_wait(index, r.mii_access, MII_BUSY, 0, MII_US)?;
        if let Some(v) = write {
            self.csr_write(index, r.mii_data, v as u32)?;
        }
        let op = if write.is_some() { MII_WRITE } else { 0 };
        self.csr_write(index, r.mii_access, PHY_ADDRESS << 11 | (reg as u32 & 31) << 6 | op | MII_BUSY)?;
        self.csr_wait(index, r.mii_access, MII_BUSY, 0, MII_US)?;
        match write {
            Some(v) => Ok(v),
            None => Ok(self.csr_read(index, r.mii_data)? as u16),
        }
    }

    fn eeprom_byte(&mut self, index: usize, chip: Chip, offset: u16) -> Result<u8, Error> {
        let r = regs(chip);
        self.csr_wait(index, r.e2p_cmd, E2P_BUSY, 0, EEPROM_US)?;
        self.csr_write(index, r.e2p_cmd, E2P_BUSY | (offset as u32 & 0x1FF))?;
        let v = self.csr_wait(index, r.e2p_cmd, E2P_BUSY, 0, EEPROM_US)?;
        if v & E2P_TIMEOUT != 0 {
            self.csr_write(index, r.e2p_cmd, E2P_TIMEOUT)?;
            return Err(Error::Timeout);
        }
        Ok(self.csr_read(index, r.e2p_data)? as u8)
    }

    fn eeprom_mac(&mut self, index: usize, chip: Chip) -> Option<Mac> {
        if self.eeprom_byte(index, chip, 0).ok()? != E2P_SIGNATURE {
            return None;
        }
        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = self.eeprom_byte(index, chip, 1 + i as u16).ok()?;
        }
        Some(mac).filter(hwaddr::usable)
    }

    fn unhalt(&mut self, index: usize, endpoint: u8) -> Result<(), Error> {
        self.control(index, Setup { request_type: 0x02, request: 1, value: 0, index: endpoint as u16, length: 0 }, Data::None).map(|_| ())
    }

    pub(super) fn lan_start(&mut self, index: usize, chip: Chip, endpoints: [u8; 2], board: bool) -> Result<Started, Error> {
        let r = regs(chip);
        let id = self.csr_read(index, ID_REV)?;
        let stored = hwaddr::from_words(self.csr_read(index, r.mac_low)?, self.csr_read(index, r.mac_high)?);
        let found = if hwaddr::usable(&stored) { Some(stored) } else { self.eeprom_mac(index, chip) };
        let (mac, how) = crate::net::pick_mac(found, board, 1);
        match chip {
            Chip::Lan95 => self.start95(index, &mac, endpoints)?,
            Chip::Lan78 => self.start78(index, &mac, endpoints)?,
        }
        self.phy_start(index, chip)?;
        Ok(Started { mac, how, id })
    }

    fn reset_lite(&mut self, index: usize, hw_cfg: u16, bit: u32, endpoints: [u8; 2]) -> Result<(), Error> {
        self.csr_update(index, hw_cfg, 0, bit)?;
        self.csr_wait(index, hw_cfg, bit, 0, RESET_US)?;
        for ep in endpoints {
            self.unhalt(index, ep)?;
        }
        Ok(())
    }

    fn reset_phy(&mut self, index: usize, pmt_ctl: u16) -> Result<(), Error> {
        self.csr_update(index, pmt_ctl, 0, PMT_PHY_RESET)?;
        self.csr_wait(index, pmt_ctl, PMT_PHY_RESET | PMT_READY, PMT_READY, RESET_US).map(|_| ())
    }

    fn burst_cap(&self, index: usize) -> u32 {
        frames::burst_units(packet_unit(self.devices[index].info.speed), super::net::RX_BURST)
    }

    fn start95(&mut self, index: usize, mac: &Mac, endpoints: [u8; 2]) -> Result<(), Error> {
        self.reset_lite(index, L95_HW_CFG, L95_HW_LRST, endpoints)?;
        self.reset_phy(index, L95_PMT_CTL)?;
        let (low, high) = hwaddr::to_words(mac);
        self.csr_write(index, L95_ADDRL, low)?;
        self.csr_write(index, L95_ADDRH, high)?;
        self.csr_write(index, L95_BURST_CAP, self.burst_cap(index))?;
        self.csr_update(index, L95_HW_CFG, L95_HW_RXDOFF, L95_HW_MEF | L95_HW_BCE | L95_HW_BIR | L95_HW_DRP)?;
        self.csr_write(index, L95_INT_STS, u32::MAX)?;
        self.csr_update(index, L95_LED_GPIO_CFG, L95_LED_FIELDS, L95_LED_ON)?;
        self.csr_update(index, L95_MAC_CR, L95_MAC_PROMISCUOUS, L95_MAC_ALL_MULTICAST | L95_MAC_TXEN | L95_MAC_RXEN)?;
        self.csr_write(index, L95_TX_CFG, L95_TX_ON)
    }

    fn start78(&mut self, index: usize, mac: &Mac, endpoints: [u8; 2]) -> Result<(), Error> {
        self.reset_lite(index, L78_HW_CFG, L78_HW_LRST, endpoints)?;
        self.reset_phy(index, L78_PMT_CTL)?;
        let (low, high) = hwaddr::to_words(mac);
        self.csr_write(index, L78_RX_ADDRL, low)?;
        self.csr_write(index, L78_RX_ADDRH, high)?;
        self.csr_write(index, L78_ADDR_FILT0, 0)?;
        self.csr_write(index, L78_ADDR_FILT0 + 4, low)?;
        self.csr_write(index, L78_ADDR_FILT0, L78_FILTER_VALID | high)?;
        self.csr_write(index, L78_BURST_CAP, self.burst_cap(index))?;
        self.csr_update(index, L78_USB_CFG0, 0, L78_USB_BCE | L78_USB_BIR)?;
        self.csr_update(index, L78_HW_CFG, 0, L78_HW_MEF | L78_HW_LED0 | L78_HW_LED1)?;
        self.csr_write(index, L78_INT_STS, u32::MAX)?;
        self.csr_write(index, L78_RFE_CTL, L78_RFE_PERFECT | L78_RFE_MULTICAST | L78_RFE_BROADCAST)?;
        self.csr_update(index, L78_MAC_CR, 0, L78_MAC_AUTO_SPEED | L78_MAC_AUTO_DUPLEX)?;
        self.csr_update(index, L78_MAC_RX, 0, L78_MAC_RX_STRIP_FCS | L78_MAC_RX_ENABLE)?;
        self.csr_update(index, L78_MAC_TX, 0, L78_MAC_TX_ENABLE)?;
        self.csr_update(index, L78_FCT_TX_CTL, 0, L78_FCT_ENABLE)?;
        self.csr_update(index, L78_FCT_RX_CTL, 0, L78_FCT_ENABLE)
    }

    fn phy_start(&mut self, index: usize, chip: Chip) -> Result<(), Error> {
        self.mii(index, chip, mii::BMCR, Some(mii::BMCR_RESET))?;
        let end = timer::deadline_us(RESET_US * 3);
        while self.mii(index, chip, mii::BMCR, None)? & mii::BMCR_RESET != 0 {
            if timer::now() > end {
                return Err(Error::Timeout);
            }
            timer::delay_us(1_000);
        }
        let bmsr = self.mii(index, chip, mii::BMSR, None)?;
        let estat = if bmsr & mii::BMSR_EXTENDED != 0 { self.mii(index, chip, mii::ESTAT, None)? } else { 0 };
        let (anar, gctrl) = mii::advertise(bmsr, estat);
        self.mii(index, chip, mii::ANAR, Some(anar))?;
        if gctrl != 0 {
            self.mii(index, chip, mii::GCTRL, Some(gctrl))?;
        }
        self.mii(index, chip, mii::BMCR, Some(mii::BMCR_AN_ENABLE | mii::BMCR_AN_RESTART))?;
        Ok(())
    }

    pub(super) fn lan_link(&mut self, index: usize, chip: Chip, was: Option<mii::Link>) -> Result<Option<mii::Link>, Error> {
        let _ = self.mii(index, chip, mii::BMSR, None)?;
        let bmsr = self.mii(index, chip, mii::BMSR, None)?;
        if bmsr & mii::BMSR_LINK == 0 || bmsr & mii::BMSR_AN_DONE == 0 {
            return Ok(None);
        }
        if was.is_some() {
            return Ok(was);
        }
        let anar = self.mii(index, chip, mii::ANAR, None)?;
        let anlpar = self.mii(index, chip, mii::ANLPAR, None)?;
        let (gctrl, gstat) = if bmsr & mii::BMSR_EXTENDED != 0 {
            (self.mii(index, chip, mii::GCTRL, None)?, self.mii(index, chip, mii::GSTAT, None)?)
        } else {
            (0, 0)
        };
        let link = mii::resolve(anar, anlpar, gctrl, gstat).unwrap_or_else(|| mii::parallel(anlpar));
        if chip == Chip::Lan95 {
            let duplex = if link.full { L95_MAC_FULL_DUPLEX } else { 0 };
            self.csr_update(index, L95_MAC_CR, L95_MAC_FULL_DUPLEX | L95_MAC_TXEN | L95_MAC_RXEN, duplex)?;
            self.csr_update(index, L95_MAC_CR, 0, duplex | L95_MAC_TXEN | L95_MAC_RXEN)?;
        }
        Ok(Some(link))
    }
}
