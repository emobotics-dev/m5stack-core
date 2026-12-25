// SPDX-License-Identifier: MIT OR Apache-2.0
//! WiFi STA + DHCP, by esp32-platform-radio.
//!
//! Set `WIFI_SSID`/`WIFI_PASSWORD` at build time to join a network (unset →
//! WiFi skipped, display still runs), e.g.:
//! `WIFI_SSID=ssid WIFI_PASSWORD=pw cargo +esp run --release -p demos --bin wifi_sta`
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

extern crate alloc;

use crate::common::board::{self, NAME};
use crate::common::helpers::{STRIP_BYTES, draw_panel};
use crate::common::net;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use static_cell::make_static;

// Logging and the panic print come from `common` (esp-println); the app
// descriptor is the one line the binary keeps.
esp_bootloader_esp_idf::esp_app_desc!();

/// WiFi credentials, supplied at build time. When `WIFI_SSID` is unset the bin
/// skips WiFi and just runs the display.
const WIFI_SSID: Option<&str> = option_env!("WIFI_SSID");
const WIFI_PASSWORD: Option<&str> = option_env!("WIFI_PASSWORD");

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(board, Default);

    let wifi_stack = net::join(spawner, board.wifi, WIFI_SSID, WIFI_PASSWORD);

    let (mut display, _i2c) = board::init_display(board.spi2, board.i2c0, spawner).await;

    let strip_buf: &'static mut [u8; STRIP_BYTES] = make_static!([0u8; STRIP_BYTES]);

    loop {
        let mut lines: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
        match wifi_stack.and_then(|s| s.config_v4()) {
            Some(cfg) => lines.push(alloc::format!("IP {}", cfg.address)),
            None => lines.push(alloc::string::String::from(if wifi_stack.is_some() {
                "connecting..."
            } else {
                "WiFi disabled"
            })),
        }
        let refs: alloc::vec::Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        draw_panel(&mut display, &mut strip_buf[..], NAME, "WiFi STA", &refs).await;
        Timer::after(Duration::from_millis(500)).await;
    }
}
