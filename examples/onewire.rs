// SPDX-License-Identifier: MIT OR Apache-2.0
//! DS18B20 1-Wire temperature read over RMT, by `esp32_platform::rmt::onewire` on
//! the channels this board gives it. **Fire27 only** — the CoreS3
//! has no equivalent demo (required-features = ["fire27"]).
//!
//! Wiring: DS18B20 sensors on **Port B (black)**, data line on **G26** (the
//! signal pin following VCC; the other Port-B pin, G36, is input-only and can't
//! drive the bidirectional bus). External 4.7k pull-up to 3V3 required.
//!
//! Run: `cargo +esp run --release -p demos --bin onewire`
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

extern crate alloc;

use crate::common::board::{self, NAME};
use crate::common::helpers::{STRIP_BYTES, draw_panel};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp32_platform::rmt::{
    self,
    onewire::{Ds18b20, Error, OneWire},
};
use m5stack_core::board::rmt::RmtChannels;
use static_cell::make_static;

// Logging and the panic print come from `common` (esp-println); the app
// descriptor is the one line the binary keeps.
esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    // onewire is Fire27-only (required-features), so only the fire27 arm builds.
    common::boot!(board, Default);

    let (mut display, _i2c) = board::init_display(board.spi2, board.i2c0, spawner).await;
    let strip_buf: &'static mut [u8; STRIP_BYTES] = make_static!([0u8; STRIP_BYTES]);

    log::info!("== DS18B20 1-Wire test — data on G26 (Port B / black) ==");
    let bus = RmtChannels::new(board.rmt, rmt::CLOCK)
        .map_err(Error::Config)
        .and_then(|ch| OneWire::new(ch.onewire_tx, ch.onewire_rx, board.m5bus.gpio26));
    let mut ds = match bus {
        Ok(bus) => Ds18b20::new(bus),
        Err(e) => {
            log::error!("ds18b20 init failed: {:?}", e);
            loop {
                draw_panel(
                    &mut display,
                    &mut strip_buf[..],
                    NAME,
                    "1-Wire",
                    &["init failed", "(pull-up present?)"],
                )
                .await;
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    };

    loop {
        // One pass over the readings: log each sensor and build the screen lines
        // (ROM + temperature).
        let mut sensors: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
        let header = match ds.read().await {
            Ok(readings) => {
                for r in readings {
                    log::info!("  sensor {} = {} C", r.sensor, r.celsius);
                    sensors.push(alloc::format!("{} {:.1}C", r.sensor, r.celsius));
                }
                log::info!("-> found {} DS18B20 sensor(s)", sensors.len());
                alloc::format!("{} sensor(s)", sensors.len())
            }
            Err(e) => {
                log::error!("read error: {:?}", e);
                alloc::string::String::from("read error")
            }
        };

        let mut lines: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
        lines.push(header);
        lines.extend(sensors);
        let refs: alloc::vec::Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        draw_panel(&mut display, &mut strip_buf[..], NAME, "1-Wire", &refs).await;

        Timer::after(Duration::from_secs(2)).await;
    }
}
