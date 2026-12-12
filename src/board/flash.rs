// SPDX-License-Identifier: MIT OR Apache-2.0
//! The flash fetch mode: what the cache runs at, and raising it to QIO.
//!
//! Quad is normally the second-stage bootloader's doing, and the bootloaders
//! probe-rs and espflash write stay on DIO. The ROM loads that bootloader in its
//! header's mode and cannot boot quad, so a quad header stops the image loading
//! instead. [`init`] therefore raises the flash itself, the way ESP-IDF's
//! bootloader does: set the chip's QE bit, then switch the cache's read mode
//! through the ROM. CoreS3 only: the Fire27's ESP32 has other cache calls.
//!
//! [`init`]: super::init

/// How the cache fetches from flash.
///
/// Worth reporting at boot because it is not a property of the image: code
/// and constants outside IRAM come over this bus, two lines wide in DIO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashFetch {
    /// Four data lines for both the address and the data phase.
    Qio,
    /// Four data lines for data only; the address goes out on one.
    Qout,
    /// Two data lines for both phases.
    Dio,
    /// Two data lines for data only.
    Dout,
    /// One line throughout.
    Single,
}

impl FlashFetch {
    /// The name esptool and ESP-IDF use for this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qio => "qio",
            Self::Qout => "qout",
            Self::Dio => "dio",
            Self::Dout => "dout",
            Self::Single => "slow",
        }
    }
}

/// Read back the mode the cache is fetching in.
#[must_use]
pub fn flash_fetch_mode() -> FlashFetch {
    // SPI0 is the controller the cache fetches through, and `ctrl` holds the
    // read-mode bits esptool names. Not `cache_fctrl`, which reads zero here.
    //
    // SAFETY: a read of one configuration register, owned by the cache.
    let ctrl = unsafe { &*esp_hal::peripherals::SPI0::PTR }.ctrl().read();
    if ctrl.fread_qio().bit_is_set() {
        FlashFetch::Qio
    } else if ctrl.fread_quad().bit_is_set() {
        FlashFetch::Qout
    } else if ctrl.fread_dio().bit_is_set() {
        FlashFetch::Dio
    } else if ctrl.fread_dual().bit_is_set() {
        FlashFetch::Dout
    } else {
        FlashFetch::Single
    }
}

/// Raise the flash to QIO unless the bootloader already did, and return the
/// mode the cache fetches in afterwards.
///
/// Stays on the lower mode when the chip's QE bit will not set: switching the
/// cache to four lines while the chip drives two would hang every fetch.
pub(super) fn raise_to_qio() -> FlashFetch {
    if flash_fetch_mode() != FlashFetch::Qio && !switch_with_caches_suspended() {
        warn!(
            "flash: QE bit will not set, the cache stays on {}",
            flash_fetch_mode().as_str()
        );
    }
    flash_fetch_mode()
}

/// Flash status-register commands, as JEDEC parts take them.
const RDSR: u8 = 0x05;
const RDSR2: u8 = 0x35;
const WREN: u8 = 0x06;
const WRSR: u8 = 0x01;
const WRSR2: u8 = 0x31;
/// QE is status register 2's bit 1.
const QE: u32 = 0x02;
/// WIP is status register 1's bit 0.
const WIP: u32 = 0x01;
/// Polls of WIP before a status write counts as failed: far past the ~15 ms a
/// status write takes.
const WIP_POLLS: u32 = 10_000_000;
/// `ESP_ROM_SPIFLASH_QIO_MODE`, the first entry of the ROM's read-mode enum.
const ROM_QIO_MODE: u32 = 0;

/// QE, then the read-mode switch, with both caches stopped: SPI0 reprogrammed
/// under an in-flight refill hangs the ROM's switch. Nothing between suspend
/// and resume may run from flash, so everything it calls is in RAM or ROM.
#[esp_hal::ram]
fn switch_with_caches_suspended() -> bool {
    unsafe extern "C" {
        fn esp_rom_spiflash_config_readmode(mode: u32) -> i32;
        fn esp_rom_spiflash_select_qio_pins(wp_gpio_num: u8, spiconfig: u32);
        fn esp_rom_efuse_get_flash_gpio_info() -> u32;
        fn esp_rom_efuse_get_flash_wp_gpio() -> u8;
        fn rom_Cache_Suspend_ICache() -> u32;
        fn Cache_Resume_ICache(state: u32);
        fn Cache_Suspend_DCache() -> u32;
        fn Cache_Resume_DCache(state: u32);
    }
    // SAFETY: the ROM routines, called as ESP-IDF's bootloader calls them, with
    // the caches stopped and interrupts off. The flash pins come from the
    // efuses, where this chip may have them reassigned.
    unsafe {
        let restore = critical_section::acquire();
        let icache = rom_Cache_Suspend_ICache();
        let dcache = Cache_Suspend_DCache();
        let qe = set_qe();
        if qe {
            esp_rom_spiflash_config_readmode(ROM_QIO_MODE);
            esp_rom_spiflash_select_qio_pins(
                esp_rom_efuse_get_flash_wp_gpio(),
                esp_rom_efuse_get_flash_gpio_info(),
            );
        }
        Cache_Resume_DCache(dcache);
        Cache_Resume_ICache(icache);
        critical_section::release(restore);
        qe
    }
}

/// Set QE unless it is set already; whether it is set now.
///
/// No one command sets QE on every part: ESP-IDF keeps a per-vendor table. The
/// two encodings it uses are tried in turn, `WRSR2` alone and then a 16-bit
/// `WRSR` with status register 1 written back as read, each verified.
#[esp_hal::ram]
fn set_qe() -> bool {
    if command(RDSR2, 0, 0, 8) & QE != 0 {
        return true;
    }
    let sr2 = command(RDSR2, 0, 0, 8);
    command(WREN, 0, 0, 0);
    command(WRSR2, sr2 | QE, 8, 0);
    if wait_idle() && command(RDSR2, 0, 0, 8) & QE != 0 {
        return true;
    }
    let sr1 = command(RDSR, 0, 0, 8);
    let sr2 = command(RDSR2, 0, 0, 8);
    command(WREN, 0, 0, 0);
    command(WRSR, sr1 | ((sr2 | QE) << 8), 16, 0);
    wait_idle() && command(RDSR2, 0, 0, 8) & QE != 0
}

/// Wait for a status write to finish; false if it never does.
#[esp_hal::ram]
fn wait_idle() -> bool {
    let mut polls = 0;
    while polls < WIP_POLLS {
        if command(RDSR, 0, 0, 8) & WIP == 0 {
            return true;
        }
        polls += 1;
    }
    false
}

/// One raw command on SPI1, ESP-IDF's `bootloader_execute_flash_command`: the
/// ROM has no call that writes status register 2.
///
/// WP is driven high for the command: a cleared `ctrl` drives it low, and the
/// chip then drops every status write without an error.
#[esp_hal::ram]
fn command(cmd: u8, mosi: u32, mosi_bits: u8, miso_bits: u8) -> u32 {
    // SAFETY: SPI1 is the flash's own controller, idle while the caches are
    // suspended, and every register written is restored before returning.
    let spi = unsafe { &*esp_hal::peripherals::SPI1::PTR };
    let saved = (
        spi.ctrl().read().bits(),
        spi.user().read().bits(),
        spi.user1().read().bits(),
        spi.user2().read().bits(),
    );
    unsafe {
        spi.ctrl().write(|w| w.bits(0).wp().set_bit());
        spi.user().write(|w| {
            w.bits(0)
                .usr_command()
                .set_bit()
                .usr_mosi()
                .bit(mosi_bits > 0)
                .usr_miso()
                .bit(miso_bits > 0)
        });
        spi.user1().write(|w| w.bits(0));
        spi.user2().write(|w| {
            w.usr_command_value()
                .bits(cmd.into())
                .usr_command_bitlen()
                .bits(7)
        });
        if mosi_bits > 0 {
            spi.mosi_dlen().write(|w| {
                w.usr_mosi_dbitlen()
                    .bits(u16::from(mosi_bits).saturating_sub(1))
            });
            spi.w(0).write(|w| w.bits(mosi));
        }
        spi.miso_dlen().write(|w| {
            w.usr_miso_dbitlen()
                .bits(u16::from(miso_bits).saturating_sub(1))
        });
    }
    spi.cmd().modify(|_, w| w.usr().set_bit());
    while spi.cmd().read().usr().bit_is_set() {}
    let miso = if miso_bits > 0 {
        spi.w(0).read().bits() & (u32::MAX >> 32u32.saturating_sub(miso_bits.into()))
    } else {
        0
    };
    unsafe {
        spi.ctrl().write(|w| w.bits(saved.0));
        spi.user().write(|w| w.bits(saved.1));
        spi.user1().write(|w| w.bits(saved.2));
        spi.user2().write(|w| w.bits(saved.3));
    }
    miso
}
