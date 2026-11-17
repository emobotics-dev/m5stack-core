//! The panic breadcrumb's record in RTC memory, as bytes rather than pointers:
//! the next boot reads it back whatever memory the pointers would have named.
//!
//! A pointer to the panic's `&'static str` file name read back as 340 zero
//! bytes on a CoreS3, so the cause of a panic that had left the board dark was
//! lost; this record copies the file name's tail and the message's head.

use core::fmt::{self, Write as _};

/// Words the record takes in RTC memory.
pub const WORDS: usize = 5 + FILE_BYTES / 4 + MESSAGE_BYTES / 4;
/// A record in this layout; differs from the pointer layout's magic, so a
/// crumb an older image left is ignored rather than misread.
const MAGIC: u32 = 0x6D35_C0DF;
/// The file name's tail: the end names the module.
const FILE_BYTES: usize = 64;
/// The message's head.
const MESSAGE_BYTES: usize = 56;
const FILE_WORD: usize = 5;
const MESSAGE_WORD: usize = FILE_WORD + FILE_BYTES / 4;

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

impl fmt::Display for Crumb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {} (reason {:#010x})",
            self.file(),
            self.line,
            self.column,
            self.message(),
            self.reason
        )
    }
}

/// Write the record of a panic at `file:line:column` with `message` and its
/// `reason` digest into `words`, in place: the panicking stack has no room for a
/// copy. The magic goes in last, so a record cut short is not one.
pub fn encode(
    words: &mut [u32; WORDS],
    file: &str,
    line: u32,
    column: u32,
    message: impl fmt::Display,
    reason: u32,
) {
    clear(words);
    let file = tail(file, FILE_BYTES);
    words[1] = reason;
    words[2] = line;
    words[3] = column;
    pack(&mut words[FILE_WORD..MESSAGE_WORD], 0, file.as_bytes());
    let mut head = MessageHead {
        words: &mut words[MESSAGE_WORD..],
        len: 0,
        cut: false,
    };
    let _ = write!(head, "{message}");
    words[4] = file.len() as u32 | (head.len as u32) << 16;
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
    };
    unpack(&words[FILE_WORD..MESSAGE_WORD], &mut c.file);
    unpack(&words[MESSAGE_WORD..], &mut c.message);
    Some(c)
}

/// Mark `words` as read, so a record is reported once.
pub fn clear(words: &mut [u32; WORDS]) {
    words[0] = 0;
}

/// Keeps the first [`MESSAGE_BYTES`] of what is written, in the record's words.
struct MessageHead<'a> {
    words: &'a mut [u32],
    len: usize,
    cut: bool,
}

impl fmt::Write for MessageHead<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.cut {
            return Ok(());
        }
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
        encode(&mut w, file, line, column, message, reason);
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
        );
        assert_eq!(decode(&w).expect("a record").message(), "m".repeat(55));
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
