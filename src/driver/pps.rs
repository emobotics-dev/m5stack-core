// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5Stack PPS module (SKU U136) driver, I2C address 0x35.
//!
//! The module serves one RAM register bank; reads auto-increment through it and
//! writes land in it. The full map, who writes what, and the bus timing it was
//! measured with are in `docs/pps-register-map.md`. This driver touches only
//! `0x00..=0x1F`:
//!
//! | Addr | Bytes | Register | Writer |
//! |---|---|---|---|
//! | 0x00 | 2 | module ID, always `0x1041` | module |
//! | 0x04 | 1 | ENABLE, 0 = output off | host |
//! | 0x05 | 1 | running mode 0 off / 1 CV / 2 CC | module, after it switched the output |
//! | 0x07 | 1 | FLAG, +1 per measurement refresh (~16 Hz), wraps | module |
//! | 0x08..=0x17 | 4 × f32 | output V, output A, °C, input V | module |
//! | 0x18..=0x1F | 2 × f32 | voltage set, current set | host |
//!
//! The module applies the setpoints whether or not the output is enabled, and
//! does NOT reject out-of-range ones: the caller clamps.
//!
//! Two bus properties shape every caller (measured, 2026-10-17): the module
//! holds SCL for 100-200 us while it copies the bank for a read, and it NACKs a
//! transaction addressed right after another one ended. See [`crate::io::pps`].
use thiserror_no_std::Error;

use crate::io::shared_i2c::SharedI2cBus;

#[repr(u8)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PpsRunningMode {
    Off = 0,
    Voltage = 1,
    Current = 2,
    #[default]
    Unknown = 3,
}

impl PpsRunningMode {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Voltage),
            2 => Some(Self::Current),
            3 => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum PpsError {
    /// Module answered correctly but had no measurement (NaN readback).
    /// Not a bus failure: it is healthy and will answer next cycle.
    #[error("PPS reported no valid measurement")]
    NotReady,

    /// A finite reading outside any range the hardware can produce.
    #[error("PPS reading {0} outside the plausible range for {1}")]
    OutOfRange(f32, &'static str),

    /// A running-mode byte the module firmware never writes.
    #[error("PPS running mode {0} is not a known mode")]
    BadMode(u8),

    /// Something answered at the PPS address, but it is not a PPS module.
    #[error("device reports module id {0:#06x}, not a PPS module")]
    WrongDevice(u16),

    #[error("I2C master error: {0:?}")]
    I2cMasterError(#[from] esp_hal::i2c::master::Error),
}

impl PpsError {
    /// The module answered, just not with a usable reading: the link is fine.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            PpsError::NotReady | PpsError::OutOfRange(..) | PpsError::BadMode(_)
        )
    }
}

/// Module ID at registers 0x00/0x01, hardcoded by the module's own firmware
/// (<https://github.com/m5stack/M5Module-PPS-Internal-FW> `Core/Src/i2c_comm.c`).
pub const MODULE_ID: u16 = 0x1041;

/// The module's I2C address as shipped.
pub const ADDRESS: u8 = 0x35;

/// Plausibility bounds: reject only what the hardware cannot produce, never
/// application limits. A tighter bound would eventually drop a real reading.
/// Second net only, since a wrong-but-plausible value passes.
const VOLTAGE_RANGE: (f32, f32) = (-1.0, 60.0); // V, module output + input rails
const CURRENT_RANGE: (f32, f32) = (-1.0, 20.0); // A, module output
const TEMPERATURE_RANGE: (f32, f32) = (-40.0, 150.0); // degC, sensor span

/// Accept a reading only if finite and physically possible. Without this the
/// module's own "no measurement" answer (NaN) is published as fact.
fn checked(value: f32, range: (f32, f32), what: &'static str) -> Result<f32, PpsError> {
    if !value.is_finite() {
        return Err(PpsError::NotReady);
    }
    if value < range.0 || value > range.1 {
        return Err(PpsError::OutOfRange(value, what));
    }
    Ok(value)
}

const REG_MODULE_ID: u8 = 0x00;
const REG_ENABLE: u8 = 0x04;
const REG_VOUT_SET: u8 = 0x18;
/// First and length of the bank [`PpsDriver::read_bank`] reads: ENABLE..=IOUT set.
const BANK_FIRST: u8 = REG_ENABLE;
const BANK_LEN: usize = 0x20 - BANK_FIRST as usize;

/// One read of `0x04..=0x1F`: the module's state and what it was last told.
#[derive(Debug, Clone, Copy)]
pub struct PpsBank {
    /// ENABLE as the module holds it, i.e. the last value written.
    pub enabled: bool,
    pub running_mode: PpsRunningMode,
    /// Measurement sequence number; advances on every refresh.
    pub flag: u8,
    pub voltage: f32,
    pub current: f32,
    pub temperature: f32,
    pub input_voltage: f32,
    /// The setpoints as the module holds them, i.e. the last values written.
    pub voltage_set: f32,
    pub current_set: f32,
}

impl PpsBank {
    /// Decode the bytes read from [`BANK_FIRST`].
    fn decode(b: &[u8; BANK_LEN]) -> Result<Self, PpsError> {
        let at = |reg: usize| reg - BANK_FIRST as usize;
        let f = |reg: usize| {
            let i = at(reg);
            f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
        };
        let mode = b[at(0x05)];
        Ok(Self {
            enabled: b[at(0x04)] != 0,
            running_mode: PpsRunningMode::from_u8(mode).ok_or(PpsError::BadMode(mode))?,
            flag: b[at(0x07)],
            voltage: checked(f(0x08), VOLTAGE_RANGE, "readback voltage")?,
            current: checked(f(0x0C), CURRENT_RANGE, "readback current")?,
            temperature: checked(f(0x10), TEMPERATURE_RANGE, "temperature")?,
            input_voltage: checked(f(0x14), VOLTAGE_RANGE, "input voltage")?,
            voltage_set: f(0x18),
            current_set: f(0x1C),
        })
    }
}

pub struct PpsDriver {
    i2c: &'static SharedI2cBus,
    address: u8,
}

impl PpsDriver {
    pub fn new(i2c: &'static SharedI2cBus, address: u8) -> Self {
        Self { i2c, address }
    }

    async fn read(&self, first: u8, buf: &mut [u8]) -> Result<(), PpsError> {
        let mut bus = self.i2c.lock().await;
        bus.write_read_async(self.address, &[first], buf).await?;
        Ok(())
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), PpsError> {
        let mut bus = self.i2c.lock().await;
        bus.write_async(self.address, bytes).await?;
        Ok(())
    }

    /// Confirm the right device is answering. [`MODULE_ID`] does not depend on
    /// a conversion, so it validates address, framing and byte order.
    pub async fn probe(&mut self) -> Result<u16, PpsError> {
        let mut b = [0_u8; 2];
        self.read(REG_MODULE_ID, &mut b).await?;
        let id = u16::from_le_bytes(b);
        if id != MODULE_ID {
            return Err(PpsError::WrongDevice(id));
        }
        Ok(id)
    }

    /// `0x04..=0x1F` in one transaction: state, measurements and setpoints.
    pub async fn read_bank(&mut self) -> Result<PpsBank, PpsError> {
        let mut b = [0_u8; BANK_LEN];
        self.read(BANK_FIRST, &mut b).await?;
        PpsBank::decode(&b)
    }

    /// Voltage and current setpoints in one 8-byte write. Not range-checked
    /// here, and the module does not check either: the caller clamps.
    pub async fn write_setpoints(&mut self, voltage: f32, current: f32) -> Result<(), PpsError> {
        let mut b = [0_u8; 9];
        b[0] = REG_VOUT_SET;
        b[1..5].copy_from_slice(&voltage.to_le_bytes());
        b[5..9].copy_from_slice(&current.to_le_bytes());
        self.write(&b).await
    }

    pub async fn write_enable(&mut self, enabled: bool) -> Result<(), PpsError> {
        self.write(&[REG_ENABLE, enabled as u8]).await
    }
}
