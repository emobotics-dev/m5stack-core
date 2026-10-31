// SPDX-License-Identifier: MIT OR Apache-2.0
//! The console's tap, hardware-free so it is tested on the host.

use core::cell::Cell;

use embassy_sync::blocking_mutex::{Mutex, raw::RawMutex};

/// A second reader of the console's output. The drain hands it every slice it
/// writes to the transmitter, markers included, in order and without gaps.
///
/// Called from the drain task before the transmitter write, outside the ring's
/// lock. It must not block: the drain waits for it.
pub trait Tap: Sync {
    fn bytes(&self, data: &[u8]);
}

/// The one registered tap, if any.
pub(crate) struct TapSlot<M: RawMutex>(Mutex<M, Cell<Option<&'static dyn Tap>>>);

impl<M: RawMutex> TapSlot<M> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Cell::new(None)))
    }

    /// Replaces the registered tap.
    pub(crate) fn set(&self, tap: &'static dyn Tap) {
        self.0.lock(|slot| slot.set(Some(tap)));
    }

    /// Hands `data` to the registered tap; nothing without one.
    pub(crate) fn feed(&self, data: &[u8]) {
        if let Some(tap) = self.0.lock(Cell::get) {
            tap.bytes(data);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use embassy_sync::blocking_mutex::raw::NoopRawMutex;
    use std::sync::Mutex as StdMutex;
    use std::vec::Vec;

    use super::*;

    struct Collect(StdMutex<Vec<u8>>);

    impl Tap for Collect {
        fn bytes(&self, data: &[u8]) {
            self.0.lock().unwrap().extend_from_slice(data);
        }
    }

    #[test]
    fn feed_without_a_tap_is_a_no_op() {
        let slot = TapSlot::<NoopRawMutex>::new();
        slot.feed(b"lost");
    }

    #[test]
    fn the_tap_sees_every_slice_in_order() {
        static SEEN: Collect = Collect(StdMutex::new(Vec::new()));
        let slot = TapSlot::<NoopRawMutex>::new();
        slot.set(&SEEN);
        slot.feed(b"ab");
        slot.feed(b"cd");
        assert_eq!(SEEN.0.lock().unwrap().as_slice(), b"abcd");
    }
}
