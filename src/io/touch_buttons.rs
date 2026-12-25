// SPDX-License-Identifier: MIT OR Apache-2.0
//! Touch→button emulation for the CoreS3 (FT6336U).
//!
//! The CoreS3 has no physical front-panel buttons; a strip of the touch panel
//! is split into three zones emulating the classic M5Stack Left/Center/Right
//! buttons. A small state machine detects short taps (with multi-tap
//! counting) and long presses and emits the same
//! [`ButtonEvent`](crate::io::buttons::ButtonEvent) as the Fire27's physical
//! buttons ([`crate::io::buttons`]), so the application maps input events in
//! one place for both boards.
//!
//! Each contact is judged as one **stroke**, finger down to finger up, by
//! where it started and whether it stayed put. A stroke that travels more
//! than [`TouchButtonsConfig::tap_slop_px`] is a swipe and emits nothing: a
//! drag that merely crossed the strip used to fire the key it crossed. Above
//! the strip, two still taps in quick succession are a
//! [`TouchInput::DoubleTap`] ([`TouchButtons::next_input`]).

use embassy_time::{Duration, Instant, Timer};

use crate::driver::ft6336u;
use crate::io::buttons::{ButtonAction, ButtonEvent, ButtonId, ButtonTiming};
use crate::io::shared_i2c::SharedI2cBus;

pub struct TouchButtonsConfig {
    /// Touch-poll interval.
    pub poll_ms: u64,
    /// Hold time before a press becomes [`ButtonAction::Long`].
    pub long_press_ms: u64,
    /// Max gap between taps that still counts as a multi-tap. Set to `0` to
    /// disable multi-tap counting entirely: each tap emits `Short(1)` on the next
    /// poll after release (~`poll_ms`), with no counting delay — for
    /// latency-sensitive input like an encoder (#58). See
    /// [`with_timing`](Self::with_timing) /
    /// [`ButtonTiming::immediate_single_press`] for the cross-driver preset.
    pub multi_tap_ms: u64,
    /// Zone strip: touches above this Y are ignored.
    pub zone_y_min: u16,
    /// X below this is [`ButtonId::Left`].
    pub zone_x_left: u16,
    /// X below this (and ≥ `zone_x_left`) is [`ButtonId::Center`]; above,
    /// [`ButtonId::Right`].
    pub zone_x_right: u16,
    /// Travel, in px on either axis, beyond which a stroke is a swipe and
    /// emits nothing.
    pub tap_slop_px: u16,
    /// Max gap from the first tap's release to the second's touch-down for a
    /// [`TouchInput::DoubleTap`]. `0` disables it.
    pub double_tap_ms: u64,
}

/// Bottom 40 px strip (y ≥ 200) split into thirds.
impl Default for TouchButtonsConfig {
    fn default() -> Self {
        Self {
            poll_ms: 20,
            long_press_ms: 500,
            multi_tap_ms: 300,
            zone_y_min: 200,
            zone_x_left: 107,
            zone_x_right: 213,
            tap_slop_px: 24,
            double_tap_ms: 400,
        }
    }
}

impl TouchButtonsConfig {
    /// [`Default`] geometry/poll, but with the press-decoding timings taken from
    /// the cross-driver [`ButtonTiming`] — the same type and presets the Fire27
    /// physical buttons take (`ButtonResources::into_buttons_with_timing`, feature
    /// `buttons`). Use [`ButtonTiming::immediate_single_press`] for instant
    /// single-press input (an encoder).
    pub fn with_timing(timing: ButtonTiming) -> Self {
        Self {
            long_press_ms: timing.long_press_ms,
            multi_tap_ms: timing.multi_tap_ms,
            ..Self::default()
        }
    }
}

/// Everything the touch panel can mean: a key, or a double tap above the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchInput {
    Button(ButtonEvent),
    DoubleTap,
}

/// One contact, finger down to finger up.
#[derive(Clone, Copy)]
struct Stroke {
    start: (u16, u16),
    start_ms: u64,
    /// Key zone it started in; `None` = the screen above the strip.
    zone: Option<ButtonId>,
    /// Travelled past the slop at some point: a swipe, never a tap.
    moved: bool,
    long_fired: bool,
}

/// The stroke decoder: no I/O, no clock, so it is a pure function of the
/// samples it is fed.
struct Decoder {
    stroke: Option<Stroke>,
    // multi-tap state
    tap_zone: Option<ButtonId>,
    tap_count: usize,
    last_release_ms: u64,
    /// Release time of a still screen tap still waiting for its second.
    screen_tap_ms: Option<u64>,
}

impl Decoder {
    const fn new() -> Self {
        Self {
            stroke: None,
            tap_zone: None,
            tap_count: 0,
            last_release_ms: 0,
            screen_tap_ms: None,
        }
    }

    fn classify(c: &TouchButtonsConfig, (x, y): (u16, u16)) -> Option<ButtonId> {
        if y < c.zone_y_min {
            return None;
        }
        Some(if x < c.zone_x_left {
            ButtonId::Left
        } else if x < c.zone_x_right {
            ButtonId::Center
        } else {
            ButtonId::Right
        })
    }

    /// Feed one poll's sample; returns what it completed, if anything.
    fn step(
        &mut self,
        c: &TouchButtonsConfig,
        now_ms: u64,
        touch: Option<(u16, u16)>,
    ) -> Option<TouchInput> {
        if touch.is_none()
            && let Some(s) = self.stroke.take()
        {
            if s.moved || s.long_fired {
                self.screen_tap_ms = None;
                return None;
            }
            return match s.zone {
                Some(zone) => self.key_tap(zone, now_ms),
                None => self.screen_tap(c, s, now_ms),
            };
        }
        match (self.stroke.as_mut(), touch) {
            // No stroke, still no touch: flush a pending multi-tap once the
            // tap window has passed.
            (None, None) => {
                if self.tap_count > 0 && now_ms - self.last_release_ms > c.multi_tap_ms {
                    let id = self.tap_zone.take()?;
                    let count = core::mem::take(&mut self.tap_count);
                    return Some(TouchInput::Button(ButtonEvent {
                        id,
                        action: ButtonAction::Short(count),
                    }));
                }
                None
            }
            (None, Some(p)) => {
                self.stroke = Some(Stroke {
                    start: p,
                    start_ms: now_ms,
                    zone: Self::classify(c, p),
                    moved: false,
                    long_fired: false,
                });
                None
            }
            (Some(s), Some((x, y))) => {
                if x.abs_diff(s.start.0).max(y.abs_diff(s.start.1)) > c.tap_slop_px {
                    s.moved = true;
                }
                let zone = s.zone.filter(|_| !s.moved && !s.long_fired)?;
                if now_ms - s.start_ms <= c.long_press_ms {
                    return None;
                }
                s.long_fired = true;
                // A long press cancels any pending multi-tap.
                self.tap_count = 0;
                self.tap_zone = None;
                Some(TouchInput::Button(ButtonEvent {
                    id: zone,
                    action: ButtonAction::Long,
                }))
            }
            // Released: handled above.
            (Some(_), None) => None,
        }
    }

    fn key_tap(&mut self, zone: ButtonId, now_ms: u64) -> Option<TouchInput> {
        self.last_release_ms = now_ms;
        if self.tap_zone == Some(zone) {
            // Same zone — accumulate the multi-tap.
            self.tap_count += 1;
            return None;
        }
        // Different zone or first tap — flush the old zone's taps (if any),
        // start counting the new.
        let pending = self.tap_zone.replace(zone).filter(|_| self.tap_count > 0);
        let count = core::mem::replace(&mut self.tap_count, 1);
        pending.map(|id| {
            TouchInput::Button(ButtonEvent {
                id,
                action: ButtonAction::Short(count),
            })
        })
    }

    fn screen_tap(&mut self, c: &TouchButtonsConfig, s: Stroke, now_ms: u64) -> Option<TouchInput> {
        // A still hold is not a tap either.
        if c.double_tap_ms == 0 || now_ms - s.start_ms > c.long_press_ms {
            self.screen_tap_ms = None;
            return None;
        }
        match self.screen_tap_ms.take() {
            Some(first) if s.start_ms - first <= c.double_tap_ms => Some(TouchInput::DoubleTap),
            _ => {
                self.screen_tap_ms = Some(now_ms);
                None
            }
        }
    }
}

/// The emulated three-button strip. Construct once, then await
/// [`next_event`](Self::next_event) in a loop.
pub struct TouchButtons {
    i2c: &'static SharedI2cBus,
    config: TouchButtonsConfig,
    /// FT6336U probed and answering (it may need AXP2101 power-up time).
    probed: bool,
    decoder: Decoder,
}

impl TouchButtons {
    /// Construct with the cross-driver [`ButtonTiming`] (default geometry/poll) —
    /// the touch-side counterpart of `ButtonResources::into_buttons_with_timing`
    /// (feature `buttons`). Shorthand for
    /// `new(i2c, TouchButtonsConfig::with_timing(timing))`.
    pub fn with_timing(i2c: &'static SharedI2cBus, timing: ButtonTiming) -> Self {
        Self::new(i2c, TouchButtonsConfig::with_timing(timing))
    }

    pub fn new(i2c: &'static SharedI2cBus, config: TouchButtonsConfig) -> Self {
        Self {
            i2c,
            config,
            probed: false,
            decoder: Decoder::new(),
        }
    }

    /// Wait for the FT6336U to appear on the bus (first call only — the
    /// controller may need AXP2101 power-up time after a cold boot).
    async fn probe(&mut self) {
        let mut attempts = 0u32;
        loop {
            match ft6336u::read_touch(self.i2c).await {
                Ok(_) => {
                    log::info!("FT6336U found at 0x{:02X}", ft6336u::ADDR);
                    self.probed = true;
                    return;
                }
                Err(e) => {
                    attempts += 1;
                    if attempts <= 3 || attempts.is_multiple_of(50) {
                        log::warn!("FT6336U probe #{}: {:?}", attempts, e);
                    }
                }
            }
            Timer::after(Duration::from_millis(100)).await;
        }
    }

    /// Poll the touch controller until a stroke completes a key or a double
    /// tap. Stroke state persists across calls, so awaiting this in a loop
    /// loses no events.
    pub async fn next_input(&mut self) -> TouchInput {
        if !self.probed {
            self.probe().await;
        }
        loop {
            Timer::after(Duration::from_millis(self.config.poll_ms)).await;
            let touch = match ft6336u::read_touch(self.i2c).await {
                Ok(t) => t,
                Err(e) => {
                    log::warn!("touch I2C err: {:?}", e);
                    continue;
                }
            };
            if let Some(input) = self
                .decoder
                .step(&self.config, Instant::now().as_millis(), touch)
            {
                return input;
            }
        }
    }

    /// [`next_input`](Self::next_input), keys only: a double tap is dropped.
    pub async fn next_event(&mut self) -> ButtonEvent {
        loop {
            if let TouchInput::Button(e) = self.next_input().await {
                return e;
            }
        }
    }
}
