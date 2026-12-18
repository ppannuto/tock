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
