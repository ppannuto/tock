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

## Decisions

(append: `- [phase N] decision -- why`)

## Gotchas

(append: implementation surprises, things the roadmap did not anticipate)

## Design questions / feedback

(append: open questions, awkward APIs, things that look fundamentally missing)
