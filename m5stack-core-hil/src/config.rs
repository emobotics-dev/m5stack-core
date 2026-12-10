// SPDX-License-Identifier: MIT OR Apache-2.0
//! Which boards this rig has, and how to reach them — kept out of the source.
//!
//! Boundary: **a config file in, board definitions out.** Opening a port fails
//! that sentence ([`crate::serial`]).
//!
//! A board's MAC, and the `/dev/serial/by-id/...` name derived from it, is a
//! fact about **a rig** rather than about this crate: hardware gets swapped and
//! there may be a second rig. Baking either into source or a wrapper script
//! makes every such change a code change — the per-run editing this harness
//! exists to end. So boards are named here and the tooling takes a name.
//!
//! Every table is `deny_unknown_fields`: a typo **fails the run naming the
//! line** rather than leaving a setting at a default its author thought they
//! had overridden.
//!
//! ```toml
//! default_rig = "bench"
//!
//! [rigs.bench.cores3]
//! mac    = "1C:DB:D4:BA:83:38"   # the by-id path is derived from this
//! banner = "m5stack-core"        # optional: buys the did-it-boot distinction
//!
//! [rigs.bench.fire27]            # behind a bridge: name the port, and give
//! port = "/dev/serial/by-id/usb-Silicon_Labs_CP2104_5864000922-if00-port0"
//! id   = "fire27-5864000922"     # it a stable id of its own for the lock
//! baud = 1000000
//! chip = "esp32"
//! ```

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    board::{Board, Reset},
    flash::{FlashConfig, Writer},
};

/// The file name looked for when none is given.
pub const FILE_NAME: &str = "hil.toml";

/// The environment variable naming a config file explicitly.
pub const ENV_VAR: &str = "M5STACK_HIL_CONFIG";

/// One board, as the config describes it.
///
/// Every field is optional because a board is addressed one of two ways, and
/// because the flash settings only matter to callers that flash.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardConfig {
    /// A CoreS3's MAC. The `by-id` path is derived from it, so it is not
    /// restated.
    pub mac: Option<String>,
    /// An explicit device path, for a board whose `by-id` name this crate does
    /// not construct.
    pub port: Option<String>,
    /// The stable lock key. Required with `port`; derived from `mac` otherwise.
    pub id: Option<String>,
    pub baud: Option<u32>,
    /// A substring the application prints before its identity. Optional, and
    /// what it buys is the "never reached the application" distinction — see
    /// [`crate::board::read_identity`].
    pub banner: Option<String>,
    /// How to restart the board:
    ///
    /// - `"probe-rs"` — over JTAG, through the debug probe. Needs `chip`.
    /// - `"serial-lines"` — pulse the tty's `RTS` line from this process,
    ///   **without letting go of the port**.
    /// - `"espflash"` — the same pulse, but from a subprocess that needs the
    ///   port to itself. The fallback, because releasing the port across a
    ///   reset loses the boot output that the reset exists to read.
    ///
    /// Defaults to `probe-rs` for a `mac` board and `serial-lines` for a `port`
    /// one — a board named by MAC is a CoreS3 with a debug probe, and one named
    /// by port generally is not.
    pub reset: Option<String>,
    /// Which debug probe, as `VID:PID:Serial`. Only needed when `reset =
    /// "probe-rs"` is set on a board whose probe is not derivable from a `mac`
    /// — a rig with several probes must say which, or a reset can hit the
    /// wrong board.
    pub probe: Option<String>,
    pub chip: Option<String>,
    pub flash_size: Option<String>,
    pub flash_freq: Option<String>,
    /// espflash's `--baud`: the rate an image is WRITTEN at.
    ///
    /// Deliberately not `baud`, which is this board's CONSOLE rate. The two
    /// have been confused on this bench already — see the note on `baud` in
    /// `hil.toml.example` — and a single key serving both would make that
    /// mistake unrecoverable rather than merely easy.
    pub flash_baud: Option<u32>,
    pub partition_table: Option<String>,
    /// How to write an image: `"probe-rs"` over JTAG, the default for a board
    /// given by `mac`; `"espflash"`, the only writer for a board given by
    /// `port`. For a board with a probe, `"espflash"` and `"openocd"` are for
    /// recovering a bricked target only.
    pub flash: Option<String>,
}

/// What a run is for. espflash and OpenOCD may reach a board that has a probe
/// only to recover it after it was bricked; everything else is routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Programming and starting a board: probe-rs wherever there is a probe.
    Routine,
    /// Recovering a bricked board (`--recover`): admits espflash and OpenOCD.
    Recovery,
}

impl BoardConfig {
    /// The board and how to write it, for a run with `purpose`.
    ///
    /// # Errors
    /// As [`Self::to_board`]; and, for a [`Purpose::Routine`] run, if a board
    /// with a probe names espflash or OpenOCD to write or reset it.
    pub fn resolve(&self, purpose: Purpose) -> Result<(Board, FlashConfig), String> {
        let board = self.to_board()?;
        let flash = self.to_flash_config()?;
        let recovery_only = matches!(board.reset, Reset::Espflash | Reset::OpenOcd { .. })
            || matches!(flash.writer, Writer::Espflash | Writer::OpenOcd { .. });
        if self.mac.is_some() && recovery_only && purpose == Purpose::Routine {
            return Err(format!(
                "board {} has a probe: espflash and OpenOCD may write or reset it only to recover it \
                 after it was bricked (--recover). probe-rs is the routine route.",
                board.id
            ));
        }
        Ok((board, flash))
    }

    /// Turn this into an addressable board.
    ///
    /// # Errors
    /// If neither `mac` nor `port` is given, if both are, or if `port` is given
    /// without `id` — a lock keyed to a tty path would let two runs claim one
    /// board under two names, so the stable id is required rather than
    /// invented.
    fn to_board(&self) -> Result<Board, String> {
        let mut b = match (&self.mac, &self.port) {
            (Some(mac), None) => Board::cores3(mac),
            (None, Some(port)) => {
                let id = self.id.as_ref().ok_or_else(|| {
                    "a board given by `port` also needs `id` (a stable key for the lock — never a tty index)"
                        .to_string()
                })?;
                Board::at_port(id, port, 1_000_000)
            }
            (Some(_), Some(_)) => return Err("`mac` and `port` are alternatives — give one".into()),
            (None, None) => return Err("a board needs either `mac` or `port`".into()),
        };
        if let Some(id) = &self.id {
            b.id.clone_from(id);
        }
        if let Some(n) = self.baud {
            b.baud = n;
        }
        match self.reset.as_deref() {
            None => {}
            Some("probe-rs") => {
                let chip = self.chip.clone().ok_or_else(|| {
                    "`reset = \"probe-rs\"` also needs `chip` (probe-rs addresses a target by \
                     name, e.g. chip = \"esp32s3\")"
                        .to_string()
                })?;
                b.reset = Reset::ProbeRs { chip, probe: self.probe.clone() };
            }
            Some("serial-lines") => b.reset = Reset::SerialLines,
            Some("espflash") => b.reset = Reset::Espflash,
            Some("openocd") => b.reset = Reset::OpenOcd { serial: self.openocd_serial("reset")? },
            Some(other) => {
                return Err(format!(
                    "unknown `reset` value `{other}`; use \"probe-rs\", \"serial-lines\", or for recovery \"espflash\" or \"openocd\""
                ));
            }
        }
        Ok(b)
    }

    /// The writer `flash` names, defaulting to probe-rs wherever a probe is
    /// known: a board given by `mac` carries its USB-Serial-JTAG.
    fn writer(&self) -> Result<Writer, String> {
        let probe = self.mac.as_deref().map(crate::board::esp_jtag_probe);
        match (self.flash.as_deref(), probe) {
            (None | Some("probe-rs"), Some(probe)) => Ok(Writer::ProbeRs { probe }),
            (Some("probe-rs"), None) => Err("`flash = \"probe-rs\"` needs `mac`: the probe is named by it".into()),
            (None | Some("espflash"), _) => Ok(Writer::Espflash),
            (Some("openocd"), _) => Ok(Writer::OpenOcd { serial: self.openocd_serial("flash")? }),
            (Some(other), _) => Err(format!(
                "unknown `flash` value `{other}`; use \"probe-rs\", or for recovery \"espflash\" or \"openocd\""
            )),
        }
    }

    /// The probe serial OpenOCD selects a CoreS3 by: its MAC.
    fn openocd_serial(&self, key: &str) -> Result<String, String> {
        if self.chip.as_deref().is_some_and(|c| c != crate::openocd::CHIP) {
            return Err(format!("`{key} = \"openocd\"` is written for the {}", crate::openocd::CHIP));
        }
        self.mac.clone().ok_or_else(|| format!("`{key} = \"openocd\"` needs `mac`: the probe is named by it"))
    }

    /// The flash settings for this board, over the defaults for its chip.
    ///
    /// The base is chosen by `chip` rather than always starting from the
    /// CoreS3's: an ESP32 and an ESP32-S3 do not take the same `espflash`
    /// arguments, and defaulting a Fire27 to the S3's settings would make every
    /// Fire27 entry restate them.
    fn to_flash_config(&self) -> Result<FlashConfig, String> {
        let mut c = FlashConfig::for_chip(self.chip.as_deref().unwrap_or("esp32s3"));
        if let Some(v) = &self.flash_size {
            c.flash_size = Some(v.clone());
        }
        if let Some(v) = &self.flash_freq {
            c.flash_freq = Some(v.clone());
        }
        if let Some(v) = self.flash_baud {
            c.baud = Some(v);
        }
        if let Some(v) = &self.partition_table {
            c.partition_table = Some(PathBuf::from(v));
        }
        c.writer = self.writer()?;
        Ok(c)
    }
}

/// A parsed config: a default rig, and boards grouped by rig.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The rig used when none is named on the command line.
    pub default_rig: Option<String>,
    /// `rigs.<rig>.<board>`.
    #[serde(default)]
    pub rigs: BTreeMap<String, BTreeMap<String, BoardConfig>>,
}

impl Config {
    /// Look a board up by rig and name.
    ///
    /// `rig` falls back to `default_rig`. A miss lists what *is* defined — a
    /// bare "not found" for a typo'd board name is the message that costs five
    /// minutes.
    ///
    /// # Errors
    /// If no rig can be determined, or the board is not defined.
    pub fn board(&self, rig: Option<&str>, name: &str) -> Result<&BoardConfig, String> {
        let rig = rig.or(self.default_rig.as_deref()).ok_or_else(|| {
            format!("no rig given and no `default_rig` in the config; known boards: {}", self.known())
        })?;
        self.rigs
            .get(rig)
            .ok_or_else(|| format!("no rig `{rig}` in the config; known boards: {}", self.known()))?
            .get(name)
            .ok_or_else(|| format!("no board `{rig}.{name}` in the config; known boards: {}", self.known()))
    }

    /// Every board defined, as `rig.board`, for error messages.
    #[must_use]
    pub fn known(&self) -> String {
        let all: Vec<String> =
            self.rigs.iter().flat_map(|(r, bs)| bs.keys().map(move |b| format!("{r}.{b}"))).collect();
        if all.is_empty() { "(none)".into() } else { all.join(", ") }
    }

    /// Find and load a config: `$M5STACK_HIL_CONFIG`, else `hil.toml` in `dir`
    /// or any ancestor of it, else `~/.config/m5stack-hil/hil.toml`.
    ///
    /// Walking up from `dir` is what lets one config at the top of a checkout
    /// serve every directory inside it.
    ///
    /// # Errors
    /// If a file is found but cannot be read or parsed. A config that is simply
    /// absent is `Ok(None)` — not every invocation needs one.
    pub fn discover(dir: &Path) -> Result<Option<(PathBuf, Self)>, String> {
        // Named explicitly and missing is an error, never a silent fallback to
        // some other file: the caller said which one they meant.
        if let Ok(explicit) = std::env::var(ENV_VAR) {
            let p = PathBuf::from(&explicit);
            let text = std::fs::read_to_string(&p).map_err(|e| format!("{ENV_VAR}={explicit}: {e}"))?;
            return Ok(Some((p.clone(), Self::parse(&text).map_err(|e| format!("{}: {e}", p.display()))?)));
        }
        let mut candidates: Vec<PathBuf> = dir.ancestors().map(|b| b.join(FILE_NAME)).collect();
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(".config/m5stack-hil").join(FILE_NAME));
        }
        for p in candidates {
            if p.is_file() {
                let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                return Ok(Some((p.clone(), Self::parse(&text).map_err(|e| format!("{}: {e}", p.display()))?)));
            }
        }
        Ok(None)
    }

    /// Parse a config.
    ///
    /// # Errors
    /// On malformed TOML, or on any key this crate does not recognise — see the
    /// module docs on why an unknown key is an error rather than noise.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
# the rig this checkout talks to
default_rig = "bench"

[rigs.bench.cores3]
mac    = "1C:DB:D4:BA:83:38"
banner = "m5stack-core"

[rigs.bench.fire27]
port = "/dev/serial/by-id/usb-Silicon_Labs_CP2104_5864000922-if00-port0"
id   = "fire27-5864000922"
baud = 1000000
chip = "esp32"

[rigs.lab2.cores3]
mac = "AA:BB:CC:DD:EE:FF"
"#;

    #[test]
    fn a_board_is_found_by_rig_and_name() {
        let c = Config::parse(SAMPLE).expect("parses");
        let b = c.board(Some("bench"), "cores3").expect("defined");
        assert_eq!(b.mac.as_deref(), Some("1C:DB:D4:BA:83:38"));
        assert_eq!(b.banner.as_deref(), Some("m5stack-core"));
    }

    #[test]
    fn the_default_rig_is_used_when_none_is_named() {
        let c = Config::parse(SAMPLE).expect("parses");
        assert_eq!(c.board(None, "cores3").expect("defined").mac.as_deref(), Some("1C:DB:D4:BA:83:38"));
    }

    /// More than one rig is the point — the same board name resolves
    /// differently per rig, so a second bench needs no code change.
    #[test]
    fn two_rigs_can_define_the_same_board_name() {
        let c = Config::parse(SAMPLE).expect("parses");
        let a = c.board(Some("bench"), "cores3").expect("defined").mac.clone();
        let b = c.board(Some("lab2"), "cores3").expect("defined").mac.clone();
        assert_ne!(a, b);
    }

    /// A typo must say what IS defined. A bare "not found" is the message that
    /// costs five minutes.
    #[test]
    fn an_unknown_board_lists_the_known_ones() {
        let c = Config::parse(SAMPLE).expect("parses");
        let e = c.board(Some("bench"), "cores4").expect_err("not defined");
        assert!(e.contains("bench.cores3"), "must list what exists: {e}");
        assert!(e.contains("bench.fire27"), "{e}");
        assert!(e.contains("lab2.cores3"), "{e}");
    }

    #[test]
    fn an_unknown_rig_is_named_too() {
        let c = Config::parse(SAMPLE).expect("parses");
        assert!(c.board(Some("nope"), "cores3").expect_err("no rig").contains("nope"));
    }

    #[test]
    fn a_mac_board_becomes_a_by_id_path() {
        let c = Config::parse(SAMPLE).expect("parses");
        let b = c.board(None, "cores3").expect("defined").to_board().expect("addressable");
        assert!(b.port.contains("1C:DB:D4:BA:83:38"), "{}", b.port);
        assert_eq!(b.id, "1C:DB:D4:BA:83:38");
        assert!(!b.port.contains("ttyACM"), "must not be a renumbering index: {}", b.port);
    }

    #[test]
    fn an_explicit_port_board_keeps_its_own_id_and_baud() {
        let c = Config::parse(SAMPLE).expect("parses");
        let b = c.board(None, "fire27").expect("defined").to_board().expect("addressable");
        assert_eq!(b.id, "fire27-5864000922");
        assert_eq!(b.baud, 1_000_000);
        assert!(b.port.contains("CP2104"), "{}", b.port);
    }

    #[test]
    fn per_board_flash_settings_override_the_defaults() {
        let c = Config::parse(SAMPLE).expect("parses");
        // A `chip` picks the whole base, not just the `--chip` argument: a
        // Fire27 must not inherit an ESP32-S3's settings.
        let f27 = c.board(None, "fire27").expect("defined").to_flash_config().expect("valid");
        assert_eq!(f27.chip, "esp32");
        assert_eq!(f27.flash_freq.as_deref(), Some("80mhz"));
        // …and a board that says nothing keeps the CoreS3 default, including the
        // 80 MHz flash clock espflash would otherwise set to 40.
        let s3 = c.board(None, "cores3").expect("defined").to_flash_config().expect("valid");
        assert_eq!(s3.chip, "esp32s3");
        assert_eq!(s3.flash_freq.as_deref(), Some("80mhz"));
        // The write rate is a flash setting and comes from the defaults too. A
        // board that says nothing must not fall back to espflash's 115 200.
        assert_eq!(s3.baud, Some(crate::flash::DEFAULT_WRITE_BAUD));
        assert_eq!(f27.baud, Some(crate::flash::DEFAULT_WRITE_BAUD));
    }

    #[test]
    fn flash_baud_is_a_separate_key_from_the_console_baud() {
        // `baud` is the console rate and `flash_baud` the write rate. Setting
        // one must not move the other: reading a console at a write rate is how
        // a working board came back as mojibake and read as a failed boot.
        let c = Config::parse("[rigs.r.b]\nport = \"/dev/x\"\nid = \"b\"\nbaud = 115200\nflash_baud = 460800\n")
            .expect("parses");
        let b = c.board(Some("r"), "b").expect("defined");
        assert_eq!(b.to_board().expect("addressable").baud, 115_200);
        assert_eq!(b.to_flash_config().expect("valid").baud, Some(460_800));
    }

    /// A port with no id would have to be locked by its tty path, and a lock
    /// keyed to a tty index lets two runs claim one board under two names.
    #[test]
    fn a_port_without_an_id_is_refused_rather_than_invented() {
        let c = Config::parse("[rigs.r.b]\nport = \"/dev/ttyACM0\"\n").expect("parses");
        let e = c.board(Some("r"), "b").expect("defined").to_board().expect_err("must refuse");
        assert!(e.contains("id"), "{e}");
    }

    /// A CoreS3 has a real debug probe on its USB-Serial-JTAG, so it resets
    /// through that by default rather than through the tty's control lines.
    #[test]
    fn a_mac_board_resets_over_the_probe_and_a_port_board_over_the_serial_lines() {
        let c = Config::parse(SAMPLE).expect("parses");
        let s3 = c.board(None, "cores3").expect("defined").to_board().expect("addressable");
        // The probe is NAMED, not left to probe-rs to choose. On a rig with two
        // ESP JTAG probes an unqualified reset can restart the other board.
        assert_eq!(
            s3.reset,
            Reset::ProbeRs { chip: "esp32s3".into(), probe: Some("303a:1001:1C:DB:D4:BA:83:38".into()) }
        );
        // A Fire27 has no probe, so it resets over its own control lines —
        // driven from the held port, NOT by handing the tty to espflash, which
        // would have to release it across the boot it exists to capture.
        let f27 = c.board(None, "fire27").expect("defined").to_board().expect("addressable");
        assert_eq!(f27.reset, Reset::SerialLines);
    }

    #[test]
    fn the_reset_route_can_be_overridden() {
        let c = Config::parse("[rigs.r.b]\nmac = \"m\"\nreset = \"espflash\"\n").expect("parses");
        assert_eq!(c.board(Some("r"), "b").expect("defined").to_board().expect("ok").reset, Reset::Espflash);
    }

    /// The escape hatch a Fire27 whose auto-reset circuit this cannot drive
    /// needs — and the reason it is worth naming both routes in the config
    /// rather than inferring one.
    #[test]
    fn a_port_board_can_be_put_back_on_the_espflash_route() {
        let c = Config::parse("[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\nreset = \"espflash\"\n").expect("parses");
        assert_eq!(c.board(Some("r"), "b").expect("defined").to_board().expect("ok").reset, Reset::Espflash);
    }

    /// …and a probe-carrying board can be asked for the line reset explicitly,
    /// without needing a `chip` the way probe-rs does.
    #[test]
    fn the_line_reset_can_be_asked_for_by_name() {
        let c = Config::parse("[rigs.r.b]\nmac = \"m\"\nreset = \"serial-lines\"\n").expect("parses");
        assert_eq!(c.board(Some("r"), "b").expect("defined").to_board().expect("ok").reset, Reset::SerialLines);
    }

    /// probe-rs addresses a target by name, so asking for it without saying
    /// which chip is refused rather than guessed at.
    #[test]
    fn probe_rs_without_a_chip_is_refused() {
        let c = Config::parse("[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\nreset = \"probe-rs\"\n").expect("parses");
        let e = c.board(Some("r"), "b").expect("defined").to_board().expect_err("must refuse");
        assert!(e.contains("chip"), "{e}");
    }

    #[test]
    fn an_unknown_reset_route_is_refused_with_the_alternatives() {
        let c = Config::parse("[rigs.r.b]\nmac = \"m\"\nreset = \"jtag\"\n").expect("parses");
        let e = c.board(Some("r"), "b").expect("defined").to_board().expect_err("must refuse");
        assert!(e.contains("jtag") && e.contains("probe-rs") && e.contains("openocd"), "{e}");
        assert!(e.contains("serial-lines") && e.contains("espflash"), "must list every route: {e}");
    }

    #[test]
    fn a_board_with_neither_mac_nor_port_is_refused() {
        let c = Config::parse("[rigs.r.b]\nbaud = 115200\n").expect("parses");
        assert!(c.board(Some("r"), "b").expect("defined").to_board().is_err());
    }

    #[test]
    fn a_board_with_both_mac_and_port_is_refused_rather_than_one_winning() {
        let c = Config::parse("[rigs.r.b]\nmac = \"m\"\nport = \"/dev/x\"\nid = \"i\"\n").expect("parses");
        assert!(c.board(Some("r"), "b").expect("defined").to_board().is_err());
    }

    /// THE property that makes a config safe to edit: a key nobody recognises
    /// is an error, not something to skip. A parser that ignored a typo would
    /// run with settings the author believed were in effect.
    #[test]
    fn an_unknown_board_key_is_refused_not_ignored() {
        let e = Config::parse("[rigs.r.b]\nmac = \"x\"\nflash_frequency = \"80mhz\"\n").expect_err("must refuse");
        assert!(e.contains("flash_frequency"), "must name the offending key: {e}");
    }

    #[test]
    fn an_unknown_top_level_key_is_refused_too() {
        let e = Config::parse("defalt_rig = \"bench\"\n").expect_err("must refuse");
        assert!(e.contains("defalt_rig"), "must name the offending key: {e}");
    }

    #[test]
    fn a_wrongly_typed_value_is_refused() {
        assert!(Config::parse("[rigs.r.b]\nbaud = \"fast\"\n").is_err());
        assert!(Config::parse("default_rig = 7\n").is_err());
    }

    #[test]
    fn an_empty_config_is_valid_and_says_so() {
        let c = Config::parse("").expect("parses");
        assert_eq!(c.known(), "(none)");
        assert!(c.board(None, "cores3").expect_err("no rig").contains("default_rig"));
    }

    /// Real TOML, not a subset — the reason this took a dependency. An author
    /// reasonably expects these to work, and a hand-rolled parser would have
    /// rejected every one of them.
    #[test]
    fn ordinary_toml_spellings_are_accepted() {
        let c = Config::parse(
            "default_rig = 'bench'\n\
             [rigs.bench.cores3]\n\
             mac = '1C:DB:D4:BA:83:38'\n\
             banner = \"\"\"multi\nline\"\"\"\n\
             id = \"esc\\\"aped\"\n",
        )
        .expect("real TOML must parse");
        let b = c.board(None, "cores3").expect("defined");
        assert_eq!(b.mac.as_deref(), Some("1C:DB:D4:BA:83:38"));
        assert_eq!(b.banner.as_deref(), Some("multi\nline"));
        assert_eq!(b.id.as_deref(), Some("esc\"aped"));
    }

    /// The inline-table spelling of the same thing, which authors do reach for.
    #[test]
    fn an_inline_table_board_is_accepted() {
        let c = Config::parse("[rigs.bench]\ncores3 = { mac = \"AA:BB\" }\n").expect("parses");
        assert_eq!(c.board(Some("bench"), "cores3").expect("defined").mac.as_deref(), Some("AA:BB"));
    }

    /// A board given by `mac` is written over its JTAG probe, named by the MAC.
    #[test]
    fn probe_rs_writes_a_board_with_a_mac() {
        let c = Config::parse("[rigs.r.b]\nmac = \"24:58:7C:E9:32:48\"\n").expect("parses");
        let w = c.board(Some("r"), "b").expect("defined").to_flash_config().expect("valid").writer;
        assert_eq!(w, Writer::ProbeRs { probe: "303a:1001:24:58:7C:E9:32:48".into() });
    }

    /// espflash writes a probe-less board, and a board with a probe only when asked.
    #[test]
    fn espflash_writes_only_without_a_probe_or_on_request() {
        for toml in ["[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\n", "[rigs.r.b]\nmac = \"m\"\nflash = \"espflash\"\n"] {
            let c = Config::parse(toml).expect("parses");
            assert_eq!(
                c.board(Some("r"), "b").expect("defined").to_flash_config().expect("valid").writer,
                Writer::Espflash,
                "{toml}"
            );
        }
    }

    /// The recovery routes name the OpenOCD probe by the board's MAC.
    #[test]
    fn openocd_recovery_routes_take_the_probe_from_the_mac() {
        let c = Config::parse("[rigs.r.b]\nmac = \"24:58:7C:E9:32:48\"\nreset = \"openocd\"\nflash = \"openocd\"\n")
            .expect("parses");
        let (board, flash) = c.board(Some("r"), "b").expect("defined").resolve(Purpose::Recovery).expect("recovery");
        assert_eq!(board.reset, Reset::OpenOcd { serial: "24:58:7C:E9:32:48".into() });
        assert_eq!(flash.writer, Writer::OpenOcd { serial: "24:58:7C:E9:32:48".into() });
    }

    /// A JTAG route without a probe to name, or OpenOCD on another chip, is
    /// refused even for a recovery.
    #[test]
    fn unaddressable_jtag_routes_are_refused() {
        for toml in [
            "[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\nflash = \"probe-rs\"\n",
            "[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\nflash = \"openocd\"\n",
            "[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\nreset = \"openocd\"\n",
            "[rigs.r.b]\nmac = \"m\"\nchip = \"esp32\"\nflash = \"openocd\"\n",
            "[rigs.r.b]\nmac = \"m\"\nflash = \"jtag\"\n",
        ] {
            let c = Config::parse(toml).expect("parses");
            assert!(c.board(Some("r"), "b").expect("defined").resolve(Purpose::Recovery).is_err(), "{toml}");
        }
    }

    /// The routes that may reach a board with a probe only to recover it.
    const RECOVERY_ROUTES: [&str; 4] =
        ["flash = \"espflash\"\n", "flash = \"openocd\"\n", "reset = \"espflash\"\n", "reset = \"openocd\"\n"];

    /// A routine run refuses espflash and OpenOCD on a board with a probe, and
    /// says how to ask for a recovery.
    #[test]
    fn a_routine_run_refuses_recovery_routes_on_a_board_with_a_probe() {
        for route in RECOVERY_ROUTES {
            let c = Config::parse(&format!("[rigs.r.b]\nmac = \"m\"\n{route}")).expect("parses");
            let e = c.board(Some("r"), "b").expect("defined").resolve(Purpose::Routine).expect_err(route);
            assert!(e.contains("--recover"), "{route}: {e}");
        }
    }

    /// A recovery run admits them.
    #[test]
    fn a_recovery_run_admits_recovery_routes() {
        for route in RECOVERY_ROUTES {
            let c = Config::parse(&format!("[rigs.r.b]\nmac = \"m\"\n{route}")).expect("parses");
            assert!(c.board(Some("r"), "b").expect("defined").resolve(Purpose::Recovery).is_ok(), "{route}");
        }
    }

    /// A routine run on a board with a probe writes and resets with probe-rs.
    #[test]
    fn a_routine_run_on_a_board_with_a_probe_is_probe_rs_throughout() {
        let c = Config::parse("[rigs.r.b]\nmac = \"m\"\n").expect("parses");
        let (board, flash) = c.board(Some("r"), "b").expect("defined").resolve(Purpose::Routine).expect("routine");
        assert!(matches!(board.reset, Reset::ProbeRs { .. }), "{:?}", board.reset);
        assert!(matches!(flash.writer, Writer::ProbeRs { .. }), "{:?}", flash.writer);
    }

    /// A board without a probe has no alternative to espflash, so a routine run
    /// writes it with espflash.
    #[test]
    fn a_routine_run_writes_a_probe_less_board_with_espflash() {
        let c = Config::parse("[rigs.r.b]\nport = \"/dev/x\"\nid = \"i\"\n").expect("parses");
        let (_, flash) = c.board(Some("r"), "b").expect("defined").resolve(Purpose::Routine).expect("routine");
        assert_eq!(flash.writer, Writer::Espflash);
    }
}
