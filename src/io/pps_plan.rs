// SPDX-License-Identifier: MIT OR Apache-2.0
//! What each PPS slot does, decided without I/O.
//!
//! Hardware-free on purpose: it compiles on the host, where `cargo test` runs
//! the tests below. [`crate::io::pps`] executes what [`Planner::plan`] picks.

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

/// One tick. Every write slot is followed by a read slot, so each write is
/// verified before the next one, and no slot is ever back to back with
/// another transaction: they are [`PPS_SLOT_MS`] apart.
pub const SCHEDULE: [Slot; 4] = [Slot::Command, Slot::Read, Slot::Enable, Slot::Read];

/// A tick: one pass through [`SCHEDULE`].
pub const PPS_TICK_MS: u64 = PPS_SLOT_MS * SCHEDULE.len() as u64;

/// What the module should hold. Sampled every slot.
#[derive(Clone, Copy, Debug)]
pub struct PpsSetpoint {
    /// Not written while either is NaN: no value is better than a stale one.
    pub voltage: f32,
    pub current: f32,
    /// `None` leaves ENABLE as it is.
    pub enabled: Option<bool>,
}

/// The part of a bank read that planning depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub enabled: bool,
    pub voltage_set: f32,
    pub current_set: f32,
}

/// The one transaction a slot decided on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transaction {
    Setpoints { voltage: f32, current: f32 },
    Enable(bool),
    Read,
}

impl Transaction {
    pub fn name(&self) -> &'static str {
        match self {
            Transaction::Setpoints { .. } => "setpoints",
            Transaction::Enable(true) => "enable",
            Transaction::Enable(false) => "disable",
            Transaction::Read => "read",
        }
    }
}

/// What the loop knows: the module's last bank read and what it last wrote.
#[derive(Clone, Copy, Debug, Default)]
pub struct Planner {
    held: Option<Held>,
    written: Option<(f32, f32)>,
}

impl Planner {
    pub const fn new() -> Self {
        Self {
            held: None,
            written: None,
        }
    }

    /// A setpoint write succeeded.
    pub fn wrote(&mut self, voltage: f32, current: f32) {
        self.written = Some((voltage, current));
    }

    /// A bank read succeeded.
    pub fn read(&mut self, held: Held) {
        self.held = Some(held);
    }

    /// `held` contains exactly the setpoints last written, bit for bit.
    pub fn holds(&self, held: &Held) -> bool {
        self.written.is_some_and(|(v, i)| {
            held.voltage_set.to_bits() == v.to_bits() && held.current_set.to_bits() == i.to_bits()
        })
    }

    /// ENABLE = 0 is due whenever it is asked for and not known to be done.
    fn disable_due(&self, sp: &PpsSetpoint) -> bool {
        sp.enabled == Some(false) && self.held.is_none_or(|h| h.enabled)
    }

    /// ENABLE = 1 only once the module holds what was last written. Not the
    /// latest setpoint: that moves every tick while charging, so it may never
    /// match.
    fn enable_due(&self, sp: &PpsSetpoint) -> bool {
        sp.enabled == Some(true) && self.held.is_some_and(|h| !h.enabled && self.holds(&h))
    }

    /// The transaction for `slot`, or none if nothing is due.
    pub fn plan(&self, slot: Slot, sp: &PpsSetpoint) -> Option<Transaction> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: PpsSetpoint = PpsSetpoint {
        voltage: 27.0,
        current: 1.5,
        enabled: Some(true),
    };
    const OFF: PpsSetpoint = PpsSetpoint {
        voltage: 0.0,
        current: 0.0,
        enabled: Some(false),
    };

    fn held(enabled: bool, voltage_set: f32, current_set: f32) -> Held {
        Held {
            enabled,
            voltage_set,
            current_set,
        }
    }

    #[test]
    fn every_write_slot_is_followed_by_a_read() {
        for (i, slot) in SCHEDULE.iter().enumerate() {
            let next = SCHEDULE[(i + 1) % SCHEDULE.len()];
            if *slot != Slot::Read {
                assert_eq!(
                    next,
                    Slot::Read,
                    "slot {i} ({slot:?}) is not verified by the next one"
                );
            }
        }
        assert_eq!(PPS_TICK_MS, 100);
    }

    #[test]
    fn read_slots_always_read() {
        let p = Planner::new();
        for sp in [
            ON,
            OFF,
            PpsSetpoint {
                voltage: f32::NAN,
                current: f32::NAN,
                enabled: None,
            },
        ] {
            assert_eq!(p.plan(Slot::Read, &sp), Some(Transaction::Read));
        }
    }

    #[test]
    fn a_disable_takes_both_write_slots_even_before_any_read() {
        let mut p = Planner::new();
        assert_eq!(
            p.plan(Slot::Command, &OFF),
            Some(Transaction::Enable(false))
        );
        assert_eq!(p.plan(Slot::Enable, &OFF), Some(Transaction::Enable(false)));
        p.read(held(true, 27.0, 1.5));
        assert_eq!(
            p.plan(Slot::Command, &OFF),
            Some(Transaction::Enable(false)),
            "still enabled"
        );
        p.read(held(false, 27.0, 1.5));
        assert_eq!(
            p.plan(Slot::Enable, &OFF),
            None,
            "done, nothing more to send"
        );
        assert_eq!(
            p.plan(Slot::Command, &OFF),
            Some(Transaction::Setpoints {
                voltage: 0.0,
                current: 0.0
            }),
            "once off, the command slot writes the setpoints again"
        );
    }

    #[test]
    fn nan_setpoints_are_never_written() {
        let p = Planner::new();
        for (voltage, current) in [
            (f32::NAN, 1.0),
            (27.0, f32::NAN),
            (f32::NAN, f32::NAN),
            (f32::INFINITY, 1.0),
        ] {
            let sp = PpsSetpoint {
                voltage,
                current,
                enabled: None,
            };
            assert_eq!(p.plan(Slot::Command, &sp), None, "{voltage} V {current} A");
        }
    }

    #[test]
    fn enable_waits_for_the_bank_to_hold_what_was_written() {
        let mut p = Planner::new();
        assert_eq!(p.plan(Slot::Enable, &ON), None, "nothing read yet");
        p.wrote(27.0, 1.5);
        p.read(held(false, 0.0, 0.0));
        assert_eq!(p.plan(Slot::Enable, &ON), None, "the write has not landed");
        p.read(held(false, 27.0, 1.5));
        assert_eq!(p.plan(Slot::Enable, &ON), Some(Transaction::Enable(true)));
        p.read(held(true, 27.0, 1.5));
        assert_eq!(p.plan(Slot::Enable, &ON), None, "already enabled");
    }

    /// Charging moves the current every tick; enabling against the latest value
    /// could wait forever after a module reset.
    #[test]
    fn enable_compares_with_the_last_write_not_the_latest_setpoint() {
        let mut p = Planner::new();
        p.wrote(27.0, 1.5);
        p.read(held(false, 27.0, 1.5));
        let moved = PpsSetpoint { current: 1.6, ..ON };
        assert_eq!(
            p.plan(Slot::Enable, &moved),
            Some(Transaction::Enable(true))
        );
    }

    #[test]
    fn enable_none_never_touches_enable() {
        let mut p = Planner::new();
        let hands_off = PpsSetpoint {
            voltage: 27.0,
            current: 1.5,
            enabled: None,
        };
        p.wrote(27.0, 1.5);
        for h in [held(false, 27.0, 1.5), held(true, 27.0, 1.5)] {
            p.read(h);
            assert_eq!(p.plan(Slot::Enable, &hands_off), None);
            assert_eq!(
                p.plan(Slot::Command, &hands_off),
                Some(Transaction::Setpoints {
                    voltage: 27.0,
                    current: 1.5
                })
            );
        }
    }

    #[test]
    fn holds_compares_bits_not_closeness() {
        let mut p = Planner::new();
        p.wrote(27.0, 1.5);
        assert!(p.holds(&held(false, 27.0, 1.5)));
        assert!(!p.holds(&held(false, 27.0, 1.5 + f32::EPSILON)));
        assert!(
            !Planner::new().holds(&held(false, 27.0, 1.5)),
            "nothing written yet"
        );
    }
}
