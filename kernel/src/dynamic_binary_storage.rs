// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2024.

//! Dynamic Binary Flasher for application loading and updating at runtime.
//!
//! These functions facilitate dynamic application flashing and process creation
//! during runtime without requiring the user to restart the device.

use core::cell::Cell;

use crate::ErrorCode;
use crate::Kernel;
use crate::config;
use crate::debug;
use crate::deferred_call::{DeferredCall, DeferredCallClient};
use crate::hil::token_flash::{TokenFlash, TokenFlashClient};
use crate::platform::chip::Chip;
use crate::process::{ProcessLoadingAsyncClient, ShortId};
use crate::process_flash::{KernelFlashPoolCapability, ProgrammableFlashToken};
use crate::process_loading::{
    PADDING_TBF_HEADER_LENGTH, PaddingRequirement, ProcessLoadError, SequentialProcessLoaderMachine,
};
use crate::process_standard::ProcessStandardDebug;
use crate::utilities::cells::{MapCell, OptionalCell, TakeCell};
use crate::utilities::leasable_buffer::SubSliceMut;

/// Expected buffer length for storing application binaries.
pub const BUF_LEN: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Idle,
    Setup,
    AppWrite,
    Load,
    Abort,
    Unload(Result<(), ErrorCode>, usize),
    Uninstall,
    PaddingWrite,
    Fail,
}

/// Addresses of where the new process will be stored.
#[derive(Clone, Copy, Default)]
struct ProcessLoadMetadata {
    new_app_start_addr: usize,
    new_app_length: usize,
    previous_app_end_addr: usize,
    next_app_start_addr: usize,
    padding_requirement: PaddingRequirement,
    setup_padding: bool,
    erase_chunk_offset: usize,
    uninstall_app_end_address: usize,
}

/// This interface supports flashing binaries at runtime.
pub trait DynamicBinaryStore {
    /// Call to request flashing a new binary.
    ///
    /// This informs the kernel we want to load a process, and the size of the
    /// entire process binary. The kernel will try to find a suitable location
    /// in flash to store said process.
    ///
    /// Return value:
    /// - `Ok(length)`: If there is a place to load the
    ///   process, the function will return `Ok()` with the size of the region
    ///   to store the process.
    /// - `Err(ErrorCode)`: If there is nowhere to store the process a suitable
    ///   `ErrorCode` will be returned.
    fn setup(&self, app_length: usize) -> Result<usize, ErrorCode>;

    /// Instruct the kernel to write data to the flash.
    ///
    /// `offset` is where to start writing within the region allocated
    /// for the new process binary from the `setup()` call.
    ///
    /// The caller must write the first 8 bytes of the process with valid header
    /// data. Writes must either be after the first 8 bytes or include the
    /// entire first 8 bytes.
    ///
    /// Returns an error if the write is outside of the permitted region or is
    /// writing an invalid header.
    fn write(
        &self,
        buffer: SubSliceMut<'static, u8>,
        offset: usize,
    ) -> Result<(), (ErrorCode, SubSliceMut<'static, u8>)>;

    /// Signal to the kernel that the requesting process is done writing the new
    /// binary.
    fn finalize(&self) -> Result<(), ErrorCode>;

    /// Call to abort the setup/writing process.
    fn abort(&self) -> Result<(), ErrorCode>;

    /// Sets a client for the SequentialDynamicBinaryStore Object
    ///
    /// When the client operation is done, it calls the `setup_done()`,
    /// `write_done()` and `abort_done()` functions.
    fn set_storage_client(&self, client: &'static dyn DynamicBinaryStoreClient);
}

/// The callback for dynamic binary flashing.
pub trait DynamicBinaryStoreClient {
    /// Any setup work is done and we are ready to write the process binary.
    fn setup_done(&self, result: Result<(), ErrorCode>);

    /// The provided app binary buffer has been stored.
    fn write_done(&self, result: Result<(), ErrorCode>, buffer: &'static mut [u8], length: usize);

    /// The kernel has successfully finished finalizing the new app and is ready
    /// to move to the `load()` phase.
    fn finalize_done(&self, result: Result<(), ErrorCode>);

    /// Canceled any setup or writing operation and freed up reserved space.
    fn abort_done(&self, result: Result<(), ErrorCode>);
}

/// This interface supports loading processes at runtime.
pub trait DynamicProcessLoad {
    /// Call to request kernel to load a new process.
    fn load(&self) -> Result<(), ErrorCode>;

    /// Sets a client for the SequentialDynamicProcessLoading Object
    ///
    /// When the client operation is done, it calls the `load_done()`
    /// function.
    fn set_load_client(&self, client: &'static dyn DynamicProcessLoadClient);
}

/// The callback for dynamic process loading.
pub trait DynamicProcessLoadClient {
    /// The new app has been loaded.
    fn load_done(&self, result: Result<(), ProcessLoadError>);
}

/// This interface supports unloading processes at runtime.
pub trait DynamicProcessUnload {
    /// Call to terminate a process with given ShortId.
    fn unload(&self, app: ShortId) -> Result<(), ErrorCode>;

    /// Sets a client for the SequentialDynamicProcessUnload Object
    ///
    /// When the client operation is done, it calls the `unload_done()`
    /// function.
    fn set_unload_client(&self, client: &'static dyn DynamicProcessUnloadClient);
}

/// The callback for dynamic process unloading.
pub trait DynamicProcessUnloadClient {
    /// Terminated app (if running).
    fn unload_done(&self, result: Result<(), ErrorCode>, app_handle: usize);
}

/// This interface supports uninstalling processes during runtime.
pub trait DynamicProcessUninstall {
    /// Call to uninstall an application binary with a specified `app_handle`.
    /// `app_handle` is defined by the return value of the `Unload()` operation.
    fn uninstall_with_app_handle(&self, app_handle: usize) -> Result<(), ErrorCode>;

    /// Sets a client for the SequentialDynamicProcessUninstall Object
    ///
    /// When the client operation is done, it calls the `uninstall_done()`
    /// function.
    fn set_uninstall_client(&self, client: &'static dyn DynamicProcessUninstallClient);
}

/// The callback for dynamic process unloading.
pub trait DynamicProcessUninstallClient {
    /// Removed application binary from storage.
    fn uninstall_done(&self, result: Result<(), ErrorCode>);
}

/// Dynamic process loading machine.
pub struct SequentialDynamicBinaryStorage<
    'a,
    'b,
    C: Chip + 'static,
    D: ProcessStandardDebug + 'static,
    F: TokenFlash<'b>,
> {
    kernel: &'static Kernel,
    flash_driver: &'b F,
    loader_driver: &'a SequentialProcessLoaderMachine<'a, C, D>,
    buffer: TakeCell<'static, [u8]>,
    storage_client: OptionalCell<&'static dyn DynamicBinaryStoreClient>,
    load_client: OptionalCell<&'static dyn DynamicProcessLoadClient>,
    unload_client: OptionalCell<&'static dyn DynamicProcessUnloadClient>,
    uninstall_client: OptionalCell<&'static dyn DynamicProcessUninstallClient>,
    process_metadata: OptionalCell<ProcessLoadMetadata>,
    /// The token for the flash of the app being installed. It is taken out
    /// of the pool of unused flash in `setup`, and held until the loader
    /// turns it into a process binary (`load`), or until the install is
    /// abandoned, when it goes back to the pool. While it is here, nothing
    /// else can borrow that flash.
    ///
    /// On a flash driver with a write granularity (pages), this token can
    /// grow beyond the app: a write needs the token for every page it
    /// touches, so the rest of such a page is taken from the pool and
    /// merged in (`grow`). `trim_app_flash` gives the extra back.
    ///
    /// The cell is empty while a write to the app's flash is in progress:
    /// the token is then with the flash driver.
    app_flash: MapCell<ProgrammableFlashToken>,
    /// [send-to-writer] `Some` while a token is with the flash driver for a
    /// write: `true` if it is `app_flash`, `false` if it is a range taken
    /// from the pool just for this write (such as for a padding header).
    in_flight: OptionalCell<bool>,
    state: Cell<State>,
    deferred_call: DeferredCall,
}

impl<'a, 'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    SequentialDynamicBinaryStorage<'a, 'b, C, D, F>
{
    pub fn new(
        kernel: &'static Kernel,
        flash_driver: &'b F,
        loader_driver: &'a SequentialProcessLoaderMachine<'a, C, D>,
        buffer: &'static mut [u8],
    ) -> Self {
        Self {
            kernel,
            flash_driver,
            loader_driver,
            buffer: TakeCell::new(buffer),
            storage_client: OptionalCell::empty(),
            load_client: OptionalCell::empty(),
            unload_client: OptionalCell::empty(),
            uninstall_client: OptionalCell::empty(),
            process_metadata: OptionalCell::empty(),
            app_flash: MapCell::empty(),
            in_flight: OptionalCell::empty(),
            state: Cell::new(State::Idle),
            deferred_call: DeferredCall::new(),
        }
    }

    /// Function to reset variables and states.
    fn reset_process_loading_metadata(&self) {
        self.state.set(State::Idle);
        self.process_metadata.take();
        // Whatever the new app's flash holds now, it is unused again. (If a
        // write to it is still in progress, the token is with the flash
        // driver, and `end_write` returns it to the pool.)
        if let Some(flash) = self.app_flash.take() {
            self.loader_driver.return_unused_flash(flash);
        }
    }

    /// Extend `token` so that it covers `[start, end)`, with flash from the
    /// pool of unused flash. Returns the token as it was if the pool does
    /// not have what is missing (someone else owns it).
    fn grow(
        &self,
        token: ProgrammableFlashToken,
        start: usize,
        end: usize,
    ) -> Result<ProgrammableFlashToken, ProgrammableFlashToken> {
        let mut token = token;
        if start < token.addr() {
            let Some(front) = self
                .loader_driver
                .take_unused_flash(start, token.addr() - start)
            else {
                return Err(token);
            };
            token = match front.merge(token) {
                Ok(merged) => merged,
                Err((front, token)) => {
                    self.loader_driver.return_unused_flash(front);
                    return Err(token);
                }
            };
        }
        if token.end_addr() < end {
            // If this fails, what was added at the front stays: it is given
            // back when the token is trimmed or returned to the pool.
            let Some(back) = self
                .loader_driver
                .take_unused_flash(token.end_addr(), end - token.end_addr())
            else {
                return Err(token);
            };
            token = match token.merge(back) {
                Ok(merged) => merged,
                Err((token, back)) => {
                    self.loader_driver.return_unused_flash(back);
                    return Err(token);
                }
            };
        }
        Ok(token)
    }

    /// Cut `token` down to the new app's flash, returning whatever `grow`
    /// added around it to the pool.
    fn trim_app_flash(&self, token: ProgrammableFlashToken) -> ProgrammableFlashToken {
        let Some(metadata) = self.process_metadata.get() else {
            return token;
        };
        let mut token = token;
        let front_len = metadata.new_app_start_addr.saturating_sub(token.addr());
        if front_len > 0 {
            if let Some(front) = token.split_off_front(front_len) {
                self.loader_driver.return_unused_flash(front);
            }
        }
        if token.len() > metadata.new_app_length {
            token = match token.split_at(metadata.new_app_length) {
                Ok((app, back)) => {
                    self.loader_driver.return_unused_flash(back);
                    app
                }
                Err(token) => token,
            };
        }
        token
    }

    /// Get hold of the token to write `[address, address + length)` with,
    /// and the offset of `address` in it. [send-to-writer]
    ///
    /// The token covers the write rounded out to the flash driver's write
    /// granularity, because the driver erases and reprograms whole pages.
    /// It is either the new app's flash (grown from the pool if the write's
    /// pages reach outside it) or a range of the pool of unused flash. This
    /// fails if any byte of those pages is neither, so nothing here ever
    /// writes -- or erases and restores -- flash that a process or process
    /// binary owns.
    fn begin_write(
        &self,
        address: usize,
        length: usize,
    ) -> Result<(ProgrammableFlashToken, usize), ErrorCode> {
        if self.in_flight.is_some() {
            return Err(ErrorCode::BUSY);
        }
        let granularity = core::cmp::max(self.flash_driver.write_granularity(), 1);
        let end = address.checked_add(length).ok_or(ErrorCode::INVAL)?;
        let start = address - address % granularity;
        let end = end
            .checked_next_multiple_of(granularity)
            .ok_or(ErrorCode::INVAL)?;

        if let Some(token) = self.app_flash.take() {
            if token.addr() < end && start < token.end_addr() {
                return match self.grow(token, start, end) {
                    Ok(token) => {
                        self.in_flight.set(true);
                        let offset = address - token.addr();
                        Ok((token, offset))
                    }
                    Err(token) => {
                        self.app_flash.put(token);
                        Err(ErrorCode::NOMEM)
                    }
                };
            }
            self.app_flash.put(token);
        }
        match self.loader_driver.take_unused_flash(start, end - start) {
            Some(token) => {
                self.in_flight.set(false);
                Ok((token, address - start))
            }
            None => Err(ErrorCode::NOMEM),
        }
    }

    /// The token that `begin_write` handed out is back from the flash
    /// driver (or never went): put it back where it came from.
    fn end_write(&self, token: ProgrammableFlashToken) {
        match self.in_flight.take() {
            Some(true) if self.process_metadata.is_some() && self.app_flash.is_none() => {
                self.app_flash.put(token);
            }
            _ => {
                // A range borrowed from the pool, or the flash of an install
                // that was abandoned while this write was in progress.
                self.loader_driver.return_unused_flash(token);
            }
        }
    }

    /// This function checks whether the new app will fit in the bounds dictated
    /// by the start address and length provided during the setup phase. This
    /// function then also computes where in flash the data should be written
    /// based on whether the call is coming during the app writing phase, or the
    /// padding phase.
    ///
    /// This function returns the physical address in flash where the write is
    /// supposed to happen.
    fn compute_address(&self, offset: usize, length: usize) -> Result<usize, ErrorCode> {
        let mut new_app_len: usize = 0;
        let mut new_app_addr: usize = 0;
        if let Some(metadata) = self.process_metadata.get() {
            new_app_addr = metadata.new_app_start_addr;
            new_app_len = metadata.new_app_length;
        }

        match self.state.get() {
            State::AppWrite => {
                // Check if there is an overflow while adding length and offset.
                match offset.checked_add(length) {
                    Some(result) => {
                        // Check if the new app is trying to write beyond
                        // the bounds of the flash region allocated to it.
                        if result > new_app_len {
                            // This means the app is out of bounds.
                            Err(ErrorCode::INVAL)
                        } else {
                            // We compute the new address to write the app
                            // binary segment.
                            Ok(offset + new_app_addr)
                        }
                    }
                    None => Err(ErrorCode::INVAL),
                }
            }
            // If we are going to write the padding header, we already know
            // where to write in flash, so we don't have to add the start
            // address
            State::Setup | State::Load | State::PaddingWrite | State::Abort | State::Uninstall => {
                Ok(offset)
            }
            // We aren't supposed to be able to write unless we are in one of
            // the first two write states
            _ => Err(ErrorCode::FAIL),
        }
    }

    /// Compute the physical address where we should write the data and then
    /// write it.
    fn write_buffer(
        &self,
        user_buffer: SubSliceMut<'static, u8>,
        offset: usize,
    ) -> Result<(), (ErrorCode, SubSliceMut<'static, u8>)> {
        let length = user_buffer.len();

        let physical_address = match self.compute_address(offset, length) {
            Ok(addr) => addr,
            Err(e) => return Err((e, user_buffer)),
        };

        // The kernel needs to check if the app is trying to write/overwrite the
        // header. So the app can only write to the first 8 bytes if the app is
        // writing all 8 bytes. Else, the kernel must raise an error. The app is
        // not allowed to write from say, offset 4 because we have to ensure the
        // validity of the header.
        //
        // This means the app is trying to manipulate the space where the TBF
        // header should go. Ideally, we want the app to only write the complete
        // set of 8 bytes which is used to determine if the header is valid. We
        // don't want apps to do this, so we return an error.
        if (offset == 0 && length < 8) || (offset != 0 && offset < 8) {
            return Err((ErrorCode::INVAL, user_buffer));
        }

        // Check if we are writing the start of the TBF header.
        //
        // The app is not allowed to manipulate parts of the TBF header, so if
        // it is trying to write at the very beginning of the promised flash
        // region, we require the app writes the entire 8 bytes of the header.
        // This header is then checked for validity.
        //
        // We validate through a borrow of `user_buffer` here (rather than
        // consuming it via `take()`) so that we still own it and can return
        // it back to the caller on every error path.
        if offset == 0 {
            // Pass the first eight bytes of the tbf header to parse out the
            // length of the header and app. We then use those values to see if
            // the app is going to be valid.
            let test_header_slice = match user_buffer.as_slice().get(0..8) {
                Some(slice) => slice,
                None => {
                    return Err((ErrorCode::INVAL, user_buffer));
                }
            };
            let header = match test_header_slice.try_into() {
                Ok(header) => header,
                Err(_) => {
                    return Err((ErrorCode::FAIL, user_buffer));
                }
            };
            let (_version, _header_length, entry_length) =
                match tock_tbf::parse::parse_tbf_header_lengths(header) {
                    Ok((v, hl, el)) => (v, hl, el),
                    Err(tock_tbf::types::InitialTbfParseError::InvalidHeader(_entry_length)) => {
                        // If we have an invalid header, so we return an error
                        return Err((ErrorCode::INVAL, user_buffer));
                    }
                    Err(tock_tbf::types::InitialTbfParseError::UnableToParse) => {
                        // If we could not parse the header, then that's an
                        // issue. We return an Error.
                        return Err((ErrorCode::INVAL, user_buffer));
                    }
                };

            // Check if the length in the header is matching what the app
            // requested during the setup phase also check if the kernel
            // version matches the version indicated in the new application.
            let mut new_app_len = 0;
            if let Some(metadata) = self.process_metadata.get() {
                new_app_len = metadata.new_app_length;
            }
            if entry_length as usize != new_app_len {
                return Err((ErrorCode::INVAL, user_buffer));
            }
        }

        // [send-to-writer] The token for the range moves to the flash
        // driver with the write, and comes back in `write_token_done`. The
        // driver derives the destination from the token; no address is
        // passed.
        let (token, token_offset) = match self.begin_write(physical_address, length) {
            Ok(r) => r,
            Err(e) => return Err((e, user_buffer)),
        };

        // Take the buffer to write with.
        let buffer = user_buffer.take();
        self.flash_driver
            .write_token(token, token_offset, buffer, length)
            .map_err(|(e, token, buf)| {
                self.end_write(token);
                (e, SubSliceMut::new(buf))
            })
    }

    /// Function to generate the padding header to append after the new app.
    /// This header is created and written to ensure the integrity of the
    /// processes linked list
    fn write_padding_app(&self, padding_app_length: usize, offset: usize) -> Result<(), ErrorCode> {
        // Write the header into the array
        self.buffer.map(|buffer| {
            // First two bytes are the TBF version (2).
            buffer[0] = 2;
            buffer[1] = 0;

            // The next two bytes are the header length (fixed to 16 bytes for
            // padding).
            buffer[2] = (PADDING_TBF_HEADER_LENGTH & 0xff) as u8;
            buffer[3] = ((PADDING_TBF_HEADER_LENGTH >> 8) & 0xff) as u8;

            // The next 4 bytes are the total app length including the header.
            buffer[4] = (padding_app_length & 0xff) as u8;
            buffer[5] = ((padding_app_length >> 8) & 0xff) as u8;
            buffer[6] = ((padding_app_length >> 16) & 0xff) as u8;
            buffer[7] = ((padding_app_length >> 24) & 0xff) as u8;

            // We set the flags to 0.
            for i in 8..12 {
                buffer[i] = 0x00_u8;
            }

            // xor of the previous values
            buffer[12] = buffer[0] ^ buffer[4] ^ buffer[8];
            buffer[13] = buffer[1] ^ buffer[5] ^ buffer[9];
            buffer[14] = buffer[2] ^ buffer[6] ^ buffer[10];
            buffer[15] = buffer[3] ^ buffer[7] ^ buffer[11];

            for i in 16..BUF_LEN {
                buffer[i] = 0xff_u8;
            }
        });

        // Write the header, and erase what follows it, but never beyond the
        // padding app itself: what comes after it in flash belongs to
        // someone else.
        let write_length = core::cmp::min(BUF_LEN, padding_app_length);
        if write_length < PADDING_TBF_HEADER_LENGTH {
            return Err(ErrorCode::NOMEM);
        }

        self.buffer.take().map_or(Err(ErrorCode::BUSY), |buffer| {
            let mut padding_slice = SubSliceMut::new(buffer);
            padding_slice.slice(..write_length);
            // `write_buffer` fails if the range is not unused flash.
            self.write_buffer(padding_slice, offset)
                .map_err(|(e, buf)| {
                    self.buffer.replace(buf.take());
                    e
                })
        })
    }

    /// Function to erase a chunk of non-volatile storage.
    /// Takes in arguments for the offset and chunk size.
    fn erase_chunk(&self, offset: usize, chunk_size: usize) -> Result<(), ErrorCode> {
        self.buffer.map(|buffer| {
            for i in 0..chunk_size {
                buffer[i] = 0xff_u8;
            }
        });

        // We risk the chance of skipping a page on reset
        if let Some(mut metadata) = self.process_metadata.get() {
            metadata.erase_chunk_offset = offset + chunk_size;
            self.process_metadata.set(metadata);
        }

        // Do not erase past the end of the app being uninstalled.
        let end = self
            .process_metadata
            .get()
            .map_or(0, |metadata| metadata.uninstall_app_end_address);
        let write_length = core::cmp::min(chunk_size, end.saturating_sub(offset));

        // If power cycle happens here
        self.buffer.take().map_or(Err(ErrorCode::BUSY), |buffer| {
            let mut erase_chunk = SubSliceMut::new(buffer);
            erase_chunk.slice(..write_length);
            self.write_buffer(erase_chunk, offset).map_err(|(e, buf)| {
                self.buffer.replace(buf.take());
                e
            })
        })
    }
}

impl<'b, C: Chip, D: ProcessStandardDebug, F: TokenFlash<'b>> DeferredCallClient
    for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn handle_deferred_call(&self) {
        // We use deferred call to signal the completion of finalize or unload
        match self.state.get() {
            State::Load => {
                self.storage_client.map(|client| {
                    client.finalize_done(Ok(()));
                });
            }
            State::Unload(result, app_handle) => {
                self.reset_process_loading_metadata();

                self.unload_client.map(|client| {
                    client.unload_done(result, app_handle);
                });
            }
            _ => {}
        }
    }

    fn register(&'static self) {
        self.deferred_call.register(self);
    }
}

/// This is the callback client for the underlying physical storage driver.
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    TokenFlashClient for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn write_token_done(
        &self,
        result: Result<(), ErrorCode>,
        token: ProgrammableFlashToken,
        buffer: &'static mut [u8],
        length: usize,
    ) {
        // The driver is done with the range: the token goes back to
        // `app_flash` or the pool, and can be borrowed again.
        self.end_write(token);
        // The by-address HIL this replaced could not report a failed write
        // either; the state machine has no path for it.
        if result.is_err() && config::CONFIG.debug_load_processes {
            debug!("Dynamic storage: flash write failed");
        }
        match self.state.get() {
            State::AppWrite => {
                self.state.set(State::AppWrite);
                // Switch on which user generated this callback and trigger
                // client callback.
                self.storage_client.map(|client| {
                    client.write_done(Ok(()), buffer, length);
                });
            }
            State::PaddingWrite => {
                // Replace the buffer after the padding is written.
                self.reset_process_loading_metadata();
                self.buffer.replace(buffer);
            }
            State::Fail => {
                // If we failed at any of writing, we want to set the state to
                // PaddingWrite so that the callback after writing the padding
                // app will get triggererd.
                self.buffer.replace(buffer);
                if let Some(metadata) = self.process_metadata.get() {
                    let _ = self
                        .write_padding_app(metadata.new_app_length, metadata.new_app_start_addr);
                }
                // Clear all metadata specific to this load.
                self.reset_process_loading_metadata();
            }
            State::Setup => {
                // We have finished writing the post app padding.
                self.buffer.replace(buffer);

                if let Some(mut metadata) = self.process_metadata.get() {
                    if !metadata.setup_padding {
                        // Write padding header to the beginning of the new app address.
                        // This ensures that the linked list is not broken in the event of a
                        // powercycle before the app is fully written and loaded.
                        metadata.setup_padding = true;
                        let _ = self.write_padding_app(
                            metadata.new_app_length,
                            metadata.new_app_start_addr,
                        );
                        self.process_metadata.set(metadata);
                    } else {
                        self.state.set(State::AppWrite);
                        // Let the client know we are done setting up.
                        self.storage_client.map(|client| {
                            client.setup_done(Ok(()));
                        });
                    }
                }
            }
            State::Load => {
                // We finished writing pre-padding and we need to Load the app.
                self.buffer.replace(buffer);
                self.storage_client.map(|client| {
                    client.finalize_done(Ok(()));
                });
            }
            State::Abort => {
                self.buffer.replace(buffer);
                // Reset metadata and let client know we are done aborting.
                self.reset_process_loading_metadata();
                self.storage_client.map(|client| {
                    client.abort_done(Ok(()));
                });
            }
            State::Unload(_, _) => {
                self.buffer.replace(buffer);
            }
            State::Uninstall => {
                self.buffer.replace(buffer);
                if let Some(metadata) = self.process_metadata.get() {
                    if metadata.erase_chunk_offset < metadata.uninstall_app_end_address {
                        // We are still within the bounds of this application, so let
                        // us erase it.
                        let _ = self.erase_chunk(metadata.erase_chunk_offset, BUF_LEN);
                    } else {
                        // Reset metadata and let client know we are done uninstalling the app.
                        self.reset_process_loading_metadata();
                        self.uninstall_client.map(|client| {
                            client.uninstall_done(Ok(()));
                        });
                    }
                }
            }
            State::Idle => {
                self.buffer.replace(buffer);
            }
        }
    }
}

/// Callback client for the async process loader
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    ProcessLoadingAsyncClient for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn process_loaded(&self, result: Result<(), ProcessLoadError>) {
        self.load_client.map(|client| {
            client.load_done(result);
        });
    }

    fn process_loading_finished(&self) {
        self.load_client.map(|client| {
            client.load_done(Ok(()));
        });
    }
}

/// Storage interface exposed to the app_loader capsule
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    DynamicBinaryStore for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn set_storage_client(&self, client: &'static dyn DynamicBinaryStoreClient) {
        self.storage_client.set(client);
    }

    fn setup(&self, app_length: usize) -> Result<usize, ErrorCode> {
        // An app must at least hold a TBF base header.
        if app_length < tock_tbf::types::TBF_HEADER_V2_BASE_SIZE {
            return Err(ErrorCode::INVAL);
        }

        self.process_metadata.set(ProcessLoadMetadata::default());

        if self.state.get() == State::Idle {
            self.state.set(State::Setup);
            match self.loader_driver.check_flash_for_new_address(app_length) {
                Ok((
                    new_app_start_address,
                    padding_requirement,
                    previous_app_end_addr,
                    next_app_start_addr,
                )) => {
                    // Take the new app's flash out of the pool of unused
                    // flash. From here on only this object can reach it.
                    match self
                        .loader_driver
                        .take_unused_flash(new_app_start_address, app_length)
                    {
                        Some(flash) => {
                            self.app_flash.put(flash);
                        }
                        None => {
                            // The pool could not split the range out (it is
                            // full).
                            self.reset_process_loading_metadata();
                            return Err(ErrorCode::NOMEM);
                        }
                    }

                    if let Some(mut metadata) = self.process_metadata.get() {
                        metadata.new_app_start_addr = new_app_start_address;
                        metadata.new_app_length = app_length;
                        metadata.previous_app_end_addr = previous_app_end_addr;
                        metadata.next_app_start_addr = next_app_start_addr;
                        metadata.padding_requirement = padding_requirement;
                        self.process_metadata.set(metadata);
                    }

                    match padding_requirement {
                        // If we decided we need to write a padding app after
                        // the new app, we go ahead and do it.
                        PaddingRequirement::PostPad | PaddingRequirement::PreAndPostPad => {
                            // Calculating the distance between our app and
                            // either the next app.
                            let new_app_end_address = new_app_start_address + app_length;
                            let post_pad_length = next_app_start_addr - new_app_end_address;

                            let padding_result =
                                self.write_padding_app(post_pad_length, new_app_end_address);
                            let _ = match padding_result {
                                Ok(()) => Ok(()),
                                Err(e) => {
                                    // This means we were unable to write the
                                    // padding app.
                                    self.reset_process_loading_metadata();
                                    Err(e)
                                }
                            };
                        }
                        // Otherwise we let the client know we are done with the
                        // setup, and we are ready to write the app to flash.
                        PaddingRequirement::None | PaddingRequirement::PrePad => {
                            if let Some(mut metadata) = self.process_metadata.get() {
                                if !metadata.setup_padding {
                                    // Write padding header to the beginning of the new app address.
                                    // This ensures that the linked list is not broken in the event of a
                                    // powercycle before the app is fully written and loaded.

                                    metadata.setup_padding = true;
                                    let _ = self.write_padding_app(
                                        metadata.new_app_length,
                                        metadata.new_app_start_addr,
                                    );
                                    self.process_metadata.set(metadata);
                                }
                            }
                        }
                    }
                    Ok(app_length)
                }
                Err(_err) => {
                    // Reset the state to None because we did not find any
                    // available address for this app.
                    self.reset_process_loading_metadata();
                    Err(ErrorCode::FAIL)
                }
            }
        } else {
            // We are in the wrong mode of operation. Ideally we should never reach
            // here, but this error exists as a failsafe. The capsule should send
            // a busy error out to the userland app.
            Err(ErrorCode::INVAL)
        }
    }

    fn write(
        &self,
        buffer: SubSliceMut<'static, u8>,
        offset: usize,
    ) -> Result<(), (ErrorCode, SubSliceMut<'static, u8>)> {
        match self.state.get() {
            State::AppWrite => {
                let res = self.write_buffer(buffer, offset);
                match res {
                    Ok(()) => Ok(()),
                    Err((e, buffer)) => {
                        // If we fail here, let us erase the app we just wrote.
                        self.state.set(State::Fail);
                        Err((e, buffer))
                    }
                }
            }
            _ => {
                // We are in the wrong mode of operation. Ideally we should never reach
                // here, but this error exists as a failsafe. The capsule should send
                // a busy error out to the userland app.
                Err((ErrorCode::INVAL, buffer))
            }
        }
    }

    fn finalize(&self) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::AppWrite => {
                if let Some(metadata) = self.process_metadata.get() {
                    match metadata.padding_requirement {
                        // If we decided we need to write a padding app before the new
                        // app, we go ahead and do it.
                        PaddingRequirement::PrePad | PaddingRequirement::PreAndPostPad => {
                            // Calculate the distance between our app and the previous
                            // app.
                            let previous_app_end_addr = metadata.previous_app_end_addr;
                            let pre_pad_length =
                                metadata.new_app_start_addr - previous_app_end_addr;
                            self.state.set(State::Load);
                            let padding_result =
                                self.write_padding_app(pre_pad_length, previous_app_end_addr);
                            match padding_result {
                                Ok(()) => {
                                    if config::CONFIG.debug_load_processes {
                                        debug!("Successfully writing prepadding app");
                                    }
                                    Ok(())
                                }
                                Err(_e) => {
                                    // This means we were unable to write the padding
                                    // app.
                                    self.reset_process_loading_metadata();
                                    Err(ErrorCode::FAIL)
                                }
                            }
                        }
                        // We should never reach here if we are not writing a prepad
                        // app.
                        PaddingRequirement::None | PaddingRequirement::PostPad => {
                            if config::CONFIG.debug_load_processes {
                                debug!("No PrePad app to write.");
                            }
                            self.state.set(State::Load);
                            self.deferred_call.set();
                            Ok(())
                        }
                    }
                } else {
                    Err(ErrorCode::INVAL)
                }
            }
            _ => Err(ErrorCode::INVAL),
        }
    }

    fn abort(&self) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::Setup | State::AppWrite => {
                self.state.set(State::Abort);
                if let Some(metadata) = self.process_metadata.get() {
                    // Write padding header to the beginning of the new app address.
                    // This ensures that the flash space is reclaimed for future use.
                    match self
                        .write_padding_app(metadata.new_app_length, metadata.new_app_start_addr)
                    {
                        Ok(()) => Ok(()),
                        // If abort() returns ErrorCode::BUSY,
                        // the userland app is expected to retry abort.
                        Err(_) => Err(ErrorCode::BUSY),
                    }
                } else {
                    Err(ErrorCode::FAIL)
                }
            }
            _ => {
                // We are in the wrong mode of operation. Ideally we should never reach
                // here, but this error exists as a failsafe. The capsule should send
                // a busy error out to the userland app.
                Err(ErrorCode::INVAL)
            }
        }
    }
}

/// Loading interface exposed to the app_loader capsule
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    DynamicProcessLoad for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn set_load_client(&self, client: &'static dyn DynamicProcessLoadClient) {
        self.load_client.set(client);
    }

    fn load(&self) -> Result<(), ErrorCode> {
        // We have finished writing the last user data segment, next step is to
        // load the process.
        match self.state.get() {
            State::Load => {
                // The new app's flash moves to the loader, which makes a
                // process binary of it (or puts it back in the pool).
                let result = match self.app_flash.take() {
                    Some(flash) => self
                        .loader_driver
                        .load_new_process_binary(self.trim_app_flash(flash))
                        .or(Err(ErrorCode::FAIL)),
                    None => Err(ErrorCode::FAIL),
                };
                self.reset_process_loading_metadata();
                result
            }
            _ => Err(ErrorCode::INVAL),
        }
    }
}

/// Loading interface exposed to the app_loader capsule
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    DynamicProcessUnload for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn set_unload_client(&self, client: &'static dyn DynamicProcessUnloadClient) {
        self.unload_client.set(client);
    }

    fn unload(&self, app: ShortId) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::Idle => {
                self.state.set(State::Unload(Err(ErrorCode::BUSY), 0)); // To ensure the state machine knows not to service other apps

                let (result, _app_handle) =
                    match self
                        .kernel
                        .remove_process_from_active_processes(app, |proc| {
                            // The process is terminated and out of the process
                            // array, so it never runs again: its flash is unused,
                            // which is what lets `uninstall` write it.
                            if let Some(flash) = proc.release_flash(&KernelFlashPoolCapability) {
                                self.loader_driver.return_unused_flash(flash);
                            }
                            proc.get_addresses().flash_start
                        }) {
                        Ok(id) => {
                            let res = Ok(());
                            let handle = id;

                            self.state.set(State::Unload(res, handle));
                            self.deferred_call.set();

                            (res, handle)
                        }
                        Err(()) => (Err(ErrorCode::INVAL), 0),
                    };

                result
            }
            _ => {
                // We are in the wrong mode of operation. Ideally we should never reach
                // here, but this error exists as a failsafe. The capsule should send
                // a busy error out to the userland app.
                Err(ErrorCode::BUSY)
            }
        }
    }
}

/// Uninstall interface exposed to the app_loader capsule
impl<'b, C: Chip + 'static, D: ProcessStandardDebug + 'static, F: TokenFlash<'b>>
    DynamicProcessUninstall for SequentialDynamicBinaryStorage<'_, 'b, C, D, F>
{
    fn set_uninstall_client(&self, client: &'static dyn DynamicProcessUninstallClient) {
        self.uninstall_client.set(client);
    }

    fn uninstall_with_app_handle(&self, app_handle: usize) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::Idle => {
                self.state.set(State::Uninstall);
                self.process_metadata.set(ProcessLoadMetadata::default());

                // This relation is true for this implementation, however,
                // app_handle could encompass other identifiers.
                let application_binary_address = app_handle;

                let application_binary_size =
                    match self.loader_driver.fetch_application_binary_size(app_handle) {
                        Ok(app_size) => app_size as usize,
                        Err(_) => {
                            self.reset_process_loading_metadata();
                            return Err(ErrorCode::FAIL);
                        }
                    };

                let padding_result =
                    self.write_padding_app(application_binary_size, application_binary_address);
                let _ = match padding_result {
                    Ok(()) => {
                        if let Some(mut metadata) = self.process_metadata.get() {
                            metadata.erase_chunk_offset = application_binary_address + BUF_LEN;
                            metadata.uninstall_app_end_address =
                                application_binary_address + application_binary_size;
                            self.process_metadata.set(metadata);
                        }
                        Ok(())
                    }
                    Err(_) => {
                        // This means we were unable to write the
                        // padding app.
                        self.reset_process_loading_metadata();
                        Err(ErrorCode::FAIL)
                    }
                };
                padding_result
            }
            _ => {
                // We are in the wrong mode of operation. Ideally we should never reach
                // here, but this error exists as a failsafe. The capsule should send
                // a busy error out to the userland app.
                Err(ErrorCode::BUSY)
            }
        }
    }
}
