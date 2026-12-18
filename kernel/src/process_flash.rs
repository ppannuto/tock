// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Ownership tokens for ranges of flash.
//!
//! A board claims its application flash once, typically with
//! [`claim_linker_region!`](crate::utilities::helpers::claim_linker_region),
//! and creates a single [`ReadOnlyFlashToken`] covering all of it. The kernel
//! splits that token into disjoint ranges and moves each one to its owner:
//! first a process binary in the loader, then the live process created from it.
//!
//! A token is the only way to access the flash memory it covers, and it is not
//! `Copy`. Every token keeps a pointer to the root of the claimed region, and
//! derives its own pointers from that root, so tokens can be split and merged
//! again without narrowing their provenance.
//!
//! A token lends its bytes through [`FlashToken::with_bytes`], only for the
//! duration of a closure, never as a returned reference, so its owner can
//! later move the token elsewhere.
//!
//! Flash that no process binary or process owns is held in a [`FlashBank`],
//! as a pool of programmable tokens. Every byte of a claimed region is owned
//! by exactly one token, and every token is held by exactly one of: the
//! loader's boot-time scan cursor, a process binary, a process, a credential
//! checker (transiently), the pool, or a writer.
//!
//! A `FlashToken<M>` has one of three modes, exposed as aliases:
//!
//! - [`ReadOnlyFlashToken`]: may only be borrowed.
//! - [`ProgrammableFlashToken`]: may also be moved to a *writer*, meaning
//!   anything that modifies the flash through a pointer from the token, such
//!   as a flash controller and its driver.
//! - [`WritingFlashToken`]: held by a writer while a write is in progress. It
//!   is the only mode that gives out a pointer for writing, and the only one
//!   that cannot be borrowed.
//!
//! A write follows the same pattern as a DMA buffer
//! ([`DmaSliceMut`](crate::utilities::dma_slice::DmaSliceMut)). The writer
//! calls [`FlashToken::start_write`], which issues a release fence and returns
//! a `WritingFlashToken`. Once the write is complete, it calls the `unsafe`
//! [`FlashToken::finish_write`], which issues an acquire fence and returns the
//! `ProgrammableFlashToken`.
//!
//! Possession of a token and its mode provide two separate guarantees:
//!
//! - Possession provides soundness: no Rust code can borrow memory while it is
//!   being written, because the writer holds the only token for it, in a mode
//!   that cannot be borrowed.
//! - The mode provides authority: whether the owner may cause the flash to be
//!   rewritten at all. For example, a credential checker given a read-only
//!   token can borrow the flash but cannot cause it to be rewritten.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::NonNull;

use crate::capabilities::FlashPoolCapability;
use crate::platform::dma_fence::DmaFence;
use crate::utilities::cells::MapCell;

/// The modes of a [`FlashToken`]. The types are public, so they may appear in
/// the public aliases, but this module is private, so code outside the kernel
/// can name a mode only through those aliases.
mod mode {
    /// The mode of a token whose owner may only borrow its range.
    pub enum ReadOnly {}

    /// The mode of a token whose owner may also move it to a writer.
    pub enum Programmable {}

    /// The mode of a token that a writer holds while a write is in progress.
    pub enum Writing {}

    /// The modes whose tokens may be borrowed.
    pub trait Borrowable {}
    impl Borrowable for ReadOnly {}
    impl Borrowable for Programmable {}
}
use mode::{Borrowable, Programmable, ReadOnly, Writing};

/// A token for a range of a claimed flash region, in mode `M`.
///
/// Tokens own disjoint ranges and are not `Copy`. `M` is `ReadOnly`,
/// `Programmable`, or `Writing`.
pub struct FlashToken<M> {
    // Every token's range lies within the claimed region, and no two tokens
    // own the same byte. Every struct literal in
    // this module must uphold this; `with_bytes` relies on it.
    /// The start of the claimed region, with provenance for all of it.
    root: NonNull<UnsafeCell<u8>>,
    /// The offset of this token's range from `root`.
    start: usize,
    /// The length of this token's range in bytes.
    len: usize,
    _mode: PhantomData<M>,
}

/// A token for a range of flash that its owner may only borrow.
pub type ReadOnlyFlashToken = FlashToken<ReadOnly>;

/// A token for a range of flash that its owner may borrow, or move to a writer.
pub type ProgrammableFlashToken = FlashToken<Programmable>;

/// A token for a range of flash that a writer is writing.
///
/// Dropping it leaks the range, which is safe even if a write is still in
/// progress.
pub type WritingFlashToken = FlashToken<Writing>;

impl<M> FlashToken<M> {
    /// Return a pointer to the start of the token's range.
    pub fn as_ptr(&self) -> *const u8 {
        // `start` is within the claimed region, so this stays in bounds.
        // `wrapping_add` avoids an `unsafe` `add`.
        self.root
            .as_ptr()
            .wrapping_add(self.start)
            .cast_const()
            .cast()
    }

    /// Return the address of the start of the token's range.
    pub fn addr(&self) -> usize {
        self.as_ptr().addr()
    }

    /// Return the address one past the end of the token's range.
    pub fn end_addr(&self) -> usize {
        self.addr() + self.len
    }

    /// Return the length of the token's range in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Return whether the token's range is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Split the token into `[0, mid)` and `[mid, len)` of its range.
    ///
    /// Returns the token unchanged if `mid` is greater than its length.
    pub fn split_at(self, mid: usize) -> Result<(Self, Self), Self> {
        if mid > self.len {
            return Err(self);
        }
        // The two halves partition this token's range, which is consumed.
        Ok((
            FlashToken { len: mid, ..self },
            FlashToken {
                start: self.start + mid,
                len: self.len - mid,
                ..self
            },
        ))
    }

    /// Merge the token with `other`, which must start where this one ends.
    ///
    /// Returns both tokens unchanged if they are not from the same claimed
    /// region, or are not adjacent.
    pub fn merge(self, other: Self) -> Result<Self, (Self, Self)> {
        // Once the roots match, both ranges lie within the same claimed
        // region, so this does not overflow. The merged range is exactly the
        // union of the two consumed tokens' ranges.
        if self.root != other.root || self.start + self.len != other.start {
            return Err((self, other));
        }
        Ok(FlashToken {
            len: self.len + other.len,
            ..self
        })
    }
}

impl<M> FlashToken<M> {
    /// Split `[0, mid)` off the front of the token's range, in place: the
    /// token keeps `[mid, len)` and the front is returned, to be moved
    /// elsewhere and later given back with `merge_front`.
    ///
    /// Returns `None`, and leaves the token unchanged, if `mid` is greater
    /// than its length.
    pub fn split_off_front(&mut self, mid: usize) -> Option<Self> {
        if mid > self.len {
            return None;
        }
        // The two tokens partition this token's previous range.
        let front = FlashToken {
            root: self.root,
            start: self.start,
            len: mid,
            _mode: PhantomData,
        };
        self.start += mid;
        self.len -= mid;
        Some(front)
    }

    /// Merge `front`, which must end where this token starts, back into this
    /// token. Returns `front` unchanged if it is not from the same claimed
    /// region, or is not adjacent.
    pub fn merge_front(&mut self, front: Self) -> Result<(), Self> {
        if self.root != front.root || front.start + front.len != self.start {
            return Err(front);
        }
        // The new range is the union of the two tokens' ranges, and `front`
        // is consumed.
        self.start = front.start;
        self.len += front.len;
        Ok(())
    }
}

impl<M: Borrowable> FlashToken<M> {
    /// Lend the token's range to `f`, as a shared slice.
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        // SAFETY:
        // - The pointer is non-null (`root` is `NonNull`), aligned (`u8`), and
        //   derived from the root, so it has provenance for the token's range,
        //   which lies within the claimed region.
        // - The claimed region is initialized (see `new`, and
        //   `from_static_slice`'s `&[u8]`).
        // - The range lies within the claimed region, which is itself a valid
        //   slice, so its length is at most `isize::MAX`.
        // - Nothing writes the range while the slice lives: this token is the
        //   only one for it, it is not a `WritingFlashToken`, and the borrow
        //   of `self` keeps it from being converted into one.
        f(unsafe { core::slice::from_raw_parts(self.as_ptr(), self.len) })
    }
}

impl<M: Borrowable> FlashToken<M> {
    /// SCRATCH [allow-ro-enter]: Lend the token's range to `f` as a
    /// read-only process slice (cells), without going through a `&[u8]`.
    ///
    /// The pointer comes straight from the token's root, which for a claimed
    /// region is a pointer to `UnsafeCell`s, so creating cell references
    /// from it is fine under Stacked Borrows too.
    pub(crate) fn with_process_slice<R>(
        &self,
        f: impl FnOnce(&crate::processbuffer::ReadableProcessSlice) -> R,
    ) -> R {
        // SAFETY: As for `with_bytes`: the range is initialized, in bounds
        // of the claimed region the root pointer has provenance for, and
        // nothing writes it while `self` is borrowed (a `ReadableProcessSlice`
        // offers no way to write). Other shared borrows of the same bytes
        // (`with_bytes`) may coexist with it. A zero length is handled by
        // the callee.
        f(unsafe {
            crate::processbuffer::raw_processbuf_to_roprocessslice(self.as_ptr(), self.len)
        })
    }
}

/// SCRATCH [ctx-switch-borrow]: Lend the ranges of two adjacent tokens of
/// the same claimed region to `f` as ONE slice, `a`'s range first.
///
/// Returns `None`, without calling `f`, if `b` does not start where `a`
/// ends or the tokens are from different regions.
pub(crate) fn with_joined_bytes<A: Borrowable, B: Borrowable, R>(
    a: &FlashToken<A>,
    b: &FlashToken<B>,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    if a.root != b.root || a.start + a.len != b.start {
        return None;
    }
    // SAFETY: As for `with_bytes`, for both tokens at once: the two ranges
    // are adjacent parts of one claimed region, `a.as_ptr()` has provenance
    // for the whole region, and both tokens are borrowed (and borrowable)
    // for as long as the slice lives, so nothing writes either range.
    Some(f(unsafe {
        core::slice::from_raw_parts(a.as_ptr(), a.len + b.len)
    }))
}

/// SCRATCH [ctx-switch-borrow] [allow-ro-enter]: Where an owner keeps a
/// token that others may take away and bring back.
///
/// Unlike `MapCell`, lending is shared and nests (`with` inside `with`), and
/// `take`/`put` fail, instead of panicking, while the token is lent.
pub(crate) struct FlashTokenCell<M> {
    token: core::cell::RefCell<Option<FlashToken<M>>>,
}

pub(crate) type ReadOnlyFlashTokenCell = FlashTokenCell<ReadOnly>;
pub(crate) type ProgrammableFlashTokenCell = FlashTokenCell<Programmable>;

impl<M> FlashTokenCell<M> {
    pub(crate) fn new(token: FlashToken<M>) -> Self {
        Self {
            token: core::cell::RefCell::new(Some(token)),
        }
    }

    /// Whether the token is here (lent or not).
    pub(crate) fn is_some(&self) -> bool {
        // A mutable borrow never outlives `take`/`put`, so this cannot fail.
        self.token.try_borrow().is_ok_and(|slot| slot.is_some())
    }

    /// Take the token away. Fails if it is not here, or is lent right now.
    pub(crate) fn take(&self) -> Option<FlashToken<M>> {
        self.token.try_borrow_mut().ok()?.take()
    }

    /// Bring a token back. Fails if there already is one.
    pub(crate) fn put(&self, token: FlashToken<M>) -> Result<(), FlashToken<M>> {
        match self.token.try_borrow_mut() {
            Ok(mut slot) if slot.is_none() => {
                *slot = Some(token);
                Ok(())
            }
            _ => Err(token),
        }
    }

    /// Lend the token to `f`, or `None` if it is away. The token cannot be
    /// taken until `f` returns.
    pub(crate) fn with<R>(&self, f: impl FnOnce(Option<&FlashToken<M>>) -> R) -> R {
        match self.token.try_borrow() {
            Ok(slot) => f(slot.as_ref()),
            Err(_) => f(None),
        }
    }
}

/// SCRATCH [allow-ro-enter]: Lend `[addr, addr + len)` to `f` as a
/// read-only process slice, through the token in `cell`. `Away` if the
/// token is not there, or does not cover the range.
pub(crate) fn lend_flash_buffer(
    cell: &ProgrammableFlashTokenCell,
    addr: usize,
    len: usize,
    f: &mut dyn FnMut(&crate::processbuffer::ReadableProcessSlice),
) -> crate::process::FlashBufferLend {
    use crate::process::FlashBufferLend;
    cell.with(|token| {
        let Some(token) = token else {
            return FlashBufferLend::Away;
        };
        let range = addr
            .checked_sub(token.addr())
            .and_then(|offset| Some(offset..offset.checked_add(len)?));
        token.with_process_slice(|flash| match range.and_then(|r| flash.get(r)) {
            Some(buffer) => {
                f(buffer);
                FlashBufferLend::Lent
            }
            None => FlashBufferLend::Away,
        })
    })
}

impl FlashToken<ReadOnly> {
    /// Create a token for all of a claimed region of flash.
    ///
    /// # Safety
    ///
    /// - Every byte of `cells` is initialized, for example because it was
    ///   erased or programmed before the kernel started.
    /// - This is the only token created from `cells`, and nothing accesses
    ///   `cells` except through this token and tokens derived from it (split,
    ///   merged, or converted).
    pub unsafe fn new(cells: &'static [UnsafeCell<MaybeUninit<u8>>]) -> Self {
        Self {
            root: NonNull::from(cells).cast(),
            start: 0,
            len: cells.len(),
            _mode: PhantomData,
        }
    }

    /// Convert the token into one that may be moved to a writer.
    ///
    /// This grants the authority to have the range rewritten, so it needs
    /// the same capability as creating the pool of unused flash.
    pub fn into_programmable(self, _cap: &dyn FlashPoolCapability) -> ProgrammableFlashToken {
        self.into_programmable_internal()
    }

    /// As `into_programmable`, for the kernel itself.
    pub(crate) fn into_programmable_internal(self) -> ProgrammableFlashToken {
        FlashToken {
            root: self.root,
            start: self.start,
            len: self.len,
            _mode: PhantomData,
        }
    }

    /// Create a token for flash given as a shared slice.
    ///
    /// TODO(scratch): only used by the legacy
    /// [`load_processes`](crate::process::load_processes) shim; delete with
    /// it once every board calls `load_processes_from_token`. See
    /// SCRATCH_NOTES.md, "from_static_slice survey", for the boards where
    /// that is not mechanical.
    ///
    /// # Safety
    ///
    /// Nothing may write `bytes` through the returned token or any token
    /// derived from it, including through `into_programmable`. The token's
    /// provenance comes from a shared `&[u8]`, not from cells, so any such
    /// write would be undefined behavior.
    pub(crate) unsafe fn from_static_slice(bytes: &'static [u8]) -> Self {
        Self {
            root: NonNull::from(bytes).cast(),
            start: 0,
            len: bytes.len(),
            _mode: PhantomData,
        }
    }
}

impl FlashToken<Programmable> {
    /// Start a write to the token's range.
    ///
    /// Call this immediately before starting the write. `fence` makes prior Rust
    /// writes to the range visible to the writer. The writer must access the
    /// range through [`as_mut_ptr`](FlashToken::as_mut_ptr), which carries the
    /// provenance it needs.
    pub fn start_write(self, fence: impl DmaFence) -> WritingFlashToken {
        fence.release::<u8>(core::ptr::slice_from_raw_parts_mut(
            self.as_ptr().cast_mut(),
            self.len,
        ));
        FlashToken {
            root: self.root,
            start: self.start,
            len: self.len,
            _mode: PhantomData,
        }
    }

    /// Give up the right to move the token to a writer.
    pub fn into_read_only(self) -> ReadOnlyFlashToken {
        FlashToken {
            root: self.root,
            start: self.start,
            len: self.len,
            _mode: PhantomData,
        }
    }
}

impl FlashToken<Writing> {
    /// Return a pointer through which the writer may write the token's range.
    ///
    /// The pointer is valid for writes until [`finish_write`](Self::finish_write).
    pub fn as_mut_ptr(&self) -> *mut u8 {
        // `start` is within the claimed region, so this stays in bounds.
        // `wrapping_add` avoids an `unsafe` `add`.
        self.root.as_ptr().wrapping_add(self.start).cast()
    }

    /// SCRATCH [flash-hil]: Write `data` to `[offset, offset + data.len())`
    /// of the token's range, one byte at a time, with volatile writes. For
    /// writers whose flash is plain memory.
    ///
    /// Fails, writing nothing, if that is not within the token's range.
    pub fn write_volatile_bytes(&self, offset: usize, data: &[u8]) -> Result<(), ()> {
        let end = offset.checked_add(data.len()).ok_or(())?;
        if end > self.len {
            return Err(());
        }
        let base = self.as_mut_ptr();
        for (i, byte) in data.iter().enumerate() {
            // SAFETY: `offset + i` is within the token's range (checked
            // above), which lies within the claimed region `base` has
            // provenance for. The region is made of `UnsafeCell`s, so it may
            // be written through a pointer derived from a shared reference.
            // No reference to these bytes exists: this is the only token for
            // them, and a `Writing` token cannot be borrowed. `data` is a
            // live reference, so it cannot be part of this range either.
            unsafe { base.add(offset + i).write_volatile(*byte) };
        }
        Ok(())
    }

    /// SCRATCH [flash-hil]: Write one little-endian 32-bit word at `offset`
    /// of the token's range with a single volatile write, as memory-mapped
    /// flash controllers that program a word per bus write need.
    ///
    /// Fails, writing nothing, if the word is not within the token's range
    /// or its address is not a multiple of 4.
    pub fn write_volatile_word(&self, offset: usize, word: u32) -> Result<(), ()> {
        let end = offset.checked_add(4).ok_or(())?;
        let ptr = self.as_mut_ptr().wrapping_add(offset).cast::<u32>();
        if end > self.len || !ptr.is_aligned() {
            return Err(());
        }
        // SAFETY: As for `write_volatile_bytes`; the four bytes are within
        // the token's range and `ptr` is aligned for a `u32`.
        unsafe { ptr.write_volatile(word) };
        Ok(())
    }

    /// SCRATCH [flash-hil]: Read `[offset, offset + out.len())` of the
    /// token's range into `out`, for a writer that must preserve what it
    /// is about to erase.
    ///
    /// Fails if that is not within the token's range.
    pub fn read_volatile_bytes(&self, offset: usize, out: &mut [u8]) -> Result<(), ()> {
        let end = offset.checked_add(out.len()).ok_or(())?;
        if end > self.len {
            return Err(());
        }
        let base = self.as_mut_ptr().cast_const();
        for (i, byte) in out.iter_mut().enumerate() {
            // SAFETY: In bounds as for `write_volatile_bytes`, and the
            // claimed region is initialized (see `new`).
            *byte = unsafe { base.add(offset + i).read_volatile() };
        }
        Ok(())
    }

    /// Finish a write: acquire the token's range back from the writer.
    ///
    /// `fence` ensures that Rust observes everything the writer wrote, as for
    /// [`DmaSliceMut::take`](crate::utilities::dma_slice::DmaSliceMut::take).
    ///
    /// # Safety
    ///
    /// - The write is complete, as observed through an explicit memory or MMIO
    ///   read, and nothing, including the hardware, will write through a pointer
    ///   from [`as_mut_ptr`](Self::as_mut_ptr) again.
    /// - The fences passed here and to [`start_write`](FlashToken::start_write)
    ///   are valid for this writer, as they would be for a DMA peripheral that
    ///   writes the range.
    pub unsafe fn finish_write(self, fence: impl DmaFence) -> ProgrammableFlashToken {
        fence.acquire::<u8>(core::ptr::slice_from_raw_parts_mut(
            self.as_mut_ptr(),
            self.len,
        ));
        FlashToken {
            root: self.root,
            start: self.start,
            len: self.len,
            _mode: PhantomData,
        }
    }
}

/// The kernel's own [`FlashPoolCapability`], for kernel code that moves flash
/// between processes and the pool.
pub(crate) struct KernelFlashPoolCapability;

// SAFETY: Only the kernel crate, which is trusted, can name this type.
unsafe impl FlashPoolCapability for KernelFlashPoolCapability {}

/// Put `token` into the pool `slots`, merging it with the ranges adjacent to
/// it. Returns the token if the pool is full.
fn pool_insert(
    slots: &mut [Option<ProgrammableFlashToken>],
    token: ProgrammableFlashToken,
) -> Result<(), ProgrammableFlashToken> {
    if token.is_empty() {
        // Owns no bytes, so nothing is lost.
        return Ok(());
    }
    let mut token = token;
    // The range that ends where this one starts.
    for slot in slots.iter_mut() {
        if slot
            .as_ref()
            .is_some_and(|t| t.root == token.root && t.start + t.len == token.start)
        {
            if let Some(prev) = slot.take() {
                token = match prev.merge(token) {
                    Ok(merged) => merged,
                    Err((prev, token)) => {
                        *slot = Some(prev);
                        token
                    }
                };
            }
            break;
        }
    }
    // The range that starts where this one ends.
    for slot in slots.iter_mut() {
        if slot
            .as_ref()
            .is_some_and(|t| t.root == token.root && token.start + token.len == t.start)
        {
            if let Some(next) = slot.take() {
                token = match token.merge(next) {
                    Ok(merged) => merged,
                    Err((token, next)) => {
                        *slot = Some(next);
                        token
                    }
                };
            }
            break;
        }
    }
    match slots.iter_mut().find(|slot| slot.is_none()) {
        Some(slot) => {
            *slot = Some(token);
            Ok(())
        }
        None => Err(token),
    }
}

/// Take the token for exactly `[addr, addr + len)` out of the pool `slots`.
///
/// The range must lie within one range of the pool; what is left of that
/// range stays in the pool. Returns `None`, and leaves the pool unchanged, if
/// the range is not in the pool, or if splitting it needs a slot and the pool
/// is full.
fn pool_take(
    slots: &mut [Option<ProgrammableFlashToken>],
    addr: usize,
    len: usize,
) -> Option<ProgrammableFlashToken> {
    if len == 0 {
        return None;
    }
    let end = addr.checked_add(len)?;
    let index = slots.iter().position(|slot| {
        slot.as_ref()
            .is_some_and(|t| t.addr() <= addr && end <= t.end_addr())
    })?;
    let (front_len, back_len) = {
        let t = slots[index].as_ref()?;
        (addr - t.addr(), t.end_addr() - end)
    };
    if front_len > 0 && back_len > 0 && !slots.iter().any(|slot| slot.is_none()) {
        return None;
    }
    let token = slots[index].take()?;
    // Neither split can fail, given the checks above. If one does, put back
    // what we have.
    let (front, rest) = match token.split_at(front_len) {
        Ok(parts) => parts,
        Err(token) => {
            slots[index] = Some(token);
            return None;
        }
    };
    let (mid, back) = match rest.split_at(len) {
        Ok(parts) => parts,
        Err(rest) => {
            slots[index] = front.merge(rest).ok();
            return None;
        }
    };
    if !front.is_empty() {
        slots[index] = Some(front);
    }
    if !back.is_empty() {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(back);
        }
    }
    Some(mid)
}

/// The unused flash of one claimed region ("bank") of application flash.
///
/// The bank owns, as a pool of programmable tokens, all flash of the region
/// that is not owned by a process binary, a process, or a writer. Adjacent
/// ranges in the pool are merged, so the pool needs one slot per maximal
/// unused range: at most one more than the number of tokens that are out of
/// the pool.
///
/// The bank also remembers the bounds of the whole region, as plain
/// addresses.
pub struct FlashBank<'a> {
    /// The root of the claimed region. Only compared, never dereferenced.
    root: NonNull<UnsafeCell<u8>>,
    /// The address of the start of the bank.
    start: usize,
    /// The length of the bank in bytes.
    len: usize,
    pool: MapCell<&'a mut [Option<ProgrammableFlashToken>]>,
}

impl<'a> FlashBank<'a> {
    /// Create an empty pool for the claimed region that `region` covers.
    ///
    /// `region` itself is not moved into the pool: at boot, the loader walks
    /// it, and puts everything that is not a process binary into the pool.
    ///
    /// The pool hands out programmable tokens, so creating it needs a
    /// capability.
    pub fn new(
        region: &ReadOnlyFlashToken,
        slots: &'a mut [Option<ProgrammableFlashToken>],
        _cap: &dyn FlashPoolCapability,
    ) -> Self {
        for slot in slots.iter_mut() {
            *slot = None;
        }
        Self {
            root: region.root,
            start: region.addr(),
            len: region.len(),
            pool: MapCell::new(slots),
        }
    }

    /// The address of the start of the bank.
    pub fn start_addr(&self) -> usize {
        self.start
    }

    /// The address one past the end of the bank.
    pub fn end_addr(&self) -> usize {
        self.start + self.len
    }

    /// Put a range of unused flash into the pool.
    ///
    /// Returns the token if it is from another claimed region, or if the
    /// pool is full.
    pub(crate) fn insert(
        &self,
        token: ProgrammableFlashToken,
    ) -> Result<(), ProgrammableFlashToken> {
        if token.root != self.root {
            return Err(token);
        }
        let mut token = Some(token);
        self.pool.map(|slots| {
            if let Some(t) = token.take() {
                token = pool_insert(slots, t).err();
            }
        });
        match token {
            None => Ok(()),
            Some(token) => Err(token),
        }
    }

    /// Take the token for exactly `[addr, addr + len)` out of the pool. See
    /// `pool_take`.
    pub(crate) fn take(&self, addr: usize, len: usize) -> Option<ProgrammableFlashToken> {
        self.pool.and_then(|slots| pool_take(slots, addr, len))
    }

    /// Lend `[addr, addr + len)` to `f`, if one range of the pool covers it.
    pub(crate) fn with_bytes_at<R>(
        &self,
        addr: usize,
        len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        let end = addr.checked_add(len)?;
        self.pool.and_then(|slots| {
            let token = slots
                .iter()
                .flatten()
                .find(|t| t.addr() <= addr && end <= t.end_addr())?;
            let offset = addr - token.addr();
            token.with_bytes(|bytes| bytes.get(offset..offset + len).map(f))
        })
    }

    /// Lend each range of the pool to `f`, with its address. The order is
    /// arbitrary.
    pub(crate) fn for_each_range(&self, mut f: impl FnMut(usize, &[u8])) {
        self.pool.map(|slots| {
            for token in slots.iter().flatten() {
                token.with_bytes(|bytes| f(token.addr(), bytes));
            }
        });
    }
}

#[cfg(test)]
mod miri_tests {
    extern crate std;

    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    const LEN: usize = 8;

    /// Stand-in for a claimed flash region, where byte `i` contains `i`.
    struct Flash([UnsafeCell<MaybeUninit<u8>>; LEN]);

    // SAFETY: A Rust `static` must be `Sync`, unlike the foreign static it
    // stands in for. Each `Flash` is accessed by one test, from one thread.
    unsafe impl Sync for Flash {}

    impl Flash {
        const fn new() -> Self {
            let mut cells = [const { UnsafeCell::new(MaybeUninit::new(0)) }; LEN];
            let mut i = 0;
            while i < LEN {
                cells[i] = UnsafeCell::new(MaybeUninit::new(i as u8));
                i += 1;
            }
            Flash(cells)
        }
    }

    /// Create a token for a new region, separate from every other use of this
    /// macro.
    macro_rules! new_region {
        () => {{
            static FLASH: Flash = Flash::new();
            // SAFETY: Every byte is initialized, and `FLASH` is only
            // accessible here, so it is accessed only through this token.
            unsafe { ReadOnlyFlashToken::new(&FLASH.0) }
        }};
    }

    /// A fence that counts its calls, and checks that they are for `range`.
    #[derive(Debug, Clone, Copy)]
    struct TestFence<'a> {
        range: (usize, usize),
        releases: &'a AtomicUsize,
        acquires: &'a AtomicUsize,
    }

    // SAFETY: The simulated flash controller is ordinary code on the same
    // thread, using a pointer from the token, so release and acquire hold
    // without any synchronization. `TestFence` is private to these tests, so it
    // is never used with real hardware.
    unsafe impl DmaFence for TestFence<'_> {
        fn release<T>(self, buf: *mut [T]) {
            assert_eq!((buf.cast::<T>().addr(), buf.len()), self.range);
            self.releases.fetch_add(1, Ordering::Relaxed);
        }

        fn acquire<T>(self, buf: *mut [T]) {
            assert_eq!((buf.cast::<T>().addr(), buf.len()), self.range);
            self.acquires.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Write `value` to byte `offset` of the token's range, as a flash
    /// controller would, and check that both fences are issued.
    fn write(token: ProgrammableFlashToken, offset: usize, value: u8) -> ProgrammableFlashToken {
        let (releases, acquires) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let fence = TestFence {
            range: (token.as_ptr().addr(), token.len()),
            releases: &releases,
            acquires: &acquires,
        };

        let writing = token.start_write(fence);
        assert_eq!(releases.load(Ordering::Relaxed), 1);
        assert_eq!(acquires.load(Ordering::Relaxed), 0);

        assert!(offset < writing.len());
        // SAFETY: `offset` is within the range, which only `writing` covers.
        unsafe { writing.as_mut_ptr().add(offset).write_volatile(value) };

        // SAFETY: The write above is complete, and its pointer is gone. Both
        // fences are valid for this simulated controller (see `TestFence`).
        let token = unsafe { writing.finish_write(fence) };
        assert_eq!(releases.load(Ordering::Relaxed), 1);
        assert_eq!(acquires.load(Ordering::Relaxed), 1);
        token
    }

    #[test]
    fn token_cell_lends_shared_and_refuses_take_while_lent() {
        let (header, app) = new_region!().split_at(3).ok().unwrap();
        let cell = ProgrammableFlashTokenCell::new(app.into_programmable_internal());
        assert!(cell.is_some());

        // Lending nests; the token cannot be taken or replaced meanwhile.
        cell.with(|outer| {
            let outer = outer.unwrap();
            cell.with(|inner| {
                let inner = inner.unwrap();
                outer.with_bytes(|a| inner.with_bytes(|b| assert_eq!(a, b)));
            });
            assert!(cell.is_some());
            assert!(cell.take().is_none());
        });

        // Away: `with` says so, and only the first `put` is accepted.
        let token = cell.take().unwrap();
        assert!(!cell.is_some());
        cell.with(|t| assert!(t.is_none()));
        assert!(cell.take().is_none());
        assert!(cell.put(token).is_ok());
        assert!(cell.put(header.into_programmable_internal()).is_err());
        cell.with(|t| t.unwrap().with_bytes(|b| assert_eq!(b, [3, 4, 5, 6, 7])));
    }

    #[test]
    fn joined_bytes_cover_both_tokens() {
        let (header, rest) = new_region!().split_at(2).ok().unwrap();
        let (app, tail) = rest.split_at(4).ok().unwrap();
        let app = app.into_programmable_internal();

        // What the context switch does: both tokens borrowed, one slice.
        let ptr = with_joined_bytes(&header, &app, |flash| {
            assert_eq!(flash, [0, 1, 2, 3, 4, 5]);
            // An address inside the slice (a saved PC, say) is read through
            // the slice, as the Cortex-M syscall decode does.
            let pc = flash.as_ptr().addr() + 4;
            assert_eq!(flash.get(pc - flash.as_ptr().addr()), Some(&4));
            flash.as_ptr()
        })
        .unwrap();
        assert_eq!(ptr.addr(), header.addr());

        // Not adjacent, or in the wrong order: refused, closure not run.
        assert!(with_joined_bytes(&header, &tail, |_| ()).is_none());
        assert!(with_joined_bytes(&app, &header, |_| ()).is_none());
        assert!(with_joined_bytes(&header, &new_region!(), |_| ()).is_none());

        // The switch borrows through the process's cells, so a writer cannot
        // take the programmable section while the process "runs".
        let cell = ProgrammableFlashTokenCell::new(app);
        cell.with(|app| {
            with_joined_bytes(&header, app.unwrap(), |flash| {
                assert!(cell.take().is_none());
                assert_eq!(flash.len(), 6);
            })
        });
        assert!(cell.take().is_some());
    }

    #[test]
    fn process_slice_from_cells() {
        // The read-only process slice (cells) is made from the token's root
        // pointer, not from a `&[u8]`; it may coexist with `&[u8]` borrows of
        // the same bytes. This is what fails under Stacked Borrows when done
        // through `From<&[u8]> for &ReadableProcessSlice`.
        let token = new_region!();
        token.with_bytes(|bytes| {
            token.with_process_slice(|cells| {
                assert_eq!(cells.len(), LEN);
                assert_eq!(cells[5].get(), 5);
                assert_eq!(bytes[5], 5);
                let mut copy = [0; 3];
                cells[2..5].copy_to_slice(&mut copy);
                assert_eq!(copy, [2, 3, 4]);
            });
            assert_eq!(bytes[7], 7);
        });
        let (_, empty) = token.split_at(LEN).ok().unwrap();
        empty.with_process_slice(|cells| assert_eq!(cells.len(), 0));
    }

    #[test]
    fn read_only_allow_buffer_in_flash() {
        use crate::process::{Error, FlashBufferLend};
        use crate::processbuffer::enter_readonly;

        let (_header, app) = new_region!().split_at(2).ok().unwrap();
        let app = app.into_programmable_internal();
        let base = app.addr();
        let cell = ProgrammableFlashTokenCell::new(app);

        // A buffer as the allow syscall leaves it: an address without
        // provenance, plus a length. `enter` asks the process, which lends
        // through its token.
        let buffer = core::ptr::without_provenance::<u8>(base + 1);
        let enter = |len: usize| {
            // SAFETY: The buffer is in flash, or empty, so the pointer is
            // never dereferenced.
            unsafe {
                enter_readonly(
                    buffer,
                    len,
                    |f| lend_flash_buffer(&cell, buffer.addr(), len, f),
                    |slice| {
                        let mut sum = 0;
                        for b in slice.iter() {
                            sum += b.get() as usize;
                        }
                        (slice.len(), sum)
                    },
                )
            }
        };
        assert_eq!(enter(3).ok(), Some((3, 3 + 4 + 5)));
        assert_eq!(enter(0).ok(), Some((0, 0)));
        // Past the end of the section.
        assert!(matches!(enter(LEN), Err(Error::AlreadyInUse)));

        // Two buffers of one process entered at once (nested lend).
        let nested = cell.with(|_| enter(2));
        assert_eq!(nested.ok(), Some((2, 3 + 4)));

        // With a writer: `enter` fails, and works again afterwards.
        let token = cell.take().unwrap();
        assert!(matches!(enter(3), Err(Error::AlreadyInUse)));
        assert_eq!(enter(0).ok(), Some((0, 0)));
        let token = write(token, 1, 0xAA);
        assert!(cell.put(token).is_ok());
        assert_eq!(enter(3).ok(), Some((3, 0xAA + 4 + 5)));

        // A writer cannot take the section from inside `enter`.
        // SAFETY: As above.
        let taken = unsafe {
            enter_readonly(
                buffer,
                3,
                |f| lend_flash_buffer(&cell, buffer.addr(), 3, f),
                |_| cell.take().is_some(),
            )
        };
        assert_eq!(taken.ok(), Some(false));

        // Not flash: the process says so and the pointer path is used.
        let ram = [const { UnsafeCell::new(7u8) }; 4];
        // SAFETY: `ram` is valid, made of cells, and outlives the call.
        let r = unsafe {
            enter_readonly(
                ram.as_ptr().cast::<u8>(),
                4,
                |_| FlashBufferLend::NotFlash,
                |slice| slice[3].get(),
            )
        };
        assert_eq!(r.ok(), Some(7));
    }

    #[test]
    fn split_partitions_range() {
        let (left, right) = new_region!().split_at(3).ok().unwrap();
        left.with_bytes(|l| {
            right.with_bytes(|r| {
                assert_eq!(l, [0, 1, 2]);
                assert_eq!(r, [3, 4, 5, 6, 7]);
            })
        });

        // Splitting at the end leaves an empty token.
        let (right, empty) = right.split_at(5).ok().unwrap();
        assert_eq!(right.len(), 5);
        assert!(empty.is_empty());
        empty.with_bytes(|bytes| assert_eq!(bytes, [0_u8; 0]));

        // Splitting past the end returns the token unchanged.
        let right = right.split_at(6).err().unwrap();
        right.with_bytes(|bytes| assert_eq!(bytes, [3, 4, 5, 6, 7]));
    }

    #[test]
    fn split_keeps_provenance_for_region() {
        // `ProcessStandard` derives pointers into the whole process binary
        // from the token for its header.
        let (header, _app) = new_region!().split_at(3).ok().unwrap();
        // SAFETY: Byte 5 is within the region, is initialized, and is not
        // being written.
        assert_eq!(unsafe { header.as_ptr().add(5).read() }, 5);
    }

    #[test]
    fn merge_joins_adjacent_ranges() {
        let (a, rest) = new_region!().split_at(2).ok().unwrap();
        let (b, c) = rest.split_at(3).ok().unwrap();

        // Not adjacent, then adjacent but in the wrong order.
        let (a, c) = a.merge(c).err().unwrap();
        let (b, a) = b.merge(a).err().unwrap();

        let all = a.merge(b).ok().unwrap().merge(c).ok().unwrap();
        all.with_bytes(|bytes| assert_eq!(bytes, [0, 1, 2, 3, 4, 5, 6, 7]));
    }

    #[test]
    fn merge_rejects_other_region() {
        // These ranges have matching offsets, but in different regions.
        let (left, _) = new_region!().split_at(3).ok().unwrap();
        let (_, right) = new_region!().split_at(3).ok().unwrap();
        assert!(left.merge(right).is_err());
    }

    #[test]
    fn write_leaves_other_tokens_borrowable() {
        let (header, app) = new_region!().split_at(3).ok().unwrap();

        // Write one range while the other is borrowed.
        let app = header.with_bytes(|bytes| {
            let app = write(app.into_programmable_internal(), 1, 0xAA);
            assert_eq!(bytes, [0, 1, 2]);
            app
        });
        app.with_bytes(|bytes| assert_eq!(bytes, [3, 0xAA, 5, 6, 7]));

        let all = header.merge(app.into_read_only()).ok().unwrap();
        all.with_bytes(|bytes| assert_eq!(bytes, [0, 1, 2, 3, 0xAA, 5, 6, 7]));
    }

    #[test]
    fn split_off_front_and_merge_front_round_trip() {
        let mut token = new_region!();
        // Past the end: nothing happens.
        assert!(token.split_off_front(9).is_none());
        assert_eq!(token.len(), 8);

        let front = token.split_off_front(3).unwrap();
        front.with_bytes(|f| {
            token.with_bytes(|t| {
                assert_eq!(f, [0, 1, 2]);
                assert_eq!(t, [3, 4, 5, 6, 7]);
            })
        });

        // The front can travel (here: be borrowed elsewhere, then come back).
        let front = (|t: ReadOnlyFlashToken| t)(front);

        // Something that is not the front is handed back.
        let other = new_region!();
        let other = token.merge_front(other).err().unwrap();
        assert_eq!(other.len(), 8);
        let (front_a, front_b) = front.split_at(1).ok().unwrap();
        let front_a = token.merge_front(front_a).err().unwrap();

        let front = front_a.merge(front_b).ok().unwrap();
        assert!(token.merge_front(front).is_ok());
        token.with_bytes(|bytes| assert_eq!(bytes, [0, 1, 2, 3, 4, 5, 6, 7]));

        // The merged token still has provenance to be written as a whole.
        let token = write(token.into_programmable_internal(), 1, 0xAA);
        token.with_bytes(|bytes| assert_eq!(bytes[..3], [0, 0xAA, 2]));
    }

    struct Cap;
    // SAFETY: Test-only capability.
    unsafe impl FlashPoolCapability for Cap {}

    /// The ranges in a pool as `(offset, len)`, sorted, given the region base.
    fn ranges(bank: &FlashBank, base: usize) -> std::vec::Vec<(usize, usize)> {
        let mut v = std::vec::Vec::new();
        bank.for_each_range(|addr, bytes| v.push((addr - base, bytes.len())));
        v.sort();
        v
    }

    /// Split a region token into `n` programmable tokens of `LEN / n` bytes.
    fn pieces(token: ReadOnlyFlashToken, n: usize) -> std::vec::Vec<ProgrammableFlashToken> {
        let mut v = std::vec::Vec::new();
        let mut rest = token.into_programmable(&Cap);
        for _ in 0..n - 1 {
            let (a, b) = rest.split_at(LEN / n).ok().unwrap();
            v.push(a);
            rest = b;
        }
        v.push(rest);
        v
    }

    #[test]
    fn pool_insert_coalesces() {
        let region = new_region!();
        let base = region.addr();
        let mut slots = [const { None }; 3];
        let bank = FlashBank::new(&region, &mut slots, &Cap);
        assert_eq!((bank.start_addr(), bank.end_addr()), (base, base + LEN));

        let mut p = pieces(region, 4); // [0,2) [2,4) [4,6) [6,8)
        let (p3, p2, p1, p0) = (
            p.pop().unwrap(),
            p.pop().unwrap(),
            p.pop().unwrap(),
            p.pop().unwrap(),
        );
        // Not adjacent: two entries.
        assert!(bank.insert(p0).is_ok());
        assert!(bank.insert(p2).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 2), (4, 2)]);
        // Fills the hole: merges with both neighbors into one entry.
        assert!(bank.insert(p1).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 6)]);
        // Merges with a predecessor only.
        assert!(bank.insert(p3).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 8)]);

        // The merged token lends, and can be written, as a whole.
        assert_eq!(
            bank.with_bytes_at(base + 1, 6, |b| b == [1, 2, 3, 4, 5, 6]),
            Some(true)
        );
        let all = bank.take(base, LEN).unwrap();
        let all = write(all, 7, 0xAA);
        all.with_bytes(|b| assert_eq!(b, [0, 1, 2, 3, 4, 5, 6, 0xAA]));
        assert_eq!(ranges(&bank, base), []);
        // An empty token is accepted and takes no slot.
        let (empty, all) = all.split_at(0).ok().unwrap();
        assert!(bank.insert(empty).is_ok());
        assert_eq!(ranges(&bank, base), []);
        assert!(bank.insert(all).is_ok());
    }

    #[test]
    fn pool_take_splits() {
        let region = new_region!();
        let base = region.addr();
        let mut slots = [const { None }; 3];
        let bank = FlashBank::new(&region, &mut slots, &Cap);
        assert!(bank.insert(region.into_programmable(&Cap)).is_ok());

        // Not in the pool at all, empty, overflowing.
        assert!(bank.take(base + 4, 5).is_none());
        assert!(bank.take(base, 0).is_none());
        assert!(bank.take(usize::MAX, 2).is_none());
        assert!(bank.with_bytes_at(base + 7, 2, |_| ()).is_none());

        // From the middle: leaves two ranges.
        let mid = bank.take(base + 2, 3).unwrap();
        mid.with_bytes(|b| assert_eq!(b, [2, 3, 4]));
        assert_eq!(ranges(&bank, base), [(0, 2), (5, 3)]);
        // A range that is out of the pool cannot be borrowed or taken through
        // it, even partially.
        assert!(bank.with_bytes_at(base + 1, 2, |_| ()).is_none());
        assert!(bank.take(base + 4, 2).is_none());
        // From the front and from the back of a range: no new entries.
        let front = bank.take(base, 1).unwrap();
        let back = bank.take(base + 7, 1).unwrap();
        assert_eq!(ranges(&bank, base), [(1, 1), (5, 2)]);
        // A whole range.
        let whole = bank.take(base + 1, 1).unwrap();
        assert_eq!(ranges(&bank, base), [(5, 2)]);

        // While `mid` is with a writer, the rest of the pool can be borrowed.
        let mid = bank
            .with_bytes_at(base + 5, 2, |b| {
                let mid = write(mid, 0, 0xAA);
                assert_eq!(b, [5, 6]);
                mid
            })
            .unwrap();

        for t in [mid, front, back, whole] {
            assert!(bank.insert(t).is_ok());
        }
        assert_eq!(ranges(&bank, base), [(0, 8)]);
        assert_eq!(bank.with_bytes_at(base + 2, 1, |b| b[0]), Some(0xAA));
    }

    #[test]
    fn pool_full() {
        let region = new_region!();
        let base = region.addr();
        let mut slots = [const { None }; 2];
        let bank = FlashBank::new(&region, &mut slots, &Cap);

        let mut p = pieces(region, 8); // one byte each
        let mut next = || p.remove(0);
        let (b0, b1, b2, b3, b4, b5, b6, b7) = (
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
        );
        assert!(bank.insert(b0).is_ok());
        assert!(bank.insert(b2).is_ok());
        // Full, and not adjacent to anything: handed back.
        let b4 = bank.insert(b4).err().unwrap();
        assert_eq!(b4.len(), 1);
        assert_eq!(ranges(&bank, base), [(0, 1), (2, 1)]);
        // Full, but adjacent: merging needs no slot (and here frees one).
        assert!(bank.insert(b3).is_ok());
        assert!(bank.insert(b1).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 4)]);
        assert!(bank.insert(b6).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 4), (6, 1)]);

        // Taking from the middle of a range needs a slot: refused, and the
        // pool is unchanged. Taking from an end still works.
        assert!(bank.take(base + 1, 1).is_none());
        assert_eq!(ranges(&bank, base), [(0, 4), (6, 1)]);
        let b3 = bank.take(base + 3, 1).unwrap();
        assert_eq!(ranges(&bank, base), [(0, 3), (6, 1)]);

        for t in [b3, b4, b5, b7] {
            assert!(bank.insert(t).is_ok());
        }
        assert_eq!(ranges(&bank, base), [(0, 8)]);
    }

    #[test]
    fn pool_rejects_other_region() {
        let region = new_region!();
        let other = new_region!();
        let base = region.addr();
        let mut slots = [const { None }; 2];
        let bank = FlashBank::new(&region, &mut slots, &Cap);

        let other = bank.insert(other.into_programmable(&Cap)).err().unwrap();
        assert_eq!(other.len(), LEN);
        assert_eq!(ranges(&bank, base), []);
        // Nor can the other region be reached through this bank by address.
        assert!(bank.take(other.addr(), 1).is_none());
        assert!(bank.with_bytes_at(other.addr(), 1, |_| ()).is_none());
        assert!(bank.insert(region.into_programmable(&Cap)).is_ok());
        assert_eq!(ranges(&bank, base), [(0, 8)]);
    }

    use crate::ErrorCode;
    use crate::hil::token_flash::{TokenFlash, TokenFlashClient};
    use core::cell::{Cell, RefCell};

    /// A token flash driver for the simulated flash: the write happens in
    /// `write_token`, the callback when the test calls `complete`.
    struct FakeFlash<'a> {
        fence: TestFence<'a>,
        client: Cell<Option<&'a dyn TokenFlashClient>>,
        done: RefCell<Option<(ProgrammableFlashToken, &'static mut [u8], usize)>>,
    }

    impl<'a> TokenFlash<'a> for FakeFlash<'a> {
        fn set_token_client(&self, client: &'a dyn TokenFlashClient) {
            self.client.set(Some(client));
        }

        fn write_granularity(&self) -> usize {
            1
        }

        fn write_token(
            &self,
            token: ProgrammableFlashToken,
            offset: usize,
            buffer: &'static mut [u8],
            length: usize,
        ) -> Result<(), (ErrorCode, ProgrammableFlashToken, &'static mut [u8])> {
            if offset + length > token.len() {
                return Err((ErrorCode::INVAL, token, buffer));
            }
            let writing = token.start_write(self.fence);
            // Out of range: refused, nothing written.
            assert!(writing.write_volatile_bytes(writing.len(), &[0]).is_err());
            assert!(
                writing
                    .read_volatile_bytes(writing.len(), &mut [0])
                    .is_err()
            );
            writing
                .write_volatile_bytes(offset, &buffer[..length])
                .unwrap();
            let mut readback = [0; 1];
            writing.read_volatile_bytes(offset, &mut readback).unwrap();
            assert_eq!(readback[0], buffer[0]);
            // SAFETY: The write above is complete, and no pointer from the
            // token is left. `TestFence` is valid for this simulated driver.
            let token = unsafe { writing.finish_write(self.fence) };
            *self.done.borrow_mut() = Some((token, buffer, length));
            Ok(())
        }
    }

    impl FakeFlash<'_> {
        fn complete(&self) {
            let (token, buffer, length) = self.done.borrow_mut().take().unwrap();
            self.client
                .get()
                .unwrap()
                .write_token_done(Ok(()), token, buffer, length);
        }
    }

    /// Holds a pool, as dynamic binary storage does through the loader: it
    /// takes the range to write out of the pool, moves it to the driver, and
    /// puts it back when the driver returns it.
    struct Holder<'a, 'b> {
        bank: &'a FlashBank<'b>,
        flash: &'a FakeFlash<'a>,
        done: Cell<bool>,
        /// The allocation behind the `'static` buffer that is with the
        /// driver, to free it when it comes back.
        buffer: Cell<*mut [u8]>,
    }

    impl Holder<'_, '_> {
        fn write(&self, addr: usize, data: &[u8]) -> Result<(), ErrorCode> {
            let token = self.bank.take(addr, data.len()).ok_or(ErrorCode::NOMEM)?;
            let raw = std::boxed::Box::into_raw(std::boxed::Box::<[u8]>::from(data));
            self.buffer.set(raw);
            // SAFETY: `raw` is a live allocation that nothing else uses
            // until `free_buffer`.
            let buffer: &'static mut [u8] = unsafe { &mut *raw };
            let result = self
                .flash
                .write_token(token, 0, buffer, data.len())
                .map_err(|(e, token, _buffer)| {
                    assert!(self.bank.insert(token).is_ok());
                    e
                });
            if result.is_err() {
                self.free_buffer();
            }
            result
        }

        /// Free the buffer of the last write, once the driver has returned
        /// it (and the function it was returned to has itself returned).
        fn free_buffer(&self) {
            // SAFETY: The pointer is from `Box::into_raw` in `write`, and
            // the reference made from it has been given back.
            drop(unsafe { std::boxed::Box::from_raw(self.buffer.get()) });
        }
    }

    impl TokenFlashClient for Holder<'_, '_> {
        fn write_token_done(
            &self,
            result: Result<(), ErrorCode>,
            token: ProgrammableFlashToken,
            _buffer: &'static mut [u8],
            _length: usize,
        ) {
            assert!(result.is_ok());
            assert!(self.bank.insert(token).is_ok());
            self.done.set(true);
        }
    }

    #[test]
    fn token_travels_to_driver_and_back() {
        let region = new_region!();
        let base = region.addr();
        let mut slots = [const { None }; 3];
        let bank = FlashBank::new(&region, &mut slots, &Cap);

        // A "process" owns [0, 4); [4, 8) is unused.
        let (process, unused) = region.split_at(4).ok().unwrap();
        assert!(bank.insert(unused.into_programmable(&Cap)).is_ok());

        let (releases, acquires) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let flash = FakeFlash {
            fence: TestFence {
                range: (base + 5, 2),
                releases: &releases,
                acquires: &acquires,
            },
            client: Cell::new(None),
            done: RefCell::new(None),
        };
        let holder = Holder {
            bank: &bank,
            flash: &flash,
            done: Cell::new(false),
            buffer: Cell::new(core::ptr::slice_from_raw_parts_mut(
                core::ptr::null_mut(),
                0,
            )),
        };
        flash.set_token_client(&holder);

        // The process's flash stays borrowed for the whole round trip.
        process.with_bytes(|process_bytes| {
            // Flash that a process owns is not in the pool: refused.
            assert_eq!(holder.write(base + 2, &[9, 9]), Err(ErrorCode::NOMEM));

            assert_eq!(holder.write(base + 5, &[0xAA, 0xBB]), Ok(()));
            assert_eq!(releases.load(Ordering::Relaxed), 1);
            assert_eq!(acquires.load(Ordering::Relaxed), 1);
            // While the driver has the token, nobody can borrow its range
            // (or take it again), but the rest of the pool is unaffected.
            assert!(bank.with_bytes_at(base + 5, 1, |_| ()).is_none());
            assert!(bank.take(base + 5, 2).is_none());
            assert_eq!(bank.with_bytes_at(base + 4, 1, |b| b[0]), Some(4));
            assert_eq!(ranges(&bank, base), [(4, 1), (7, 1)]);
            assert!(!holder.done.get());

            flash.complete();
            assert!(holder.done.get());
            holder.free_buffer();
            // The token is back, merged, and a borrow sees the new contents.
            assert_eq!(ranges(&bank, base), [(4, 4)]);
            assert_eq!(
                bank.with_bytes_at(base + 4, 4, |b| b == [4, 0xAA, 0xBB, 7]),
                Some(true)
            );
            assert_eq!(process_bytes, [0, 1, 2, 3]);
        });
    }

    #[test]
    fn writing_token_word_write() {
        let token = new_region!().into_programmable_internal();
        let (releases, acquires) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let fence = TestFence {
            range: (token.addr(), LEN),
            releases: &releases,
            acquires: &acquires,
        };
        let writing = token.start_write(fence);
        // Exactly one of four consecutive offsets is word-aligned.
        let written: std::vec::Vec<usize> = (0..4)
            .filter(|offset| writing.write_volatile_word(*offset, 0x4433_2211).is_ok())
            .collect();
        assert_eq!(written.len(), 1);
        // Not within the range.
        assert!(writing.write_volatile_word(written[0] + 8, 0).is_err());
        // SAFETY: The writes above are complete; see `TestFence`.
        let token = unsafe { writing.finish_write(fence) };
        token.with_bytes(|bytes| {
            assert_eq!(bytes[written[0]..written[0] + 4], [0x11, 0x22, 0x33, 0x44]);
        });
    }
}
