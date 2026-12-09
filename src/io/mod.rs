// SPDX-License-Identifier: MIT OR Apache-2.0

/// What input model a board exposes, so a consumer can install the matching
/// LVGL indev (keypad vs pointer) instead of assuming three buttons (#32 I2).
/// This is a *capability descriptor* only — it carries no app vocabulary
/// (no nav/semantic meaning); see [`buttons::ButtonEvent`] for the I1 event
/// contract and [`input_caps`] to query the running board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputCaps {
    /// Discrete buttons (Fire27: three front-panel buttons). Drive an LVGL
    /// KEYPAD/ENCODER indev from the [`buttons::ButtonEvent`] stream.
    Keypad { buttons: u8 },
    /// A touch panel of the given pixel size (CoreS3: FT6336U). Drive an LVGL
    /// POINTER indev from `driver::ft6336u::read_touch`, or the zone-emulated
    /// [`touch_buttons::TouchButtons`] keypad stream.
    Pointer { width: u16, height: u16 },
}

/// The running board's input capability (#32 I2). Fire27 reports a 3-button
/// keypad; CoreS3 reports its touch-panel size. Lets a view install the right
/// indev without hardcoding the board.
#[cfg(target_os = "none")]
pub const fn input_caps() -> InputCaps {
    #[cfg(feature = "fire27")]
    {
        InputCaps::Keypad { buttons: 3 }
    }
    #[cfg(feature = "cores3")]
    {
        InputCaps::Pointer {
            width: crate::board::SCREEN_W,
            height: crate::board::SCREEN_H,
        }
    }
}

#[cfg(target_os = "none")]
pub mod buttons;
#[cfg(target_os = "none")]
pub mod console;
/// Hardware-free, so it is tested on the host; its only user is `console`.
#[cfg(any(target_os = "none", test))]
pub mod console_flush;
/// Hardware-free: builds and is tested on the host too.
pub mod console_line;
/// Hardware-free, so it is tested on the host; its only user is `console`, so
/// a non-test host build has nothing to compile it for.
#[cfg(any(target_os = "none", test))]
pub mod console_ring;
/// Hardware-free: the console's tap, tested on the host. Public because a
/// consumer implements its trait; the slot is the console's own.
#[cfg(any(all(target_os = "none", feature = "console-serial"), test))]
pub mod console_tap;
#[cfg(target_os = "none")]
pub mod ow_temp;
/// Hardware-free: builds and is tested on the host too.
pub mod panic_crumb;
/// Hardware-free: builds and is tested on the host too.
pub mod pmic;
#[cfg(target_os = "none")]
pub mod pps;
/// Hardware-free: builds and is tested on the host too.
pub mod pps_plan;
#[cfg(target_os = "none")]
pub mod rpm;
#[cfg(all(target_os = "none", feature = "serial-cmd"))]
pub mod serial_cmd;
#[cfg(target_os = "none")]
pub mod shared_i2c;
#[cfg(target_os = "none")]
pub mod touch_buttons;
#[cfg(target_os = "none")]
pub mod watchdog;
