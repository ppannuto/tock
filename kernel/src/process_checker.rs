// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! Traits and types for application credentials checkers, used to decide
//! whether an application can be loaded.
//!
//! See the [AppID TRD](../../doc/reference/trd-appid.md).

use core::cell::Cell;
use core::fmt;

use crate::ErrorCode;
use crate::config;
use crate::debug;
use crate::process::Process;
use crate::process::ShortId;
use crate::process_binary::ProcessBinary;
use crate::process_flash::ReadOnlyFlashToken;
use crate::utilities::cells::{NumericCellExt, OptionalCell};
use tock_tbf::types::TbfFooterV2Credentials;
use tock_tbf::types::TbfParseError;

/// Error from checking process credentials.
pub enum ProcessCheckError {
    /// The application checker requires credentials, but the TBF did not
    /// include a credentials that meets the checker's requirements. This can be
    /// either because the TBF has no credentials or the checker policy did not
    /// accept any of the credentials it has.
    CredentialsNotAccepted,

    /// The process contained a credentials which was rejected by the verifier.
    /// The `u32` indicates which credentials was rejected: the first
    /// credentials after the application binary is 0, and each subsequent
    /// credentials increments this counter.
    CredentialsRejected(u32),

    /// Error in the kernel implementation.
    InternalError,
}

impl fmt::Debug for ProcessCheckError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ProcessCheckError::CredentialsNotAccepted => {
                write!(f, "No credentials accepted")
            }

            ProcessCheckError::CredentialsRejected(index) => {
                write!(f, "Credential {} rejected", index)
            }

            ProcessCheckError::InternalError => write!(f, "Error in kernel. Likely a bug."),
        }
    }
}

/// What a AppCredentialsChecker decided a particular application's credential
/// indicates about the runnability of an application binary.
#[derive(Debug)]
pub enum CheckResult {
    /// Accept the credential and run the binary.
    ///
    /// The associated value is an optional opaque usize the credential
    /// checker can return to communication some information about the accepted
    /// credential.
    Accept(Option<CheckResultAcceptMetadata>),
    /// Go to the next credential or in the case of the last one fall
    /// back to the default policy.
    Pass,
    /// Reject the credential and do not run the binary.
    Reject,
}

/// Optional metadata the credential checker can attach to an accepted
/// credential.
///
/// This metadata can be used to provide context for why or how the accepted
/// credential was accepted. For example, this could be set to the index of a
/// public key that was used to verify a cryptographic signature. This value can
/// then be used by the AppId assigner to assign the correct AppId and
/// [`ShortId`].
#[derive(Debug, Copy, Clone)]
pub struct CheckResultAcceptMetadata {
    /// The metadata stored with the accepted credential is a usize that has an
    /// application-specific meaning.
    pub metadata: usize,
}

/// Receives callbacks on whether a credential was accepted or not.
pub trait AppCredentialsPolicyClient<'a> {
    /// The check for a particular credential is complete. Result of the check
    /// is in `result`.
    ///
    /// `integrity_region` must be the token that was passed to
    /// `check_credentials`.
    fn check_done(
        &self,
        result: Result<CheckResult, ErrorCode>,
        credentials: TbfFooterV2Credentials,
        integrity_region: ReadOnlyFlashToken,
    );
}

/// The accepted credential from the credential checker.
///
/// This combines both the credential as stored in the TBF footer with an
/// optional opaque value provided by the checker when it accepted the
/// credential. This value can be used when assigning an AppID to the
/// application based on the how the credential was approved. For example, if
/// the credential checker has a list of valid public keys used to verify
/// signatures, it might set the optional value to the index of the public key
/// in this list.
#[derive(Copy, Clone)]
pub struct AcceptedCredential {
    /// The credential stored in the footer that the credential checker
    /// accepted.
    pub credential: TbfFooterV2Credentials,
    /// An optional opaque value set by the credential checker to store metadata
    /// about the accepted credential. This is credential checker specific.
    pub metadata: Option<CheckResultAcceptMetadata>,
}

/// Implements a Credentials Checking Policy.
pub trait AppCredentialsPolicy<'a> {
    /// Set the client which gets notified after the credential check completes.
    fn set_client(&self, client: &'a dyn AppCredentialsPolicyClient<'a>);

    /// Whether credentials are required or not.
    ///
    /// If this returns `true`, then a process will only be executed if one
    /// credential was accepted. If this returns `false` then a process will be
    /// executed even if no credentials are accepted.
    fn require_credentials(&self) -> bool;

    /// Check a particular credential.
    ///
    /// `credentials` says what kind of credential this is and where in the
    /// TBF its data is; `credential_data` is that data (e.g. the signature),
    /// lent only for the duration of this call, so a checker that needs it
    /// later must copy it. `integrity_region` is the token for the flash the
    /// credential covers. The checker owns it for the duration of the check
    /// and borrows the bytes with `with_bytes`; it must give the same token
    /// back, in the error return or in `check_done`.
    ///
    /// If credential checking started successfully then this returns `Ok()`.
    fn check_credentials(
        &self,
        credentials: TbfFooterV2Credentials,
        credential_data: &[u8],
        integrity_region: ReadOnlyFlashToken,
    ) -> Result<(), (ErrorCode, TbfFooterV2Credentials, ReadOnlyFlashToken)>;
}

/// Whether two processes have the same Application Identifier; two
/// processes with the same Application Identifier cannot run concurrently.
pub trait AppUniqueness {
    /// Returns whether `process_a` and `process_b` have a different identifier,
    /// and so can run concurrently. If this returns `false`, the kernel
    /// will not run `process_a` and `process_b` at the same time.
    fn different_identifier(&self, process_a: &ProcessBinary, process_b: &ProcessBinary) -> bool;

    /// Returns whether `process_a` and `process_b` have a different identifier,
    /// and so can run concurrently. If this returns `false`, the kernel
    /// will not run `process_a` and `process_b` at the same time.
    fn different_identifier_process(
        &self,
        process_a: &ProcessBinary,
        process_b: &dyn Process,
    ) -> bool;

    /// Returns whether `process_a` and `process_b` have a different identifier,
    /// and so can run concurrently. If this returns `false`, the kernel
    /// will not run `process_a` and `process_b` at the same time.
    fn different_identifier_processes(
        &self,
        process_a: &dyn Process,
        process_b: &dyn Process,
    ) -> bool;
}

/// Default implementation.
impl AppUniqueness for () {
    fn different_identifier(&self, _process_a: &ProcessBinary, _process_b: &ProcessBinary) -> bool {
        true
    }

    fn different_identifier_process(
        &self,
        _process_a: &ProcessBinary,
        _process_b: &dyn Process,
    ) -> bool {
        true
    }

    fn different_identifier_processes(
        &self,
        _process_a: &dyn Process,
        _process_b: &dyn Process,
    ) -> bool {
        true
    }
}

/// Transforms Application Credentials into a corresponding ShortId.
pub trait Compress {
    /// Create a `ShortId` for `process`.
    ///
    /// If the process was approved to run because of a specific credential, the
    /// `ProcessBinary will have its `credential` filed set to `Some()` with
    /// that credential.
    fn to_short_id(&self, process: &ProcessBinary) -> ShortId;
}

impl Compress for () {
    fn to_short_id(&self, _process: &ProcessBinary) -> ShortId {
        ShortId::LocallyUnique
    }
}

pub trait AppIdPolicy: AppUniqueness + Compress {}
impl<T: AppUniqueness + Compress> AppIdPolicy for T {}

/// Client interface for the outcome of a process credential check.
pub trait ProcessCheckerMachineClient {
    /// Check is finished, and the check result is in `result`.0
    ///
    /// If `result` is `Ok(Option<Credentials>)`, the credentials were either
    /// accepted and the accepted credential is provided, or no credentials were
    /// accepted but none is required.
    ///
    /// If `result` is `Err`, the credentials were not accepted and the policy
    /// denied approving the app.
    fn done(
        &self,
        process_binary: ProcessBinary,
        result: Result<Option<AcceptedCredential>, ProcessCheckError>,
    );
}

/// Outcome from checking a single footer credential.
#[derive(Debug)]
enum FooterCheckResult {
    /// A check has started
    Checking,
    /// There are no more footers, no check started
    PastLastFooter,
    /// The footer isn't a credential, no check started
    FooterNotCheckable,
    /// The footer is invalid, no check started
    BadFooter,
    /// An internal error occurred, no check started
    Error,
}

/// Checks the footers for a `ProcessBinary` and decides whether to continue
/// loading the process based on the checking policy in `checker`.
pub struct ProcessCheckerMachine {
    /// Client for receiving the outcome of the check.
    client: OptionalCell<&'static dyn ProcessCheckerMachineClient>,
    /// Policy for checking credentials.
    policy: OptionalCell<&'static dyn AppCredentialsPolicy<'static>>,
    /// Hold the process binary during checking.
    process_binary: OptionalCell<ProcessBinary>,
    /// Keep track of which footer is being parsed.
    footer_index: Cell<usize>,
}

impl ProcessCheckerMachine {
    pub fn new(policy: &'static dyn AppCredentialsPolicy<'static>) -> Self {
        Self {
            footer_index: Cell::new(0),
            policy: OptionalCell::new(policy),
            process_binary: OptionalCell::empty(),
            client: OptionalCell::empty(),
        }
    }

    pub fn set_client(&self, client: &'static dyn ProcessCheckerMachineClient) {
        self.client.set(client);
    }

    pub fn set_policy(&self, policy: &'static dyn AppCredentialsPolicy<'static>) {
        self.policy.replace(policy);
    }

    /// Check this `process_binary` to see if its credentials are valid.
    ///
    /// This must be called from a interrupt callback chain.
    pub fn check(&self, process_binary: ProcessBinary) -> Result<(), ProcessCheckError> {
        self.footer_index.set(0);
        self.process_binary.set(process_binary);
        self.next()
    }

    /// Must be called from a callback context.
    fn next(&self) -> Result<(), ProcessCheckError> {
        let policy = self.policy.get().ok_or(ProcessCheckError::InternalError)?;
        let mut pb = self
            .process_binary
            .take()
            .ok_or(ProcessCheckError::InternalError)?;

        // Loop over all footers in the footer region. We don't know how many
        // footers there are, so we use `loop {}`.
        loop {
            let footer_index = self.footer_index.get();

            let check_result = ProcessCheckerMachine::check_footer(&mut pb, policy, footer_index);

            if config::CONFIG.debug_process_credentials {
                debug!(
                    "Checking: Check status for process {}, footer {}: {:?}",
                    pb.name(),
                    footer_index,
                    check_result
                );
            }
            match check_result {
                FooterCheckResult::Checking => {
                    self.process_binary.set(pb);
                    break;
                }
                FooterCheckResult::PastLastFooter | FooterCheckResult::BadFooter => {
                    // We reached the end of the footers without any
                    // credentials or all credentials were Pass: apply
                    // the checker policy to see if the process
                    // should be allowed to run.
                    let requires = policy.require_credentials();

                    let result = if requires {
                        Err(ProcessCheckError::CredentialsNotAccepted)
                    } else {
                        Ok(None)
                    };

                    self.client.map(|client| client.done(pb, result));
                    break;
                }
                FooterCheckResult::FooterNotCheckable => {
                    // Go to next footer
                    self.footer_index.increment();
                }
                FooterCheckResult::Error => {
                    self.client
                        .map(|client| client.done(pb, Err(ProcessCheckError::InternalError)));
                    break;
                }
            }
        }
        Ok(())
    }

    /// Find footer number `next_footer` in `footers`, which start
    /// `footers_offset` bytes from the start of the TBF.
    fn find_footer(
        footers: &[u8],
        footers_offset: usize,
        next_footer: usize,
    ) -> Result<TbfFooterV2Credentials, FooterCheckResult> {
        let mut footer_slice = footers;
        let mut current_footer = 0;
        while current_footer <= next_footer {
            let offset = footers_offset + (footers.len() - footer_slice.len());
            if config::CONFIG.debug_process_credentials {
                debug!(
                    "Checking: Current footer offset {:x}, {} bytes left",
                    offset,
                    footer_slice.len(),
                );
            }

            let parse_result = tock_tbf::parse::parse_tbf_footer(footer_slice, offset);
            match parse_result {
                Err(TbfParseError::NotEnoughFlash) => {
                    if config::CONFIG.debug_process_credentials {
                        debug!("Checking: Not enough flash for a footer");
                    }
                    return Err(FooterCheckResult::PastLastFooter);
                }
                Err(TbfParseError::BadTlvEntry(t)) => {
                    if config::CONFIG.debug_process_credentials {
                        debug!("Checking: Bad TLV entry, type: {:?}", t);
                    }
                    return Err(FooterCheckResult::BadFooter);
                }
                Err(e) => {
                    if config::CONFIG.debug_process_credentials {
                        debug!("Checking: Error parsing footer: {:?}", e);
                    }
                    return Err(FooterCheckResult::BadFooter);
                }
                Ok((footer, len)) => {
                    let slice_result = footer_slice.get(len as usize + 4..);
                    if config::CONFIG.debug_process_credentials {
                        debug!(
                            "ProcessCheck: @{:x} found a len {} footer: {:?}",
                            offset,
                            len,
                            footer.format()
                        );
                    }
                    match slice_result {
                        None => {
                            return Err(FooterCheckResult::BadFooter);
                        }
                        Some(slice) => {
                            footer_slice = slice;
                            if current_footer == next_footer {
                                return Ok(footer);
                            }
                        }
                    }
                }
            }
            current_footer += 1;
        }
        Err(FooterCheckResult::PastLastFooter)
    }

    // Returns whether a footer is being checked or not, and if not, why.
    // Iterates through the footer list until if finds `next_footer` or
    // it reached the end of the footer region.
    //
    // If this returns `Checking`, the policy holds the token for the
    // integrity region, and `process_binary.flash` is only the footers.
    // Otherwise `process_binary` is whole (unless the result is `Error`).
    fn check_footer(
        process_binary: &mut ProcessBinary,
        policy: &'static dyn AppCredentialsPolicy<'static>,
        next_footer: usize,
    ) -> FooterCheckResult {
        if config::CONFIG.debug_process_credentials {
            debug!(
                "Checking: Checking {} footer {}",
                process_binary.name(),
                next_footer
            );
        }

        let footers_offset = process_binary.footers_offset();

        if config::CONFIG.debug_process_credentials {
            let start = process_binary.flash.as_ptr() as usize;
            debug!(
                "Checking: Integrity region is {:x}-{:x}; footers at {:x}-{:x}",
                start,
                start + footers_offset,
                start + footers_offset,
                start + process_binary.flash.len(),
            );
        }

        let footer = match process_binary.with_footers(|footers| {
            ProcessCheckerMachine::find_footer(footers, footers_offset, next_footer)
        }) {
            Ok(footer) => footer,
            Err(result) => return result,
        };

        // Move the integrity region to the policy. The binary keeps the
        // footers, so the credential's data can be lent for this call.
        let Some(integrity_region) = process_binary.take_integrity_region() else {
            return FooterCheckResult::Error;
        };
        let check_result = process_binary.with_footers(|footers| {
            // The footer's data location is relative to the start of the TBF.
            let span = footer.data_span();
            let data = span
                .offset()
                .checked_sub(footers_offset)
                .and_then(|start| footers.get(start..start + span.len()));
            match data {
                Some(data) => policy.check_credentials(footer, data, integrity_region),
                None => Err((ErrorCode::FAIL, footer, integrity_region)),
            }
        });
        match check_result {
            Ok(()) => {
                if config::CONFIG.debug_process_credentials {
                    debug!("Checking: Found {}, checking", next_footer);
                }
                FooterCheckResult::Checking
            }
            Err((e, _, integrity_region)) => {
                if process_binary
                    .return_integrity_region(integrity_region)
                    .is_err()
                {
                    // The policy returned some other token.
                    return FooterCheckResult::Error;
                }
                if config::CONFIG.debug_process_credentials {
                    debug!("Checking: Found {}, error {:?}", next_footer, e);
                }
                match e {
                    ErrorCode::NOSUPPORT | ErrorCode::ALREADY => {
                        FooterCheckResult::FooterNotCheckable
                    }
                    _ => FooterCheckResult::Error,
                }
            }
        }
    }
}

impl AppCredentialsPolicyClient<'static> for ProcessCheckerMachine {
    fn check_done(
        &self,
        result: Result<CheckResult, ErrorCode>,
        credentials: TbfFooterV2Credentials,
        integrity_region: ReadOnlyFlashToken,
    ) {
        if config::CONFIG.debug_process_credentials {
            debug!("Checking: check_done gave result {:?}", result);
        }
        let Some(mut pb) = self.process_binary.take() else {
            // Nothing is being checked. The token is dropped: its flash is
            // leaked, which is safe.
            return;
        };
        if pb.return_integrity_region(integrity_region).is_err() {
            // TODO(scratch): The policy returned a token other than the one it
            // was given. Nothing in the types prevents that. The binary is
            // missing its integrity region for good; report an error and let
            // the client drop what is left (leaking the flash).
            self.client
                .map(|client| client.done(pb, Err(ProcessCheckError::InternalError)));
            return;
        }
        let cont = match result {
            Ok(CheckResult::Accept(opaque)) => {
                self.client.map(|client| {
                    client.done(
                        pb,
                        Ok(Some(AcceptedCredential {
                            credential: credentials,
                            metadata: opaque,
                        })),
                    )
                });
                false
            }
            Ok(CheckResult::Pass) => {
                // Checker ignored the credential, so we try the next one.
                self.process_binary.set(pb);
                self.footer_index.increment();
                true
            }
            Ok(CheckResult::Reject) => {
                self.client.map(|client| {
                    client.done(
                        pb,
                        Err(ProcessCheckError::CredentialsRejected(
                            self.footer_index.get() as u32,
                        )),
                    )
                });
                false
            }
            Err(e) => {
                if config::CONFIG.debug_process_credentials {
                    debug!("Checking: error checking footer {:?}", e);
                }
                self.process_binary.set(pb);
                self.footer_index.increment();
                true
            }
        };
        if cont {
            // If this errors it is an internal error. We don't have a
            // `process_binary` to signal the `client::done()` callback, so we
            // cannot signal the error.
            let _ = self.next();
        }
    }
}

#[cfg(test)]
mod miri_tests {
    use super::*;
    use crate::process_binary::ProcessBinary;
    use core::cell::UnsafeCell;
    use core::mem::MaybeUninit;
    extern crate std;
    use std::boxed::Box;
    use std::vec::Vec;

    const BINARY_LEN: usize = 16;

    /// Leak `b`, but keep it reachable from a static, so that Miri does not
    /// report it.
    fn leak<T: ?Sized>(b: Box<T>) -> &'static T {
        struct Keep(#[allow(dead_code)] *const u8);
        // SAFETY: Never dereferenced.
        unsafe impl Send for Keep {}
        static KEPT: std::sync::Mutex<Vec<Keep>> = std::sync::Mutex::new(Vec::new());
        let r = Box::leak(b);
        KEPT.lock()
            .unwrap()
            .push(Keep(core::ptr::from_ref(r).cast()));
        r
    }

    /// Build a TBF: Program header, package name "hello", 16 bytes of binary
    /// (byte `i` is `i`), and one SHA256 credentials footer whose data is 32
    /// bytes of 0xC0..
    fn tbf() -> (Vec<u8>, usize) {
        let mut tlvs = Vec::new();
        // Program header, filled in below.
        tlvs.extend_from_slice(&9u16.to_le_bytes());
        tlvs.extend_from_slice(&20u16.to_le_bytes());
        let program_at = 16 + tlvs.len();
        tlvs.extend_from_slice(&[0; 20]);
        // Package name, padded to 4 bytes.
        tlvs.extend_from_slice(&3u16.to_le_bytes());
        tlvs.extend_from_slice(&5u16.to_le_bytes());
        tlvs.extend_from_slice(b"hello\0\0\0");

        let header_len = 16 + tlvs.len();
        let binary_end = header_len + BINARY_LEN;
        let total = binary_end + 4 + 4 + 32;

        let mut tbf = Vec::new();
        tbf.extend_from_slice(&2u16.to_le_bytes());
        tbf.extend_from_slice(&(header_len as u16).to_le_bytes());
        tbf.extend_from_slice(&(total as u32).to_le_bytes());
        tbf.extend_from_slice(&1u32.to_le_bytes()); // enabled
        tbf.extend_from_slice(&0u32.to_le_bytes()); // checksum
        tbf.extend_from_slice(&tlvs);
        tbf[program_at + 12..program_at + 16].copy_from_slice(&(binary_end as u32).to_le_bytes());
        let mut checksum = 0u32;
        for word in tbf.chunks(4) {
            checksum ^= u32::from_le_bytes(word.try_into().unwrap());
        }
        tbf[12..16].copy_from_slice(&checksum.to_le_bytes());

        tbf.extend((0..BINARY_LEN).map(|i| i as u8));
        // Credentials footer: TLV type 128, format 3 (SHA256), 32 bytes.
        tbf.extend_from_slice(&128u16.to_le_bytes());
        tbf.extend_from_slice(&36u16.to_le_bytes());
        tbf.extend_from_slice(&3u32.to_le_bytes());
        tbf.extend((0..32).map(|i| 0xC0 + i as u8));
        assert_eq!(tbf.len(), total);
        (tbf, header_len)
    }

    fn binary() -> (ProcessBinary, usize) {
        let (tbf, header_len) = tbf();
        let cells: Vec<UnsafeCell<MaybeUninit<u8>>> = tbf
            .into_iter()
            .map(|b| UnsafeCell::new(MaybeUninit::new(b)))
            .collect();
        let cells: &'static [UnsafeCell<MaybeUninit<u8>>] = leak(cells.into_boxed_slice());
        // SAFETY: Initialized above, and only reachable through this token.
        let token = unsafe { ReadOnlyFlashToken::new(cells) };
        let pb = ProcessBinary::create(token, header_len, 2, false)
            .ok()
            .unwrap();
        (pb, header_len)
    }

    /// A policy that keeps the token until the test completes the check.
    struct HoldingPolicy {
        client: OptionalCell<&'static dyn AppCredentialsPolicyClient<'static>>,
        held: OptionalCell<(TbfFooterV2Credentials, ReadOnlyFlashToken)>,
    }

    impl AppCredentialsPolicy<'static> for HoldingPolicy {
        fn set_client(&self, client: &'static dyn AppCredentialsPolicyClient<'static>) {
            self.client.set(client);
        }
        fn require_credentials(&self) -> bool {
            true
        }
        fn check_credentials(
            &self,
            credentials: TbfFooterV2Credentials,
            credential_data: &[u8],
            integrity_region: ReadOnlyFlashToken,
        ) -> Result<(), (ErrorCode, TbfFooterV2Credentials, ReadOnlyFlashToken)> {
            assert_eq!(credential_data.len(), 32);
            assert_eq!(credential_data[0], 0xC0);
            assert_eq!(credential_data[31], 0xC0 + 31);
            self.held.set((credentials, integrity_region));
            Ok(())
        }
    }

    struct Done(OptionalCell<(ProcessBinary, bool)>);

    impl ProcessCheckerMachineClient for Done {
        fn done(
            &self,
            process_binary: ProcessBinary,
            result: Result<Option<AcceptedCredential>, ProcessCheckError>,
        ) {
            self.0.set((process_binary, matches!(result, Ok(Some(_)))));
        }
    }

    #[test]
    fn header_and_footers_borrow_through_token() {
        let (pb, header_len) = binary();
        pb.with_package_name(|name| assert_eq!(name, "hello"));
        assert_eq!(pb.footers_offset(), header_len + BINARY_LEN);
        pb.with_footers(|footers| assert_eq!(footers.len(), 40));
    }

    #[test]
    fn integrity_region_moves_through_policy_and_back() {
        let (pb, header_len) = binary();
        let total = pb.flash.len();

        let policy: &'static HoldingPolicy = leak(Box::new(HoldingPolicy {
            client: OptionalCell::empty(),
            held: OptionalCell::empty(),
        }));
        let machine: &'static ProcessCheckerMachine =
            leak(Box::new(ProcessCheckerMachine::new(policy)));
        let done: &'static Done = leak(Box::new(Done(OptionalCell::empty())));
        policy.set_client(machine);
        machine.set_client(done);

        assert!(machine.check(pb).is_ok());

        // The policy now owns the integrity region and can borrow it.
        let (credentials, token) = policy.held.take().unwrap();
        assert_eq!(token.len(), header_len + BINARY_LEN);
        token.with_bytes(|bytes| {
            assert_eq!(
                bytes[header_len..],
                core::array::from_fn::<u8, 16, _>(|i| i as u8)
            );
            // The credential says where its data is, relative to the TBF.
            assert_eq!(credentials.data_span().offset(), bytes.len() + 8);
        });
        assert!(done.0.is_none());

        // Pass: the machine gets the token back, looks for another footer,
        // finds none, and reports that no credential was accepted.
        machine.check_done(Ok(CheckResult::Pass), credentials, token);
        let (pb, accepted) = done.0.take().unwrap();
        assert!(!accepted);
        assert!(policy.held.is_none());
        assert_eq!(pb.flash.len(), total);
        pb.with_package_name(|name| assert_eq!(name, "hello"));

        // Check again, and accept this time.
        assert!(machine.check(pb).is_ok());
        let (credentials, token) = policy.held.take().unwrap();
        machine.check_done(Ok(CheckResult::Accept(None)), credentials, token);
        let (pb, accepted) = done.0.take().unwrap();
        assert!(accepted);
        assert_eq!(pb.flash.len(), total);
        pb.flash.with_bytes(|tbf| {
            assert_eq!(credentials.data(tbf).unwrap()[0], 0xC0);
        });
    }

    #[test]
    fn wrong_token_from_policy_is_an_error() {
        let (pb, _) = binary();
        let (other, _) = binary();

        let policy: &'static HoldingPolicy = leak(Box::new(HoldingPolicy {
            client: OptionalCell::empty(),
            held: OptionalCell::empty(),
        }));
        let machine: &'static ProcessCheckerMachine =
            leak(Box::new(ProcessCheckerMachine::new(policy)));
        let done: &'static Done = leak(Box::new(Done(OptionalCell::empty())));
        machine.set_client(done);

        assert!(machine.check(pb).is_ok());
        let (credentials, _token) = policy.held.take().unwrap();
        machine.check_done(Ok(CheckResult::Accept(None)), credentials, other.flash);
        let (_pb, accepted) = done.0.take().unwrap();
        assert!(!accepted);
    }
}
