// SPDX-License-Identifier: MIT OR Apache-2.0
//! AES accelerator, as a single-block primitive.
//!
//! esp-hal's driver covers ECB/CBC/OFB/CTR over buffers. This wraps the one
//! operation a message-at-a-time consumer needs — one 16-byte block under a
//! 128-bit key — because that is what short-message crypto is built from: a
//! CTR keystream for a single block is `encrypt_block(key, nonce)`, and the
//! caller XORs.
//!
//! Why bother, rather than a software cipher: `aes::soft::fixslice` costs
//! ~3.6 KiB of code on xtensa and re-expands the key schedule for every
//! message. The accelerator costs neither, and the key never enters a software
//! key schedule at all.
//!
//! The driver owns the peripheral ([`crate::board::SystemResources::aes`]), so
//! one task holds it. Sharing it between tasks means wrapping it the way any
//! other single-owner peripheral is wrapped — there is no internal locking
//! here, deliberately: a lock whose contention nobody measured is worse than
//! an owner.

use esp_hal::{
    aes::{Aes, Key},
    peripherals::AES,
};

/// One-block AES-128 on the hardware accelerator.
pub struct Aes128<'d> {
    aes: Aes<'d>,
}

impl Aes128<'static> {
    /// Claim the accelerator.
    pub fn new(aes: AES<'static>) -> Self {
        Self { aes: Aes::new(aes) }
    }

    /// Encrypt `block` in place under `key`.
    ///
    /// This is also the CTR keystream for a single block: pass the counter
    /// block as `block` and XOR the result over the payload.
    pub fn encrypt_block(&mut self, key: &[u8; 16], block: &mut [u8; 16]) {
        self.aes.encrypt(block, Key::Key128(*key));
    }

    /// Decrypt `block` in place under `key` (ECB — the inverse cipher).
    ///
    /// Not what CTR or OFB need: those decrypt with [`Self::encrypt_block`].
    pub fn decrypt_block(&mut self, key: &[u8; 16], block: &mut [u8; 16]) {
        self.aes.decrypt(block, Key::Key128(*key));
    }
}
