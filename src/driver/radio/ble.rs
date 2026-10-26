// SPDX-License-Identifier: MIT OR Apache-2.0
//! BLE radio driver wrapper around `esp-radio`.
//!
//! Initializes the ESP32/ESP32-S3 radio coprocessor and returns a
//! `BleConnector` for use with the `trouble-host` BLE stack.
//!
//! Ref: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/bluetooth/index.html>
use esp_hal::peripherals::BT;
use esp_radio::ble::{
    Config, InvalidConfigError,
    controller::{BleConnector, BleInitError},
};
use thiserror_no_std::Error;

#[derive(Debug, Error)]
pub enum RadioError {
    #[error("Failed to initialize BLE controller")]
    BleInitError(#[from] BleInitError),

    #[error("Failed to initialize BLE controller")]
    BleConfigError(#[from] InvalidConfigError),
}

pub struct BleRadio {
    pub ble_connector: BleConnector<'static>,
}

/// What the stack runs on the controller at once, beyond its scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BleUse {
    /// An advertising set next to the scan.
    pub advertise: bool,
    /// Simultaneous connections.
    pub connections: u8,
}

impl BleUse {
    /// esp-radio's `max_connections` for this use. ESP32 feeds it to
    /// `ble_max_conn`, ESP32-S3 to `ble_max_act`: one pool for the scan, every
    /// advertising set and every connection, so an advert needs its own slot.
    pub const fn max_connections(self) -> u8 {
        let connections = if self.connections == 0 {
            1
        } else {
            self.connections
        };
        if cfg!(feature = "cores3") {
            1 + self.advertise as u8 + self.connections
        } else {
            connections
        }
    }
}

impl BleRadio {
    /// Initialize BLE in scan-only mode with minimal buffer footprint.
    ///
    /// esp-radio's `Config::default()` sizes the BT-controller blob for
    /// `max_connections=6` and `scan_duplicate_list_count=100`. On ESP32-S3
    /// that defaults to ~36 KB of heap, which doesn't fit alongside LVGL on
    /// cores3 (56 KB heap). Our use case is passive scanning of Victron
    /// advertisements — we never open a connection, and only a handful of
    /// distinct advertisers exist on the bus.
    ///
    /// `max_connections=1` is the minimum the controller accepts. Setting
    /// it to 1 shrinks the per-connection static state. Combined with a
    /// 10-entry duplicate-filter (the spec minimum, range 10–1000), this
    /// frees ~10 KB on ESP32-S3 and a smaller amount on ESP32.
    pub fn new(bt: BT<'static>) -> Result<Self, RadioError> {
        Self::with_use(bt, BleUse::default())
    }

    /// Like [`new`](Self::new), sized for `ble_use` on top of the scan. On
    /// ESP32-S3 an advertiser on the scan-only controller gets HCI Memory
    /// Capacity Exceeded from every `LE Set Advertising Parameters`.
    pub fn with_use(bt: BT<'static>, ble_use: BleUse) -> Result<Self, RadioError> {
        // task_stack_size: BLE controller's own task stack (esp-radio default
        // is 4096 B). The HIL hit a stack-guard watchpoint in
        // `ld_sscan_frm_cbk` (controller's scan-frame callback): SP within
        // 32 B of the per-task guard while a `r_rwbtdm_isr_wrapper` was
        // nesting on top. Sized so the controller's deepest ISR-nested path
        // has room without resizing the main task stack region (pinned at
        // [28, 80] KB by ESP_HAL_CONFIG_MAIN_STACK_*).
        //
        // 10 KB, not 8: a consumer measured 7120 B of 8272 on fire27, leaving
        // 1152 B before that guard. 10 KB restores the ~69% the 8 KB choice
        // had when it was made. Not more, because it costs heap, and fire27
        // already fails LVGL pool allocations on contiguity, not capacity.
        let cfg = Config::default()
            .with_task_priority(10)
            .with_max_connections(ble_use.max_connections())
            .with_scan_duplicate_list_count(10)
            .with_task_stack_size(10240);
        let ble_connector = BleConnector::new(bt, cfg)?;

        Ok(Self { ble_connector })
    }
}
