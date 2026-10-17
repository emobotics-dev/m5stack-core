# M5Stack PPS module (U136) — I²C register bank

Source of truth: the module's own firmware,
[`M5Module-PPS-Internal-FW`](https://github.com/m5stack/M5Module-PPS-Internal-FW)
`code/Core/Inc/i2c_comm.h` (addresses) and `code/Core/Src/main.c` (who writes
what). Address `0x35`. Multi-byte values are little-endian; `f32` is IEEE 754.

The bank is one RAM array (`i2c_reg_file`, 0x61 bytes). A read starting at any
address streams from there with auto-increment; a read past `0x60` wraps to
`0x00`. A write lands in the same array, so **a written register reads back what
was written** until the firmware overwrites it.

## Byte map

![PPS register bank](pps-register-map.svg)

```
        +0       +1       +2       +3       +4       +5       +6       +7
      +--------+--------+--------+--------+--------+--------+--------+--------+
0x00  | ID lo  | ID hi  | HW ver | SW ver | ENABLE | MODE   | dummy  | FLAG   |
      | 0x41   | 0x10   | (0)    | 1      | W host | R fw   |        | R fw   |
      +--------+--------+--------+--------+--------+--------+--------+--------+
0x08  | VOUT readback  f32  R fw          | IOUT readback  f32  R fw          |
      +-----------------------------------+-----------------------------------+
0x10  | TEMP readback  f32  R fw          | VIN readback   f32  R fw          |
      +-----------------------------------+-----------------------------------+
0x18  | VOUT set       f32  W host        | IOUT set       f32  W host        |
      +-----------------------------------+-----------------------------------+
0x20  | VOUT calib     f32  C             | VOUT calib idx f32  C             |
      +-----------------------------------+-----------------------------------+
0x28  | IOUT calib     f32  C             | IOUT calib idx f32  C             |
      +--------+--------+--------+--------+-----------------------------------+
0x30  | IAP !  | CALSAV!| VOclr !| IOclr !| IOUT zero      u32  C             |
      +--------+--------+--------+--------+-----------------------------------+
0x38  | VIN calib      f32  C             | VIN calib idx  f32  C             |
      +-----------------------------------+-----------------------------------+
0x40  | IIN calib      f32  C             | IIN calib idx  f32  C             |
      +--------+--------+-----------------+-----------------+-----------------+
0x48  | VINclr!| IINclr!| IIN zero       f32  C             | IIN max ..      |
      +--------+--------+-----------------------------------+-----------------+
0x50  | .. f32  C       | UID word 0     u32  R fw          | UID w1 ..       |
      +-----------------+-----------------------------------+--------+--------+
0x58  | .. u32 R fw     | UID word 2     u32  R fw          | RESET !| ADDR ! |
      +-----------------+-----------------------------------+--------+--------+
```

Legend:

| Mark | Meaning |
|---|---|
| `R fw` | written by the module firmware, read by the host |
| `W host` | written by the host; the firmware main loop polls it and acts |
| `C` | calibration, loaded from module flash at boot |
| `!` | **action register**: the firmware acts on a write (flash save, reset, address change, bootloader). Never write from a regulator. |

## Registers the driver uses

| Addr | Size | Name | Writer | Notes |
|---|---|---|---|---|
| 0x00 | 2 | MODULE_ID | fw, at boot | always `0x1041`; validates address, framing, byte order |
| 0x03 | 1 | SW_VERSION | fw, at boot | `1` in the published firmware |
| 0x04 | 1 | ENABLE | **host** | 0 = output off, 1 = on. Polled by the main loop; a change switches `OUT_EN` |
| 0x05 | 1 | RUNNING_MODE | fw, main loop | 0 = off, 1 = CV, 2 = CC. Written only after the output state changed — the module's own confirmation of `ENABLE` |
| 0x07 | 1 | DATA_FLAG | fw, ADC refresh | sequence counter, +1 per measurement refresh (~16 Hz measured), wraps at 255 |
| 0x08 | 4 | VOUT readback | fw, ADC refresh | output volts |
| 0x0C | 4 | IOUT readback | fw, ADC refresh | output amps |
| 0x10 | 4 | TEMP readback | fw, ADC refresh | module °C |
| 0x14 | 4 | VIN readback | fw, ADC refresh | input (bus) volts — the over-voltage trip's input |
| 0x18 | 4 | VOUT set | **host** | voltage limit; polled by the main loop |
| 0x1C | 4 | IOUT set | **host** | current limit; polled by the main loop |

## Access pattern (`io::pps::pps_loop`)

The module NACKs a transaction addressed right after another one ended, so the
loop runs exactly one transaction per 25 ms slot, four slots per 100 ms tick:

| Slot | Transaction | Bytes |
|---|---|---|
| 0 | write `0x18..=0x1F` VOUT set + IOUT set, or `0x04` = 0 if a disable is due | 9 / 2 |
| 1 | read `0x04..=0x1F` | 28 |
| 2 | write `0x04` only if the bank disagrees with the setpoint | 2 |
| 3 | read `0x04..=0x1F` | 28 |

- A command reaches the module within one tick; a reading is at most 50 ms old.
- Every write is verified by the next read: ENABLE and both setpoints read back
  what was written.
- ENABLE = 1 is written only once the bank holds exactly the setpoints last
  written (not the latest setpoint, which moves every tick while charging). The module applies VOUT/IOUT set to its output stage whether or not
  it is enabled, so enabling first would run the previous values.
- `FLAG` (0x07) advancing marks a read whose measurements are new
  (`PpsReadings::fresh`). Measurements lag a write: 4 ms after it they still
  show the old output.
- Nothing above `0x1F` is ever written: the bank continues into calibration and
  the action registers (`!`).

Bus timing measured on fire27 + PPS (2026-10-17): the module holds SCL for
100–200 µs while it copies the bank for a read (83 timeouts at 100 µs, none at
200 µs and above); a 32 B read is ~0.9 ms at 400 kHz.
