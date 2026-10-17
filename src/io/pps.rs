// SPDX-License-Identifier: MIT OR Apache-2.0
//! The PPS link: one transaction per 25 ms slot, so a tick never skips a beat.
//!
//! The module NACKs a transaction addressed right after another one ended, so
//! no two transactions ever run back to back. Each 100 ms tick has four slots:
//!
//! | Slot | Transaction |
//! |---|---|
//! | 0 | write the setpoints (or ENABLE = 0, if a disable is due) |
//! | 1 | read the bank `0x04..=0x1F` |
//! | 2 | write ENABLE, only if the bank disagrees with the setpoint |
//! | 3 | read the bank |
//!
//! So a command reaches the module within one tick, a reading is never older
//! than 50 ms, and every write is verified by the next read. The output is only
//! enabled once the bank shows the commanded setpoints: the module applies them
//! whether or not it is enabled, so enabling first would run the old ones.
//!
//! The loop never stops. A failing link is reported as an episode (first error,
//! then once a second, then recovery); a module that never answered is probed
//! once a second rather than at the slot rate.
use embassy_time::{Duration, Instant, Ticker, Timer};

use crate::driver::pps::{ADDRESS, PpsBank, PpsDriver};
pub use crate::driver::pps::{PpsError, PpsRunningMode};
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

/// What the module should hold. Sampled every slot.
#[derive(Clone, Copy)]
pub struct PpsSetpoint {
    /// Not written while either is NaN: no value is better than a stale one.
    pub voltage: f32,
    pub current: f32,
    /// `None` leaves ENABLE as it is.
    pub enabled: Option<bool>,
}

pub struct PpsResources {
    pub i2c: &'static SharedI2cBus,
}

/// Slot length. A slot holds one transaction of at most ~1 ms; the rest is the
/// gap the module needs before it answers the next one.
pub const PPS_SLOT_MS: u64 = 25;
const SLOTS_PER_TICK: u32 = 4;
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
            info!(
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
            warn!(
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
            warn!("PPS link: {} failed: {}", op, err);
            self.since = now;
            self.reported = now;
        } else if now - self.reported >= EPISODE_REPORT {
            warn!(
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

/// ENABLE = 0 is due whenever it is asked for and not known to be done.
fn disable_due(sp: &PpsSetpoint, bank: Option<&PpsBank>) -> bool {
    sp.enabled == Some(false) && bank.is_none_or(|b| b.enabled)
}

/// The bank holds exactly the setpoints last written, compared bit for bit.
fn holds(bank: &PpsBank, written: Option<(f32, f32)>) -> bool {
    written.is_some_and(|(v, i)| {
        bank.voltage_set.to_bits() == v.to_bits() && bank.current_set.to_bits() == i.to_bits()
    })
}

/// ENABLE = 1 only once the module holds what was last written. Not the latest
/// setpoint: that moves every tick while charging, so it may never match.
fn enable_due(sp: &PpsSetpoint, bank: Option<&PpsBank>, written: Option<(f32, f32)>) -> bool {
    sp.enabled == Some(true) && bank.is_some_and(|b| !b.enabled && holds(b, written))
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
                info!("PPS module id {:#06x} at address {:#04x}", id, ADDRESS);
                break;
            }
            Err(e) => link.failed("probe", &e),
        }
        Timer::after(PROBE_PERIOD).await;
    }
    link.ok();

    let mut bank: Option<PpsBank> = None;
    let mut written: Option<(f32, f32)> = None;
    let mut rejected: u32 = 0;
    let mut ticker = Ticker::every(Duration::from_millis(PPS_SLOT_MS));
    let mut slot: u32 = 0;
    loop {
        let sp = get_setpoint();
        let result = match slot {
            0 if disable_due(&sp, bank.as_ref()) => {
                Some(pps.write_enable(false).await.map_err(|e| ("disable", e)))
            }
            0 if sp.voltage.is_finite() && sp.current.is_finite() => {
                let r = pps.write_setpoints(sp.voltage, sp.current).await;
                if r.is_ok() {
                    written = Some((sp.voltage, sp.current));
                }
                Some(r.map_err(|e| ("setpoints", e)))
            }
            2 if disable_due(&sp, bank.as_ref()) => {
                Some(pps.write_enable(false).await.map_err(|e| ("disable", e)))
            }
            2 if enable_due(&sp, bank.as_ref(), written) => {
                Some(pps.write_enable(true).await.map_err(|e| ("enable", e)))
            }
            1 | 3 => Some(match pps.read_bank().await {
                Ok(b) => {
                    on_read(&PpsReadings {
                        voltage: b.voltage,
                        current: b.current,
                        temperature: b.temperature,
                        input_voltage: b.input_voltage,
                        running_mode: b.running_mode,
                        enabled: b.enabled,
                        voltage_set: b.voltage_set,
                        current_set: b.current_set,
                        delivered: holds(&b, written),
                        fresh: bank.is_none_or(|prev| prev.flag != b.flag),
                        rejected,
                    });
                    bank = Some(b);
                    Ok(())
                }
                // The module answered: the link is fine, the sample is not.
                Err(e) if e.is_transient() => {
                    rejected = rejected.saturating_add(1);
                    warn!("PPS reading rejected ({} total): {}", rejected, e);
                    Ok(())
                }
                Err(e) => Err(("read", e)),
            }),
            // Nothing due in this slot: no transaction, so no evidence either way.
            _ => None,
        };
        match result {
            Some(Ok(())) => link.ok(),
            Some(Err((op, e))) => link.failed(op, &e),
            None => {}
        }
        link.summarize();
        slot = (slot + 1) % SLOTS_PER_TICK;
        ticker.next().await;
    }
}
