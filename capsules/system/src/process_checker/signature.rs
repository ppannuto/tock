// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2024.

//! Signature credential checker for checking process credentials.

use core::cell::Cell;
use kernel::ErrorCode;
use kernel::hil;
use kernel::process_checker::CheckResult;
use kernel::process_checker::{AppCredentialsPolicy, AppCredentialsPolicyClient};
use kernel::process_flash::ReadOnlyFlashToken;
use kernel::utilities::cells::MapCell;
use kernel::utilities::cells::OptionalCell;
use kernel::utilities::cells::TakeCell;
use kernel::utilities::leasable_buffer::{SubSlice, SubSliceMut};
use tock_tbf::types::TbfFooterV2Credentials;
use tock_tbf::types::TbfFooterV2CredentialsType;

/// Checker that validates a correct signature credential.
///
/// This checker provides the scaffolding on top of a hasher (`&H`) and a
/// verifier (`&S`) for a given `TbfFooterV2CredentialsType`.
///
/// This assumes the `TbfFooterV2CredentialsType` data format only contains the
/// signature (i.e. the data length of the credential in the TBF footer is the
/// same as `SIGNATURE_LEN`).
pub struct AppCheckerSignature<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> {
    hasher: &'a H,
    verifier: &'a S,
    hash: MapCell<&'static mut [u8; HASH_LEN]>,
    signature: MapCell<&'static mut [u8; SIGNATURE_LEN]>,
    client: OptionalCell<&'static dyn AppCredentialsPolicyClient<'static>>,
    credential_type: TbfFooterV2CredentialsType,
    credentials: OptionalCell<TbfFooterV2Credentials>,
    /// The token for the binary being checked, held for the whole check.
    binary: OptionalCell<ReadOnlyFlashToken>,
    /// How much of the binary has been added to the hasher.
    binary_offset: Cell<usize>,
    /// RAM buffer the binary is copied through to reach the hasher.
    chunk: TakeCell<'static, [u8]>,
    active_key_index: Cell<(usize, usize, usize)>,
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    pub fn new(
        hasher: &'a H,
        verifier: &'a S,
        hash_buffer: &'static mut [u8; HASH_LEN],
        signature_buffer: &'static mut [u8; SIGNATURE_LEN],
        chunk_buffer: &'static mut [u8],
        credential_type: TbfFooterV2CredentialsType,
    ) -> AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN> {
        Self {
            hasher,
            verifier,
            hash: MapCell::new(hash_buffer),
            signature: MapCell::new(signature_buffer),
            client: OptionalCell::empty(),
            credential_type,
            credentials: OptionalCell::empty(),
            binary: OptionalCell::empty(),
            binary_offset: Cell::new(0),
            chunk: TakeCell::new(chunk_buffer),
            active_key_index: Cell::new((0, 0, 0)),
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
            // We added the binary data to the hasher, now we can compute the
            // hash.
            self.hash.take().map_or(Err(ErrorCode::FAIL), |h| {
                self.hasher.run(h).map_err(|(e, h)| {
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

    fn do_verify(&self) {
        match (self.signature.take(), self.hash.take()) {
            // Switched to the desired key, now use that key to do the
            // verification.
            (Some(sig), Some(digest)) => {
                if let Err((e, d, s)) = self.verifier.verify(digest, sig) {
                    self.hash.replace(d);
                    self.signature.replace(s);
                    self.client.map(|c| {
                        let binary = self.binary.take().unwrap();
                        let cred = self.credentials.take().unwrap();
                        c.check_done(Err(e), cred, binary)
                    });
                }
            }
            (sig_option, digest_option) => {
                if let Some(sig) = sig_option {
                    self.signature.replace(sig);
                }
                if let Some(digest) = digest_option {
                    self.hash.replace(digest);
                }
                self.client.map(|c| {
                    let binary = self.binary.take().unwrap();
                    let cred = self.credentials.take().unwrap();
                    c.check_done(Err(ErrorCode::FAIL), cred, binary)
                });
            }
        }
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> hil::digest::ClientData<HASH_LEN> for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    fn add_data_done(&self, _result: Result<(), ErrorCode>, _data: SubSlice<'static, u8>) {}

    fn add_mut_data_done(&self, result: Result<(), ErrorCode>, data: SubSliceMut<'static, u8>) {
        self.chunk.replace(data.take());

        // Add the next chunk, or compute the hash.
        if let Err(e) = result.and_then(|()| self.feed()) {
            self.client.map(|c| {
                let binary = self.binary.take().unwrap();
                let cred = self.credentials.take().unwrap();
                c.check_done(Err(e), cred, binary)
            });
        }
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> hil::public_key_crypto::keys::SelectKeyClient
    for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    fn get_key_count_done(&self, count: usize) {
        // We have the hash, we know how many keys, now we need to select the
        // first key to check. Activate the first key.
        self.active_key_index.set((0, 0, count));
        if let Err(_e) = self.verifier.select_key(0) {
            self.client.map(|c| {
                let binary = self.binary.take().unwrap();
                let cred = self.credentials.take().unwrap();
                c.check_done(Err(ErrorCode::FAIL), cred, binary)
            });
        }
    }

    fn select_key_done(&self, _index: usize, metadata: usize, error: Result<(), ErrorCode>) {
        match error {
            Err(e) => {
                // Could not switch to the requested key.
                self.client.map(|c| {
                    let binary = self.binary.take().unwrap();
                    let cred = self.credentials.take().unwrap();
                    c.check_done(Err(e), cred, binary)
                });
            }
            Ok(()) => {
                // Save the metadata for the newly selected key.
                let (current_key, _, number_keys) = self.active_key_index.get();
                self.active_key_index
                    .set((current_key, metadata, number_keys));

                self.do_verify()
            }
        }
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> hil::digest::ClientHash<HASH_LEN> for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    fn hash_done(&self, result: Result<(), ErrorCode>, digest: &'static mut [u8; HASH_LEN]) {
        // Save the hash buffer in all cases. If there was an error then we just
        // need to save the buffer, on success we need to keep the correct
        // hash digest.
        self.hash.replace(digest);

        match result {
            Err(e) => {
                // Could not compute the hash.
                self.client.map(|c| {
                    let binary = self.binary.take().unwrap();
                    let cred = self.credentials.take().unwrap();
                    c.check_done(Err(e), cred, binary)
                });
            }
            Ok(()) => {
                // We got a hash. Next we need to figure out how many keys we
                // have.
                if self.verifier.get_key_count().is_err() {
                    self.client.map(|c| {
                        let binary = self.binary.take().unwrap();
                        let cred = self.credentials.take().unwrap();
                        c.check_done(Err(ErrorCode::FAIL), cred, binary)
                    });
                }
            }
        }
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> hil::digest::ClientVerify<HASH_LEN> for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    fn verification_done(
        &self,
        _result: Result<bool, ErrorCode>,
        _compare: &'static mut [u8; HASH_LEN],
    ) {
        // Unused for this checker.
        // Needed to make the sha256 client work.
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> hil::public_key_crypto::signature::ClientVerify<HASH_LEN, SIGNATURE_LEN>
    for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
    fn verification_done(
        &self,
        result: Result<bool, ErrorCode>,
        hash: &'static mut [u8; HASH_LEN],
        signature: &'static mut [u8; SIGNATURE_LEN],
    ) {
        self.hash.replace(hash);
        self.signature.replace(signature);

        let (current_key, key_metadata, number_keys) = self.active_key_index.get();

        // Check if the verification was successful. If so, we can issue the
        // callback.
        if result.unwrap_or(false) {
            self.client.map(|c| {
                let binary = self.binary.take().unwrap();
                let cred = self.credentials.take().unwrap();
                c.check_done(
                    Ok(CheckResult::Accept(Some(
                        kernel::process_checker::CheckResultAcceptMetadata {
                            metadata: key_metadata,
                        },
                    ))),
                    cred,
                    binary,
                )
            });
        } else {
            // The current key did not verify the signature. Check if there are
            // more keys we can try or return `Pass`.

            let next_key = current_key + 1;
            if next_key == number_keys {
                // No more keys to try so we can report that we couldn't verify
                // the key.
                self.client.map(|c| {
                    let binary = self.binary.take().unwrap();
                    let cred = self.credentials.take().unwrap();
                    c.check_done(Ok(CheckResult::Pass), cred, binary)
                });
            } else {
                // Activate the next key.
                self.active_key_index.set((next_key, 0, number_keys));
                if self.verifier.select_key(next_key).is_err() {
                    self.client.map(|c| {
                        let binary = self.binary.take().unwrap();
                        let cred = self.credentials.take().unwrap();
                        c.check_done(Err(ErrorCode::FAIL), cred, binary)
                    });
                }
            }
        }
    }
}

impl<
    'a,
    S: hil::public_key_crypto::signature::SignatureVerify<'static, HASH_LEN, SIGNATURE_LEN>
        + hil::public_key_crypto::keys::SelectKey<'a>,
    H: hil::digest::DigestDataHash<'a, HASH_LEN>,
    const HASH_LEN: usize,
    const SIGNATURE_LEN: usize,
> AppCredentialsPolicy<'static> for AppCheckerSignature<'a, S, H, HASH_LEN, SIGNATURE_LEN>
{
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

        if credentials.format() == self.credential_type {
            // Save the signature we are trying to compare with. It is only
            // lent for this call.
            let Some(signature) = credential_data.get(..SIGNATURE_LEN) else {
                return Err((ErrorCode::SIZE, credentials, binary));
            };
            self.signature.map(|b| {
                b.as_mut_slice()[..SIGNATURE_LEN].copy_from_slice(signature);
            });
            self.credentials.set(credentials);

            // Add the process binary to compute the hash.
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
        } else {
            Err((ErrorCode::NOSUPPORT, credentials, binary))
        }
    }

    fn set_client(&self, client: &'static dyn AppCredentialsPolicyClient<'static>) {
        self.client.replace(client);
    }
}
