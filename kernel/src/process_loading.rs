// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! Helper functions and machines for loading process binaries into in-memory
//! Tock processes.
//!
//! Process loaders are responsible for parsing the binary formats of Tock
//! processes, checking whether they are allowed to be loaded, and if so
//! initializing a process structure to run it.
//!
//! This module provides multiple process loader options depending on which
//! features a particular board requires.

use core::fmt;
use core::mem::MaybeUninit;

use crate::capabilities::{FlashPoolCapability, ProcessManagementCapability};
use crate::config;
use crate::debug;
use crate::deferred_call::{DeferredCall, DeferredCallClient};
use crate::kernel::Kernel;
use crate::platform::chip::Chip;
use crate::process::{Process, ShortId};
use crate::process_binary::{ProcessBinary, ProcessBinaryError};
use crate::process_checker::AcceptedCredential;
use crate::process_checker::{AppIdPolicy, ProcessCheckError, ProcessCheckerMachine};
use crate::process_flash::{FlashBank, ProgrammableFlashToken, ReadOnlyFlashToken};
use crate::process_policies::ProcessFaultPolicy;
use crate::process_policies::ProcessStandardStoragePermissionsPolicy;
use crate::process_standard::ProcessStandard;
use crate::process_standard::{ProcessStandardDebug, ProcessStandardDebugFull};
use crate::utilities::cells::{MapCell, OptionalCell};

/// Errors that can occur when trying to load and create processes.
pub enum ProcessLoadError {
    /// Not enough memory to meet the amount requested by a process. Modify the
    /// process to request less memory, flash fewer processes, or increase the
    /// size of the region your board reserves for process memory.
    NotEnoughMemory,

    /// A process was loaded with a length in flash that the MPU does not
    /// support. The fix is probably to correct the process size, but this could
    /// also be caused by a bad MPU implementation.
    MpuInvalidFlashLength,

    /// The MPU configuration failed for some other, unspecified reason. This
    /// could be of an internal resource exhaustion, or a mismatch between the
    /// (current) MPU constraints and process requirements.
    MpuConfigurationError,

    /// A process specified a fixed memory address that it needs its memory
    /// range to start at, and the kernel did not or could not give the process
    /// a memory region starting at that address.
    MemoryAddressMismatch {
        actual_address: *mut u8,
        expected_address: *mut u8,
    },

    /// There is nowhere in the `PROCESSES` array to store this process.
    NoProcessSlot,

    /// Process loading failed because parsing the binary failed.
    BinaryError(ProcessBinaryError),

    /// Process loading failed because checking the process failed.
    CheckError(ProcessCheckError),

    /// Process loading error due (likely) to a bug in the kernel. If you get
    /// this error please open a bug report.
    InternalError,
}

impl fmt::Debug for ProcessLoadError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ProcessLoadError::NotEnoughMemory => {
                write!(f, "Not able to provide RAM requested by app")
            }

            ProcessLoadError::MpuInvalidFlashLength => {
                write!(f, "App flash length not supported by MPU")
            }

            ProcessLoadError::MpuConfigurationError => {
                write!(f, "Configuring the MPU failed")
            }

            ProcessLoadError::MemoryAddressMismatch {
                actual_address,
                expected_address,
            } => write!(
                f,
                "App memory does not match requested address Actual:{:p}, Expected:{:p}",
                actual_address, expected_address
            ),

            ProcessLoadError::NoProcessSlot => {
                write!(f, "Nowhere to store the loaded process")
            }

            ProcessLoadError::BinaryError(binary_error) => {
                writeln!(f, "Error parsing process binary")?;
                write!(f, "{:?}", binary_error)
            }

            ProcessLoadError::CheckError(check_error) => {
                writeln!(f, "Error checking process")?;
                write!(f, "{:?}", check_error)
            }

            ProcessLoadError::InternalError => write!(f, "Error in kernel. Likely a bug."),
        }
    }
}

////////////////////////////////////////////////////////////////////////////////
// SYNCHRONOUS PROCESS LOADING
////////////////////////////////////////////////////////////////////////////////

/// Load processes into runnable process structures.
///
/// Load processes (stored as TBF objects in flash) into runnable process
/// structures stored in the `procs` array and mark all successfully loaded
/// processes as runnable. This method does not check the cryptographic
/// credentials of TBF objects. Platforms for which code size is tight and do
/// not need to check TBF credentials can call this method because it results in
/// a smaller kernel, as it does not invoke the credential checking state
/// machine.
///
/// This function is made `pub` so that board files can use it, but loading
/// processes from slices of flash an memory is fundamentally unsafe. Therefore,
/// we require the `ProcessManagementCapability` to call this function.
// Mark inline always to reduce code size. Since this is only called in one
// place (a board's main.rs), by inlining the load_*processes() functions, the
// compiler can elide many checks which reduces code size appreciably. Note,
// however, these functions require a rather large stack frame, which may be an
// issue for boards small kernel stacks.
#[inline(always)]
pub fn load_processes<C: Chip>(
    kernel: &'static Kernel,
    chip: &'static C,
    app_flash: &'static [u8],
    app_memory: &'static mut [u8],
    fault_policy: &'static dyn ProcessFaultPolicy,
    _capability_management: &dyn ProcessManagementCapability,
) -> Result<(), ProcessLoadError> {
    // SAFETY: Nothing writes process flash through tokens loaded by this
    // function: it creates processes, which never move their tokens to a
    // writer (no flash pool capability, no process flash take capability can
    // be told apart here -- see the TODO).
    // TODO(scratch): legacy shim for the ~50 boards that still build app
    // flash as a shared slice from `_sapps`/`_eapps`. Converting them to
    // `load_processes_from_token` is mechanical for all but a handful (see
    // SCRATCH_NOTES.md, "from_static_slice survey"); the shim is kept only
    // so the scratch tree builds. It is UNSOUND in combination with
    // [appflash-take]: a board that uses this shim and also gives `AppFlash`
    // a token flash driver would write through a `&[u8]`-derived pointer.
    let app_flash = unsafe { ReadOnlyFlashToken::from_static_slice(app_flash) };
    load_processes_from_token(
        kernel,
        chip,
        app_flash,
        // SAFETY: `&mut [u8]` -> `&mut [MaybeUninit<u8>]`: same layout, weaker
        // validity; nothing reads through it as `u8` again (the loader only
        // keeps a raw pointer).
        unsafe { &mut *(core::ptr::from_mut(app_memory) as *mut [MaybeUninit<u8>]) },
        fault_policy,
        _capability_management,
    )
    .map(|_unused_flash| ())
}

/// Load processes from a claimed region of flash (see
/// `kernel::utilities::helpers::claim_linker_region!`).
///
/// As [`load_processes`], but app flash is passed as the token for the whole
/// region and app memory as claimed by `claim_linker_region_mut!`.
///
/// On success returns the token for the flash after the last TBF object
/// that was looked at (the unscanned tail; empty if flash is full). Boards
/// with no further use for it can drop it. Flash of TBF objects that were
/// skipped (padding, disabled, unparsable, failed to load) is NOT returned:
/// there is no pool on this path and it is leaked.
// Inline for the same reason as `load_processes`.
#[inline(always)]
pub fn load_processes_from_token<C: Chip>(
    kernel: &'static Kernel,
    chip: &'static C,
    app_flash: ReadOnlyFlashToken,
    app_memory: &'static mut [MaybeUninit<u8>],
    fault_policy: &'static dyn ProcessFaultPolicy,
    _capability_management: &dyn ProcessManagementCapability,
) -> Result<ReadOnlyFlashToken, ProcessLoadError> {
    let unused_flash = load_processes_from_flash::<C, ProcessStandardDebugFull>(
        kernel,
        chip,
        app_flash,
        // The loader carves process memory out of this by raw pointer and
        // never reads it before writing it.
        core::ptr::from_mut(app_memory) as *mut [u8],
        fault_policy,
    )?;

    if config::CONFIG.debug_process_credentials {
        debug!("Checking: no checking, load and run all processes");
        for proc in kernel.get_process_iter() {
            debug!("Running {}", proc.get_process_name());
        }
    }
    Ok(unused_flash)
}

/// Helper function to load processes from flash into an array of active
/// processes.
///
/// This is the default template for loading processes, but a board is able to
/// create its own `load_processes()` function and use that instead.
///
/// Processes are found in flash starting from the given address and iterating
/// through Tock Binary Format (TBF) headers. Processes are given memory out of
/// the `app_memory` buffer until either the memory is exhausted or the
/// allocated number of processes are created. This buffer is a non-static slice,
/// ensuring that this code cannot hold onto the slice past the end of this function
/// (instead, processes store a pointer and length), which necessary for later
/// creation of `ProcessBuffer`s in this memory region to be sound.
/// A reference to each process is stored in the provided `procs` array.
/// How process faults are handled by the
/// kernel must be provided and is assigned to every created process.
///
/// Returns `Ok(())` if process discovery went as expected. Returns a
/// `ProcessLoadError` if something goes wrong during TBF parsing or process
/// creation.
#[inline(always)]
fn load_processes_from_flash<C: Chip, D: ProcessStandardDebug + 'static>(
    kernel: &'static Kernel,
    chip: &'static C,
    app_flash: ReadOnlyFlashToken,
    app_memory: *mut [u8],
    fault_policy: &'static dyn ProcessFaultPolicy,
) -> Result<ReadOnlyFlashToken, ProcessLoadError> {
    if config::CONFIG.debug_load_processes {
        debug!(
            "Loading processes from flash={:#010X}-{:#010X} into sram={:#010X}-{:#010X}",
            app_flash.as_ptr() as usize,
            app_flash.as_ptr() as usize + app_flash.len() - 1,
            app_memory.addr(),
            app_memory.addr() + app_memory.len() - 1
        );
    }

    let mut remaining_flash = app_flash;
    let mut remaining_memory = app_memory;

    loop {
        match kernel.next_available_process_slot() {
            Ok((index, slot)) => {
                let load_binary_result = discover_process_binary(remaining_flash);

                match load_binary_result {
                    Ok((new_flash, process_binary)) => {
                        remaining_flash = new_flash;

                        let load_result = load_process::<C, D>(
                            kernel,
                            chip,
                            process_binary,
                            remaining_memory,
                            ShortId::LocallyUnique,
                            index,
                            fault_policy,
                            &(),
                        );
                        match load_result {
                            Ok((new_mem, proc)) => {
                                remaining_memory = new_mem;
                                match proc {
                                    Some(p) => {
                                        if config::CONFIG.debug_load_processes {
                                            debug!("Loaded process {}", p.get_process_name())
                                        }
                                        slot.set(p);
                                    }
                                    None => {
                                        if config::CONFIG.debug_load_processes {
                                            debug!("No process loaded.");
                                        }
                                    }
                                }
                            }
                            // There is no pool of unused flash on boards
                            // that load processes synchronously: the flash
                            // of a binary that does not load is dropped
                            // (leaked), like everything else in flash that
                            // is not a process.
                            Err((new_mem, _flash, err)) => {
                                remaining_memory = new_mem;
                                if config::CONFIG.debug_load_processes {
                                    debug!("Processes load error: {:?}.", err);
                                }
                            }
                        }
                    }
                    Err((new_flash, _rejected_flash, err)) => {
                        remaining_flash = new_flash;
                        match err {
                            ProcessBinaryError::NotEnoughFlash
                            | ProcessBinaryError::TbfHeaderNotFound => {
                                if config::CONFIG.debug_load_processes {
                                    debug!("No more processes to load: {:?}.", err);
                                }
                                // No more processes to load.
                                break;
                            }

                            ProcessBinaryError::TbfHeaderParseFailure(_)
                            | ProcessBinaryError::IncompatibleKernelVersion { .. }
                            | ProcessBinaryError::IncorrectFlashAddress { .. }
                            | ProcessBinaryError::NotEnabledProcess
                            | ProcessBinaryError::Padding => {
                                if config::CONFIG.debug_load_processes {
                                    debug!("Unable to use process binary: {:?}.", err);
                                }

                                // Skip this binary and move to the next one.
                                continue;
                            }
                        }
                    }
                }
            }
            Err(()) => {
                // No slot available.
                if config::CONFIG.debug_load_processes {
                    debug!("No more process slots to load processes into.");
                }
                break;
            }
        }
    }
    Ok(remaining_flash)
}

////////////////////////////////////////////////////////////////////////////////
// HELPER FUNCTIONS
////////////////////////////////////////////////////////////////////////////////

/// Find a process binary stored at the beginning of `flash` and create a
/// `ProcessBinary` object if the process is viable to run on this kernel.
///
/// Returns the rest of `flash`, after this process binary, along with the
/// result. On error, also returns the token for the TBF object that was
/// skipped, if one was split off (otherwise it is still part of the rest).
fn discover_process_binary(
    flash: ReadOnlyFlashToken,
) -> Result<
    (ReadOnlyFlashToken, ProcessBinary),
    (
        ReadOnlyFlashToken,
        Option<ReadOnlyFlashToken>,
        ProcessBinaryError,
    ),
> {
    if config::CONFIG.debug_load_processes {
        debug!(
            "Looking for process binary in flash={:#010X}-{:#010X}",
            flash.as_ptr() as usize,
            flash.as_ptr() as usize + flash.len() - 1
        );
    }

    // Pass the first eight bytes to tbfheader to parse out the length of
    // the tbf header and app. We then use those values to see if we have
    // enough flash remaining to parse the remainder of the header.
    //
    // If this fails, not enough remaining flash to check for an app.
    let header =
        flash.with_bytes(|bytes| bytes.get(0..8).and_then(|s| <[u8; 8]>::try_from(s).ok()));
    let header = match header {
        Some(header) => header,
        None => return Err((flash, None, ProcessBinaryError::NotEnoughFlash)),
    };

    let (version, header_length, app_length) =
        match tock_tbf::parse::parse_tbf_header_lengths(&header) {
            Ok((v, hl, el)) => (v, hl, el),
            Err(tock_tbf::types::InitialTbfParseError::InvalidHeader(app_length)) => {
                // If we could not parse the header, then we want to skip over
                // this app and look for the next one.
                (0, 0, app_length)
            }
            Err(tock_tbf::types::InitialTbfParseError::UnableToParse) => {
                // Since Tock apps use a linked list, it is very possible the
                // header we started to parse is intentionally invalid to signal
                // the end of apps. This is ok and just means we have finished
                // loading apps.
                return Err((flash, None, ProcessBinaryError::TbfHeaderNotFound));
            }
        };

    // Split off the region of flash described by this tbf header. We will
    // either parse this as an actual app, or skip over this region. The rest
    // is where we look for a new process, since Tock processes are allocated
    // back-to-back in flash.
    let (app_flash, remaining_flash) = match flash.split_at(app_length as usize) {
        Ok(regions) => regions,
        Err(flash) => return Err((flash, None, ProcessBinaryError::NotEnoughFlash)),
    };

    match ProcessBinary::create(app_flash, header_length as usize, version, true) {
        Ok(pb) => Ok((remaining_flash, pb)),
        Err((app_flash, e)) => Err((remaining_flash, Some(app_flash), e)),
    }
}

/// Load a process stored as a TBF process binary with `app_memory` as the RAM
/// pool that its RAM should be allocated from.
///
/// Returns `Ok` if the process object was created, `Err` with a relevant error
/// if the process object could not be created.
fn load_process<C: Chip, D: ProcessStandardDebug>(
    kernel: &'static Kernel,
    chip: &'static C,
    process_binary: ProcessBinary,
    app_memory: *mut [u8],
    app_id: ShortId,
    index: usize,
    fault_policy: &'static dyn ProcessFaultPolicy,
    storage_policy: &'static dyn ProcessStandardStoragePermissionsPolicy<C, D>,
) -> Result<
    (*mut [u8], Option<&'static dyn Process>),
    (*mut [u8], Option<ReadOnlyFlashToken>, ProcessLoadError),
> {
    if config::CONFIG.debug_load_processes {
        debug!(
            "Loading: process flash={:#010X}-{:#010X} ram={:#010X}-{:#010X}",
            process_binary.flash.as_ptr() as usize,
            process_binary.flash.as_ptr() as usize + process_binary.flash.len() - 1,
            app_memory.addr(),
            app_memory.addr() + app_memory.len() - 1
        );
    }

    // Need to reassign remaining_memory in every iteration so the compiler
    // knows it will not be re-borrowed.
    // If we found an actual app header, try to create a `Process`
    // object. We also need to shrink the amount of remaining memory
    // based on whatever is assigned to the new process if one is
    // created.

    // Try to create a process object from that app slice. If we don't
    // get a process and we didn't get a loading error (aka we got to
    // this point), then the app is a disabled process or just padding.
    //
    // SAFETY: We must not allow `app_memory` to be used anywhere as it could
    // alias memory allocated for the process. We only use `app_memory` to call
    // this function, and then we only use the returned `unused_memory` pointer
    // afterwards, ensuring the same memory cannot be given to the newly created
    // process and anything else.
    let (process_option, unused_memory) = unsafe {
        ProcessStandard::<C, D>::create(
            kernel,
            chip,
            process_binary,
            app_memory,
            fault_policy,
            storage_policy,
            app_id,
            index,
        )
        .map_err(|(e, memory, flash)| (memory, flash, e))?
    };

    process_option.map(|process| {
        if config::CONFIG.debug_load_processes {
            debug!(
                "Loading: {} [{}] flash={:#010X}-{:#010X} ram={:#010X}-{:#010X}",
                process.get_process_name(),
                index,
                process.get_addresses().flash_start,
                process.get_addresses().flash_end,
                process.get_addresses().sram_start,
                process.get_addresses().sram_end - 1,
            );
        }
    });

    Ok((unused_memory, process_option))
}

////////////////////////////////////////////////////////////////////////////////
// ASYNCHRONOUS PROCESS LOADING
////////////////////////////////////////////////////////////////////////////////

/// Client for asynchronous process loading.
///
/// This supports a client that is notified after trying to load each process in
/// flash. Also there is a callback for after all processes have been
/// discovered.
pub trait ProcessLoadingAsyncClient {
    /// A process was successfully found in flash, checked, and loaded into a
    /// `ProcessStandard` object.
    fn process_loaded(&self, result: Result<(), ProcessLoadError>);

    /// There are no more processes in flash to be loaded.
    fn process_loading_finished(&self);
}

/// Asynchronous process loading.
///
/// Machines which implement this trait perform asynchronous process loading and
/// signal completion through `ProcessLoadingAsyncClient`.
///
/// Various process loaders may exist. This includes a loader from a MCU's
/// integrated flash, or a loader from an external flash chip.
pub trait ProcessLoadingAsync<'a> {
    /// Set the client to receive callbacks about process loading and when
    /// process loading has finished.
    fn set_client(&self, client: &'a dyn ProcessLoadingAsyncClient);

    /// Set the credential checking policy for the loader.
    fn set_policy(&self, policy: &'a dyn AppIdPolicy);

    /// Start the process loading operation.
    fn start(&self);
}

/// Operating mode of the loader.
#[derive(Clone, Copy)]
enum SequentialProcessLoaderMachineState {
    /// Phase of discovering `ProcessBinary` objects in flash.
    DiscoverProcessBinaries,
    /// Phase of loading `ProcessBinary`s into `Process`es.
    LoadProcesses,
}

/// Operating mode of the sequential process loader.
///
/// The loader supports loading processes from flash at boot, and loading processes
/// that were written to flash dynamically at runtime. Most of the internal logic is the
/// same (and therefore reused), but we need to track which mode of operation the
/// loader is in.
#[derive(Clone, Copy)]
enum SequentialProcessLoaderMachineRunMode {
    /// The loader was called by a board's main function at boot.
    BootMode,
    /// The loader was called by a dynamic process loader at runtime.
    RuntimeMode,
}

/// The number of bytes in the TBF header for a padding app.
pub(crate) const PADDING_TBF_HEADER_LENGTH: usize = 16;

/// Enum to hold the padding requirements for a new application.
#[derive(Clone, Copy, PartialEq, Default)]
pub enum PaddingRequirement {
    #[default]
    None,
    PrePad,
    PostPad,
    PreAndPostPad,
}

/// Helper function to find the next potential aligned address for the
/// new app with size `app_length` assuming Cortex-M alignment rules.
///
/// A zero-length app has no alignment requirement, so `address` is
/// returned as is rather than dividing by zero.
fn find_next_cortex_m_aligned_address(address: usize, app_length: usize) -> usize {
    match address.checked_rem(app_length) {
        None | Some(0) => address,
        Some(remaining) => address + (app_length - remaining),
    }
}

/// Consider placing a new app of `app_size` bytes in the free run
/// `[run_start, run_end)` of unused flash, and record the placement in
/// `best` if it is at a lower address than the one already there.
///
/// `list_continues` is whether a TBF object follows the run in flash, in
/// which case anything left of the run after the new app must become a
/// padding app, to keep the linked list of TBF objects intact.
fn consider_free_run(
    best: &mut Option<(usize, PaddingRequirement, usize, usize)>,
    run_start: usize,
    run_end: usize,
    list_continues: bool,
    app_size: usize,
) {
    let address = find_next_cortex_m_aligned_address(run_start, app_size);
    let Some(end) = address.checked_add(app_size) else {
        return;
    };
    if end > run_end {
        return;
    }
    let pre_pad = address - run_start;
    let post_pad = if list_continues { run_end - end } else { 0 };
    // A padding app needs room for its header.
    if (pre_pad > 0 && pre_pad < PADDING_TBF_HEADER_LENGTH)
        || (post_pad > 0 && post_pad < PADDING_TBF_HEADER_LENGTH)
    {
        return;
    }
    let padding_requirement = match (pre_pad > 0, post_pad > 0) {
        (false, false) => PaddingRequirement::None,
        (true, false) => PaddingRequirement::PrePad,
        (false, true) => PaddingRequirement::PostPad,
        (true, true) => PaddingRequirement::PreAndPostPad,
    };
    if best.is_none_or(|(best_address, _, _, _)| address < best_address) {
        *best = Some((address, padding_requirement, run_start, run_end));
    }
}

/// Walk the TBF objects in one range of the pool of unused flash, at
/// address `base`, looking for free runs: adjacent padding apps, and the
/// never-used flash after the last TBF object.
///
/// This relies on the pool's ranges starting at a TBF object (or in
/// never-used flash) and holding whole TBF objects. That holds because
/// tokens are only split where the loader found TBF objects at boot, or
/// where dynamic binary storage writes (padding) TBF headers. TBF objects
/// that are not padding are binaries that are installed but not loaded
/// (disabled, rejected, superseded): unowned, so in the pool, but not
/// free.
fn find_space_in_unused_range(
    base: usize,
    bytes: &[u8],
    bank_end: usize,
    app_size: usize,
    best: &mut Option<(usize, PaddingRequirement, usize, usize)>,
) {
    let mut offset = 0;
    // The offset where the current run of padding apps started.
    let mut run: Option<usize> = None;
    loop {
        let header: Option<&[u8; 8]> = bytes
            .get(offset..offset + 8)
            .and_then(|slice| slice.try_into().ok());
        let (is_padding, length) = match header.map(tock_tbf::parse::parse_tbf_header_lengths) {
            Some(Ok((_version, header_length, length))) => (
                header_length as usize == PADDING_TBF_HEADER_LENGTH,
                length as usize,
            ),
            Some(Err(tock_tbf::types::InitialTbfParseError::InvalidHeader(length))) => {
                (false, length as usize)
            }
            Some(Err(tock_tbf::types::InitialTbfParseError::UnableToParse)) | None => {
                // The linked list of TBF objects ends here, so the rest
                // of this range has never been used, or was erased.
                let start = run.unwrap_or(offset);
                if start < bytes.len() {
                    let end = base + bytes.len();
                    consider_free_run(best, base + start, end, end != bank_end, app_size);
                }
                return;
            }
        };
        let end = match offset.checked_add(length) {
            Some(end) if length >= 8 && end <= bytes.len() => end,
            _ => {
                // This object does not fit in the range: the padding
                // headers in flash and the pool disagree. Do not touch
                // anything from here on.
                if let Some(start) = run {
                    consider_free_run(best, base + start, base + offset, true, app_size);
                }
                return;
            }
        };
        if is_padding {
            run.get_or_insert(offset);
        } else if let Some(start) = run.take() {
            consider_free_run(best, base + start, base + offset, true, app_size);
        }
        offset = end;
        if offset == bytes.len() {
            if let Some(start) = run {
                consider_free_run(best, base + start, base + offset, true, app_size);
            }
            return;
        }
    }
}

/// A machine for loading processes stored sequentially in a region of flash.
///
/// Load processes (stored as TBF objects in flash) into runnable process
/// structures stored in the `procs` array. This machine scans the footers in
/// the TBF for cryptographic credentials for binary integrity, passing them to
/// the checker to decide whether the process has sufficient credentials to run.
pub struct SequentialProcessLoaderMachine<'a, C: Chip + 'static, D: ProcessStandardDebug + 'static>
{
    /// Client to notify as processes are loaded and process loading finishes after boot.
    boot_client: OptionalCell<&'a dyn ProcessLoadingAsyncClient>,
    /// Client to notify as processes are loaded and process loading finishes during runtime.
    runtime_client: OptionalCell<&'a dyn ProcessLoadingAsyncClient>,
    /// Machine to use to check process credentials.
    checker: &'static ProcessCheckerMachine,
    /// Array to store `ProcessBinary`s after checking credentials.
    proc_binaries: MapCell<&'static mut [Option<ProcessBinary>]>,
    /// The pool of unused flash: everything in the board's app flash that
    /// no process binary, process, or writer owns.
    bank: FlashBank<'static>,
    /// The flash the loader has yet to scan for process binaries. At boot
    /// this starts as all of app flash; whatever is left when the scan ends
    /// goes into the pool. At runtime it is the flash of a newly written
    /// binary.
    flash: MapCell<ReadOnlyFlashToken>,
    /// Memory available to assign to applications.
    app_memory: MapCell<*mut [u8]>,
    /// Mechanism for generating async callbacks.
    deferred_call: DeferredCall,
    /// Reference to the kernel object for creating Processes.
    kernel: &'static Kernel,
    /// Reference to the Chip object for creating Processes.
    chip: &'static C,
    /// The policy to use when determining ShortIds and process uniqueness.
    policy: OptionalCell<&'a dyn AppIdPolicy>,
    /// The fault policy to assign to each created Process.
    fault_policy: &'static dyn ProcessFaultPolicy,
    /// The storage permissions policy to assign to each created Process.
    storage_policy: &'static dyn ProcessStandardStoragePermissionsPolicy<C, D>,
    /// Current mode of the loading machine.
    state: OptionalCell<SequentialProcessLoaderMachineState>,
    /// Current operating mode of the loading machine.
    run_mode: OptionalCell<SequentialProcessLoaderMachineRunMode>,
}

impl<'a, C: Chip, D: ProcessStandardDebug> SequentialProcessLoaderMachine<'a, C, D> {
    /// This function is made `pub` so that board files can use it, but loading
    /// processes from slices of flash an memory is fundamentally unsafe.
    /// Therefore, we require the `ProcessManagementCapability` to call this
    /// function.
    pub fn new(
        checker: &'static ProcessCheckerMachine,
        proc_binaries: &'static mut [Option<ProcessBinary>],
        kernel: &'static Kernel,
        chip: &'static C,
        flash: ReadOnlyFlashToken,
        flash_pool: &'static mut [Option<ProgrammableFlashToken>],
        app_memory: &'static mut [MaybeUninit<u8>],
        fault_policy: &'static dyn ProcessFaultPolicy,
        storage_policy: &'static dyn ProcessStandardStoragePermissionsPolicy<C, D>,
        policy: &'static dyn AppIdPolicy,
        _capability_management: &dyn ProcessManagementCapability,
        capability_flash_pool: &dyn FlashPoolCapability,
    ) -> Self {
        let bank = FlashBank::new(&flash, flash_pool, capability_flash_pool);
        Self {
            deferred_call: DeferredCall::new(),
            checker,
            boot_client: OptionalCell::empty(),
            runtime_client: OptionalCell::empty(),
            run_mode: OptionalCell::empty(),
            proc_binaries: MapCell::new(proc_binaries),
            kernel,
            chip,
            bank,
            flash: MapCell::new(flash),
            app_memory: MapCell::new(core::ptr::from_mut(app_memory) as *mut [u8]),
            policy: OptionalCell::new(policy),
            fault_policy,
            storage_policy,
            state: OptionalCell::empty(),
        }
    }

    /// Set the runtime client to receive callbacks about process loading and when
    /// process loading has finished.
    pub fn set_runtime_client(&self, client: &'a dyn ProcessLoadingAsyncClient) {
        self.runtime_client.set(client);
    }

    /// Find the current active client based on the operation mode.
    fn get_current_client(&self) -> Option<&dyn ProcessLoadingAsyncClient> {
        match self.run_mode.get()? {
            SequentialProcessLoaderMachineRunMode::BootMode => self.boot_client.get(),
            SequentialProcessLoaderMachineRunMode::RuntimeMode => self.runtime_client.get(),
        }
    }

    /// Find a slot in the `PROCESS_BINARIES` array to store this process.
    fn find_open_process_binary_slot(&self) -> Option<usize> {
        self.proc_binaries.map_or(None, |proc_bins| {
            for (i, p) in proc_bins.iter().enumerate() {
                if p.is_none() {
                    return Some(i);
                }
            }
            None
        })
    }

    fn load_and_check(&self) {
        let ret = self.discover_process_binary();
        match ret {
            Ok(pb) => match self.checker.check(pb) {
                Ok(()) => {}
                Err(e) => {
                    // TODO(scratch): `check` does not hand the binary back
                    // on error (only possible if the checker has no policy);
                    // it is stranded in the checker, and its flash with it.
                    self.get_current_client().map(|client| {
                        client.process_loaded(Err(ProcessLoadError::CheckError(e)));
                    });
                }
            },
            Err(ProcessBinaryError::NotEnoughFlash)
            | Err(ProcessBinaryError::TbfHeaderNotFound) => {
                // These two errors occur when there are no more app binaries in
                // flash. Now we can move to actually loading process binaries
                // into full processes.

                // Nothing is left to scan: the rest of flash is unused.
                if let Some(rest) = self.flash.take() {
                    self.reclaim_flash(Some(rest));
                }

                self.state
                    .set(SequentialProcessLoaderMachineState::LoadProcesses);
                self.deferred_call.set();
            }
            Err(e) => {
                if config::CONFIG.debug_load_processes {
                    debug!("Loading: unable to create ProcessBinary: {:?}", e);
                }

                // Other process binary errors indicate the process is not
                // compatible. Signal error and try the next item in flash.
                self.get_current_client().map(|client| {
                    client.process_loaded(Err(ProcessLoadError::BinaryError(e)));
                });

                self.deferred_call.set();
            }
        }
    }

    /// Try to parse a process binary from flash.
    ///
    /// Returns the process binary object or an error if a valid process
    /// binary could not be extracted.
    fn discover_process_binary(&self) -> Result<ProcessBinary, ProcessBinaryError> {
        let flash = self
            .flash
            .take()
            .ok_or(ProcessBinaryError::TbfHeaderNotFound)?;

        match discover_process_binary(flash) {
            Ok((remaining_flash, pb)) => {
                self.flash.put(remaining_flash);
                Ok(pb)
            }

            Err((remaining_flash, rejected_flash, err)) => {
                self.flash.put(remaining_flash);
                // A TBF object that is not a usable process binary (padding,
                // disabled, unparsable, ...) is unused flash.
                self.reclaim_flash(rejected_flash);
                Err(err)
            }
        }
    }

    /// Put flash that a process binary or process gave up into the pool of
    /// unused flash.
    fn reclaim_flash(&self, flash: Option<ReadOnlyFlashToken>) {
        if let Some(flash) = flash {
            self.return_unused_flash(flash.into_programmable_internal());
        }
    }

    /// Put a range of flash into the pool of unused flash.
    pub(crate) fn return_unused_flash(&self, flash: ProgrammableFlashToken) {
        if let Err(flash) = self.bank.insert(flash) {
            // The pool is full (or the token is from another region). The
            // token is dropped: the range can never be used again, which is
            // safe.
            if config::CONFIG.debug_load_processes {
                debug!(
                    "Loading: flash pool full, leaking {:#010X}-{:#010X}",
                    flash.addr(),
                    flash.end_addr()
                );
            }
        }
    }

    /// Create process objects from the discovered process binaries.
    ///
    /// This verifies that the discovered processes are valid to run.
    fn load_process_objects(&self) -> Result<(), ()> {
        let proc_binaries = self.proc_binaries.take().ok_or(())?;
        let proc_binaries_len = proc_binaries.len();

        // Iterate all process binary entries.
        for i in 0..proc_binaries_len {
            // We are either going to load this process binary or discard it, so
            // we can use `take()` here.
            if let Some(process_binary) = proc_binaries[i].take() {
                // We assume the process can be loaded. This is not the case
                // if there is a conflicting process.
                let mut ok_to_load = true;

                // Start by iterating all other process binaries and seeing
                // if any are in conflict (same AppID with newer version).
                for proc_bin in proc_binaries.iter() {
                    if let Some(other_process_binary) = proc_bin {
                        let blocked =
                            self.is_blocked_from_loading_by(&process_binary, other_process_binary);

                        if blocked {
                            ok_to_load = false;
                            break;
                        }
                    }
                }

                // Go to next ProcessBinary if we cannot load this process.
                // The binary stays installed in flash, but nothing owns it:
                // its flash goes to the pool.
                if !ok_to_load {
                    self.reclaim_flash(process_binary.into_flash());
                    continue;
                }

                // Now scan the already loaded processes and make sure this
                // doesn't conflict with any of those. Since those processes
                // are already loaded, we just need to check if this process
                // binary has the same AppID as an already loaded process.
                for proc in self.kernel.get_process_iter() {
                    let blocked = self.is_blocked_from_loading_by_process(&process_binary, proc);
                    if blocked {
                        ok_to_load = false;
                        break;
                    }
                }

                if !ok_to_load {
                    self.reclaim_flash(process_binary.into_flash());
                    continue;
                }

                // If we get here it is ok to load the process.
                match self.kernel.next_available_process_slot() {
                    Ok((index, slot)) => {
                        // Calculate the ShortId for this new process.
                        let short_app_id = self.policy.map_or(ShortId::LocallyUnique, |policy| {
                            policy.to_short_id(&process_binary)
                        });

                        // Try to create a `Process` object.
                        let load_result = load_process(
                            self.kernel,
                            self.chip,
                            process_binary,
                            // If this fails, this indicates a bug in the code
                            // here: we must've failed to place the `new_mem`
                            // pointer back into the `MapCell` below:
                            self.app_memory.take().unwrap(),
                            short_app_id,
                            index,
                            self.fault_policy,
                            self.storage_policy,
                        );
                        match load_result {
                            Ok((new_mem, proc)) => {
                                self.app_memory.replace(new_mem);
                                match proc {
                                    Some(p) => {
                                        if config::CONFIG.debug_load_processes {
                                            debug!(
                                                "Loading: Loaded process {}",
                                                p.get_process_name()
                                            )
                                        }

                                        // Store the `ProcessStandard` object in the `PROCESSES`
                                        // array.
                                        slot.set(p);
                                        // Notify the client the process was loaded
                                        // successfully.
                                        self.get_current_client().map(|client| {
                                            client.process_loaded(Ok(()));
                                        });
                                    }
                                    None => {
                                        if config::CONFIG.debug_load_processes {
                                            debug!("No process loaded.");
                                        }
                                    }
                                }
                            }
                            Err((new_mem, flash, err)) => {
                                self.app_memory.replace(new_mem);
                                self.reclaim_flash(flash);
                                if config::CONFIG.debug_load_processes {
                                    debug!("Could not load process: {:?}.", err);
                                }
                                self.get_current_client().map(|client| {
                                    client.process_loaded(Err(err));
                                });
                            }
                        }
                    }
                    Err(()) => {
                        // Nowhere to store the process.
                        self.reclaim_flash(process_binary.into_flash());
                        self.get_current_client().map(|client| {
                            client.process_loaded(Err(ProcessLoadError::NoProcessSlot));
                        });
                    }
                }
            }
        }
        self.proc_binaries.put(proc_binaries);

        // We have iterated all discovered `ProcessBinary`s and loaded what we
        // could so now we can signal that process loading is finished.
        self.get_current_client().map(|client| {
            client.process_loading_finished();
        });

        self.state.clear();
        Ok(())
    }

    /// Check if `pb1` is blocked from running by `pb2`.
    ///
    /// `pb2` blocks `pb1` if:
    ///
    /// - They both have the same AppID or they both have the same ShortId, and
    /// - `pb2` has a higher version number.
    fn is_blocked_from_loading_by(&self, pb1: &ProcessBinary, pb2: &ProcessBinary) -> bool {
        let same_app_id = self
            .policy
            .map_or(false, |policy| !policy.different_identifier(pb1, pb2));
        let same_short_app_id = self.policy.map_or(false, |policy| {
            policy.to_short_id(pb1) == policy.to_short_id(pb2)
        });
        let other_newer = pb2.header.get_binary_version() > pb1.header.get_binary_version();

        let blocks = (same_app_id || same_short_app_id) && other_newer;

        if config::CONFIG.debug_process_credentials {
            debug!(
                "Loading: ProcessBinary {}({:#02x}) does{} block {}({:#02x})",
                pb2.name(),
                pb2.flash.as_ptr() as usize,
                if blocks { "" } else { " not" },
                pb1.name(),
                pb1.flash.as_ptr() as usize,
            );
        }

        blocks
    }

    /// Check if `pb` is blocked from running by `process`.
    ///
    /// `process` blocks `pb` if:
    ///
    /// - They both have the same AppID, or
    /// - They both have the same ShortId
    ///
    /// Since `process` is already loaded, we only have to enforce the AppID and
    /// ShortId uniqueness guarantees.
    fn is_blocked_from_loading_by_process(
        &self,
        pb: &ProcessBinary,
        process: &dyn Process,
    ) -> bool {
        let same_app_id = self.policy.map_or(false, |policy| {
            !policy.different_identifier_process(pb, process)
        });
        let same_short_app_id = self.policy.map_or(false, |policy| {
            policy.to_short_id(pb) == process.short_app_id()
        });

        let blocks = same_app_id || same_short_app_id;

        if config::CONFIG.debug_process_credentials {
            debug!(
                "Loading: Process {}({:#02x}) does{} block {}({:#02x})",
                process.get_process_name(),
                process.get_addresses().flash_start,
                if blocks { "" } else { " not" },
                pb.name(),
                pb.flash.as_ptr() as usize,
            );
        }

        blocks
    }

    ////////////////////////////////////////////////////////////////////////////////
    // DYNAMIC PROCESS LOADING HELPERS
    ////////////////////////////////////////////////////////////////////////////////

    /// Function to compute an available address for the new application binary.
    ///
    /// Only unused flash (the pool) is considered, and it is read through
    /// the pool's tokens. Returns the address for the new app, whether
    /// padding apps are needed before and after it, and the bounds of the
    /// free run it was placed in (where those padding apps start and end).
    pub fn check_flash_for_new_address(
        &self,
        new_app_size: usize,
    ) -> Result<(usize, PaddingRequirement, usize, usize), ProcessBinaryError> {
        let mut best = None;
        let bank_end = self.bank.end_addr();
        self.bank.for_each_range(|base, bytes| {
            find_space_in_unused_range(base, bytes, bank_end, new_app_size, &mut best);
        });
        best.ok_or(ProcessBinaryError::NotEnoughFlash)
    }

    /// Take the token for `[address, address + length)` out of the pool of
    /// unused flash, to move it to a writer. Until it is returned, or
    /// becomes a process binary, nothing can borrow that range.
    pub(crate) fn take_unused_flash(
        &self,
        address: usize,
        length: usize,
    ) -> Option<ProgrammableFlashToken> {
        self.bank.take(address, length)
    }

    fn check_binary_validity(tbf: &[u8]) -> bool {
        // Pass the first eight bytes of the tbfheader to parse out the
        // length of the tbf header and app.
        let binary_header_array: &[u8; 8] = match tbf.get(0..8).and_then(|s| s.try_into().ok()) {
            Some(arr) => arr,
            None => return false,
        };

        match tock_tbf::parse::parse_tbf_header_lengths(binary_header_array) {
            Ok((_version, _header_length, _entry_length)) => true,
            Err(tock_tbf::types::InitialTbfParseError::InvalidHeader(_entry_length)) => false,
            Err(tock_tbf::types::InitialTbfParseError::UnableToParse) => false,
        }
    }

    /// Function to start loading the new application stored in `flash`,
    /// which dynamic binary storage took from the pool of unused flash and
    /// wrote.
    ///
    /// On error, the flash goes back into the pool.
    pub(crate) fn load_new_process_binary(
        &self,
        flash: ProgrammableFlashToken,
    ) -> Result<(), ProcessLoadError> {
        // The loader has one scan cursor. Do not disturb a scan in progress.
        if self.state.is_some() || self.flash.is_some() {
            self.return_unused_flash(flash);
            return Err(ProcessLoadError::InternalError);
        }
        if !flash.with_bytes(Self::check_binary_validity) {
            self.return_unused_flash(flash);
            return Err(ProcessLoadError::BinaryError(
                ProcessBinaryError::TbfHeaderNotFound,
            ));
        }

        // The loader scans this range as it scans all of flash at boot.
        self.flash.replace(flash.into_read_only());

        self.state
            .set(SequentialProcessLoaderMachineState::DiscoverProcessBinaries);

        self.run_mode
            .set(SequentialProcessLoaderMachineRunMode::RuntimeMode);
        // Start an asynchronous flow so we can issue a callback on error.
        self.deferred_call.set();

        Ok(())
    }

    /// Function to return the size of the TBF object at address `app_handle`
    /// in unused flash, such as the binary of a process that was unloaded.
    pub fn fetch_application_binary_size(
        &self,
        app_handle: usize,
    ) -> Result<u32, ProcessBinaryError> {
        self.bank
            .with_bytes_at(app_handle, 8, Self::binary_size)
            .unwrap_or(Err(ProcessBinaryError::NotEnoughFlash))
    }

    fn binary_size(header: &[u8]) -> Result<u32, ProcessBinaryError> {
        let header = header
            .try_into()
            .or(Err(ProcessBinaryError::NotEnoughFlash))?;

        let (_version, _header_length, app_length) =
            match tock_tbf::parse::parse_tbf_header_lengths(header) {
                Ok((v, hl, el)) => (v, hl, el),
                Err(tock_tbf::types::InitialTbfParseError::InvalidHeader(_app_length)) => {
                    return Err(ProcessBinaryError::TbfHeaderNotFound);
                }
                Err(tock_tbf::types::InitialTbfParseError::UnableToParse) => {
                    return Err(ProcessBinaryError::TbfHeaderNotFound);
                }
            };

        Ok(app_length)
    }
}

impl<'a, C: Chip, D: ProcessStandardDebug> ProcessLoadingAsync<'a>
    for SequentialProcessLoaderMachine<'a, C, D>
{
    fn set_client(&self, client: &'a dyn ProcessLoadingAsyncClient) {
        self.boot_client.set(client);
    }

    fn set_policy(&self, policy: &'a dyn AppIdPolicy) {
        self.policy.replace(policy);
    }

    fn start(&self) {
        self.state
            .set(SequentialProcessLoaderMachineState::DiscoverProcessBinaries);
        self.run_mode
            .set(SequentialProcessLoaderMachineRunMode::BootMode);
        // Start an asynchronous flow so we can issue a callback on error.
        self.deferred_call.set();
    }
}

impl<C: Chip, D: ProcessStandardDebug> DeferredCallClient
    for SequentialProcessLoaderMachine<'_, C, D>
{
    fn handle_deferred_call(&self) {
        // We use deferred calls to start the operation in the async loop.
        match self.state.get() {
            Some(SequentialProcessLoaderMachineState::DiscoverProcessBinaries) => {
                self.load_and_check();
            }
            Some(SequentialProcessLoaderMachineState::LoadProcesses) => {
                let ret = self.load_process_objects();
                match ret {
                    Ok(()) => {}
                    Err(()) => {
                        // If this failed for some reason, we still need to
                        // signal that process loading has finished.
                        self.get_current_client().map(|client| {
                            client.process_loading_finished();
                        });
                    }
                }
            }
            None => {}
        }
    }

    fn register(&'static self) {
        self.deferred_call.register(self);
    }
}

impl<C: Chip, D: ProcessStandardDebug> crate::process_checker::ProcessCheckerMachineClient
    for SequentialProcessLoaderMachine<'_, C, D>
{
    fn done(
        &self,
        process_binary: ProcessBinary,
        result: Result<Option<AcceptedCredential>, crate::process_checker::ProcessCheckError>,
    ) {
        // Check if this process was approved by the checker.
        match result {
            Ok(optional_credential) => {
                if config::CONFIG.debug_load_processes {
                    debug!(
                        "Loading: Check succeeded for process {}",
                        process_binary.name()
                    );
                }
                // Save the checked process binary now that we know it is valid.
                match self.find_open_process_binary_slot() {
                    Some(index) => {
                        self.proc_binaries.map(|proc_binaries| {
                            process_binary.credential.insert(optional_credential);
                            proc_binaries[index] = Some(process_binary);
                        });
                    }
                    None => {
                        self.reclaim_flash(process_binary.into_flash());
                        self.get_current_client().map(|client| {
                            client.process_loaded(Err(ProcessLoadError::NoProcessSlot));
                        });
                    }
                }
            }
            Err(e) => {
                if config::CONFIG.debug_load_processes {
                    debug!(
                        "Loading: Process {} check failed {:?}",
                        process_binary.name(),
                        e
                    );
                }
                // The binary stays in flash, but is not loaded: its flash is
                // unused.
                self.reclaim_flash(process_binary.into_flash());
                // Signal error and call try next
                self.get_current_client().map(|client| {
                    client.process_loaded(Err(ProcessLoadError::CheckError(e)));
                });
            }
        }

        // Try to load the next process in flash.
        self.deferred_call.set();
    }
}

#[cfg(test)]
mod miri_tests {
    extern crate std;

    use super::*;
    use std::vec::Vec;

    const BASE: usize = 0x10000;

    /// A TBF object of `len` bytes with only its first 8 bytes filled in.
    fn tbf(header_len: u16, len: u32) -> Vec<u8> {
        let mut v = std::vec![0xAA_u8; len as usize];
        v[0..2].copy_from_slice(&2_u16.to_le_bytes());
        v[2..4].copy_from_slice(&header_len.to_le_bytes());
        v[4..8].copy_from_slice(&len.to_le_bytes());
        v
    }
    fn padding(len: u32) -> Vec<u8> {
        tbf(PADDING_TBF_HEADER_LENGTH as u16, len)
    }
    fn binary(len: u32) -> Vec<u8> {
        tbf(64, len)
    }
    fn erased(len: usize) -> Vec<u8> {
        std::vec![0xFF_u8; len]
    }

    /// Place an app in one pool range at `BASE`. `at_bank_end` is whether the
    /// range runs to the end of the flash bank.
    fn place(
        range: &[Vec<u8>],
        at_bank_end: bool,
        app_size: usize,
    ) -> Option<(usize, PaddingRequirement, usize, usize)> {
        let bytes = range.concat();
        let bank_end = BASE + bytes.len() + if at_bank_end { 0 } else { 0x1000 };
        let mut best = None;
        find_space_in_unused_range(BASE, &bytes, bank_end, app_size, &mut best);
        best
    }

    fn check(
        got: Option<(usize, PaddingRequirement, usize, usize)>,
        want: (usize, PaddingRequirement, usize, usize),
    ) {
        let got = got.unwrap();
        assert_eq!((got.0, got.2, got.3), (want.0, want.2, want.3));
        assert!(got.1 == want.1);
    }

    #[test]
    fn place_in_never_used_flash() {
        // All of flash is unused: no padding at all.
        check(
            place(&[erased(0x1000)], true, 0x400),
            (BASE, PaddingRequirement::None, BASE, BASE + 0x1000),
        );
        // After a binary that is installed but not loaded, the new app is
        // aligned, and the hole before it needs a padding app.
        check(
            place(&[binary(0x300), erased(0xD00)], true, 0x400),
            (
                BASE + 0x400,
                PaddingRequirement::PrePad,
                BASE + 0x300,
                BASE + 0x1000,
            ),
        );
        // The same, but something lives after this range: the rest of the
        // range must become a padding app too.
        check(
            place(&[binary(0x300), erased(0xD00)], false, 0x400),
            (
                BASE + 0x400,
                PaddingRequirement::PreAndPostPad,
                BASE + 0x300,
                BASE + 0x1000,
            ),
        );
        // Does not fit.
        assert!(place(&[erased(0x1000)], true, 0x2000).is_none());
        assert!(place(&[binary(0x1000)], true, 0x400).is_none());
    }

    #[test]
    fn place_in_padding() {
        // Exactly fills a padding app.
        check(
            place(&[padding(0x400)], false, 0x400),
            (BASE, PaddingRequirement::None, BASE, BASE + 0x400),
        );
        // Adjacent padding apps form one free run; what is left over is
        // padded.
        check(
            place(&[padding(0x200), padding(0x600)], false, 0x400),
            (BASE, PaddingRequirement::PostPad, BASE, BASE + 0x800),
        );
        // A binary that is not loaded is not free, and ends the run.
        check(
            place(
                &[binary(0x400), padding(0x400), binary(0x400)],
                false,
                0x400,
            ),
            (
                BASE + 0x400,
                PaddingRequirement::None,
                BASE + 0x400,
                BASE + 0x800,
            ),
        );
        assert!(
            place(
                &[padding(0x200), binary(0x200), padding(0x200)],
                false,
                0x400
            )
            .is_none()
        );
        // Padding followed by never-used flash is one run.
        check(
            place(&[padding(0x200), erased(0x600)], true, 0x400),
            (BASE, PaddingRequirement::None, BASE, BASE + 0x800),
        );
        // A leftover too small for a padding header rules the spot out.
        assert!(place(&[padding(0x408)], false, 0x400).is_none());
        // A padding app whose header says it extends past the pool's range
        // is not trusted.
        assert!(place(&[padding(0x800)[..0x400].to_vec()], false, 0x400).is_none());
        // A zero-length object must not hang the walk.
        let mut zero_length = padding(8);
        zero_length[4..8].copy_from_slice(&0_u32.to_le_bytes());
        assert!(place(&[zero_length, erased(0x400)], true, 0x100).is_none());
    }
}
