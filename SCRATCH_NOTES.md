# Scratch: strict-provenance flash, all TODOs

Scratch reference implementation. NOT for upstreaming. Goal: resolve every
`TODO(strict-prov)` to find out whether the roadmap (label glossary below) is
missing something fundamental. Quick and ugly is fine; *recording what was
awkward* is the actual deliverable.

Worktree (the ONLY place to work, always by absolute path):
`/Users/ppannuto/code/helena-project/tock/.claude/worktrees/scratch/strict-prov-flash-all`
Branch: `scratch/strict-prov-flash-all`. Never push. Never touch other worktrees
or branches. Use `git -C <worktree>` and `make -C <worktree>/boards/...`; do
not rely on cwd (the session's cwd is a DIFFERENT worktree of the same repo).

Base: #5431 tip `7f9003a3a` + the three #5430 commits cherry-picked (imix /
stm32f3 / opentitan no longer overlap app flash and storage).

## Coordinator summary (2026-12-17, written after phase 6)

Outcome: every `TODO(strict-prov)` is resolved or reduced to a `TODO(scratch)`.
Nothing in the roadmap was unbuildable; several gaps are not covered by it.

Verification by the coordinator (separate checkout, safe tockloader wrapper):
QEMU `an386_appload` 4/4 and `qemu_rv32_virt` 6/6 passed at each of
`7353cf243` (p1), `a9cc49ae9` (p2+3), `5fa6d2f47` (p4), `f1bde9881` (p5),
`8acda8bbc` (p6). Miri/build/clippy results are the agents' reports, not
re-run by the coordinator.

Compiled only, never run: nRF52 NVMC token write path; `MuxTokenFlash`;
app flash driver token path; process-loses-flash / deferred restart; x86
board; token-based synchronous loader (the rv32 suite builds
`qemu_rv32_virt-test-ci`, which uses the async loader); probably the chunked
hashing in the credential checkers (rv32 test-ci has a signature checker
behind `checker_credentials_not_required`; unconfirmed that test apps carry
credentials).

Works well:
- Root-plus-range tokens: split/merge/front-split/pool coalescing clean under
  SB and TB.
- Offset-based `TbfHeader` (no lifetime, accessors take bytes); no `unsafe`
  in `libraries/`.
- Pool for dynamic loading; `alias` gone; real dynamic load test passes.
- "Not ready" for a process without its flash: no new state, no scheduler
  change.
- Syscall int->ptr: cortex-m SVC decode is a safe index into the lent flash
  slice; no `expose_provenance` anywhere.
- Read-only allow from claimed flash lends cells from the token root (fixes
  the SB failure for that case).
- x86 bounds macro (trap: must be `mov reg, offset sym`).

Awkward:
- Lending through `dyn Process` (`Option<F>`/`Option<R>` dance); `MapCell` /
  `OptionalCell` are wrong for lendable tokens (`FlashTokenCell` added).
- Checker handoff: signature is in the footers, outside the moved range, so an
  extra transient slice is passed; binary has a "hole" during a check.
- Every layer needs a token-carrying twin (flash HIL, virtualizers, page
  adapter, digest HIL).
- `unsafe` in `chips/` for `finish_write`; `DmaFence` is an odd fit for
  CPU-driven flash writes.
- Address-keyed interfaces (`DynamicBinaryStore`, app loader) force
  `take(addr, len)` and token-guessing in the write path.
- Cost: +4.4 kB `.text` an386 apploader, +7.3 kB nRF tutorial board; `enter`
  lend ~0.8 kB (inlined per capsule call site); `get_command_permissions`
  borrows flash on every filtered syscall.

Problems the roadmap does not cover (ranked):
1. Page granularity is an ownership question: erase units are pages, tokens
   split at byte-granular TBF boundaries. Under "writer holds every page it
   touches", dynamic install fails next to a live process sharing a page, and
   the app flash driver cannot write an app's first page. Needs page-aligned
   sections, writers taking neighbours' tokens, or an erase-and-restore
   contract.
2. By-address flash HILs still reach app flash (nRF NVMC, sam4l, storage
   capsules above them; bounded only by board integers). With
   [ctx-switch-borrow] holding `&[u8]` over a running process's flash, such a
   write is language-level UB.
3. Digest HIL wants `'static` buffers; needs a token-carrying buffer type in
   every digest engine (scratch copies through 256 B of RAM).
4. "Unused flash" is two things: the pool also holds installed-but-unloaded
   binaries; free space is found by parsing TBF headers in pool ranges (an
   untyped invariant). Needed `NUM_PROCS + 3` slots.
5. No process teardown, and stranded tokens: zombie process structs; a checker
   that never calls back, a stuck storage state machine or a full pool leaks
   flash until reboot. Every async token-taking interface needs a cancel.
6. Capsule reads of a flash-backed allow-ro buffer during that app's flash
   write get `AlreadyInUse` and usually treat it as empty.
7. OpenTitan OTBN keeps a second `'static` view of app flash: the one board
   that does not convert mechanically (other 45 look mechanical; grep only).
8. Process RAM has the identical problem, untouched.

Design feedback:
- [ctx-switch-borrow] is mostly a statement; nothing fails without the asm
  operand, so the roadmap must mandate it. Its real consequence is item 2.
- Drop `as_mut_ptr()` from the writing token's public API (whole-region
  provenance); `write_volatile_*` + `addr()` sufficed for both drivers.
- Make the two process tokens one type (`ProcessFlash { header, app }`);
  adjacency is re-checked every switch today.
- Decide what footers are: they sit in the programmable section, so the
  accepted credential's bytes are app-writable.
- `from_static_slice` cannot stay as a shim: breakable from safe code once a
  board combines it with the token write path.
- Synchronous loader: returning the unscanned tail to the board bought
  nothing; return `()` or seed a board-owned pool.

## State of the scratch build (read this first)

Written at the end of phase 6 for a reader who was not here. Everything
below this section is the running log (handoffs per phase, decisions,
gotchas, design questions); nothing was dropped from it.

Tip of `scratch/strict-prov-flash-all` = phases 1-6 on top of `85ff79241`
(= #5431 + #5430). Both original escape hatches are gone from the token
path (`as_static_slice`, `alias`); one new-style hatch remains
(`from_static_slice`, legacy boards only). No `expose_provenance`, no
`with_exposed_provenance` anywhere in the tree.

What "verified" means below:
- QEMU = the coordinator's end-to-end suites (an386 dynamic app loader 4/4,
  qemu_rv32_virt 6/6), last run at `f1bde9881` (end of phase 5). Phase 6
  changes have NOT been through them.
- Miri = kernel unit tests, 30 pass under Stacked and Tree Borrows at the
  tip (`cargo miri test -q --manifest-path kernel/Cargo.toml --lib
  miri_tests -- --skip processbuffer`, and with
  `MIRIFLAGS=-Zmiri-tree-borrows`).
- compiled = builds for the listed boards, `make allcheck`, `make clippy`
  clean at the tip; never executed.
- Nothing has ever run on hardware.

### Per label

- [root-range-tokens] -- `kernel/src/process_flash.rs`: `FlashToken<M>` =
  root pointer + `start` + `len`, modes `ReadOnly` / `Programmable` /
  `Writing`; `split_at`, `merge`, `split_off_front`, `merge_front`.
  Regions come from `claim_linker_region!` + a per-arch bounds macro
  (cortex-m, riscv, and x86 since phase 6).
  Verified: Miri (split/merge/other-region tests); QEMU on cortex-m and
  riscv. x86 bounds macro: compiled + disassembly only.
- [tbf-offsets] -- `libraries/tock-tbf` `TbfHeader` has no lifetime, fields
  are `TbfSpan {offset, len}`; accessors take the TBF bytes. Process name is
  lent (`Process::with_process_name`, `ProcessName` Display wrapper).
  Verified: QEMU (every process load and name print goes through it), Miri.
- [cred-check-token] -- `AppCredentialsPolicy::check_credentials(cred,
  credential_data: &[u8], integrity_region: ReadOnlyFlashToken)`, token
  back in `Err` or `check_done`; `ProcessBinary::take_integrity_region` /
  `return_integrity_region`. Capsule checkers hash through a 256 B RAM
  chunk (`capsules/system/src/process_checker/{basic,signature}.rs`).
  Verified: Miri (3 tests with a fake policy). QEMU: only if the suites
  load signed/hashed apps -- the log does not record which checker, if any,
  they exercise; ask the coordinator.
- [two-sections] -- `ProcessStandard::{flash_header: ReadOnlyFlashTokenCell,
  flash_app: ProgrammableFlashTokenCell}`, split at the end of the protected
  region in `ProcessStandard::create`. Footers are in the programmable part
  (accepted, see Decisions phase 2). Verified: QEMU, Miri (cells).
- [flash-addrs] -- three `usize` in `ProcessStandard` (`flash_start_addr`,
  `flash_non_protected_start_addr`, `flash_end_addr`); MPU setup, memop and
  printing use them. Verified: QEMU.
- [unused-flash] -- `FlashBank` (`process_flash.rs`: `pool_insert` with
  coalescing, `pool_take`), owned by `SequentialProcessLoaderMachine`,
  `NUM_PROCS + 3` slots allocated by
  `process_loader_sequential_component_static!`. Every non-process range
  found at boot, every `create`/check failure and every unloaded process
  ends there; `find_space_in_unused_range` walks TBF objects inside pool
  ranges. Synchronous `load_processes*` has NO pool: tail returned to the
  board, the rest dropped. Verified: Miri (4 pool + 2 placement tests);
  QEMU an386 for install/load. Unload / uninstall: compiled only.
- [into-programmable] -- `FlashToken::into_programmable(self, &dyn
  FlashPoolCapability)`; same capability for `FlashBank::new`, the loader
  constructor and `Process::release_flash`. Verified: compiled (the kernel
  itself uses the `pub(crate)` internal variant, which QEMU exercises).
- [send-to-writer] -- `ProgrammableFlashToken::start_write(fence) ->
  WritingFlashToken`, `unsafe finish_write(fence)`; bounds-checked
  `write_volatile_bytes/word`, `read_volatile_bytes`. Called by the DRIVER.
  Verified: Miri (round trip pool -> holder -> driver -> pool), QEMU an386.
- [flash-hil] -- `kernel::hil::token_flash::{TokenFlash, TokenFlashClient}`
  (`write_token(token, offset, buffer, len)`, `write_token_done`,
  `write_granularity`). Drivers: `chips/nrf52/src/nvmc.rs` (page rewrite),
  board-local `.../qemu_arm_mps2_an386-test-apploader/src/
  ram_token_flash.rs`; `capsules/core/src/virtualizers/
  virtual_token_flash.rs`. `SequentialDynamicBinaryStorage` is generic over
  `TokenFlash`. Verified: QEMU an386 (RAM driver, granularity 1). The NVMC
  path, the mux and the page grow/trim logic: compiled only.
- [appflash-take] -- `capabilities::ProcessFlashTakeCapability`,
  `Process::{take,return}_programmable_flash`, `AppFlash::set_token_flash`
  (`capsules/extra/src/app_flash_driver.rs`). Only
  `microbit_v2-test-dynamic-app-load` uses it. Verified: compiled only.
- [split-sections] -- `ProcessStandard::ready()` = state-ready &&
  `has_all_flash()`; `switch_to` refuses without both tokens;
  `restart_pending` for a restart requested while flash is away.
  Verified: QEMU only for the always-present case (no suite takes a token
  from a live process); the away case: compiled only.
- [ctx-switch-borrow] -- `UserspaceKernelBoundary::switch_to_process(..,
  process_flash: &[u8])`, lent via `with_joined_bytes` over both cells;
  cortex-m: `inout("r4")` operand + SVC decode through the slice; riscv:
  `inout("x11")`. x86 takes the argument and ignores it.
  Verified: QEMU (cortex-m4 an386, rv32). Other cortex-m variants and x86:
  compiled only.
- [allow-ro-enter] -- `Process::with_flash_buffer` -> `FlashBufferLend
  {Lent, NotFlash, Away}`; `ReadOnlyProcessBuffer::enter` asks it first
  (`processbuffer::enter_readonly`), `AlreadyInUse` while away.
  Verified: Miri (`read_only_allow_buffer_in_flash`, through
  `enter_readonly`). QEMU presumably hits the `Lent` path (any app that
  prints a `const` string allows a flash-backed buffer) but nothing checks
  for it specifically. `Away`: Miri only.
- Board side (phase 6) -- `load_processes_from_token`, app memory via
  `claim_linker_region_mut!` on all 20 claiming boards, x86 bounds macro.
  Verified: compiled only.

### What is still hatched (`TODO(scratch)`, file:line at the tip)

- `kernel/src/process_flash.rs:398` -- `from_static_slice` itself.
- `kernel/src/process_loading.rs:152` -- the slice-taking `load_processes`
  shim, its only caller; 46 boards still use it. Deletable once opentitan's
  OTBN use of app flash has an owner (survey under Design questions).
- `kernel/src/process_loading.rs:802` -- `ProcessCheckerMachine::check`
  error does not hand the binary (and its flash) back.
- `kernel/src/process_checker.rs:523` -- a policy returning the wrong token
  is only detected, the flash is lost.
- `kernel/src/process_standard.rs:2991` -- `return_flash_app` checks the
  returned token by address, not by region identity.
- `capsules/system/src/process_checker/basic.rs:125`, `signature.rs:87` --
  digest HIL takes `'static` buffers; copy through a RAM chunk.
- `capsules/extra/src/app_flash_driver.rs:125` -- by-address write path
  kept for boards without a token flash driver (`boards/microbit_v2`).
- `arch/x86/src/boundary/boundary_impl.rs:186` -- flash pointer not passed
  into the x86 context-switch asm.
No `TODO(strict-prov)` remains in the tree.

Not hatches but open by design (see the log): the by-address flash HILs
can still reach app flash; RAM has none of this; page granularity vs
byte-range tokens; stranded tokens on stuck state machines.

### Size (`.text` from `llvm-size -A`, bytes, cumulative)

| after              | an386 apploader | delta | nrf52840dk-dynamic-apps-and-policies | delta |
|--------------------|----------------:|------:|-------------------------------------:|------:|
| base `85ff79241`   |           76424 |       |                               168000 |       |
| phase 1            |           77028 |  +604 |                               169232 | +1232 |
| phase 2+3          |           78764 | +1736 |                               171056 | +1824 |
| phase 4            |           79252 |  +488 |                               172112 | +1056 |
| phase 5            |           80804 | +1552 |                               175276 | +3164 |
| phase 6            |      80856 | +52 |                          175348 | +72 |
| total              |                 | +4432 |                                 | +7348 |

Phase 6 on these two boards is only the app-memory claim (and, on the
tutorial board, a clippy rewrite of a loop in the NVMC token path).
RAM, from the per-phase notes: +256 B chunk buffer per capsule checker;
12 B per pool slot (`NUM_PROCS + 3`); +3 words, 2 cell tags and 1 byte per
process; one 4096 B `NrfPage` for the NVMC token path replacing the one
`NonvolatileToPages` had. Synchronous board for comparison: hifive1 `.text`
+128 B for claims + token instead of the slice shim.

Total diff vs `85ff79241` (excluding this file): 71 files changed, 4649 insertions(+), 1574
deletions(-).

## Ground rules

- Never use `expose_provenance` / `with_exposed_provenance` / int-to-ptr `as`
  casts for flash. Where a pointer goes to hardware, the token (with its
  provenance) is handed to a wrapper which hands it back. If a boundary needs a
  model, write the simplest thing and log it under "Design questions".
- No std, no alloc, no new deps, no new unstable features, no `cfg`.
- `unsafe` gets a short SAFETY comment, but don't polish. If a SAFETY argument
  is *hard to make*, that is a finding: log it.
- Design decisions: make a reasonable choice, log it under "Decisions", move on.
- Remove each `TODO(strict-prov)` you resolve. If you can't fully resolve one,
  rewrite it as `TODO(scratch): ...` saying exactly what is left and why.
- Commit often on the scratch branch (`git -C ... commit`), any message style.
  Trailer on every commit:
  `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`
- Before you finish: update "Status / handoff" below, append your findings to
  the log sections, commit.

## Label glossary (the target design being tested)

- [root-range-tokens]: tokens hold the root pointer plus a range, so split and
  merge keep provenance; `FlashBank` exists only for the pool. (Already done in
  `kernel/src/process_flash.rs`.)
- [tbf-offsets]: TbfHeader stores offsets for its variable fields; processes
  lend flash via closures only. (Removes `as_static_slice`.)
- [cred-check-token]: the binary holds one read-only token; the integrity part
  moves through AppCredentialsPolicy by value (and comes back).
- [two-sections]: a process holds a read-only token for header + protected
  region, and a programmable token for the rest (today's AppFlash range).
  Narrowing to TBF writeable regions is OUT of scope.
- [flash-addrs]: the process stores plain addresses for MPU, dispatch and
  debug, so they are available while a token is away.
- [unused-flash]: pool in `FlashBank`, `[Option<Programmable>; NUM_PROCS+1]`,
  coalescing; padding TBF headers kept consistent. Dynamic loading takes new
  binaries' flash from the pool; `create` error paths return tokens to it.
  (Removes `alias`.)
- [into-programmable]: capability-guarded, same capability as the pool.
- [send-to-writer]: no kernel write primitive; moving the token to the writer
  is the primitive (Writing mode: `start_write(fence)` / `finish_write(fence)`).
- [flash-hil]: deliberately open upstream. For scratch: a token-carrying write
  path ALONGSIDE the existing flash/nonvolatile HILs. The writing token moves
  down to the chip driver and comes back in the callback; the address is
  derived from the token's pointer. Only for drivers the test boards use.
- [appflash-take]: (soft) a separate capability for the app flash driver to
  take a process's programmable section for the write.
- [split-sections]: a process doesn't run while any of its sections is with a
  writer.
- [ctx-switch-borrow]: the context switch borrows all the process's sections
  and passes a pointer derived from them into the asm (non-nomem).
- [allow-ro-enter]: `ReadOnlyProcessBuffer::enter` goes through a Process
  method; returns AlreadyInUse while the range is with a writer.

Vocabulary: "region" = the linker claim; "range" = what a token owns; "borrow"
for Rust code; "writer" for anything writing through the token's pointer.
Avoid "writable/writeable" (collides with TBF writeable flash regions).

## Plan (one agent per phase, sequential)

1. [tbf-offsets] + [cred-check-token]: remove `as_static_slice`.
2. [two-sections] + [flash-addrs] + return tokens on `create` errors.
3. [unused-flash] pool + [into-programmable] capability: remove `alias`.
4. [flash-hil] scratch write path + [send-to-writer]: dynamic binary storage
   writes through pool tokens; [appflash-take] for app_flash_driver.
5. [split-sections] + [ctx-switch-borrow] + [allow-ro-enter].
6. Boards: representative set only -- an386 apploader, qemu_rv32_virt,
   microbit_v2 dynamic, nrf52840dk dynamic, one x86 board (needs a bounds
   macro). Remove `from_static_slice` if feasible, else keep shim + note.
   (Done as: shim kept; plus hifive1 and plain nrf52840dk; see phase 6.)

## Verification

- Build: `make -C <worktree>/boards/configurations/qemu_arm_mps2_an386/qemu_arm_mps2_an386-test-apploader`
  (primary), plus `boards/qemu_rv32_virt`,
  `boards/configurations/microbit_v2/microbit_v2-test-dynamic-app-load`,
  `boards/configurations/nrf52840dk/nrf52840dk-test-dynamic-app-load`, `boards/imix`.
  It is OK for other boards to be broken mid-way; list what is broken in handoff.
- Miri (kernel tests): `cargo miri test -q --manifest-path <worktree>/kernel/Cargo.toml --lib miri_tests -- --skip processbuffer`
  and again with `MIRIFLAGS=-Zmiri-tree-borrows`. Add tests for new token ops.
- QEMU end-to-end: coordinator runs these between phases (runner can erase real
  USB boards if run naively -- implementation agents must NOT run
  `tools/ci/qemu-virt-ci-runner` or `tockloader`).
- NEVER flash or talk to hardware.

## Status / handoff

(each agent rewrites this section: what is done, what builds, what is broken,
what the next phase needs to know)

- Phase 0 (coordinator): worktree created, #5430 cherry-picked. imix's SAFETY
  comment/TODO about the storage overlap in `boards/imix/src/main.rs` is now
  stale (cosmetic; fix in phase 6).
- Phase 1 ([tbf-offsets] + [cred-check-token]): DONE. `as_static_slice` is
  deleted; nothing in the kernel holds a `'static` borrow derived from a token.
  - `tock_tbf::types::TbfHeader` has no lifetime; variable fields are
    `TbfSpan {offset, len}` relative to the TBF start, accessors take
    `tbf: &[u8]`. `TbfFooterV2Credentials` likewise (`data_span()`,
    `data(tbf)`); `parse_tbf_footer(footers, offset)`.
  - `ProcessBinary`: `footers` field gone; `with_package_name`, `name()`
    (Display), `with_footers`, `footers_offset()`,
    `take_integrity_region`/`return_integrity_region` (pub(crate)).
  - `ProcessStandard`: `footers` field gone, header accessors go through
    `flash_header.with_bytes`.
  - `Process::get_process_name() -> &'static str` is replaced by trait method
    `with_process_name(&self, &mut dyn FnMut(&str))` plus inherent helpers on
    `dyn Process`: `get_process_name() -> ProcessName` (Display, `== &str`,
    `== ProcessName`) and `map_process_name(|&str| -> R) -> R`.
    `KernelInfo::process_name` became `with_process_name(.., f)`.
  - `AppCredentialsPolicy::check_credentials(credentials, credential_data:
    &[u8], integrity_region: ReadOnlyFlashToken)`; the token comes back in
    the `Err` or in `check_done`. New token ops `split_off_front(&mut self)`
    / `merge_front(&mut self)` (Miri-tested).
  - `AppCheckerSignature` / `AppCheckerSha256` hash by copying the binary
    through a 256-byte RAM chunk buffer (`add_mut_data` loop); components
    allocate it (`*_component_static!` macros return one more element, board
    call sites unchanged).
  - Builds: all six boards in the task list, plus `qemu_rv32_virt-test-ci`;
    `make allcheck` (host `cargo check` of the whole workspace) is clean, so
    nothing is known broken. NOT run: QEMU end-to-end, clippy, any hardware.
    The chunked-hash path in the two capsule checkers has only been compiled,
    never executed -- the coordinator's QEMU credential tests are its first
    real run.
  - Miri: 19 tests pass under Stacked and Tree Borrows (3 new in
    `process_checker::miri_tests` drive a real `ProcessBinary` +
    `ProcessCheckerMachine` with a token-holding fake policy; 1 new in
    `process_flash`; `static_slice_...` test deleted with the hatch).
  - Size (`.text` from `llvm-size -A`; the `text` column of `size` is padded
    to a page by `.storage` and did not move from 77868): an386 apploader
    76424 -> 77028 (+604). nrf52840dk-dynamic-apps-and-policies
    168000 -> 169232 (+1232) and +256 B RAM for the chunk buffer.
- Phase 2 ([two-sections] + [flash-addrs] + tokens back from `create`) and
  phase 3 ([unused-flash] pool + [into-programmable]): DONE.
  `FlashToken::alias` is deleted; the loader's `flash_bank` alias is gone.
  NOT run: QEMU end-to-end (coordinator), clippy, hardware. The dynamic
  load path (setup / write / finalize / load) was reasoned through against
  `tools/ci/qemu-virt-ci-runner/src/boards/qemu_an386_appload.rs` but has
  only been compiled; unload / uninstall likewise (no QEMU test covers them).
  - Ownership invariant: every byte of a claimed app-flash region is owned by
    exactly one token, held by exactly one of: the loader's scan cursor
    (`SequentialProcessLoaderMachine::flash`: all of flash at boot, a new
    binary at runtime), a `ProcessBinary` (whole, or footers-only while a
    credential checker has the integrity token), a process (`flash_header` +
    `flash_app`), the pool (`FlashBank`), or dynamic binary storage
    (`app_flash` for the app being installed, `writing` for a write in
    progress). Known ways a token leaves the invariant by being dropped
    (leaked, safe): pool full; a policy that never calls back / returns the
    wrong token; `ProcessCheckerMachine::check` erroring; dynamic storage
    stuck in `State::Fail`; all boards that use synchronous `load_processes`
    (no pool there at all).
  - `kernel/src/process_flash.rs`: `FlashBank<'a>` = region bounds as plain
    addresses + `MapCell<&'a mut [Option<ProgrammableFlashToken>]>`. Pure
    slice functions `pool_insert` (coalesces with predecessor and successor,
    hands the token back when full) and `pool_take(addr, len)` (exact range
    out of one entry, leftovers stay, refuses when a mid-range split needs a
    slot and there is none). `FlashBank::{new(region, slots, cap), insert,
    take, with_bytes_at, for_each_range, start_addr, end_addr}`; all but
    `new` and the bounds are `pub(crate)`. New `FlashToken::{addr, end_addr}`.
    `into_programmable(self, &dyn FlashPoolCapability)` is `pub`;
    `into_programmable_internal` and `KernelFlashPoolCapability` are
    `pub(crate)` for the kernel's own use.
  - `capabilities::FlashPoolCapability`: needed for `FlashBank::new`,
    `into_programmable`, `SequentialProcessLoaderMachine::new` and
    `Process::release_flash`. Boards pass
    `create_capability!(ProcessManagementCapability, FlashPoolCapability)` to
    `ProcessLoaderSequentialComponent` (all 16 boards using it were updated);
    `process_loader_sequential_component_static!` allocates the pool,
    `NUM_PROCS + 3` slots (see Decisions).
  - Loader (`process_loading.rs`): at boot the cursor walks flash; TBF
    objects that do not become binaries (padding, disabled, parse errors),
    binaries rejected by the checker / with no slot / blocked by a newer
    version / failing `ProcessStandard::create`, and whatever is left when
    the scan ends all go to the pool. `discover_process_binary`,
    `load_process`, `ProcessBinary::create`, `ProcessStandard::create` return
    the token on every error path. The by-address scan
    (`scan_flash_for_process_binaries`, `compute_new_process_binary_address`,
    `compute_padding_requirement_and_neighbors`,
    `check_if_within_flash_bounds`) is replaced by
    `find_space_in_unused_range`, which walks TBF objects inside each pool
    range through the pool's tokens (`check_flash_for_new_address` keeps its
    signature). New `take_unused_flash(addr, len)`, `return_unused_flash`,
    `load_new_process_binary(token)`.
  - Dynamic binary storage: `setup` takes the new app's range out of the pool
    into `app_flash`; every flash write goes through
    `begin_write(addr, len)` (token = `app_flash` if it covers the write,
    else that exact range from the pool, else the write is REFUSED) and
    `end_write()` (in `write_done`); `load` moves `app_flash` to the loader;
    abort/failure paths return it to the pool. `unload` returns the removed
    process's flash to the pool via `Process::release_flash`, which is what
    makes `uninstall` able to write it.
  - `ProcessStandard`: `flash_header: MapCell<ReadOnlyFlashToken>`,
    `flash_app: MapCell<ProgrammableFlashToken>`, plus
    `flash_start_addr` / `flash_non_protected_start_addr` / `flash_end_addr`.
    `pub(crate) take_flash_app()` / `return_flash_app(token)` exist for phase
    4 and are unused (`#[allow(dead_code)]`); they are inherent methods, so
    phase 4 must still expose them through `dyn Process` (as was done for
    `release_flash`) for the app flash driver capsule. `reset()` fails if
    either token is away -- that is the ONLY guard today; [split-sections]
    (phase 5) must make the scheduler respect it.
  - Builds: the six listed boards + `qemu_rv32_virt-test-ci`; `make allcheck`
    clean (nothing known broken).
  - Miri: 24 tests pass under Stacked and Tree Borrows (4 new pool tests in
    `process_flash::miri_tests`: coalesce, take/split, full pool, other
    region; 2 placement tests in `process_loading::miri_tests`; the alias
    test is deleted).
  - Size (`.text`, `llvm-size -A`): an386 apploader 77028 -> 78764 (+1736);
    nrf52840dk-dynamic-apps-and-policies 169232 -> 171056 (+1824). RAM: 12 B
    per pool slot, +3 words and 2 cell tags per process.
  - For phase 4: the three `TODO(strict-prov): [flash-hil]` markers in
    `dynamic_binary_storage.rs` (`writing` field, `write_buffer`,
    `write_done`) are exactly where the token must start travelling to the
    driver. `writing` currently parks the WHOLE `app_flash` token for an app
    write; phase 4 should split off just `[physical_address, +length)`.
    Read "page granularity" under Design questions first.
- Phase 4 ([flash-hil] scratch, [send-to-writer], [appflash-take]): DONE for
  the representative boards. Every write of app flash on an386-apploader,
  microbit_v2-test-dynamic-app-load, nrf52840dk-test-dynamic-app-load and
  nrf52840dk-dynamic-apps-and-policies is made by a driver that holds the
  token for the range, through a pointer from that token; the token comes
  back in the completion callback.
  NOT run: anything but compilation and Miri. The an386 path (RAM token
  driver + dynamic storage) is what the coordinator's QEMU suite exercises
  first. The nRF NVMC token path (page rewrite), `MuxTokenFlash`, the
  grow/trim logic in dynamic storage (only active with a page-granular
  driver) and the app flash driver's token path have ONLY been compiled.
  No clippy run.
  - New HIL `kernel::hil::token_flash::{TokenFlash, TokenFlashClient}`
    (alongside `hil::flash` / `hil::nonvolatile_storage`, which are
    untouched): `write_token(token: ProgrammableFlashToken, offset, buffer:
    &'static mut [u8], length) -> Result<(), (ErrorCode, token, buffer)>`,
    `write_token_done(result, token, buffer, length)`,
    `write_granularity() -> usize`, `set_token_client`. Contract in the
    module docs (driver touches only the token's range; every erase unit
    the write overlaps must lie inside the token, else INVAL).
  - `start_write(fence)` / `finish_write(fence)` are called by the DRIVER,
    inside `write_token`; the HIL only moves `Programmable` tokens. New safe
    helpers on `WritingFlashToken`: `write_volatile_bytes(offset, &[u8])`,
    `write_volatile_word(offset, u32)`, `read_volatile_bytes(offset, &mut
    [u8])` (bounds-checked; Miri-tested).
  - Drivers: `chips/nrf52/src/nvmc.rs` (`impl TokenFlash<'static> for Nvmc`,
    blocking page read-modify-erase-program, callback from the existing
    deferred call, needs `set_token_page_buffer(&'static mut NrfPage)` from
    the board; granularity 4096) and board-local
    `qemu_arm_mps2_an386-test-apploader/src/ram_token_flash.rs`
    (`RamTokenFlash<'a, F: DmaFence>`, granularity 1, holds no pointer or
    address at all). The an386's by-address `RamNonvolatileStorage::new_at`
    alias of app flash is gone (`AddressMode::Absolute` removed).
    `capsules_core::virtualizers::virtual_token_flash::{MuxTokenFlash<N>,
    TokenFlashUser<N>}` routes callbacks for N users, no queue (BUSY).
  - Dynamic binary storage is generic over `F: TokenFlash` (was
    `NonvolatileStorage`); `writing` field replaced by `in_flight:
    OptionalCell<bool>`; `begin_write` returns `(token, offset)`, rounding
    the write out to the driver's granularity and growing `app_flash` from
    the pool when a page reaches outside it (`grow`); `load` trims it back
    (`trim_app_flash`). `components::dynamic_binary_storage` no longer builds
    a `NonvolatileToPages` (`NVPages<F>` is now just `F`).
  - [appflash-take]: `capabilities::ProcessFlashTakeCapability`;
    `Process::{take_programmable_flash, return_programmable_flash}(.., cap)`
    (defaults: `None` / `Err(token)`), same names on `ProcessId`. `AppFlash`
    keeps its constructor; `set_token_flash(&dyn TokenFlash, &dyn
    ProcessFlashTakeCapability)` switches it to the token path (only the
    microbit dynamic board calls it; `boards/microbit_v2` and anything else
    using `AppFlash` still writes by address -- one `TODO(scratch)` in
    `app_flash_driver.rs`).
  - Builds: the six listed boards; `make allcheck` clean.
  - Miri: 26 tests pass under Stacked and Tree Borrows (2 new in
    `process_flash::miri_tests`: `token_travels_to_driver_and_back` = pool
    -> holder -> `TokenFlash` driver writing through the `Writing` token ->
    callback -> pool, with a neighbouring token borrowed throughout;
    `writing_token_word_write`).
  - Size (`.text`, `llvm-size -A`): an386 apploader 78764 -> 79252 (+488).
    nrf52840dk-dynamic-apps-and-policies 171056 -> 172112 (+1056; includes
    dropping one `NonvolatileToPages` instance). RAM on the nRF boards: one
    4096 B `NrfPage` for the NVMC token path replaces the one the dynamic
    storage's `NonvolatileToPages` had (net 0). On microbit dynamic,
    `AppFlash` still owns its legacy `NonvolatileToPages` + page buffer,
    now idle (4 KiB that a real conversion would drop).
  - For phase 5:
    - The hook is `ProcessStandard::has_all_flash()` (false while
      `flash_app` is with a writer). Nothing but `reset()` consults it yet.
      On the nRF the app flash write is SYNCHRONOUS inside the `command`
      syscall and the token only comes back in the NVMC's deferred call, so
      the check must be in the `do_process` loop (before every
      `switch_to`), not only when the scheduler picks a process: a
      scheduler whose `continue_process` ignores pending deferred calls
      would resume the process straight after the syscall.
    - "Process does not run while a section is away" IS compatible with the
      app flash driver: the process is waiting for an upcall that is only
      scheduled after `return_programmable_flash` (see
      `AppFlash::write_token_done`). It does delay the process's other
      upcalls (alarms) for the duration of the write.
    - A process that faults while its token is away: `try_restart` ->
      `terminate` -> `reset()` fails (FAIL) and the process is left
      Terminated; nothing retries when the token returns.
      `return_flash_app` is where a deferred restart would be triggered.
    - `ProcessId::return_programmable_flash` finds the owner by flash range
      over the whole process array, so it works for a stale `ProcessId`.
    - [allow-ro-enter]: `AppFlash::copy_and_write` now ends its
      `ReadOnlyProcessBuffer::enter` before it takes the token, so that
      borrow and the write never overlap.
    - [ctx-switch-borrow] must cope with `flash_app` being absent (refuse to
      switch), since [appflash-take] really does empty the cell now.

- Phase 5 ([split-sections], [ctx-switch-borrow], [allow-ro-enter]): DONE
  for cortex-m and riscv; x86 only takes the borrow (one `TODO(scratch)` in
  `arch/x86/src/boundary/boundary_impl.rs`).
  NOT run: anything but compilation and Miri. In particular the context
  switch change (new asm operand on v7m / v6m / riscv, SVC decode through the
  flash slice on cortex-m), `ready()` gating, and the deferred restart have
  only been compiled; the coordinator's QEMU suites are their first run. No
  clippy, no rustfmt.
  - [split-sections]: no new state. `ProcessStandard::ready()` is
    `state-ready && has_all_flash()`. Every in-tree scheduler picks by
    `ready()`, and `Kernel::do_process` already asks `ready()` at the top of
    its loop, i.e. before every `switch_to` -- so `kernel.rs` is unchanged.
    State, task queue and the syscall return value (already written to the
    process's stack/registers by `handle_syscall`) are untouched while the
    token is away; `enqueue_task` still accepts upcalls. `switch_to` itself
    also refuses (returns `None`) if a token is missing.
    Deferred restart: `restart_pending: Cell<bool>`; `try_restart` / `start`
    set it instead of calling `reset()` when flash is away (process stays
    `Terminated`), `return_flash_app` runs `reset()` when the token is back.
  - New in `process_flash.rs`: `FlashTokenCell<M>` (a `RefCell<Option<token>>`
    wrapper: `with(|Option<&token>|)` is shared and nests, `take`/`put` fail
    while lent; aliases `ReadOnlyFlashTokenCell`/`ProgrammableFlashTokenCell`)
    -- `ProcessStandard::flash_header`/`flash_app` are now these, not
    `MapCell`s. `with_joined_bytes(&a, &b, f)` lends two adjacent tokens as
    ONE `&[u8]`. `FlashToken::with_process_slice` lends a token's range as
    `&ReadableProcessSlice` (cells) straight from the root pointer.
    `lend_flash_buffer(cell, addr, len, f)`.
  - [ctx-switch-borrow]: `UserspaceKernelBoundary::switch_to_process` has a
    4th argument `process_flash: &[u8]` (all of the process's flash: header
    token + programmable token joined, borrowed through both cells for the
    whole call). `CortexMVariant::switch_to_user` has a 3rd argument
    `process_flash: *const u8` (all 7 variant crates + v7m + m0 edited), which
    becomes `inout("r4") process_flash => _` on the `asm!` block; riscv:
    `inout("x11") process_flash.as_ptr() => _`. Cortex-M reads the `svc`
    instruction with `process_flash.get(pc - 2 - base ..)` (safe) instead of
    `ptr::read((yield_pc as *const u16).sub(1))`; a saved PC outside the
    process's flash is now a `Fault`.
    `memop` ops 4/5/8/9 build their flash `CapabilityPtr`s with
    `ptr::without_provenance` instead of `usize as *const _`.
  - [allow-ro-enter]: `Process::with_flash_buffer(addr, len, &mut dyn
    FnMut(&ReadableProcessSlice)) -> FlashBufferLend {Lent, NotFlash, Away}`
    (default `NotFlash`). `ReadOnlyProcessBuffer::enter` asks it first:
    `Lent` -> the closure ran on bytes lent through `flash_app`; `Away` ->
    `Err(process::Error::AlreadyInUse)`; `NotFlash` (RAM, empty buffers,
    processes without tokens) -> the old `self.ptr` path. The shared body is
    `processbuffer::enter_readonly` (pub(crate), testable without a kernel).
  - Builds: the six listed boards; `make allcheck` clean. `allcheck` does NOT
    compile target-gated asm (it missed a wrong cortex-m0 signature), so I
    also built one board per arch variant touched: raspberry_pi_pico (m0+),
    qemu_arm_mps2/an385 (m3), teensy40 (m7), raspberry_pi_pico_2 (m33),
    qemu_i486_q35 (x86), opentitan/earlgrey-cw310 and esp32-c3-devkitM-1
    (riscv). Nothing known broken.
  - Miri: 30 tests pass under Stacked and Tree Borrows (4 new in
    `process_flash::miri_tests`: `token_cell_lends_shared_and_refuses_take_
    while_lent`, `joined_bytes_cover_both_tokens`, `process_slice_from_cells`,
    `read_only_allow_buffer_in_flash` = lend through the token, nested enter,
    `AlreadyInUse` while a writer has the token and again fine after, `take`
    refused inside `enter`, RAM fallback). They exercise `enter_readonly` +
    `lend_flash_buffer`, NOT `ReadOnlyProcessBuffer::enter` itself (needs a
    `Kernel` and a `dyn Process`; no mock exists).
  - Size (`.text`, `llvm-size -A`): an386 apploader 79252 -> 80804 (+1552):
    about +816 for the `enter` lend (it is generic and inlined into every
    capsule call site), +44 for the bounds-checked SVC decode, the rest
    (~690) is token cells, the switch borrow, `ready()`, deferred restart and
    `with_flash_buffer`. nrf52840dk-dynamic-apps-and-policies 172112 ->
    175276 (+3164; more `enter` call sites). RAM: +1 byte per process
    (`restart_pending`), cells same size as before. The `size` tool's `text`
    for an386 jumped 77868 -> 81964 only because `.storage` padding crossed
    a page.
  - Per-switch cost: two `RefCell` borrow/release pairs, one adjacency check,
    one register load. Per syscall (cortex-m): one subtraction + bounds check
    for the SVC decode. Per `ready()`: two flag loads. Per read-only `enter`,
    RAM buffers included: one `dyn Process` call + two compares.
  - For phase 6: tokens from `from_static_slice` (every board still on
    synchronous `load_processes`, e.g. imix) lend flash-backed read-only
    buffers as cells too; under Stacked Borrows that is the same retag
    failure as master's `test_transmute_from_immutable_slice` (checked with
    a throwaway test: SB fails, TB passes). It goes away with the hatch.

- Phase 6 (boards, synchronous loader, hygiene): DONE for the representative
  set; `from_static_slice` is KEPT as a `TODO(scratch)` shim (46 unconverted
  call sites; see "from_static_slice survey" under Design questions).
  NOT run: anything but compilation, clippy, rustfmt and Miri. In particular
  the x86 bounds macro was only checked by disassembly (see Gotchas), and the
  converted synchronous boards (`qemu_i486_q35`, `qemu_rv32_virt`,
  `nordic/nrf52840dk`, `hifive1`) have never booted with this change. If the
  coordinator's rv32 suite uses `qemu_rv32_virt-test-ci` it does NOT cover
  the synchronous path at all; plain `boards/qemu_rv32_virt` would.
  - x86: `x86::support::linker_region_bounds` (`arch/x86/src/support.rs`),
    same contract and host fallback as the cortex-m / riscv macros.
  - Synchronous loader: new `kernel::process::load_processes_from_token(
    kernel, chip, app_flash: ReadOnlyFlashToken, app_memory: &'static mut
    [MaybeUninit<u8>], fault_policy, cap) -> Result<ReadOnlyFlashToken,
    ProcessLoadError>`; the `Ok` value is the unscanned tail of app flash.
    `load_processes(.., &'static [u8], &'static mut [u8], ..)` is now a thin
    shim over it (the only caller of `from_static_slice`).
  - Boards converted to claim app flash + pass a token to the synchronous
    loader: `qemu_i486_q35` (x86), `nordic/nrf52840dk` (cortex-m),
    `hifive1` and `qemu_rv32_virt` (riscv). Their `_sapps`/`_eapps`/
    `_sappmem`/`_eappmem` extern declarations are removed.
  - App memory: every board that claims app flash (these 4 + the 16 on the
    loader component) now gets app RAM from `claim_linker_region_mut!`;
    `SequentialProcessLoaderMachine::new` and
    `ProcessLoaderSequentialComponent::new` take `&'static mut
    [MaybeUninit<u8>]`. No `_sappmem` extern is left on those 20 boards.
  - imix: stale storage-overlap SAFETY text/TODO replaced. No board-level
    `TODO(strict-prov)` of any kind is left (`grep` is empty outside these
    notes); the only `TODO(strict-prov)` were the two this phase turned into
    `TODO(scratch)`.
  - Hygiene: `cargo fmt` (whole workspace; phase 5 had not run it), `make
    allcheck` clean, `make clippy` clean after fixing 8 findings (6 from
    earlier phases: doc-paragraph length x5 incl. one in `components`,
    needless lifetime, `chunks_exact` in the NVMC token path; 2 mine: missing
    SAFETY tag, `map().unwrap_or_else()` on the four boards). A trait doc
    comment that phase 1 had accidentally glued onto `ProcessName` is back on
    `trait Process`.
  - Builds (all `make -C boards/...`, zero warnings): the 8 boards in the
    phase-6 task list, `hifive1`, `raspberry_pi_pico`,
    `opentitan/earlgrey-cw310`, `microbit_v2`, and every other board whose
    `main.rs` was touched for the app-memory claim (qemu_rv32_virt-test-ci,
    -syscall-return-test, qemu_rv32_virt-tutorial, apollo3/lora_things_plus,
    makepython-nrf52840, nrf52840dk hotp / thread tutorials, nrf52840dk
    test-appid-{sha256,tbf,ecdsap256}, test-invs). Nothing known broken.
  - Miri: 30 tests pass under Stacked and Tree Borrows (no new tests: the
    synchronous loader needs a `Kernel` and a `Chip`, no mock exists).
  - Size: see the table in "State of the scratch build".

## Decisions

(append: `- [phase N] decision -- why`)

- [phase 1] Header shape: one lifetime-free `TbfHeader` storing `TbfSpan`
  (u32 offset + u16 len from TBF start) per variable field; accessors take the
  TBF bytes -- smallest diff, no second header type, no re-parse per access.
  Fixed addresses are now parsed eagerly (8 bytes, no span needed).
- [phase 1] Package name is re-validated as UTF-8 on every access --
  `libraries/` may not use `from_utf8_unchecked`, and the bytes passed in are
  not provably the ones that were parsed.
- [phase 1] Process name API: closure in the trait, `ProcessName` Display/Eq
  wrapper as an inherent method on `dyn Process` with the OLD name
  `get_process_name()` -- every `{}` and `== name` call site (process console,
  printer, fault policies, boards) compiled unchanged. Only 3 sites needing the
  bytes were rewritten (ipc discover, process_info_driver, KernelInfo).
- [phase 1] Checker handoff: split the integrity range off the FRONT of the
  binary's one token in place (`split_off_front`), leaving the binary holding
  the footers, rather than giving `ProcessBinary` two permanent tokens --
  `ProcessStandard::create` splits at a different offset (protected size).
- [phase 1] Credential data (signature/hash, in the footers, NOT in the
  integrity range) is passed to `check_credentials` as a transient `&[u8]`;
  both real checkers already copied it into their own buffer synchronously.
- [phase 1] Digest boundary: copy through a RAM chunk and `add_mut_data`. Only
  option that is sound, needs no `unsafe` in capsules, and no HIL change.
- [phase 1] `AppIdAssignerNames<F: Fn(&'static str) -> u32>` became
  `Fn(&str) -> u32`; boards' `fn crc(s: &'static str)` / casts were sed-ed
  (tree-wide, mechanical).

- [phase 2] [two-sections]: accept that the TBF footers (and the accepted
  credential's bytes) are in the programmable section; documented on
  `ProcessStandard::flash_app`. A third read-only footers token would cost a
  third cell + a third split/merge in `create`/`release_flash`, and make the
  programmable section non-contiguous with the end of the process for no
  reader: nothing in the kernel reads footers after loading, and
  `AcceptedCredential` is a copy. The cost of accepting: the credential in
  flash can be rewritten by the app through the app flash driver, so it only
  means something until the next reboot's check (which is the real check).
- [phase 2] [flash-addrs]: three `usize` fields. `flash_start()` still
  returns a pointer taken from the header token when it is present (the MPU
  and the entry-point `CapabilityPtr` want provenance), and
  `ptr::without_provenance(addr)` otherwise.
- [phase 2] Both process tokens are in `MapCell`s, the read-only one too:
  it is the only way to get the header's flash back out of a process on
  removal, because a `ProcessStandard` is never dropped.
- [phase 2] `ProcessStandard::create` splits the token LAST (right before
  the struct is written) instead of first, so every earlier error path
  returns the binary's token whole and no merge is needed; the one later
  failure takes both tokens back out of the struct's cells and merges them.
- [phase 3] The pool means "unowned", not "free": it also holds binaries
  that are installed but not loaded. Free space is found by parsing TBF
  headers inside pool ranges (padding apps, and everything after the end of
  the TBF list). See Design questions.
- [phase 3] Pool size `NUM_PROCS + 3`, not `NUM_PROCS + 1`: the number of
  maximal unused ranges is at most (tokens out of the pool) + 1, and during
  a dynamic install the tokens out are up to NUM_PROCS processes + the new
  app's flash + one range borrowed for a padding-header write.
- [phase 3] Pool full => the token is dropped (range leaked until reboot)
  with a debug message; `take` that would need a slot fails cleanly instead
  (`setup` returns NOMEM). No panic anywhere.
- [phase 3] The pool storage is a slice in a `MapCell`, owned by the loader
  (not a board-level object, not const-generic), so neither the loader nor
  dynamic binary storage grew a const parameter. Pool operations are
  `pub(crate)`; only construction and `into_programmable` take the
  capability.
- [phase 3] One capability struct with two traits per board
  (`create_capability!(A, B)`) rather than a new constructor argument.
- [phase 3] Removed processes give their flash back through a new
  `Process::release_flash(&dyn FlashPoolCapability)` trait method (default
  `None`), only in `Terminated`/`Faulted`.
- [phase 3] Padding/erase writes are clipped to their logical target
  (`min(BUF_LEN, padding_app_length)`, and the end of the app being
  uninstalled). Upstream writes a full 4096-byte buffer for every 16-byte
  padding header and erases up to 4095 bytes past the end of an uninstalled
  app; with tokens those are writes outside the range being held, and the
  pool refuses them.
- [phase 3] Placement policy changed slightly from upstream: lowest-address
  free run that fits (runs of padding apps, or the tail), exact fits allowed,
  and a spot is skipped if a leftover is too small (< 16 B) for a padding
  header. Upstream only looked between/after non-padding TBFs.

- [phase 4] HIL shape: one write call that moves `(ProgrammableFlashToken,
  offset, &'static mut [u8], length)` down and gets `(result, token, buffer,
  length)` back; errors return the token synchronously. No read and no erase
  operation: reads are borrows through tokens, and the only erase user
  (uninstall) already "erases" by writing 0xFF buffers.
- [phase 4] The DRIVER calls `start_write`/`finish_write` and owns the
  fence; tokens cross the HIL in `Programmable` mode in both directions.
  Reasons: the fence type is arch-specific (the NVMC builds
  `cortexm4f::dma_fence::CortexMDmaFence` itself; the board-local RAM driver
  is generic over `F: DmaFence`, like the virtio drivers), and
  `finish_write`'s precondition ("the hardware is done, observed by an MMIO
  read") can only be discharged where the READY register is. Both drivers
  are blocking, so the token is `Writing` only inside `write_token`; between
  completion and the deferred callback the driver just stores a
  `Programmable` token.
- [phase 4] PAGE GRANULARITY: the caller rounds, the driver refuses. The
  token handed to a driver must cover every erase unit the write overlaps
  (`write_granularity()`), and the driver may erase and restore bytes of the
  token's range outside the write, but never touches anything outside the
  token. Dynamic storage therefore takes page-rounded ranges from the pool
  and GROWS the new app's token with the rest of a shared page when the pool
  has it; if any byte of a page it must erase belongs to a process or
  process binary, the write is refused (NOMEM). Rejected: "the driver
  restores the neighbours' bytes" (see Design questions for why), and
  program-without-erase (a padding header is later overwritten by an app
  header: needs 0->1).
- [phase 4] The WHOLE holding token plus an offset goes to the driver, not
  a token split to exactly the bytes (or pages) written. An exact split
  needs a three-way split and two merges per write, and two more cells in
  the holder for the leftovers; nobody borrows the rest of `app_flash` (or
  of a process's section) during a write anyway. Cost: the driver is
  trusted with more flash than it needs for this write.
- [phase 4] Safe volatile accessors on `WritingFlashToken` so that a
  memory-mapped driver needs no `unsafe` for the data path. They are sound
  for Rust (sole token, cannot be borrowed, `UnsafeCell` provenance); what a
  bus write to flash does when the controller is not in write mode is the
  chip's business.
- [phase 4] NVMC: the token path is a second, parallel entry into the same
  driver (own client slot, shares `state` and the deferred call, BUSY if a
  by-page operation is pending). It gets its scratch page from the board
  (`set_token_page_buffer`) because the by-page HIL has the client own the
  page buffer and a token write has no such buffer.
- [phase 4] `MuxTokenFlash` has no queue: BUSY and the token goes straight
  back. A queue would have to store tokens, i.e. be one more owner.
- [phase 4] [appflash-take]: the capsule takes the process's whole
  programmable section, at the moment the write STARTS (not when it is
  queued behind another app's write), and returns it before scheduling the
  upcall. The return is addressed by flash range, not by `ProcessId`.
  `AppFlash` holds the capability as `&'a dyn ProcessFlashTakeCapability`
  so the type did not become generic (boards pass `&UnitStruct`).
- [phase 4] `AppFlash` keeps the by-address path for boards that do not
  call `set_token_flash` (imix, plain microbit_v2: their flash drivers have
  no token path). Converting them is phase 6 material.

- [phase 5] [split-sections]: "not ready", not a new `State`. `ready()` is
  the one question both the schedulers and the `do_process` loop already
  ask, so the whole feature is one `&& has_all_flash()`. A new
  `State::FlashAway(prev)` (like `Stopped(prev)`) would need every `match` on
  `State` in kernel, capsules and the process console to grow an arm, and a
  restore step on return.
- [phase 5] `StoppedExecutingReason::NoWorkLeft` is what the scheduler is
  told when a process stops because its flash left mid-timeslice. No new
  reason; no in-tree scheduler would act differently.
- [phase 5] Deferred restart is a flag on the process, consumed in
  `return_flash_app`. Only for `Terminated` processes that asked to
  (re)start; an explicit `terminate` while the token is away stays
  terminated.
- [phase 5] Token cells are `RefCell<Option<token>>` behind a 4-method
  wrapper with only `try_borrow*` (no panic path): lending had to become
  shared and nestable (two flash-backed buffers entered at once, the panic
  path printing a process name during a switch, `enter` inside a header
  borrow), and "take while lent" had to be an error, not a debug-assert
  panic / silent `None` as with `MapCell`.
- [phase 5] The context switch gets ONE `&[u8]` over all of the process's
  flash (`with_joined_bytes`), not two slices or two pointers: one argument
  through the trait, one register in the asm, and the arch can index it by
  `pc - base`. Two nested `with_bytes` would also have worked but hands the
  arch two ranges to search.
- [phase 5] The pointer enters the asm as an explicit-register operand the
  template never reads (`inout("r4") ptr => _`), reusing a register that was
  already a clobber and is overwritten by the first instruction that loads
  process registers: no template change, at most one register load.
- [phase 5] `&[u8]` (not `*const u8` + len, not a new `ProcessFlash<'_>`
  type) crosses the `UserspaceKernelBoundary` trait. It lets Cortex-M decode
  the SVC with safe slice indexing. Cost: see Design questions ("the slice
  is a promise to LLVM").
- [phase 5] Cortex-M: a saved PC outside the process's flash is a fault.
  Upstream reads `*(pc - 2)` wherever it points. With an MPU the process
  cannot execute from RAM anyway; without one (or for a process that copies
  code to RAM) this is a behavior change.
- [phase 5] [allow-ro-enter]: the buffer keeps `(ptr, len, pid)`; `enter`
  asks the process on every call and the process classifies by address.
  Rejected: tagging the buffer "in flash" at allow time (no spare field
  without growing every `ReadOnlyProcessBuffer`; would save the dyn call for
  RAM buffers -- probably what a real design wants, see sizes).
- [phase 5] A read-only buffer that touches the process's flash but is not
  entirely inside the programmable section is answered `Away` (refused),
  never `NotFlash`, so the raw-pointer path can never be used on flash.
- [phase 5] x86: signature only. The naked `switch_to_user` would take a
  third cdecl argument it ignores; not worth it for scratch.

- [phase 6] Synchronous loader: token-taking SIBLING
  (`load_processes_from_token`) + the old slice entry point kept as a shim,
  rather than changing `load_processes` in place -- 50 call sites, and the
  point was to assess `from_static_slice`, not to delete it by brute force.
- [phase 6] Unused flash on synchronous-loader boards: the unscanned TAIL
  is returned to the board as a `ReadOnlyFlashToken`; flash of skipped TBF
  objects (padding, disabled, unparsable, failed `create`) is dropped inside
  the loader (leaked until reboot). Rejected: giving these boards a pool
  (`FlashBank` + slots + the `FlashPoolCapability`: RAM and code for boards
  that by definition never write app flash), and silently dropping
  everything (then nothing in the signature says flash is being leaked).
  Honest assessment: no board can DO anything with the tail today (pool
  operations are `pub(crate)`), so all four converted boards drop it; and it
  costs every board its `.unwrap_or_else(|err| ..)` idiom (see Gotchas).
  For a real design either return `()` and document the leak, or make the
  tail the seed of a board-owned pool.
- [phase 6] App memory crosses the loader API as `&'static mut
  [MaybeUninit<u8>]` (what `claim_linker_region_mut!` returns) and is turned
  into the `*mut [u8]` the loader already used internally by a pointer cast.
  Rejected: `assume_init` at the board (app RAM is NOT initialized), and
  keeping `&'static mut [u8]` (then every board needs an `unsafe` cast it
  cannot justify).
- [phase 6] x86 bounds macro uses `mov reg, offset sym` (absolute imm32,
  `R_386_32`), not `lea reg, [sym]` as `start.rs` does: same encoding size,
  and it cannot be misread as a memory operand.

## Gotchas

(append: implementation surprises, things the roadmap did not anticipate)

- [phase 1] The integrity token is not enough for a checker: the credential's
  own data lives in the footers, outside the range that moves. The roadmap
  line "the integrity part moves through AppCredentialsPolicy" misses that the
  footer must be readable during the same call (hence the extra `&[u8]`).
- [phase 1] `ProcessBinary` with a hole: while the policy has the integrity
  token, the binary's remaining token starts at `binary_end`, so every stored
  TBF offset (header spans, credential span) is off by `binary_end`. Handled
  with a `integrity_region_taken` flag (`with_package_name` yields "",
  `with_footers` rebases). Easy to get wrong; a real design wants either two
  tokens in the binary or a token type that remembers its TBF base.
- [phase 1] Nothing ties the token a policy returns to the one it was given.
  `return_integrity_region` checks adjacency + same root + length and the
  machine reports `InternalError` (binary is dropped, flash leaked). A policy
  that never calls back strands the binary AND its flash forever (before, only
  the binary struct). Relevant to [unused-flash]: the pool never gets it back.
- [phase 1] Policy wrappers (`AppCheckerCredentialsNotRequired`, x3 copies in
  boards) just forward the token; fine, but every out-of-tree policy breaks.
- [phase 1] `OptionalCell<ReadOnlyFlashToken>` works for take/set/is_some but
  not `map`/`get` (need `Copy`). To borrow a token stored in a cell you
  take -> `with_bytes` -> set. `MapCell` would avoid that; phases that put
  tokens in `ProcessStandard` cells will hit this constantly.
- [phase 1] `dyn Process` + closures: `&mut dyn FnMut(&str)` cannot return a
  value, so `map_process_name` needs an `Option<F>`/`Option<R>` dance and an
  `unreachable!()` arm. Same for `KernelInfo::with_process_name`. Every future
  "lend flash through `dyn Process`" method ([allow-ro-enter]) pays this.
- [phase 1] Kernel tests are `no_std`; `extern crate std;` inside a
  `#[cfg(test)]` module works, but Miri's leak checker rejects `Box::leak` of
  objects that become unreachable -- tests keep them in a static registry.
- [phase 1] `size`'s `text` column for an386 is page-padded by `.storage`
  (stayed exactly 77868); use `llvm-size -A` `.text` for deltas.
- [phase 1] `get_command_permissions` runs on the syscall filter path; it now
  does `with_bytes` + a bounds-checked span lookup per call. Cheap, but it is
  a per-syscall flash borrow -- [split-sections]/[ctx-switch-borrow] must make
  sure `flash_header` is never away while the process can make syscalls (it
  is the read-only token, so that should hold by construction).

- [phase 2] `MapCell::map` takes `FnOnce(&mut T)` and does not run it when
  empty, so "lend the header or tell the closure it is gone"
  (`ProcessStandard::with_header_bytes`) needs the same `Option<F>` +
  `unreachable!()` dance as phase 1's `map_process_name`.
- [phase 2] Once the header token can be absent, EVERY header accessor needs
  an answer for "flash is gone": `get_command_permissions` ->
  `NoPermsAtAll`, name -> "", writeable region -> (0, 0), storage perms ->
  `None`. They are unreachable in practice (the process is out of the
  process array) but each is a silent default someone has to choose.
- [phase 2] `ProcessAddresses::flash_integrity_end` is a `*const u8` in a
  struct that is otherwise addresses; it is derived from `flash_start()`.
- [phase 3] `[T; NUM_PROCS + K]` cannot be written in the component's
  `StaticInput` type (no `generic_const_exprs`); the component got a second
  const parameter `NUM_POOL`, inferred from what the static macro allocates.
- [phase 3] `FlashBank<'static>` would have made the pool untestable under
  Miri without leaks; it has a lifetime parameter only for the tests.
- [phase 3] The loader has ONE scan cursor shared by boot and runtime
  loading. `load_new_process_binary` used to overwrite it; with a token in
  it that would silently drop flash, so it now refuses while a scan is in
  progress.
- [phase 3] Upstream bugs/hazards met on the way (not fixed unless noted):
  `setup()` resets `process_metadata` before checking `state == Idle`;
  `setup()` returns `Ok` even when the post-padding write failed; a
  synchronous write error leaves the machine in `State::Fail` forever (and
  now strands `app_flash` with it); the old scan panicked/failed with zero
  apps or any `InvalidHeader` object in flash (gone with the rewrite); an
  `InvalidHeader` object of length 0 looks like it makes the async boot
  scan loop forever (by reading, not reproduced);
  `uninstall_with_app_handle` trusted its address argument completely (now:
  must be in the pool, so a live process can no longer be "uninstalled").
- [phase 3] `tock_cells::MapCell::map` panics on re-entry with debug
  assertions and returns `None` without them; the pool and both process
  tokens are now behind it. No re-entrant use exists today, but a `debug!`
  of a process name from inside a header borrow would be one.

- [phase 4] The flash virtualizer (`MuxFlash`/`FlashUser`) only speaks the
  by-page HIL, so on the tutorial board dynamic storage now talks to the
  NVMC directly while the isolated nonvolatile storage driver stays behind
  the mux. They are serialized only by the NVMC answering BUSY. Every layer
  between a token holder and the chip (virtualizers, `NonvolatileToPages`,
  log/KV stores if they ever sit on app flash) needs a token-carrying twin.
- [phase 4] By reading, upstream microbit_v2-test-dynamic-app-load sets TWO
  `hil::flash` clients on the bare NVMC (the flash mux for the app flash
  driver, then dynamic storage's `NonvolatileToPages`); the second wins, so
  the app flash driver never got its callbacks there. Gone as a side effect:
  dynamic storage no longer registers a by-page client.
- [phase 4] Upstream `AppFlash` checks the range of a QUEUED write against
  the buffer that was allowed at enqueue time, then writes up to 512 bytes
  of whatever is allowed when the write is dequeued: an app can queue with
  an empty buffer near the end of its flash and write past it. With the
  token path the check is against the token at write time, so this is
  closed by construction (the by-address path still has it). I dropped the
  odd `app_buffer.len() != 512` condition on the queued path while unifying
  the two copies of the code.
- [phase 4] `arch/cortex-m4` did not re-export `cortexm::dma_fence` (m4f and
  m33 do); added. The RAM driver needs a fence only because `start_write`
  demands one.
- [phase 4] Miri: a test callback must not free the `&'static mut` buffer
  it receives as an argument (protected tag); free it after the call
  returns.
- [phase 4] `SequentialDynamicBinaryStorage::write_buffer` passes
  `user_buffer.take()` + `length` down, i.e. always writes from the start of
  the underlying buffer regardless of the `SubSliceMut` window
  (pre-existing; kept).
- [phase 4] `write_token_done` carries a `Result`, the old
  `NonvolatileStorageClient::write_done` did not; the dynamic storage state
  machine has no failure transition for it, so the error is only printed.

- [phase 5] `make allcheck` is a host `cargo check`; everything behind
  `cfg(all(target_arch = "arm", target_os = "none"))` / `riscv_bare_metal`
  is skipped. A trait signature change in `CortexMVariant` passed allcheck
  with cortex-m0 broken. Changing `switch_to_user` touches 9 arch crates,
  each with a real and a mock copy.
- [phase 5] `MapCell::is_some()` is true while borrowed, `take()` inside a
  `map` is a debug-assert panic and a silent `None` in release, and a second
  `map` (nested lend) is the same. Fine for `stored_state`; wrong for
  anything lent to capsule closures.
- [phase 5] `CapabilityPtr::from(usize)` is already `null().with_addr(x)`:
  every pointer that comes out of a syscall register has NO provenance
  today. So upstream's `ReadOnlyProcessBuffer::enter` (and every RAM process
  buffer, and `state.psp as *const usize` in the cortex-m boundary)
  dereferences provenance-free or int-cast pointers. Flash-backed read-only
  buffers are now the only process-memory access in the kernel that does
  not.
- [phase 5] `memop` had four `usize as *const _` casts producing flash
  pointers that only ever go back to userspace in a register.
- [phase 5] Explicit-register asm operands need not appear in the template,
  named ones must; and an `inout(reg) x => _` on a register that was
  previously `out(reg) _` is free.
- [phase 5] The `?` inside the nested `with` closures means "token away ->
  `switch_to` returns `None`", and `do_process` turns `None` into
  `set_fault_state()`. Only the `ready()` check in front keeps a
  flash-less process from being faulted instead of skipped; a process
  implementation or kernel loop that forgets it gets a spurious fault.
- [phase 5] `take_all_flash` (process removal) had to learn that taking the
  second token can fail (lent) after the first succeeded, and put the first
  back.
- [phase 5] The process console / `ProcessPrinter` show such a process as
  `Running` or `Yielded`; nothing says "waiting for flash".

- [phase 6] x86 specifics of the bounds macro.
  - Rust `asm!` on x86 is Intel syntax, where a bare `mov eax, _sapps` is a
    LOAD from the symbol's address, not the address. With `nomem` that would
    be a silent lie (and return the first 4 bytes of app flash as a
    "pointer"). `offset` (or `lea`) is required. Checked by disassembly of
    `qemu_i486_q35`: `mov esi, 0x150000` / `mov edx, 0x210000` = `_sapps` /
    `_eapps` from `llvm-nm`. Not executed.
  - Assumes non-PIC static linking and flat segments (linker address ==
    `ds`-relative address); both hold for the only x86 target in tree (a
    custom `i486-unknown-none` JSON with no relocation model set). A PIE or
    x86_64 kernel would need `lea reg, [rip + sym]`; nothing in the macro
    contract says "addresses are absolute".
  - cfg is `all(target_arch = "x86", target_os = "none")` (the rest of
    `arch/x86` gates on `target_arch = "x86"` alone, which would try to link
    `_sapps` on an i686 host build).
  - 32-bit only, like the rest of `arch/x86`: `out(reg)` of a `*mut u8` and
    a `usize`.
  - On q35 "app flash" is plain RAM that QEMU's multiboot loader fills
    (`_sapps` is a NOBITS symbol at 0x150000), so "every byte is
    initialized" rests on QEMU zeroing RAM, and the kernel itself can write
    it (ring 0 ignores the read-only user mapping unless CR0.WP is set; not
    checked which). Same class as an386 / qemu_rv32_virt.
  - The x86 `[ctx-switch-borrow]` `TODO(scratch)` from phase 5 stands: the
    board now passes a real token, the boundary takes the borrow, the naked
    `switch_to_user` still ignores the pointer.
- [phase 6] Returning a token from the loader breaks the board idiom
  `load_processes(..).unwrap_or_else(|err| debug!(..))` (the `Ok` type is no
  longer `()`); `.map(|_| ()).unwrap_or_else(..)` is then rejected by Tock's
  clippy set (`map_unwrap_or`), so the call becomes `.map_or_else(|err| ..,
  |_unused_flash| ())`. Small, but it is 50 call sites and makes the
  conversion not a pure search-and-replace of arguments.
- [phase 6] The compiler does NOT report unused `extern "C" { static _sapps:
  u8; }` declarations (function-local or not): all four boards built with
  zero warnings before I removed them, and clippy is silent too. A mass
  conversion will leave stale symbol declarations behind unless the script
  removes them; and, worse, nothing flags a board that claims a region AND
  still has a stray `addr_of!(_sapps)` use somewhere else (opentitan).
- [phase 6] Claim-once is unchecked. `claim_linker_region!("_sapps", ..)`
  can be written twice in a board (or once in a function that runs twice);
  both invocations compile and each returns "the" region. It is covered
  only by the macro's safety contract and by `ReadOnlyFlashToken::new`'s
  ("the only token created from these cells"). `mps2_base` (claim inside a
  library `start()`) and hifive1 (inside `load_processes_not_inlined`)
  rely on "this function is called once".
- [phase 6] App memory is honestly uninitialized, and now the type says so
  up to the loader. Past that point nothing changed: the kernel hands
  process RAM to capsules as `&[Cell<u8>]`-like process slices and reads it
  as `u8` whether or not the app ever wrote it (pre-existing, and the same
  on master with `from_raw_parts_mut`). The legacy shim has to go the other
  way (`&mut [u8]` -> `&mut [MaybeUninit<u8>]`, fine).
- [phase 6] Code size of a claim vs the old symbol arithmetic: hifive1
  `.text` 67144 (legacy shim call) -> 67272 (claims + token), +128 B. The
  `asm!` outputs are opaque to the optimizer (`pure` allows merging, not
  constant folding), so `end - start`, the null check and the `isize::MAX`
  check are real code, plus two `unwrap` panic sites. The app-memory claim
  alone cost +52 B (an386 apploader) / +80 B (nrf52840dk tutorial).
- [phase 6] Correction to a phase-4 note: imix does NOT use `AppFlash`.
  The only in-tree `AppFlash` users are `boards/microbit_v2` (by address)
  and `microbit_v2-test-dynamic-app-load` (token path).
- [phase 6] Host builds (`make allcheck`, docs): the bounds macros return
  null there, the claim is `None`, and every converted board has an
  `.unwrap()` on it. Compile-only, so harmless; but a board that is ever
  RUN on a host (none in tree) cannot use the claim macros as they are.

## Design questions / feedback

(append: open questions, awkward APIs, things that look fundamentally missing)

- [phase 1] DIGEST / HIL BOUNDARY (biggest finding).
  `hil::digest::DigestData::add_data` takes `SubSlice<'static, u8>` and gives
  it back in a callback; a flash token can only lend for a closure. Scratch
  answer: copy 256 B at a time into RAM and call `add_mut_data` per chunk
  (`capsules/system/src/process_checker/{signature,basic}.rs::feed`). Costs:
  256 B RAM per checker, a memcpy of the whole binary, one digest round trip
  (deferred call for software SHA; one DMA/IRQ per chunk for hardware) per
  256 B instead of one for the whole image -- a 64 KiB app is 256 round trips.
  A real design needs ONE of:
  (a) a token-carrying buffer in the digest HIL: `add_flash_data(token:
      ReadOnlyFlashToken, range) -> Result<(), (ErrorCode, token)>` +
      `add_flash_data_done(result, token)`; i.e. a third arm in
      `SubSliceMutImmut` (`Flash(FlashSubSlice)`). Every digest/HMAC
      implementation then needs to handle it (software: `with_bytes` per
      block; hardware: pointer from the token + fence, the read-side twin of
      `start_write`). Capsules cannot build this themselves (no `unsafe`).
  (b) a kernel-provided adapter that owns a token and yields `'static`
      chunks is NOT possible soundly -- that is `as_static_slice` again.
  (c) a synchronous digest HIL (`update(&[u8])`), which software SHA could
      offer inside `with_bytes`; does not fit hardware engines.
  The same question will come back for anything else that today takes app
  flash as `&'static [u8]` (e.g. OTBN binary loading in
  `boards/opentitan/earlgrey-cw310/src/otbn.rs`, which reads app flash raw).
- [phase 1] Footers vs [two-sections]: the footers sit after `binary_end`,
  i.e. inside `flash_app`, the PROGRAMMABLE token. So the credential that
  admitted a process can be rewritten through the app flash driver, and
  `Process::get_credential()` returns a span whose bytes nobody can lend
  (no `Process` method reaches the footers; I did not add one since nothing
  reads credential data after loading). The roadmap's two sections
  (read-only header+protected / programmable rest) probably want a third:
  read-only footers -- or an explicit statement that footers are app-writable.
- [phase 1] Offsets do not carry "validated" status. A span parsed from a
  token stays meaningful only while those bytes cannot change. For
  `ProcessStandard` that holds (header is in the read-only token). For a
  `ProcessBinary` sitting in the loader's array while dynamic loading can
  still write by address/alias, it does not -- accessors are all
  bounds-checked and UTF-8 is re-checked, so it is memory-safe, but e.g.
  `binary_end` (a parsed scalar) can go stale relative to the bytes. Goes away
  once [unused-flash] removes `alias`.
- [phase 1] Should `AppCredentialsPolicy` get the whole binary token + the
  integrity length instead of a split-off token + separate footer slice? It
  would remove the "hole" state and the extra `&[u8]`, but gives the checker
  the (unverified) footers under the same token. Either is workable; the hole
  is the more error-prone of the two.
- [phase 1] Public API surface: `FlashToken::split_off_front/merge_front` and
  `ProcessBinary::with_footers/footers_offset/with_package_name` are `pub`;
  `ReadOnlyFlashToken` now appears in a trait capsules and boards implement.
  `pub header` on `ProcessBinary` is now a foot-gun (accessors need the right
  bytes) -- should become private with `with_*` methods.
- [phase 1] Not addressed: `ProcessBinary::create` returns
  `Err(ProcessBinaryError)` without the token (pre-existing; phase 2/3).
- [phase 3] "UNUSED" IS TWO THINGS (biggest finding of this phase). The
  roadmap's pool is "flash no process or binary owns". But a lot of unowned
  flash is not free: disabled apps, binaries the credential checker
  rejected, older versions blocked by a newer one, binaries that found no
  process slot, apps that were unloaded but not uninstalled. They must
  survive, and must stay where the TBF linked list says they are. Scratch
  answer: one pool; "free" is decided by reading TBF headers through the
  pool's tokens (`process_loading.rs::find_space_in_unused_range`). That
  makes the pool depend on an invariant no type enforces: every pool range
  starts at a TBF object (or in never-used flash) and holds whole TBF
  objects -- true only because tokens are split where TBF objects are, and
  because dynamic storage writes padding headers at its split points. When
  flash and pool disagree (e.g. between `setup` and `finalize` a stale
  padding header at the start of the free run still spans the new app) the
  walk stops and treats the rest as not free. Alternatives: (a) a second
  owner for installed-but-not-loaded binaries (then "free" is exactly the
  pool, but the number of tokens is bounded by the number of TBF objects in
  flash, not by NUM_PROCS); (b) tagged pool entries that only coalesce with
  the same tag (same bound problem). Either way the roadmap's
  `NUM_PROCS + 1` bound does not hold, and "padding TBF headers kept
  consistent" needs to say who checks it.
- [phase 3] PAGE GRANULARITY vs byte-range tokens ([flash-hil],
  [send-to-writer]). `NonvolatileToPages` (the nRF boards) read-modify-writes
  whole pages; a 16-byte padding header at an address that is not
  page-aligned erases and reprograms a page whose other bytes may belong to
  a live process next door. "Move the token for the range to the writer"
  does not cover what the hardware actually touches. Phase 4 needs one of:
  all app/padding boundaries page-aligned (a TBF placement rule the kernel
  does not have -- the only rule is `address % app_size == 0`), the driver
  being given the neighbours' tokens too (so the neighbour cannot run:
  [split-sections] spreading to unrelated processes), or a statement that
  rewriting identical bytes is not a write in the model (false on real
  flash for the duration of the erase).
- [phase 3] Write sizes: the dynamic storage code wrote more than it meant
  to (4096 B for a header; erase past the app end). A token-carrying HIL
  would have turned those into refused writes or, worse, forced callers to
  take tokens for flash they do not own. The scratch clips them; upstream
  should probably fix that independently of this roadmap.
- [phase 3] Process removal. There is exactly one removal path
  (`Kernel::remove_process_from_active_processes`, used by dynamic unload):
  it terminates the process and clears the slot. The `ProcessStandard`
  struct is never dropped and its RAM never reclaimed, so its tokens would
  be stranded; hence `Process::release_flash` and both tokens in cells. That
  puts a token-returning method on the public `Process` trait and leaves a
  zombie struct whose accessors must all tolerate missing flash. A real
  design wants a teardown that consumes the process (`fn destroy(&'static
  self) -> ProgrammableFlashToken`, or the kernel owning processes by value)
  -- the roadmap has "taking `flash_app` away and back" but nothing about
  taking everything away for good. Processes that merely terminate or fault
  keep their flash (they can be restarted).
- [phase 3] Stranded tokens. Before tokens, a stuck state machine cost a
  struct; now it costs flash until reboot: `State::Fail`, a policy that
  never calls `check_done`, `check()` failing with no policy, a full pool.
  Nothing can be done locally (the token is the proof; whoever has it must
  give it back). Worth a sentence in the roadmap: every asynchronous
  interface that takes a token needs a cancel/abort that returns it.
- [phase 3] The scan cursor is an owner the roadmap does not list ("a
  process binary, a live process, the pool, a checker, or a writer"): at
  boot it owns all of flash not yet scanned. So is dynamic binary storage
  between `setup` and `load`: it holds `app_flash` for seconds to minutes
  (a YMODEM transfer) while no write is in progress -- "writer" in the
  roadmap reads as the flash driver during one operation.
- [phase 3] Authority: pool operations are `pub(crate)` because both users
  are in the kernel crate. An out-of-tree loader or binary store (the
  `ProcessLoadingAsync` / `DynamicBinaryStore` traits suggest they are meant
  to exist) cannot take from the pool. Making them `pub` behind
  `FlashPoolCapability` is easy; deciding whether that one capability
  should cover "create the pool", "take any unused flash" and "make a
  read-only token programmable" is the question.
- [phase 3] Address-keyed pool API. `take(addr, len)` / `with_bytes_at`
  exist because `DynamicBinaryStore` and the app loader capsule speak
  addresses and offsets (`app_handle` is literally a flash address handed
  to userspace-facing code). It works, but every call is a search, and
  `begin_write` has to guess which token a write belongs to from its
  address. Phase 4 would be cleaner if `setup` returned, and `write` took,
  something token-shaped instead.
- [phase 3] `FlashToken` has no public "same region?" / "contains this
  address?" query; `addr()`/`end_addr()` were added and
  `ProcessStandard::return_flash_app` checks by address only.
- [phase 2] [two-sections] trade-off, for the record: see Decisions. If the
  footers ever need to be read after load (e.g. re-verification at
  restart), they are in a token that may be with a writer at that moment.
- [phase 2] Not done: `ProcessBinary` while a checker has the integrity
  region still cannot return its flash (`into_flash` gives `None` and leaks
  the footers) -- same root cause as phase 1's "hole" finding.
- [phase 4] PAGE GRANULARITY IS AN OWNERSHIP QUESTION (biggest finding).
  A flash controller erases whole pages, so the unit that is "being
  written" is the page, while tokens are split at TBF boundaries (byte
  granular: header/protected vs rest, app vs padding). The roadmap's "move
  the token for the range to the writer" silently assumes those coincide.
  Scratch rule: the writer gets a token covering whole pages or refuses.
  Consequences found on these boards:
  (a) Dynamic install fails (NOMEM from `begin_write`, then the usual
      upstream mess: `setup` still returns Ok) whenever the new app or one
      of its padding headers shares a page with a live process or a loaded
      binary. Fine when every TBF is page-aligned and a multiple of the page
      size (4 KiB+ power-of-two apps on nRF52), wrong for small apps. The
      kernel's placement rule (`address % app_size == 0`) does not know the
      page size.
  (b) The app flash driver cannot write the page that contains the
      header/protected region boundary -- i.e. the first page of every
      app -- because that page is partly under the READ-ONLY `flash_header`
      token, which by design never goes to a writer. Same for the last page
      when the app end is not page-aligned. On the micro:bit this makes the
      driver useless for apps smaller than two pages.
  (c) The holder has to know the driver's granularity
      (`write_granularity()`), and dynamic storage's "new app" token
      temporarily owns flash that is not the new app (grown pages), which
      the free-space walk in the loader then does not see.
  A real design needs to pick one:
  1. Page-aligned sections as a format/placement rule: programmable
     section starts on a page boundary (the TBF tooling would have to pad the
     protected region),
     apps are page multiples, and the loader refuses or never creates
     anything else. Then tokens and erase units coincide and "send the
     token" is the whole story. Cheapest for the kernel, but it is a TBF /
     tockloader contract change and wastes up to a page per app.
  2. Writer takes the neighbours too: to rewrite a shared page the writer
     must hold every token overlapping it -- including a process's
     read-only header token, or another process's sections. That means
     [split-sections] ("does not run while a section is away") spreads to
     unrelated processes, read-only tokens must be lendable to a writer
     under some new rule ("erase-and-restore" mode), and a holder needs a
     way to ask a process it does not own for its tokens.
  3. "Erase-and-restore is not a write": a driver contract that it may
     erase and reprogram identical contents outside its token. Rejected
     here. For Rust it is only sound if no reference to those bytes is live
     across the operation and nothing reads them meanwhile -- a global
     "nobody is inside `with_bytes` right now" argument (true today because
     flash drivers run from syscalls / deferred calls with the CPU stalled,
     false the moment a write is started from inside a borrow, which is
     exactly what the Miri round-trip test does with the neighbour). It is
     also precisely the reasoning tokens exist to replace, and the driver
     would need a pointer with provenance outside its token (the root
     pointer happens to have it -- nothing but convention stops a driver
     using `as_mut_ptr().sub(n)` today; see below).
- [phase 4] Tokens do not confine the WRITER. `as_mut_ptr()` is derived
  from the region root, so it has provenance for the whole claimed region;
  "the driver only writes its token's range" is a contract, not something
  the type or Miri enforces. The safe `write_volatile_*` helpers are
  bounds-checked, so a driver that uses only those IS confined -- an
  argument for making them the only way to write memory-mapped flash and
  dropping `as_mut_ptr` from the public API (keep `addr()` for controller
  registers).
- [phase 4] ADDRESS vs POINTER at the hardware boundary. NVMC: ERASEPAGE
  takes the page address as an integer -- `token.addr() + offset`, no
  provenance needed, the controller dereferences it. Programming is a CPU
  bus write to the flash address itself -- that needs a real pointer with
  provenance for those bytes (`write_volatile_word`). Reading back for the
  page copy also needs the pointer. A controller that takes address AND
  data through registers (not checked which of Tock's chips do) would need
  `addr()` and nothing else, and then the token is purely an ownership
  proof. The roadmap should say that drivers get BOTH: an address for
  registers and bounds-checked volatile accessors for bus writes, and never
  a raw pointer.
- [phase 4] `unsafe` in `chips/`. With the safe accessors the NVMC token
  path has exactly two `unsafe` uses: constructing the fence
  (`CortexMDmaFence::new()` is `unsafe`) and `finish_write`. The first goes
  away if the board passes the fence in (but then `Nvmc` becomes generic
  over `F: DmaFence`, which touches every nRF board's types). The second is
  inherent: only the driver knows the controller is idle. A safe
  alternative for BLOCKING, CPU-driven writers would be a closure API,
  `token.write_with(fence, |w: &Writer| ...) -> token`, where `Writer`
  offers only the bounds-checked accessors: the kernel can then issue both
  fences itself. That is still not sound in general -- "the closure
  returned" does not prove the controller finished programming -- unless
  the chip asserts it (a marker trait or capability "this controller stalls
  the CPU / I polled READY"). Asynchronous (interrupt-completed, or DMA)
  writers keep needing `unsafe finish_write`, same as `DmaSliceMut::take`.
- [phase 4] Is `DmaFence` even the right thing for CPU-driven flash writes?
  The "writer" in both converted drivers is this CPU doing volatile bus
  writes; there is no second agent whose view of memory needs ordering.
  `start_write(fence)` forced a fence type parameter into a RAM driver.
  Possibly two entry points: `start_write(fence)` for controllers that
  write on their own, and a fence-free one for volatile CPU writes.
- [phase 4] The by-address HILs can still reach app flash. `hil::flash`
  takes any page number and the NVMC turns it into a pointer with an
  int-to-ptr cast (`(page_number * PAGE_SIZE) as *const u8`, untouched: it
  serves non-app flash). Nothing stops a by-page client being configured
  onto app flash pages, and then tokens guarantee nothing. A real design
  has to bound the legacy path: e.g. the chip driver is told the claimed
  app region and refuses by-page operations inside it, or non-app flash
  gets claimed regions/tokens too (which also removes those casts).
- [phase 4] [appflash-take] lifecycle.
  - Compatible with [split-sections]? Yes, see handoff; the one thing to
    get right is that the token comes home BEFORE the upcall is scheduled.
  - Process faults / is restarted while the token is away: `reset()`
    refuses, the process stays Terminated, and no one retries. Needs a
    "restart pending until flash is back" state, or the return path must
    kick the restart.
  - Process is removed (dynamic unload) while the token is away:
    `release_flash` returns `None`, so the header token stays in the zombie
    struct forever, and when the writer finishes,
    `return_programmable_flash` finds no owner and the capsule can only
    drop the token (leak, with a debug message). A capsule cannot reach the
    pool. Needs one of: unload refuses/defers while a section is away; a
    kernel-level "return to owner, else to the pool" that capsules can
    call; or the roadmap's writer handing tokens back to whoever lent them
    through a kernel object rather than to the process.
  - Who may take? One capability lets its holder take ANY process's
    programmable section at any time. The capsule only does so on that
    process's request, but the capability does not say that. A narrower
    shape: the grant/`ProcessId` of the calling process inside `command`
    yields the token (no capability, but only "your own flash, while you
    are in a syscall").
  - Sub-range vs whole section: whole section travels (see Decisions and
    the page finding); so while one 512-byte write is in flight the whole
    programmable section, i.e. nearly all of the app's code, is unreadable
    by the kernel and the process cannot run.
- [phase 4] Nothing ties the token a driver returns to the one it was
  given (same as phase 1's policy finding). Dynamic storage keeps a flag
  (`in_flight`) to know whether a returning token is the new app's or a
  pool range, and trusts the driver. `MuxTokenFlash` trusts it too.
- [phase 4] Every async token interface needs an answer for "no client" /
  "driver never calls back": both drivers and the mux drop the token if
  there is no client to return it to. Fine as a leak, but it is the same
  stranded-token shape as phase 3's list, now one layer lower.
- [phase 4] Failure semantics are undefined: if the NVMC path fails after
  the erase, the token still comes back as `Programmable` and borrowable,
  with partly erased contents (including "restored" bytes that were not
  restored). Sound, but the holder cannot tell what it holds. Power loss
  mid-rewrite is the same problem and predates tokens.
- [phase 4] Memory-mapped only. The whole token model (root pointer,
  `with_bytes`) assumes app flash is addressable memory. Nothing here helps
  a board whose apps live behind a bus (external flash, copied to RAM).
- [phase 4] `DynamicBinaryStore` still speaks offsets/addresses; the
  token-shaped API suggested in phase 3 was not attempted. With page
  rounding it would be more awkward, not less: the caller would hold "the
  app's token" but writes need "the app's token grown to page boundaries".
- [phase 5] WHAT THE CONTEXT-SWITCH BORROW IS (biggest finding: it is
  mostly a statement, and the statement has a cost).
  Shape: `flash_header.with(|h| flash_app.with(|a| with_joined_bytes(h, a,
  |flash: &[u8]| ukb.switch_to_process(.., flash))))`, and the arch passes
  `flash.as_ptr()` into the non-`nomem` `asm!` block as an operand.
  - What it gives: (1) a process is never entered unless both tokens are
    present -- checked at the last possible moment, independent of
    `ready()`; (2) no token can be taken while the process executes -- but
    this is vacuous today: no kernel Rust runs inside the switch (read
    for cortex-m v7m; riscv and x86 going by their asm comments only). Cortex-M `generic_isr` / `systick_handler` / `svc_handler` /
    `hard_fault_handler` are asm that mask the IRQ / set a flag and return
    to the kernel thread, i.e. `switch_to_user` returns; riscv's
    `_start_app_trap` continues the same asm block; x86 returns through
    `return_from_user`. The one exception is a kernel-mode fault inside
    those stubs -> `panic!` -> process printer, which only borrows
    (shared), so it works with the new cells. (3) the "userspace reads its
    flash" access has a pointer with the right provenance to be explained
    by: the asm received it.
  - What it does not give: the MPU configuration is still built from the
    plain addresses, nothing ties it to the slice; nothing stops a
    by-address flash HIL from writing that flash meanwhile (phase 4
    finding); and LLVM learns nothing useful -- flash is a linker-visible
    region, a non-`nomem` asm block may already touch it.
  - The cost: `&[u8]` held across the asm is a promise that those bytes do
    not change while the process runs. Before, a write to a running
    process's flash was a kernel-policy bug; now it is language-level UB.
    That is the intended strengthening, but it makes the remaining
    by-address writers (legacy `hil::flash` on app pages, boards whose
    `AppFlash` has no token path, a debugger, a DMA peripheral pointed at
    flash) soundness holes instead of logic bugs. If that is too strong,
    pass `*const [u8]` (or the cells) instead of `&[u8]`: same provenance
    story, no immutability claim -- but then the Cortex-M SVC decode needs
    an `unsafe` read again.
  - Is the extra argument needed at all, or is "the borrow closure wraps
    the call" enough? For today's compilers the closure alone would do: the
    asm blocks are not `nomem`/`readonly` (audited: v7m, v6m, riscv declare
    no options; x86 calls an extern naked fn), so they may access any
    memory a Rust function could. The operand matters only for the model
    question "through which pointer?" -- without `expose_provenance` there
    is no other answer than "one that was handed in". The roadmap should
    say the operand is REQUIRED on every arch precisely because nothing
    breaks without it (x86 here is the proof: it builds and will run).
  - Two tokens, one closure: needed a helper (`with_joined_bytes`) that
    re-checks same-root + adjacency at every switch, because the two
    tokens' relationship is not in any type. A `ProcessFlash { header,
    app }` pair type, created by the split in `create` and able to lend
    "all of it" or "the app part", would make that check a construction
    invariant and would be the natural home for take/return of the
    programmable half.
- [phase 5] THE PC AND `with_addr`. The PC the process resumes at is an
  integer in the stored state (riscv/x86) or in the process's own stack
  frame in RAM (cortex-m, written with `callback.pc.addr() | 1`). The CPU,
  i.e. the asm block, turns it into an execution address; with the flash
  pointer as an operand that is "`flash_ptr.with_addr(pc)` inside the asm"
  and needs no kernel code. Where the KERNEL reads at a process-supplied
  address (cortex-m SVC decode), having a borrowed slice is better than
  `with_addr`: `flash.get(pc - base ..)` is safe and bounds-checked.
  `with_addr` on a token pointer is the right bridge only where a pointer
  must be MADE and handed on: a real capability for `CapabilityPtr` on
  CHERI (memop flash start/end, `init_fn` -- the latter already derives
  from the header token's pointer since phase 2), or RAM (below). Function
  pointers from `subscribe` arrive provenance-free and the kernel only ever
  writes their address back into the frame, so nothing to convert there.
- [phase 5] RAM IS THE SAME PROBLEM, UNSOLVED. Everything the flash tokens
  now cover has an exact RAM twin that still uses integer or
  provenance-free pointers: `state.psp as *const usize` and the frame
  reads/writes in all three boundaries, `ReadWriteProcessBuffer` and
  RAM-backed `ReadOnlyProcessBuffer` (`self.ptr` from a register),
  `set_syscall_return_value`, IPC buffers. The boundary already receives
  `accessible_memory_start: *const u8` with real provenance, so
  `accessible_memory_start.with_addr(state.psp)` is the cheap bridge there;
  process buffers would want `Process::with_ram_buffer` symmetric to
  `with_flash_buffer` (and then the `FlashBufferLend::NotFlash` arm
  disappears and `enter` has no `unsafe`). The process's RAM is also
  "borrowed by userspace" during the switch and should enter the asm the
  same way (on cortex-m `user_stack` already does, by accident).
- [phase 5] [split-sections] loose ends.
  - "Delayed, not lost" holds for upcalls and syscall return values. It
    does NOT hold for capsules reading the process's flash-backed read-only
    buffers: `enter` returns `AlreadyInUse` and each capsule does whatever
    it does with an `enter` error (most treat it as an empty buffer). E.g. a
    console write of a `const` string that is mid-way through its chunks
    when the same app's flash write is in flight gets truncated. A real
    design needs a convention ("retry on AlreadyInUse"), or the writer must
    not start while any read-only allow of that process points into the
    section (the kernel cannot know: allows live in grants), or allow-ro
    into the programmable section is refused for processes that use the
    app flash driver.
  - Whole-section granularity (phase 4) is what makes this visible: one
    512-byte write hides every `const` of the app from every capsule.
  - Removal while the token is away is still a leak (phase 4 finding);
    `restart_pending` has no cancel; a process whose token never comes back
    (stranded-token cases) is silently never scheduled again and still
    shows as runnable. A watchdog-style "flash away for too long" has no
    owner.
  - `ready()` is a `Process` trait method, so the rule is per process
    implementation. Out-of-tree `Process` impls get no enforcement; putting
    the check in `do_process` instead would need a second trait method
    (`has_all_flash`) anyway.
- [phase 5] [allow-ro-enter] shape. `dyn Process` + generic `enter<F, R>`
  forces the `Option<F>`/`Option<R>` dance once, in `enter_readonly`; it is
  tolerable there but it is paid at every monomorphized call site (+~800 B
  on an386, measured by stubbing the lend out; most of the tutorial board's
  +3164 is presumably the same, not measured separately), plus a dyn call
  per `enter` even for RAM buffers. Cheaper shapes: (a) classify at `allow` time and
  store it (a tag bit / a second buffer type `FlashReadOnlyProcessBuffer`
  inside an enum), so RAM buffers never ask; (b) make the non-generic part
  return a `&ReadableProcessSlice` guard instead of taking a closure --
  impossible through a token (`with_*` only), which is the same wall as the
  digest HIL in phase 1: closures-only lending composes badly with trait
  objects and with generic callers.
  Also: the three-way answer (`Lent`/`NotFlash`/`Away`) exists only because
  RAM still goes through the pointer; with a RAM twin it is a plain
  `Result`.
- [phase 5] Cells vs bytes. Lending flash as `&ReadableProcessSlice`
  straight from the token's root (`with_process_slice`) works under Stacked
  Borrows because a CLAIMED region is `[UnsafeCell<..>]`; so yes, the
  tokens fix master's `&[u8]` -> cells problem for flash-backed buffers --
  but only for claimed regions (not `from_static_slice`), and the generic
  `From<&[u8]> for &ReadableProcessSlice` is untouched (still fails SB).
  `&[u8]` (`with_bytes`) and the cell view of the same token coexist fine
  (both tested nested) as long as nobody writes, which the token mode
  guarantees.
- [phase 5] Other kernel reads of process flash by address: found none left
  in `kernel/` or `capsules/` after this phase (process printer / console
  print addresses only; restart does not re-parse flash; IPC is RAM).
  Still raw, outside this phase: OTBN binary loading on opentitan (phase 1
  note), boards on `from_static_slice`, and anything a board does with
  `_sapps` directly.
- [phase 6] FROM_STATIC_SLICE SURVEY (can the shim be deleted?). Yes, with
  one real exception. Grep-based; only the 4 boards above were actually
  converted and built.
  50 call sites of synchronous `load_processes` at the start of this phase
  (49 board `main.rs` + `qemu_arm_mps2/mps2_base/src/lib.rs`, which serves
  an385 and an386). ALL of them build app flash with the same
  `from_raw_parts(addr_of!(_sapps), addr_of!(_eapps) - addr_of!(_sapps))`
  idiom; none computes the region at run time, none takes it from anywhere
  but the linker script, and every arch in use has a bounds macro
  (cortex-m0/0p/3/4/4f/7/33 re-export `cortexm::support`, rv32i/rv64i
  re-export `riscv::support`, x86 as of this phase). The Python used here
  (regex over the idiom, bounds path picked from the arch crate, extern
  cleanup, `.map_or_else`) should convert the remaining 46 except items 1
  and 3 below (estimated from the grep; not run on them).
  `from_static_slice` has no other caller: no `boards/components` helper
  takes app flash as a slice (the loader component already takes a token),
  and no test in `kernel/` or `capsules/` fabricates flash through it (the
  Miri tests build tokens with `ReadOnlyFlashToken::new` over leaked cells).
  NOT mechanical:
  1. `boards/opentitan/earlgrey-cw310` -- the one real blocker. `main.rs`
     builds a SECOND `&'static [u8]` over all of app flash for
     `otbn::find_app("otbn-rsa", ..)`, which walks TBF headers itself and
     returns integer addresses; `lowrisc::rsa::OtbnRsa` (and
     `tests/otbn.rs`) later turn those into slices with `imem_start as
     *const u8` and feed them to the OTBN. So a TBF object in app flash is
     consumed by a kernel driver, by address, for the life of the system.
     The lookup itself could be a transient `with_bytes` on the token before
     it goes to the loader; the later reads need an owner the roadmap does
     not have: a token split off for a "kernel-owned TBF object" (then the
     synchronous loader must skip a hole, or be given two tokens), or a copy
     to RAM. Same shape as the digest finding (phase 1).
  2. `boards/microbit_v2` -- compiles mechanically, but its `AppFlash`
     writes app flash by address through the NVMC, so the claim's "nothing
     else accesses the region" is false unless the board is also moved to
     `set_token_flash` + the NVMC token path + a
     `ProcessFlashTakeCapability` (as the dynamic configuration was in
     phase 4).
  3. `boards/tutorials/nrf52840dk-root-of-trust-tutorial` -- no arch crate
     in its `Cargo.toml` (only `nrf52840`), so the bounds macro path needs a
     new dependency or a re-export through the chip / board library crate.
     Trivial, not regex-able. (Argues for chips re-exporting their arch's
     `support`.)
  4. `boards/qemu_arm_mps2/mps2_base` -- library crate shared by two
     boards with different cores; depends on generic `cortexm`, so
     `cortexm::support::linker_region_bounds` works, but the claim sits in a
     library function and relies on it being called once.
  Mechanical to compile, but the SAFETY comment needs per-board thought:
  5. Boards with a by-address flash user whose range is a board constant
     next to app flash: imix (`0x60000..0x80000` + `_sstorage`),
     stm32f3discovery, wm1110dev (nonvolatile storage driver),
     opentitan (TicKV through `flash_ctrl`), every nRF52 board with the
     NVMC behind a `hil::flash` client. "Nothing else accesses the region"
     is then a statement about integers in `main.rs` (see holes below).
  6. Simulator / RAM-backed "flash": qemu_i486_q35, qemu_rv32_virt,
     qemu_rv64_virt, an385/an386, litex/sim, veer_el2_sim. Linker regions
     like any other; "initialized before the kernel starts" rests on the
     simulator or loader, and the region is CPU-writable.
  7. esp32-c3 boards: app flash is SPI flash seen through the flash cache
     at `0x42100000`; `chips/esp32-c3/src/flash.rs` suspends that cache
     around flash operations. "Readable for the rest of the program" needs
     an argument there. Not investigated further.
  Outside the tree: every out-of-tree board breaks (signature), as does any
  board with its own loader built on the public pieces.
  Things the survey looked for and did NOT find: host/simulator boards that
  run as a host process, boards whose apps are not memory-mapped, boards
  computing `_sapps` at run time, boards with two app regions.
  Verdict: delete `from_static_slice` and the slice-taking `load_processes`
  together once (1) has an answer; until then one board would keep the
  hatch alive, and with it the Stacked-Borrows failure for flash-backed
  read-only buffers noted at the end of phase 5.
- [phase 6] THE SHIM'S SAFETY CONTRACT IS BREAKABLE FROM SAFE CODE.
  `from_static_slice` says "nothing may write through this token or any
  token derived from it". But `ProcessStandard::create` turns part of every
  token into a `ProgrammableFlashToken`, and `take_programmable_flash` +
  a `TokenFlash` driver (both safe, one behind a capability a board mints)
  will write through it. No board does both today (plain microbit_v2 uses
  the by-address `AppFlash`), so it is latent -- but it shows that a
  provenance restriction cannot ride along on a token type that has a
  programmable mode. Either tokens from the shim must be a distinct,
  never-programmable type (then `ProcessStandard` needs to be generic or
  hold an enum), or the shim cannot exist next to [appflash-take]. One more
  reason to delete rather than keep it.
- [phase 6] What the synchronous loader's leftover says about the model.
  The roadmap's owners list has no entry for "nobody, forever". On the ~50
  synchronous boards most of app flash ends up exactly there: dropped
  tokens. That is sound (a dropped token is flash nobody can touch through
  the token system), but it means "every byte is owned by exactly one
  token" (phase 2 invariant) is really "at most one", and it leaves the
  region open to by-address users with no token-level conflict to detect.
  A cheap way to make the leak deliberate: a `#[must_use]` on the token
  types plus an explicit `forget`-style sink (`FlashToken::abandon(self)`).
- [phase 6] REMAINING SOUNDNESS HOLES AGAINST APP FLASH (sweep of the
  representative boards; none fixed here). "Prevented?" = does the token
  model as built stop it.
  1. By-page flash HIL reaches any page. `chips/nrf52/src/nvmc.rs:353,383`
     (`(page_number * PAGE_SIZE) as *const u32 / u8` -- int-to-ptr, then
     read; erase/program by page number), `chips/sam4l/src/flashcalw.rs:
     715,796`; `stm32f303xc/flash.rs`, `lowrisc/flash_ctrl.rs`,
     `apollo3/flashctrl.rs`, `esp32-c3/flash.rs`, `qemu_virt_chip/
     pflash.rs` implement the same by-page HIL (not read line by line). Any `hil::flash` client can read, erase or program app
     flash pages. Prevented? No. Fix: the chip driver is constructed with
     (or told) the claimed app region and refuses by-page operations inside
     it; or non-app flash becomes claimed regions too and the by-page HIL
     takes tokens (which also removes the casts).
  2. Address-range capsules over (1): `capsules/extra/src/
     nonvolatile_to_pages.rs` (any address), `nonvolatile_storage_driver.rs`
     (userspace + kernel ranges are four `usize` from the board; e.g.
     `boards/imix/src/main.rs:687`, stm32f3discovery, wm1110dev),
     `isolated_nonvolatile_storage_driver.rs` (start + length from the
     board; nrf52840dk tutorials use a `storage_volume!` in kernel flash,
     test-invs an external SPI flash), `MuxFlash`/`FlashUser`, TicKV/KV
     (opentitan: moved out of app flash by #5430, still just a constant),
     `Log` (imix/nano33ble tests, on a `storage_volume!`). All correct as
     configured; nothing ties their ranges to "not app flash". The imix
     overlap #5430 fixed was exactly this, found by reading. Prevented? No.
     Fix: as (1); or the storage component takes the complement of the
     claimed region as its own claim.
  3. Legacy `AppFlash` path: `capsules/extra/src/app_flash_driver.rs:125`
     (`TODO(scratch)`), used by `boards/microbit_v2`: writes a running
     process's own flash by address through `NonvolatileToPages` + NVMC
     while the kernel holds `&[u8]` borrows of it (header, and now the
     context-switch slice). Prevented? Only on boards that call
     `set_token_flash`. Fix: delete the by-address path.
  4. `load_processes` shim / `from_static_slice` (46 boards): tokens whose
     provenance forbids writes but whose type allows them (finding above),
     and flash-backed read-only buffers lent as cells from a `&[u8]`
     (Stacked Borrows failure, phase 5). Prevented? No. Fix: delete.
  5. Second raw view of app flash: opentitan OTBN (`boards/opentitan/
     earlgrey-cw310/src/main.rs:787`, `src/otbn.rs:88`, `src/tests/
     otbn.rs:111-128`): `&'static [u8]` over the whole region plus
     int-to-ptr slices into it. Read-only, so harmless next to
     `from_static_slice`; a second claim-less alias once the board claims.
     Prevented? No (see "claim-once is unchecked"). Fix: survey item 1.
  6. Writer confinement: `WritingFlashToken::as_mut_ptr()`
     (`kernel/src/process_flash.rs`) has provenance for the whole claimed
     region (phase 4 finding). A `TokenFlash` driver can write outside its
     token. Prevented? By contract only. Fix: drop `as_mut_ptr`, keep
     `addr()` + the bounds-checked volatile accessors.
  7. Board-local RAM "flash": `qemu_arm_mps2_an386-test-apploader/src/
     ram_nonvolatile_storage.rs:101` still has `pub unsafe fn new_at(*mut
     [u8], ..)`; the board no longer points it at app flash (phase 4), but
     it is the same by-address shape. Prevented? By `unsafe` only.
  8. CPU-writable "flash" on simulator boards (an386, qemu_rv32_virt,
     qemu_i486_q35, ...): the region is RAM. The kernel never writes it
     except through tokens, and processes get it read/execute-only from the
     MPU/PMP/page tables -- IF the board enables protection; a kernel bug
     or a DMA-capable device (virtio on rv32_virt/q35) is not stopped by hardware as on real
     flash. Prevented? No more than any RAM corruption.
  9. Things looked at and found clean: `kernel/src/debug.rs` and the panic
     path (prints addresses and process state; process names come through
     the shared token-cell lend, which works while a switch holds the
     borrow); `ProcessStandard::print_full_process` and
     `capsules/system/src/process_printer.rs` (addresses only; grep finds
     no pointer casts or raw reads in either); the arch fault handlers
     (stacked frames in RAM; cortex-m SVC decode is through the lent slice
     since phase 5); `capsules/core/src/process_console.rs` (no memory or
     flash dump command; `kernel`/`process` print addresses); `memop`
     (provenance-free pointers to userspace only); the app loader capsule
     and dynamic binary storage (tokens). Not a kernel matter but worth a
     sentence in a real design: a debugger or bootloader rewriting app flash
     under a running kernel is outside the model by assumption.
