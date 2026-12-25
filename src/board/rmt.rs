// SPDX-License-Identifier: MIT OR Apache-2.0
//! RMT channels, handed out one consumer at a time.
//!
//! Two on-board peripherals are driven by the RMT: the 1-Wire bus on Port B (one
//! TX + one RX channel) and the SK6812 light bars on the M5GO Battery Bottom
//! (one TX channel). Their drivers are `esp32_platform::rmt`'s and take channels.
//!
//! This splits the peripheral once and names which channel each consumer gets,
//! so the conflict is resolved where the board knows the answer rather than in
//! every application. esp-hal supports exactly this: a `ChannelCreator` taken
//! out of the `Rmt` keeps the peripheral initialised even after the `Rmt`
//! itself is dropped.
//!
//! Channel assignment is per chip, because neither RX capability nor channel
//! RAM is uniform:
//!
//! | | 1-Wire TX | 1-Wire RX | LEDs TX | LED blocks |
//! |---|---|---|---|---|
//! | **fire27** (ESP32) | 0 | 2 | 4 | 4 (256 codes) |
//! | **cores3** (ESP32-S3) | 0 | 4 | 1 | 3 (144 codes) |
//!
//! On the ESP32 every channel can transmit and receive; on the ESP32-S3
//! channels 0-3 are TX-only and 4-7 RX-only, which is why the RX channel
//! differs. The 1-Wire pair keeps the channels it always used, so that driver's
//! timing behaviour is unchanged.
//!
//! ## Why the LED channel claims several blocks
//!
//! An SK6812 frame is one pulse code per bit, so ten LEDs are 242 codes while
//! one RMT block holds 64 (ESP32) or 48 (S3). A frame longer than the channel's
//! RAM is refilled by the CPU from the threshold interrupt mid-transmission,
//! every ~40 µs — and this firmware has LVGL, BLE and SPI DMA competing for
//! that latency. A late refill clocks out whatever is still in the block, which
//! an SK6812 reads as colour: the strip shows a gradient down its length rather
//! than failing.
//!
//! The RMT's block RAM is inside the peripheral (ESP32: 8 x 64 codes, S3:
//! 4 TX + 4 RX x 48), so these blocks cost no DRAM and nothing but channels
//! that are already unused. Four blocks hold a whole ten-LED frame on the
//! ESP32, which removes the refill entirely; the S3 cannot reach 242 codes with
//! four TX blocks total, so there three blocks only make the refill rarer.

use esp_hal::{
    Async,
    peripherals::RMT,
    rmt::{ChannelCreator, ConfigError, Rmt},
    time::Rate,
};

/// 1-Wire RX channel: any channel on the ESP32, an RX-capable one on the S3.
///
/// Public because [`RmtChannels`] names the channel in a type.
#[cfg(feature = "fire27")]
pub const OW_RX: u8 = 2;
#[cfg(feature = "cores3")]
pub const OW_RX: u8 = 4;

/// LED TX channel. Named for the same reason as [`OW_RX`].
///
/// On the ESP32 it is channel 4 so that its [`LED_BLOCKS`] claim (blocks 4-7)
/// clears the 1-Wire pair; the S3 has only channels 0-3 to transmit on.
#[cfg(feature = "fire27")]
pub const LED_TX: u8 = 4;
#[cfg(feature = "cores3")]
pub const LED_TX: u8 = 1;

/// RMT blocks the LED channel claims, as the module docs explain.
///
/// Both values are every block above the channel, which is all a board with
/// two RMT consumers can use anyway.
#[cfg(feature = "fire27")]
pub const LED_BLOCKS: u8 = 4;
#[cfg(feature = "cores3")]
pub const LED_BLOCKS: u8 = 3;

/// The peripheral's channels, split for the board's two RMT consumers.
///
/// Fields are moved out individually — take only what the application drives,
/// and an unused one costs nothing.
pub struct RmtChannels {
    /// 1-Wire TX, for `esp32_platform::rmt::onewire::OneWire::new`.
    pub onewire_tx: ChannelCreator<'static, Async, 0>,
    /// 1-Wire RX, for the same call.
    pub onewire_rx: ChannelCreator<'static, Async, OW_RX>,
    /// SK6812 TX, for `esp32_platform::rmt::sk6812::Sk6812::new` with [`LED_BLOCKS`].
    pub leds_tx: ChannelCreator<'static, Async, LED_TX>,
}

impl RmtChannels {
    /// Initialise the RMT at its drivers' `clock` (`esp32_platform::rmt::CLOCK`) and
    /// split out the channels above.
    pub fn new(rmt: RMT<'static>, clock: Rate) -> Result<Self, ConfigError> {
        let rmt = Rmt::new(rmt, clock)?.into_async();
        Ok(Self {
            onewire_tx: rmt.channel0,
            #[cfg(feature = "fire27")]
            onewire_rx: rmt.channel2,
            #[cfg(feature = "cores3")]
            onewire_rx: rmt.channel4,
            #[cfg(feature = "fire27")]
            leds_tx: rmt.channel4,
            #[cfg(feature = "cores3")]
            leds_tx: rmt.channel1,
        })
    }
}
