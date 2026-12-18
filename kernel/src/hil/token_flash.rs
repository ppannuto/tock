// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! SCRATCH [flash-hil]: writing flash that is owned through flash tokens.
//!
//! This sits alongside [`flash`](super::flash) and
//! [`nonvolatile_storage`](super::nonvolatile_storage), which address flash
//! by page number or by address. Here the caller moves the
//! [`ProgrammableFlashToken`] for the flash it wants written down to the
//! driver, and gets it back in the completion callback. The driver derives
//! every address and pointer it uses from the token, so:
//!
//! - nothing can borrow the flash while it is being written (the token is
//!   with the driver, and in the `Writing` mode while the hardware is
//!   active), and
//! - the driver cannot write flash its caller does not own.
//!
//! The driver, not the caller, calls
//! [`start_write`](crate::process_flash::FlashToken::start_write) and
//! [`finish_write`](crate::process_flash::FlashToken::finish_write): the
//! [`DmaFence`](crate::platform::dma_fence::DmaFence) is architecture
//! specific, and only the driver can know that the hardware is done.
//!
//! ## Granularity
//!
//! Real flash is erased in pages, so a driver may have to erase and
//! reprogram more than the bytes it was asked to write. The contract:
//!
//! - The driver only ever modifies flash inside the token's range.
//! - The write is `buffer[..length]` to `[offset, offset + length)` of the
//!   token's range. All other bytes of the token's range have the same
//!   contents after the write as before, but may have been erased and
//!   reprogrammed in between.
//! - Every unit of [`write_granularity`](TokenFlash::write_granularity)
//!   bytes (aligned to that many bytes, by address) that the write overlaps
//!   must lie entirely inside the token's range. Otherwise the write fails
//!   with `INVAL`. The caller does the rounding, and so needs to own (hold
//!   the token for) the rest of each page it writes to.

use crate::errorcode::ErrorCode;
use crate::process_flash::ProgrammableFlashToken;

/// A flash driver that writes through flash tokens.
pub trait TokenFlash<'a> {
    /// Set the client for completion callbacks.
    fn set_token_client(&self, client: &'a dyn TokenFlashClient);

    /// The erase granularity in bytes (1 if any byte can be written on its
    /// own). See the module documentation.
    fn write_granularity(&self) -> usize;

    /// Write `buffer[..length]` to `[offset, offset + length)` of `token`'s
    /// range.
    ///
    /// On `Ok(())`, the token and the buffer come back in
    /// [`TokenFlashClient::write_token_done`]. On `Err`, they come back
    /// right away and nothing was written.
    fn write_token(
        &self,
        token: ProgrammableFlashToken,
        offset: usize,
        buffer: &'static mut [u8],
        length: usize,
    ) -> Result<(), (ErrorCode, ProgrammableFlashToken, &'static mut [u8])>;
}

/// Client of a [`TokenFlash`].
pub trait TokenFlashClient {
    /// The write is over, and the hardware no longer writes the token's
    /// range.
    fn write_token_done(
        &self,
        result: Result<(), ErrorCode>,
        token: ProgrammableFlashToken,
        buffer: &'static mut [u8],
        length: usize,
    );
}
