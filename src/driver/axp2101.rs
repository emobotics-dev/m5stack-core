// SPDX-License-Identifier: MIT OR Apache-2.0
//! Minimal AXP2101 PMIC driver for M5Stack CoreS3 (I2C 0x34).
//!
//! Only DLDO1 (backlight), battery voltage ADC, VBUS detection, soft
//! power-off and the power-on/off sources are used.
//!
//! Register map (XPowersLib `isVbusGood`, M5Unified `isVBUS`):
//!   0x00  Power status    bit 5 = VBUS good (bit 3 is battery-connected)
//!   0x10  Common config   bit 0 = soft power-off (also PWRON-shut / PWROK / discharge)
//!   0x20  Power-on source  one bit per source, see `io::pmic`
//!   0x21  Power-off source one bit per source, see `io::pmic`
//!   0x34  VBAT ADC high   bits[5:0] = high 6 bits of 14-bit reading (1 mV/LSB)
//!   0x35  VBAT ADC low    bits[7:0] = low 8 bits
//!   0x90  LDO enable      bit 7 = DLDO1 enable
//!   0x99  DLDO1 voltage   bits[4:0] = (mV − 500) / 100, range 500–3400 mV
//!
//! Datasheet: <https://m5stack.oss-cn-shenzhen.aliyuncs.com/resource/docs/products/core/CoreS3/AXP2101_Datasheet_V1.1_en.pdf>
//! Also: <https://github.com/lewisxhe/XPowersLib> (register reference)
use thiserror_no_std::Error;

use crate::io::shared_i2c::SharedI2cBus;

const REG_PWR_STATUS: u8 = 0x00;
const REG_COMMON_CONFIG: u8 = 0x10;
const REG_ADC_EN: u8 = 0x30; // ADC channel enable (XPowersLib: ADC_CHANNEL_CTRL)
const REG_LDO_EN: u8 = 0x90;
const REG_DLDO1_VOL: u8 = 0x99;
const REG_VBAT_H: u8 = 0x34;

const DLDO1_VOL_MIN_MV: u16 = 500;
const DLDO1_VOL_MAX_MV: u16 = 3400;
const DLDO1_VOL_STEP_MV: u16 = 100;
const DLDO1_EN_BIT: u8 = 0x80; // bit 7
const VBUS_GOOD_BIT: u8 = 0x20; // bit 5
const VBAT_ADC_EN_BIT: u8 = 0x01; // REG 0x30 bit 0 = battery-voltage ADC
const SOFT_PWROFF_BIT: u8 = 0x01; // REG 0x10 bit 0

#[derive(Debug, Error)]
pub enum Axp2101Error {
    #[error("I2C error: {0:?}")]
    I2cError(#[from] esp_hal::i2c::master::Error),

    #[error("Voltage out of range")]
    VoltageOutOfRange,
}

/// REG 0x20: what switched the PMIC on, one bit per source (XPowersLib
/// `getPowerOnSource`).
/// REG 0x23: DCDC over- and under-voltage power-off. Bit 5 switches the PMIC off when a
/// DCDC exceeds 120 % of its setting, bits 0-4 when DCDC1-5 fall under 85 % (XPowersLib).
const REG_DC_OVP_UVP: u8 = 0x23;
/// REG 0x82: DCDC1's output, 1.5 V + 100 mV per step in bits 0-4.
const REG_DCDC1_VOL: u8 = 0x82;
const DCDC1_CODE_BITS: u8 = 0x1F;
/// DCDC1 (`VDD_3V3`, the ESP32-S3) at 3.1 V, below the power-on 3.3 V whose over-voltage power-off
/// cut CoreS3 boards (and 3.2 V cut one too). The SK6812 bars at 5 V then misread some of the data
/// line's highs, so a renderer resends its frame rather than writing a static color once.
const DCDC1_MV: u16 = 3100;
const DCDC1_CODE: u8 = {
    let code = (DCDC1_MV - 1500) / 100;
    assert!(
        code <= DCDC1_CODE_BITS as u16,
        "DCDC1 above its 3.4 V range"
    );
    code as u8
};
const DC_UVP_POWER_OFF_BITS: u8 = 0x1F;
/// REG 0x16: the VBUS input current limit, bits 0-2: 100, 500, 900, 1000, 1500, 2000 mA.
const REG_INPUT_CURRENT_LIMIT: u8 = 0x16;
const INPUT_CURRENT_LIMIT_BITS: u8 = 0x07;
const INPUT_CURRENT_LIMIT_MA: [u16; 6] = [100, 500, 900, 1000, 1500, 2000];
/// REG 0x01 bits 0-2: the charger's state; 0b100 is charge done.
const REG_CHARGE_STATUS: u8 = 0x01;
const CHARGE_STATE_BITS: u8 = 0x07;
const CHARGE_DONE: u8 = 0b100;

/// A VBUS input current limit the AXP2101 offers (REG 0x16). Past it the battery supplies
/// the system (supplement mode), so a limit under the system's draw runs it from the cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputCurrentLimit {
    Ma100 = 0,
    Ma500 = 1,
    Ma900 = 2,
    Ma1000 = 3,
    Ma1500 = 4,
    Ma2000 = 5,
}

impl InputCurrentLimit {
    #[must_use]
    pub const fn milliamps(self) -> u16 {
        INPUT_CURRENT_LIMIT_MA[self as usize]
    }
}
/// REG 0x50: TS pin control; bit 4 makes TS an external input that leaves the charger alone.
const REG_TS_PIN_CTRL: u8 = 0x50;
const TS_EXTERNAL_INPUT_BIT: u8 = 0x10;
/// REG 0x64: the charger's constant-voltage target: 1 = 4.0 V .. 5 = 4.4 V, 0 reserved.
const REG_CHARGE_VOLTAGE: u8 = 0x64;
const CHARGE_VOLTAGE_4V2: u8 = 3;
/// REG 0x90 bits 0-5: ALDO1-4 and BLDO1-2 on. Bit 7, DLDO1 (the backlight), starts off.
const ALDO_BLDO_EN_BITS: u8 = 0x3F;
/// REG 0x92-0x95: ALDO1-4 voltage, (mV - 500) / 100.
const REG_ALDO1_VOL: u8 = 0x92;
/// M5Unified's ALDO1-4: 1.8 V (AW88298), 3.3 V (ES7210), 3.3 V (camera), 3.3 V (SD card).
const ALDO_MV: [u16; 4] = [1800, 3300, 3300, 3300];
const REG_PWRON_STATUS: u8 = 0x20;
/// REG 0x21: what last switched it off (XPowersLib `getPowerOffSource`). Kept
/// while the PMIC stays powered, by battery or VBUS, so a boot reads the cause
/// of the power-off before it.
const REG_PWROFF_STATUS: u8 = 0x21;

pub use crate::io::pmic::PowerReasons;

/// The CoreS3's power path, register by register: each register and the value it takes,
/// given the one it holds. [`Axp2101Driver::configure_cores3_power_path`] lists the choices.
const CORES3_POWER_PATH: [(u8, RegisterUpdate); 9] = [
    (REG_DC_OVP_UVP, |v| v & !DC_UVP_POWER_OFF_BITS),
    (REG_DCDC1_VOL, |v| (v & !DCDC1_CODE_BITS) | DCDC1_CODE),
    (REG_CHARGE_VOLTAGE, |_| CHARGE_VOLTAGE_4V2),
    (REG_ALDO1_VOL, |_| aldo_code(0)),
    (REG_ALDO1_VOL + 1, |_| aldo_code(1)),
    (REG_ALDO1_VOL + 2, |_| aldo_code(2)),
    (REG_ALDO1_VOL + 3, |_| aldo_code(3)),
    (REG_LDO_EN, |v| (v | ALDO_BLDO_EN_BITS) & !DLDO1_EN_BIT),
    (REG_TS_PIN_CTRL, |v| v | TS_EXTERNAL_INPUT_BIT),
];

/// What a register becomes, given what it holds.
type RegisterUpdate = fn(u8) -> u8;

const fn aldo_code(index: usize) -> u8 {
    ((ALDO_MV[index] - 500) / 100) as u8
}

fn log_dcdc1(reg: u8) {
    let set = reg & DCDC1_CODE_BITS;
    log::info!(
        "AXP2101 DCDC1 (VDD_3V3) at {} mV (reg 0x{:02x} = 0x{:02x})",
        1500 + 100 * u16::from(set),
        REG_DCDC1_VOL,
        set
    );
}

/// [`Axp2101Driver::configure_cores3_power_path`] over a blocking bus, for board init:
/// before the executor runs, and before anything draws enough to trip the PMIC.
pub fn configure_cores3_power_path_blocking(
    i2c: &mut esp_hal::i2c::master::I2c<'_, esp_hal::Blocking>,
    address: u8,
) -> Result<(), Axp2101Error> {
    for (reg, to) in CORES3_POWER_PATH {
        let old = read_reg_blocking(i2c, address, reg)?;
        let new = to(old);
        if old != new {
            log::info!("AXP2101 reg 0x{reg:02x}: 0x{old:02x} -> 0x{new:02x}");
            i2c.write(address, &[reg, new])?;
        }
    }
    log_dcdc1(read_reg_blocking(i2c, address, REG_DCDC1_VOL)?);
    Ok(())
}

fn read_reg_blocking(
    i2c: &mut esp_hal::i2c::master::I2c<'_, esp_hal::Blocking>,
    address: u8,
    reg: u8,
) -> Result<u8, Axp2101Error> {
    let mut buf = [0u8; 1];
    i2c.write_read(address, &[reg], &mut buf)?;
    Ok(buf[0])
}

pub struct Axp2101Driver {
    i2c: &'static SharedI2cBus,
    address: u8,
}

impl Axp2101Driver {
    pub fn new(i2c: &'static SharedI2cBus, address: u8) -> Self {
        Self { i2c, address }
    }

    async fn read_reg(&mut self, reg: u8) -> Result<u8, Axp2101Error> {
        let mut buf = [0u8; 1];
        self.i2c
            .lock()
            .await
            .write_read_async(self.address, &[reg], &mut buf)
            .await?;
        log::debug!("AXP2101 rd 0x{:02x} = 0x{:02x}", reg, buf[0]);
        Ok(buf[0])
    }

    async fn write_reg(&mut self, reg: u8, value: u8) -> Result<(), Axp2101Error> {
        log::debug!("AXP2101 wr 0x{:02x} = 0x{:02x}", reg, value);
        self.i2c
            .lock()
            .await
            .write_async(self.address, &[reg, value])
            .await?;
        Ok(())
    }

    /// Enable or disable DLDO1 and set output voltage (mV). Range: 500–3400 mV, 100 mV steps.
    pub async fn set_dldo1(&mut self, enabled: bool, mv: u16) -> Result<(), Axp2101Error> {
        if !(DLDO1_VOL_MIN_MV..=DLDO1_VOL_MAX_MV).contains(&mv)
            || !(mv - DLDO1_VOL_MIN_MV).is_multiple_of(DLDO1_VOL_STEP_MV)
        {
            return Err(Axp2101Error::VoltageOutOfRange);
        }
        let vol_val = ((mv - DLDO1_VOL_MIN_MV) / DLDO1_VOL_STEP_MV) as u8;
        log::debug!(
            "AXP2101 DLDO1 enabled={} {}mV (reg_val={})",
            enabled,
            mv,
            vol_val
        );
        self.write_reg(REG_DLDO1_VOL, vol_val).await?;

        let en_reg = self.read_reg(REG_LDO_EN).await?;
        let en_val = if enabled {
            en_reg | DLDO1_EN_BIT
        } else {
            en_reg & !DLDO1_EN_BIT
        };
        self.write_reg(REG_LDO_EN, en_val).await?;
        Ok(())
    }

    /// Soft power-off: drop every rail and stay down until the power key is
    /// pressed.
    ///
    /// The deepest off state CoreS3 has: every rail down, against the ~10-30 mA
    /// an ESP deep sleep still leaves on VDD_3V3 (AW9523B, FT6336U, LCD logic,
    /// this chip). The power key reaches PWRON and nothing else, which is
    /// exactly what brings the rails back.
    ///
    /// The alternative is an ESP deep sleep woken by touch: TOUCH_INT ->
    /// AW9523B P1_2 -> AW9523B INTN -> GPIO21, an RTC IO (M5Unified uses it as
    /// its CoreS3 `_wakeupPin`). That trades the residual draw for a nicer wake
    /// gesture; this trades the gesture for the draw.
    ///
    /// Read-modify-write — REG 0x10 also holds the PWRON-shutdown, PWROK-pin
    /// and internal-discharge configuration.
    ///
    /// Returns only if the write failed; on success the caller is gone with the
    /// rails. Note the PMIC powers back up on its own while VBUS is present.
    pub async fn power_off(&mut self) -> Result<(), Axp2101Error> {
        let cfg = self.read_reg(REG_COMMON_CONFIG).await?;
        self.write_reg(REG_COMMON_CONFIG, cfg | SOFT_PWROFF_BIT)
            .await
    }

    /// Enable the battery-voltage ADC channel (REG 0x30 bit 0). Must be called
    /// once before [`battery_voltage_mv`](Self::battery_voltage_mv) returns a
    /// live reading — the ADC is off at reset, so the VBAT registers read 0.
    pub async fn enable_battery_adc(&mut self) -> Result<(), Axp2101Error> {
        let en = self.read_reg(REG_ADC_EN).await?;
        self.write_reg(REG_ADC_EN, en | VBAT_ADC_EN_BIT).await?;
        Ok(())
    }

    /// Read battery voltage in mV (14-bit ADC, 1 mV/LSB).
    pub async fn battery_voltage_mv(&mut self) -> Result<u16, Axp2101Error> {
        let hi = self.read_reg(REG_VBAT_H).await?;
        let mut lo_buf = [0u8; 1];
        self.i2c
            .lock()
            .await
            .write_read_async(self.address, &[REG_VBAT_H + 1], &mut lo_buf)
            .await?;
        log::debug!("AXP2101 rd 0x{:02x} = 0x{:02x}", REG_VBAT_H + 1, lo_buf[0]);
        let raw = ((hi as u16 & 0x3F) << 8) | lo_buf[0] as u16;
        Ok(raw)
    }

    /// Why the PMIC last switched on and off.
    pub async fn power_reasons(&mut self) -> Result<PowerReasons, Axp2101Error> {
        let on = self.read_reg(REG_PWRON_STATUS).await?;
        let off = self.read_reg(REG_PWROFF_STATUS).await?;
        Ok(PowerReasons { on, off })
    }

    /// The CoreS3's power path and charger as M5Unified sets them up
    /// (`Power_Class::begin`, `board_M5StackCoreS3`), the board vendor's reference:
    ///
    /// - DCDC1 at 3.1 V instead of the vendor's 3.3 V ([`DCDC1_MV`]).
    /// - DCDC1-5 under-voltage power-off off, over-voltage power-off kept. Switching the
    ///   M-Bus 5 V draws an inrush that pulls a DCDC under 85 % for an instant on a weak
    ///   USB supply, and the PMIC latches the board off for it.
    /// - The charge target set to 4.2 V, the cell's. Its power-on value is not always
    ///   the datasheet's default: M5Stack read the reserved 0 on a unit.
    /// - ALDO1-4 and BLDO1-2 on, ALDO1 at 1.8 V and ALDO2-4 at 3.3 V: the audio amplifier,
    ///   the microphone ADC, the camera and the SD card are powered, as M5Unified powers
    ///   them, so a device on the internal bus answers as it does under the vendor's code.
    /// - The backlight (DLDO1) off. The PMIC keeps it across an ESP reset, so an image that
    ///   never draws showed the previous image's half-drawn frame, lit, and read as crashed.
    ///   An image with a display lights it once it holds a frame ([`set_dldo1`](Self::set_dldo1)).
    /// - TS as an external input. On this board TS senses the 5 V bus, not a battery
    ///   thermistor; as a temperature input the charger can take the bus voltage for a
    ///   cold battery and stop charging, depending on the chip's EFUSE default.
    pub async fn configure_cores3_power_path(&mut self) -> Result<(), Axp2101Error> {
        for (reg, to) in CORES3_POWER_PATH {
            let old = self.read_reg(reg).await?;
            self.set_reg(reg, old, to(old)).await?;
        }
        log_dcdc1(self.read_reg(REG_DCDC1_VOL).await?);
        Ok(())
    }

    /// Write `new` to `reg`, which read `old`, and say so when it changes anything: the
    /// value a power-on left there is what a later fault report has to be read against.
    async fn set_reg(&mut self, reg: u8, old: u8, new: u8) -> Result<(), Axp2101Error> {
        if old != new {
            log::info!("AXP2101 reg 0x{reg:02x}: 0x{old:02x} -> 0x{new:02x}");
            self.write_reg(reg, new).await?;
        }
        Ok(())
    }

    /// Set the VBUS input current limit; a change is logged with the value it replaced.
    pub async fn set_input_current_limit(
        &mut self,
        limit: InputCurrentLimit,
    ) -> Result<(), Axp2101Error> {
        let old = self.read_reg(REG_INPUT_CURRENT_LIMIT).await?;
        self.set_reg(
            REG_INPUT_CURRENT_LIMIT,
            old,
            (old & !INPUT_CURRENT_LIMIT_BITS) | limit as u8,
        )
        .await
    }

    /// Whether the charger has finished charging the cell.
    pub async fn charge_done(&mut self) -> Result<bool, Axp2101Error> {
        Ok(self.read_reg(REG_CHARGE_STATUS).await? & CHARGE_STATE_BITS == CHARGE_DONE)
    }

    /// Returns true if VBUS (USB power) is present.
    pub async fn vbus_present(&mut self) -> Result<bool, Axp2101Error> {
        let status = self.read_reg(REG_PWR_STATUS).await?;
        Ok(status & VBUS_GOOD_BIT != 0)
    }
}
