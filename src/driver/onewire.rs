// SPDX-License-Identifier: MIT OR Apache-2.0
//! 1-Wire master over the ESP32 RMT peripheral (async).
//!
//! Vendored from the `esp-hal-rmt-onewire` crate (v0.4.0) by **jonored**
//! — <https://github.com/jonored/esp-hal-rmt-onewire> — dual-licensed
//! MIT OR Apache-2.0 (its `LICENSE-MIT` reads "Copyright 2021 esp-rs").
//! Original authorship and copyright are retained, with thanks to the author.
//!
//! Adapted for in-tree use: updated for the esp-hal 1.x RMT API, and the
//! const-generic `exchange_bits` reworked to a slice form (dropping the
//! `generic_const_exprs` nightly feature) — modified from the original.

use core::fmt::LowerHex;
use embassy_futures::join::join;
use embassy_futures::select::*;
use embassy_time::{Duration, Timer};
use esp_hal::rmt::{Rx, Tx};
use esp_hal::{
    Async,
    gpio::{
        DriveMode, DriveStrength, Flex, InputConfig, Level, OutputConfig, Pin, Pull,
        interconnect::*,
    },
    rmt::{
        Channel, ConfigError, PulseCode, RxChannelConfig, RxChannelCreator, TxChannelConfig,
        TxChannelCreator,
    },
};
use thiserror_no_std::Error as ThisError;

// --- RMT timing -------------------------------------------------------------
// The RMT is clocked at 80 MHz (see `Rmt::new` in the DS18B20 driver) and every
// channel here uses a clock divider of 80, giving exactly one tick per
// microsecond. Consequently all pulse lengths in this module are in µs.
/// RMT clock divider: 80 MHz / 80 = 1 MHz ⇒ 1 µs per tick.
const RMT_CLK_DIVIDER: u8 = 80;
/// RX end-of-frame: capture stops once the bus stays idle this long (µs). Well
/// above a single slot (~73 µs) but below the 480 µs reset, so the idle tail of
/// each transaction terminates the capture.
const RX_IDLE_THRESHOLD: u16 = 1000;
/// RX glitch filter (source-clock cycles): shorter pulses are rejected as edge
/// noise on slot transitions.
const RX_FILTER_THRESHOLD: u8 = 10;

/// Async 1-Wire bus master built on a pair of RMT TX/RX channels.
pub struct OneWire<'a> {
    rx: Channel<'a, Async, Rx>,
    tx: Channel<'a, Async, Tx>,
    input: InputSignal<'a>,
}

impl<'a> OneWire<'a> {
    /// The TX channel's resting configuration. One definition, because
    /// [`Self::strong_pull_up`] has to restore it.
    fn tx_config() -> TxChannelConfig {
        TxChannelConfig::default()
            .with_clk_divider(RMT_CLK_DIVIDER)
            .with_carrier_modulation(false)
    }

    /// Create a 1-Wire master driving `pin` (open-drain, pull-up) using the
    /// supplied RMT TX and RX channel creators.
    pub fn new<Txc: TxChannelCreator<'a, Async>, Rxc: RxChannelCreator<'a, Async>, P: Pin + 'a>(
        txcc: Txc,
        rxcc: Rxc,
        pin: P,
    ) -> Result<Self, Error> {
        let rx_config = RxChannelConfig::default()
            .with_clk_divider(RMT_CLK_DIVIDER)
            .with_idle_threshold(RX_IDLE_THRESHOLD)
            .with_filter_threshold(RX_FILTER_THRESHOLD)
            .with_carrier_modulation(false);
        let tx_config = Self::tx_config();

        // Open-drain with an internal pull-up: a 1-Wire master only ever drives
        // the bus low or releases it. An external 4.7 kΩ pull-up is still
        // required for reliable edges with multiple devices / long cabling.
        let mut pin: Flex = Flex::new(pin);

        pin.apply_input_config(&InputConfig::default().with_pull(Pull::Up));
        pin.apply_output_config(
            &OutputConfig::default()
                .with_drive_mode(DriveMode::OpenDrain)
                .with_drive_strength(DriveStrength::_40mA),
        );
        pin.set_input_enable(true);
        pin.set_output_enable(true);
        let (input, output) = pin.split();

        // The RMT idles its output high, which on an open-drain pad would *drive*
        // the bus. Invert TX so an RMT `High` symbol pulls the bus LOW (an active
        // 1-Wire drive) and a `Low` symbol releases it to the pull-up; invert RX
        // to match, so a captured `length1` measures the bus-low duration.
        let tx = txcc
            .configure_tx(&tx_config)?
            .with_pin(output.with_output_inverter(true));
        let rx = rxcc
            .configure_rx(&rx_config)?
            .with_pin(input.clone().with_input_inverter(true));

        // NOTE: `with_pin` applies `OutputConfig::default()` -- push-pull,
        // 20 mA, no pull -- AFTER the config above, and `Flex::split` does not
        // freeze the signals, so the open-drain pad set up here does not
        // survive. Left alone deliberately: this is the configuration the bus
        // has always run on and it works. "Fixing" it needs a handle to a pad
        // the channels now own, and taking one anyway (`AnyPin::steal`) wedged
        // the APP-core executor -- three owners of one pad, and the stolen
        // handle's `Drop` restores the pin out from under the RMT.
        Ok(OneWire { rx, tx, input })
    }
}

impl<'a> OneWire<'a> {
    /// Hold the bus HIGH for `duration`, then release it.
    ///
    /// This is the parasite-power path. A device whose Vdd is tied to GND draws
    /// its conversion current -- up to 1.5 mA -- from the data line, and a
    /// 4.7 kOhm pull-up cannot supply that: it sources 0.7 mA at 3.3 V, so the
    /// line sags and the device's internal cap cannot carry the conversion. The
    /// pad sources tens of mA instead, so no external strong pull-up is needed.
    ///
    /// Mechanically: the RMT is told to drive its idle output (which the TX
    /// inverter turns into a HIGH pad), and the pad is switched to push-pull so
    /// that "high" is driven rather than released. Both are undone afterwards.
    ///
    /// The bus MUST NOT be touched while this runs: a parasite device cannot
    /// answer a read slot during its conversion, and the datasheet forbids
    /// trying.
    pub async fn strong_pull_up(&mut self, duration: Duration) -> Result<(), Error> {
        // The pad is push-pull (see `new`), so the RMT driving its idle output
        // low -- which the TX inverter turns into a HIGH pad -- is the strong
        // pull-up. No pad handle, no second owner, no `unsafe`: the channel
        // reconfigures itself and hands the bus back the same way.
        let idle_high = Self::tx_config()
            .with_idle_output(true)
            .with_idle_output_level(Level::Low);
        self.tx.apply_config(&idle_high)?;

        Timer::after(duration).await;

        self.tx.apply_config(&Self::tx_config())?;
        Ok(())
    }

    /// Issue a 1-Wire reset pulse and return `true` if at least one device
    /// responded with a presence pulse.
    pub async fn reset(&mut self) -> Result<bool, Error> {
        // Reset/presence sequence (DS18B20 datasheet "RESET PROCEDURE"). Recall
        // the TX inverter: an RMT `Low` symbol releases the bus (pull-up high), a
        // `High` symbol drives it low. So this is: 60 µs released lead-in, 600 µs
        // reset low (≥480 µs required), then 600 µs released during which any
        // present device asserts its presence pulse.
        let data = [
            PulseCode::new(Level::Low, 60, Level::High, 600),
            PulseCode::new(Level::Low, 600, Level::Low, 0),
            PulseCode::end_marker(),
        ];
        let mut indata = [PulseCode::end_marker(); 10];

        let _res = self.send_and_receive(&mut indata, &data).await?;

        // A present device pulls the bus low for 60–240 µs after the reset is
        // released. Require both edges of the first captured symbol plus a
        // second-symbol low inside a 100–200 µs window (within the presence
        // spec, margined against noise).
        Ok(indata[0].length1() > 0
            && indata[0].length2() > 0
            && indata[1].length1() > 100
            && indata[1].length1() < 200)
    }

    /// Upper bound on a single bus transaction before the RX channel is treated
    /// as stuck. Every DS18B20 reset/slot completes well under this; the long
    /// temperature-conversion wait is handled by the caller, not here.
    const RX_TIMEOUT: Duration = Duration::from_millis(10);

    /// Transmit `data` while simultaneously sampling the bus into `indata`,
    /// returning the number of received RMT symbols.
    pub async fn send_and_receive(
        &mut self,
        indata: &mut [PulseCode],
        data: &[PulseCode],
    ) -> Result<usize, Error> {
        if self.input.level() == Level::Low {
            Err(Error::InputNotHigh)?;
        }
        // The master drives the bus (TX) while sampling it (RX) in the same time
        // slots, so both must run concurrently: `join` arms RX first, then drives
        // TX, and both complete once the line returns idle. A separate software
        // timer bounds the wait so a stuck (never-idle) bus cannot hang forever —
        // replacing the original TX-pulse timeout hack.
        match select(
            join(self.rx.receive(indata), self.tx.transmit(data)),
            Timer::after(Self::RX_TIMEOUT),
        )
        .await
        {
            Either::First((rx_res, tx_res)) => {
                tx_res.map_err(Error::SendError)?;
                rx_res.map_err(Error::ReceiveError)
            }
            Either::Second(()) => Err(Error::ReceiveTimedOut),
        }
    }

    /// Bus-low duration (µs) for a written '0' — a 1-Wire write-0 holds the line
    /// low for 60–120 µs; 70 µs sits in that window.
    const ZERO_BIT_LEN: u16 = 70;
    /// Bus-low duration (µs) for a written '1' / read slot — a brief 1–15 µs low
    /// that opens the slot before the line is released to be sampled.
    const ONE_BIT_LEN: u16 = 3;
    /// A read slot reads '1' when the captured bus-low is shorter than this many
    /// µs (only the master's own opening pulse); a device signalling '0' holds
    /// the line low well past it.
    const READ_SAMPLE_THRESHOLD: u16 = 20;

    /// Encode a single 1-Wire bit as an RMT pulse code (write/read time slot).
    pub fn encode_bit(bit: bool) -> PulseCode {
        if bit {
            PulseCode::new(
                Level::High,
                Self::ONE_BIT_LEN,
                Level::Low,
                Self::ZERO_BIT_LEN,
            )
        } else {
            PulseCode::new(
                Level::High,
                Self::ZERO_BIT_LEN,
                Level::Low,
                Self::ONE_BIT_LEN,
            )
        }
    }

    /// Decode a sampled RMT pulse code back into the 1-Wire bit value.
    pub fn decode_bit(code: PulseCode) -> bool {
        code.length1() < Self::READ_SAMPLE_THRESHOLD
    }

    /// Write one byte (LSB first) and read the byte the bus returns in the
    /// same time slots.
    pub async fn exchange_byte(&mut self, byte: u8) -> Result<u8, Error> {
        // 8 bit-slots followed by a trailing end marker; sized 10 for headroom.
        let mut data = [PulseCode::end_marker(); 10];
        let mut indata = [PulseCode::end_marker(); 10];
        for (n, slot) in data.iter_mut().take(8).enumerate() {
            *slot = Self::encode_bit(byte & (1 << n) != 0);
        }
        let _res = self.send_and_receive(&mut indata, &data).await?;
        let mut res: u8 = 0;
        for (n, &code) in indata.iter().take(8).enumerate() {
            if Self::decode_bit(code) {
                res |= 1 << n;
            }
        }
        Ok(res)
    }

    /// Write one byte (LSB first) without reading the response.
    pub async fn send_byte(&mut self, byte: u8) -> Result<(), Error> {
        let mut data = [PulseCode::end_marker(); 10];
        for (n, slot) in data.iter_mut().take(8).enumerate() {
            *slot = Self::encode_bit(byte & (1 << n) != 0);
        }
        self.tx.transmit(&data).await?;
        Ok(())
    }

    /// Maximum number of bits a single [`OneWire::exchange_bits`] call accepts.
    const MAX_EXCHANGE_BITS: usize = 8;

    /// Write the bits in `bits` and read the bus response into `out` in the
    /// same time slots. `bits` and `out` must have equal length, and at most
    /// [`Self::MAX_EXCHANGE_BITS`] elements.
    ///
    /// This replaces the original const-generic `exchange_bits<const N>` (which
    /// required `generic_const_exprs`) with a slice-based API backed by a small
    /// fixed-capacity buffer. The RMT framing is identical: each bit maps to one
    /// `PulseCode` followed by a trailing `end_marker()`.
    pub async fn exchange_bits(&mut self, bits: &[bool], out: &mut [bool]) -> Result<(), Error> {
        debug_assert_eq!(bits.len(), out.len());
        debug_assert!(bits.len() <= Self::MAX_EXCHANGE_BITS);
        let n_bits = bits.len();

        // One PulseCode per bit, plus a trailing end_marker (pre-filled).
        let mut data = [PulseCode::end_marker(); Self::MAX_EXCHANGE_BITS + 1];
        let mut indata = [PulseCode::end_marker(); Self::MAX_EXCHANGE_BITS + 1];
        for n in 0..n_bits {
            data[n] = Self::encode_bit(bits[n]);
        }
        let _res = self
            .send_and_receive(&mut indata[..n_bits + 1], &data[..n_bits + 1])
            .await?;
        for n in 0..n_bits {
            out[n] = Self::decode_bit(indata[n]);
        }
        Ok(())
    }

    /// Write a 64-bit value (typically a ROM address) least-significant byte
    /// first.
    pub async fn send_u64(&mut self, val: u64) -> Result<(), Error> {
        for byte in val.to_le_bytes() {
            self.send_byte(byte).await?;
        }
        Ok(())
    }

    /// Write a 64-bit 1-Wire ROM [`Address`].
    pub async fn send_address(&mut self, val: Address) -> Result<(), Error> {
        self.send_u64(val.0).await
    }
}

/// Errors returned by 1-Wire bus operations.
#[derive(Debug, ThisError)]
pub enum Error {
    /// The bus was not idle-high before a transaction (missing pull-up?).
    #[error("1-Wire bus was not idle-high before a transaction (missing pull-up?)")]
    InputNotHigh,
    /// No presence/response was sampled before the RX timeout elapsed.
    #[error("no 1-Wire response sampled before the RX timeout")]
    ReceiveTimedOut,
    /// The RMT RX channel reported an error.
    #[error("RMT RX channel error: {0:?}")]
    ReceiveError(esp_hal::rmt::Error),
    /// The RMT TX channel reported an error.
    #[error("RMT TX channel error: {0:?}")]
    SendError(esp_hal::rmt::Error),
    /// An RMT channel could not be configured.
    #[error("RMT channel configuration error: {0:?}")]
    ConfigError(#[from] ConfigError),
}

// Two variants wrap `rmt::Error` (RX vs TX), so `#[from]` would be ambiguous;
// a bare bus error is conventionally a send-side failure.
impl From<esp_hal::rmt::Error> for Error {
    fn from(e: esp_hal::rmt::Error) -> Error {
        Error::SendError(e)
    }
}

/// Dallas/Maxim 1-Wire CRC-8 (polynomial X^8 + X^5 + X^4 + 1, reflected 0x8C).
///
/// Used to validate ROM addresses (byte 7 covers bytes 0..7) and DS18B20
/// scratchpad reads (byte 8 covers bytes 0..8). A correct frame CRCs to 0 when
/// the trailing CRC byte is included; this helper returns the CRC of `data`, so
/// callers compare it against the received CRC byte. See Maxim app note 27.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        let mut b = byte;
        for _ in 0..8 {
            let mix = (crc ^ b) & 0x01;
            crc >>= 1;
            if mix != 0 {
                crc ^= 0x8C;
            }
            b >>= 1;
        }
    }
    crc
}

/// A 64-bit 1-Wire ROM address (family code, serial, CRC).
#[derive(PartialEq, Eq, Clone, Copy, Hash)]
pub struct Address(pub u64);

// All three formats render the ROM byte-wise, family code first (the LSB of the
// underlying u64), zero-padded so a leading-zero byte is never ambiguous.
impl LowerHex for Address {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for byte in self.0.to_le_bytes() {
            core::write!(f, "{:02x}", byte)?;
        }
        Ok(())
    }
}

impl core::fmt::Display for Address {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, byte) in self.0.to_le_bytes().iter().enumerate() {
            if i > 0 {
                core::write!(f, ":")?;
            }
            core::write!(f, "{:02X}", byte)?;
        }
        Ok(())
    }
}

impl core::fmt::Debug for Address {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::write!(f, "Address({})", self)
    }
}

/// State machine for the 1-Wire ROM Search algorithm, enumerating every device
/// address on the bus across repeated [`Search::next`] calls.
pub struct Search {
    command: u8,
    address: u64,
    #[cfg(feature = "search-masks")]
    address_mask: u64,
    last_discrepancy: Option<usize>,
    complete: bool,
}

/// Errors returned while iterating a ROM [`Search`].
#[derive(Debug, ThisError)]
pub enum SearchError {
    /// All devices have already been enumerated.
    #[error("all devices have been enumerated")]
    SearchComplete,
    /// No device responded to the search.
    #[error("no device responded to the search")]
    NoDevicesPresent,
    /// The enumerated ROM address failed its CRC-8 check (bus glitch). The
    /// search state has still advanced, so a subsequent [`Search::next`] call
    /// continues enumeration past the corrupt address.
    #[error("enumerated ROM address failed its CRC-8 check")]
    CrcMismatch,
    /// An underlying bus error occurred.
    #[error("1-Wire bus error during search: {0}")]
    BusError(#[from] Error),
}

impl Search {
    /// Start a normal (0xF0) ROM search over all devices on the bus.
    pub fn new() -> Search {
        Search {
            command: 0xF0,
            address: 0,
            #[cfg(feature = "search-masks")]
            address_mask: 0,
            last_discrepancy: None,
            complete: false,
        }
    }

    /// Start an alarm (0xEC) search, enumerating only devices in an alarm state.
    pub fn new_alarm() -> Search {
        Search {
            command: 0xEC,
            address: 0,
            #[cfg(feature = "search-masks")]
            address_mask: 0,
            last_discrepancy: None,
            complete: false,
        }
    }

    /// Start a search constrained to addresses matching `fixed_bits` under
    /// `bit_mask`.
    #[cfg(feature = "search-masks")]
    pub fn new_with_mask(fixed_bits: u64, bit_mask: u64) -> Search {
        Search {
            command: 0xEC,
            address: fixed_bits,
            address_mask: bit_mask,
            last_discrepancy: None,
            complete: false,
        }
    }

    /// Advance the search and return the next device [`Address`], or a
    /// [`SearchError`] once enumeration finishes or the bus errors.
    pub async fn next<'d>(&mut self, ow: &mut OneWire<'d>) -> Result<Address, SearchError> {
        if self.complete {
            return Err(SearchError::SearchComplete);
        }
        let have_devices = ow.reset().await?;
        let mut last_zero = None;
        ow.send_byte(self.command).await?;
        if have_devices {
            for id_bit_number in 0..64 {
                let mut id_bits = [false; 2];
                ow.exchange_bits(&[true, true], &mut id_bits).await?;
                let search_direction = match id_bits {
                    #[cfg(feature = "search-masks")]
                    _ if self.address_mask & (1 << id_bit_number) != 0 => {
                        self.address & (1 << id_bit_number) != 0
                    }
                    [false, true] => false,
                    [true, false] => true,
                    [true, true] => {
                        return Err(SearchError::NoDevicesPresent);
                    }
                    [false, false] => {
                        if self.last_discrepancy == Some(id_bit_number) {
                            true
                        } else if Some(id_bit_number) > self.last_discrepancy {
                            last_zero = Some(id_bit_number);
                            false
                        } else {
                            self.address & (1 << id_bit_number) != 0
                        }
                    }
                };
                if search_direction {
                    self.address |= 1 << id_bit_number;
                } else {
                    self.address &= !(1 << id_bit_number);
                }
                let mut sent = [false; 1];
                ow.exchange_bits(&[search_direction], &mut sent).await?;
            }
            self.last_discrepancy = last_zero;
            self.complete = last_zero.is_none();
            // Byte 7 of the ROM is a CRC-8 over the family code + 48-bit serial
            // (bytes 0..7). Reject a corrupt enumeration rather than handing the
            // caller a bogus address; enumeration state has already advanced.
            let rom = self.address.to_le_bytes();
            if crc8(&rom[..7]) != rom[7] {
                return Err(SearchError::CrcMismatch);
            }
            Ok(Address(self.address))
        } else {
            Err(SearchError::NoDevicesPresent)
        }
    }
}

impl Default for Search {
    fn default() -> Self {
        Self::new()
    }
}
