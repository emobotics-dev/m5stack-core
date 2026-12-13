// SPDX-License-Identifier: MIT OR Apache-2.0
//! Does an image that skips `Board::split` get the CoreS3's VBUS input limit?
//!
//! It boots as esp32-platform's firmware does: `esp_hal::init`, then
//! `configure_power_path` and a start of the bus it returns. Only the started
//! input-limit task prints `PMIC: VBUS input limit`, the line a run waits for.
//!
//! CoreS3 only.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_hal::timer::timg::TimerGroup;
use m5stack_core::board::cores3::configure_power_path;

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default());
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);
    common::shim::init_console(p.USB_DEVICE);
    let _bus = configure_power_path(p.I2C0, p.GPIO12, p.GPIO11).start(spawner);
    loop {
        log::info!("[power] up");
        Timer::after(Duration::from_secs(1)).await;
    }
}
