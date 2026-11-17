//! The AXP2101's record of what switched it on and off (REG 0x20, 0x21), decoded.
//! Hardware-free, so the bit names are tested on the host; the driver only reads
//! the two registers.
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
}
