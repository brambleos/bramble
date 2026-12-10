extern crate alloc;

#[path = "../../../src/sound/dsp.rs"]
pub mod dsp;
#[path = "../../../src/sound/synth.rs"]
pub mod synth;
#[path = "../../../src/sound/wav.rs"]
pub mod wav;
#[path = "../../../src/sound/iec958.rs"]
pub mod iec958;
#[path = "../../../src/sound/edid.rs"]
pub mod edid;
#[path = "../../../src/sound/bcmdma.rs"]
pub mod bcmdma;
#[path = "../../../src/sound/pwmfmt.rs"]
pub mod pwmfmt;
#[path = "../../../src/sound/oss.rs"]
pub mod oss;
#[path = "../../../src/usb/uac.rs"]
pub mod uac;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod oss_tests;
