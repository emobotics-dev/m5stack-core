// SPDX-License-Identifier: MIT OR Apache-2.0
//! Drives [`pps_loop`] against whatever is at 0x35, so the PPS path is
//! testable here rather than only under a consumer's firmware (#78).
//!
//! No module needed: on an empty bus the loop probes once a second and logs a
//! failing-link episode; it never returns. With a module fitted it logs every
//! bank read.
//!
//! Read-only by construction: a NaN setpoint and `enabled: None` issue no
//! write, so this cannot command a supply that *is* fitted.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

use embassy_executor::Spawner;
use m5stack_core::io::pps::{PpsReadings, PpsResources, PpsSetpoint, pps_loop};

esp_bootloader_esp_idf::esp_app_desc!();

fn on_read(r: &PpsReadings) {
    log::info!(
        "PPS out={:.3} V {:.3} A  in={:.3} V  temp={:.1} C  mode={:?}  en={} set={:.3} V {:.3} A delivered={}  fresh={}  rejected={}",
        r.voltage,
        r.current,
        r.input_voltage,
        r.temperature,
        r.running_mode,
        r.enabled,
        r.voltage_set,
        r.current_set,
        r.delivered,
        r.fresh,
        r.rejected
    );
}

fn get_setpoint() -> PpsSetpoint {
    PpsSetpoint {
        voltage: f32::NAN,
        current: f32::NAN,
        enabled: None,
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(spawner, board, Default);

    let i2c = common::board::init_i2c_shared(board.i2c0);

    log::info!("probe_pps: driving pps_loop at 0x35 (no module needed)");

    pps_loop(
        PpsResources {
            i2c,
            on_usb_power: None,
        },
        on_read,
        get_setpoint,
    )
    .await
}
