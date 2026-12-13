// SPDX-License-Identifier: MIT OR Apache-2.0
//! Board-level bring-up: pin wiring ([`cores3::Board`]/[`fire27::Board`]),
//! display + SD shared-bus sequences ([`spi2`], [`display`]), and bring-up
//! orchestration across drivers.

#[cfg(feature = "cores3")]
pub mod cores3;
#[cfg(feature = "cores3")]
pub use cores3::usb_powered;
/// What [`usb_powered`] fails with on this board: its PMIC's error.
#[cfg(feature = "cores3")]
pub type PmicError = crate::driver::axp2101::Axp2101Error;
#[cfg(feature = "display")]
pub mod display;
#[cfg(feature = "fire27")]
pub mod fire27;
#[cfg(feature = "fire27")]
pub use fire27::usb_powered;
/// What [`usb_powered`] fails with on this board: its PMIC's error.
#[cfg(feature = "fire27")]
pub type PmicError = crate::driver::ip5306::Ip5306Error;
#[cfg(any(feature = "cores3", feature = "fire27"))]
pub mod rmt;
pub mod spi2;

use esp_hal::{
    peripherals::{
        ADC1, AES, CPU_CTRL, FLASH, FROM_CPU_INTR2, FROM_CPU_INTR3, LPWR, Peripherals, RNG, RSA,
        RTC_TIMER, SHA,
    },
    timer::AnyTimer,
};

/// On-board display resolution — a *board fact*, independent of the `display`
/// driver feature, defined exactly once per target here. Every subsystem that
/// needs it (the [`display`] panel builder, [`crate::io::input_caps`]) reads
/// these rather than re-stating the numbers.
#[cfg(feature = "cores3")]
pub const SCREEN_W: u16 = 320;
#[cfg(feature = "cores3")]
pub const SCREEN_H: u16 = 240;
#[cfg(feature = "fire27")]
pub const SCREEN_W: u16 = 320;
#[cfg(feature = "fire27")]
pub const SCREEN_H: u16 = 240;

/// Initialise esp-hal at max CPU clock and, on the CoreS3, set up the PMIC's
/// power path (DCDC1 at 3.1 V). The rest of bring-up is the chip's and the
/// application's: the flash raised to QIO (`esp32_platform::flash::raise_to_qio`,
/// CoreS3), the heap, and the main stack painted before this
/// (`esp32_platform::stack::paint_main_stack`).
pub fn init() -> Peripherals {
    #[cfg_attr(not(feature = "cores3"), allow(unused_mut))]
    let mut p =
        esp_hal::init(esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max()));
    #[cfg(feature = "cores3")]
    cores3::configure_power_path_borrowed(
        p.I2C0.reborrow(),
        p.GPIO12.reborrow(),
        p.GPIO11.reborrow(),
    );
    p
}

/// Chip-level (board-independent) system resources: executor timers, software
/// interrupts, the second core, and the RTC domain (e.g. the production RWDT,
/// `esp32_platform::watchdog`).
pub struct SystemResources<'a> {
    pub sw_int: SoftwareInterrupts<'a>,
    pub timer0_0: AnyTimer<'a>,
    pub timer0_1: AnyTimer<'a>,
    pub timer1_0: AnyTimer<'a>,
    pub timer1_1: AnyTimer<'a>,
    pub cpu_ctrl: CPU_CTRL<'a>,
    /// RTC peripheral — RTC domain registers (reset reason, RTC-fast memory).
    pub lpwr: LPWR<'a>,
    /// Internal SPI flash — what `esp_hal::flash::Flash::new` takes, so a
    /// consumer can persist settings in its own partition.
    ///
    /// Handed out rather than kept because the BSP has no opinion about what
    /// belongs in flash. Note the cost that comes with it: on a dual-core part
    /// an erase requires the other core to stop fetching from flash, so a write
    /// parks it for tens of milliseconds. That is the caller's problem to
    /// schedule, and it is why this is a peripheral rather than a convenience
    /// method.
    pub flash: FLASH<'a>,
    /// AES accelerator — one 16-byte block per `encrypt`/`decrypt` call.
    ///
    /// No board wiring, handed out like [`Self::flash`]: a consumer that
    /// decrypts on a hot path wants it instead of a software cipher, which on
    /// xtensa is kilobytes of code plus a key schedule per message.
    pub aes: AES<'a>,
    /// RSA accelerator: big-number modular multiplication, e.g. a P-256 field
    /// multiplier. Handed out like [`Self::aes`].
    pub rsa: RSA<'a>,
    /// SHA accelerator. Handed out like [`Self::aes`].
    pub sha: SHA<'a>,
    /// The TRNG's peripherals, as `esp_hal::rng::TrngSource::new` takes them.
    pub trng: TrngResources<'a>,
    /// RTC timer singleton — what `Rtc::new` takes as of esp-hal 1.2, which
    /// split it out of `LPWR`. Handed out separately because the two are now
    /// distinct peripherals: a consumer arming the production RWDT
    /// (`esp32_platform::watchdog`) needs THIS, while `lpwr` still covers the
    /// RTC-domain registers. Before 1.2 `Rtc::new(lpwr)` covered both, so a
    /// board that only exposed `lpwr` silently stopped being able to build an
    /// `Rtc` at all.
    pub rtc_timer: RTC_TIMER<'a>,
}

/// The RNG and the ADC whose noise seeds it: the BSP draws no random numbers,
/// so the application's TRNG takes both.
pub struct TrngResources<'a> {
    pub rng: RNG<'a>,
    pub adc1: ADC1<'a>,
}

/// The chip's two `FROM_CPU_INTRn` singletons the HAL leaves to applications,
/// grouped so [`SystemResources`] stays a list of subsystems rather than a flat
/// pile of peripherals. esp-hal reserves `FROM_CPU_INTR0` and `FROM_CPU_INTR1`
/// for task switching and inter-core calls.
///
/// `InterruptExecutor::new` (hence `esp32_platform::app_core::run_app_core`) takes either.
pub struct SoftwareInterrupts<'a> {
    pub intr2: FROM_CPU_INTR2<'a>,
    pub intr3: FROM_CPU_INTR3<'a>,
}
