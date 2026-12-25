// SPDX-License-Identifier: MIT OR Apache-2.0
//! The PPS link: one transaction per 25 ms slot, so a tick never skips a beat.
//!
//! The module NACKs a transaction addressed right after another one ended, so
//! no two transactions ever run back to back. [`SCHEDULE`] gives each 25 ms
//! slot one purpose; per 100 ms tick:
//!
//! | Slot | Purpose | Transaction |
//! |---|---|---|
//! | 0 | [`Slot::Command`] | write the setpoints (or ENABLE = 0, if a disable is due) |
//! | 1 | [`Slot::Read`] | read the bank `0x04..=0x1F` |
//! | 2 | [`Slot::Enable`] | write ENABLE, only if the bank disagrees with the setpoint |
//! | 3 | [`Slot::Read`] | read the bank |
//!
//! So a command reaches the module within one tick, a reading is never older
//! than 50 ms, and every write is verified by the next read. The spacing is
//! enforced, not assumed: a stalled executor skips slots ([`next_slot_start`])
//! instead of running them back to back, and the board's power read, which
//! shares the bus, takes a slot of its own once a second ([`Slot::Aux`]). The output is only
//! enabled once the bank shows the commanded setpoints: the module applies them
//! whether or not it is enabled, so enabling first would run the old ones.
//!
//! The loop never stops. A failing link is reported as an episode (first error,
//! then once a second, then recovery); a module that never answered is probed
//! once a second rather than at the slot rate.
use embassy_time::{Duration, Instant, Timer};

use crate::driver::pps::{ADDRESS, PpsBank, PpsDriver};
pub use crate::driver::pps::{PpsError, PpsRunningMode};
use crate::io::pps_plan::{Held, Planner, Transaction};
use crate::io::pps_plan::{PPS_MIN_GAP_MS, next_slot_start, slot_at};
pub use crate::io::pps_plan::{PPS_SLOT_MS, PPS_TICK_MS, PpsSetpoint, SCHEDULE, Slot};
use crate::io::shared_i2c::SharedI2cBus;

/// One bank read, as the consumer sees it.
pub struct PpsReadings {
    pub voltage: f32,
    pub current: f32,
    pub temperature: f32,
    pub input_voltage: f32,
    pub running_mode: PpsRunningMode,
    /// ENABLE and the setpoints as the module holds them.
    pub enabled: bool,
    pub voltage_set: f32,
    pub current_set: f32,
    /// The module holds exactly the setpoints this loop last wrote. False
    /// after a module reset (they read 0) until the next write lands.
    pub delivered: bool,
    /// The module refreshed its measurements since the previous read. A read
    /// that is not fresh repeats old measurements.
    pub fresh: bool,
    /// Readings rejected as implausible since boot.
    pub rejected: u32,
}

pub struct PpsResources {
    pub i2c: &'static SharedI2cBus,
    /// The board's USB-power read ([`crate::board::usb_powered`]) on the same
    /// bus, once a second in its own slot: `Some(on_usb)`, or `None` when the
    /// PMIC did not answer. Store it and return; it runs inside the PPS loop.
    pub on_usb_power: Option<fn(Option<bool>)>,
}

/// Period of the probe while the module has never answered.
const PROBE_PERIOD: Duration = Duration::from_secs(1);
/// How often an ongoing error episode is reported.
const EPISODE_REPORT: Duration = Duration::from_secs(1);
/// How often the link reports its transaction count, so a quiet log proves a
/// live link rather than a stopped loop.
const SUMMARY_PERIOD: Duration = Duration::from_secs(60);

/// Error episodes: every error is counted, the first and the end are logged
/// at once, an ongoing one once a second.
struct Link {
    errors: u32,
    since: Instant,
    reported: Instant,
    /// Transactions and failures in the current summary window.
    done: u32,
    failed: u32,
    window: Instant,
}

impl Link {
    fn new() -> Self {
        Self {
            errors: 0,
            since: Instant::now(),
            reported: Instant::now(),
            done: 0,
            failed: 0,
            window: Instant::now(),
        }
    }

    fn summarize(&mut self) {
        let span = self.window.elapsed();
        if span >= SUMMARY_PERIOD {
            log::info!(
                "PPS link: {} transactions, {} failed in {} s",
                self.done,
                self.failed,
                span.as_secs()
            );
            self.done = 0;
            self.failed = 0;
            self.window = Instant::now();
        }
    }

    fn ok(&mut self) {
        self.done += 1;
        if self.errors > 0 {
            log::warn!(
                "PPS link recovered: {} errors over {} ms",
                self.errors,
                self.since.elapsed().as_millis()
            );
            self.errors = 0;
        }
    }

    fn failed(&mut self, op: &str, err: &PpsError) {
        self.done += 1;
        self.failed += 1;
        let now = Instant::now();
        if self.errors == 0 {
            log::warn!("PPS link: {} failed: {}", op, err);
            self.since = now;
            self.reported = now;
        } else if now - self.reported >= EPISODE_REPORT {
            log::warn!(
                "PPS link failing: {} errors in {} ms, last {}: {}",
                self.errors + 1,
                (now - self.since).as_millis(),
                op,
                err
            );
            self.reported = now;
        }
        self.errors += 1;
    }
}

/// The planner plus what the consumer needs beyond it: the last bank (for
/// FLAG) and the rejected-reading count.
struct Mirror {
    planner: Planner,
    bank: Option<PpsBank>,
    rejected: u32,
}

impl Mirror {
    const fn new() -> Self {
        Self {
            planner: Planner::new(),
            bank: None,
            rejected: 0,
        }
    }

    /// Run `t` and fold its outcome in. A rejected reading is not a link
    /// failure: the module answered, the sample did not pass.
    async fn run(
        &mut self,
        pps: &mut PpsDriver,
        t: Transaction,
        on_read: fn(&PpsReadings),
    ) -> Result<(), PpsError> {
        match t {
            Transaction::Setpoints { voltage, current } => {
                pps.write_setpoints(voltage, current).await?;
                self.planner.wrote(voltage, current);
            }
            Transaction::Enable(on) => pps.write_enable(on).await?,
            Transaction::Read => match pps.read_bank().await {
                Ok(b) => {
                    let held = Held {
                        enabled: b.enabled,
                        voltage_set: b.voltage_set,
                        current_set: b.current_set,
                    };
                    on_read(&PpsReadings {
                        voltage: b.voltage,
                        current: b.current,
                        temperature: b.temperature,
                        input_voltage: b.input_voltage,
                        running_mode: b.running_mode,
                        enabled: b.enabled,
                        voltage_set: b.voltage_set,
                        current_set: b.current_set,
                        delivered: self.planner.holds(&held),
                        fresh: self.bank.is_none_or(|prev| prev.flag != b.flag),
                        rejected: self.rejected,
                    });
                    self.planner.read(held);
                    self.bank = Some(b);
                }
                Err(e) if e.is_transient() => {
                    self.rejected = self.rejected.saturating_add(1);
                    log::warn!("PPS reading rejected ({} total): {}", self.rejected, e);
                }
                Err(e) => return Err(e),
            },
        }
        Ok(())
    }
}

pub async fn pps_loop(
    resources: PpsResources,
    on_read: fn(&PpsReadings),
    get_setpoint: fn() -> PpsSetpoint,
) -> ! {
    let mut pps = PpsDriver::new(resources.i2c, ADDRESS);
    let mut link = Link::new();

    loop {
        match pps.probe().await {
            Ok(id) => {
                log::info!("PPS module id {:#06x} at address {:#04x}", id, ADDRESS);
                break;
            }
            Err(e) => link.failed("probe", &e),
        }
        // No module, no slot grid yet: the power read still runs, spaced
        // from the probe, so a board without one still knows its hookup.
        if let Some(report) = resources.on_usb_power {
            Timer::after(Duration::from_millis(PPS_MIN_GAP_MS)).await;
            report(crate::board::usb_powered(resources.i2c).await.ok());
        }
        Timer::after(PROBE_PERIOD).await;
    }
    link.ok();

    let mut mirror = Mirror::new();
    let mut start = Instant::now();
    let (mut tick, mut next) = (0u32, 0usize);
    loop {
        let slot = slot_at(tick, next, resources.on_usb_power.is_some());
        next = (next + 1) % SCHEDULE.len();
        if next == 0 {
            tick = tick.wrapping_add(1);
        }
        if slot == Slot::Aux {
            if let Some(report) = resources.on_usb_power {
                report(crate::board::usb_powered(resources.i2c).await.ok());
            }
        } else if let Some(t) = mirror.planner.plan(slot, &get_setpoint()) {
            // Nothing due: no transaction, so no evidence about the link either way.
            match mirror.run(&mut pps, t, on_read).await {
                Ok(()) => link.ok(),
                Err(e) => link.failed(t.name(), &e),
            }
        }
        link.summarize();
        start = Instant::from_micros(next_slot_start(
            start.as_micros(),
            Instant::now().as_micros(),
        ));
        Timer::at(start).await;
    }
}
