// SPDX-License-Identifier: MIT OR Apache-2.0
//! SK6812 addressable-RGB LED-strip driver (M5GO Battery Bottom light bars).
//!
//! The M5GO/FIRE Battery Bottom carries **10 SK6812 3535 RGB LEDs** (two bars of
//! five) on a single one-wire data line. SK6812 uses the same NRZ bit encoding
//! as WS2812 — 24 bits per LED in **G,R,B** order, MSB first — so this is driven
//! by the RMT peripheral, one [`PulseCode`] per bit, like the 1-Wire driver.
//!
//! ## Pin (this is the subtle part across boards)
//!
//! The bottom's LED data line is wired to a fixed *physical* M-Bus pin (pin 23,
//! the classic `I2S_OUT` position). That physical pin maps to a different GPIO
//! per core, so pass the right one:
//!   - **Fire27 (ESP32):**   `GPIO15`  (M-Bus pin 23)
//!   - **CoreS3 (ESP32-S3):** `GPIO13`  (M-Bus pin 23)
//!
//! On **CoreS3** the bars are also unpowered until the M-Bus 5 V rail is enabled
//! via the AW9523 — call [`crate::driver::aw9523b::Aw9523bDriver::enable_bus_5v`]
//! first (see its guard notes). On the Fire that rail is always present.
//!
//! ## Timing
//!
//! RMT source clock 80 MHz, `clk_divider = 1` → 12.5 ns/tick. SK6812 nominal:
//! T0H 0.3 µs / T0L 0.9 µs, T1H 0.6 µs / T1L 0.6 µs, reset ≥ 80 µs low.
//!
//! Refs: SK6812 datasheet; <https://docs.m5stack.com/en/base/m5go_bottom>
use esp_hal::{
    Async,
    gpio::{AnyPin, Level},
    peripherals::RMT,
    rmt::{Channel, PulseCode, Rmt, Tx, TxChannelConfig, TxChannelCreator},
    time::Rate,
};
use thiserror_no_std::Error;

/// Max LEDs this driver will drive in one frame (M5GO bottom uses 10).
/// Sets the size of the per-frame pulse buffer; bump if you chain more.
pub const MAX_LEDS: usize = 16;

/// Pulse codes for `N` LEDs: 24 bits each, plus the reset and the end marker.
pub const fn codes_for(n: usize) -> usize {
    n * 24 + 2
}
/// 24 bits/LED + trailing reset code + end marker.
const MAX_CODES: usize = codes_for(MAX_LEDS);

// Bit timing in 12.5 ns ticks (80 MHz, divider 1).
const T0H: u16 = 24; // 0.30 µs
const T0L: u16 = 72; // 0.90 µs
const T1H: u16 = 48; // 0.60 µs
const T1L: u16 = 48; // 0.60 µs
const RESET_HALF: u16 = 4000; // 2 × 50 µs = 100 µs low latch

/// A single LED colour (8 bits per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const OFF: Rgb = Rgb { r: 0, g: 0, b: 0 };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

#[derive(Debug, Error)]
pub enum Sk6812Error {
    #[error("Failed to init RMT")]
    Rmt(#[from] esp_hal::rmt::Error),
    #[error("RMT config error")]
    Config,
    #[error("Too many LEDs (max {MAX_LEDS})")]
    TooManyLeds,
}

/// A whole frame for `leds` LEDs of one colour, built at COMPILE TIME.
///
/// For an indicator the colours are known when the firmware is built, so there
/// is nothing to generate at runtime:
///
/// ```ignore
/// const CODES: usize = codes_for(10);
/// static GREEN: [PulseCode; CODES] = uniform_frame(Rgb::new(0, 32, 0), 10);
/// leds.write_frame(&GREEN).await?;
/// ```
///
/// That puts the frame in `.rodata` and costs **no RAM**, which is the point:
/// the RMT wants a 32-bit code per bit, so ten LEDs are 968 B, and a runtime
/// frame has to survive the transmit `await` — landing in the caller's future
/// and so in `.bss`. On a fire27 that is the region with ~1.4 KiB of total
/// slack, and its link assert rejects it.
///
/// `CODES` must be at least [`codes_for`]`(leds)`. Any surplus stays an end
/// marker, which the RMT stops at.
pub const fn uniform_frame<const CODES: usize>(color: Rgb, leds: usize) -> [PulseCode; CODES] {
    assert!(
        CODES >= codes_for(leds),
        "frame too small for that many LEDs"
    );
    let one = PulseCode::new(Level::High, T1H, Level::Low, T1L);
    let zero = PulseCode::new(Level::High, T0H, Level::Low, T0L);
    let mut frame = [PulseCode::end_marker(); CODES];
    let bytes = [color.g, color.r, color.b]; // SK6812 wire order, MSB first
    let mut i = 0;
    let mut led = 0;
    while led < leds {
        let mut b = 0;
        while b < 3 {
            let mut bit = 0;
            while bit < 8 {
                frame[i] = if bytes[b] & (0x80 >> bit) != 0 {
                    one
                } else {
                    zero
                };
                i += 1;
                bit += 1;
            }
            b += 1;
        }
        led += 1;
    }
    // Reset/latch, then the end marker the RMT requires.
    frame[i] = PulseCode::new(Level::Low, RESET_HALF, Level::Low, RESET_HALF);
    frame
}

/// The driver at its default size, for callers that do not care.
///
/// A const parameter's default does not take part in inference, so
/// `Sk6812Driver::new(..)` on its own cannot be resolved — use this alias, or
/// name a size with `Sk6812Driver::<{ codes_for(10) }>`.
pub type Sk6812 = Sk6812Driver<MAX_CODES>;

/// `CODES` sizes the frame buffer the caller lends: pass [`codes_for`] with
/// the strip length.
///
/// The buffer is lent, `'static`, rather than built in `write`: it lives across
/// the transmit `await`, so in `write` it sat in the caller's future, and on
/// its stack: 24 codes of 4 bytes per LED, 1.5 KiB for the default 16.
///
/// ```ignore
/// static FRAME: StaticCell<[PulseCode; codes_for(10)]> = StaticCell::new();
/// let frame = FRAME.init([PulseCode::end_marker(); codes_for(10)]);
/// let leds = Sk6812Driver::new(rmt, pin, frame)?;
/// ```
///
/// It is the code count rather than the LED count because
/// `generic_const_exprs` is unstable, so the buffer length cannot be computed
/// from a generic.
pub struct Sk6812Driver<const CODES: usize = MAX_CODES> {
    channel: Channel<'static, Async, Tx>,
    frame: &'static mut [PulseCode; CODES],
}

impl<const CODES: usize> Sk6812Driver<CODES> {
    /// Claim the WHOLE RMT peripheral (TX channel 0) and drive `pin` as the LED
    /// data line.
    ///
    /// Convenience for an app that uses RMT for nothing else. If it also reads
    /// DS18B20 sensors, use [`Self::with_channel`] and
    /// [`crate::driver::ds18b20::Ds18b20Driver::with_channels`] with channels
    /// from [`crate::board::rmt::RmtChannels`].
    pub fn new(
        rmt: RMT<'static>,
        pin: AnyPin<'static>,
        frame: &'static mut [PulseCode; CODES],
    ) -> Result<Self, Sk6812Error> {
        let rmt = Rmt::new(rmt, Rate::from_mhz(80))
            .map_err(|_| Sk6812Error::Config)?
            .into_async();
        Self::with_channel(rmt.channel0, pin, crate::board::rmt::ALL_TX_BLOCKS, frame)
    }

    /// Drive `pin` as the LED data line using the given RMT TX channel, which
    /// claims `blocks` of channel RAM from that channel upwards.
    ///
    /// Leaves the rest of the peripheral free — which is the whole point: the
    /// 1-Wire driver needs a TX and an RX channel of its own, and both drivers
    /// used to take the peripheral by value, so a board could have temperature
    /// sensing or light bars but not both.
    ///
    /// `blocks` decides whether a frame transmits straight out of channel RAM
    /// or is refilled by the CPU mid-stream, which is a visible correctness
    /// matter rather than a tuning knob — [`crate::board::rmt::LED_BLOCKS`] is
    /// the board's answer, and its module docs carry the reasoning. The claim
    /// must not reach another channel in use, or `configure_tx` rejects it.
    pub fn with_channel(
        tx: impl TxChannelCreator<'static, Async>,
        pin: AnyPin<'static>,
        blocks: u8,
        frame: &'static mut [PulseCode; CODES],
    ) -> Result<Self, Sk6812Error> {
        let channel = tx
            .configure_tx(
                &TxChannelConfig::default()
                    .with_clk_divider(1)
                    .with_idle_output(true)
                    .with_idle_output_level(Level::Low)
                    .with_memsize(blocks),
            )
            .map_err(|_| Sk6812Error::Config)?
            .with_pin(pin);
        Ok(Self { channel, frame })
    }

    /// Push a frame of colours to the strip (LED 0 first), built in the lent
    /// frame buffer. Holds the line low afterwards to latch. Errors if the frame
    /// needs more than `CODES` pulse codes, i.e. more LEDs than this instance
    /// was sized for.
    pub async fn write(&mut self, colors: &[Rgb]) -> Result<(), Sk6812Error> {
        let one = PulseCode::new(Level::High, T1H, Level::Low, T1L);
        let zero = PulseCode::new(Level::High, T0H, Level::Low, T0L);
        // SK6812 wire order is G, R, B, MSB first.
        let bits = colors
            .iter()
            .flat_map(|c| [c.g, c.r, c.b])
            .flat_map(|byte| {
                (0..8).map(move |bit| if byte & (0x80 >> bit) != 0 { one } else { zero })
            });
        // Trailing low pulse → reset/latch (≥ 80 µs), then the required end
        // marker (RMT errors with `EndMarkerMissing` without a final zero-length
        // code; the marker idles the line low, holding the latch).
        let latch = PulseCode::new(Level::Low, RESET_HALF, Level::Low, RESET_HALF);
        let codes = bits.chain([latch, PulseCode::end_marker()]);
        let frame = self
            .frame
            .get_mut(..codes_for(colors.len()))
            .ok_or(Sk6812Error::TooManyLeds)?;
        for (slot, code) in frame.iter_mut().zip(codes) {
            *slot = code;
        }
        self.channel.transmit(frame).await?;
        Ok(())
    }

    /// Transmit a frame built elsewhere — typically a `const` one from
    /// [`uniform_frame`], living in flash.
    ///
    /// The only path that needs no frame storage in RAM.
    pub async fn write_frame(&mut self, frame: &[PulseCode]) -> Result<(), Sk6812Error> {
        self.channel.transmit(frame).await?;
        Ok(())
    }

    /// Convenience: set every LED in a strip of `len` to the same colour.
    pub async fn fill(&mut self, color: Rgb, len: usize) -> Result<(), Sk6812Error> {
        let len = len.min(MAX_LEDS);
        let mut frame: heapless::Vec<Rgb, MAX_LEDS> = heapless::Vec::new();
        // `write` rejects a frame longer than `CODES` allows, so a strip
        // sized for ten LEDs cannot be asked to light sixteen.
        for _ in 0..len {
            let _ = frame.push(color);
        }
        self.write(&frame).await
    }
}
