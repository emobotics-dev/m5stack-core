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

/// Write each `(file, flash offset)`, verify it, and start the app.
#[must_use]
pub fn write_commands(parts: &[(PathBuf, usize)]) -> String {
    use std::fmt::Write;
    let mut c = String::from("init; halt; ");
    for (file, offset) in parts {
        let _ = write!(c, "program_esp {} {offset:#x} verify; ", file.display());
    }
    let _ = write!(c, "mww {RTC_CNTL_OPTION1:#x} 0; reset run; shutdown");
    c
}

/// Where a merged image keeps its partition table, and the shape of an entry.
const PARTITION_TABLE: usize = 0x8000;
const ENTRY_LEN: usize = 32;
const ENTRY_MAGIC: [u8; 2] = [0xAA, 0x50];
const TYPE_APP: u8 = 0x00;

/// The parts of a merged image that `espflash flash` writes too: everything
/// before the first partition (bootloader, partition table), and each app
/// partition up to the image's end. Data partitions are left out: a merged
/// image fills them with 0xFF, and writing that erased the `nvs` a CoreS3 keeps
/// its EEBUS identity in, so every write gave the station a new key.
///
/// # Errors
/// If the image has no partition table or no app partition.
pub fn regions(image: &[u8]) -> Result<Vec<(usize, &[u8])>, String> {
    let table = image.get(PARTITION_TABLE..).ok_or("the image ends before its partition table")?;
    let mut partitions = Vec::new();
    for entry in table.as_chunks::<ENTRY_LEN>().0.iter().take_while(|e| e[..2] == ENTRY_MAGIC) {
        let word = |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]) as usize;
        partitions.push((entry[2], word(4), word(8)));
    }
    let first = partitions.iter().map(|&(_, offset, _)| offset).min().ok_or("the image has no partition table")?;
    let mut out = vec![(0, &image[..first.min(image.len())])];
    for &(kind, offset, size) in &partitions {
        if kind == TYPE_APP && offset < image.len() {
            out.push((offset, &image[offset..image.len().min(offset + size)]));
        }
    }
    if out.len() == 1 {
        return Err("the image's partition table names no app".into());
    }
    Ok(out)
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

/// Write `elf` to the board over JTAG: the bootloader, partition table and app
/// `espflash` would write, and nothing in between ([`regions`]).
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
    let merged = std::fs::read(&image).map_err(|e| format!("cannot read {}: {e}", image.display()));
    let _ = std::fs::remove_file(&image);
    let merged = merged?;
    let mut parts = Vec::new();
    for (i, (offset, bytes)) in regions(&merged)?.into_iter().enumerate() {
        let file = image.with_extension(format!("{i}.bin"));
        std::fs::write(&file, bytes).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        parts.push((file, offset));
    }
    let result = run(serial, &write_commands(&parts));
    for (file, _) in &parts {
        let _ = std::fs::remove_file(file);
    }
    // OpenOCD exits 0 after `shutdown` even when `program_esp` failed in the batch.
    match result {
        Ok(log) if verified(&log, parts.len()) => Ok(()),
        Ok(log) => Err(format!(
            "OpenOCD wrote {} to probe {serial} without verifying it: {}",
            elf.display(),
            log.lines().filter(|l| l.contains("Error") || l.contains("**")).take(4).collect::<Vec<_>>().join(" | ")
        )),
        Err(e) => Err(e),
    }
}

/// Whether `program_esp` vouched for each of `writes`: either it wrote and
/// verified, or its hash check found that part already there and skipped it.
fn verified(log: &str, writes: usize) -> bool {
    log.matches("** Verify OK **").count() + log.matches("** Existing flash content matches **").count() == writes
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
        for c in [reset_commands(), write_commands(&[("/i.bin".into(), 0)])] {
            let clear = c.find("mww 0x6000812c 0").expect("clears the bit");
            assert!(clear < c.find("reset run").expect("resets"), "{c}");
        }
    }

    /// Both of `program_esp`'s verdicts are hash checks; every part needs one.
    #[test]
    fn a_write_counts_only_with_a_verdict_per_part() {
        let ok = "** Programming Finished in 50487 ms **\n** Verify Started **\n** Verify OK **\n";
        let same = "** Verifying existing flash content **\n** Existing flash content matches **\n";
        assert!(verified(&format!("{ok}{same}"), 2));
        assert!(!verified(ok, 2));
        assert!(!verified("** Programming Finished in 50487 ms **\n** Verify Failed **", 1));
        assert!(!verified("** Programming Finished in 50487 ms **", 1));
    }

    #[test]
    fn every_part_is_written_at_its_offset_and_verified() {
        let c = write_commands(&[("/a.bin".into(), 0), ("/b.bin".into(), 0x10000)]);
        assert!(c.contains("program_esp /a.bin 0x0 verify") && c.contains("program_esp /b.bin 0x10000 verify"), "{c}");
    }

    /// The CoreS3 layout: `nvs` at 0x9000, `phy_init` at 0xf000, the app at 0x10000.
    fn merged(app_len: usize) -> Vec<u8> {
        let mut image = vec![0xFF; 0x10000 + app_len];
        let entries: [(u8, u8, u32, u32); 3] =
            [(1, 2, 0x9000, 0x6000), (1, 1, 0xf000, 0x1000), (0, 0, 0x10000, 0x80_0000)];
        for (i, (kind, sub, offset, size)) in entries.into_iter().enumerate() {
            let e = &mut image[PARTITION_TABLE + i * ENTRY_LEN..][..ENTRY_LEN];
            e[..4].copy_from_slice(&[0xAA, 0x50, kind, sub]);
            e[4..8].copy_from_slice(&offset.to_le_bytes());
            e[8..12].copy_from_slice(&size.to_le_bytes());
        }
        image
    }

    /// What the firmware keeps in its data partitions survives a write.
    #[test]
    fn the_data_partitions_are_not_written() {
        let image = merged(0x123);
        let parts = regions(&image).expect("regions");
        let spans: Vec<(usize, usize)> = parts.iter().map(|(o, b)| (*o, b.len())).collect();
        assert_eq!(spans, [(0, 0x9000), (0x10000, 0x123)]);
    }

    #[test]
    fn an_image_without_an_app_is_refused() {
        let mut image = merged(0);
        image.truncate(0x10000);
        assert!(regions(&image).is_err());
        assert!(regions(&[0xFF; 0x100]).is_err());
    }
}
