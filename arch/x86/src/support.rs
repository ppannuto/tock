// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2024.

//! Miscellaneous low-level operations

#[cfg(target_arch = "x86")]
use core::arch::asm;

/// Execute closure without allowing any interrupts on the current core.
///
/// This function ensures interrupts are disabled before invoking the given
/// closue `f`. This allows / you to safely perform single-core operations
/// which would otherwise race against interrupt handlers.
#[cfg(target_arch = "x86")]
pub fn with_interrupts_disabled<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    use crate::registers::bits32::eflags::{self, EFLAGS};
    use crate::registers::irq;

    // Safety: We assume that this function is only ever called from inside the Tock kernel itself
    //         running with a CPL of 0. This allows us to read EFLAGS and disable/enable interrupts
    //         without fear of triggering an exception.
    unsafe {
        let eflags = eflags::read();
        let enabled = eflags.0.is_set(EFLAGS::FLAGS_IF);

        if enabled {
            irq::disable();
        }

        let res = f();

        if enabled {
            irq::enable();
        }

        res
    }
}

#[cfg(not(target_arch = "x86"))]
pub fn with_interrupts_disabled<F, R>(_: F) -> R
where
    F: FnOnce() -> R,
{
    unimplemented!()
}

/// Executes a single NOP instruction.
#[cfg(target_arch = "x86")]
#[inline(always)]
pub fn nop() {
    unsafe {
        asm!("nop", options(nomem, nostack, preserves_flags));
    }
}

#[cfg(not(target_arch = "x86"))]
#[inline(always)]
pub fn nop() {
    unimplemented!()
}

#[cfg(all(target_arch = "x86", target_os = "none"))]
#[macro_export]
#[doc(hidden)]
macro_rules! __linker_region_bounds {
    ($start_sym:literal, $end_sym:literal $(,)?) => {{
        // `literal` also matches non-string literals; reject at compile time.
        const _START_SYM: &str = $start_sym;
        const _END_SYM: &str = $end_sym;

        let start: *mut ::core::primitive::u8;
        let end: ::core::primitive::usize;

        // This assembly loads the addresses of `$start_sym` and `$end_sym`
        // as 32-bit absolute immediates (`R_386_32` relocations); an
        // unresolvable symbol is a link-time error. Tock's x86 kernel is
        // statically linked, non-PIC, and runs with flat segments (base 0),
        // so a linker address is a linear address usable through `ds`.
        //
        // The kernel's `claim_linker_region` macros model this block as
        // returning a pointer to a linker-created allocation, and document
        // the requirements on it. `asm!` is deliberately not wrapped in
        // `unsafe`, so that invoking this macro requires an `unsafe` context.
        //
        // Options:
        // - `pure`: the outputs are link-time constants, and in the kernel's
        //   model every invocation returns a pointer to the same allocation,
        //   so the compiler may merge or remove invocations.
        // - `nomem`: `mov reg, imm32` accesses no memory.
        // - `nostack`: uses no stack.
        // - `preserves_flags`: `mov` modifies no flags.
        ::core::arch::asm!(
            ::core::concat!("mov {start}, offset ", $start_sym),
            ::core::concat!("mov {end}, offset ", $end_sym),
            start = out(reg) start,
            end = out(reg) end,
            options(pure, nomem, nostack, preserves_flags),
        );

        (start, end)
    }};
}

// Linker-script symbols only exist on bare-metal targets. Elsewhere, return a
// null region, which the kernel's `claim_linker_region` macros reject as
// `None`.
#[cfg(not(all(target_arch = "x86", target_os = "none")))]
#[macro_export]
#[doc(hidden)]
macro_rules! __linker_region_bounds {
    ($start_sym:literal, $end_sym:literal $(,)?) => {{
        // `literal` also matches non-string literals; reject at compile time.
        const _START_SYM: &str = $start_sym;
        const _END_SYM: &str = $end_sym;

        (::core::ptr::null_mut::<::core::primitive::u8>(), 0_usize)
    }};
}

/// Bounds macro for the `claim_linker_region!` and `claim_linker_region_mut!`
/// macros in `kernel::utilities::helpers`.
///
/// Pass this macro's path to those macros instead of invoking it directly.
/// They document its behavior and safety requirements.
#[doc(inline)]
pub use crate::__linker_region_bounds as linker_region_bounds;
