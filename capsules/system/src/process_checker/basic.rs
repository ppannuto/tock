// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2022.

//! Sample implementations of application credentials checkers, used
//! to decide whether an application can be loaded. See
//| the [AppID TRD](../../doc/reference/trd-appid.md).

use core::cell::Cell;
use kernel::ErrorCode;
use kernel::deferred_call::{DeferredCall, DeferredCallClient};
use kernel::hil::digest::{ClientData, ClientHash, ClientVerify};
use kernel::hil::digest::{DigestDataVerify, Sha256};
use kernel::process::{Process, ProcessBinary, ShortId};
use kernel::process_checker::CheckResult;
use kernel::process_checker::{AppCredentialsPolicy, AppCredentialsPolicyClient};
use kernel::process_checker::{AppUniqueness, Compress};
use kernel::process_flash::ReadOnlyFlashToken;
use kernel::utilities::cells::OptionalCell;
use kernel::utilities::cells::TakeCell;
use kernel::utilities::leasable_buffer::{SubSlice, SubSliceMut};
use tock_tbf::types::TbfFooterV2Credentials;
use tock_tbf::types::TbfFooterV2CredentialsType;

/// A sample Credentials Checking Policy that approves all apps.
pub struct AppCheckerNull {}

impl AppCheckerNull {
    pub fn new() -> Self {
        Self {}
    }
}

impl<'a> AppCredentialsPolicy<'a> for AppCheckerNull {
    fn require_credentials(&self) -> bool {
        false
    }

    fn check_credentials(
        &self,
        credentials: TbfFooterV2Credentials,
        _credential_data: &[u8],
        binary: ReadOnlyFlashToken,
    ) -> Result<(), (ErrorCode, TbfFooterV2Credentials, ReadOnlyFlashToken)> {
        Err((ErrorCode::NOSUPPORT, credentials, binary))
    }

    fn set_client(&self, _client: &'a dyn AppCredentialsPolicyClient<'a>) {}
}

pub struct AppIdAssignerSimulated {}

impl AppUniqueness for AppIdAssignerSimulated {
    // This checker doesn't allow you to run two processes with the
    // same name.
    fn different_identifier(&self, process_a: &ProcessBinary, process_b: &ProcessBinary) -> bool {
        process_a.with_package_name(|a| process_b.with_package_name(|b| !a.eq(b)))
    }

    fn different_identifier_process(
        &self,
        process_binary: &ProcessBinary,
        process: &dyn Process,
    ) -> bool {
        process_binary.with_package_name(|a| process.get_process_name() != a)
    }

    fn different_identifier_processes(
        &self,
        process_a: &dyn Process,
        process_b: &dyn Process,
    ) -> bool {
        process_a.get_process_name() != process_b.get_process_name()
    }
}

impl Compress for AppIdAssignerSimulated {
    fn to_short_id(&self, _process: &ProcessBinary) -> ShortId {
        ShortId::LocallyUnique
    }
}

pub trait Sha256Verifier<'a>: DigestDataVerify<'a, 32_usize> + Sha256 {}
impl<'a, T: DigestDataVerify<'a, 32_usize> + Sha256> Sha256Verifier<'a> for T {}

/// A Credentials Checking Policy that only runs Userspace Binaries
/// which have a unique SHA256 credential.
///
/// A Userspace Binary without a SHA256 credential fails checking, and
/// only one Userspace Binary with a particular SHA256 hash runs at
/// any time.
pub struct AppCheckerSha256 {
    hasher: &'static dyn Sha256Verifier<'static>,
    client: OptionalCell<&'static dyn AppCredentialsPolicyClient<'static>>,
    hash: TakeCell<'static, [u8; 32]>,
    /// The token for the binary being checked, held for the whole check.
    binary: OptionalCell<ReadOnlyFlashToken>,
    /// How much of the binary has been added to the hasher.
    binary_offset: Cell<usize>,
    /// RAM buffer the binary is copied through to reach the hasher.
    chunk: TakeCell<'static, [u8]>,
    credentials: OptionalCell<TbfFooterV2Credentials>,
}

impl AppCheckerSha256 {
    pub fn new(
        hash: &'static dyn Sha256Verifier<'static>,
        buffer: &'static mut [u8; 32],
        chunk_buffer: &'static mut [u8],
    ) -> AppCheckerSha256 {
        AppCheckerSha256 {
            hasher: hash,
            client: OptionalCell::empty(),
            hash: TakeCell::new(buffer),
            credentials: OptionalCell::empty(),
            binary: OptionalCell::empty(),
            binary_offset: Cell::new(0),
            chunk: TakeCell::new(chunk_buffer),
        }
    }

    /// Add the next part of the binary to the hasher, or start the final
    /// step once all of it has been added.
    ///
    /// TODO(scratch): The digest HIL only takes `'static` buffers, and the
    /// binary's flash is only lent for the duration of a closure. So the
    /// binary is copied through a RAM buffer, one chunk per digest call.
    fn feed(&self) -> Result<(), ErrorCode> {
        let Some(binary) = self.binary.take() else {
            return Err(ErrorCode::FAIL);
        };
        let offset = self.binary_offset.get();
        let remaining = binary.len().saturating_sub(offset);
        let result = if remaining == 0 {
            self.hash.take().map_or(Err(ErrorCode::FAIL), |h| {
                self.hasher.verify(h).map_err(|(e, h)| {
                    self.hash.replace(h);
                    e
                })
            })
        } else {
            self.chunk.take().map_or(Err(ErrorCode::NOMEM), |chunk| {
                let len = core::cmp::min(remaining, chunk.len());
                binary.with_bytes(|bytes| {
                    chunk[..len].copy_from_slice(&bytes[offset..offset + len]);
                });
                self.binary_offset.set(offset + len);
                let mut data = SubSliceMut::new(chunk);
                data.slice(..len);
                self.hasher.add_mut_data(data).map_err(|(e, data)| {
                    self.chunk.replace(data.take());
                    e
                })
            })
        };
        self.binary.set(binary);
        result
    }
}

impl AppCredentialsPolicy<'static> for AppCheckerSha256 {
    fn require_credentials(&self) -> bool {
        true
    }

    fn check_credentials(
        &self,
        credentials: TbfFooterV2Credentials,
        credential_data: &[u8],
        binary: ReadOnlyFlashToken,
    ) -> Result<(), (ErrorCode, TbfFooterV2Credentials, ReadOnlyFlashToken)> {
        if self.binary.is_some() {
            return Err((ErrorCode::BUSY, credentials, binary));
        }
        match credentials.format() {
            TbfFooterV2CredentialsType::SHA256 => {
                // The expected hash is only lent for this call.
                let Some(expected) = credential_data.get(..32) else {
                    return Err((ErrorCode::SIZE, credentials, binary));
                };
                self.hash.map(|h| {
                    h[..32].copy_from_slice(expected);
                });
                self.credentials.set(credentials);
                self.hasher.clear_data();
                self.binary.set(binary);
                self.binary_offset.set(0);
                match self.feed() {
                    Ok(()) => Ok(()),
                    Err(e) => match self.binary.take() {
                        Some(binary) => Err((e, credentials, binary)),
                        // `feed` always puts the token back.
                        None => Ok(()),
                    },
                }
            }
            _ => Err((ErrorCode::NOSUPPORT, credentials, binary)),
        }
    }

    fn set_client(&self, client: &'static dyn AppCredentialsPolicyClient<'static>) {
        self.client.replace(client);
    }
}

impl ClientData<32_usize> for AppCheckerSha256 {
    fn add_data_done(&self, _result: Result<(), ErrorCode>, _data: SubSlice<'static, u8>) {}

    fn add_mut_data_done(&self, result: Result<(), ErrorCode>, data: SubSliceMut<'static, u8>) {
        self.chunk.replace(data.take());
        match result {
            Err(e) => panic!(
                "Internal error during application binary checking. SHA256 engine threw error in adding data: {:?}",
                e
            ),
            Ok(()) => {
                // Add the next chunk, or verify the hash.
                if let Err(e) = self.feed() {
                    panic!(
                        "Failed invoke hash verification in process credential checking: {:?}",
                        e
                    )
                }
            }
        }
    }
}

impl ClientVerify<32_usize> for AppCheckerSha256 {
    fn verification_done(
        &self,
        result: Result<bool, ErrorCode>,
        compare: &'static mut [u8; 32_usize],
    ) {
        self.hash.replace(compare);
        match result {
            Ok(true) => {
                self.client.map(|c| {
                    c.check_done(
                        Ok(CheckResult::Accept(None)),
                        self.credentials.take().unwrap(),
                        self.binary.take().unwrap(),
                    );
                });
            }
            Ok(false) => {
                self.client.map(|c| {
                    c.check_done(
                        Ok(CheckResult::Reject),
                        self.credentials.take().unwrap(),
                        self.binary.take().unwrap(),
                    );
                });
            }
            Err(e) => {
                panic!("Error {:?} in processing application credentials.", e);
            }
        }
    }
}

impl ClientHash<32_usize> for AppCheckerSha256 {
    fn hash_done(&self, _result: Result<(), ErrorCode>, _digest: &'static mut [u8; 32_usize]) {}
}

/// A sample AppID Assignment tool that assigns pseudo-unique AppIDs and
/// ShortIds based on the process name.
///
/// ShortIds are assigned as a non-secure hash of the process name.
///
/// ### Usage
///
/// ```rust,ignore
/// let assigner = static_init!(
///     kernel::process_checker::basic::AppIdAssignerNames<fn(&str) -> u32>,
///     kernel::process_checker::basic::AppIdAssignerNames::new(
///         &((|s| { kernel::utilities::helpers::crc32_posix(s.as_bytes()) })
///         as fn(&str) -> u32)
///     )
/// );
/// ```
pub struct AppIdAssignerNames<'a, F: Fn(&str) -> u32> {
    hasher: &'a F,
}

impl<'a, F: Fn(&str) -> u32> AppIdAssignerNames<'a, F> {
    pub fn new(hasher: &'a F) -> Self {
        Self { hasher }
    }
}

impl<F: Fn(&str) -> u32> AppUniqueness for AppIdAssignerNames<'_, F> {
    fn different_identifier(&self, process_a: &ProcessBinary, process_b: &ProcessBinary) -> bool {
        self.to_short_id(process_a) != self.to_short_id(process_b)
    }

    fn different_identifier_process(
        &self,
        process_a: &ProcessBinary,
        process_b: &dyn Process,
    ) -> bool {
        self.to_short_id(process_a) != process_b.short_app_id()
    }

    fn different_identifier_processes(
        &self,
        process_a: &dyn Process,
        process_b: &dyn Process,
    ) -> bool {
        process_a.short_app_id() != process_b.short_app_id()
    }
}

impl<F: Fn(&str) -> u32> Compress for AppIdAssignerNames<'_, F> {
    fn to_short_id(&self, process: &ProcessBinary) -> ShortId {
        let sum = process.with_package_name(|name| (self.hasher)(name));
        core::num::NonZeroU32::new(sum).into()
    }
}

/// A sample Credentials Checking Policy that loads and runs Userspace
/// Binaries that have RSA3072 or RSA4096 credentials.
///
/// It uses the public key stored in the credentials as the
/// Application Identifier, and the bottom 31 bits of the public key
/// as the ShortId. WARNING: this policy does not actually check the
/// RSA signature: it always blindly assumes it is correct. This
/// checker exists to test that the Tock boot sequence correctly
/// handles ID collisions and version numbers.
pub struct AppCheckerRsaSimulated<'a> {
    deferred_call: DeferredCall,
    client: OptionalCell<&'a dyn AppCredentialsPolicyClient<'a>>,
    credentials: OptionalCell<TbfFooterV2Credentials>,
    binary: OptionalCell<ReadOnlyFlashToken>,
}

impl<'a> AppCheckerRsaSimulated<'a> {
    pub fn new() -> AppCheckerRsaSimulated<'a> {
        Self {
            deferred_call: DeferredCall::new(),
            client: OptionalCell::empty(),
            credentials: OptionalCell::empty(),
            binary: OptionalCell::empty(),
        }
    }
}

impl DeferredCallClient for AppCheckerRsaSimulated<'_> {
    fn handle_deferred_call(&self) {
        // This checker does not actually verify the RSA signature; it
        // assumes the signature is valid and so accepts any RSA
        // signature. This checker is intended for testing kernel
        // process loading logic, and not for real uses requiring
        // integrity or authenticity.
        self.client.map(|c| {
            let binary = self.binary.take().unwrap();
            let cred = self.credentials.take().unwrap();
            let result = if cred.format() == TbfFooterV2CredentialsType::Rsa3072Key
                || cred.format() == TbfFooterV2CredentialsType::Rsa4096Key
            {
                Ok(CheckResult::Accept(None))
            } else {
                Ok(CheckResult::Pass)
            };

            c.check_done(result, cred, binary)
        });
    }

    fn register(&'static self) {
        self.deferred_call.register(self);
    }
}

impl<'a> AppCredentialsPolicy<'a> for AppCheckerRsaSimulated<'a> {
    fn require_credentials(&self) -> bool {
        true
    }

    fn check_credentials(
        &self,
        credentials: TbfFooterV2Credentials,
        _credential_data: &[u8],
        binary: ReadOnlyFlashToken,
    ) -> Result<(), (ErrorCode, TbfFooterV2Credentials, ReadOnlyFlashToken)> {
        if self.credentials.is_none() {
            self.credentials.replace(credentials);
            self.binary.replace(binary);
            self.deferred_call.set();
            Ok(())
        } else {
            Err((ErrorCode::BUSY, credentials, binary))
        }
    }

    fn set_client(&self, client: &'a dyn AppCredentialsPolicyClient<'a>) {
        self.client.replace(client);
    }
}
