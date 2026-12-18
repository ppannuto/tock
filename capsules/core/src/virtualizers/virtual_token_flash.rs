// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! SCRATCH [flash-hil]: share one token flash driver between `N` users.
//!
//! This does not queue: a write while another user's write is in progress
//! fails with `BUSY` (and hands the token back). All it adds is routing the
//! completion callback, with the token, to the user that started the write.

use kernel::ErrorCode;
use kernel::hil::token_flash::{TokenFlash, TokenFlashClient};
use kernel::process_flash::ProgrammableFlashToken;
use kernel::utilities::cells::OptionalCell;

pub struct MuxTokenFlash<'a, const N: usize> {
    flash: &'a dyn TokenFlash<'a>,
    clients: [OptionalCell<&'a dyn TokenFlashClient>; N],
    /// Index of the user whose write is in progress.
    inflight: OptionalCell<usize>,
}

impl<'a, const N: usize> MuxTokenFlash<'a, N> {
    pub fn new(flash: &'a dyn TokenFlash<'a>) -> Self {
        Self {
            flash,
            clients: [const { OptionalCell::empty() }; N],
            inflight: OptionalCell::empty(),
        }
    }
}

impl<const N: usize> TokenFlashClient for MuxTokenFlash<'_, N> {
    fn write_token_done(
        &self,
        result: Result<(), ErrorCode>,
        token: ProgrammableFlashToken,
        buffer: &'static mut [u8],
        length: usize,
    ) {
        let client = self
            .inflight
            .take()
            .and_then(|index| self.clients.get(index))
            .and_then(|client| client.get());
        // With no client to give it to, the token is dropped (its range is
        // leaked).
        if let Some(client) = client {
            client.write_token_done(result, token, buffer, length);
        }
    }
}

/// One user of a [`MuxTokenFlash`]. `index` must be unique among its users
/// and less than `N`.
pub struct TokenFlashUser<'a, const N: usize> {
    mux: &'a MuxTokenFlash<'a, N>,
    index: usize,
}

impl<'a, const N: usize> TokenFlashUser<'a, N> {
    pub fn new(mux: &'a MuxTokenFlash<'a, N>, index: usize) -> Self {
        Self { mux, index }
    }
}

impl<'a, const N: usize> TokenFlash<'a> for TokenFlashUser<'a, N> {
    fn set_token_client(&self, client: &'a dyn TokenFlashClient) {
        if let Some(slot) = self.mux.clients.get(self.index) {
            slot.set(client);
        }
    }

    fn write_granularity(&self) -> usize {
        self.mux.flash.write_granularity()
    }

    fn write_token(
        &self,
        token: ProgrammableFlashToken,
        offset: usize,
        buffer: &'static mut [u8],
        length: usize,
    ) -> Result<(), (ErrorCode, ProgrammableFlashToken, &'static mut [u8])> {
        if self.mux.inflight.is_some() {
            return Err((ErrorCode::BUSY, token, buffer));
        }
        self.mux.inflight.set(self.index);
        self.mux
            .flash
            .write_token(token, offset, buffer, length)
            .inspect_err(|_| self.mux.inflight.clear())
    }
}
