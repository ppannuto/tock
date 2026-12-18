// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! Non-Volatile Memory Controller
//!
//! Used in order read and write to internal flash.

use core::cell::Cell;
use core::ops::{Index, IndexMut};
use kernel::ErrorCode;
use kernel::deferred_call::{DeferredCall, DeferredCallClient};
use kernel::hil;
use kernel::hil::token_flash::{TokenFlash, TokenFlashClient};
use kernel::process_flash::{ProgrammableFlashToken, WritingFlashToken};
use kernel::utilities::StaticRef;
use kernel::utilities::cells::MapCell;
use kernel::utilities::cells::OptionalCell;
use kernel::utilities::cells::TakeCell;
use tock_registers_v0::interfaces::{Readable, Writeable};
use tock_registers_v0::registers::{ReadOnly, ReadWrite};
use tock_registers_v0::{register_bitfields, register_structs};

register_structs! {
    pub NvmcRegisters {
        /// Ready flag
        (0x000 => ready: ReadOnly<u32, Ready::Register>),
        (0x004 => _reserved0),
        /// Ready flag
        (0x014 => ready_next: ReadOnly<u32, Ready::Register>),
        (0x018 => _reserved1),
        /// Configuration register
        (0x104 => config: ReadWrite<u32, Configuration::Register>),
        /// Register for erasing a page in Code area
        (0x108 => erasepage: ReadWrite<u32, ErasePage::Register>),
        /// Register for erasing all non-volatile user memory
        (0x10C => eraseall: ReadWrite<u32, EraseAll::Register>),
        (0x110 => _reserved2),
        /// Register for erasing User Information Configuration Registers
        (0x114 => eraseuicr: ReadWrite<u32, EraseUicr::Register>),
        (0x118 => _reserved3),
        /// Configuration register
        (0x140 => icachecnf: ReadWrite<u32, CacheConfiguration::Register>),
        (0x144 => _reserved4),
        /// Configuration register
        (0x148 => ihit: ReadWrite<u32, CacheHit::Register>),
        /// Configuration register
        (0x14C => imiss: ReadWrite<u32, CacheMiss::Register>),
        (0x150 => @END),
    }
}

register_bitfields! [u32,
    /// Ready flag
    Ready [
        /// NVMC is ready or busy
        READY OFFSET(0) NUMBITS(1) [
            /// NVMC is busy (on-going write or erase operation)
            BUSY = 0,
            /// NVMC is ready
            READY = 1
        ]
    ],
    /// Configuration register
    Configuration [
        /// Program memory access mode. It is strongly recommended
        /// to only activate erase and write modes when they are actively
        /// used. Enabling write or erase will invalidate the cache and keep
        /// it invalidated.
        WEN OFFSET(0) NUMBITS(2) [
            /// Read only access
            Ren = 0,
            /// Write Enabled
            Wen = 1,
            /// Erase enabled
            Een = 2
        ]
    ],
    /// Register for erasing a page in Code area
    ErasePage [
        /// Register for starting erase of a page in Code area
        ERASEPAGE OFFSET(0) NUMBITS(32) []
    ],
    /// Register for erasing all non-volatile user memory
    EraseAll [
        /// Erase all non-volatile memory including UICR registers. Note
        /// that code erase has to be enabled by CONFIG.EEN before the
        /// UICR can be erased
        ERASEALL OFFSET(0) NUMBITS(1) [
            /// No operation
            NOOPERATION = 0,
            /// Start chip erase
            ERASE = 1
        ]
    ],
    /// Register for erasing User Information Configuration Registers
    EraseUicr [
        /// Register starting erase of all User Information Configuration Registers.
        /// Note that code erase has to be enabled by CONFIG.EEN before the UICR can be erased
        ERASEUICR OFFSET(0) NUMBITS(1) [
            /// No operation
            NOOPERATION = 0,
            /// Start erase of UICR
            ERASE = 1
        ]
    ],
    /// I-Code cache configuration register
    CacheConfiguration [
        /// Cache enabled
        CACHEEN OFFSET(0) NUMBITS(1) [
            /// Disable cache. Invalidates all cache entries
            DISABLED = 0,
            /// Enable cache
            ENABLED = 1
        ],
        /// Cache profiling enable
        CACHEPROFEN OFFSET(8) NUMBITS(1) [
            /// Disable cache profiling
            DISABLED = 0,
            /// Enable cache profiling
            ENABLED = 1
        ]
    ],
    /// I-Code cache hit counter
    CacheHit [
        /// Number of cache hits
        HITS OFFSET(0) NUMBITS(32) []
    ],
    /// I-Code cache miss counter
    CacheMiss [
        /// Number of cache misses
        MISSES OFFSET(0) NUMBITS(32) []
    ]
];

const PAGE_SIZE: usize = 4096;

/// This is a wrapper around a u8 array that is sized to a single page for the
/// nrf. Users of this module must pass an object of this type to use the
/// `hil::flash::Flash` interface.
///
/// An example looks like:
///
/// ```rust
/// # extern crate nrf52;
/// # use nrf52::nvmc::NrfPage;
/// # use kernel::static_init;
///
/// let pagebuffer = unsafe { static_init!(NrfPage, NrfPage::default()) };
/// ```
pub struct NrfPage(pub [u8; PAGE_SIZE]);

impl Default for NrfPage {
    fn default() -> Self {
        Self([0; PAGE_SIZE])
    }
}
impl NrfPage {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl Index<usize> for NrfPage {
    type Output = u8;

    fn index(&self, idx: usize) -> &u8 {
        &self.0[idx]
    }
}

impl IndexMut<usize> for NrfPage {
    fn index_mut(&mut self, idx: usize) -> &mut u8 {
        &mut self.0[idx]
    }
}

impl AsMut<[u8]> for NrfPage {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// FlashState is used to track the current state and command of the flash.
#[derive(Clone, Copy, PartialEq)]
pub enum FlashState {
    Ready,      // Flash is ready to complete a command.
    Read,       // Performing a read operation.
    Write,      // Performing a write operation.
    Erase,      // Performing an erase operation.
    TokenWrite, // SCRATCH [flash-hil]: a write through a flash token is done.
}

pub struct Nvmc {
    registers: StaticRef<NvmcRegisters>,
    client: OptionalCell<&'static dyn hil::flash::Client<Nvmc>>,
    buffer: TakeCell<'static, NrfPage>,
    state: Cell<FlashState>,
    deferred_call: DeferredCall,
    /// SCRATCH [flash-hil]: client of the token write path.
    token_client: OptionalCell<&'static dyn TokenFlashClient>,
    /// RAM copy of the page being rewritten by the token write path.
    token_page: TakeCell<'static, NrfPage>,
    /// A finished token write, waiting for its callback: the result, the
    /// token (already back from the `Writing` mode), the buffer and the
    /// length.
    token_done: MapCell<(
        Result<(), ErrorCode>,
        ProgrammableFlashToken,
        &'static mut [u8],
        usize,
    )>,
}

impl Nvmc {
    pub fn new(registers: StaticRef<NvmcRegisters>) -> Self {
        Self {
            registers,
            client: OptionalCell::empty(),
            buffer: TakeCell::empty(),
            state: Cell::new(FlashState::Ready),
            deferred_call: DeferredCall::new(),
            token_client: OptionalCell::empty(),
            token_page: TakeCell::empty(),
            token_done: MapCell::empty(),
        }
    }

    /// SCRATCH [flash-hil]: give the token write path the page of RAM it
    /// needs to rewrite partial pages. Without it, `write_token` fails.
    pub fn set_token_page_buffer(&self, page: &'static mut NrfPage) {
        self.token_page.replace(page);
    }

    /// Rewrite the pages of `writing`'s range that overlap
    /// `[offset, offset + data.len())`, so that this range holds `data` and
    /// the rest of those pages is unchanged. The caller has checked that
    /// those pages lie within the token's range.
    ///
    /// Every pointer comes from the token. The page address that goes into
    /// the ERASEPAGE register is only an address (`addr()`, no provenance
    /// needed): the controller, not Rust code, dereferences it.
    fn rewrite_pages(
        &self,
        writing: &WritingFlashToken,
        offset: usize,
        data: &[u8],
        page: &mut NrfPage,
    ) -> Result<(), ErrorCode> {
        let base = writing.as_mut_ptr().addr();
        let start = base + offset;
        let end = start + data.len();
        let mut page_addr = start - start % PAGE_SIZE;
        while page_addr < end {
            let page_offset = page_addr - base;
            // What the page holds now, through the token.
            writing
                .read_volatile_bytes(page_offset, &mut page.0)
                .or(Err(ErrorCode::FAIL))?;
            let blank = page.0.iter().all(|b| *b == 0xFF);

            // Overlay the part of `data` that falls into this page.
            let from = core::cmp::max(start, page_addr);
            let to = core::cmp::min(end, page_addr + PAGE_SIZE);
            page.0[from - page_addr..to - page_addr]
                .copy_from_slice(&data[from - start..to - start]);

            if !blank {
                self.registers.config.write(Configuration::WEN::Een);
                self.registers
                    .erasepage
                    .write(ErasePage::ERASEPAGE.val(page_addr as u32));
                while !self.registers.ready.is_set(Ready::READY) {}
            }

            self.registers.config.write(Configuration::WEN::Wen);
            for (i, word) in page.0.chunks_exact(4).enumerate() {
                let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                // A word of all ones is what the erase left there.
                if word != 0xFFFF_FFFF {
                    writing
                        .write_volatile_word(page_offset + i * 4, word)
                        .or(Err(ErrorCode::FAIL))?;
                    while !self.registers.ready.is_set(Ready::READY) {}
                }
            }
            page_addr += PAGE_SIZE;
        }
        Ok(())
    }

    /// Configure the NVMC to allow writes to flash.
    pub fn configure_writeable(&self) {
        self.registers.config.write(Configuration::WEN::Wen);
    }

    pub fn configure_eraseable(&self) {
        self.registers.config.write(Configuration::WEN::Een);
    }

    pub fn erase_uicr(&self) {
        self.registers.config.write(Configuration::WEN::Een);
        while !self.is_ready() {}
        self.registers
            .erasepage
            .write(ErasePage::ERASEPAGE.val(0x10001000));
        while !self.is_ready() {}
    }

    /// Check if there is an ongoing operation with the NVMC peripheral.
    pub fn is_ready(&self) -> bool {
        self.registers.ready.is_set(Ready::READY)
    }

    pub fn handle_interrupt(&self) {
        let state = self.state.get();
        self.state.set(FlashState::Ready);

        match state {
            FlashState::Read => {
                self.client.map(|client| {
                    self.buffer.take().map(|buffer| {
                        client.read_complete(buffer, Ok(()));
                    });
                });
            }
            FlashState::Write => {
                self.client.map(|client| {
                    self.buffer.take().map(|buffer| {
                        client.write_complete(buffer, Ok(()));
                    });
                });
            }
            FlashState::Erase => {
                self.client.map(|client| {
                    client.erase_complete(Ok(()));
                });
            }
            FlashState::TokenWrite => {
                if let Some((result, token, buffer, length)) = self.token_done.take() {
                    // With no client the token is dropped: its range is
                    // leaked, which is safe.
                    self.token_client.map(|client| {
                        client.write_token_done(result, token, buffer, length);
                    });
                }
            }
            _ => {}
        }
    }

    fn is_page_blank(&self, page_number: usize) -> bool {
        let address = (page_number * PAGE_SIZE) as *const u32;
        for i in 0..(PAGE_SIZE / 4) {
            if unsafe { core::ptr::read(address.add(i)) } != 0xFFFFFFFF {
                return false;
            }
        }
        true
    }

    fn erase_page_helper(&self, page_number: usize) {
        // Put the NVMC in erase mode.
        self.registers.config.write(Configuration::WEN::Een);

        // Tell the NVMC to erase the correct page by passing in the correct
        // address.
        self.registers
            .erasepage
            .write(ErasePage::ERASEPAGE.val((page_number * PAGE_SIZE) as u32));

        // Make sure that the NVMC is done. The CPU should be blocked while the
        // erase is happening, but it doesn't hurt to check too.
        while !self.registers.ready.is_set(Ready::READY) {}
    }

    fn read_range(
        &self,
        page_number: usize,
        buffer: &'static mut NrfPage,
    ) -> Result<(), (ErrorCode, &'static mut NrfPage)> {
        // Actually do a copy from flash into the buffer.
        let mut byte: *const u8 = (page_number * PAGE_SIZE) as *const u8;
        unsafe {
            for i in 0..buffer.len() {
                buffer[i] = *byte;
                byte = byte.add(1);
            }
        }

        // Hold on to the buffer for the callback.
        self.buffer.replace(buffer);

        // Mark the need for an interrupt so we can call the read done
        // callback.
        self.state.set(FlashState::Read);
        self.deferred_call.set();

        Ok(())
    }

    fn write_page(
        &self,
        page_number: usize,
        data: &'static mut NrfPage,
    ) -> Result<(), (ErrorCode, &'static mut NrfPage)> {
        // Need to erase the page if the page is not filled
        // with 0xFF.
        if !self.is_page_blank(page_number) {
            self.erase_page_helper(page_number);
        }

        // Put the NVMC in write mode.
        self.registers.config.write(Configuration::WEN::Wen);

        for i in (0..data.len()).step_by(4) {
            let word: u32 = (data[i + 0] as u32) << 0
                | (data[i + 1] as u32) << 8
                | (data[i + 2] as u32) << 16
                | (data[i + 3] as u32) << 24;

            let address = ((page_number * PAGE_SIZE) + i) as u32;
            let location = unsafe { &*(address as *const ReadWrite<u32>) };
            location.set(word);
            while !self.registers.ready.is_set(Ready::READY) {}
        }

        // Make sure that the NVMC is done. The CPU should be blocked while the
        // write is happening, but it doesn't hurt to check too.
        while !self.registers.ready.is_set(Ready::READY) {}

        // Save the buffer so we can return it with the callback.
        self.buffer.replace(data);

        // Mark the need for an interrupt so we can call the write done
        // callback.
        self.state.set(FlashState::Write);
        self.deferred_call.set();

        Ok(())
    }

    fn erase_page(&self, page_number: usize) -> Result<(), ErrorCode> {
        // Do the basic erase.
        if !self.is_page_blank(page_number) {
            self.erase_page_helper(page_number);
        }

        // Mark that we want to trigger a pseudo interrupt so that we can issue
        // the callback even though the NVMC is completely blocking.
        self.state.set(FlashState::Erase);
        self.deferred_call.set();

        Ok(())
    }
}

impl<C: hil::flash::Client<Self>> hil::flash::HasClient<'static, C> for Nvmc {
    fn set_client(&self, client: &'static C) {
        self.client.set(client);
    }
}

impl hil::flash::Flash for Nvmc {
    type Page = NrfPage;

    fn read_page(
        &self,
        page_number: usize,
        buf: &'static mut Self::Page,
    ) -> Result<(), (ErrorCode, &'static mut Self::Page)> {
        self.read_range(page_number, buf)
    }

    fn write_page(
        &self,
        page_number: usize,
        buf: &'static mut Self::Page,
    ) -> Result<(), (ErrorCode, &'static mut Self::Page)> {
        self.write_page(page_number, buf)
    }

    fn erase_page(&self, page_number: usize) -> Result<(), ErrorCode> {
        self.erase_page(page_number)
    }
}

/// SCRATCH [flash-hil]: the token write path.
impl TokenFlash<'static> for Nvmc {
    fn set_token_client(&self, client: &'static dyn TokenFlashClient) {
        self.token_client.set(client);
    }

    fn write_granularity(&self) -> usize {
        PAGE_SIZE
    }

    fn write_token(
        &self,
        token: ProgrammableFlashToken,
        offset: usize,
        buffer: &'static mut [u8],
        length: usize,
    ) -> Result<(), (ErrorCode, ProgrammableFlashToken, &'static mut [u8])> {
        // The by-page HIL shares the state and the deferred call.
        if self.state.get() != FlashState::Ready {
            return Err((ErrorCode::BUSY, token, buffer));
        }
        // The write must be within the token's range, and so must every
        // page it touches: those are erased as a whole.
        let valid = length > 0
            && length <= buffer.len()
            && offset
                .checked_add(length)
                .is_some_and(|end| end <= token.len())
            && {
                let start = token.addr() + offset;
                let end = start + length;
                start - start % PAGE_SIZE >= token.addr()
                    && end.next_multiple_of(PAGE_SIZE) <= token.end_addr()
            };
        if !valid {
            return Err((ErrorCode::INVAL, token, buffer));
        }
        let Some(page) = self.token_page.take() else {
            return Err((ErrorCode::RESERVE, token, buffer));
        };

        // SAFETY: This crate only runs on Cortex-M4F cores.
        let fence = unsafe { cortexm4f::dma_fence::CortexMDmaFence::new() };
        let writing = token.start_write(fence);
        let result = self.rewrite_pages(&writing, offset, &buffer[..length], page);
        // Back to read-only, so that a stray bus write cannot program flash.
        self.registers.config.write(Configuration::WEN::Ren);
        // SAFETY: The NVMC halts the CPU while it erases or programs, and
        // `rewrite_pages` saw READY (an MMIO read) after every operation it
        // started, so the controller is idle and stays idle: it only acts on
        // a write to ERASEPAGE or (in write mode, now off) to flash itself,
        // and `rewrite_pages` kept no pointer from the token. The fence is
        // the Cortex-M one; the "writer" here is this very CPU's bus writes
        // plus the controller, which that fence orders correctly.
        let token = unsafe { writing.finish_write(fence) };
        self.token_page.replace(page);

        // Call back from a deferred call, as for the by-page HIL.
        self.token_done.put((result, token, buffer, length));
        self.state.set(FlashState::TokenWrite);
        self.deferred_call.set();
        Ok(())
    }
}

impl DeferredCallClient for Nvmc {
    fn handle_deferred_call(&self) {
        self.handle_interrupt();
    }

    fn register(&'static self) {
        self.deferred_call.register(self);
    }
}
