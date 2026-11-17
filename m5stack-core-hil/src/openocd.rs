//! Espressif's OpenOCD, over an ESP32-S3's built-in USB-JTAG.
//!
//! The route that needs neither the firmware nor the ROM's USB serial link: a
//! board whose image turned off the USB reset (an ESPHome image did), or whose
//! link to the ROM drops commands, is still reset and written here. probe-rs
//! reaches the same debug unit but faulted on such a board; OpenOCD did not.
//!
//! A core reset over JTAG does not re-enumerate the USB device, so a listener
//! holding the console stays attached through it.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use crate::flash::FlashConfig;

/// `RTC_CNTL_OPTION1`: bit 0 makes the next reset land in the ROM downloader.
/// Cleared before every reset here, so a board left in the ROM boots its app.
const RTC_CNTL_OPTION1: u32 = 0x6000_812C;

/// The chip the commands here are written for: [`RTC_CNTL_OPTION1`] and the
/// `board/esp32s3-builtin.cfg` target are the S3's.
pub const CHIP: &str = "esp32s3";

/// The OpenOCD installation: `$OPENOCD` (the directory holding `bin/` and
/// `share/`), else the newest under Espressif's tools directory.
fn installation() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("OPENOCD") {
        return Ok(PathBuf::from(dir));
    }
    let root = Path::new("/opt/esp/tools/tools/openocd-esp32");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("no OpenOCD at {}: {e} — set OPENOCD", root.display()))?
        .filter_map(|e| e.ok().map(|e| e.path().join("openocd-esp32")))
        .filter(|p| p.join("bin/openocd").is_file())
        .collect();
    versions.sort();
    versions.pop().ok_or_else(|| format!("no OpenOCD under {} — set OPENOCD", root.display()))
}

/// The arguments selecting the probe whose USB serial is `serial` (a CoreS3's
/// MAC), then running `commands`.
#[must_use]
pub fn args(serial: &str, commands: &str) -> Vec<String> {
    vec![
        "-c".into(),
        format!("adapter serial {serial}"),
        "-f".into(),
        format!("board/{CHIP}-builtin.cfg"),
        "-c".into(),
        commands.into(),
    ]
}

/// Restart the application.
#[must_use]
pub fn reset_commands() -> String {
    format!("init; halt; mww {RTC_CNTL_OPTION1:#x} 0; reset run; shutdown")
}

/// Write `image`, a merged image from offset 0, verify it, and start it.
#[must_use]
pub fn write_commands(image: &Path) -> String {
    format!("init; halt; program_esp {} 0x0 verify; mww {RTC_CNTL_OPTION1:#x} 0; reset run; shutdown", image.display())
}

/// Run `commands`; the combined output, or an error naming the first failures.
fn run(serial: &str, commands: &str) -> Result<String, String> {
    let dir = installation()?;
    let out = Command::new(dir.join("bin/openocd"))
        .env("OPENOCD_SCRIPTS", dir.join("share/openocd/scripts"))
        .args(args(serial, commands))
        .output()
        .map_err(|e| format!("cannot run OpenOCD: {e}"))?;
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        return Ok(log);
    }
    Err(format!(
        "OpenOCD failed on probe {serial}: {}",
        log.lines().filter(|l| l.starts_with("Error")).take(3).collect::<Vec<_>>().join(" | ")
    ))
}

/// Restart the board over JTAG.
///
/// # Errors
/// If OpenOCD cannot be run or reports an error.
pub fn reset(serial: &str) -> Result<(), String> {
    run(serial, &reset_commands()).map(|_| ())
}

/// Write `elf` to the board over JTAG, as the bootloader, partition table and
/// app `espflash` would write, merged from offset 0.
///
/// # Errors
/// If the image cannot be built, or OpenOCD fails or does not verify it.
pub fn write(cfg: &FlashConfig, serial: &str, elf: &Path) -> Result<(), String> {
    let image =
        std::env::temp_dir().join(format!("m5stack-hil-{}-{}.bin", serial.replace(':', ""), std::process::id()));
    let mut cmd = Command::new("espflash");
    cmd.args(["save-image", "--chip", &cfg.chip, "--merge", "--skip-padding"]);
    if let Some(t) = &cfg.partition_table {
        cmd.arg("--partition-table").arg(t);
    }
    if let Some(s) = &cfg.flash_size {
        cmd.args(["--flash-size", s]);
    }
    if let Some(f) = &cfg.flash_freq {
        cmd.args(["--flash-freq", f]);
    }
    let out = cmd.arg(elf).arg(&image).output().map_err(|e| format!("cannot run espflash: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "espflash could not build a merged image of {}: {}",
            elf.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let result = run(serial, &write_commands(&image));
    let _ = std::fs::remove_file(&image);
    // OpenOCD exits 0 after `shutdown` even when `program_esp` failed in the batch.
    match result {
        Ok(log) if verified(&log) => Ok(()),
        Ok(log) => Err(format!(
            "OpenOCD wrote {} to probe {serial} without verifying it: {}",
            elf.display(),
            log.lines().filter(|l| l.contains("Error") || l.contains("**")).take(4).collect::<Vec<_>>().join(" | ")
        )),
        Err(e) => Err(e),
    }
}

/// Whether `program_esp` vouched for the flash: either it wrote and verified,
/// or its hash check found the image already there and skipped the write.
fn verified(log: &str) -> bool {
    log.contains("** Verify OK **") || log.contains("** Existing flash content matches **")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The probe is selected by serial before the board config loads: with two
    /// CoreS3 attached, an unqualified OpenOCD picks one, maybe the wrong one.
    #[test]
    fn the_probe_is_named_before_the_target() {
        let a = args("24:58:7C:E9:32:48", "init");
        assert_eq!(a[..4], ["-c", "adapter serial 24:58:7C:E9:32:48", "-f", "board/esp32s3-builtin.cfg"]);
    }

    /// A reset that left the force-download bit set would land the board in
    /// the ROM, silent, looking like an image that does not boot.
    #[test]
    fn every_reset_clears_the_force_download_bit_first() {
        for c in [reset_commands(), write_commands(Path::new("/i.bin"))] {
            let clear = c.find("mww 0x6000812c 0").expect("clears the bit");
            assert!(clear < c.find("reset run").expect("resets"), "{c}");
        }
    }

    /// Both of `program_esp`'s verdicts are hash checks; anything else is not one.
    #[test]
    fn a_write_counts_only_with_a_verdict() {
        assert!(verified("** Programming Finished in 50487 ms **\n** Verify Started **\n** Verify OK **"));
        assert!(verified("** Verifying existing flash content **\n** Existing flash content matches **"));
        assert!(!verified("** Programming Finished in 50487 ms **\n** Verify Failed **"));
        assert!(!verified("** Programming Finished in 50487 ms **"));
    }

    #[test]
    fn a_write_is_verified() {
        assert!(write_commands(Path::new("/i.bin")).contains("program_esp /i.bin 0x0 verify"));
    }
}
