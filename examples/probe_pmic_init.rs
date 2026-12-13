// SPDX-License-Identifier: MIT OR Apache-2.0
//! Does `board::init` apply the CoreS3's power path without the display?
//!
//! The PMIC keeps its registers through an ESP reset, so a board already on
//! the power path proves nothing by reading it. This probe clears the ALDO/BLDO
//! enables (the audio, camera and SD rails: harmless off), lowers DCDC1 to
//! 3.0 V (the ESP32-S3's floor, below the 3.3 V whose over-voltage cut is the
//! hazard) and resets itself; the next boot runs nothing but `board::init`
//! before reading both back.
//!
//! CoreS3 only. Prints `[pmic] PASS` once per second after the check.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

use embassy_executor::Spawner;

use embassy_time::{Duration, Timer};
use m5stack_core::io::shared_i2c::SharedI2cBus;
use portable_atomic::{AtomicU32, Ordering};

esp_bootloader_esp_idf::esp_app_desc!();

/// Left in RTC memory before the self-reset: the reset reason cannot tell it from the
/// harness's JTAG reset, which also reports `RTC_SW_SYS_RST`.
const CLEARED: u32 = 0x504D_4943;
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static STAGE: AtomicU32 = AtomicU32::new(0);
/// LDO_EN and DCDC1 as read back after changing them (`ldo | dcdc1 << 8`), for the boot
/// that checks: the clearing boot can run before the harness's capture does.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static CLEARED_TO: AtomicU32 = AtomicU32::new(0);

const AXP2101: u8 = 0x34;
const REG_DCDC1_VOL: u8 = 0x82;
const REG_LDO_EN: u8 = 0x90;
const ALDO_BLDO_EN_BITS: u8 = 0x3F;
const DCDC1_3V1_CODE: u8 = ((3100u16 - 1500) / 100) as u8;
const DCDC1_3V0_CODE: u8 = ((3000u16 - 1500) / 100) as u8;
const DCDC1_CODE_BITS: u8 = 0x1F;

async fn read(i2c: &SharedI2cBus, reg: u8) -> u8 {
    let mut buf = [0u8; 1];
    i2c.lock()
        .await
        .write_read_async(AXP2101, &[reg], &mut buf)
        .await
        .expect("AXP2101 answers");
    buf[0]
}

async fn write(i2c: &SharedI2cBus, reg: u8, value: u8) {
    i2c.lock()
        .await
        .write_async(AXP2101, &[reg, value])
        .await
        .expect("AXP2101 takes the write");
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(board, Default);
    // The input-limit task it starts writes only REG 0x16, none this probe reads.
    let i2c = board.i2c0.start(spawner);

    let dcdc1_reg = read(i2c, REG_DCDC1_VOL).await;
    let dcdc1 = dcdc1_reg & DCDC1_CODE_BITS;
    let ldo_en = read(i2c, REG_LDO_EN).await;
    log::info!(
        "[pmic] after board::init: DCDC1 {} mV, LDO_EN 0x{:02x}",
        1500 + 100 * u16::from(dcdc1),
        ldo_en
    );

    if STAGE.load(Ordering::Relaxed) != CLEARED {
        write(i2c, REG_LDO_EN, ldo_en & !ALDO_BLDO_EN_BITS).await;
        write(
            i2c,
            REG_DCDC1_VOL,
            (dcdc1_reg & !DCDC1_CODE_BITS) | DCDC1_3V0_CODE,
        )
        .await;
        let ldo_to = read(i2c, REG_LDO_EN).await;
        let dcdc1_to = read(i2c, REG_DCDC1_VOL).await & DCDC1_CODE_BITS;
        log::info!(
            "[pmic] cleared LDO_EN to 0x{ldo_to:02x}, DCDC1 to {} mV, resetting",
            1500 + 100 * u16::from(dcdc1_to)
        );
        CLEARED_TO.store(
            u32::from(ldo_to) | u32::from(dcdc1_to) << 8,
            Ordering::Relaxed,
        );
        STAGE.store(CLEARED, Ordering::Relaxed);
        Timer::after(Duration::from_millis(100)).await;
        esp_hal::system::software_reset();
    }
    STAGE.store(0, Ordering::Relaxed);

    let cleared_to = CLEARED_TO.load(Ordering::Relaxed);
    let ldo_to = cleared_to & 0xFF;
    let dcdc1_to = cleared_to >> 8;
    let was_cleared =
        ldo_to & u32::from(ALDO_BLDO_EN_BITS) == 0 && dcdc1_to == u32::from(DCDC1_3V0_CODE);
    let restored = ldo_en & ALDO_BLDO_EN_BITS == ALDO_BLDO_EN_BITS && dcdc1 == DCDC1_3V1_CODE;
    let verdict = if was_cleared && restored {
        "PASS"
    } else {
        "FAIL"
    };
    loop {
        log::info!(
            "[pmic] {verdict} (before the reset LDO_EN 0x{ldo_to:02x}, DCDC1 code {dcdc1_to}; \
             after board::init LDO_EN 0x{ldo_en:02x}, DCDC1 code {dcdc1})"
        );
        Timer::after(Duration::from_secs(1)).await;
    }
}
