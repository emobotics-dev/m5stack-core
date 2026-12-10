//! The panic breadcrumb's record in RTC memory, as bytes rather than pointers:
//! the next boot reads it back whatever memory the pointers would have named.
//!
//! A pointer to the panic's `&'static str` file name read back as 340 zero
//! bytes on a CoreS3, so the cause of a panic that had left the board dark was
//! lost; this record copies the file name's tail and the message's head.

use core::fmt::{self, Write as _};

/// Words the record takes in RTC memory.
pub const WORDS: usize = TRAP_WORD + 3;
/// A record in this layout; differs from every earlier layout's magic, so a
/// crumb an older image left is ignored rather than misread.
const MAGIC: u32 = 0x6D35_C0E0;
/// The file name's tail: the end names the module.
const FILE_BYTES: usize = 64;
/// The message's head.
const MESSAGE_BYTES: usize = 56;
const FILE_WORD: usize = 5;
const MESSAGE_WORD: usize = FILE_WORD + FILE_BYTES / 4;
/// The trap's flags, then its PC and faulting address.
const TRAP_WORD: usize = MESSAGE_WORD + MESSAGE_BYTES / 4;
/// A trap was recorded.
const TRAPPED: u32 = 1;
/// Its faulting address was named.
const VADDR_KNOWN: u32 = 2;

/// Where a CPU exception happened: the two numbers that place it in an
/// image, which the message's head never reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trap {
    pub pc: u32,
    /// The address a load or store faulted on, if the message named it.
    pub vaddr: Option<u32>,
}

/// The trap an exception panic's message names: esp-hal prints the Xtensa
/// trap frame as `Context { PC: <decimal>, …, EXCVADDR: <decimal>, … }`, and
/// with sixteen registers between the two no fixed-size copy of the text
/// holds both. So the message is read as it is formatted, field by field.
#[must_use]
pub fn trap_of(message: impl fmt::Display) -> Option<Trap> {
    let mut scan = TrapScan::default();
    let _ = write!(scan, "{message}");
    scan.finish();
    Some(Trap {
        pc: scan.fields[0]?,
        vaddr: scan.fields[1],
    })
}

/// The trap frame fields [`trap_of`] reads, as `<name>: <decimal>`.
const TRAP_FIELDS: [&[u8]; 2] = [b"PC: ", b"EXCVADDR: "];

/// Matches [`TRAP_FIELDS`] in a text written in pieces of any size.
#[derive(Default)]
struct TrapScan {
    /// How much of each field's name the text has just matched.
    matched: [usize; 2],
    /// The field whose value is being read, and the value so far.
    reading: Option<(usize, u32)>,
    fields: [Option<u32>; 2],
}

impl TrapScan {
    fn byte(&mut self, b: u8) {
        if let Some((field, value)) = self.reading {
            if let Some(digit) = char::from(b).to_digit(10) {
                self.reading = Some((field, value.wrapping_mul(10).wrapping_add(digit)));
                return;
            }
            self.finish();
        }
        for (field, name) in TRAP_FIELDS.iter().enumerate() {
            let at = self.matched[field];
            self.matched[field] = if name[at] == b {
                at + 1
            } else {
                usize::from(name[0] == b)
            };
            if self.matched[field] == name.len() {
                self.matched[field] = 0;
                if self.fields[field].is_none() {
                    self.reading = Some((field, 0));
                }
            }
        }
    }

    /// Keep the value being read, if any.
    fn finish(&mut self) {
        if let Some((field, value)) = self.reading.take() {
            self.fields[field] = Some(value);
        }
    }
}

impl fmt::Write for TrapScan {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.bytes().for_each(|b| self.byte(b));
        Ok(())
    }
}

/// A panic recovered from the previous run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    /// FNV-1a digest of the whole message, which [`Crumb::message`] cuts.
    pub reason: u32,
    pub line: u32,
    pub column: u32,
    file: [u8; FILE_BYTES],
    file_len: usize,
    message: [u8; MESSAGE_BYTES],
    message_len: usize,
    /// The CPU exception the panic reports, if it was one.
    pub trap: Option<Trap>,
}

impl Crumb {
    /// The file name's tail.
    #[must_use]
    pub fn file(&self) -> &str {
        core::str::from_utf8(&self.file[..self.file_len]).unwrap_or("<not UTF-8>")
    }

    /// The message's head.
    #[must_use]
    pub fn message(&self) -> &str {
        core::str::from_utf8(&self.message[..self.message_len]).unwrap_or("<not UTF-8>")
    }
}

/// The trap right after the place, before the message: a reader that keeps
/// only a line's head still gets what decodes it.
impl fmt::Display for Crumb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: ", self.file(), self.line, self.column)?;
        if let Some(Trap { pc, vaddr }) = self.trap {
            write!(f, "[pc {pc:#010x} vaddr ")?;
            match vaddr {
                Some(vaddr) => write!(f, "{vaddr:#010x}] ")?,
                None => f.write_str("?] ")?,
            }
        }
        write!(f, "{} (reason {:#010x})", self.message(), self.reason)
    }
}

/// Write the record of a panic at `file:line:column` with `message`, its
/// `reason` digest and the `trap` it reports into `words`, in place: the
/// panicking stack has no room for a copy. The magic goes in last, so a record
/// cut short is not one.
pub fn encode(
    words: &mut [u32; WORDS],
    file: &str,
    line: u32,
    column: u32,
    message: impl fmt::Display,
    reason: u32,
    trap: Option<Trap>,
) {
    clear(words);
    let file = tail(file, FILE_BYTES);
    words[1] = reason;
    words[2] = line;
    words[3] = column;
    pack(&mut words[FILE_WORD..MESSAGE_WORD], 0, file.as_bytes());
    let mut head = MessageHead {
        words: &mut words[MESSAGE_WORD..TRAP_WORD],
        len: 0,
        cut: false,
        started: false,
    };
    let _ = write!(head, "{message}");
    words[4] = file.len() as u32 | (head.len as u32) << 16;
    let flags = trap.map_or(0, |t| {
        TRAPPED | if t.vaddr.is_some() { VADDR_KNOWN } else { 0 }
    });
    let (pc, vaddr) = trap.map_or((0, 0), |t| (t.pc, t.vaddr.unwrap_or(0)));
    words[TRAP_WORD..].copy_from_slice(&[flags, pc, vaddr]);
    words[0] = MAGIC;
}

/// The record in `words`, if it is one: the magic matches and both lengths fit.
#[must_use]
pub fn decode(words: &[u32; WORDS]) -> Option<Crumb> {
    if words[0] != MAGIC {
        return None;
    }
    let (file_len, message_len) = ((words[4] & 0xffff) as usize, (words[4] >> 16) as usize);
    if file_len > FILE_BYTES || message_len > MESSAGE_BYTES {
        return None;
    }
    let mut c = Crumb {
        reason: words[1],
        line: words[2],
        column: words[3],
        file: [0; FILE_BYTES],
        file_len,
        message: [0; MESSAGE_BYTES],
        message_len,
        trap: (words[TRAP_WORD] & TRAPPED != 0).then(|| Trap {
            pc: words[TRAP_WORD + 1],
            vaddr: (words[TRAP_WORD] & VADDR_KNOWN != 0).then_some(words[TRAP_WORD + 2]),
        }),
    };
    unpack(&words[FILE_WORD..MESSAGE_WORD], &mut c.file);
    unpack(&words[MESSAGE_WORD..TRAP_WORD], &mut c.message);
    Some(c)
}

/// Mark `words` as read, so a record is reported once.
pub fn clear(words: &mut [u32; WORDS]) {
    words[0] = 0;
}

/// Keeps the first [`MESSAGE_BYTES`] of what is written, in the record's words,
/// from its first visible character: esp-hal's exception message opens with
/// blank lines.
struct MessageHead<'a> {
    words: &'a mut [u32],
    len: usize,
    cut: bool,
    started: bool,
}

impl fmt::Write for MessageHead<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.cut {
            return Ok(());
        }
        let s = if self.started { s } else { s.trim_start() };
        self.started |= !s.is_empty();
        let kept = head(s, MESSAGE_BYTES - self.len);
        pack(self.words, self.len, kept.as_bytes());
        self.len += kept.len();
        self.cut = kept.len() < s.len();
        Ok(())
    }
}

/// The longest prefix of `s` within `max` bytes that ends on a char boundary.
fn head(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The longest suffix of `s` within `max` bytes that starts on a char boundary.
fn tail(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// `bytes` into `words`, little-endian, from byte `at` on.
fn pack(words: &mut [u32], at: usize, bytes: &[u8]) {
    for (i, &b) in (at..).zip(bytes) {
        let shift = i % 4 * 8;
        let word = &mut words[i / 4];
        *word = *word & !(0xff << shift) | u32::from(b) << shift;
    }
}

fn unpack(words: &[u32], bytes: &mut [u8]) {
    for (chunk, w) in bytes.chunks_mut(4).zip(words) {
        chunk.copy_from_slice(&w.to_le_bytes()[..chunk.len()]);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::{format, string::ToString};

    use super::*;

    fn encoded(file: &str, line: u32, column: u32, message: &str, reason: u32) -> [u32; WORDS] {
        // What an earlier record or uninitialised memory leaves behind.
        let mut w = [0xffff_ffff; WORDS];
        encode(&mut w, file, line, column, message, reason, None);
        w
    }

    #[test]
    fn a_record_reads_back_whole() {
        let c = decode(&encoded(
            "src/x.rs",
            42,
            7,
            "index out of bounds",
            0xdead_beef,
        ))
        .expect("a record");
        assert_eq!(
            (c.file(), c.line, c.column, c.message(), c.reason),
            ("src/x.rs", 42, 7, "index out of bounds", 0xdead_beef)
        );
    }

    /// A long path keeps its end, which names the module; a long message its start.
    #[test]
    fn what_does_not_fit_is_cut_where_it_says_least() {
        let file = format!(
            "/opt/cargo/registry/src/{}/esp-hal-1.2.0/src/flash/mod.rs",
            "x".repeat(80)
        );
        let c = decode(&encoded(&file, 1, 1, &"m".repeat(100), 0)).expect("a record");
        assert!(
            c.file().ends_with("esp-hal-1.2.0/src/flash/mod.rs") && c.file().len() <= 64,
            "{}",
            c.file()
        );
        assert_eq!(c.message(), "m".repeat(56).to_string());
    }

    /// Cuts land on char boundaries, so the read-back is valid UTF-8.
    #[test]
    fn cuts_keep_characters_whole() {
        let c = decode(&encoded(&"ä".repeat(40), 1, 1, &"ö".repeat(40), 0)).expect("a record");
        assert_eq!(c.file(), "ä".repeat(32));
        assert_eq!(c.message(), "ö".repeat(28));
    }

    /// Formatting writes in pieces; one that fits after a cut must not be added.
    #[test]
    fn nothing_follows_a_cut_message() {
        let mut w = [0; WORDS];
        encode(
            &mut w,
            "f",
            1,
            1,
            format_args!("{}{}{}", "m".repeat(55), 'ü', 'z'),
            0,
            None,
        );
        assert_eq!(decode(&w).expect("a record").message(), "m".repeat(55));
    }

    /// What esp-hal's exception handler panics with on Xtensa, its trap frame
    /// shortened: the PC and faulting address come long after the 56 bytes of
    /// message a record keeps.
    const EXCEPTION: &str = "\n\nException occurred on AppCpu 'LoadProhibited'\n\
        Context { PC: 1107318828, PS: 395040, A0: 2149848016, EXCCAUSE: 28, EXCVADDR: 16, SAR: 0 }";

    /// The trap is read from the whole text and kept beside the message.
    #[test]
    fn an_exception_keeps_its_pc_and_faulting_address() {
        let trap = trap_of(EXCEPTION);
        assert_eq!(
            trap,
            Some(Trap {
                pc: 0x4200_582c,
                vaddr: Some(16)
            })
        );
        let mut w = [0; WORDS];
        encode(
            &mut w,
            "esp-hal/src/exception_handler/mod.rs",
            10,
            5,
            EXCEPTION,
            0,
            trap,
        );
        let c = decode(&w).expect("a record");
        assert_eq!(c.trap, trap);
        assert_eq!(
            c.message(),
            "Exception occurred on AppCpu 'LoadProhibited'\nContext { "
        );
        assert!(
            c.to_string().starts_with(
                "esp-hal/src/exception_handler/mod.rs:10:5: [pc 0x4200582c vaddr 0x00000010] "
            ),
            "{c}"
        );
    }

    /// The whole trap frame, every field in xtensa-lx-rt's order and each at
    /// its widest, written a byte at a time: no length and no cut between
    /// pieces loses the PC or the faulting address.
    #[test]
    fn a_whole_trap_frame_in_any_pieces_yields_both_fields() {
        let names = [
            "PC",
            "PS",
            "A0",
            "A1",
            "A2",
            "A3",
            "A4",
            "A5",
            "A6",
            "A7",
            "A8",
            "A9",
            "A10",
            "A11",
            "A12",
            "A13",
            "A14",
            "A15",
            "SAR",
            "EXCCAUSE",
            "EXCVADDR",
            "LBEG",
            "LEND",
            "LCOUNT",
            "THREADPTR",
            "SCOMPARE1",
            "BR",
            "ACCLO",
            "ACCHI",
            "M0",
            "M1",
            "M2",
            "M3",
            "F64R_LO_CPENABLE",
            "F64R_HI",
            "F64S",
            "FCR",
            "FSR",
        ];
        let value = |name: &str| match name {
            "PC" => 4_294_967_295_u32,
            "EXCVADDR" => 16,
            _ => 4_000_000_000,
        };
        let fields: std::vec::Vec<_> = names.iter().map(|n| format!("{n}: {}", value(n))).collect();
        let frame = format!(
            "\n\nException occurred on ProCpu 'LoadProhibited'\nContext {{ {} }}",
            fields.join(", ")
        );
        assert!(
            frame.len() > 352,
            "a frame longer than the console's line, as on the board"
        );
        struct Bytewise<'a>(&'a str);
        impl fmt::Display for Bytewise<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.chars().try_for_each(|c| f.write_char(c))
            }
        }
        let want = Some(Trap {
            pc: u32::MAX,
            vaddr: Some(16),
        });
        assert_eq!(trap_of(&frame), want);
        assert_eq!(trap_of(Bytewise(&frame)), want);
    }

    /// A frame whose faulting address is missing keeps the PC and shows the
    /// address as unknown, never as an address.
    #[test]
    fn a_missing_faulting_address_is_unknown_not_zero() {
        let trap = trap_of("Context { PC: 1107318828, PS: 395040 }");
        assert_eq!(
            trap,
            Some(Trap {
                pc: 0x4200_582c,
                vaddr: None
            })
        );
        let mut w = [0; WORDS];
        encode(&mut w, "f.rs", 1, 1, "x", 0, trap);
        let c = decode(&w).expect("a record");
        assert_eq!(c.trap, trap);
        assert!(
            c.to_string()
                .starts_with("f.rs:1:1: [pc 0x4200582c vaddr ?] "),
            "{c}"
        );
    }

    /// A record an older image left, in the layout before traps, is refused.
    #[test]
    fn the_layout_before_traps_is_refused() {
        let mut w = encoded("f", 1, 1, "m", 0);
        w[0] = 0x6D35_C0DF;
        assert_eq!(decode(&w), None);
    }

    /// A panic that is no exception carries no trap, and shows none.
    #[test]
    fn a_plain_panic_has_no_trap() {
        assert_eq!(trap_of("index out of bounds: the len is 3"), None);
        let c = decode(&encoded("src/x.rs", 1, 2, "boom", 7)).expect("a record");
        assert_eq!(
            (c.trap, c.to_string()),
            (None, "src/x.rs:1:2: boom (reason 0x00000007)".to_string())
        );
    }

    /// Uninitialised RTC memory, an older layout or a torn write is not a panic.
    #[test]
    fn anything_but_a_whole_record_is_refused() {
        assert_eq!(decode(&[0; WORDS]), None);
        let mut w = encoded("f", 1, 1, "m", 0);
        w[4] = 65;
        assert_eq!(decode(&w), None);
        let mut w = encoded("f", 1, 1, "m", 0);
        clear(&mut w);
        assert_eq!(decode(&w), None);
    }
}
