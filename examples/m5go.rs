// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5GO Battery Bottom: SK6812 LED bars + battery readout.
//!
//! The LED data pin is M-Bus pin 23 — GPIO15 on the Fire27, GPIO13 on the
//! CoreS3 (the BSP's `board.sk6812` resolves the right one). Battery is the
//! bottom's IP5306 on Fire27 and the onboard AXP2101 on CoreS3. On CoreS3 the
//! LED 5 V rail is off by default and enabled via the AW9523B (with the
//! shared-VBUS contention guard).
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

extern crate alloc;

use crate::common::board::{self, NAME};
use crate::common::helpers::{STRIP_BYTES, draw_panel, wheel};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_hal::rmt::PulseCode;
use esp32_platform::rmt::{
    self,
    sk6812::{Rgb, Sk6812, codes_for, paint},
};
use m5stack_core::board::rmt::{LED_BLOCKS, RmtChannels};
use static_cell::make_static;

// Logging and the panic print come from `common` (esp-println); the app
// descriptor is the one line the binary keeps.
esp_bootloader_esp_idf::esp_app_desc!();

/// The M5GO bottom's bars.
const LEDS: usize = 10;

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(board, Default);

    let (mut display, i2c) = board::init_display(board.spi2, board.i2c0, spawner).await;

    let strip_buf: &'static mut [u8; STRIP_BYTES] = make_static!([0u8; STRIP_BYTES]);

    // CoreS3 only: bring up the M-Bus 5 V rail that powers the LED bars.
    #[cfg(feature = "cores3")]
    let bus_5v_on = board::enable_bus_5v(i2c).await;

    // SK6812 LED bars on M-Bus pin 23 (board.sk6812 = GPIO15 / GPIO13).
    // Best-effort: if the bottom isn't attached, the writes go nowhere.
    let codes = make_static!([PulseCode::end_marker(); codes_for(LEDS)]);
    let mut leds = match RmtChannels::new(board.rmt, rmt::CLOCK) {
        Ok(channels) => Sk6812::new(channels.leds_tx, board.sk6812, LED_BLOCKS)
            .inspect_err(|e| log::info!("SK6812 init failed: {:?}", e))
            .ok(),
        Err(e) => {
            log::info!("RMT init failed: {:?}", e);
            None
        }
    };
    let mut led_step: u8 = 0;

    loop {
        let mut lines: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
        lines.push(alloc::string::String::from(
            board::battery_line(i2c).await.as_str(),
        ));
        #[cfg(feature = "cores3")]
        lines.push(alloc::format!(
            "5V bus: {}",
            if bus_5v_on { "ON" } else { "OFF" }
        ));
        lines.push(alloc::string::String::from("LEDs cycle on M-Bus 23"));
        let refs: alloc::vec::Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        draw_panel(&mut display, &mut strip_buf[..], NAME, "M5GO", &refs).await;

        // Rotate a colour wheel across the 10 SK6812 LEDs on the bottom.
        if let Some(leds) = leds.as_mut() {
            let mut colors = [Rgb::OFF; LEDS];
            for (i, px) in colors.iter_mut().enumerate() {
                let (r, g, b) = wheel(led_step.wrapping_add((i as u8) * 25));
                // ~1/4 brightness — comfortable behind the frosted diffusers.
                *px = Rgb::new(r >> 2, g >> 2, b >> 2);
            }
            let frame = paint(codes, &colors).expect("codes_for(LEDS) codes");
            match leds.show(frame).await {
                // Each turn of the wheel (~16 s), so a run sees a frame go out.
                Ok(()) if led_step == 0 => log::info!("SK6812 frame written"),
                Ok(()) => {}
                Err(e) => log::info!("SK6812 write failed: {:?}", e),
            }
            led_step = led_step.wrapping_add(8);
        }

        Timer::after(Duration::from_millis(500)).await;
    }
}
