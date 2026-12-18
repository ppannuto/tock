// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! Component for dynamic binary storage.
//!
//! This provides one component, SequentialBinaryStorageComponent, which provides
//! a system call interface to SequentialDynamicBinaryStorage.
//!
//!```rust, ignore
//! # use kernel::static_init;
//!
//! let dynamic_binary_storage = components::dyn_binary_storage::SequentialBinaryStorageComponent::new(
//!     board_kernel,
//!     &base_peripherals.nvmc,
//!     &loader,
//! )
//! .finalize(components::sequential_binary_storage_component_static!(
//!     nrf52840::nvmc::Nvmc,
//!     nrf52840::chip::NRF52<Nrf52840DefaultPeripherals>,
//!     kernel::process::ProcessStandardDebugFull,
//! ));
//! ```

use core::mem::MaybeUninit;
use kernel::component::Component;
use kernel::deferred_call::DeferredCallClient;
use kernel::dynamic_binary_storage::SequentialDynamicBinaryStorage;
use kernel::hil::token_flash::TokenFlash;
use kernel::platform::chip::Chip;
use kernel::process::ProcessStandardDebug;
use kernel::process::SequentialProcessLoaderMachine;

/// SCRATCH [flash-hil]: the flash driver type.
///
/// Dynamic binary storage writes through flash tokens,
/// so the flash driver itself is the storage type; there is no
/// `NonvolatileToPages` in between any more. (The name is kept so that
/// boards' type aliases did not have to change.)
pub type NVPages<F> = F;

// Setup static space for the objects.
#[macro_export]
macro_rules! sequential_binary_storage_component_static {
    ($F:ty, $C:ty, $D:ty $(,)?) => {{
        let pl = kernel::static_buf!(
            kernel::dynamic_binary_storage::SequentialDynamicBinaryStorage<
                'static,
                'static,
                $C,
                $D,
                $F,
            >
        );
        let buffer = kernel::static_buf!([u8; kernel::dynamic_binary_storage::BUF_LEN]);

        (pl, buffer)
    }};
}

pub struct SequentialBinaryStorageComponent<
    F: 'static + TokenFlash<'static>,
    C: Chip + 'static,
    D: ProcessStandardDebug + 'static,
> {
    board_kernel: &'static kernel::Kernel,
    nv_flash: &'static F,
    loader_driver: &'static SequentialProcessLoaderMachine<'static, C, D>,
}

impl<F: 'static + TokenFlash<'static>, C: 'static + Chip, D: 'static + ProcessStandardDebug>
    SequentialBinaryStorageComponent<F, C, D>
{
    pub fn new(
        board_kernel: &'static kernel::Kernel,
        nv_flash: &'static F,
        loader_driver: &'static SequentialProcessLoaderMachine<'static, C, D>,
    ) -> Self {
        Self {
            board_kernel,
            nv_flash,
            loader_driver,
        }
    }
}

impl<F: 'static + TokenFlash<'static>, C: 'static + Chip, D: 'static + ProcessStandardDebug>
    Component for SequentialBinaryStorageComponent<F, C, D>
{
    type StaticInput = (
        &'static mut MaybeUninit<SequentialDynamicBinaryStorage<'static, 'static, C, D, F>>,
        &'static mut MaybeUninit<[u8; kernel::dynamic_binary_storage::BUF_LEN]>,
    );
    type Output = &'static SequentialDynamicBinaryStorage<'static, 'static, C, D, F>;

    fn finalize(self, static_buffer: Self::StaticInput) -> Self::Output {
        let buffer = static_buffer
            .1
            .write([0; kernel::dynamic_binary_storage::BUF_LEN]);

        let dynamic_binary_storage = static_buffer.0.write(SequentialDynamicBinaryStorage::new(
            self.board_kernel,
            self.nv_flash,
            self.loader_driver,
            buffer,
        ));
        // The token for each write travels to the flash driver and comes
        // back in this callback.
        self.nv_flash.set_token_client(dynamic_binary_storage);
        self.loader_driver
            .set_runtime_client(dynamic_binary_storage);
        dynamic_binary_storage.register();
        dynamic_binary_storage
    }
}
