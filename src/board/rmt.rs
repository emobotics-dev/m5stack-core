// SPDX-License-Identifier: MIT OR Apache-2.0
//! RMT channels, handed out one consumer at a time.
//!
//! Two on-board peripherals are driven by the RMT: the DS18B20 1-Wire bus
//! (`driver::ds18b20`, one TX + one RX channel) and the SK6812 light bars on
//! the M5GO Battery Bottom (`driver::sk6812`, one TX channel). Both drivers
//! used to take `RMT<'static>` **by value** and both configured channel 0, so
//! an application could have temperature sensing or light bars and not both —
//! on hardware whose RMT has eight channels.
//!
//! This splits the peripheral once and names which channel each consumer gets,
//! so the conflict is resolved where the board knows the answer rather than in
//! every application. esp-hal supports exactly this: a `ChannelCreator` taken
//! out of the `Rmt` keeps the peripheral initialised even after the `Rmt`
//! itself is dropped.
//!
//! Channel assignment is per chip, because RX capability is not uniform:
//!
//! | | 1-Wire TX | 1-Wire RX | LEDs TX |
//! |---|---|---|---|
//! | **fire27** (ESP32) | 0 | 2 | 1 |
//! | **cores3** (ESP32-S3) | 0 | 4 | 1 |
//!
//! On the ESP32 every channel can transmit and receive; on the ESP32-S3
//! channels 0-3 are TX-only and 4-7 RX-only, which is why the RX channel
//! differs. The 1-Wire pair keeps the channels it always used, so that driver's
//! timing behaviour is unchanged.

use esp_hal::{
    Async,
    peripherals::RMT,
    rmt::{ChannelCreator, ConfigError, Rmt},
    time::Rate,
};

/// The RMT clock the 1-Wire and SK6812 bit timings are both written against.
const RMT_FREQ_MHZ: u32 = 80;

/// 1-Wire RX channel: any channel on the ESP32, an RX-capable one on the S3.
///
/// Public because `io::ow_temp::OnewireChannels` names the channel in its type,
/// and that number is the board's to decide.
#[cfg(feature = "fire27")]
pub const OW_RX: u8 = 2;
#[cfg(feature = "cores3")]
pub const OW_RX: u8 = 4;

/// The peripheral's channels, split for the board's two RMT consumers.
///
/// Fields are moved out individually — take only what the application drives,
/// and an unused one costs nothing.
pub struct RmtChannels {
    /// 1-Wire TX, for [`crate::driver::ds18b20::Ds18b20Driver::with_channels`].
    pub onewire_tx: ChannelCreator<'static, Async, 0>,
    /// 1-Wire RX, for the same call.
    pub onewire_rx: ChannelCreator<'static, Async, OW_RX>,
    /// SK6812 TX, for [`crate::driver::sk6812::Sk6812Driver::with_channel`].
    pub leds_tx: ChannelCreator<'static, Async, 1>,
}

impl RmtChannels {
    /// Initialise the RMT at 80 MHz and split out the channels above.
    ///
    /// Call this once, in place of handing `RMT` to a single driver.
    pub fn new(rmt: RMT<'static>) -> Result<Self, ConfigError> {
        let rmt = Rmt::new(rmt, Rate::from_mhz(RMT_FREQ_MHZ))?.into_async();
        Ok(Self {
            onewire_tx: rmt.channel0,
            #[cfg(feature = "fire27")]
            onewire_rx: rmt.channel2,
            #[cfg(feature = "cores3")]
            onewire_rx: rmt.channel4,
            leds_tx: rmt.channel1,
        })
    }
}
