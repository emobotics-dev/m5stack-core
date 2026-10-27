// SPDX-License-Identifier: MIT OR Apache-2.0
//! The console's byte ring, hardware-free so it is tested on the host.

/// Ring capacity. ~50 lines × 80 B = ~4 KB — same memory budget as the prior
/// `Channel<Line, 12>` (~4.2 KB), and large enough to hold a message-only
/// panic plus the immediate pre-failure context. Bump if `esp-backtrace` is
/// ever wired up (a trace would add several KB).
pub(crate) const RING_SIZE: usize = 4096;

/// Byte ring with overwrite-on-full. Single struct held inside the mutex.
pub(crate) struct Ring {
    buf: [u8; RING_SIZE],
    head: usize, // write position (next byte to be written)
    tail: usize, // read position (next byte to be read)
    full: bool,  // disambiguates empty vs full when head == tail
    /// Bytes of whole log lines refused since the last drain read, because they
    /// did not fit. Distinct from `dropped`: nothing queued was harmed, the
    /// console simply shed load. Kept separate so the two cannot be confused by
    /// a gate — after the split, `dropped` outside a panic means a real overrun.
    shed: u32,
    /// Bytes silently overwritten (oldest discarded) since the last drain read.
    /// The drain turns this into a VISIBLE `[CONSOLE-DROP …]` marker so a
    /// ring overrun never looks like a clean gap (which previously made
    /// `log_interval`'s read-back fail mysteriously). Saturates.
    dropped: u32,
}

impl Ring {
    pub(crate) const fn new() -> Self {
        Self {
            buf: [0; RING_SIZE],
            head: 0,
            tail: 0,
            full: false,
            shed: 0,
            dropped: 0,
        }
    }

    /// Append `bytes`; on full, the **oldest** bytes are overwritten. Always
    /// succeeds — no return value, no error path, no waiting. Each overwritten
    /// byte bumps `dropped` so the drain can flag the loss.
    ///
    /// Overwriting cuts whichever line the tail is in half, so this is reserved
    /// for the panic path, where getting the message out outranks whatever was
    /// queued. Ordinary logging goes through [`Ring::write_line`].
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        if bytes.len() <= self.free() {
            self.append(bytes);
            return;
        }
        for &b in bytes {
            self.buf[self.head] = b;
            self.head = (self.head + 1) % RING_SIZE;
            if self.full {
                // Overwrote the tail byte — advance tail to track it, and
                // record the drop so it surfaces downstream.
                self.tail = (self.tail + 1) % RING_SIZE;
                self.dropped = self.dropped.saturating_add(1);
            } else if self.head == self.tail {
                self.full = true;
            }
        }
    }

    /// Copy `bytes`, which fit, in at most two slices: the lock is held for this.
    fn append(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let first = bytes.len().min(RING_SIZE - self.head);
        self.buf[self.head..self.head + first].copy_from_slice(&bytes[..first]);
        self.buf[..bytes.len() - first].copy_from_slice(&bytes[first..]);
        self.head = (self.head + bytes.len()) % RING_SIZE;
        self.full = self.head == self.tail;
    }

    /// Append `bytes` only if the whole slice fits; otherwise drop it and count
    /// the loss. Never blocks, so the hot log path keeps its guarantee to
    /// time-critical producers, and never overwrites — which is what makes
    /// `send_line`'s reservation hold: bytes already queued cannot be cut in
    /// half by a later log line. Dropping the incoming line rather than the
    /// oldest also keeps the ring whole-lines-only, so a reader never sees a
    /// truncated record.
    ///
    /// Note what this inverts: under sustained overflow the surviving lines are
    /// the OLD end, not the recent one, so "read the last lines before it died"
    /// gets the opposite of what it expects. `[CONSOLE-SHED …]` is what says the
    /// tail is missing; a panic is unaffected, since it overwrites.
    pub(crate) fn write_line(&mut self, bytes: &[u8]) -> bool {
        if self.free() < bytes.len() {
            self.shed = self.shed.saturating_add(bytes.len() as u32);
            return false;
        }
        self.write(bytes);
        true
    }

    /// Read + reset the overwritten-byte counter (drain-side).
    #[cfg(any(test, feature = "console-serial"))]
    pub(crate) fn take_dropped(&mut self) -> u32 {
        core::mem::take(&mut self.dropped)
    }

    /// Read + reset the shed-line counter (drain-side).
    #[cfg(any(test, feature = "console-serial"))]
    pub(crate) fn take_shed(&mut self) -> u32 {
        core::mem::take(&mut self.shed)
    }

    #[cfg(any(test, feature = "console-serial"))]
    pub(crate) fn is_empty(&self) -> bool {
        !self.full && self.head == self.tail
    }

    /// Bytes currently queued (unread).
    pub(crate) fn used(&self) -> usize {
        if self.full {
            RING_SIZE
        } else if self.head >= self.tail {
            self.head - self.tail
        } else {
            RING_SIZE - self.tail + self.head
        }
    }

    /// Free bytes available before overwrite-on-full would discard data.
    pub(crate) fn free(&self) -> usize {
        RING_SIZE - self.used()
    }

    /// Copy up to `dst.len()` readable bytes into `dst` and advance `tail`.
    /// Bytes are taken from a single contiguous slice — if the ring wraps,
    /// the caller will get the rest on the next call. Returns bytes copied.
    #[cfg(any(test, feature = "console-serial"))]
    pub(crate) fn read_and_consume(&mut self, dst: &mut [u8]) -> usize {
        if self.is_empty() {
            return 0;
        }
        // Length of the next contiguous readable slice.
        let n_contig = if self.head > self.tail {
            self.head - self.tail
        } else {
            RING_SIZE - self.tail
        };
        let n = n_contig.min(dst.len());
        let end = self.tail + n;
        dst[..n].copy_from_slice(&self.buf[self.tail..end]);
        self.tail = end % RING_SIZE;
        if n > 0 {
            self.full = false;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(r: &mut Ring) -> Vec<u8> {
        let mut out = Vec::new();
        let mut chunk = [0u8; 64];
        loop {
            let n = r.read_and_consume(&mut chunk);
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&chunk[..n]);
        }
    }

    #[test]
    fn a_write_that_wraps_reads_back_in_order() {
        let mut r = Ring::new();
        let pad = vec![b'x'; RING_SIZE - 3];
        r.write(&pad);
        assert_eq!(drain(&mut r), pad);
        r.write(b"abcdef");
        assert_eq!(r.used(), 6);
        assert_eq!(drain(&mut r), b"abcdef");
    }

    #[test]
    fn an_exact_fill_is_full_not_empty() {
        let mut r = Ring::new();
        r.write(&vec![b'y'; RING_SIZE]);
        assert_eq!(r.free(), 0);
        assert!(!r.is_empty());
        assert_eq!(r.take_dropped(), 0);
    }

    #[test]
    fn overflow_overwrites_the_oldest_and_counts_it() {
        let mut r = Ring::new();
        r.write(&vec![b'a'; RING_SIZE - 2]);
        r.write(b"bcde");
        assert_eq!(r.take_dropped(), 2);
        let out = drain(&mut r);
        assert_eq!(out.len(), RING_SIZE);
        assert_eq!(&out[out.len() - 4..], b"bcde");
    }

    #[test]
    fn write_line_sheds_what_does_not_fit_whole() {
        let mut r = Ring::new();
        r.write(&vec![b'a'; RING_SIZE - 3]);
        assert!(!r.write_line(b"four"));
        assert_eq!(r.take_shed(), 4);
        assert!(r.write_line(b"two"));
        assert_eq!(r.free(), 0);
    }
}
