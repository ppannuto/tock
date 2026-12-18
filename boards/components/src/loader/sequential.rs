// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2024.

//! Component for creating a sequential process loader.
//!
//! `ProcessLoaderSequentialComponent` uses the standard Tock assumptions about
//! where processes are stored in flash and what RAM is allocated for process
//! use.

use core::mem::MaybeUninit;
use kernel::capabilities::{FlashPoolCapability, ProcessManagementCapability};
use kernel::component::Component;
use kernel::deferred_call::DeferredCallClient;
use kernel::platform::chip::Chip;
use kernel::process::ProcessLoadingAsync;
use kernel::process::ProcessStandardDebug;

#[macro_export]
macro_rules! process_loader_sequential_component_static {
    ($C:ty, $D:ty, $NUMPROCS:expr $(,)?) => {{
        let loader = kernel::static_buf!(kernel::process::SequentialProcessLoaderMachine<
            $C, $D
        >);
        let process_binary_array = kernel::static_buf!(
            [Option<kernel::process::ProcessBinary>; $NUMPROCS]
        );

        // The pool of unused flash needs one slot per maximal unused range:
        // one more than the number of tokens that can be out of the pool at
        // once (processes, plus the new app's flash and one write in
        // progress during dynamic loading).
        let flash_pool = kernel::static_buf!(
            [Option<kernel::process_flash::ProgrammableFlashToken>; $NUMPROCS + 3]
        );

       (loader, process_binary_array, flash_pool)
    }};
}

pub type ProcessLoaderSequentialComponentType<C, D> =
    kernel::process::SequentialProcessLoaderMachine<'static, C, D>;

pub struct ProcessLoaderSequentialComponent<
    C: Chip + 'static,
    D: ProcessStandardDebug + 'static,
    CAP: ProcessManagementCapability + FlashPoolCapability + 'static,
    const NUM_PROCS: usize,
    const NUM_POOL: usize,
> {
    checker: &'static kernel::process::ProcessCheckerMachine,
    kernel: &'static kernel::Kernel,
    chip: &'static C,
    fault_policy: &'static dyn kernel::process::ProcessFaultPolicy,
    appid_policy: &'static dyn kernel::process_checker::AppIdPolicy,
    storage_policy: &'static dyn kernel::process::ProcessStandardStoragePermissionsPolicy<C, D>,
    app_flash: kernel::process_flash::ReadOnlyFlashToken,
    app_memory: &'static mut [core::mem::MaybeUninit<u8>],
    proc_manage_cap: CAP,
}

impl<
    C: Chip,
    D: ProcessStandardDebug,
    CAP: ProcessManagementCapability + FlashPoolCapability + 'static,
    const NUM_PROCS: usize,
    const NUM_POOL: usize,
> ProcessLoaderSequentialComponent<C, D, CAP, NUM_PROCS, NUM_POOL>
{
    pub fn new(
        checker: &'static kernel::process::ProcessCheckerMachine,
        kernel: &'static kernel::Kernel,
        chip: &'static C,
        fault_policy: &'static dyn kernel::process::ProcessFaultPolicy,
        appid_policy: &'static dyn kernel::process_checker::AppIdPolicy,
        storage_policy: &'static dyn kernel::process::ProcessStandardStoragePermissionsPolicy<C, D>,
        app_flash: kernel::process_flash::ReadOnlyFlashToken,
        app_memory: &'static mut [core::mem::MaybeUninit<u8>],
        proc_manage_cap: CAP,
    ) -> Self {
        Self {
            checker,
            kernel,
            chip,
            fault_policy,
            appid_policy,
            storage_policy,
            app_flash,
            app_memory,
            proc_manage_cap,
        }
    }
}

impl<
    C: Chip,
    D: ProcessStandardDebug,
    CAP: ProcessManagementCapability + FlashPoolCapability + 'static,
    const NUM_PROCS: usize,
    const NUM_POOL: usize,
> Component for ProcessLoaderSequentialComponent<C, D, CAP, NUM_PROCS, NUM_POOL>
{
    type StaticInput = (
        &'static mut MaybeUninit<kernel::process::SequentialProcessLoaderMachine<'static, C, D>>,
        &'static mut MaybeUninit<[Option<kernel::process::ProcessBinary>; NUM_PROCS]>,
        &'static mut MaybeUninit<[Option<kernel::process_flash::ProgrammableFlashToken>; NUM_POOL]>,
    );

    type Output = &'static kernel::process::SequentialProcessLoaderMachine<'static, C, D>;

    fn finalize(self, s: Self::StaticInput) -> Self::Output {
        const ARRAY_REPEAT_VALUE: Option<kernel::process::ProcessBinary> = None;
        let process_binary_array = s.1.write([ARRAY_REPEAT_VALUE; NUM_PROCS]);

        let flash_pool = s.2.write([const { None }; NUM_POOL]);

        let loader =
            s.0.write(kernel::process::SequentialProcessLoaderMachine::new(
                self.checker,
                process_binary_array,
                self.kernel,
                self.chip,
                self.app_flash,
                flash_pool,
                self.app_memory,
                self.fault_policy,
                self.storage_policy,
                self.appid_policy,
                &self.proc_manage_cap,
                &self.proc_manage_cap,
            ));
        self.checker.set_client(loader);
        loader.register();
        loader.start();
        loader
    }
}
