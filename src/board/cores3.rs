// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5Stack CoreS3 board-level bring-up sequences and pin wiring.
//!
//! # Internal I²C bus (`I2C_SYS`)
//!
//! One shared bus on **GPIO12 (SDA) / GPIO11 (SCL)** carries seven devices; the
//! BSP drives the first three, the rest are listed for completeness:
//!
//! | Device   | Addr | Role                        | BSP driver          |
//! |----------|------|-----------------------------|---------------------|
//! | AXP2101  | 0x34 | PMIC / power rails / battery | [`Axp2101Driver`]   |
//! | AW9523B  | 0x58 | IO expander (LCD/touch reset)| [`Aw9523bDriver`]   |
//! | FT6336U  | 0x38 | capacitive touch            | `driver::ft6336u`   |
//! | BMI270   | 0x69 | 6-axis IMU                  | —                   |
//! | BM8563   | 0x51 | RTC                         | —                   |
//! | ES7210   | 0x40 | audio ADC (mic)             | —                   |
//! | AW88298  | 0x36 | speaker amp                 | —                   |
//!
//! # AXP2101 power rails (from `Sch_M5_CoreS3_v1.0`)
//!
//! | AXP2101 out | Net           | Spec        | Powers                                  |
//! |-------------|---------------|-------------|-----------------------------------------|
//! | DCDC1       | `VDD_3V3`     | 3.1 V / 2 A | **Core VDD** — ESP32-S3, **AW9523B**, **FT6336U touch**, LCD logic |
//! | DCDC3       | `VCC_3V3`     | 3.3 V / 2 A | Peripherals VDD                         |
//! | DLDO1       | `VCC_BL`      | 3.3 V       | LCD **backlight** (see [`BACKLIGHT_MV`]) |
//! | ALDO1       | `VDD_1V8`     | 1.8 V/300 mA| AW88298 PA DVDD                         |
//! | ALDO2       | `VDDA_3V3`    | 3.3 V/300 mA| ES7210 codec VDDP                       |
//! | ALDO3       | `VDDCAM_3V3`  | 3.3 V/300 mA| camera / codec VDDA                     |
//! | ALDO4       | `VDD_3V3_SD`  | 3.3 V/300 mA| microSD card VDD                        |
//! | BLDO1       | `AVDD`        | 2.8 V/300 mA| sensor VDDA                             |
//! | BLDO2       | `DVDD`        | 1.2 V/300 mA| sensor VDD                              |
//!
//! **Reset gating (important):** the **AW9523B `RSTN` is wired to `AXP_PG`**
//! (AXP2101 power-good) and has an internal ~100 kΩ pull-*low* — so the expander
//! is held in reset until the AXP asserts power-good. It in turn drives
//! `LCD_RST` / `TOUCH_RST`, so panel + touch bring-up all chain off it. See
//! [`power_display_reset`] for the cold-boot readiness handling.

use embedded_hal::digital::{ErrorType, OutputPin};
use esp_hal::{
    Blocking,
    dma::AhbGdmaChannel,
    gpio::AnyPin,
    i2c::master::{BusTimeout, Config as I2cConfig, I2c, SoftwareTimeout},
    peripherals::{BT, GPIO11, GPIO12, I2C0, PCNT0_UNIT1, Peripherals, RMT, USB_DEVICE, WIFI},
    spi::master::AnySpi,
    time::Rate,
    timer::{AnyTimer, timg::TimerGroup},
};

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use static_cell::StaticCell;

use crate::board::spi2::Spi2Resources;
use crate::board::{SoftwareInterrupts, SystemResources, TrngResources};
use crate::driver::aw9523b::{Aw9523bDriver, Aw9523bError, Aw9523bResources};
use crate::driver::axp2101::{
    Axp2101Driver, Axp2101Error, InputCurrentLimit, PowerReasons,
    configure_cores3_power_path_blocking,
};
use crate::io::pmic::{InputLimit, InputLimitPolicy};
use crate::io::shared_i2c::SharedI2cBus;

/// AXP2101 PMIC I2C address on CoreS3.
const AXP2101_ADDR: u8 = 0x34;

/// The power path, DCDC1 at 3.1 V first among it: at the PMIC's power-on 3.3 V, its
/// over-voltage cut has switched idle CoreS3s off. [`crate::board::init`] runs it; an image
/// that skips `init` and [`Board::split`] calls this first and [`SysI2c::start`]s the bus it
/// returns, so its CoreS3 gets the input limit too.
#[must_use = "start the bus, or the VBUS input limit never runs"]
pub fn configure_power_path(
    i2c0: I2C0<'static>,
    sda: GPIO12<'static>,
    scl: GPIO11<'static>,
) -> SysI2c {
    let mut bus = SysI2c::new(i2c0, sda, scl);
    set_power_path(&mut bus.0);
    bus
}

/// [`configure_power_path`] on a borrowed bus, for [`crate::board::init`].
pub(crate) fn configure_power_path_borrowed(i2c0: I2C0<'_>, sda: GPIO12<'_>, scl: GPIO11<'_>) {
    set_power_path(&mut sys_i2c(i2c0, sda, scl));
}

fn set_power_path(i2c: &mut I2c<'_, Blocking>) {
    if let Err(e) = configure_cores3_power_path_blocking(i2c, AXP2101_ADDR) {
        log::error!("AXP2101 power-path setup failed: {:?}", e);
    }
}

fn sys_i2c<'d>(i2c0: I2C0<'d>, sda: GPIO12<'d>, scl: GPIO11<'d>) -> I2c<'d, Blocking> {
    I2c::new(
        i2c0,
        I2cConfig::default()
            .with_frequency(Rate::from_khz(400))
            // 1 ms: the PPS holds SCL 100-200 us for a read (see fire27).
            .with_timeout(BusTimeout::BusCycles(400))
            // Bound async transactions: without a software timeout the
            // deadline is None, so a stuck/NACKing transaction loops
            // forever in esp-hal's `check_all_commands_done` yield_now
            // spin. On an InterruptExecutor that spin pins the core,
            // masking the very completion IRQ that would end it — the
            // whole executor wedges (HIL-proven on S3, 2026-06-02). A
            // finite deadline makes a stuck op return Err instead.
            .with_software_timeout(SoftwareTimeout::Transaction(
                esp_hal::time::Duration::from_millis(25),
            )),
    )
    .expect("I2C0 init failed")
    .with_sda(sda)
    .with_scl(scl)
}

/// The internal I2C bus, blocking, until [`SysI2c::start`] shares it. Starting
/// it is the only way to it, so no image uses the bus without the input-limit
/// task beside it.
pub struct SysI2c(I2c<'static, Blocking>);

impl SysI2c {
    fn new(i2c0: I2C0<'static>, sda: GPIO12<'static>, scl: GPIO11<'static>) -> Self {
        Self(sys_i2c(i2c0, sda, scl))
    }

    /// Share the bus, async on this core, and start the PMIC's VBUS input-limit
    /// task on this core's executor: once a second it sets the limit the cell's
    /// state asks for ([`InputLimitPolicy`]) and logs each change as
    /// `PMIC: VBUS input limit`. Call it on the core that is to own the bus's
    /// interrupt, with a spawner of that core's executor.
    pub fn start(self, spawner: Spawner) -> &'static SharedI2cBus {
        static BUS: StaticCell<SharedI2cBus> = StaticCell::new();
        let bus: &'static SharedI2cBus = BUS.init(SharedI2cBus::new(self.0.into_async()));
        spawner.spawn(follow_charge_task(bus).expect("one SysI2c, so one spawn"));
        bus
    }
}

/// How often the input-limit task reads the cell's state.
const CHARGE_POLL: Duration = Duration::from_secs(1);

#[embassy_executor::task]
async fn follow_charge_task(i2c: &'static SharedI2cBus) -> ! {
    follow_charge(i2c).await
}

/// Set the VBUS input limit the cell's state asks for, once per [`CHARGE_POLL`].
async fn follow_charge(i2c: &'static SharedI2cBus) -> ! {
    let mut pmic = Axp2101Driver::new(i2c, AXP2101_ADDR);
    if let Err(e) = pmic.enable_battery_adc().await {
        log::warn!("PMIC: battery ADC not enabled: {:?}", e);
    }
    let mut policy = InputLimitPolicy::new();
    loop {
        match charge_state(&mut pmic).await {
            Ok((done, mv)) => {
                if let Some(limit) = policy.next(done, mv) {
                    let ma = limit.milliamps();
                    match pmic.set_input_current_limit(register_limit(limit)).await {
                        Ok(()) => {
                            policy.applied(limit);
                            log::info!(
                                "PMIC: VBUS input limit {} mA (charge done {}, batt {} mV)",
                                ma,
                                done,
                                mv
                            );
                        }
                        Err(e) => log::warn!("PMIC: VBUS input limit {} mA not set: {:?}", ma, e),
                    }
                }
            }
            Err(e) => log::warn!("PMIC: charge state not read: {:?}", e),
        }
        Timer::after(CHARGE_POLL).await;
    }
}

async fn charge_state(pmic: &mut Axp2101Driver) -> Result<(bool, u16), Axp2101Error> {
    Ok((pmic.charge_done().await?, pmic.battery_voltage_mv().await?))
}

const fn register_limit(limit: InputLimit) -> InputCurrentLimit {
    match limit {
        InputLimit::CellSupplies => InputCurrentLimit::Ma100,
        InputLimit::UsbSupplies => InputCurrentLimit::Ma1500,
    }
}

/// Display backlight rail: AXP2101 DLDO1 @ 3.3 V.
const BACKLIGHT_MV: u16 = 3300;

/// AW9523B post-power-on I²C-ready time — the datasheet's "minimal wait time for
/// I2C communication is 5 ms".
const AW9523B_POR_MS: u64 = 5;
/// Deterministic settle before the first AW9523B access: 200% of the POR time.
/// On CoreS3 the expander's `RSTN` has an internal ~100 kΩ pull-*low* and is
/// wired to `AXP_PG` (AXP2101 power-good), so it is held in reset until the AXP
/// asserts power-good; at cold power-on `VDD_3V3` is already up (it powers the
/// running ESP32) but `AXP_PG` may lag, leaving the expander briefly in reset.
/// Waiting first — rather than poking the bus and retrying — avoids the premature
/// `AcknowledgeCheckFailed(Address)`, each of which fires one chip-wide I2C clock
/// reset.
const AW9523B_SETTLE_MS: u64 = 2 * AW9523B_POR_MS;
/// Fallback if the expander is still not ready after the settle. This should not
/// happen in normal operation, so each attempt logs a warning; bounded, with a
/// final failure logged as an error (best-effort — bring-up continues).
const AW9523B_FALLBACK_TRIES: u32 = 5;
const AW9523B_FALLBACK_DELAY_MS: u64 = 5;

/// Fault-injection predicate for the `test-fault-inject` feature: reports the
/// AW9523B "not ready" for the first `M5_TEST_AW_NACK` post-settle attempts (a
/// build-time env var), so the cold-boot fallback retry can be regression-tested
/// on the bench without a real power cycle. Absent from production builds.
#[cfg(feature = "test-fault-inject")]
fn aw_fault_inject_active(tries: u32) -> bool {
    match option_env!("M5_TEST_AW_NACK") {
        Some(s) => tries < s.parse::<u32>().unwrap_or(0),
        None => false,
    }
}

/// Power + display bring-up over the shared I2C bus: AW9523B IO-expander
/// (`LCD_RST` + touch reset).
///
/// **The panel comes up dark.** Lighting it is [`set_backlight`], and it is the
/// caller's call because only the caller knows when the panel holds something
/// worth showing: the ILI9342C keeps its own framebuffer across a CPU reset, so
/// a backlight switched on here — before the display is even initialised —
/// re-lights the *previous* boot's last frame for as long as bring-up takes.
/// Callers that do not care can switch it on immediately after this returns.
///
/// A [`AW9523B_SETTLE_MS`] wait precedes the first AW9523B access so the expander
/// is out of reset (its `RSTN` follows `AXP_PG`) before we touch the bus — this
/// removes the intermittent cold-boot `AcknowledgeCheckFailed(Address)` that
/// otherwise fired one chip-wide I2C clock reset at every power-on. A bounded
/// warn-on-failure retry backs it up in case the settle was not enough.
///
/// Best-effort — each sub-step logs and continues on error, so a flaky chip
/// can't block the display/control loop from coming up. Caller-driven so the
/// caller owns the *when* and the *which core*: this MUST run on the core that
/// owns the I2C IRQ (APP core on the regulator — see its `irq-core-binding`
/// doc), and the caller signals display-readiness after it returns
/// (`LCD_RST` must precede display init).
pub async fn power_display_reset(i2c: &'static SharedI2cBus) {
    let mut aw = Aw9523bDriver::new(Aw9523bResources { i2c });
    // Deterministic settle for the cold-boot reset-release window (RSTN = AXP_PG)
    // before the first bus access — see AW9523B_SETTLE_MS.
    Timer::after(Duration::from_millis(AW9523B_SETTLE_MS)).await;
    let mut tries = 0u32;
    loop {
        // Test hook (feature `test-fault-inject`, absent in production builds):
        // simulate the AW9523B still being not-ready for the first
        // `M5_TEST_AW_NACK` post-settle attempts, so the fallback retry is
        // exercisable on the bench without a power cycle (which the rig can't do).
        #[cfg(feature = "test-fault-inject")]
        if aw_fault_inject_active(tries) {
            tries += 1;
            if tries > AW9523B_FALLBACK_TRIES {
                log::error!(
                    "AW9523B not ready (fault-inject) after {} retries",
                    AW9523B_FALLBACK_TRIES
                );
                break;
            }
            log::warn!(
                "[test-fault-inject] AW9523B not-ready simulated; retry {}/{}",
                tries,
                AW9523B_FALLBACK_TRIES
            );
            Timer::after(Duration::from_millis(AW9523B_FALLBACK_DELAY_MS)).await;
            continue;
        }
        match aw.init().await {
            Ok(()) => {
                if tries > 0 {
                    log::info!("AW9523B ready after settle + {} retries", tries);
                }
                break;
            }
            Err(e) => {
                tries += 1;
                if tries > AW9523B_FALLBACK_TRIES {
                    log::error!(
                        "AW9523B not ready after {} ms settle + {} retries: {:?}",
                        AW9523B_SETTLE_MS,
                        AW9523B_FALLBACK_TRIES,
                        e
                    );
                    break;
                }
                log::warn!(
                    "AW9523B not ready after settle; retry {}/{}: {:?}",
                    tries,
                    AW9523B_FALLBACK_TRIES,
                    e
                );
                Timer::after(Duration::from_millis(AW9523B_FALLBACK_DELAY_MS)).await;
            }
        }
    }
    if let Err(e) = Axp2101Driver::new(i2c, AXP2101_ADDR)
        .configure_cores3_power_path()
        .await
    {
        log::error!("AXP2101 power-path setup failed: {:?}", e);
    }
    if let Err(e) = aw.lcd_rst_pulse().await {
        log::error!("AW9523B LCD RST failed: {:?}", e);
    }
    if let Err(e) = aw.touch_rst_pulse().await {
        log::error!("AW9523B TOUCH RST failed: {:?}", e);
    }
}

/// Drop every rail via the AXP2101. The board stays down until the power key
/// is pressed, which reaches the PMIC's PWRON directly.
///
/// The counterpart to [`power_display_reset`], and subject to the same rule:
/// run it on the core that owns the I2C IRQ (APP core on the regulator).
///
/// Unlike the bring-up this is **not** best-effort — it returns the error
/// instead of logging it, because a caller whose power-off failed is still
/// running and has to say so. On success it does not return at all.
///
/// The rails come back on their own while VBUS is present; the PMIC treats
/// that as a fresh power-on.
pub async fn power_off(i2c: &'static SharedI2cBus) -> Result<(), Axp2101Error> {
    Axp2101Driver::new(i2c, AXP2101_ADDR).power_off().await
}

/// Why the AXP2101 last switched the board on and off: a power-off by a
/// protection is a fault the board survived only because someone pressed a key.
pub async fn power_reasons(i2c: &'static SharedI2cBus) -> Result<PowerReasons, Axp2101Error> {
    Axp2101Driver::new(i2c, AXP2101_ADDR).power_reasons().await
}

/// Whether USB is powering the board: the AXP2101's VBUS-good flag.
pub async fn usb_powered(i2c: &'static SharedI2cBus) -> Result<bool, Axp2101Error> {
    Axp2101Driver::new(i2c, AXP2101_ADDR).vbus_present().await
}

/// Switch the panel backlight (AXP2101 DLDO1) on or off.
///
/// One function rather than a pair, because both directions are the same write
/// and both have callers. **On** is how a board lights the panel once it holds
/// a frame worth showing — [`power_display_reset`] deliberately leaves it dark,
/// and this is the earliest honest moment. **Off** is what deep sleep needs:
/// sleep does not touch the PMIC, so without it the board sleeps with a lit
/// screen — the most visible half of its draw, and the half a user reads as "it
/// did not turn off". It is also how a board goes dark on demand while it keeps
/// running.
///
/// Not best-effort, unlike the bring-up: the error is returned, because a
/// caller whose panel stayed dark is the one that has to explain the blank
/// screen.
pub async fn set_backlight(i2c: &'static SharedI2cBus, on: bool) -> Result<(), Axp2101Error> {
    Axp2101Driver::new(i2c, AXP2101_ADDR)
        .set_dldo1(on, BACKLIGHT_MV)
        .await
}

/// Get the expander ready for a touch-woken deep sleep, and say whether the
/// pad is clear.
///
/// `false` means the touch line is asserted right now, so a sleep would end the
/// moment it began — the caller should not sleep yet.
pub async fn arm_touch_wake(i2c: &'static SharedI2cBus) -> Result<bool, Aw9523bError> {
    let mut aw = Aw9523bDriver::new(Aw9523bResources { i2c });
    aw.arm_touch_interrupt().await?;
    Ok(!aw.touch_asserted().await?)
}

// --- GPIO35 MISO/DC mux -----------------------------------------------------

/// GPIO35 bit position in the GPIO1 (pins 32–) register bank.
const GPIO35_BIT: u32 = 1 << (35 - 32);

/// Zero-sized display-DC "pin" that drives GPIO35 via direct register writes.
///
/// On the CoreS3, GPIO35 is hardware-shared between SPI2 MISO (SD-card reads)
/// and display DC (command/data select). This type does NOT own the pin — the
/// SPI peripheral owns it for MISO input (`with_miso`), which also routes the
/// pad through the GPIO matrix. Each `set_low`/`set_high` re-enables the
/// output driver, so it composes with [`gpio35_disable_output`] (called after
/// every SD access window).
///
/// Two valid configurations for GPIO35 as DC:
/// 1. **No SD use** (simple display apps): configure GPIO35 as a plain
///    [`Output`](esp_hal::gpio::Output) instead — a bare register hack without
///    any pad routing leaves the pad unrouted and DC never toggles.
/// 2. **Display + SD shared** ([`super::spi2`]): SPI owns the pad as MISO and
///    DC writes go through this type.
///
/// Safety of the mux: the display and the SD card must share one SPI-bus
/// mutex within a single task, with no `.await` between a DC write and the
/// SPI transfer — otherwise an SD operation could preempt mid-command.
pub struct Gpio35Dc;

impl ErrorType for Gpio35Dc {
    type Error = core::convert::Infallible;
}

/// Pending DC level, applied by [`apply_pending_dc`] when the display actually
/// owns the bus.
static DC_LOW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

impl OutputPin for Gpio35Dc {
    // RECORD, do not drive.
    //
    // GPIO35 is MISO as well as DC. `SpiInterface` sets DC and *then* awaits the
    // SPI transfer, and that await now blocks on the shared-bus permit — so a
    // DC write that took effect immediately would hold GPIO35 as an output
    // while the SD card is mid-command, and every card response would read back
    // as 0x00. (Observed exactly so: "unexpected token 0x00",
    // "CrcMismatch(0, ..)", "UnknownDataResponse(0)".)
    //
    // The module docs used to require "no `.await` between a DC write and the
    // SPI transfer". The fair arbiter introduced one, so the requirement is
    // enforced here instead of being documented and hoped for: the level is
    // recorded now and applied in [`apply_pending_dc`] once the permit is held.
    fn set_low(&mut self) -> Result<(), Self::Error> {
        DC_LOW.store(true, core::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Self::Error> {
        DC_LOW.store(false, core::sync::atomic::Ordering::Release);
        Ok(())
    }
}

/// Drive GPIO35 to the DC level recorded by [`Gpio35Dc`].
///
/// Call ONLY while holding the SPI2 permit: it takes the pad away from MISO.
pub fn apply_pending_dc() {
    unsafe {
        let gpio = &*esp_hal::peripherals::GPIO::PTR;
        if DC_LOW.load(core::sync::atomic::Ordering::Acquire) {
            gpio.out1_w1tc().write(|w| w.bits(GPIO35_BIT));
        } else {
            gpio.out1_w1ts().write(|w| w.bits(GPIO35_BIT));
        }
        gpio.enable1_w1ts().write(|w| w.bits(GPIO35_BIT));
    }
}

/// Disable the GPIO35 output driver so the pad returns to high-impedance
/// input (SPI2 MISO). Must be called before any SD-card SPI operation — both
/// at bring-up (after display init; [`super::spi2`] does it) and per-op at
/// runtime (pass this as the block-device handler's pre-op hook).
pub fn gpio35_disable_output() {
    unsafe {
        let gpio = &*esp_hal::peripherals::GPIO::PTR;
        gpio.enable1_w1tc().write(|w| w.bits(GPIO35_BIT));
    }
}

// --- Pin wiring ---------------------------------------------------------------

/// External M5-Bus pins the BSP does not claim for on-board functions. What
/// hangs off them (1-Wire sensors, RPM pickups, ...) is application wiring.
/// Not exhaustive — extend as needed.
pub struct M5Bus<'a> {
    /// M5-Bus pin 20 (`BUS_PA_SCL`) → GPIO1.
    pub gpio1: AnyPin<'a>,
    /// M5-Bus pin 10 (`BUS_PB_OUT`) → GPIO9.
    pub gpio9: AnyPin<'a>,
    /// M5-Bus pin 2 (`BUS_ADC1`) → GPIO10.
    pub gpio10: AnyPin<'a>,
    /// M5-Bus pin 8 (`BUS_G5`) → GPIO5.
    pub gpio5: AnyPin<'a>,
    /// M5-Bus pin 21 (`BUS_G6`) → GPIO6.
    pub gpio6: AnyPin<'a>,
    /// M5-Bus pin 22 (`BUS_G7`) → GPIO7.
    pub gpio7: AnyPin<'a>,
    /// M5-Bus pin 13 (`BUS_U0RXD`) → GPIO44 — the ROM console's RX pin,
    /// unused on CoreS3 (console is USB-Serial-JTAG). Assign as an input:
    /// a ROM boot-log burst on the TX side (`gpio43`) can then never
    /// contend with a driven line here.
    pub gpio44: AnyPin<'a>,
    /// M5-Bus pin 14 (`BUS_U0TXD`) → GPIO43 — the ROM console's TX pin,
    /// unused on CoreS3. Assign as an output; see [`Self::gpio44`].
    pub gpio43: AnyPin<'a>,
}

/// The CoreS3's peripherals, split into board-fact groups. See
/// [`Board::split`].
pub struct Board {
    /// Display + SD-card shared SPI2 bus (see [`super::spi2`]).
    pub spi2: Spi2Resources<'static>,
    /// Internal I2C bus (SDA=GPIO12, SCL=GPIO11) shared by the AXP2101 PMIC
    /// (0x34), AW9523B expander (0x58) and FT6336U touch (0x38).
    ///
    /// Returned BLOCKING: [`SysI2c::start`] it on the core that runs the I2C
    /// tasks. It binds the I2C peripheral IRQ to the calling core, and on a BLE
    /// app that must stay off the core running RWBLE's level-1 IRQ (cumulative
    /// IRQ blocking otherwise desyncs the BLE controller blob and wedges that
    /// core's executor).
    pub i2c0: SysI2c,
    pub bt: BT<'static>,
    pub wifi: WIFI<'static>,
    /// USB-Serial-JTAG — the console, and serial-cmd
    /// ([`crate::io::serial_cmd::SerialCmdResources`]).
    pub usb_device: USB_DEVICE<'static>,
    /// RMT — split it with [`RmtChannels`](crate::board::rmt::RmtChannels).
    pub rmt: RMT<'static>,
    /// PCNT — e.g. pulse counting ([`crate::io::rpm::RpmResources`]).
    pub pcnt: PCNT0_UNIT1<'static>,
    /// Spare SPI3 unit — the BSP does not drive it, listed for the app to
    /// claim (same idea as [`Self::rmt`]/[`Self::pcnt`]). Wiring (which
    /// [`Self::m5bus`] pin is SCK/MOSI/MISO/CS) and the interrupt priority /
    /// core allocation are application knowledge. Attach the CS pin as the
    /// peripheral's **hardware** chip-select (`with_cs`), not a
    /// software-toggled [`esp_hal::gpio::Output`] — some designs depend on a
    /// sub-microsecond CS gap that software toggling cannot hold. See #27.
    pub spi3: AnySpi<'static>,
    /// GDMA channel for [`Self::spi3`] — any free channel works, this is just
    /// not the one `spi2` already owns (`DMA_CH0`).
    pub spi3_dma: AhbGdmaChannel<'static>,
    /// AW9523B `INTN` (GPIO21) — the expander's interrupt output, and with it
    /// the touch line: `FT6336U TOUCH_INT -> AW9523B P1_2 -> INTN -> GPIO21`.
    ///
    /// Active-LOW open-drain, and an **RTC IO**, so it is the board's
    /// deep-sleep wake source (M5Unified calls it `_wakeupPin`). Nothing in
    /// this BSP drives the touch panel from it — `TouchButtons` polls over I2C
    /// — so it is handed to the application whole. See
    /// [`Aw9523bDriver::arm_touch_interrupt`].
    pub touch_int: AnyPin<'static>,
    /// SK6812 LED bars data pin (M-Bus pin 23 → GPIO13 on CoreS3), driven over
    /// RMT (`esp32_platform::rmt::sk6812`). The M5GO bottom's 5 V LED
    /// rail is gated by the AW9523B — see `Aw9523bDriver::enable_bus_5v`.
    pub sk6812: AnyPin<'static>,
    /// External SPI PSRAM (~8 MB) — feed to `esp32_platform::mem::psram_map` / `psram_split`
    /// (sizing/usage is application policy). [feature `psram`]
    pub psram: esp_hal::peripherals::PSRAM<'static>,
    pub m5bus: M5Bus<'static>,
    pub system: SystemResources<'static>,
}

impl Board {
    /// Wire the CoreS3 pin map. Call once with the output of
    /// [`crate::board::init`] (or `esp_hal::init`); heap setup stays with the
    /// app (sizing is application policy).
    pub fn split(peripherals: Peripherals) -> Self {
        let spi2 = Spi2Resources {
            spi2: AnySpi::from(peripherals.SPI2),
            spi2_dma: peripherals.DMA_CH0.into(),
            sck: AnyPin::from(peripherals.GPIO36),
            mosi: AnyPin::from(peripherals.GPIO37),
            miso_dc: AnyPin::from(peripherals.GPIO35),
            display_cs: AnyPin::from(peripherals.GPIO3),
            card_cs: AnyPin::from(peripherals.GPIO4),
        };

        let i2c0 = SysI2c::new(peripherals.I2C0, peripherals.GPIO12, peripherals.GPIO11);

        let tg0 = TimerGroup::new(peripherals.TIMG0);
        let tg1 = TimerGroup::new(peripherals.TIMG1);
        let system = SystemResources {
            aes: peripherals.AES,
            rsa: peripherals.RSA,
            sha: peripherals.SHA,
            trng: TrngResources {
                rng: peripherals.RNG,
                adc1: peripherals.ADC1,
            },
            sw_int: SoftwareInterrupts {
                intr2: peripherals.FROM_CPU_INTR2,
                intr3: peripherals.FROM_CPU_INTR3,
            },
            timer0_0: AnyTimer::from(tg0.timer0),
            timer0_1: AnyTimer::from(tg0.timer1),
            timer1_0: AnyTimer::from(tg1.timer0),
            timer1_1: AnyTimer::from(tg1.timer1),
            cpu_ctrl: peripherals.CPU_CTRL,
            lpwr: peripherals.LPWR,
            flash: peripherals.FLASH,
            rtc_timer: peripherals.RTC_TIMER,
        };

        Board {
            spi2,
            i2c0,
            bt: peripherals.BT,
            wifi: peripherals.WIFI,
            usb_device: peripherals.USB_DEVICE,
            rmt: peripherals.RMT,
            pcnt: peripherals.PCNT0_UNIT1,
            spi3: AnySpi::from(peripherals.SPI3),
            spi3_dma: peripherals.DMA_CH1.into(),
            touch_int: AnyPin::from(peripherals.GPIO21),
            sk6812: AnyPin::from(peripherals.GPIO13),
            psram: peripherals.PSRAM,
            m5bus: M5Bus {
                gpio1: AnyPin::from(peripherals.GPIO1),
                gpio9: AnyPin::from(peripherals.GPIO9),
                gpio10: AnyPin::from(peripherals.GPIO10),
                gpio5: AnyPin::from(peripherals.GPIO5),
                gpio6: AnyPin::from(peripherals.GPIO6),
                gpio7: AnyPin::from(peripherals.GPIO7),
                gpio44: AnyPin::from(peripherals.GPIO44),
                gpio43: AnyPin::from(peripherals.GPIO43),
            },
            system,
        }
    }
}
