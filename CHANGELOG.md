# Changelog

All notable changes to this crate are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Removed

- **What knows the chip and no board is esp32-platform's now**, so this crate no
  longer carries its own copy. Take it from there instead:
  - `mem::init_heap_sized!`, `psram_map`, `psram_split`, `PsramSafe`,
    `psram_box`/`psram_vec`, `dma_buffer`, `assert_dma_capable`,
    `internal_free`/`external_free` → `esp32_platform::mem`. The `psram` feature
    is gone. `mem::init_heap(profile)` stays: the sizes are the board's.
  - `board::run_app_core` → `esp32_platform::app_core` (the `multicore` feature is gone).
  - `io::watchdog::watchdog_feed_loop` → `esp32_platform::watchdog::feed_loop`.
  - `driver::aes::Aes128` → `esp32_platform::aes::Aes128`.
  - `must_spawn!` → `esp32_platform::must_spawn!`.
  - `driver::onewire`, `driver::ds18b20`, `io::ow_temp` →
    `esp32_platform::rmt::onewire` (`OneWire`, `Ds18b20::run`).
    `driver::sk6812` → `esp32_platform::rmt::sk6812`. They take channels:
    `board::rmt::RmtChannels` stays, and `RmtChannels::new` takes the drivers'
    clock, `esp32_platform::rmt::CLOCK`. The masked ROM search is gone, with its
    feature `search-masks`.
  - `driver::radio` → the `esp32-platform-radio` crate (`wifi::start`,
    `ble::controller`), and with it the features `ble`, `wifi`, `wifi-sta`,
    `wifi-ap` and `coex`. An application that wants coexistence enables
    `esp-radio/coex`.
  - The build-time guards (PSRAM at opt-level 0, a linker that mislinks the
    Wi-Fi blobs) run in esp32-platform's build script.
- **The QIO raise was not released here:** an application on a CoreS3 calls
  `esp32_platform::flash::raise_to_qio()` after `board::init`.

### Added

- **`board::fire27::CONSOLE_BAUD`**: the rate the Fire27's console runs UART0 at,
  1 Mbaud, for the application's console to open it with.
- **The CoreS3 runs DCDC1 at 3.1 V from `board::init` on.** `init` sets up the
  AXP2101 power path over a briefly borrowed I2C0, so headless images get it too:
  at the PMIC's power-on 3.3 V, its over-voltage cut switched idle boards off.
  `board::cores3::configure_power_path` does the same for an image that skips `init`.
- **The CoreS3 sets its VBUS input limit by the cell's state**, which oxicharge
  did in its UI. Once a second a board task reads the AXP2101: a finished charge
  sets 100 mA, so the cell supplies the system (on USB with a full cell, VSYS
  went unsteady, and the LED bars and the DCDC over-voltage cut with it); under
  4000 mV it sets 1500 mA; in between the limit stays. Each change logs
  `PMIC: VBUS input limit <mA> mA (charge done <bool>, batt <mV> mV)`. The
  policy is `io::pmic::InputLimitPolicy`, host-tested.
- **The CoreS3's backlight is off from `board::init` on**, until the application
  lights it (`board::cores3::set_backlight`), as the display examples do once
  they hold a frame. The PMIC keeps DLDO1 on across an ESP reset, so a headless
  image showed the previous image's half-drawn frame, lit, and the idle board
  looked crashed.
- **`SystemResources` hands out RSA, SHA, and the TRNG's RNG and ADC1**
  (`trng: TrngResources`), on both boards. `Board::split` takes every
  peripheral, so an application that needed one of them could not use `split`,
  and on the CoreS3 that meant no way to the bus that `i2c0.start` gives.

### Changed

- **The CoreS3's `Board.i2c0` is a `board::cores3::SysI2c`**, and
  `i2c0.start(spawner)` is the way to the shared bus: it makes the bus async on
  the calling core, as `into_async()` did, and starts the input-limit task on
  that spawner's executor. No image uses the internal bus without the task.
  Replace `SharedI2cBus::new(board.i2c0.into_async())` with
  `board.i2c0.start(spawner)`. Fire27 is unchanged.

- **`Sk6812Driver::new` and `with_channel` take the frame buffer**, a
  `&'static mut [PulseCode; CODES]`. `write` built its frame on the stack and
  held it across the transmit: 24 codes of 4 bytes per LED in the caller's
  future. Lend one from a `StaticCell`, `[PulseCode::end_marker(); codes_for(n)]`.

### Fixed

- **A CoreS3 no longer panics at boot on its app core's stack guard** (fork
  pin `5e36923`). The fork watched the guard's whole 64-byte block, so painting
  the app core's stack tripped it whenever that stack was not 64-byte aligned.

- **esp-radio builds a TX frame in a static buffer per interface, not on the
  stack** (fork pin `01bb7d5`). Each transmit zeroed an MTU-sized array in its
  caller's frame, so embassy-net's poll and smoltcp's dispatch carried 1.5 KB
  for it.

- **The display's writes no longer carry a transfer's future.** A panel write
  went through `SpiDevice::transaction`, whose future holds room for every
  operation kind, a DMA transfer's descriptors included. The display's device
  is now `board::spi2::DisplaySpiDevice`, whose `write` drives the bus directly,
  and `FairSpiDevice::write` passes it through: 464 B less in every future that
  draws, `flush_frame_buffer` and `into_display_only` among them.
- **`heap` builds without a radio feature.** Only esp-radio named esp-alloc's
  chip, so its build script failed.
- **A missing `esp32-hil` stops the smoke and pair sets once**, naming it, where
  every case failed as "never printed" before.
- **CoreS3: the card reads again after a panel draw, through `PreparedCard::into_inner`.**
  A display transfer leaves GPIO35, MISO and DC in one pad, driven as DC. The
  card device from `into_inner` never handed it back, so every read after the
  first draw timed out (the `sd` example: CMD17, no response). It now releases
  the pad each time it takes the bus, as `acquire` already did.

### Removed

- **The console and the panic handler moved to `esp32-platform`**, which knows the
  chip and not the board: `io::console`, `io::console_line`, `io::console_ring`,
  `io::console_tap`, `io::console_flush`, `io::panic_crumb`, and the features
  `console-serial` and `panic-handler` are gone. An application enables
  `esp32-platform`'s `console` and `panic-handler` features and calls
  `esp32_platform::console::install(spawner, transport, filter)`, which returns the
  receive half that `install` returned as `Console { rx }`. The transport is
  `Transport::Uart0 { uart: board.uart0, tx: board.uart0_tx, rx: board.uart0_rx,
  baud: board::fire27::CONSOLE_BAUD }` on a Fire27, and
  `Transport::UsbSerialJtag(board.usb_device)` on a CoreS3. `take_panic_breadcrumb`,
  `send_line`, `send_record`, `flushed`, `set_tap` and the markers keep their
  names under `esp32_platform::console`. Without the R9 backstop's
  `console-serial` feature, a build with no serial calls `console::init(filter)`
  alone. The examples log through `esp-println`.

- **The HIL harness `m5stack-core-hil` (binary `m5stack-hil`) moved to
  [`esp32-platform`](https://github.com/emobotics-dev/esp32-platform) as `esp32-hil`**,
  merged with `korvo1-bsp`'s. This repository carries no harness: `tools/hil.sh` is
  gone, and the wrappers run the `esp32-hil` on `PATH` or in `$ESP32_HIL`. For a rig:
  the config variable is `ESP32_HIL_CONFIG`, the lock variable `ESP32_HIL_LOCK_DIR`,
  a `port` board in `hil.toml` must name its `chip`, and espflash reaches an
  ESP32-S3 only with `--recover`. A crate that used the library depends on
  `esp32-hil`, where `Board::cores3` is `Board::usb_jtag` and
  `FlashConfig::cores3`/`fire27` are `usb_jtag`/`esp32`.
- **Firmware identity moved to `esp32-platform`**, which knows the chip and not the
  board: the `app-desc` and `identity` features, `app_desc!`, `app_desc()`,
  `app_elf_sha256()`, the boot identity line, `markers::IDENTITY` and the
  `m5stack-core-build` crate are gone. An application takes
  `esp32_platform::app_desc!`, `esp32_platform_build::emit_identity_env` and
  `esp32_platform::identity::line()` instead, and prints the line itself. `heap`
  still pulls `esp-bootloader-esp-idf`; the examples call its `esp_app_desc!()`,
  print no identity, and `tools/` writes them with `esp32-hil --write`.
- **`monitor`, `stack` and the heap high-water moved to `esp32-platform`**, which
  carried no board in them: the `monitor`, `exec-trace` and `rtos-trace` features,
  `monitor::*`, `stack::*`, `mem::sample` and `mem::internal_high_water` are gone.
  An application enables `esp32-platform`'s `monitor` (and its trace features),
  calls `esp32_platform::stack::paint_main_stack()` just before `board::init()`,
  which no longer paints, and reads `esp32_platform::{monitor, heap}`. The build
  variable `BSP_LATENCY_WARN_US` is now `ESP32_PLATFORM_LATENCY_WARN_US`.

### Added

- **`board::cores3::power_reasons(i2c)`** reads why the AXP2101 last switched on
  and off; `PowerReasons::off_by_protection()` tells an undervoltage, overvoltage
  or overtemperature trip from a key or software power-off.
- **The build refuses a linker that mislinks the Wi-Fi blobs.** On an Xtensa target the
  build script links `linker-check/gnu-relocs.o` (the jump-table relocation and the
  `ASM_EXPAND` marker of Espressif's GNU-assembled blobs) with the consumer's linker and
  checks the result. esp-clang's own `ld.lld` drops the in-place addends and links an image
  that takes `Illegal` when Wi-Fi starts; rustc's unpatched rust-lld 23 crashes on the
  marker. GNU ld and esp-llvm's `ld.lld` pass.
- **`console::set_tap(&'static dyn Tap)`** registers a second reader of the
  console's output. The drain hands it every slice before the transmitter
  write, the `[CONSOLE-DROP` and `[CONSOLE-SHED` markers included, outside the
  ring's lock. The ring and the producers are untouched, so a stalled serial
  host cannot delay a producer.
- **`BleRadio::with_use(bt, BleUse { advertise, connections })`** sizes the
  BT controller for an advertiser and connections beside the scan. ESP32-S3
  feeds `max_connections` to `ble_max_act`, one slot pool for the scan, every
  advertising set and every connection; the scan-only `new` leaves no slot, so
  every `LE Set Advertising Parameters` failed with HCI Memory Capacity
  Exceeded. `new` is unchanged.

### Changed

- **A panic resets the board.** `console::on_panic` halted for an RWDT the
  consumer may not have armed, and the board stayed dark. It now arms the RWDT
  itself before anything else, for 1 s, and halts only with a debugger attached.
- **`PanicCrumb` holds bytes, not a `&'static str`.** Breaking: the `location`
  field is gone; use `file()`, `line`, `column` and `message()`, or print the
  crumb with `{}`. The pointer had read back as zeros after a reset.
- **On upstream esp-hal main**: `esp-radio` `=1.0.0-beta.2`,
  `esp-radio-rtos-driver` `0.4.2`; local and example builds take the fork's
  `local-main`, which is upstream main rebased plus our commits. Breaking for
  consumers:
  - `SoftwareInterrupts` carries `intr2` and `intr3` only: esp-rtos now owns
    `FROM_CPU_INTR0`/`1`, and `esp_rtos::start(timer)` and
    `start_second_core(cpu_ctrl, stack, f)` take no software interrupt;
  - the pulse counter is a unit, `PCNT0_UNIT1`, not the whole `PCNT`;
  - `wifi::AccessPointInfo` comes from `esp_radio::wifi::scan`.
- **CI image v9: the `esp` toolchain 1.99.0.0**, the one release every
  emobotics repo builds with; its LLVM is 22, so the coverage tools are too.

### Fixed

- **A log line is no longer formatted on the logging code's stack.** Every
  `log!` built its line in a 352 B buffer on the caller's stack, which put an
  832 B frame on every interrupt chain of every stack on the board (oxicharge's
  call-chain gate found it on all of them). Lines now go through static buffers:
  per core, one for thread context and level-1 handlers, which exclude each
  other because a thread masks level 1 while it formats, and one for every
  higher level. A context that finds its buffer taken writes the new marker
  **`[CONSOLE-NESTED]`** instead of its line and counts it in
  `console::nested_lines()`: a `Display` that logs, or a level-3 handler
  preempting a level-2 one mid-format. `send_line` and `send_record` no longer
  hold a line or header across their wait for ring space, and `on_panic` uses
  a static line and drain chunk. Measured on oxicharge's CoreS3 SECC:
  `ConsoleLogger::log` 832 to 64 B (plus 112 B for the claim), `on_panic` 384 to
  64 B. Cost: 1 865 B of static internal RAM.
- **The PPS loop no longer runs transactions back to back.** It paced its
  slots with a `Ticker`, which fires every missed period at once when the loop
  is late, so an executor stall longer than a slot (25 ms) produced exactly
  the back-to-back transactions the module NACKs. The failures kept the loop
  late, and the PPS readings went stale for over 200 ms (seen in the field as
  a 221 ms gap). A slot now starts on the grid when on time, and otherwise a
  full `PPS_MIN_GAP_MS` after the previous transaction ended: a stall skips
  slots. Pure, in `io::pps_plan::next_slot_start`, with host tests.

### Changed

- **`PpsResources` takes `on_usb_power: Option<fn(Option<bool>)>`**, the
  board's USB-power read on the same bus. When set, the loop runs it once a
  second in place of one tick's second bank read (`Slot::Aux`), so it is
  spaced from the module's traffic like every other slot. Pass `None` to keep
  the loop to the module alone.

- **`Axp2101Driver::vbus_present` reports VBUS, not the battery.** It tested
  status bit 3, which is battery-connected; VBUS good is bit 5 (XPowersLib
  `isVbusGood`, M5Unified `isVBUS`). A CoreS3 with a cell read "USB" on battery
  and the example's 5 V-rail guard, copied from M5Unified, decided on the
  battery flag.

- **An over-long log argument is no longer dropped without a trace.** A line
  is formatted into a 352 B buffer, and `heapless::String` refuses a `{}`
  argument that does not fit whole, so the argument vanished and the error was
  discarded: `[csv-hdr] ` arrived with nothing after it. The line is now cut at
  the last character that fits and ends in ` [CONSOLE-TRUNC]`
  (`markers::CONSOLE_TRUNC`). The formatter moved to `io::console_line`, which
  builds and is tested on the host.

### Added

- **`board::usb_powered(i2c)`**: whether USB powers the board, from the PMIC
  (IP5306 on Fire27, AXP2101 VBUS-good on CoreS3), with `board::PmicError`, so
  an application tells a bench from an installed unit without naming either
  chip.

- **`console::send_record(&str)`** writes one line of any length up to the
  ring, whole, back-pressured like `send_line`: for data records that must not
  be cut. Consumers had been splitting them into continuation lines to get past
  the line buffer.

### Changed

- **The PPS link answers on every tick.** `pps_loop` runs one transaction per
  25 ms slot, four per 100 ms tick: write the setpoints, read the bank
  `0x04..=0x1F`, write ENABLE only on mismatch, read the bank. A command reaches
  the module within a tick (was up to 500 ms), a reading is at most 50 ms old
  (was 500 ms, 100 ms for the input voltage), and every write is verified by
  readback. Two measured causes of missed polls are gone: a 50 us SCL timeout
  shorter than the module's 100-200 us clock stretch, and transactions issued
  back to back, which the module NACKs. The loop never retires; a failing link
  is logged as an episode, and a once-a-minute `PPS link: <n> transactions,
  <m> failed` line proves a quiet log means a live link. ENABLE = 1 is written only once the module holds the
  commanded setpoints. Breaking: `PpsSetpoint` is `{ voltage, current: f32
  (NaN = do not write), enabled: Option<bool> }`, `PpsReadings` gains
  `enabled`, `voltage_set`, `current_set`, `fresh`, `pps_loop` drops
  `on_input_voltage` and returns `!`, and the per-register driver getters and
  setters are replaced by `read_bank`, `write_setpoints`, `write_enable`.
  Register map: `docs/pps-register-map.md`.
- **The library has host tests for its hardware-free modules.** esp-*
  dependencies are target-only and chip modules are gated on
  `target_os = "none"`, so `cargo test --lib --target <host>` builds just the
  pure code; CI runs it natively and under Miri. First user: the PPS slot
  planner (`io::pps_plan`, 8 tests).
- **I2C bus timeout 1 ms on both boards** (`BusCycles(400)`, was 20, ~50 us),
  plus a 3 ms software deadline per transaction on fire27, so a stuck
  transaction cannot hold the APP-core executor longer than that.

- **`TouchButtons` judges each contact as a stroke, and a swipe is no key.**
  A key fired on whatever zone the finger was in at the poll that classified
  it, so a drag that started above the strip and crossed it, or started in it
  and left, fired a key nobody pressed. Now a key needs a stroke that STARTS in
  its zone and travels at most `tap_slop_px` (24 px); anything else emits
  nothing. Breaking: `TouchButtonsConfig` gains `tap_slop_px` and
  `double_tap_ms`, so a struct literal without `..Default::default()` stops
  compiling.

- **A disconnected DS18B20 now reads as absent, and a reconnected one comes
  back by itself.** Three holes made it read as *stuck at its last value*:
  the presence pulse before `Convert T` was taken and ignored, the cached ROM
  addresses were never dropped, and an all-zero scratchpad **passes** the
  CRC — `crc8` of eight 0x00 bytes is 0x00 — so a bus held low decoded as a
  plausible 0 degC rather than a fault. Now: no presence pulse clears the
  cache and returns nothing (consumers see an empty slice, so the field goes
  NaN), a cycle where fewer sensors answer than are cached re-enumerates on
  the next one, and a scratchpad of all 0x00 or all 0xFF is
  `ScratchpadNotAnswered`. Measured on fire27: NaN for the whole disconnect,
  rediscovered and reading 22.81 degC within two cycles of plugging back in.

- **The power mode is re-read every cycle**, not only at a scan, so a sensor
  rewired between two and three wires is followed. The stale direction was
  silently wrong: polling a parasite device returns at once and yields a stale
  reading with a valid CRC.

- **A 1-Wire bus error no longer kills `io::ow_temp::ow_loop`.** It logged one
  line and returned, so a single bad read at boot silenced temperatures for the
  whole power cycle — and a bus error is usually about the wiring (a pin
  swapped, a sensor shorting the line, a connector unplugged), which is exactly
  the case that recovers by itself. The error is now named (`InputNotHigh`, a
  line that never released, a CRC fault — previously all of them read
  "OneWire bus error"), repeats each cycle while it persists, and the cached
  addresses plus the power mode found with them are dropped, since both
  described a bus that was working. Consumers get an empty slice, so a lost
  sensor reads as absent rather than holding its last value for ever.

### Added

- **`TouchButtons::next_input` reports a double tap above the strip**
  (`TouchInput::DoubleTap`): two still taps, the second touching down within
  `double_tap_ms` (400 ms, `0` = off) of the first's release. `next_event`
  still yields keys only.

- **Parasite-powered (two-wire) DS18B20 sensors work on the same code path.**
  The bus is asked how it is powered — Read Power Supply (`0xB4`) after a Skip
  ROM, re-established at every `rescan` — so nothing has to be configured and
  a wrongly-wired sensor cannot be mis-declared. Externally powered keeps the
  fast poll of the read slot; parasitic cannot answer one during conversion
  (and the datasheet forbids asking), so the bus is held HIGH for the full
  750 ms instead, which feeds the device from the data line.

  `OneWire::strong_pull_up` does that with the RMT itself: the channel's idle
  output is driven, which the TX inverter turns into a high pad. No pad handle
  and no `unsafe` — see the note in `OneWire::new` for why the obvious
  alternative (stealing the pin to reconfigure it) is not available.

  Mixed buses take the conservative answer: any parasite device makes the whole
  bus parasitic, which does no harm to an externally-powered one. The cost of
  the parasitic path is that a dead sensor is no longer detectable at the wait
  — it surfaces one step later as a scratchpad CRC failure, which makes that
  check load-bearing there. Verified on a fire27 with a two-wire DS18B20 on
  Grove B: detected, 21.94 degC read repeatedly.

- **`driver::aes::Aes128`** — one 16-byte block under a 128-bit key, on the
  accelerator. That is what short-message crypto is built from: a CTR
  keystream for a single block is `encrypt_block(key, nonce)` and the caller
  XORs. It replaces a software cipher that costs ~3.6 KiB of code on xtensa and
  re-expands the key schedule per message.

- **`SystemResources::aes`** hands out the AES accelerator, like `flash` and
  `lpwr`: it has no board wiring, and a consumer decrypting on a hot path wants
  it rather than a software cipher — on xtensa that is kilobytes of code plus a
  key schedule per message. esp-hal's driver does ECB/CBC/OFB/CTR; one
  `encrypt` call is one 16-byte block.

- **`board::rmt::RmtChannels`** splits the RMT once and names the channel each
  consumer gets. Both RMT drivers used to take `RMT<'static>` by value and both
  configured channel 0, so an application could have DS18B20 temperatures or
  SK6812 light bars and not both — on hardware with eight channels. Channel
  assignment is per chip, because neither RX capability nor channel RAM is
  uniform; the module docs carry the table.

### Changed

- **Breaking: `Ds18b20Driver::with_channels` and `Sk6812Driver::with_channel`**
  take channels from `RmtChannels` instead of the whole peripheral. The
  by-value constructors stay for an application that drives nothing else.

- **Breaking: `Sk6812Driver` is generic over its frame size**
  (`Sk6812Driver::<{ codes_for(10) }>`, or the `Sk6812` alias for the default
  16 LEDs), and `uniform_frame` builds a frame as a `const`. The frame is one
  32-bit pulse code per bit — 968 B for ten LEDs — and a runtime frame must
  survive the transmit `await`, so it lands in the caller's future and in
  `.bss`. A fire27's whole main-task stack region has ~1.4 KiB of slack and its
  link assert rejected it; a `const` frame sits in `.rodata` and costs no RAM.

- **`Sk6812Driver::with_channel` claims a block count**, and the LED channel
  claims four blocks on the ESP32 (`board::rmt::LED_BLOCKS`). A ten-LED frame
  is 242 codes against 64 per block, and esp-hal refills a longer frame from
  the threshold interrupt every ~40 us; in a firmware with LVGL, BLE and SPI
  DMA that refill arrives late, and a late refill re-clocks what is still in
  the block, which an SK6812 reads as colour — the strip lights but shows a
  gradient down its length. Four blocks hold a whole frame. The RAM is inside
  the peripheral, so it costs no DRAM.
- **Breaking: `io::pps::pps_loop` takes a fourth callback, `on_input_voltage`,
  and polls the input voltage every 100 ms** between the unchanged 500 ms full
  cycles. That reading is a host's over-voltage protection input and it is one
  4-byte register (~200 us of bus time at 400 kHz), so there is no reason for it
  to wait on the five-register cycle and the setpoint write. Worst-case
  detection latency on a fire27 measures 165 ms, against 500 ms+ before.

  A failed fast read does **not** spend the consecutive-error budget: that
  budget decides whether the module is reachable at all, and a bus hiccup must
  not retire the task. Misses are counted and the delta is reported by the next
  full cycle at `warn!`, which is a level a consumer sees without opting in —
  a `debug!` here would make "no misses" indistinguishable from a dead channel.
  Measured on a fire27 bench: 4 isolated misses in ~900 fast polls.

  Each fast read is bounded by its own 100 ms slot rather than a multiple of
  it: a single-register read is ~200 us of bus time, and a longer deadline
  would let one stuck read outlast a consumer's staleness window by itself.

- **Breaking: `cores3::power_display_reset` no longer switches the backlight
  on, and `cores3::backlight_off` is now `cores3::set_backlight(i2c, on)`.**
  The bring-up lit DLDO1 before the display was initialised, and the ILI9342C
  keeps its framebuffer across a CPU reset — so the first thing a user saw after
  a restart was the *previous* boot's last frame, held for the whole of display
  init. Nothing in the driver could clear it, because the backlight was already
  on before any caller got the panel back. Lighting it is now the caller's, at
  the point it has a frame: the three in-tree examples do it immediately after
  their display init. The two directions were also one register write behind two
  names; `set_backlight` is that write, and `on` is no longer reachable only as
  a side effect of bring-up.

## [0.7.0] - 2026-09-09

Breaking: the esp-hal 1.2 port changes four public surfaces (see *Changed*).
Pre-1.0 semver as cargo reads it, so breaking bumps the minor.

**#65 is fixed, in esp-hal rather than here.** On ESP32/ESP32-S2 the SPI
completion flag `trans_done` and its interrupt enable share `SPI_SLAVE_REG`, so
the read-modify-write that arms the interrupt could write a stale zero over a
completion landing inside it. No interrupt followed and the transfer's waiter
never woke. Only a transfer short enough to finish inside that window can lose
the flag, which is why a display flush wedged on 1-byte commands while bulk
pixel writes never did. The non-DMA `SpiFuture` already re-checked for exactly
this; the DMA future did not. Fixed on the fork's `local-1.2`, which this
release pins.

An earlier attempt — a 32-byte DMA threshold on `display_config()` — was
withdrawn: it is peripheral state rather than per-device, and on ESP32 with a
card on the shared bus it broke SD init outright (`timeouts=5, never ready`
against `timeouts=0, ready on attempt 0`). It masked the defect instead of
fixing it.

`ex-ui-app-core` is no longer a `compile_error!` on ESP32: render-on-APP now
holds 31 fps for 180 s across every load profile, where it previously wedged
after 7.4 s.

**If you `[patch]` this crate, move your version requirement to `0.7` in the
same commit.** A patch entry whose version fails the requirement is dropped
*silently*: cargo then resolves the published crate from crates.io instead, and
you get a stale copy with none of your pin in it. A consumer requiring `0.6`
while patching 0.7.0 sees errors naming `m5stack-core v0.6.0` and its
`esp-rom-sys =0.1.4`, which look like a regression here and are not. Measured on
a consumer during this release, not theorised.

**0.7.0 ships from git, not crates.io.** Take it with a `git` dependency and
this tag:

```toml
m5stack-core = { git = "https://github.com/emobotics-dev/m5stack-core.git", tag = "v0.7.0", features = ["fire27"] }
```

Why: `cargo publish` cannot resolve, and waiting on the fix is out of our hands.
The crates.io artifact for `esp-radio 1.0.0-beta.0` requires `esp-hal ~1.1.0`,
while *the same version number* in esp-hal's own tree requires `~1.2.0` —
upstream bumped it and never re-published. crates.io forbids `git` dependencies,
so a published crate must name that stale artifact, and cargo obeys the artifact
rather than our `[patch]`. Making esp-radio `optional` does not help either;
cargo resolves optional dependencies into the lockfile regardless (measured
again on this stack, not assumed).

Nothing is degraded by this. `[patch.crates-io]` already supplies esp-hal,
esp-radio and the rest from one fork commit, which is what every local, CI and
HIL build has used throughout. A git consumer gets exactly what was tested here;
a crates.io consumer would have got a graph nobody can resolve. If esp-radio is
ever published from a 1.2-era tree, `cargo package` starts working with no
change on our side.

### Fixed

- **The BLE controller task stack is 10 KB, was 8 KB.** A consumer measured a
  7120 B high-water of 8272 on fire27 — 1152 B before the stack guard the
  constant exists to keep clear — flat across a 70 s run and byte-identical
  over three. 10 KB restores the ~69% margin the 8 KB choice had when it was
  made; deliberately not more, since it costs heap and fire27 already fails
  LVGL pool allocations on contiguity. No cause is claimed: earlier builds
  measured ~5700 B but differ in two revs at once. Measured by a consumer, not
  here — no board in this tree implements `SystemMonitor::thread_stacks`, so
  the BSP cannot observe this at all.

- **A log line could cut a queued `:cat` dump line in half.** `send_line`
  reserves ring space for a whole line, but the reservation covers only the
  moment of writing — those bytes are then the *oldest* in the ring, and the
  log path overwrote oldest-first, byte by byte. The documented "lossless"
  guarantee therefore held only when nothing else logged. Seen on fire27 in 2
  of 3 runs, where 1 Mbaud UART0 drains slower than the hot path fills; cores3
  never reached a full ring. The log path now drops a line that does not fit
  rather than overwriting, so the ring holds whole lines only and no reader
  sees a truncated record; it still never blocks. Under sustained overflow the
  surviving lines are now the *old* end rather than the recent one. The panic
  path still overwrites, deliberately.

  Shedding gets a **new marker, `[CONSOLE-SHED nB]`**, separate from
  `[CONSOLE-DROP nB]`. They are different events — bounded intended loss versus
  a cut record — and one literal for both means no gate can tell them apart; it
  also silently changed what the old literal asserted. After the split,
  `[CONSOLE-DROP` outside a panic is unreachable, so it appearing at all is a
  defect report. Gates keyed on `[CONSOLE-DROP` should keep failing; a shed is
  worth recording, not failing.

- **Console markers no longer splice themselves through a record.** They bypass
  the ring so they cannot be overwritten, but they were emitted at an arbitrary
  chunk boundary, so a marker falling due while a record spanned two chunks
  landed inside it — every byte present, yet a reader sees a truncated line and
  an orphan tail. They now emit only when TX is at a record boundary. A parser
  that does not rejoin across a marker line will read the old captures as
  truncation; they are not.

- **The SD power-up idle is word-aligned.** 10 bytes is not a multiple of 4, so
  `finish_sd`'s >=74-clock idle took the DMA copy path — the one that can stop
  raising `TransferDone` and park the driver holding the bus guard. Now 12 bytes
  / 96 clocks.

- **CoreS3: the panel stayed black for every LVGL/display-only build.**
  `board::spi2`'s display-only bring-up drives DC as a real `Output` on GPIO35,
  but wrapped the device in `FairSpiDevice::new_display`, whose `applies_dc`
  makes the bus arbiter re-drive GPIO35 from `Gpio35Dc`'s recorded level on
  every transaction. That recorder belongs to the *shared* (SD + display) path
  and is never written here, so it kept its initial value and pinned DC to one
  level: every panel init command was clocked in as data, the panel never left
  reset, and the flush went on counting ops into a display that was not
  listening.

  The firmware looked healthy throughout — `Display ready`, `app task alive:`,
  `fps=31 flush=32ops` — which is why it survived a serial-only test pass. Seen
  independently from a consumer's own threaded UI on the same BSP path.

  Fixed by using `FairSpiDevice::new`, which keeps the fairness and leaves DC to
  the pin that owns it. The shared/SD path is unchanged: it does use `Gpio35Dc`,
  and `applies_dc` is correct there.


- **The ILI9342C ran on its power-on gamma curve.** lcd-async's stock model
  sends MADCTL, inversion, COLMOD, NORON, SLPOUT and DISPON and stops, so the
  gamma (`0xE0`/`0xE1`) and power (`0xC0`/`0xC1`/`0xC5`) registers were never
  programmed. Measured on a Fire27, that lifted the dark end by roughly 8x — a
  framebuffer `(8, 8, 8)` read as mid-grey instead of near-black, making the dark
  half of a palette unusable as designed (#97).

  `board::display` now drives the panel through `M5Ili9342cRgb565`, which
  delegates to the stock model's init and then programs M5Stack's own sequence
  (from M5GFX `Panel_ILI9342::getInitCommands()`). Verified on glass on both
  boards, against a stubbed-gamma build as the control.

  No app-side change is needed — every path that hands out a panel runs the same
  init. `Ili9342c<DI, RST>` keeps its name but is now a `Display` over the new
  model, so code naming `lcd_async::models::ILI9342CRgb565` explicitly must be
  updated.

### Added

- **`examples/sd.rs` now interleaves card reads with panel draws** before it
  mounts, instead of running all SD I/O and then all drawing. Two devices that
  never alternate cannot expose anything that leaks between them, and
  `min_async_transfer_size` leaks: it is peripheral state, kept off the card
  only by `SpiDeviceWithConfig` re-applying per transaction — as the 40 MHz
  clock already is. Measured 40/40 on CoreS3, where each swap also re-muxes
  GPIO35 between MISO and DC. Not measured on Fire27: no card in that slot, so
  `init()` fails and the phase is skipped.

- **Soft-AP support: `wifi::Wifi::into_ap`** behind the `wifi-ap` feature, which
  was previously reserved and unimplemented. Returns an `ApRadio` that reports
  stations joining and leaving (`ApSettings`, `EventInfo`, `ConnectedInfo`). It
  stops at the WiFi link deliberately — handing out addresses needs a DHCP
  *server*, which `embassy-net` does not provide — and exposes `interface()` for
  an application that wants to put a static-addressed stack on it.

- **`examples/wifi_pair.rs` — the two boards test each other's radio.** CoreS3
  beacons a soft-AP; Fire27 joins it; each prints the other's identity. Neither
  side's line can appear unless the other did its half, so it needs no external
  network and no credentials compiled in. `tools/hil-wifi-pair.sh` runs both
  boards concurrently and `tools/hil-smoke.sh --set pair` calls it.

  This is what finally exercises the esp-radio 1.0 rewrite on hardware —
  `Config::Station` vs `Config::AccessPoint`, `AuthenticationMethodConfig`,
  `Ssid`/`Password`, and both `Interface` singletons — which had been
  compile-verified only.

- Station association is now logged (`WiFi associated: …`). The failure path
  already warned, so success was the one outcome that left no trace, and it is
  the one a bring-up test wants to assert on.


- `examples/greyscale.rs` — a labelled checkerboard of all 32 neutral greys the
  RGB565 pipeline can express, for judging a panel's tone response by eye.
- README and `board::display` docs now state what an app must do for correct
  colour (nothing) and the three things it can still get wrong: neutral greys
  need `r == b` and `g == 2 * r`, 32 steps is the RGB565 ceiling rather than a
  gamma limit, and a `SWRESET` after bring-up silently restores the power-on
  curve.
- **HIL runs record the panel on video, automatically.** `cores3-run.sh` /
  `fire27-run.sh` now start `tools/panel-video.sh` for the whole run — flash and
  reset included — leaving `work/hil/<board>-<example>-panel.mp4` beside the
  serial transcript. `PANEL_VIDEO=0` opts out; a missing phone warns rather than
  failing a run that never needed a camera.

  It replaces photographing the screen by hand, because nearly every display
  question is about *time* — first pixel, tearing, flicker, which frame an
  artefact appeared on — and a still answers none of them. Frames come out with
  `ffmpeg` afterwards, so the still workflow is a subset. Colour is explicitly
  not trustworthy from it: the camera and the encoder both move it, so the
  recording shows behaviour and colour is judged on the glass.

  `scrcpy 4.1` is installed in `.devcontainer/Dockerfile` from the upstream
  prebuilt, pinned by sha256 — Debian's package predates the camera source
  entirely, and the prebuilt bundles SDL 3, the ffmpeg libraries and libusb, so
  it adds no apt dependency. Its bundled `adb` is deleted deliberately: scrcpy
  prefers the one beside its own binary, and at 37.0.0 against the base image's
  29.0.6 the two kill each other's servers, which would break the existing
  `phone-camera` flow mid-capture.

### Removed

- **The CoreS3 `esp32s3 = "=0.35.2"` consumer pin is gone from the README**
  (#95). It worked around esp-hal 1.1.x calling PAC names that `esp32s3` 0.35.3
  had renamed; esp-hal 1.2 adopts the new names and requires `^0.36`, so the pin
  no longer helps — it now *breaks* a consumer, being unsatisfiable against the
  PAC this crate resolves.

### Changed

- **Releasing is blocked upstream while this stack is in use.** `esp-radio` is
  non-optional and **no published esp-radio accepts esp-hal 1.2** — the newest,
  `1.0.0-beta.0`, still names the 1.1 series — so `cargo package` cannot resolve
  the stock graph. Local and example builds are unaffected (`[patch]` supplies
  the fork). Making esp-radio optional does not help: cargo resolves optional
  dependencies into the lockfile regardless. esp-radio is now the *only* thing
  holding a release: esp-hal 1.2 is published stable and this crate requires it
  as `1.2`, so consumers no longer need a pre-release opt-in.

- **Ported to the esp-hal 1.2 stack** — `esp-hal` `1.2`, `esp-radio`
  `=1.0.0-beta.0`, `esp-sync` `=0.3.0`, `esp-alloc` `=0.11.0`, `esp-rtos`
  `=0.4.0`, `esp-bootloader-esp-idf` `=0.6.0`, `esp-rom-sys` `=0.1.5`; the fork
  used for local/example builds moves to `local-1.2`, which sits on upstream's
  stable 1.2.1. `esp-hal` is deliberately **not** exact-pinned: an exact pin
  cannot accept a patch release, so cargo keeps a second esp-hal beside the
  patched one and the clash surfaces as an `esp-riscv-rt` links collision that
  names neither the pin nor the cause. Breaking for consumers, in four places:

  - **`SystemResources::sw_int` is a `board::SoftwareInterrupts`**, holding the
    four `FROM_CPU_INTRn` singletons as `intr0`..`intr3`. esp-hal removed
    `SoftwareInterruptControl`; `esp_rtos::start` and `InterruptExecutor::new`
    now take the peripheral singleton directly, so
    `board.system.sw_int.software_interrupt0` becomes
    `board.system.sw_int.intr0`. `board::run_app_core` takes the singleton too.
  - **`wifi::StaCredentials` drops `password`**, and `auth` is now an
    `AuthenticationMethodConfig`, which carries the pre-shared key in the
    variant that uses one. esp-radio 1.0 pairs the two, so an `Open` network can
    no longer be handed a password by mistake. `Password` is re-exported for
    building it; the SSID is still a `&str`, converted and length-checked on the
    way in.
  - **`wifi::WifiError` gains `StationTaken`.** The station interface is a
    singleton in esp-radio 1.0, so `into_sta` claims it and reports the clash
    rather than panicking. It is claimed there rather than in `Wifi::new`, so a
    scan-only build never holds it.
  - **`board::spi2::SpiBusType` is now `SpiDma`**, esp-hal having merged
    `SpiDmaBus` into it. The erased DMA channel types also lost their `Any`
    prefix (`AnySpiDmaChannel` → `SpiDmaChannel`), and the ESP32-S3's is now
    `AhbGdmaChannel` — named for the bus, since 1.2 adds an AXI GDMA alongside.

  MSRV is unchanged at **1.96**, still above the esp-hal family's own (now
  1.95). No behavioural change is intended on either board.

- **The fork rebased onto stable esp-hal 1.2.1**, and carries **40** commits on
  top of it. Sixteen of the previous branch's 25 patches were absorbed by esp-hal
  1.2 outright — the SPI `Cell`/`DmaState` data races, the ESP32 SPI hang, the
  zero-copy `write_async` path, the USB-serial fixes, and the `esp32s3` PAC
  renames that made the CoreS3 consumer pin necessary. The count rose anyway,
  because the fork picked up an esp32s31 port and further SPI/DMA, linker and
  diagnostic work. Where upstream solves a problem we had patched, this crate
  takes upstream's solution. The README groups the 40 and says to re-derive with
  `git log esp-hal-v1.2.1..<rev>` rather than trust it after a bump.

- **`trouble-host` moves to 0.7**, releasing a hold that was never about
  trouble-host: it needs bt-hci 0.9, and the fork's `esp-radio` now links 0.9
  where 0.18 linked 0.8. The BSP exposes only the controller and names no
  bt-hci type itself, so this reaches the examples alone. Note the *published*
  `esp-radio 1.0.0-beta.0` still declares `bt-hci ^0.8` — the pairing documented
  here is the fork's.

- **`oxivgl` 0.9.1 and `oxivgl-sys` 0.2.5 come from crates.io — the `[patch]`
  is gone.** Published oxivgl 0.8.0 named the esp-hal 1.1 series, which cannot
  select 1.2, and it is an *unconditional* dev-dependency (cargo forbids
  optional dev-deps) — so it blocked **every** example target, not just the LVGL
  ones. That is what the git patch existed for, and 0.9.1 being published ends
  it: no git dependency, no rev to go stale, and a version requirement cargo
  can resolve on its own.

  Both halves still have to agree — `oxivgl-sys` emits the
  `oxivgl_render_scratch_*` hooks whose Rust side lives in `oxivgl` — but the
  registry now enforces that through its own version requirement rather than
  through two pins we keep in step by hand.

- **HIL: the board lock is an `flock(2)` on a machine-wide path** (#96). It was
  a lockfile holding a pid, kept under `--out` — which is per-checkout, so two
  checkouts driving one board never saw each other's claim and one flashed over
  the other's live run. Moving it to a shared path alone would have made things
  *worse*: the staleness test read `/proc/<pid>` in the caller's PID namespace,
  so across two containers each side sees the other's live holder as absent,
  declares the lock stale, takes the board, and prints a reassuring "took over a
  stale lock". `flock` has no liveness test to get wrong — the kernel releases
  the lock when the descriptor closes, including on `SIGKILL`, so the takeover
  path that produced that lie is gone rather than fixed.

  The directory is `--lock-dir`, else `$M5STACK_HIL_LOCK_DIR`, else `/worktrees`
  or `~/worktrees`; failing those it falls back to `/run/lock` or `/tmp` **and
  warns**, because a lock nobody else can see looks exactly like one that works.
  `--out` keeps the transcripts and no longer decides the lock's scope.

  Verified on the bench, not just in tests: a second run is refused and quotes
  the holder's checkout and command line without touching the board, and a
  `SIGKILL`ed holder leaves it immediately reclaimable. `BoardLock::acquire`
  keeps its signature; `took_over_stale()` is gone, having described a state
  that can no longer exist.

## [0.6.1] - 2026-08-22

### Fixed

- **0.6.0 could not be built by anyone consuming it from crates.io.** `build.rs`
  emitted `cargo:rustc-link-arg-examples` unconditionally, and `[package]
  include` omits `examples/` — so the published crate has no example target and
  cargo *rejects* the instruction rather than ignoring it: *"invalid instruction
  `cargo:rustc-link-arg-examples` ... does not have a example target"*. The build
  died before compiling anything, on every feature set and every target.

  It is emitted only when `examples/` exists now, which is true in the repository
  and never in the published crate.

  Nothing in the release process could have caught it: `cargo package`,
  `cargo publish --dry-run` and CI all build a tree that still has `examples/`.
  Only unpacking the `.crate` and building *that* reproduces what a consumer
  gets — which is now the check to run before publishing.

## [0.6.0] - 2026-08-22

### Known issue

- **CoreS3 requires `esp32s3 = "=0.35.2"` in the consumer's manifest.** The PAC's
  0.35.3 renamed `USB0` to `USB_FS` and de-prefixed the RTC_CNTL `EXT_WAKEUP1`
  accessors — renames only, same address and register layout, but shipped in a
  *patch* release. esp-hal 1.1.2 still calls the old names and asks only for
  `^0.35`, so a fresh resolve fails to compile (`E0433`, `E0599`). Not specific
  to this crate: reproducible with nothing but stock `esp-hal =1.1.2` and
  `esp32s3 =0.35.3`, and anything on esp-hal 1.1.x for ESP32-S3 is affected.
  Fire27 is unaffected.

  The bound is deliberately **not** carried here — this crate calls no PAC API,
  so the constraint belongs to esp-hal, and pinning it here would block esp32s3
  0.36 downstream long after the cause is gone. Upstream has already merged the
  adaptation (esp-pacs #444, esp-hal #5558); drop the pin when an esp-hal release
  carries it. See the README for the full explanation.

### Added

- **`mem::init_heap_sized!`** (#79): registers the global heap's DRAM regions at
  explicit sizes, for a binary whose own workload sets the number and which no
  `HeapProfile` can express. A macro rather than a function because
  `heap_allocator!` sizes a `static`, so the size has to arrive as a literal at
  the expansion site. `esp_alloc` and `esp_hal` are re-exported from the crate
  root so the macro resolves them at the caller without the caller importing
  either. `init_heap` keeps its signature and its sizes; the profiles now route
  through the new macro, so it is the path they all take rather than a second
  implementation beside them — if it breaks, every profile breaks with it.
- **PPS identity probe** (#78): `driver::pps::MODULE_ID` and
  `PpsDriver::probe()`, which reads registers 0x00/0x01 and requires `0x1041` —
  the value the module's own firmware hardcodes. It is the only register whose
  value does not depend on a conversion, so a coherent answer proves address,
  framing and byte order before any reading is believed. `io::pps::pps_loop`
  runs it at startup, retried 3× at the loop cadence; exhaustion logs and
  carries on, because the loop reaches the same verdict through the normal
  error path. The probe validates identity, not per-sample validity — a module
  can pass it and still return a garbage batch seconds later.
- `PpsError::is_transient()` — true for `NotReady` / `OutOfRange`, which are
  kept off `pps_loop`'s consecutive-error budget. That budget exists to shut
  down a bus with nothing on it; a module that is present and merely still
  converting is healthy, and spending the budget on it would turn a rare bad
  sample into a reliably dead PPS task.
- `PpsReadings::rejected` — readings discarded since boot, riding along on the
  next good batch. A rejection was otherwise visible only on the console, which
  is not attached in a vehicle.
- **Fair SPI2 arbitration** (#86): the display and the SD card queue for the
  shared bus in arrival order, so neither can monopolise it. `board::spi2`
  gained `permit_stats() -> PermitStats` — arrivals, grants and releases per
  side, where `got - rel` is what that side holds right now. That separates a
  holder parked mid-command from a permit lost outright from a queue whose head
  is never polled: three failures that look identical from outside and were
  being told apart by argument. Diagnostic only — nothing reads it to decide
  anything, so a torn read costs a wrong log line, never behaviour.
- **`PreparedCard::acquire() -> Option<Spi2CardGuard>`** (#86) hands out the bus
  and the chip-select together. An `SpiDevice` drops CS on exit, so a driver
  that must hold it across command, token and payload could not express that
  through one.

### Changed

- **Breaking:** `PpsReadings` gained a public field and `PpsError` gained three
  variants (`NotReady`, `OutOfRange`, `WrongDevice`). Neither type is
  `#[non_exhaustive]`, so a consumer that writes a `PpsReadings` literal or
  matches `PpsError` exhaustively must be updated — this release takes a minor
  bump, not a patch.
- **MSRV raised to 1.96**, and `mem::PsramSafe` now denies atomics through the
  generic `Atomic<T>` rather than the ten aliases. From 1.96 every atomic is an
  alias of that one type, so `impl !PsramSafe for AtomicU32` reads as an impl on
  `Atomic<u32>` — a specialization, which negative impls forbid (`E0366`), and
  the crate no longer built on 1.96 or later at all. The rule it replaces was
  also incomplete: `AtomicI64`/`AtomicU64` were never listed, so on a target
  that has them the check failed open. Behaviour is otherwise unchanged —
  `UnsafeCell`, `Cell` and `RefCell` stay `PsramSafe`, and a reference or
  pointer to an atomic still is too.
- **Breaking:** `io::rpm` reports the pulse rate the hardware measures, not
  engine rpm (#86). `read_rpm` → `read_pulse_hz`, `rpm_loop` → `pulse_loop`,
  `on_rpm` → `on_pulse_hz`, and `RpmConfig` loses `pole_pairs` and
  `pulley_ratio`. Pole pairs and belt ratio are facts about the alternator and
  the engine it is bolted to, not about the board, so a BSP that knows them
  cannot be reused on another vehicle; the application owns the conversion. The
  value changes meaning as well as name — but every name changed too, so a stale
  caller fails to compile rather than quietly reporting Hz as rpm.
- **Breaking:** `SharedI2cBus` is no longer `Send`/`Sync` (#86, closes #83).
  Both claims the old `unsafe impl`s rested on had lapsed: I2C bring-up moved to
  the APP core, and cooperative scheduling is a statement about *access* while
  `Send` is one about moving a value between threads. `!Send` is now the
  compiler's to enforce, so moving the bus to another core is a build error
  rather than unchecked breakage.
- **Breaking:** `PreparedCard` is reshaped and `into_inner` now yields
  `FairSpiDevice<CardSpiDevice<PresenceCs<CS>>>` (#86) — the fairness wrapper is
  part of the type the consumer receives.
- **Breaking:** `board::spi2::Spi2Resources::into_display_only` returns
  `Result<_, DisplayOnlyError>` instead of `.expect()`-ing the SPI configure step
  (#86). A library crate must not panic on a caller's bad config
  (`conventions/rust-code.md` §6); `lcd_async`'s own error type has no variant
  for it, hence the wrapper.
- **esp-hal family pinned to `=1.1.2`** (#88), up from `=1.1.1`. This is
  consumer-visible because the crate re-exports `esp_hal`. The fork the examples
  patch to had already rebased onto 1.1.2, so a consumer patching the family to
  it by path got a pin no patch satisfied: cargo resolved a *second* esp-hal
  1.1.1 from crates.io and the build died on the `links = "esp-riscv-rt"`
  collision rather than on anything legible. `=1.1.2` is a real crates.io
  release, so the publish gate is unaffected.

### Fixed

- **A PPS reading the module never measured is no longer published as fact**
  (#78). `evaluate_result` turned any four bytes into an `f32`, so a batch in
  which the module answered perfectly at the I2C level while having nothing to
  report was handed up as data. Seen in the field once in ~10 000 samples: four
  NaNs plus a plausible-looking 31.36 V input voltage against a 26.51 V
  battery — enough to latch a consumer's over-voltage fault with the engine
  running. No I2C-level check could have caught it, because the transaction
  succeeded: the module ACKed and returned four well-formed bytes, and rubbish
  is bit-identical to a real reading there. The missing check was at the decode
  boundary, so readings are now rejected unless finite and within the range the
  hardware can produce. Since `read_pps` is all-or-nothing, rejecting one value
  discards the whole batch, which is what keeps the bad input voltage from
  escaping. The range check is deliberately loose and would *not* have caught
  31.36 V — it is a second net for wilder corruption, not the fix.
- **Per-module log filtering works again** (#86). It died silently when
  `esp-println` was dropped: that logger parsed `ESP_LOG`, ours hardcoded
  `Info`, and every `debug!` on target was discarded for eleven weeks with
  nothing anywhere failing. The console is the log backend, so the mechanism
  lives there and the policy string comes from the application:
  `io::console::init(spec)` takes an `RUST_LOG`-style filter. `init` now emits
  one `debug!`-level self-test marker, so a harness asserting it turns a dead
  filter into a loud failure rather than silence. The check stays cheap — a
  record at or above the default level returns immediately, and with no
  per-target directive that is the whole of it.
- **SD initialisation no longer runs at the display's clock** (#86). The display
  leaves 40 MHz on the bus, so SD init timed out five times out of five. The
  card's terms are restated on every acquire, and which user the peripheral is
  configured for lives in the mutex payload beside the bus, so the record and
  the hardware change under one lock and cannot disagree.
- **A display flush no longer starves the SD busy-poll** (#86). The mutex is not
  FIFO and the two users are asymmetric — a busy poll asks ~1000×/s while a
  flush holds the bus for a whole panel transfer. Measured before the fix:
  fire27 `:format` drifted from 440 ms to 9434 ms while cores3 sat unchanged.
- **A >20 s "STALL, card state unknown" is fixed at its cause** (#86).
  `apply_config` reprogrammed the clock divider with no idle check, and on esp32
  the clock-gate sequence around that write is `cfg`'d out; reprogramming a
  peripheral that has not finished left the next transfer armed but never
  completing, parked in the `TransferDone` wait while holding the bus. Letting
  the bus go idle first is the fix — making the reconfigure conditional merely
  cut the rate and left the fault latent.
- **CoreS3 builds against the current esp32s3 PAC again.** 0.35.3 renamed the
  `USB0` peripheral to `USB_FS` and dropped the redundant prefix from the
  RTC_CNTL `EXT_WAKEUP1` accessors (`ext_wakeup1_sel` → `sel`,
  `ext_wakeup1_status_clr` → `status_clr`), so esp-hal — which asks only for
  `^0.35` — stopped compiling (`E0433`, `E0599`) the moment a fresh resolve
  picked it up. Reproduced with nothing but stock `esp-hal =1.1.2` and
  `esp32s3 =0.35.3`, so it is a property of neither this crate nor the fork.

  These are renames and nothing more: the same address (`0x6008_0000`), a
  byte-identical register block, and the same svd2rust build. So the fork
  **follows** them rather than holding the PAC back — the metadata's `pac`
  override carries the peripheral rename, leaving esp-hal's own
  `peripherals::USB0` singleton and `otg_fs` untouched. `[patch.crates-io]`
  moves onto that commit, and a fresh resolve now takes 0.35.3.

  This crate declares no dependency on `esp32s3` and calls no PAC API; the
  constraint belongs to esp-hal, which names it. A consumer of the **published**
  crate still resolves stock esp-hal 1.1.2 and remains affected until the fix is
  upstream.
- **CoreS3 card responses no longer read back `0x00`** (#86). GPIO35 is both
  MISO and the display DC line, and the DC write used to take effect while the
  card was mid-command; it is now applied under the bus permit.

## [0.5.0] - 2026-08-01

Version 0.4.3 was prepared but never released — it was bumped and given a
changelog section, then never tagged, mirrored or published, so no user could
ever obtain it. Its one change is folded in below rather than left pointing at
a version that does not exist. The last release on crates.io was 0.4.2.

### Added

- **Firmware identity reporting** (#43): `app_elf_sha256()` — the built
  image's own content hash, straight off the esp-idf application descriptor,
  needs nothing from the consumer. New `app-desc` feature (implied by `heap`,
  as before) decouples the descriptor from the global heap, so a board that
  wants identity reporting without `esp-alloc` in the graph can enable just
  this.
- **`identity` feature** (implies `app-desc`): makes `app_desc!()`'s version
  field `<pkg>/<bin>/<features>/<hash><dirty>` (e.g.
  `demos/display/crypto-opt/0f63a4926303+`) instead of plain
  `CARGO_PKG_VERSION` — same call site, no application-code change.
  Forgetting the required `build.rs` wiring is a compile error (`env!()` has
  nothing to read), not a silent gap; a combination that doesn't fit the
  descriptor's fixed 31-byte field is also a compile error (a `const`
  assertion at the `app_desc!()` call site), not a silent truncation. Off by
  default; existing consumers are unaffected.
- **`project_name` is now `CARGO_BIN_NAME`**, not the package name, in both
  the default and `identity` cases — a package can have more than one
  `[[bin]]`, and only the per-binary compilation (where `app_desc!()`
  expands) knows which one is being built. The crate's own `CARGO_PKG_VERSION`
  is still logged (`version=`) even under `identity`, where the descriptor's
  own `version` field no longer holds it — `app_desc!()` exports it under a
  second small linker symbol for the boot log to read back.
- **New crate `m5stack-core-build`**: a host-only build-time helper —
  `emit_identity_env(features: &str, hash_len: usize)`, called once from a
  consumer's own `build.rs`, sets the `<features>/<hash><dirty>` env var
  `identity` requires (the package/binary names are joined in separately, by
  `app_desc!()` itself, since a `build.rs` runs once per package and can't
  know which binary it's describing). `hash_len` is another lever for the
  31-byte budget — the commit-hash abbreviation width, honoured **exactly**
  (clamped to a floor of 4). Optional; the env var can also be set by hand.

  Git state comes from [`vergen-gitcl`] rather than a hand-rolled `git`
  invocation (#48). That fixes a needless rebuild: the `rerun-if-changed` paths were
  derived from `CARGO_MANIFEST_DIR`, so for any consumer that is not the
  repository root — a workspace member, as `examples/demos` is — they named a
  `.git` that does not exist, and cargo re-ran the build script on *every*
  build. Measured here on a second, untouched build of one demo: 4.97 s before,
  0.18 s after. It also makes the width exact: `git rev-parse --short=<n>`
  treats `n` as a minimum and lengthens an ambiguous prefix, which could have
  spent the 31-byte budget as a repository aged.

[`vergen-gitcl`]: https://crates.io/crates/vergen-gitcl
- **Automatic boot-time identity log** (#43): `io::console::install` now logs
  the descriptor once — package/binary + git mark (or plain binary +
  version), and an `app_elf_sha256` prefix — as the first BSP-emitted line,
  right after the transport comes up and before the application's own
  logging, whenever `app-desc` is on (`markers::IDENTITY`). Requires
  `app_desc!()` to have been invoked somewhere in the binary; if it wasn't,
  this is a **link** error, not a missing log line — any consumer already
  enabling `app-desc`/`heap` is expected to call it.
- **`app_desc!("prefix")`** — an optional string-literal argument overrides
  the automatic `CARGO_PKG_NAME`/`CARGO_BIN_NAME` join in the `identity`
  mark, e.g. `app_desc!("oxichg/evcc-hl")` instead of the real (and, for a
  real project, often too long to fit the 31-byte field)
  `oxicharge-cores3/evcc-headless`. Nothing here abbreviates automatically —
  this is the caller's explicit choice, same reasoning as everywhere else in
  this design. `project_name` is unaffected, still the real `CARGO_BIN_NAME`.
  Default (no argument) is unchanged.
- **`app_desc()` is now public** — reads back the whole descriptor
  (`EspAppDesc`), not just the `app_elf_sha256()` convenience wrapper.
- **New crate `m5stack-core-hil` — a hardware-in-the-loop harness for both
  boards** (#46, #47, #55), binary `m5stack-hil`. A *host* crate: it is not
  part of the published library and adds nothing to a consumer's dependency
  graph, but it is what makes a claim like "verified on hardware" mean
  something specific in this repo. It owns the three things an ad-hoc
  `espflash` invocation gets wrong:

  - **Claiming a board.** One owner per board, keyed to the MAC rather than a
    `ttyACM` index (those renumber on replug). A live holder is *refused and
    reported* — never reclaimed, because killing the holder destroys another
    session's capture — while a dead holder's lock is taken over and the
    takeover is said out loud. Released on every exit path, including panics.
  - **Flashing only when needed.** `--ensure-image` compares the board's
    running `app_elf_sha256` against the hash of the ELF about to be flashed
    and skips the write when they already match, turning a ~15 s cycle into
    ~6 s. This is the first real consumer of the `identity` work above.
  - **Losing no output.** The harness attaches to the console *before* it
    resets, because the ESP32-S3's USB-Serial-JTAG discards output when no
    host is reading — reset-then-open captured **0 bytes** from a board
    emitting 1788 per boot. Before each reset the port is read until silent,
    then a cursor barrier is drawn: without that, a line left over from the
    *previous* boot satisfies a match and turns a broken build into a pass. A
    board that never goes quiet is reported as such rather than silently
    treated as clean.

  Both boards are covered, differing only in how the reset is delivered:
  CoreS3 over JTAG with the probe named explicitly (an unqualified
  `probe-rs reset` picks one of the probes on a shared bench, i.e. possibly
  someone else's board), Fire27 by pulsing RTS on the port the harness already
  holds — its USB-serial bridge is a separate chip from the ESP32, so the tty
  survives the reset. Verified on the bench with a negative control: stub the
  pulse and the identity is never captured, which rules out the reset being an
  artefact of the DTR edge that opening a tty produces.

  Boards are **named** in a gitignored `hil.toml` (see `hil.toml.example`), so
  swapping hardware or adding a rig is a config edit, not a code edit. Wrappers:
  `tools/cores3-run.sh`, `tools/fire27-run.sh`, `tools/hil.sh`.

### Changed

- **BREAKING: `mem::init_heap` no longer takes PSRAM, and PSRAM is never
  registered with the global allocator by default** (#41). Getting PSRAM into
  the global heap is a hazard for the *whole* crate graph, not just the
  caller — once a region carries external capability, every plain
  `alloc::vec!` / `Box` / `String` anywhere becomes eligible to silently spill
  into it once internal DRAM runs out (esp-alloc has no "external, but not for
  capability-less requests" region flag). `init_psram_heap` (map + register
  everything globally in one call) is removed.
  - `init_heap(profile, psram)` → `init_heap(profile)`. Binaries that don't
    need PSRAM: just drop the second argument.
  - New default: `mem::psram_map(psram) -> &'static mut [MaybeUninit<u8>]` —
    maps the whole region as a private slice, never touches the global heap.
  - `psram_split(psram, reserve: Option<usize>)` → `psram_split(psram,
    reserve: usize)`. The old `reserve: None` (fully private) is now
    `psram_map`; the old `reserve: Some(n)` is `psram_split(psram, n)`.
- **esp-hal fork rev bumped to `2fca1aa4`.** One of the six commits it picks
  up changes behaviour on both boards: the I2C driver now recovers the bus
  after **every** failed transaction, a NACK included. Earlier revisions
  skipped that recovery on ESP32 and rate-limited it on ESP32-S3, on the
  belief that its chip-wide `PeripheralClockControl::reset` fallback desynced
  the WiFi/BLE blob (#3, #10). That was a misattribution — the register it
  touches (`SYSTEM.PERIP_RST_EN`) carries no radio bits, radio reset and clock
  living in separate DPORT registers, and 30k+ resets under WiFi+BLE coex on
  both boards produced no wedge. The real fault was contention between the I2C
  completion IRQ and the radio controller's IRQ on one core, which is
  application-side: it is why `Board::i2c0` is handed out blocking on both
  boards, with the core-binding rule stated on the field. The practical
  effect of the bump is that an un-recovered NACK can no longer poison later
  transactions on the shared bus. Also included: two USB-Serial-JTAG
  async-write fixes (a lost wakeup, and an `int_ena` race that could deafen
  the reader) and ESP32 SPI-slave DMA arm-sequence parity with ESP-IDF (#21).
- **`documentation` now points at <https://emobotics-dev.github.io/m5stack-core>**
  (#36) — self-hosted rustdoc, one tree per board. docs.rs has failed for every
  published version and cannot be fixed: its stock toolchain has no Xtensa
  backend, and both boards are Xtensa-only, so there is no RISC-V
  `default-target` to fall back on the way esp-hal has. Prepared for 0.4.3;
  since that version was never published, crates.io still showed no
  documentation link at all, and this is the release that actually delivers it.

## [0.4.2] - 2026-07-29

Additive — one unified, cross-driver button-timing API so latency-sensitive
input (encoders) can opt out of the multi-tap counting delay on either board.
No breaking changes.

### Added

- **`Board::spi3` / `Board::spi3_dma`** (#27) — the spare SPI3 unit + its DMA
  channel, previously moved into `Board::split` and dropped with no way for
  an app to claim them. Listed the same way as `Board::rmt`/`Board::pcnt`: the
  BSP does not drive it, wiring/IRQ-priority/core-allocation stays with the
  app. `spi3_dma` is `AnyGdmaChannel` on CoreS3 (`DMA_CH1`, GDMA channels are
  interchangeable) and `AnySpiDmaChannel` on Fire27 (`DMA_SPI3`, its own
  dedicated PDMA unit). No CS field — take a pin from `Board::m5bus` and
  attach it as the peripheral's hardware chip-select.
- **`io::buttons::ButtonTiming { long_press_ms, multi_tap_ms }`** (#58) — a
  cross-driver press-decoding timing shared by both front-panel drivers, with
  presets `ButtonTiming::multi_tap()` (count consecutive taps) and
  `ButtonTiming::immediate_single_press()` (`multi_tap_ms: 0` → each press emits
  `ButtonAction::Short(1)` the instant it debounces, no counting delay). Both
  drivers count taps by default, adding the multi-tap window (~350 ms Fire27 /
  300 ms CoreS3) to *every* single press — unusable for an encoder, where a
  downstream accumulator sums immediate single presses into multi-step.
  - **`ButtonResources::into_buttons_with_timing(timing)` (Fire27, feature
    `buttons`)** — applies a `ButtonTiming`; the button timings were previously
    hardcoded (`into_buttons()` remains, keeping async-button's defaults). `mode`
    is forced to `PullUp` — the BSP owns the active-low wiring, the caller owns
    only timings.
  - **`TouchButtons::with_timing(i2c, timing)` /
    `TouchButtonsConfig::with_timing(timing)` (CoreS3)** — the touch-side
    counterpart; `TouchButtons::new(i2c, TouchButtonsConfig::default())` and all
    existing config fields are unchanged.

### Changed

- **Dependencies tracked to latest** (only esp-hal 1.1.1 and its stack are
  pinned): embassy-time 0.5.1, embassy-net 0.9.1, heapless 0.9.3,
  embedded-graphics 0.8.2, lcd-async 0.1.3; examples' oxivgl → **0.6.1** /
  oxivgl-sys → **0.2.4** (exact-pinned as a matched pair — 0.2.3+ adds
  `oxivgl_render_scratch_*` C hooks whose Rust side is in oxivgl 0.6.x, so a
  floating `^` drifts them apart and the lvgl example fails to link). Held back
  by the esp stack: allocator-api2 0.3 (esp-alloc's `Allocator` impl),
  trouble-host 0.6 (esp-radio bt-hci 0.8), and fixed 1.29 (embedded-graphics
  `az ~1.2`).

## [0.4.1] - 2026-07-20

Additive release — new BSP surfaces for SD bring-up, private PSRAM, and heap
introspection. No breaking changes.

### Added

- **`board::spi2::finish_sd` — the BSP owns full SD bring-up** (#46). One call
  runs the mandatory ≥74-clock SD power-up idle on the still-exclusive DMA bus,
  brings the display up unconditionally, restores the CoreS3 GPIO35 MISO/DC mux,
  and returns a presence-resolved `PreparedCard<CS>` — the app supplies only its
  SD driver (`SdSpi::new(prepared.into_inner())`) plus retry/degrade policy, no
  pre-init loop. `finish` remains the lower-level primitive.
  - **`CardPresence { Detect, ForceAbsent }`** — a general force-degrade control
    (no HIL vocabulary on the surface). `ForceAbsent` freezes the card
    chip-select so `SdSpi::init()` fails authentically, reaching the same
    absent-card degrade path with a card physically inserted.
  - **`PresenceCs<CS>`** — the runtime frozen-CS `OutputPin` wrapper it carries
    inside `PreparedCard`. Publish-safe: the idle uses `SpiDmaBus`'s inherent
    write, not the (git-only) `sdspi` fork.
- **`mem::psram_split(psram, reserve)` — private PSRAM region** (#47). Split
  *mapping* PSRAM from *registering* it globally: carve a private, exclusive,
  contiguous region for a foreign allocator (e.g. LVGL's TLSF via
  `lv_mem_add_pool`) and register the remainder with the global heap. Returns
  `Result<PsramSplit, PsramSplitError>` with
  `PsramSplit { private: &'static mut [MaybeUninit<u8>], global_free }`;
  carve-from-base (large-aligned, no `unsafe` at the call site), `reserve: None`
  = all-private. `PsramSplitError::{NotMapped, TooSmall { available }}`.
  `init_psram_heap` is unchanged and kept alongside.
- **`mem::internal_free()` / `mem::external_free()`** (#49) — `O(1)`
  heap-headroom readouts (global internal-DRAM / external-PSRAM free bytes)
  without a binary spelling out `esp_alloc`.

### Examples

- **`lvgl` demo: LVGL assertions no longer spin forever** (#57). `lv_conf.h`
  routed `LV_ASSERT_HANDLER` to LVGL's default `while(1);`, so a failed
  `lv_malloc` / NULL object became a silent indefinite spin. It now calls a
  `demos_lv_assert_handler` that `panic!`s → a loud `[PANIC]` (esp-backtrace +
  halt, RWDT recovers), with LVGL's `LV_LOG_ERROR` (expr/file/line) directly
  above it.
- **`sd` demo: free space via `free_clusters_hint()`** (#50) — no full-FAT scan;
  drops the `SHOW_FREE_SPACE` stopgap (bumps the `embedded-fatfs` fork rev).

## [0.4.0] - 2026-06-14

BSP code absorbed from the `alternator-regulator` application (its `altreg-*`
board crates), toward the goal of applications containing only task wiring.
Relicensed from GPL-3.0-only to MIT OR Apache-2.0 on import (same copyright
holder).

### Added

- **BSP↔binary boundary — the binary collapses to an entry shell.** New surfaces
  so per-board boilerplate lives here, not in the application:
  - **`mem::init_heap(HeapProfile, Option<PSRAM>)`** (new `heap` feature, implied
    by `psram`): the BSP owns the global heap — declares the esp-alloc DRAM
    regions for `HeapProfile::{Default,Lvgl,Coex}` (HIL-proven per-board sizes),
    so a binary never calls `esp_alloc::heap_allocator!`. (`heap` pulls
    `esp-bootloader-esp-idf` for the reclaimed-ROM region.)
  - **`io::console::install(spawner, Config)`** (#31): one-call logging — register
    the `log` backend + (when `Config::serial` is `Some`) bring up the chip
    transport (UART0 / USB-Serial-JTAG CDC) and spawn the drain; returns
    `Console { rx }` for `serial_cmd` (log TX + command RX on one port, no probe).
    Plus `console::markers` (`PANIC`/`CONSOLE_DROP`/`PREV_PANIC`, a stable HIL
    contract) and the new **`console-serial`** feature (off = R9 production
    backstop: no serial symbols; panic still breadcrumbs + halts).
  - **RTC panic breadcrumb** (#31 R8): `console::on_panic` records `{location,
    reason-digest}` to RTC-fast persistent RAM before halt; `take_panic_breadcrumb()`
    reads it once at boot — a crash survives the RWDT reset and is reported as the
    `PREV_PANIC` line, identical on both targets.
  - **`panic-handler` feature** + **`app_desc!` macro**: the BSP exports
    `#[panic_handler]` (→ `on_panic`) and wraps the esp-idf app descriptor, so a
    binary opts in instead of hand-rolling them.
  - **`board::run_app_core`** (new `multicore` feature, pulls `esp-rtos`): parks
    + starts the APP core on an `InterruptExecutor` (encapsulating the `park_core`
    JTAG-reset workaround), running a caller closure with the `SendSpawner`.
  - **`io::InputCaps` + `io::input_caps()`**: the board's input model (`Keypad`
    vs `Pointer`), so a UI installs the matching indev without hardcoding the
    board. `ButtonEvent` affirmed as a positional, app-vocabulary-free contract.
- **`board::display`** (new `display` feature, pulls `lcd-async`): ILI9342C
  panel bring-up shared by both boards — `init_ili9342c` (CoreS3, no reset
  pin / AW9523B + SPI SoftReset) and `init_ili9342c_with_reset` (Fire27),
  `SCREEN_W`/`SCREEN_H`, the `Ili9342c` type alias. De-dupes the builder
  config previously copied in every example and in the application.
- **`board::spi2`**: the shared SPI2 display + SD-card bus. Per-board
  `Spi2Resources` (pins + DMA channel) → `into_parts(dma_rx, dma_tx)` →
  `Spi2Parts::finish(card_cs)` which shares the bus, initialises the display
  (unconditionally — a dead/absent SD card must never cost the UI) and returns
  a generic-CS SD `SpiDevice`. The SD *driver* stays with the app (`sdspi` is
  not on crates.io); the module docs spell out the bounded-retry pre-init
  pattern and the chip-specific display/SD join-order asymmetry.
- **`board::cores3::Gpio35Dc` + `gpio35_disable_output`**: register-level
  GPIO35 MISO/DC muxing (the CoreS3 shares GPIO35 between SPI2 MISO and
  display DC). `Spi2Parts::finish` re-muxes to MISO after display init — the
  ordering that otherwise costs an `sd_card.init()` that never completes.
- **`board::cores3::Board` / `board::fire27::Board`** (`Board::split`): the
  boards' pin wiring as data — SPI2/display/SD pins, the internal I2C0 bus
  (hardened config: 400 kHz, `BusTimeout::BusCycles(20)`, and on the S3 a
  25 ms transaction `SoftwareTimeout` — the HIL-proven fix for the
  stuck-transaction `yield_now` spin that wedges an `InterruptExecutor`),
  buttons, radio, UART0/USB-Serial-JTAG, the SK6812 LED pin, PSRAM, free M5-Bus
  pins, and `board::SystemResources` (timers, SW interrupts, `CPU_CTRL`,
  `LPWR`). Plus `board::init()` (esp-hal at max CPU clock; heap stays with the
  app).
- **`board::spi2::Spi2Resources::into_display_only`** (feature `display`): the
  display on the descriptor-backed `SpiDmaBus` with **no** SD path, for DMA
  display-only apps (the `lvgl` example). DC is a plain `Output` on both boards
  (on CoreS3 a configured output routes GPIO35's pad, unlike `Gpio35Dc` which
  needs `with_miso`). Returns a `DisplayBus { display, backlight (Fire27) }`.
- **`io::buttons`**: unified `ButtonEvent`/`ButtonId`/`ButtonAction` input
  events for the whole Core family, plus (new `buttons` feature, pulls
  `async-button`) the Fire27 front-panel A/B/C driver
  (`ButtonResources::into_buttons` → `Buttons::next_event`).
- **`io::touch_buttons`**: CoreS3 touch→button emulation over `ft6336u` —
  three zones in the bottom strip, short/multi-tap/long-press state machine,
  emitting the same `ButtonEvent` as the physical buttons.
- **`io::watchdog::watchdog_feed_loop`**: RWDT hardware-reset backstop, armed
  and fed from the executor whose wedging it guards.
- **`must_spawn!`**: replacement for embassy-executor's `Spawner::must_spawn`
  (dropped in 0.10), panicking with call-site context.

### Changed — breaking

- `board::cores3` is now gated behind the `cores3` feature (it was
  unconditionally public; using it from a `fire27` build was meaningless).

### Examples

- **Unified the per-board example crates into one `examples/demos` crate.**
  The board is selected by a `fire27` (default) / `cores3` cargo feature; each
  bin (`display`, `i2c_scan`, `m5go`, `wifi_sta`, `onewire`, `lvgl`, `coex`)
  builds for both boards from a single source, leaning on `Board::split` +
  `board::display` + the `io` loops, with the per-board glue concentrated in
  `examples/demos/src/board.rs`. The LVGL bin's `main` is now ~50 lines (the
  flush glue / view / keypad indev moved to `examples/demos/src/ui/`).
  `examples/common` (pure chip-agnostic drawing helpers) is unchanged. Build
  per board: `cargo build -p demos --bin <name>` (Fire27, default) or add
  `--no-default-features --features cores3 --target xtensa-esp32s3-none-elf`;
  `lvgl`/`coex` are gated by `required-features`, `onewire` is Fire27-only.
  Each bin keeps its panic-handler / `esp_app_desc!()` top-matter inline (no
  macro), so it reads as a self-contained, copy-pasteable starting point. The
  shared esp-hal-fork example deps are hoisted into `[workspace.dependencies]`.
- The `coex` bin is gated by `required-features = ["coex"]` and built on its
  own (`--bin coex --features coex`): esp-radio's coexist blob is a crate-global
  link dependency that only the BLE-initialising bin can satisfy, so the `coex`
  feature must stay off while the non-BLE bins are built (it is, for every
  normal `cargo build` / `--workspace` / `-p demos` invocation).
- Input is now unified across boards via the new `io::buttons::ButtonEvent`
  (the `display` bin reads Fire27 buttons / CoreS3 touch through one loop), and
  logging is unified on the `log` facade (CoreS3 over RTT at `Info`).
- The sensor/peripheral demos (`i2c_scan`, `m5go`, `wifi_sta`, `coex`,
  `onewire`) now render through one shared `common::draw_panel` (a cyan
  board/title header + body lines) so they look alike, and each shows
  everything it has **on screen** — not the console alone: `onewire` gained a
  display (sensor count + per-sensor ROM + °C), and `wifi_sta`/`coex` now show
  the nearby-AP scan (via the shared `demos::net`, which also de-dups the
  `net_demo` task). The `display`/`lvgl` demos keep their own rendering.
- The `display` bin is now a clear input-capabilities demo: a per-position
  (Left/Center/Right) readout of the last `ButtonEvent` — `tap` / `tap x2…` /
  `HELD (long)` — so multi-tap count and long-press are legible, identical on
  Fire27 buttons and CoreS3 touch.
- The `lvgl` bin is now **interactive**: three focusable LVGL buttons navigated
  from the front panel (`PREV`/`NEXT`/`ENTER`), identical on both boards — the
  unified `ButtonEvent` is mapped to LVGL keys feeding an oxivgl `KeypadState`
  (`run_app_nav_keypad_events`), routed to the view's focus group. Per-board
  bring-up is `board::lvgl_bringup` (display + the right `Input`); on CoreS3 the
  one I2C bus resets the panel **and** drives touch. The previous raw-FFI
  Fire27-only keypad glue is replaced by this unified, both-boards path.
  **CoreS3 additionally runs a direct-touch POINTER indev** (oxivgl 0.5
  `PointerIndev`, fed by an async FT6336U poll task bridging the I2C read into
  the indev's sync read callback), so on-screen widgets can be tapped by
  coordinate — the bottom-strip keys stay on the BSP **button API**
  (`TouchButtons`, multi-tap / long-press, `multi_tap_ms` tuned to 150 ms for
  snappy focus-nav) *and* taps land anywhere on screen (#32 I3).
- Adopted **oxivgl 0.5** (from crates.io, no git pin) for the `lvgl` bin:
  `KeypadIndev`/`KeypadState` + the new `PointerIndev`/`PointerState`.
- New `sd` bin (gated by `--features sd`): the one demo exercising
  `board::spi2::finish()` — the display + SD shared bus including the CoreS3
  GPIO35 MISO/DC mux. Mounts the FAT filesystem **read-only** and lists the root
  dir; handles MBR-partitioned cards (mounts the first FAT partition via a
  `StreamSlice`) and superfloppies (FAT at sector 0). Pulls the `sdspi` +
  `embedded-fatfs` fork (not on crates.io → example-only).
- Bumped the **esp-hal fork pin** (example/local builds only — the published
  library uses stock esp-hal `=1.1.1`) to `b7a4c74a`, which scopes the I2C
  NACK-recovery skip to ESP32 so the ESP32-S3 shared I2C bus recovers after a
  NACK again. Without it a single NACK (e.g. probing an absent address) could
  poison every later transaction on the S3 bus — manifesting as dead CoreS3
  touch or a cold-boot black screen. Surfaced downstream in `alternator-regulator`.

## [0.3.1]

### Changed

- Bumped **esp-hal 1.1.0 → 1.1.1** — both the published stock dependency and
  the esp-hal fork (rebased onto the 1.1.1 release as the `local-1.1.1` branch,
  pinned by rev in `[patch.crates-io]`). `esp-rom-sys` stays pinned to `=0.1.4`.
  Verified: lib builds on stock crates.io esp-hal 1.1.1; both boards run on HW.

### Examples

- The `examples/lvgl` (oxivgl/LVGL) example now builds and runs on **CoreS3**
  (ESP32-S3) as well as Fire27 — GDMA flush, panel reset via AW9523B + backlight
  via AXP2101, and RTT logging (`rtt-target`) + `panic-halt` over USB-Serial-JTAG
  (esp-println/esp-backtrace conflict with USB-Serial-JTAG). The RTT logger runs
  at **Info**, not Trace: oxivgl's per-frame DEBUG stream otherwise floods the
  RTT buffer and, with no debugger draining it, back-pressures and stalls the
  render loop — HIL-confirmed. At Info the demo runs standalone.

## [0.3.0]

### Added

- `driver::onewire` — async 1-Wire bus master over the RMT peripheral, vendored
  in-tree (previously the external `esp-hal-rmt-onewire` git dependency, which
  blocked publishing and lagged esp-hal releases). Public API: `OneWire`,
  `Address`, `Search`, `crc8`. New `search-masks` feature gates the masked ROM
  search.
- `driver::ds18b20::Ds18b20Driver::rescan` — re-enumerate the bus on demand.

### Changed — breaking

- Renamed `driver::ds16b20` → `driver::ds18b20` and `Ds16b20Driver` →
  `Ds18b20Driver` (the sensor is the DS**18**B20; "16" was a typo).
- `Address` is now `driver::onewire::Address` (previously surfaced from the
  external crate). Its `Display`/`LowerHex` render byte-wise, family-code first
  and zero-padded. `onewire::Error`, `SearchError`, and `ds18b20::Error` are
  reworked onto `thiserror_no_std` with `#[from]` sources.
- DS18B20 ROM addresses are now enumerated once and cached (no sensor hot-plug
  assumed); reads address each sensor by `Match ROM` instead of re-running the
  full ROM search every cycle.

### Fixed

- DS18B20 reads wait for the temperature conversion to complete before reading,
  so the first read no longer returns the stale 85 °C power-up value.
- Each device's full 9-byte scratchpad is read and CRC-8 validated, and ROM
  addresses are CRC-checked during enumeration. A CRC-bad or dropped sensor is
  warned and omitted rather than aborting the whole read; its address stays
  cached and is retried on the next cycle.
- Replaced the 1-Wire RX-timeout hack (a second TX "delay pulse" plus
  undocumented select-polling) with a software-timer-bounded `join(rx, tx)`.

### Examples

- Replaced the monolithic kitchen-sink demos with focused per-topic example
  bins (`display`, `i2c_scan`, `m5go`, `wifi_sta`, `coex`) for both boards,
  behind a shared `examples/common` crate.
- Added `examples/lvgl` — an oxivgl (LVGL) display example for Fire27.
- Added `examples/fire27/src/bin/onewire.rs` — a DS18B20 1-Wire HIL example
  (2× sensors on Port B / G26).

### Packaging

- The library now depends on **stock crates.io** versions of the esp-hal family
  (`esp-hal 1.1.0`, `esp-radio 0.18.0`, `esp-sync`, `esp-alloc`) — **no git
  dependencies** — so it is publishable to crates.io. `esp-rom-sys` is pinned to
  `=0.1.4` (esp-hal 1.1.0 calls a 0.1.4 API but only constrains it to `~0.1`).
- Local and example builds are redirected to the emobotics esp-hal fork (ESP32
  SPI/DMA patches the examples need) via `[patch.crates-io]`, pinned to a commit
  rev for reproducibility; `cargo publish` ignores it. The LVGL example's
  `oxivgl` deps use the crates.io release. See the README "Dependencies" section.

### Hardware notes

- 1-Wire / DS18B20 hardening verified on Fire27 with 2× DS18B20 on Port B
  (G26): correct reads across cycles, and a bus disconnect degrades gracefully
  (per-sensor warn + omit, addresses retained, no hang or crash).

## [0.2.0]

### Added — M5GO Battery Bottom support

- `driver::sk6812` — SK6812/WS2812 addressable-RGB LED-strip driver over the RMT
  peripheral (`Sk6812Driver::write`/`fill`, `Rgb`). Drives the bottom's two
  5-LED bars on the M-Bus LED line (physical pin 23): **GPIO15** on Fire27,
  **GPIO13** on CoreS3.
- `driver::ip5306` — IP5306 battery gauge over I2C `0x75` (`battery_level`,
  `is_charging`, `is_charge_full`, `present`). This is the battery path on the
  Fire (and the PMIC-less classic Core); CoreS3 uses the AXP2101 instead.
- `driver::axp2101::Axp2101Driver::enable_battery_adc` — enable the VBAT ADC so
  `battery_voltage_mv` returns a live reading (CoreS3 battery path).
- `driver::aw9523b::Aw9523bDriver::enable_bus_5v` — enable the CoreS3 M-Bus /
  Grove **5 V output** (asserts `BOOST_EN` P1_7 + `BUS_OUT_EN` P0_1 high, after
  switching P0 to push-pull). Required to power an attached bottom's LEDs on
  CoreS3. New public pin/register constants: `P0_BUS_OUT_EN`, `P1_BOOST_EN`.
- Both board examples drive a colour-wheel on the bars and show the battery
  reading on the LCD (Fire27: IP5306 %; CoreS3: AXP2101 mV).

### Fixed

- `driver::aw9523b` docs: `BUS_OUT_EN` (P0_1) is **active-HIGH**, not active-LOW
  as a prior revision stated (verified against the CoreS3 schematic and
  M5Unified). Documented that Port 0 is open-drain by default and must be set to
  push-pull before it can drive the enable high.

### Hardware notes

- All additions verified on hardware: Fire27 (both LED bars + IP5306 battery %),
  CoreS3 (LED bars via the AW9523 5 V enable + AXP2101 battery mV).
- The A014 "Base M5GO Bottom" is a classic-Core part: it cannot sustain a CoreS3
  on battery (the board powers down on unplug), so on CoreS3 it runs on USB with
  the bottom's battery present. The CoreS3-matched bottom is the Bottom3 (A014-D).

## [0.1.0]

- Initial board support: shared I2C bus, drivers (`pcnt`, `pps`, `ds16b20`,
  `aw9523b`, `axp2101`, `ft6336u`, `radio`), reusable async IO task loops,
  CoreS3 display bring-up, WiFi/BLE coexistence.
