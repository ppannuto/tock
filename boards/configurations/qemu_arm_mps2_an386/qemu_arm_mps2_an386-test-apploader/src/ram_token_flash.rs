// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! SCRATCH [flash-hil]: "flash driver" for app flash that is really RAM,
//! writing through flash tokens.
//!
//! This driver has no pointer to, and no address of, the memory it writes:
//! everything comes from the token that travels with each write. It replaces
//! the `RamNonvolatileStorage` instance that used to write the app flash
//! region by address, next to the kernel's tokens for the same memory.
//!
//! Writes complete in a deferred call, as a real flash driver's would.

use kernel::ErrorCode;
use kernel::deferred_call::{DeferredCall, DeferredCallClient};
use kernel::hil::token_flash::{TokenFlash, TokenFlashClient};
use kernel::platform::dma_fence::DmaFence;
use kernel::process_flash::ProgrammableFlashToken;
use kernel::utilities::cells::{MapCell, OptionalCell};

pub struct RamTokenFlash<'a, F: DmaFence> {
    fence: F,
    client: OptionalCell<&'a dyn TokenFlashClient>,
    /// A finished write, waiting for its callback.
    done: MapCell<(ProgrammableFlashToken, &'static mut [u8], usize)>,
    deferred_call: DeferredCall,
}

impl<F: DmaFence> RamTokenFlash<'_, F> {
    pub fn new(fence: F) -> Self {
        Self {
            fence,
            client: OptionalCell::empty(),
            done: MapCell::empty(),
            deferred_call: DeferredCall::new(),
        }
    }
}

impl<'a, F: DmaFence> TokenFlash<'a> for RamTokenFlash<'a, F> {
    fn set_token_client(&self, client: &'a dyn TokenFlashClient) {
        self.client.set(client);
    }

    fn write_granularity(&self) -> usize {
        // RAM: any byte can be written on its own.
        1
    }

    fn write_token(
        &self,
        token: ProgrammableFlashToken,
        offset: usize,
        buffer: &'static mut [u8],
        length: usize,
    ) -> Result<(), (ErrorCode, ProgrammableFlashToken, &'static mut [u8])> {
        if self.done.is_some() {
            return Err((ErrorCode::BUSY, token, buffer));
        }
        if length > buffer.len()
            || offset
                .checked_add(length)
                .is_none_or(|end| end > token.len())
        {
            return Err((ErrorCode::INVAL, token, buffer));
        }

        let writing = token.start_write(self.fence);
        // Cannot fail: the range was checked above.
        let _ = writing.write_volatile_bytes(offset, &buffer[..length]);
        // SAFETY: The "hardware" is the loop in `write_volatile_bytes`,
        // which has returned, and no pointer from the token is kept. The
        // fence is the board's (see where this driver is created), and the
        // writer is this CPU itself.
        let token = unsafe { writing.finish_write(self.fence) };

        self.done.put((token, buffer, length));
        self.deferred_call.set();
        Ok(())
    }
}

impl<F: DmaFence> DeferredCallClient for RamTokenFlash<'_, F> {
    fn handle_deferred_call(&self) {
        if let Some((token, buffer, length)) = self.done.take() {
            // With no client the token is dropped: its range is leaked,
            // which is safe.
            self.client.map(|client| {
                client.write_token_done(Ok(()), token, buffer, length);
            });
        }
    }

    fn register(&'static self) {
        self.deferred_call.register(self);
    }
}
