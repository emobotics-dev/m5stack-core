// SPDX-License-Identifier: MIT OR Apache-2.0
//! What each PPS slot does, decided without I/O.
//!
//! Hardware-free on purpose: it compiles on the host, where `cargo test` runs
//! the tests below. [`crate::io::pps`] executes what [`Planner::plan`] picks.

/// Slot length. A slot holds one transaction of at most ~1 ms; the rest is the
/// gap the module needs before it answers the next one.
pub const PPS_SLOT_MS: u64 = 25;

/// The least time from the end of one transaction to the start of the next:
/// the module NACKs one addressed right after another. A slot's transaction
/// ends ~1 ms in, so on time the slot grid keeps this with room to spare.
pub const PPS_MIN_GAP_MS: u64 = PPS_SLOT_MS - 2;

/// When the next slot starts, in µs, given when this one started and when its
/// transaction ended (`end == start` without one). On time that is the next
/// grid point. Late, a stalled executor, it is a full [`PPS_MIN_GAP_MS`] after
/// the end: missed slots are skipped, never run back to back to catch up.
pub fn next_slot_start(start_us: u64, end_us: u64) -> u64 {
    (start_us + PPS_SLOT_MS * 1000).max(end_us + PPS_MIN_GAP_MS * 1000)
}

/// Every this many ticks, the tick's second read becomes the [`Slot::Aux`]
/// transaction: once a second at [`PPS_TICK_MS`] 100 ms.
pub const AUX_EVERY_TICKS: u32 = 10;

/// The slot at `index` of tick `tick`. With an auxiliary transaction, the
/// second read of every [`AUX_EVERY_TICKS`]th tick is it, so it is spaced from
/// the module's traffic like any other slot.
pub fn slot_at(tick: u32, index: usize, aux: bool) -> Slot {
    if aux && index == SCHEDULE.len() - 1 && tick.is_multiple_of(AUX_EVERY_TICKS) {
        Slot::Aux
    } else {
        SCHEDULE[index]
    }
}

/// What a slot is for. A slot runs at most one transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Deliver the command: the setpoints, or ENABLE = 0 if a disable is due.
    Command,
    /// Read the bank back.
    Read,
    /// Correct ENABLE if the bank disagrees with the setpoint.
    Enable,
    /// Another device on the same bus, at its slot (see [`slot_at`]).
    Aux,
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
            Slot::Command | Slot::Enable | Slot::Aux => None,
        }
    }
}

#[cfg(test)]
mod spacing_tests {
    use super::*;

    const MS: u64 = 1000;

    #[test]
    fn on_time_the_grid_holds() {
        assert_eq!(next_slot_start(0, MS), PPS_SLOT_MS * MS);
        assert_eq!(next_slot_start(0, 0), PPS_SLOT_MS * MS, "an empty slot");
    }

    /// The defect this exists for: a stalled loop used to fire every missed
    /// tick at once, back to back, which the module NACKs.
    #[test]
    fn late_skips_missed_slots_and_keeps_the_gap() {
        // Woken 100 ms late: the transaction runs at 100 ms, ends at 101 ms.
        let next = next_slot_start(0, 101 * MS);
        assert_eq!(next, (101 + PPS_MIN_GAP_MS) * MS);
        // And the grid resumes from there.
        assert_eq!(next_slot_start(next, next + MS), next + PPS_SLOT_MS * MS);
    }

    #[test]
    fn no_two_transactions_closer_than_the_gap() {
        let mut start = 0;
        for stall_ms in [0, 30, 0, 250, 1, 24, 26, 0] {
            let end = start + stall_ms * MS + MS;
            let next = next_slot_start(start, end);
            assert!(next >= end + PPS_MIN_GAP_MS * MS, "stall {stall_ms} ms");
            start = next;
        }
    }

    #[test]
    fn aux_takes_one_read_a_second_and_only_with_aux() {
        let aux_slots: std::vec::Vec<(u32, usize)> = (0..20)
            .flat_map(|tick| (0..SCHEDULE.len()).map(move |i| (tick, i)))
            .filter(|&(tick, i)| slot_at(tick, i, true) == Slot::Aux)
            .collect();
        assert_eq!(aux_slots, [(0, 3), (10, 3)]);
        assert!((0..20).all(|tick| (0..4).all(|i| slot_at(tick, i, false) != Slot::Aux)));
        // The tick it replaces still reads once.
        assert_eq!(slot_at(0, 1, true), Slot::Read);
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
