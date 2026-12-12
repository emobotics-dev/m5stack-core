// SPDX-License-Identifier: MIT OR Apache-2.0
//! Do the examples' panics reach the console? Boots, logs a line, then panics:
//! the harness must see `[PANIC] ... asked to by probe_panic`.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(_spawner: Spawner) {
    common::boot!(_board, Default);
    log::info!("[panic] about to panic");
    Timer::after(Duration::from_millis(100)).await;
    panic!("asked to by probe_panic");
}
