//! The handshake behind `console::flushed`: a caller waits until the drain has
//! found the ring empty with every byte it took written out.
//!
//! Hardware-free, so its one rule is host-tested: a report from before the
//! wait does not end it.

use embassy_sync::{blocking_mutex::raw::RawMutex, signal::Signal};

/// The drain's "ring empty" report and the wait on it.
pub struct EmptyHandshake<M: RawMutex> {
    empty: Signal<M, ()>,
}

impl<M: RawMutex> EmptyHandshake<M> {
    /// No report yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            empty: Signal::new(),
        }
    }

    /// Drain side: the ring is empty and everything taken from it was written.
    pub fn report_empty(&self) {
        self.empty.signal(());
    }

    /// Caller side: drop any earlier report, wake the drain, and wait for the
    /// next one. An earlier report predates lines the caller may have queued.
    pub async fn wait_until_empty(&self, wake_drain: impl FnOnce()) {
        self.empty.reset();
        wake_drain();
        self.empty.wait().await;
    }
}

impl<M: RawMutex> Default for EmptyHandshake<M> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use core::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use embassy_sync::blocking_mutex::raw::NoopRawMutex;

    use super::*;

    fn poll_once<F: Future>(f: core::pin::Pin<&mut F>) -> Poll<F::Output> {
        f.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// A report made before the wait began says nothing about lines queued
    /// since: the wait goes on until the drain reports again.
    #[test]
    fn a_report_from_before_the_wait_does_not_end_it() {
        let h = EmptyHandshake::<NoopRawMutex>::new();
        h.report_empty();
        let mut wait = pin!(h.wait_until_empty(|| {}));
        assert!(poll_once(wait.as_mut()).is_pending());
        h.report_empty();
        assert!(poll_once(wait.as_mut()).is_ready());
    }

    /// The drain is woken before the wait, so an idle drain looks again.
    #[test]
    fn the_wait_wakes_the_drain() {
        let h = EmptyHandshake::<NoopRawMutex>::new();
        let woken = core::cell::Cell::new(false);
        let mut wait = pin!(h.wait_until_empty(|| woken.set(true)));
        assert!(poll_once(wait.as_mut()).is_pending());
        assert!(woken.get());
    }
}
