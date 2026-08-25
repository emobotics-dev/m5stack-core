// SPDX-License-Identifier: MIT OR Apache-2.0
//! ILI9342C panel bring-up shared by both boards (feature `display`).
//!
//! The M5Stack Fire27 and CoreS3 use the same 320x240 ILI9342C panel with the
//! same controller options (inverted colors, BGR order); only the reset wiring
//! differs — Fire27 has a GPIO reset pin, the CoreS3 panel is reset via the
//! AW9523B expander (see [`super::cores3::power_display_reset`]) and
//! falls back to lcd-async's SPI `SoftReset` ([`NoResetPin`]), which is
//! harmless after the hardware pulse.
//!
//! Generic over the [`Interface`]: works with a plain shared `Spi` bus device
//! (the examples) as well as a descriptor-backed `SpiDmaBus` device
//! ([`super::spi2`]).
//!
//! The panel is driven through [`M5Ili9342cRgb565`] rather than lcd-async's
//! stock model, because the stock init leaves the gamma and power registers on
//! their power-on defaults — see that type for what that costs on glass.
//!
//! # Writing an app against this panel
//!
//! Nothing is required of the caller for correct tone response: every route
//! that produces a panel — [`init_ili9342c`], [`init_ili9342c_with_reset`], and
//! both [`super::spi2`] paths on both boards — runs the same init, so a display
//! obtained from this crate already has gamma programmed.
//!
//! What the init cannot do for you:
//!
//! - **A neutral grey needs `r == b` and `g == 2 * r`.** Green has one more bit
//!   than red and blue in RGB565, so equal channel numbers are not neutral.
//!   Converting an 8-bit token by truncation (`>>3`, `>>2`) breaks that
//!   relation; at the dark end one LSB is a large relative step, so a value
//!   meant as neutral can land with a visible cast.
//! - **32 neutral steps is the RGB565 ceiling, not a gamma limit.** The panel is
//!   262K-colour — 6 bits per channel, 64 neutral steps — and this crate drives
//!   it at 5-6-5. Reaching the rest needs an 18-bit pipeline
//!   (`lcd_async::models::ILI9342CRgb666`), which is a change here rather than
//!   in an app.
//! - **Do not software-reset the panel after bring-up.** Gamma lives in
//!   controller registers, and `SWRESET` restores the power-on curve — silently
//!   undoing this. Sleep and wake are safe: they send only `SLPIN`/`SLPOUT`.
//!
//! `examples/greyscale.rs` renders all 32 neutral greys as a labelled
//! checkerboard for judging a panel by eye.

use core::convert::Infallible;

use embedded_graphics_core::pixelcolor::Rgb565;
use embedded_hal::digital::OutputPin;
use embedded_hal_async::delay::DelayNs;
use lcd_async::{
    Builder, Display, InitError, NoResetPin,
    dcs::{InterfaceExt, SetAddressMode},
    interface::Interface,
    models::{ILI9342CRgb565, Model, ModelInitError},
    options::{ColorInversion, ColorOrder, ModelOptions},
};

/// Panel resolution — the single per-target source in [`super`] (a board fact,
/// not display-driver-specific); re-exported here for the display API.
pub use super::{SCREEN_H, SCREEN_W};

/// The gamma and power registers, byte-for-byte from M5GFX's
/// `Panel_ILI9342::getInitCommands()` — the sequence M5Stack's own firmware
/// programs into this panel.
///
/// Only the registers lcd-async leaves untouched are here. M5GFX additionally
/// sends `0xB0` (RGB interface signal control), `0xF6` (interface control) and
/// `0xB6` (display function control); those are deliberately omitted, because
/// lcd-async has already configured the pixel path and scan setup by the time
/// this runs and re-stating them risks contradicting it. `0xF6`'s payload is
/// the reset default in any case.
const GAMMA_AND_POWER: &[(u8, &[u8])] = &[
    // Undocumented vendor unlock. The datasheet does not list 0xC8 at all, and
    // the writes below are ignored until it has been sent — which is why M5GFX
    // opens with it.
    (0xC8, &[0xFF, 0x93, 0x42]),
    (0xC0, &[0x12, 0x12]), // Power Control 1 — GVDD
    (0xC1, &[0x03]),       // Power Control 2 — step-up factor
    (0xC5, &[0xF2]),       // VCOM Control 1
    (
        0xE0,
        &[
            0x00, 0x0C, 0x11, 0x04, 0x11, 0x08, 0x37, 0x89, 0x4C, 0x06, 0x0C, 0x0A, 0x2E, 0x34,
            0x0F,
        ],
    ), // Positive Gamma Correction
    (
        0xE1,
        &[
            0x00, 0x0B, 0x11, 0x05, 0x13, 0x09, 0x33, 0x67, 0x48, 0x07, 0x0E, 0x0B, 0x2E, 0x33,
            0x0F,
        ],
    ), // Negative Gamma Correction
];

/// The ILI9342C driven the way M5Stack drives it: lcd-async's init sequence,
/// then the gamma and power registers that sequence never programs.
///
/// lcd-async sends MADCTL, inversion, COLMOD, NORON, SLPOUT and DISPON and
/// stops, so the controller keeps its power-on gamma curve. Measured on a
/// Fire27, that lifts the dark end by roughly 8x — a framebuffer `(8, 8, 8)`
/// reads as mid-grey instead of near-black, which makes the dark half of a
/// palette unusable as designed (#97).
///
/// This delegates to the stock model rather than reimplementing it, so
/// upstream stays authoritative for reset and the sleep-out timing that the
/// datasheet pins to specific delays; only the missing writes are ours.
///
/// One deviation from M5GFX worth knowing: it programs these registers
/// *before* sleep-out, whereas delegating necessarily programs them after the
/// panel is already awake and on.
pub struct M5Ili9342cRgb565(ILI9342CRgb565);

impl Model for M5Ili9342cRgb565 {
    type ColorFormat = Rgb565;
    const FRAMEBUFFER_SIZE: (u16, u16) = ILI9342CRgb565::FRAMEBUFFER_SIZE;

    async fn init<DELAY, DI>(
        &mut self,
        di: &mut DI,
        delay: &mut DELAY,
        options: &ModelOptions,
    ) -> Result<SetAddressMode, ModelInitError<DI::Error>>
    where
        DELAY: DelayNs,
        DI: Interface,
    {
        let madctl = self.0.init(di, delay, options).await?;
        for (cmd, data) in GAMMA_AND_POWER {
            di.write_raw(*cmd, data).await?;
        }
        Ok(madctl)
    }
}

/// The configured panel type: ILI9342C in RGB565 over `DI`.
pub type Ili9342c<DI, RST = NoResetPin> = Display<DI, M5Ili9342cRgb565, RST>;

fn builder<DI: Interface>(di: DI) -> Builder<DI, M5Ili9342cRgb565, NoResetPin> {
    Builder::new(M5Ili9342cRgb565(ILI9342CRgb565), di)
        .invert_colors(ColorInversion::Inverted)
        .color_order(ColorOrder::Bgr)
        .display_size(SCREEN_W, SCREEN_H)
}

/// Initialise the panel without a reset pin (CoreS3). The hardware reset must
/// have been pulsed beforehand (AW9523B `LCD_RST`); init falls back to a SPI
/// `SoftReset` command.
pub async fn init_ili9342c<DI: Interface>(
    di: DI,
) -> Result<Ili9342c<DI>, InitError<DI::Error, Infallible>> {
    let mut delay = embassy_time::Delay;
    builder(di).init(&mut delay).await
}

/// Initialise the panel with a hardware reset pin (Fire27, RST=GPIO33).
pub async fn init_ili9342c_with_reset<DI: Interface, RST: OutputPin>(
    di: DI,
    rst: RST,
) -> Result<Ili9342c<DI, RST>, InitError<DI::Error, RST::Error>> {
    let mut delay = embassy_time::Delay;
    builder(di).reset_pin(rst).init(&mut delay).await
}
