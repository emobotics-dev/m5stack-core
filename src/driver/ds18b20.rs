// SPDX-License-Identifier: MIT OR Apache-2.0
//! DS18B20 1-Wire digital temperature sensor driver via RMT peripheral.
//!
//! Broadcasts a single Convert T to all sensors, waits for the conversion to
//! complete, then uses the ROM Search algorithm to enumerate every sensor and
//! reads each device's full 9-byte scratchpad (validating its CRC-8). The
//! temperature (bytes 0..1) is returned as signed 12.4 fixed-point (0.0625 °C
//! resolution).
//!
//! 1-Wire commands used:
//!   0xCC  Skip ROM — address all devices
//!   0x44  Convert T — start temperature conversion (750 ms max at 12-bit)
//!   0x55  Match ROM — address specific device
//!   0xBE  Read Scratchpad — returns 9 bytes (TEMP_LSB, TEMP_MSB, …, CRC)
//!
//! RMT channel assignment (chip-specific):
//!   ESP32 (fire27):   TX=channel0, RX=channel2
//!   ESP32-S3 (cores3): TX=channel0, RX=channel4
//!
//! Wiring (M5Stack Grove): the 1-Wire data line goes on **Port B (black)** — the
//! signal pin that follows VCC, i.e. **G26** on Fire27 and **G9** on CoreS3. An
//! external 4.7 kΩ pull-up from data to 3V3 is required. (Port A / red is the
//! I2C port and is not used here.)
//!
//! Datasheet: <https://www.analog.com/media/en/technical-documentation/data-sheets/DS18B20.pdf>
use crate::driver::onewire::{Address, OneWire, Search, SearchError, crc8};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::{
    Async,
    gpio::AnyPin,
    peripherals::RMT,
    rmt::{Rmt, RxChannelCreator, TxChannelCreator},
    time::Rate,
};
use heapless::Vec;
use thiserror_no_std::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("failed to configure the RMT peripheral: {0:?}")]
    RmtConfigError(#[from] esp_hal::rmt::ConfigError),
    #[error("temperature conversion did not complete within 750 ms")]
    ConversionTimeout,
    #[error("DS18B20 scratchpad failed its CRC-8 check")]
    ScratchpadCrcMismatch,
    #[error("DS18B20 scratchpad read back all 0x00 or all 0xFF -- nobody answered")]
    ScratchpadNotAnswered,
    #[error("1-Wire bus error: {0}")]
    OneWireError(#[from] crate::driver::onewire::Error),
    #[error("more sensors connected than the driver supports")]
    TooManySensorsConnected,
}

pub struct Ds18b20Driver {
    ow: OneWire<'static>,
    /// Whether ANY device on the bus is parasite-powered, as the bus itself
    /// reports it (`0xB4`). Re-established by [`Self::rescan`].
    parasitic: bool,
    /// ROM addresses discovered by the last scan, reused across reads.
    addresses: Vec<Address, { Self::MAX_SENSORS }>,
}

impl Ds18b20Driver {
    const MAX_SENSORS: usize = 16;
    /// Claim the WHOLE RMT peripheral and drive `pin` as the 1-Wire bus.
    ///
    /// Convenience for an app that uses RMT for nothing else. If it also drives
    /// the SK6812 bars, use [`Self::with_channels`] and
    /// [`crate::driver::sk6812::Sk6812Driver::with_channel`] with channels from
    /// [`crate::board::rmt::RmtChannels`] — both drivers used to take the
    /// peripheral by value and both wanted channel 0, so having temperature
    /// sensing meant having no LEDs.
    pub fn new(rmt: RMT<'static>, pin: AnyPin<'static>) -> Result<Self, Error> {
        let rmt = Rmt::new(rmt, Rate::from_mhz(80_u32))?.into_async();
        // ESP32: TX channel 0, RX channel 2
        // ESP32-S3: TX channels 0-3, RX channels 4-7
        #[cfg(feature = "fire27")]
        let r = Self::with_channels(rmt.channel0, rmt.channel2, pin);
        #[cfg(feature = "cores3")]
        let r = Self::with_channels(rmt.channel0, rmt.channel4, pin);
        r
    }

    /// Drive `pin` as the 1-Wire bus using the given RMT channels.
    ///
    /// One TX and one RX channel, which leaves the rest of the peripheral for
    /// other users — the point of the split. The bit timing is the RMT's, so
    /// which channel it is does not matter to this driver.
    pub fn with_channels(
        tx: impl TxChannelCreator<'static, Async>,
        rx: impl RxChannelCreator<'static, Async>,
        pin: AnyPin<'static>,
    ) -> Result<Self, Error> {
        Ok(Ds18b20Driver {
            ow: OneWire::new(tx, rx, pin)?,
            addresses: Vec::new(),
            parasitic: false,
        })
    }

    /// Enumerate the bus and cache the discovered ROM addresses.
    ///
    /// Runs the full ROM Search once. [`read_all_temperatures`] calls this
    /// lazily on first use; call it explicitly to refresh the set. As no sensor
    /// hot-plug is assumed at runtime, the cached addresses are reused across
    /// reads — avoiding a 64-step ROM search on every cycle (which otherwise
    /// dominates the RMT round-trips and task wakeups, the main cost here since
    /// the RMT does the bit timing in hardware).
    /// Drop the cached ROM addresses, so the next read enumerates again.
    ///
    /// For a caller recovering from a bus error: the cache (and the power mode
    /// that came with it) describes a bus that was working, and after a fault
    /// neither can be assumed.
    pub fn forget_addresses(&mut self) {
        self.addresses.clear();
    }

    pub async fn rescan(&mut self) -> Result<(), Error> {
        self.addresses.clear();
        let mut search = Search::new();
        loop {
            match search.next(&mut self.ow).await {
                Ok(address) => {
                    debug!("found device {}", address);
                    if self.addresses.push(address).is_err() {
                        return Err(Error::TooManySensorsConnected);
                    }
                }
                // A corrupt ROM CRC affects only this one enumeration step; the
                // search state has advanced, so keep scanning the rest.
                Err(SearchError::CrcMismatch) => warn!("ROM CRC mismatch, skipping device"),
                Err(SearchError::SearchComplete) | Err(SearchError::NoDevicesPresent) => break,
                Err(SearchError::BusError(e)) => return Err(e.into()),
            }
        }
        self.parasitic = self.bus_is_parasitic().await?;
        if self.parasitic {
            info!("1-Wire: parasite-powered device present, conversions will hold the bus high");
        }
        Ok(())
    }

    /// Ask the bus how it is powered: Read Power Supply (`0xB4`) after a Skip
    /// ROM, where **any** parasite-powered device pulls the following read slot
    /// low. The answer is deliberately bus-wide and conservative: a strong
    /// pull-up does no harm to an externally-powered device, so a mixed bus is
    /// treated as parasitic.
    async fn bus_is_parasitic(&mut self) -> Result<bool, Error> {
        if self.addresses.is_empty() {
            return Ok(false);
        }
        self.ow.reset().await?;
        for cmd in [0xCC, 0xB4] {
            self.ow.send_byte(cmd).await?;
        }
        let mut bit = [false; 1];
        self.ow.exchange_bits(&[true], &mut bit).await?;
        Ok(!bit[0])
    }

    pub async fn read_all_temperatures(
        &mut self,
    ) -> Result<impl Iterator<Item = (Address, f32)>, Error> {
        if self.addresses.is_empty() {
            self.rescan().await?;
        }

        // Presence FIRST, and acted on: a reset with nobody answering means
        // the bus is empty, whatever is cached. Forgetting the addresses makes
        // the caller see an empty result -- so a pulled sensor reads as absent
        // rather than keeping its last value -- and makes the next cycle
        // enumerate, so plugging it back in brings it back by itself.
        if !self.ow.reset().await? {
            if !self.addresses.is_empty() {
                warn!(
                    "1-Wire: no presence pulse, dropping {} cached sensor(s)",
                    self.addresses.len()
                );
                self.addresses.clear();
            }
            return Ok(Vec::new().into_iter());
        }

        // Re-read how the bus is powered on every cycle, not just at a scan:
        // a sensor rewired from three wires to two (or back) would otherwise
        // keep the stale mode, and one direction is silently wrong -- polling
        // a parasite device returns at once and yields a stale reading with a
        // VALID CRC.
        self.parasitic = self.bus_is_parasitic().await?;

        trace!("Broadcasting a measure temperature command to all attached sensors");
        self.ow.reset().await?;
        for cmd in [0xCC, 0x44] {
            self.ow.send_byte(cmd).await?;
        }

        // A read immediately after Convert T returns the *previous* conversion
        // (the very first read after power-up is the 85 °C reset value). Wait
        // for completion before reading so callers get the fresh measurement.
        self.wait_conversion_complete().await?;

        // Read each cached sensor by ROM address. A sensor that drops out is
        // warned and omitted from this cycle's results; since no hot-plug is
        // assumed, its address stays cached so it is retried on the next read.
        let mut temperatures = Vec::<(Address, f32), { Self::MAX_SENSORS }>::new();
        for i in 0..self.addresses.len() {
            let address = self.addresses[i];
            match self.read_scratchpad(address).await {
                Ok(temperature_celsius) => {
                    // Capacity is guaranteed: addresses.len() <= MAX_SENSORS.
                    let _ = temperatures.push((address, temperature_celsius));
                    debug!("sensor {}: {}°C", address, temperature_celsius);
                }
                Err(e) => warn!("sensor {} lost: {:?}", address, e),
            }
        }
        // Fewer answers than cached means the bus changed under us. Drop the
        // cache so the next cycle enumerates: that is what lets a sensor
        // re-appear after it is plugged back in, and it keeps the cached set
        // from describing a bus that no longer exists.
        if temperatures.len() < self.addresses.len() {
            warn!(
                "1-Wire: {} of {} sensors answered, re-enumerating next cycle",
                temperatures.len(),
                self.addresses.len()
            );
            self.addresses.clear();
        }
        Ok(temperatures.into_iter())
    }

    /// Worst-case conversion time: 12-bit resolution, the reset default.
    const CONVERSION_TIME: Duration = Duration::from_millis(750);

    /// Wait for the in-progress conversion, however the bus is powered.
    ///
    /// Externally powered: poll. The device holds the bus low while converting
    /// and releases it (a read slot returns 1) when done, so this finishes as
    /// soon as the slowest sensor does and reports
    /// [`Error::ConversionTimeout`] if none ever does.
    ///
    /// Parasite-powered: do not poll — the device cannot answer a read slot
    /// while converting and the datasheet forbids asking. Feed it instead
    /// ([`OneWire::strong_pull_up`]) for the full conversion time. The cost is
    /// that a dead sensor can no longer be detected here; it surfaces one step
    /// later as a scratchpad read with a bad CRC, which makes that check
    /// load-bearing on a parasitic bus.
    async fn wait_conversion_complete(&mut self) -> Result<(), Error> {
        if self.parasitic {
            self.ow.strong_pull_up(Self::CONVERSION_TIME).await?;
            return Ok(());
        }
        let start = Instant::now();
        loop {
            let mut bit = [false; 1];
            self.ow.exchange_bits(&[true], &mut bit).await?;
            if bit[0] {
                return Ok(());
            }
            if start.elapsed() > Duration::from_millis(800) {
                return Err(Error::ConversionTimeout);
            }
            // Conversion is signalled by the read-slot result above, not by this
            // delay; it only paces the poll so we don't hammer the bus.
            Timer::after(Duration::from_millis(10)).await;
        }
    }

    /// Address a single device, read its full 9-byte scratchpad, validate the
    /// CRC, and return the temperature in °C.
    async fn read_scratchpad(&mut self, address: Address) -> Result<f32, Error> {
        self.ow.reset().await?;
        self.ow.send_byte(0x55).await?; // Match ROM
        self.ow.send_address(address).await?;
        self.ow.send_byte(0xBE).await?; // Read Scratchpad
        let mut scratch = [0u8; 9];
        for byte in scratch.iter_mut() {
            // Propagates as `OneWireError`, preserving the underlying bus error.
            *byte = self.ow.exchange_byte(0xFF).await?;
        }
        // An all-zero scratchpad PASSES the CRC -- crc8 of eight 0x00 bytes is
        // 0x00 -- and decodes as a perfectly plausible 0 degC. A bus held low
        // therefore reads as data rather than as a fault, which is worse than
        // an error. All-0xFF (a released bus) fails the CRC anyway, but reject
        // it here too so the error says what happened.
        if scratch.iter().all(|&b| b == 0x00) || scratch.iter().all(|&b| b == 0xFF) {
            return Err(Error::ScratchpadNotAnswered);
        }
        // Byte 8 is a CRC-8 over bytes 0..8; reject a corrupt read.
        if crc8(&scratch[..8]) != scratch[8] {
            return Err(Error::ScratchpadCrcMismatch);
        }
        Ok(fixed::types::I12F4::from_le_bytes([scratch[0], scratch[1]]).into())
    }
}
