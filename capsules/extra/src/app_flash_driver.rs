// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! This allows multiple apps to write their own flash region.
//!
//! All write requests from userland are checked to ensure that they are only
//! trying to write their own flash space, and not the TBF header either.
//!
//! This driver can handle non page aligned writes.
//!
//! Userland apps should allocate buffers in flash when they are compiled to
//! ensure that there is room to write to. This should be accomplished by
//! declaring `const` buffers.
//!
//! Usage
//! -----
//!
//! ```rust,ignore
//! # use kernel::static_init;
//!
//! let app_flash_buffer = static_init!([u8; 512], [0; 512]);
//! let app_flash = static_init!(
//!     capsules::app_flash_driver::AppFlash<'static>,
//!     capsules::app_flash_driver::AppFlash::new(nv_to_page,
//!         board_kernel.create_grant(&grant_cap), app_flash_buffer));
//! ```

use core::cmp;

use kernel::capabilities::ProcessFlashTakeCapability;
use kernel::grant::{AllowRoCount, AllowRwCount, Grant, GrantKernelData, UpcallCount};
use kernel::hil;
use kernel::hil::token_flash::{TokenFlash, TokenFlashClient};
use kernel::process_flash::ProgrammableFlashToken;
use kernel::processbuffer::ReadableProcessBuffer;
use kernel::syscall::{CommandReturn, SyscallDriver};
use kernel::utilities::cells::{OptionalCell, TakeCell};
use kernel::{ErrorCode, ProcessId};

/// Syscall driver number.
use capsules_core::driver;
pub const DRIVER_NUM: usize = driver::NUM::AppFlash as usize;

/// IDs for subscribed upcalls.
mod upcall {
    /// `write_done` callback.
    pub const WRITE_DONE: usize = 0;
    /// Number of upcalls.
    pub const COUNT: u8 = 1;
}

/// Ids for read-only allow buffers
mod ro_allow {
    /// Set write buffer. This entire buffer will be written to flash.
    pub const BUFFER: usize = 0;
    /// The number of allow buffers the kernel stores for this grant
    pub const COUNT: u8 = 1;
}

#[derive(Default)]
pub struct App {
    pending_command: bool,
    flash_address: usize,
}

pub struct AppFlash<'a> {
    driver: &'a dyn hil::nonvolatile_storage::NonvolatileStorage<'a>,
    /// SCRATCH [appflash-take]: when set, writes go through the process's
    /// flash token and this driver, and `driver` is not used.
    token_flash: OptionalCell<(
        &'a dyn TokenFlash<'a>,
        &'a dyn ProcessFlashTakeCapability,
    )>,
    apps: Grant<
        App,
        UpcallCount<{ upcall::COUNT }>,
        AllowRoCount<{ ro_allow::COUNT }>,
        AllowRwCount<0>,
    >,
    current_app: OptionalCell<ProcessId>,
    buffer: TakeCell<'static, [u8]>,
}

impl<'a> AppFlash<'a> {
    pub fn new(
        driver: &'a dyn hil::nonvolatile_storage::NonvolatileStorage<'a>,
        grant: Grant<
            App,
            UpcallCount<{ upcall::COUNT }>,
            AllowRoCount<{ ro_allow::COUNT }>,
            AllowRwCount<0>,
        >,
        buffer: &'static mut [u8],
    ) -> AppFlash<'a> {
        AppFlash {
            driver,
            token_flash: OptionalCell::empty(),
            apps: grant,
            current_app: OptionalCell::empty(),
            buffer: TakeCell::new(buffer),
        }
    }

    /// SCRATCH [appflash-take]: write through flash tokens from now on. For
    /// each write, the process's programmable flash token is taken out of
    /// the process (which needs `cap`), moved to `flash`, and given back to
    /// the process when the write is done.
    ///
    /// The caller must also make this object the client of `flash`.
    pub fn set_token_flash(
        &self,
        flash: &'a dyn TokenFlash<'a>,
        cap: &'a dyn ProcessFlashTakeCapability,
    ) {
        self.token_flash.set((flash, cap));
    }

    /// Start writing `buffer[..length]` to `flash_address` for `processid`.
    fn start_write(
        &self,
        processid: ProcessId,
        flash_address: usize,
        buffer: &'static mut [u8],
        length: usize,
    ) -> Result<(), (ErrorCode, &'static mut [u8])> {
        let Some((flash, cap)) = self.token_flash.get() else {
            // TODO(scratch): [appflash-take] Boards that have not given
            // this driver a token flash driver still write app flash by
            // address (the range was checked in `enqueue_write`).
            return self.driver.write(buffer, flash_address, length);
        };

        // The token IS the permission to write: whatever the process asks
        // for must lie within its range, checked here, at the time of the
        // write. The process's flash addresses stay valid while it is away.
        let Some(token) = processid.take_programmable_flash(cap) else {
            // The process is gone, or its token is already with a writer.
            return Err((ErrorCode::BUSY, buffer));
        };
        let in_range = flash_address >= token.addr()
            && flash_address
                .checked_add(length)
                .is_some_and(|end| end <= token.end_addr());
        if !in_range {
            self.return_token(processid, token);
            return Err((ErrorCode::INVAL, buffer));
        }
        let offset = flash_address - token.addr();
        // The whole section goes to the driver, not just the bytes to
        // write: the driver may need to erase and restore whole pages
        // around them, and may only touch what the token covers.
        flash
            .write_token(token, offset, buffer, length)
            .map_err(|(e, token, buffer)| {
                self.return_token(processid, token);
                (e, buffer)
            })
    }

    /// Give a process its programmable flash token back.
    fn return_token(&self, processid: ProcessId, token: ProgrammableFlashToken) {
        self.token_flash.map(|(_, cap)| {
            if let Err(token) = processid.return_programmable_flash(token, cap) {
                // The process was removed while its flash was being
                // written. This capsule has no way to give the range to the
                // pool of unused flash, so it is leaked.
                kernel::debug!(
                    "AppFlash: no owner for flash {:#x}-{:#x}",
                    token.addr(),
                    token.end_addr()
                );
            }
        });
    }

    /// Copy the process's allowed buffer into the internal buffer and start
    /// writing it to `flash_address`.
    fn copy_and_write(
        &self,
        processid: ProcessId,
        flash_address: usize,
        kernel_data: &GrantKernelData,
    ) -> Result<(), ErrorCode> {
        let buffer = self.buffer.take().ok_or(ErrorCode::RESERVE)?;
        // The borrow of the allowed buffer (which may itself lie in the
        // process's flash) ends before the write starts.
        let length = kernel_data
            .get_readonly_processbuffer(ro_allow::BUFFER)
            .and_then(|app_buffer| {
                app_buffer.enter(|app_buffer| {
                    let length = cmp::min(buffer.len(), app_buffer.len());
                    let d = &app_buffer[0..length];
                    for (i, c) in buffer[0..length].iter_mut().enumerate() {
                        *c = d[i].get();
                    }
                    length
                })
            })
            .unwrap_or(0);
        if length == 0 {
            self.buffer.replace(buffer);
            return Err(ErrorCode::RESERVE);
        }
        self.start_write(processid, flash_address, buffer, length)
            .map_err(|(e, buffer)| {
                self.buffer.replace(buffer);
                e
            })
    }

    // Check to see if we are doing something. If not, go ahead and do this
    // command. If so, this is queued and will be run when the pending command
    // completes.
    fn enqueue_write(&self, flash_address: usize, processid: ProcessId) -> Result<(), ErrorCode> {
        self.apps
            .enter(processid, |app, kernel_data| {
                // Check that this is a valid range in the app's flash. With
                // tokens this is only an early answer for the process: the
                // real check is against the token in `start_write`.
                let flash_length = kernel_data
                    .get_readonly_processbuffer(ro_allow::BUFFER)
                    .map_or(0, |buffer| buffer.len());
                let (app_flash_start, app_flash_end) = processid.get_editable_flash_range();
                if flash_address < app_flash_start
                    || flash_address >= app_flash_end
                    || flash_address + flash_length >= app_flash_end
                {
                    return Err(ErrorCode::INVAL);
                }

                if self.current_app.is_none() {
                    self.current_app.set(processid);
                    self.copy_and_write(processid, flash_address, kernel_data)
                        .inspect_err(|_| self.current_app.clear())
                } else {
                    // Queue this request for later.
                    if app.pending_command {
                        Err(ErrorCode::NOMEM)
                    } else {
                        app.pending_command = true;
                        app.flash_address = flash_address;
                        Ok(())
                    }
                }
            })
            .unwrap_or_else(|err| Err(err.into()))
    }

    /// A write is over and `buffer` is back.
    fn write_finished(&self, buffer: &'static mut [u8]) {
        // Put our write buffer back.
        self.buffer.replace(buffer);

        // Notify the current application that the command finished.
        self.current_app.take().map(|processid| {
            let _ = self.apps.enter(processid, |_app, upcalls| {
                let _ = upcalls.schedule_upcall(upcall::WRITE_DONE, (0, 0, 0));
            });
        });

        // Check if there are any pending events.
        for cntr in self.apps.iter() {
            let processid = cntr.processid();
            let started_command = cntr.enter(|app, kernel_data| {
                if app.pending_command {
                    app.pending_command = false;
                    self.current_app.set(processid);
                    let started = self
                        .copy_and_write(processid, app.flash_address, kernel_data)
                        .is_ok();
                    if !started {
                        self.current_app.clear();
                    }
                    started
                } else {
                    false
                }
            });
            if started_command {
                break;
            }
        }
    }
}

impl hil::nonvolatile_storage::NonvolatileStorageClient for AppFlash<'_> {
    fn read_done(&self, _buffer: &'static mut [u8], _length: usize) {}

    fn write_done(&self, buffer: &'static mut [u8], _length: usize) {
        self.write_finished(buffer);
    }
}

impl TokenFlashClient for AppFlash<'_> {
    fn write_token_done(
        &self,
        _result: Result<(), ErrorCode>,
        token: ProgrammableFlashToken,
        buffer: &'static mut [u8],
        _length: usize,
    ) {
        // The process gets its flash back before it is told about the
        // write (and so before it can run again because of it).
        match self.current_app.get() {
            Some(processid) => self.return_token(processid, token),
            None => {
                // Not reachable: `current_app` is set for every write.
            }
        }
        self.write_finished(buffer);
    }
}

impl SyscallDriver for AppFlash<'_> {
    /// App flash control.
    ///
    /// ### `command_num`
    ///
    /// - `0`: Driver existence check.
    /// - `1`: Write the memory from the `allow` buffer to the address in flash.
    fn command(
        &self,
        command_num: usize,
        arg1: usize,
        _: usize,
        processid: ProcessId,
    ) -> CommandReturn {
        match command_num {
            0 => CommandReturn::success(),

            1 => {
                // Write to flash from the allowed buffer
                let flash_address = arg1;

                let res = self.enqueue_write(flash_address, processid);

                match res {
                    Ok(()) => CommandReturn::success(),
                    Err(e) => CommandReturn::failure(e),
                }
            }

            _ => CommandReturn::failure(ErrorCode::NOSUPPORT),
        }
    }

    fn allocate_grant(&self, processid: ProcessId) -> Result<(), kernel::process::Error> {
        self.apps.enter(processid, |_, _| {})
    }
}
