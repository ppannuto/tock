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
  - For phase 2: `ProcessBinary::create` and `ProcessStandard::create` still
    drop tokens on error. While a check is in flight `pb.flash` is ONLY the
    footers (`integrity_region_taken`); only `ProcessCheckerMachine` ever
    holds a binary in that state. The TBF footers are inside `flash_app`
    (the programmable token) -- see Design questions.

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
