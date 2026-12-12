//! The AXP2101's record of what switched it on and off (REG 0x20, 0x21), decoded,
//! and the VBUS input limit the CoreS3 runs under by the cell's state.
//! Hardware-free, so both are tested on the host; the driver only reads and
//! writes the registers.
const POWER_ON_SOURCES: [&str; 6] = [
    "power key",
    "IRQ pin",
    "VBUS inserted",
    "battery charging",
    "battery inserted",
    "EN mode",
];
const POWER_OFF_SOURCES: [&str; 8] = [
    "power key held",
    "software",
    "power key low in EN mode",
    "VSYS undervoltage",
    "VBUS overvoltage",
    "DCDC undervoltage",
    "DCDC overvoltage",
    "die overtemperature",
];

/// The PMIC's own record of why it last switched on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerReasons {
    pub on: u8,
    pub off: u8,
}

impl PowerReasons {
    /// The sources set in [`PowerReasons::on`], by name.
    pub fn on_sources(self) -> impl Iterator<Item = &'static str> {
        named(self.on, &POWER_ON_SOURCES)
    }

    /// The sources set in [`PowerReasons::off`], by name.
    pub fn off_sources(self) -> impl Iterator<Item = &'static str> {
        named(self.off, &POWER_OFF_SOURCES)
    }

    /// Whether a protection, not the key or software, switched the PMIC off.
    pub fn off_by_protection(self) -> bool {
        self.off & 0b1111_1000 != 0
    }
}

fn named(bits: u8, names: &'static [&'static str]) -> impl Iterator<Item = &'static str> {
    names
        .iter()
        .enumerate()
        .filter(move |(i, _)| bits & (1 << i) != 0)
        .map(|(_, n)| *n)
}

/// The VBUS input limit by the cell's state, which the CoreS3 board task applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputLimit {
    /// 100 mA: the full cell supplies the system (supplement mode). On USB with a
    /// full cell, VSYS went unsteady otherwise, and the DCDC over-voltage cut with it.
    CellSupplies,
    /// 1500 mA: USB supplies the system and charges the cell.
    UsbSupplies,
}

impl InputLimit {
    #[must_use]
    pub const fn milliamps(self) -> u16 {
        match self {
            Self::CellSupplies => 100,
            Self::UsbSupplies => 1500,
        }
    }
}

/// Under this the cell takes its charge from USB again.
pub const RECHARGE_BELOW_MV: u16 = 4000;

/// Which [`InputLimit`] the cell's state asks for. Between a finished charge and
/// [`RECHARGE_BELOW_MV`] the applied limit stays, so it does not flip at one threshold.
#[derive(Debug, Default)]
pub struct InputLimitPolicy {
    applied: Option<InputLimit>,
}

impl InputLimitPolicy {
    #[must_use]
    pub const fn new() -> Self {
        Self { applied: None }
    }

    /// The limit for this reading, if it is not the one applied. Nothing is
    /// applied at first, so the first reading always yields one.
    #[must_use]
    pub fn next(&self, charge_done: bool, battery_mv: u16) -> Option<InputLimit> {
        let want = if charge_done {
            InputLimit::CellSupplies
        } else if battery_mv < RECHARGE_BELOW_MV {
            InputLimit::UsbSupplies
        } else {
            self.applied.unwrap_or(InputLimit::UsbSupplies)
        };
        (self.applied != Some(want)).then_some(want)
    }

    /// Record a limit the PMIC took. One it refused is not recorded, so the next
    /// reading asks for it again.
    pub fn applied(&mut self, limit: InputLimit) {
        self.applied = Some(limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A power-off by a protection is the fault worth a warning; the key and
    /// software are someone's choice.
    #[test]
    fn protections_are_told_from_choices() {
        assert!(
            !PowerReasons {
                on: 1,
                off: 0b0000_0001
            }
            .off_by_protection()
        );
        assert!(
            !PowerReasons {
                on: 1,
                off: 0b0000_0010
            }
            .off_by_protection()
        );
        assert!(
            PowerReasons {
                on: 1,
                off: 0b0010_0000
            }
            .off_by_protection()
        );
        assert!(
            PowerReasons {
                on: 1,
                off: 0b1000_0000
            }
            .off_by_protection()
        );
    }

    #[test]
    fn each_bit_has_its_datasheet_name() {
        let r = PowerReasons {
            on: 0b0000_0101,
            off: 0b0010_1000,
        };
        assert_eq!(
            r.on_sources().collect::<Vec<_>>(),
            ["power key", "VBUS inserted"]
        );
        assert_eq!(
            r.off_sources().collect::<Vec<_>>(),
            ["VSYS undervoltage", "DCDC undervoltage"]
        );
    }

    /// Apply each limit the policy asks for, as the board task does.
    fn follow(policy: &mut InputLimitPolicy, done: bool, mv: u16) -> Option<u16> {
        let limit = policy.next(done, mv)?;
        policy.applied(limit);
        Some(limit.milliamps())
    }

    #[test]
    fn the_first_reading_sets_a_limit() {
        assert_eq!(
            follow(&mut InputLimitPolicy::new(), false, 4100),
            Some(1500)
        );
        assert_eq!(
            follow(&mut InputLimitPolicy::new(), false, 3700),
            Some(1500)
        );
        assert_eq!(follow(&mut InputLimitPolicy::new(), true, 4180), Some(100));
    }

    #[test]
    fn a_full_cell_supplies_until_it_falls_under_the_recharge_voltage() {
        let mut p = InputLimitPolicy::new();
        assert_eq!(follow(&mut p, false, 4100), Some(1500));
        assert_eq!(follow(&mut p, true, 4190), Some(100));
        assert_eq!(follow(&mut p, false, 4050), None);
        assert_eq!(follow(&mut p, false, RECHARGE_BELOW_MV), None);
        assert_eq!(follow(&mut p, false, RECHARGE_BELOW_MV - 1), Some(1500));
        assert_eq!(follow(&mut p, false, 4050), None);
    }

    #[test]
    fn an_unchanged_state_asks_for_nothing() {
        let mut p = InputLimitPolicy::new();
        assert_eq!(follow(&mut p, true, 4190), Some(100));
        assert_eq!(follow(&mut p, true, 4190), None);
        assert_eq!(follow(&mut p, true, 3900), None);
    }

    #[test]
    fn a_limit_the_pmic_refused_is_asked_for_again() {
        let p = InputLimitPolicy::new();
        assert_eq!(p.next(true, 4190), Some(InputLimit::CellSupplies));
        assert_eq!(p.next(true, 4190), Some(InputLimit::CellSupplies));
    }
}
