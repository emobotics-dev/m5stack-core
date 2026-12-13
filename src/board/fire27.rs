// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5Stack Fire v2.7 (ESP32) board-level pin wiring.

use esp_hal::{
    Blocking,
    dma::SpiDmaChannel,
    gpio::AnyPin,
    i2c::master::{BusTimeout, Config as I2cConfig, I2c, SoftwareTimeout},
    peripherals::{BT, PCNT0_UNIT1, Peripherals, RMT, UART0, WIFI},
    spi::master::AnySpi,
    time::Rate,
    timer::{AnyTimer, timg::TimerGroup},
};

use crate::board::spi2::Spi2Resources;
use crate::board::{SoftwareInterrupts, SystemResources, TrngResources};
use crate::driver::ip5306::{IP5306_ADDR, Ip5306Driver, Ip5306Error};
use crate::io::buttons::ButtonResources;
use crate::io::shared_i2c::SharedI2cBus;

/// The console's baud rate on UART0: the ROM and bootloader talk at 115200,
/// the application at this.
pub const CONSOLE_BAUD: u32 = 1_000_000;

/// External M5-Bus pins the BSP does not claim for on-board functions. What
/// hangs off them (1-Wire sensors, RPM pickups, ...) is application wiring.
/// Not exhaustive — extend as needed.
pub struct M5Bus<'a> {
    pub gpio5: AnyPin<'a>,
    pub gpio26: AnyPin<'a>,
}

/// The Fire27's peripherals, split into board-fact groups. See
/// [`Board::split`].
pub struct Board {
    /// Display + SD-card shared SPI2 bus (see [`super::spi2`]).
    pub spi2: Spi2Resources<'static>,
    /// Internal I2C bus (SDA=GPIO21, SCL=GPIO22) — IP5306 fuel gauge (0x75,
    /// M5GO bottom) and any Grove/external I2C devices.
    ///
    /// Returned BLOCKING: defer `into_async()` to the core that runs the I2C
    /// tasks — `into_async()` binds the I2C peripheral IRQ to the calling
    /// core, and on a BLE app it must stay off the core running RWBLE's
    /// level-1 IRQ (cumulative IRQ blocking otherwise desyncs the BLE
    /// controller blob and wedges that core's executor).
    pub i2c0: I2c<'static, Blocking>,
    /// Front-panel buttons A/B/C (GPIO39/38/37, active-low). Use
    /// [`ButtonResources::into_buttons`] (feature `buttons`).
    pub buttons: ButtonResources<'static>,
    pub bt: BT<'static>,
    pub wifi: WIFI<'static>,
    /// UART0 — the console, at [`CONSOLE_BAUD`] on `uart0_tx`/`uart0_rx`, and
    /// serial-cmd ([`crate::io::serial_cmd::SerialCmdResources`]).
    pub uart0: UART0<'static>,
    /// UART0 RX pin (GPIO3).
    pub uart0_rx: AnyPin<'static>,
    /// UART0 TX pin (GPIO1).
    pub uart0_tx: AnyPin<'static>,
    /// SK6812 LED bars data pin (M-Bus pin 23 → GPIO15), driven over RMT
    /// ([`crate::driver::sk6812::Sk6812Driver`]).
    pub sk6812: AnyPin<'static>,
    /// RMT — SK6812 LED bars or the 1-Wire driver (one owner;
    /// [`crate::io::ow_temp::OnewireResources`]).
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
    /// PDMA channel for [`Self::spi3`] — SPI3's own dedicated PDMA unit, not
    /// shared with `spi2` (`DMA_SPI2`).
    pub spi3_dma: SpiDmaChannel<'static>,
    /// External SPI PSRAM (~4 MB) — feed to `esp32_platform::mem::psram_map` / `psram_split`
    /// (the ESP32 cannot DMA from PSRAM). [feature `psram`]
    pub psram: esp_hal::peripherals::PSRAM<'static>,
    pub m5bus: M5Bus<'static>,
    pub system: SystemResources<'static>,
}

impl Board {
    /// Wire the Fire27 pin map. Call once with the output of
    /// [`crate::board::init`] (or `esp_hal::init`); heap setup stays with the
    /// app (sizing is application policy).
    pub fn split(peripherals: Peripherals) -> Self {
        let spi2 = Spi2Resources {
            spi2: AnySpi::from(peripherals.SPI2),
            spi2_dma: SpiDmaChannel::from(peripherals.DMA_SPI2),
            sck: AnyPin::from(peripherals.GPIO18),
            mosi: AnyPin::from(peripherals.GPIO23),
            miso: AnyPin::from(peripherals.GPIO19),
            display_cs: AnyPin::from(peripherals.GPIO14),
            display_dc: AnyPin::from(peripherals.GPIO27),
            display_rst: AnyPin::from(peripherals.GPIO33),
            display_bl: AnyPin::from(peripherals.GPIO32),
            card_cs: AnyPin::from(peripherals.GPIO4),
        };

        let i2c0 = I2c::new(
            peripherals.I2C0,
            I2cConfig::default()
                .with_frequency(Rate::from_khz(400))
                // The PPS holds SCL 100-200 us while it copies its bank for a
                // read (measured); 400 cycles = 1 ms, 5x that.
                .with_timeout(BusTimeout::BusCycles(400))
                // A transaction is <= ~1 ms; this caps how long the APP-core
                // executor can spin on one that never completes.
                .with_software_timeout(SoftwareTimeout::Transaction(
                    esp_hal::time::Duration::from_millis(3),
                )),
        )
        .expect("I2C0 init failed")
        .with_sda(AnyPin::from(peripherals.GPIO21))
        .with_scl(AnyPin::from(peripherals.GPIO22));

        let buttons = ButtonResources {
            left: AnyPin::from(peripherals.GPIO39),
            center: AnyPin::from(peripherals.GPIO38),
            right: AnyPin::from(peripherals.GPIO37),
        };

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
            buttons,
            bt: peripherals.BT,
            wifi: peripherals.WIFI,
            uart0: peripherals.UART0,
            uart0_rx: AnyPin::from(peripherals.GPIO3),
            uart0_tx: AnyPin::from(peripherals.GPIO1),
            sk6812: AnyPin::from(peripherals.GPIO15),
            rmt: peripherals.RMT,
            pcnt: peripherals.PCNT0_UNIT1,
            spi3: AnySpi::from(peripherals.SPI3),
            spi3_dma: SpiDmaChannel::from(peripherals.DMA_SPI3),
            psram: peripherals.PSRAM,
            m5bus: M5Bus {
                gpio5: AnyPin::from(peripherals.GPIO5),
                gpio26: AnyPin::from(peripherals.GPIO26),
            },
            system,
        }
    }
}

/// Whether USB is powering the board: IP5306 READ0 bit 3, set while VBUS feeds
/// the charger. Measured both ways on a Fire v2.7: set on USB without a
/// battery, clear on M-Bus 5 V with USB pulled.
pub async fn usb_powered(i2c: &'static SharedI2cBus) -> Result<bool, Ip5306Error> {
    Ip5306Driver::new(i2c, IP5306_ADDR).is_charging().await
}
