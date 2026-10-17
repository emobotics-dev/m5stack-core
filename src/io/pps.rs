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

/// What a slot is for. A slot runs at most one transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Deliver the command: the setpoints, or ENABLE = 0 if a disable is due.
    Command,
    /// Read the bank back.
    Read,
    /// Correct ENABLE if the bank disagrees with the setpoint.
    Enable,
}

/// One tick. Every write is followed by a read, and reads alternate with
/// writes, so nothing is ever addressed right after another transaction.
pub const SCHEDULE: [Slot; 4] = [Slot::Command, Slot::Read, Slot::Enable, Slot::Read];

/// A tick: one pass through [`SCHEDULE`].
pub const PPS_TICK_MS: u64 = PPS_SLOT_MS * SCHEDULE.len() as u64;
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

/// The one transaction a slot decided on.
#[derive(Clone, Copy, Debug)]
enum Transaction {
    Setpoints { voltage: f32, current: f32 },
    Enable(bool),
    Read,
}

impl Transaction {
    fn name(&self) -> &'static str {
        match self {
            Transaction::Setpoints { .. } => "setpoints",
            Transaction::Enable(true) => "enable",
            Transaction::Enable(false) => "disable",
            Transaction::Read => "read",
        }
    }
}

/// What the loop knows about the module: its last bank read and what this
/// loop last wrote to it.
struct Mirror {
    bank: Option<PpsBank>,
    written: Option<(f32, f32)>,
    rejected: u32,
}

impl Mirror {
    const fn new() -> Self {
        Self {
            bank: None,
            written: None,
            rejected: 0,
        }
    }

    /// The bank holds exactly the setpoints last written, compared bit for bit.
    fn holds(&self, bank: &PpsBank) -> bool {
        self.written.is_some_and(|(v, i)| {
            bank.voltage_set.to_bits() == v.to_bits() && bank.current_set.to_bits() == i.to_bits()
        })
    }

    /// ENABLE = 0 is due whenever it is asked for and not known to be done.
    fn disable_due(&self, sp: &PpsSetpoint) -> bool {
        sp.enabled == Some(false) && self.bank.is_none_or(|b| b.enabled)
    }

    /// ENABLE = 1 only once the module holds what was last written. Not the
    /// latest setpoint: that moves every tick while charging, so it may never
    /// match.
    fn enable_due(&self, sp: &PpsSetpoint) -> bool {
        sp.enabled == Some(true) && self.bank.is_some_and(|b| !b.enabled && self.holds(&b))
    }

    /// The transaction for `slot`, or none if nothing is due. No I/O.
    fn plan(&self, slot: Slot, sp: &PpsSetpoint) -> Option<Transaction> {
        match slot {
            Slot::Read => Some(Transaction::Read),
            // A disable takes the first write slot it can get.
            Slot::Command | Slot::Enable if self.disable_due(sp) => {
                Some(Transaction::Enable(false))
            }
            Slot::Command if sp.voltage.is_finite() && sp.current.is_finite() => {
                Some(Transaction::Setpoints {
                    voltage: sp.voltage,
                    current: sp.current,
                })
            }
            Slot::Enable if self.enable_due(sp) => Some(Transaction::Enable(true)),
            Slot::Command | Slot::Enable => None,
        }
    }

    /// Run `t` and fold its outcome into the mirror. A rejected reading is not a
    /// link failure: the module answered, the sample did not pass.
    async fn run(
        &mut self,
        pps: &mut PpsDriver,
        t: Transaction,
        on_read: fn(&PpsReadings),
    ) -> Result<(), PpsError> {
        match t {
            Transaction::Setpoints { voltage, current } => {
                pps.write_setpoints(voltage, current).await?;
                self.written = Some((voltage, current));
            }
            Transaction::Enable(on) => pps.write_enable(on).await?,
            Transaction::Read => match pps.read_bank().await {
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
                        delivered: self.holds(&b),
                        fresh: self.bank.is_none_or(|prev| prev.flag != b.flag),
                        rejected: self.rejected,
                    });
                    self.bank = Some(b);
                }
                Err(e) if e.is_transient() => {
                    self.rejected = self.rejected.saturating_add(1);
                    warn!("PPS reading rejected ({} total): {}", self.rejected, e);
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
                info!("PPS module id {:#06x} at address {:#04x}", id, ADDRESS);
                break;
            }
            Err(e) => link.failed("probe", &e),
        }
        Timer::after(PROBE_PERIOD).await;
    }
    link.ok();

    let mut mirror = Mirror::new();
    let mut ticker = Ticker::every(Duration::from_millis(PPS_SLOT_MS));
    let mut next = 0;
    loop {
        let slot = SCHEDULE[next];
        next = (next + 1) % SCHEDULE.len();
        // Nothing due: no transaction, so no evidence about the link either way.
        if let Some(t) = mirror.plan(slot, &get_setpoint()) {
            match mirror.run(&mut pps, t, on_read).await {
                Ok(()) => link.ok(),
                Err(e) => link.failed(t.name(), &e),
            }
        }
        link.summarize();
        ticker.next().await;
    }
}
