// SPDX-License-Identifier: MIT OR Apache-2.0
//! Console line formatting, hardware-free so it is host-tested.
//!
//! A log record is formatted into a fixed [`LINE_CAP`] buffer, which the caller
//! owns, before it enters the ring. `heapless::String` refuses a `push_str` that
//! does not fit WHOLE, so formatting straight into it dropped an over-long
//! argument without a trace: `[csv-hdr] ` arrived with nothing after it.
//! [`format_into`] cuts at the last character that fits and says so with
//! [`TRUNC_MARK`]. Records longer than one line go through
//! `console::send_record`, which has no line buffer at all.

use core::fmt::{self, Write as _};

use heapless::String;

/// Per-line format buffer for the log path.
pub const LINE_CAP: usize = 352;
/// Ends a line [`format_into`] had to cut. ASCII, so it renders anywhere.
pub const TRUNC_MARK: &str = " [CONSOLE-TRUNC]";
/// Longest `[SSSSS.mmm LEVEL] ` header: a u64 second count is 20 digits.
pub const HEADER_CAP: usize = 40;

/// Writes into a `String` up to `limit` bytes, whole characters only, and
/// records whether anything was left out.
struct Bounded<'a, const N: usize> {
    out: &'a mut String<N>,
    limit: usize,
    cut: bool,
}

impl<const N: usize> fmt::Write for Bounded<'_, N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            if self.out.len() + c.len_utf8() > self.limit || self.out.push(c).is_err() {
                self.cut = true;
                // Stops the formatter: nothing after this point can be kept.
                return Err(fmt::Error);
            }
        }
        Ok(())
    }
}

/// `[SSSSS.mmm LEVEL] `, the header every console line starts with.
pub fn header(secs: u64, millis: u64, level: &str) -> String<HEADER_CAP> {
    let mut h: String<HEADER_CAP> = String::new();
    // Cannot fail: HEADER_CAP covers the widest u64 and a 5-char level.
    let _ = write!(h, "[{:05}.{:03} {:<5}] ", secs, millis % 1000, level);
    h
}

/// One CRLF-terminated line into `line`, replacing what it held: header, then
/// `args` as far as they fit. A cut line ends in [`TRUNC_MARK`], so a missing
/// tail is visible, never silent. In place, so the caller decides where the
/// line lives: no line buffer is ever on the stack of the code that logs.
pub fn format_into(
    line: &mut String<LINE_CAP>,
    secs: u64,
    millis: u64,
    level: &str,
    args: fmt::Arguments<'_>,
) {
    line.clear();
    let mut w = Bounded {
        out: line,
        limit: LINE_CAP - TRUNC_MARK.len() - 2,
        cut: false,
    };
    // The header always fits: LINE_CAP leaves room for HEADER_CAP.
    let ok = write!(w, "[{:05}.{:03} {:<5}] ", secs, millis % 1000, level).is_ok()
        && w.write_fmt(args).is_ok();
    // An error without a cut is a `Display` impl failing; its output is just
    // as incomplete, so it is marked the same way.
    if !ok {
        let _ = line.push_str(TRUNC_MARK); // room reserved by `limit`
    }
    let _ = line.push_str("\r\n"); // room reserved by `limit`
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;

    fn format_line(
        secs: u64,
        millis: u64,
        level: &str,
        args: fmt::Arguments<'_>,
    ) -> String<LINE_CAP> {
        let mut line = String::new();
        format_into(&mut line, secs, millis, level, args);
        line
    }

    #[test]
    fn the_header_matches_header() {
        let l = format_line(98765, 4321, "DEBUG", format_args!(""));
        assert_eq!(
            l.strip_suffix("\r\n").unwrap(),
            header(98765, 4321, "DEBUG").as_str()
        );
    }

    #[test]
    fn a_previous_line_is_replaced() {
        let mut line = String::new();
        format_into(
            &mut line,
            1,
            0,
            "INFO ",
            format_args!("{}", "x".repeat(200)),
        );
        format_into(&mut line, 2, 0, "INFO ", format_args!("short"));
        assert_eq!(line.as_str(), "[00002.000 INFO ] short\r\n");
    }

    #[test]
    fn a_short_line_is_carried_exactly() {
        let l = format_line(12, 3456, "INFO ", format_args!("[mode] {}", "Idle"));
        assert_eq!(l.as_str(), "[00012.456 INFO ] [mode] Idle\r\n");
    }

    /// The defect: `{}` of a 400 B string vanished and left `[csv-hdr] `.
    #[test]
    fn an_over_long_argument_is_cut_and_marked_not_dropped() {
        let long: StdString = "Timestamp;Mode;".repeat(30);
        let l = format_line(1, 0, "INFO ", format_args!("[csv-hdr] {}", long));
        assert!(l.len() <= LINE_CAP);
        assert!(l.ends_with(" [CONSOLE-TRUNC]\r\n"), "{l}");
        let body = l.strip_prefix("[00001.000 INFO ] [csv-hdr] ").unwrap();
        assert!(
            body.len() > 250,
            "the part that fits is kept: {} B",
            body.len()
        );
        assert!(long.starts_with(body.strip_suffix(" [CONSOLE-TRUNC]\r\n").unwrap()));
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let long: StdString = "°".repeat(400);
        let l = format_line(1, 0, "INFO ", format_args!("{}", long));
        let body = l.strip_suffix(" [CONSOLE-TRUNC]\r\n").unwrap();
        assert!(body.ends_with('°'));
    }

    #[test]
    fn a_line_that_exactly_fits_is_not_marked() {
        let room = LINE_CAP - TRUNC_MARK.len() - 2 - header(1, 0, "INFO ").len();
        let fits: StdString = "x".repeat(room);
        let l = format_line(1, 0, "INFO ", format_args!("{}", fits));
        assert!(!l.contains("[CONSOLE-TRUNC]"));
        let over: StdString = "x".repeat(room + 1);
        let l = format_line(1, 0, "INFO ", format_args!("{}", over));
        assert!(l.ends_with(" [CONSOLE-TRUNC]\r\n"));
    }

    #[test]
    fn a_failing_display_is_marked() {
        struct Broken;
        impl fmt::Display for Broken {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("half")?;
                Err(fmt::Error)
            }
        }
        let l = format_line(1, 0, "WARN ", format_args!("{}", Broken));
        assert_eq!(l.as_str(), "[00001.000 WARN ] half [CONSOLE-TRUNC]\r\n");
    }

    #[test]
    fn the_header_holds_the_widest_second_count() {
        let h = header(u64::MAX, 999, "DEBUG");
        assert!(h.ends_with("999 DEBUG] "), "{h}");
    }
}
