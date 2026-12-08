// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Primitives for GRANDPA integration, suitable for WASM compilation.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
#[cfg(feature = "serde")]
use serde::Serialize;
use sp_core::{crypto::ByteArray as _, Pair as _};
use subtensor_pq_consensus::{
    slh_dsa, ConsensusSchemeId, PqAuthorityId, PqConsensusScheme as _, SlhDsaShake128s,
    GRANDPA_CONTEXT,
};

use codec::{Codec, Decode, DecodeWithMemTracking, Encode, Input, Output};
use scale_info::TypeInfo;
#[cfg(feature = "std")]
use sp_keystore::KeystorePtr;
use sp_runtime::{
    traits::{Header as HeaderT, NumberFor},
    ConsensusEngineId, OpaqueValue, RuntimeDebug,
};

/// The log target to be used by client code.
pub const CLIENT_LOG_TARGET: &str = "grandpa";
/// The log target to be used by runtime code.
pub const RUNTIME_LOG_TARGET: &str = "runtime::grandpa";

/// Key type for GRANDPA module.
pub const KEY_TYPE: sp_core::crypto::KeyTypeId = sp_application_crypto::key_types::GRANDPA;

mod app {
    use sp_application_crypto::{app_crypto, ed25519, key_types::GRANDPA};
    app_crypto!(ed25519, GRANDPA);
}

sp_application_crypto::with_pair! {
    /// The grandpa crypto scheme defined via the keypair type.
    pub type AuthorityPair = app::Pair;
}

/// Stock application-crypto key used by ordinary session-based runtimes.
/// Variable-size PQ authorities do not implement the fixed-size application-crypto pair traits.
pub type SessionAuthorityId = app::Public;

impl From<app::Public> for PqAuthorityId {
    fn from(public: app::Public) -> Self {
        Self::Legacy(public.into_inner().into())
    }
}

/// Convert a stock legacy public key to its untagged 32-byte authority representation.
pub fn legacy_authority(public: sp_core::ed25519::Public) -> PqAuthorityId {
    PqAuthorityId::Legacy(public.into())
}

/// Identity of a Grandpa authority.
pub type AuthorityId = PqAuthorityId;

/// Signature for a GRANDPA authority.
///
/// Legacy signatures retain their exact raw 64-byte SCALE representation. SLH-DSA
/// signatures use the three-byte prefix `ff ff 01` followed by all 7,856 original
/// signature bytes (7,859 bytes total). The fixed lengths make the representations
/// disjoint without changing `AuthorityId` or the authority list encoding. No
/// marker is embedded in the signature itself: every SLH-DSA signature roundtrips
/// and verifies byte-for-byte.
#[derive(Clone, PartialEq, Eq, RuntimeDebug, TypeInfo)]
#[scale_info(skip_type_params(app))]
pub enum AuthoritySignature {
    /// Legacy Ed25519 signature (set IDs below the activation point).
    Legacy(app::Signature),
    Slh(slh_dsa::Signature),
    /// ML-DSA-44/65/87, selected by the authority's registered scheme.
    Ml(subtensor_pq_consensus::PqAuthoritySignature),
}

impl From<sp_core::ed25519::Signature> for AuthoritySignature {
    fn from(signature: sp_core::ed25519::Signature) -> Self {
        Self::Legacy(app::Signature::from(signature))
    }
}

impl From<app::Signature> for AuthoritySignature {
    fn from(signature: app::Signature) -> Self {
        Self::Legacy(signature)
    }
}

impl From<slh_dsa::Signature> for AuthoritySignature {
    fn from(signature: slh_dsa::Signature) -> Self {
        Self::Slh(signature)
    }
}

impl Encode for AuthoritySignature {
    fn size_hint(&self) -> usize {
        match self {
            Self::Legacy(_) => 64,
            Self::Slh(_) => 3 + slh_dsa::Signature::LEN,
            Self::Ml(signature) => 3 + signature.signature.len(),
        }
    }

    fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
        match self {
            Self::Legacy(signature) => dest.write(signature.as_ref()),
            Self::Slh(signature) => {
                dest.write(&[0xff, 0xff, 0x01]);
                dest.write(signature.as_ref());
            }
            Self::Ml(signature) => {
                dest.write(&[0xff, 0xff, signature.scheme as u8]);
                dest.write(&signature.signature);
            }
        }
    }
}

impl Decode for AuthoritySignature {
    fn decode<I: Input>(input: &mut I) -> Result<Self, codec::Error> {
        let mut prefix = [0u8; 3];
        input.read(&mut prefix)?;
        // Legacy signatures remain arbitrary 64-byte values. Only a remaining
        // length matching a complete PQ signature activates the PQ marker.
        let is_legacy = input
            .remaining_len()?
            .is_some_and(|remaining| remaining + prefix.len() == 64);
        if prefix[0..2] == [0xff, 0xff] && !is_legacy {
            let scheme = match prefix[2] {
                1 => ConsensusSchemeId::SlhDsaShake128s,
                2 => ConsensusSchemeId::MlDsa44,
                3 => ConsensusSchemeId::MlDsa65,
                4 => ConsensusSchemeId::MlDsa87,
                _ => return Err("unknown PQ GRANDPA signature scheme".into()),
            };
            let mut bytes = alloc::vec![0; scheme.signature_len()];
            input.read(&mut bytes)?;
            match scheme {
                ConsensusSchemeId::SlhDsaShake128s => Ok(Self::Slh(
                    slh_dsa::Signature::try_from(bytes.as_slice())
                        .map_err(|_| codec::Error::from("invalid SLH signature length"))?,
                )),
                _ => Ok(Self::Ml(subtensor_pq_consensus::PqAuthoritySignature {
                    scheme,
                    signature: bytes,
                })),
            }
        } else {
            let mut legacy = [0u8; 64];
            legacy[..3].copy_from_slice(&prefix);
            input.read(&mut legacy[3..])?;
            Ok(Self::Legacy(
                app::Signature::try_from(legacy.as_slice())
                    .map_err(|_| codec::Error::from("invalid legacy GRANDPA signature length"))?,
            ))
        }
    }
}

impl DecodeWithMemTracking for AuthoritySignature {}

/// Return whether the supplied set uses SLH-DSA rather than legacy Ed25519.
pub fn slh_grandpa_enabled(set_id: SetId, activation: Option<SetId>) -> bool {
    activation.is_some_and(|activation| set_id >= activation)
}

/// Verify a GRANDPA signature with the scheme mandated by its authority set.
pub fn verify_signature(
    payload: &[u8],
    id: &AuthorityId,
    signature: &AuthoritySignature,
    set_id: SetId,
    activation: Option<SetId>,
) -> bool {
    match signature {
        AuthoritySignature::Legacy(signature) => match (id, id.legacy_bytes()) {
            (PqAuthorityId::Legacy(_), Some(bytes)) if !slh_grandpa_enabled(set_id, activation) => {
                sp_core::ed25519::Pair::verify(
                    &signature.clone().into_inner(),
                    payload,
                    &(*bytes).into(),
                )
            }
            _ => false,
        },
        AuthoritySignature::Slh(signature) if slh_grandpa_enabled(set_id, activation) => {
            id.scheme() == Some(ConsensusSchemeId::SlhDsaShake128s)
                && SlhDsaShake128s::verify(
                    id.as_ref(),
                    payload,
                    GRANDPA_CONTEXT,
                    signature.as_ref(),
                )
        }
        AuthoritySignature::Ml(signature) if slh_grandpa_enabled(set_id, activation) => {
            id.scheme().is_some_and(|scheme| {
                scheme != ConsensusSchemeId::SlhDsaShake128s && scheme == signature.scheme
            }) && signature.scheme.verify(
                id.as_ref(),
                payload,
                GRANDPA_CONTEXT,
                &signature.signature,
            )
        }
        _ => false,
    }
}

/// The `ConsensusEngineId` of GRANDPA.
pub const GRANDPA_ENGINE_ID: ConsensusEngineId = *b"FRNK";

/// The weight of an authority.
pub type AuthorityWeight = u64;

/// The index of an authority.
pub type AuthorityIndex = u64;

/// The monotonic identifier of a GRANDPA set of authorities.
pub type SetId = u64;

/// The round indicator.
pub type RoundNumber = u64;

/// A list of Grandpa authorities with associated weights.
pub type AuthorityList = Vec<(AuthorityId, AuthorityWeight)>;

/// A GRANDPA message for a substrate chain.
pub type Message<Header> =
    finality_grandpa::Message<<Header as HeaderT>::Hash, <Header as HeaderT>::Number>;

/// A signed message.
pub type SignedMessage<Header> = finality_grandpa::SignedMessage<
    <Header as HeaderT>::Hash,
    <Header as HeaderT>::Number,
    AuthoritySignature,
    AuthorityId,
>;

/// A primary propose message for this chain's block type.
pub type PrimaryPropose<Header> =
    finality_grandpa::PrimaryPropose<<Header as HeaderT>::Hash, <Header as HeaderT>::Number>;
/// A prevote message for this chain's block type.
pub type Prevote<Header> =
    finality_grandpa::Prevote<<Header as HeaderT>::Hash, <Header as HeaderT>::Number>;
/// A precommit message for this chain's block type.
pub type Precommit<Header> =
    finality_grandpa::Precommit<<Header as HeaderT>::Hash, <Header as HeaderT>::Number>;
/// A catch up message for this chain's block type.
pub type CatchUp<Header> = finality_grandpa::CatchUp<
    <Header as HeaderT>::Hash,
    <Header as HeaderT>::Number,
    AuthoritySignature,
    AuthorityId,
>;
/// A commit message for this chain's block type.
pub type Commit<Header> = finality_grandpa::Commit<
    <Header as HeaderT>::Hash,
    <Header as HeaderT>::Number,
    AuthoritySignature,
    AuthorityId,
>;

/// A compact commit message for this chain's block type.
pub type CompactCommit<Header> = finality_grandpa::CompactCommit<
    <Header as HeaderT>::Hash,
    <Header as HeaderT>::Number,
    AuthoritySignature,
    AuthorityId,
>;

/// A GRANDPA justification for block finality, it includes a commit message and
/// an ancestry proof including all headers routing all precommit target blocks
/// to the commit target block. Due to the current voting strategy the precommit
/// targets should be the same as the commit target, since honest voters don't
/// vote past authority set change blocks.
///
/// This is meant to be stored in the db and passed around the network to other
/// nodes, and are used by syncing nodes to prove authority set handoffs.
#[derive(Clone, Encode, Decode, PartialEq, Eq, TypeInfo)]
#[cfg_attr(feature = "std", derive(Debug))]
pub struct GrandpaJustification<Header: HeaderT> {
    pub round: u64,
    pub commit: Commit<Header>,
    pub votes_ancestries: Vec<Header>,
}

/// A scheduled change of authority set.
#[derive(Clone, Eq, PartialEq, Encode, Decode, RuntimeDebug, TypeInfo)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct ScheduledChange<N> {
    /// The new authorities after the change, along with their respective weights.
    pub next_authorities: AuthorityList,
    /// The number of blocks to delay.
    pub delay: N,
}

/// An consensus log item for GRANDPA.
#[derive(Decode, Encode, PartialEq, Eq, Clone, RuntimeDebug)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub enum ConsensusLog<N: Codec> {
    /// Schedule an authority set change.
    ///
    /// The earliest digest of this type in a single block will be respected,
    /// provided that there is no `ForcedChange` digest. If there is, then the
    /// `ForcedChange` will take precedence.
    ///
    /// No change should be scheduled if one is already and the delay has not
    /// passed completely.
    ///
    /// This should be a pure function: i.e. as long as the runtime can interpret
    /// the digest type it should return the same result regardless of the current
    /// state.
    #[codec(index = 1)]
    ScheduledChange(ScheduledChange<N>),
    /// Force an authority set change.
    ///
    /// Forced changes are applied after a delay of _imported_ blocks,
    /// while pending changes are applied after a delay of _finalized_ blocks.
    ///
    /// The earliest digest of this type in a single block will be respected,
    /// with others ignored.
    ///
    /// No change should be scheduled if one is already and the delay has not
    /// passed completely.
    ///
    /// This should be a pure function: i.e. as long as the runtime can interpret
    /// the digest type it should return the same result regardless of the current
    /// state.
    #[codec(index = 2)]
    ForcedChange(N, ScheduledChange<N>),
    /// Note that the authority with given index is disabled until the next change.
    #[codec(index = 3)]
    OnDisabled(AuthorityIndex),
    /// A signal to pause the current authority set after the given delay.
    /// After finalizing the block at _delay_ the authorities should stop voting.
    #[codec(index = 4)]
    Pause(N),
    /// A signal to resume the current authority set after the given delay.
    /// After authoring the block at _delay_ the authorities should resume voting.
    #[codec(index = 5)]
    Resume(N),
}

impl<N: Codec> ConsensusLog<N> {
    /// Try to cast the log entry as a contained signal.
    pub fn try_into_change(self) -> Option<ScheduledChange<N>> {
        match self {
            ConsensusLog::ScheduledChange(change) => Some(change),
            _ => None,
        }
    }

    /// Try to cast the log entry as a contained forced signal.
    pub fn try_into_forced_change(self) -> Option<(N, ScheduledChange<N>)> {
        match self {
            ConsensusLog::ForcedChange(median, change) => Some((median, change)),
            _ => None,
        }
    }

    /// Try to cast the log entry as a contained pause signal.
    pub fn try_into_pause(self) -> Option<N> {
        match self {
            ConsensusLog::Pause(delay) => Some(delay),
            _ => None,
        }
    }

    /// Try to cast the log entry as a contained resume signal.
    pub fn try_into_resume(self) -> Option<N> {
        match self {
            ConsensusLog::Resume(delay) => Some(delay),
            _ => None,
        }
    }
}

/// Proof of voter misbehavior on a given set id. Misbehavior/equivocation in
/// GRANDPA happens when a voter votes on the same round (either at prevote or
/// precommit stage) for different blocks. Proving is achieved by collecting the
/// signed messages of conflicting votes.
#[derive(Clone, Debug, Decode, DecodeWithMemTracking, Encode, PartialEq, Eq, TypeInfo)]
pub struct EquivocationProof<H, N> {
    set_id: SetId,
    equivocation: Equivocation<H, N>,
}

impl<H, N> EquivocationProof<H, N> {
    /// Create a new `EquivocationProof` for the given set id and using the
    /// given equivocation as proof.
    pub fn new(set_id: SetId, equivocation: Equivocation<H, N>) -> Self {
        EquivocationProof {
            set_id,
            equivocation,
        }
    }

    /// Returns the set id at which the equivocation occurred.
    pub fn set_id(&self) -> SetId {
        self.set_id
    }

    /// Returns the round number at which the equivocation occurred.
    pub fn round(&self) -> RoundNumber {
        match self.equivocation {
            Equivocation::Prevote(ref equivocation) => equivocation.round_number,
            Equivocation::Precommit(ref equivocation) => equivocation.round_number,
        }
    }

    /// Returns the authority id of the equivocator.
    pub fn offender(&self) -> &AuthorityId {
        self.equivocation.offender()
    }
}

/// Wrapper object for GRANDPA equivocation proofs, useful for unifying prevote
/// and precommit equivocations under a common type.
#[derive(Clone, Debug, Decode, DecodeWithMemTracking, Encode, PartialEq, Eq, TypeInfo)]
pub enum Equivocation<H, N> {
    /// Proof of equivocation at prevote stage.
    Prevote(
        finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Prevote<H, N>,
            AuthoritySignature,
        >,
    ),
    /// Proof of equivocation at precommit stage.
    Precommit(
        finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Precommit<H, N>,
            AuthoritySignature,
        >,
    ),
}

impl<H, N>
    From<
        finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Prevote<H, N>,
            AuthoritySignature,
        >,
    > for Equivocation<H, N>
{
    fn from(
        equivocation: finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Prevote<H, N>,
            AuthoritySignature,
        >,
    ) -> Self {
        Equivocation::Prevote(equivocation)
    }
}

impl<H, N>
    From<
        finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Precommit<H, N>,
            AuthoritySignature,
        >,
    > for Equivocation<H, N>
{
    fn from(
        equivocation: finality_grandpa::Equivocation<
            AuthorityId,
            finality_grandpa::Precommit<H, N>,
            AuthoritySignature,
        >,
    ) -> Self {
        Equivocation::Precommit(equivocation)
    }
}

impl<H, N> Equivocation<H, N> {
    /// Returns the authority id of the equivocator.
    pub fn offender(&self) -> &AuthorityId {
        match self {
            Equivocation::Prevote(ref equivocation) => &equivocation.identity,
            Equivocation::Precommit(ref equivocation) => &equivocation.identity,
        }
    }

    /// Returns the round number when the equivocation happened.
    pub fn round_number(&self) -> RoundNumber {
        match self {
            Equivocation::Prevote(ref equivocation) => equivocation.round_number,
            Equivocation::Precommit(ref equivocation) => equivocation.round_number,
        }
    }
}

/// Verifies the equivocation proof by making sure that both votes target
/// different blocks and that its signatures are valid, using the legacy scheme.
pub fn check_equivocation_proof<H, N>(report: EquivocationProof<H, N>) -> bool
where
    H: Clone + Encode + PartialEq,
    N: Clone + Encode + PartialEq,
{
    check_equivocation_proof_with_activation(report, None)
}

/// Verifies an equivocation with the scheme selected by its authority set.
pub fn check_equivocation_proof_with_activation<H, N>(
    report: EquivocationProof<H, N>,
    activation: Option<SetId>,
) -> bool
where
    H: Clone + Encode + PartialEq,
    N: Clone + Encode + PartialEq,
{
    // NOTE: the bare `Prevote` and `Precommit` types don't share any trait,
    // this is implemented as a macro to avoid duplication.
    macro_rules! check {
        ( $equivocation:expr, $message:expr ) => {
            // if both votes have the same target the equivocation is invalid.
            if $equivocation.first.0.target_hash == $equivocation.second.0.target_hash
                && $equivocation.first.0.target_number == $equivocation.second.0.target_number
            {
                return false;
            }

            // check signatures on both votes are valid
            let valid_first = check_message_signature_with_activation(
                &$message($equivocation.first.0),
                &$equivocation.identity,
                &$equivocation.first.1,
                $equivocation.round_number,
                report.set_id,
                activation,
            );

            let valid_second = check_message_signature_with_activation(
                &$message($equivocation.second.0),
                &$equivocation.identity,
                &$equivocation.second.1,
                $equivocation.round_number,
                report.set_id,
                activation,
            );

            return valid_first && valid_second
        };
    }

    match report.equivocation {
        Equivocation::Prevote(equivocation) => {
            check!(equivocation, finality_grandpa::Message::Prevote);
        }
        Equivocation::Precommit(equivocation) => {
            check!(equivocation, finality_grandpa::Message::Precommit);
        }
    }
}

/// Encode round message localized to a given round and set id.
pub fn localized_payload<E: Encode>(round: RoundNumber, set_id: SetId, message: &E) -> Vec<u8> {
    let mut buf = Vec::new();
    localized_payload_with_buffer(round, set_id, message, &mut buf);
    buf
}

/// Encode round message localized to a given round and set id using the given
/// buffer. The given buffer will be cleared and the resulting encoded payload
/// will always be written to the start of the buffer.
pub fn localized_payload_with_buffer<E: Encode>(
    round: RoundNumber,
    set_id: SetId,
    message: &E,
    buf: &mut Vec<u8>,
) {
    buf.clear();
    (message, round, set_id).encode_to(buf)
}

/// Check a message signature by encoding the message as a localized payload and
/// verifying the provided signature using the expected authority id.
pub fn check_message_signature<H, N>(
    message: &finality_grandpa::Message<H, N>,
    id: &AuthorityId,
    signature: &AuthoritySignature,
    round: RoundNumber,
    set_id: SetId,
) -> bool
where
    H: Encode,
    N: Encode,
{
    check_message_signature_with_buffer(message, id, signature, round, set_id, &mut Vec::new())
}

/// Check a message signature by encoding the message as a localized payload and
/// verifying the provided signature using the expected authority id.
/// The encoding necessary to verify the signature will be done using the given
/// buffer, the original content of the buffer will be cleared.
pub fn check_message_signature_with_buffer<H, N>(
    message: &finality_grandpa::Message<H, N>,
    id: &AuthorityId,
    signature: &AuthoritySignature,
    round: RoundNumber,
    set_id: SetId,
    buf: &mut Vec<u8>,
) -> bool
where
    H: Encode,
    N: Encode,
{
    check_message_signature_with_activation_and_buffer(
        message, id, signature, round, set_id, None, buf,
    )
}

/// Check a message signature using the scheme selected by the set's activation.
pub fn check_message_signature_with_activation<H, N>(
    message: &finality_grandpa::Message<H, N>,
    id: &AuthorityId,
    signature: &AuthoritySignature,
    round: RoundNumber,
    set_id: SetId,
    activation: Option<SetId>,
) -> bool
where
    H: Encode,
    N: Encode,
{
    check_message_signature_with_activation_and_buffer(
        message,
        id,
        signature,
        round,
        set_id,
        activation,
        &mut Vec::new(),
    )
}

/// Reuse a payload buffer while checking an activation-aware signature.
pub fn check_message_signature_with_activation_and_buffer<H, N>(
    message: &finality_grandpa::Message<H, N>,
    id: &AuthorityId,
    signature: &AuthoritySignature,
    round: RoundNumber,
    set_id: SetId,
    activation: Option<SetId>,
    buf: &mut Vec<u8>,
) -> bool
where
    H: Encode,
    N: Encode,
{
    localized_payload_with_buffer(round, set_id, message, buf);

    let valid = verify_signature(buf, id, signature, set_id, activation);

    if !valid {
        let log_target = if cfg!(feature = "std") {
            CLIENT_LOG_TARGET
        } else {
            RUNTIME_LOG_TARGET
        };

        log::debug!(target: log_target, "Bad signature on message from {:?}", id);
    }

    valid
}

/// Localizes the message to the given set and round and signs the payload.
#[cfg(feature = "std")]
pub fn sign_message<H, N>(
    keystore: KeystorePtr,
    message: finality_grandpa::Message<H, N>,
    public: AuthorityId,
    round: RoundNumber,
    set_id: SetId,
) -> Option<finality_grandpa::SignedMessage<H, N, AuthoritySignature, AuthorityId>>
where
    H: Encode,
    N: Encode,
{
    sign_message_with_activation(keystore, message, public, round, set_id, None)
}

/// Sign a message with the scheme mandated by its authority set.
///
/// `PqKeystore` maps GRANDPA SLH signing to `GRANDPA_CONTEXT`, which is also
/// used by [`verify_signature`]. The localized GRANDPA payload is unchanged.
#[cfg(feature = "std")]
pub fn sign_message_with_activation<H, N>(
    keystore: KeystorePtr,
    message: finality_grandpa::Message<H, N>,
    public: AuthorityId,
    round: RoundNumber,
    set_id: SetId,
    activation: Option<SetId>,
) -> Option<finality_grandpa::SignedMessage<H, N, AuthoritySignature, AuthorityId>>
where
    H: Encode,
    N: Encode,
{
    let encoded = localized_payload(round, set_id, &message);
    let scheme = public
        .scheme()
        .filter(|_| slh_grandpa_enabled(set_id, activation));
    let crypto_id = scheme.map_or(sp_core::ed25519::CRYPTO_ID, |scheme| match scheme {
        ConsensusSchemeId::SlhDsaShake128s => slh_dsa::CRYPTO_ID,
        _ => subtensor_pq_consensus::PQ_CRYPTO_ID,
    });
    let raw_public = if scheme.is_none() {
        public
            .legacy_bytes()
            .map(|bytes| bytes.to_vec())
            .unwrap_or_else(|| public.to_raw_vec())
    } else {
        public.to_raw_vec()
    };
    let bytes = keystore
        .sign_with(KEY_TYPE, crypto_id, &raw_public, &encoded[..])
        .ok()
        .flatten()?;
    let signature = match scheme {
        Some(ConsensusSchemeId::SlhDsaShake128s) => {
            AuthoritySignature::Slh(slh_dsa::Signature::try_from(bytes.as_slice()).ok()?)
        }
        Some(scheme) => AuthoritySignature::Ml(subtensor_pq_consensus::PqAuthoritySignature::new(
            scheme, bytes,
        )?),
        None => AuthoritySignature::Legacy(app::Signature::try_from(bytes.as_slice()).ok()?),
    };

    Some(finality_grandpa::SignedMessage {
        message,
        signature,
        id: public,
    })
}

#[cfg(test)]
mod pq_signature_tests {
    use super::*;
    use sp_application_crypto::ByteArray;

    #[test]
    fn legacy_signature_encoding_is_exactly_raw_signature() {
        for raw in [[0x5a; 64], [0xff; 64]] {
            let signature =
                AuthoritySignature::Legacy(app::Signature::try_from(raw.as_slice()).unwrap());
            assert_eq!(signature.encode(), raw);
            assert_eq!(
                AuthoritySignature::decode(&mut raw.as_slice()).unwrap(),
                signature
            );
        }
    }

    #[test]
    fn slh_signature_encoding_preserves_prefix_and_every_raw_byte() {
        let raw = Box::new(core::array::from_fn(|i| (i % 251) as u8));
        let signature = AuthoritySignature::Slh(slh_dsa::Signature(raw.clone()));
        let encoded = signature.encode();
        assert_eq!(encoded.len(), 3 + slh_dsa::Signature::LEN);
        assert_eq!(&encoded[..3], &[0xff, 0xff, 0x01]);
        assert_eq!(&encoded[3..], raw.as_slice());
        assert_eq!(
            AuthoritySignature::decode(&mut encoded.as_slice()).unwrap(),
            signature
        );
    }

    #[test]
    fn signature_scheme_is_selected_by_set_activation() {
        let payload = b"localized payload";
        let public = PqAuthorityId::new(
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa44
                .public_from_seed(&[11; 32])
                .unwrap(),
        )
        .unwrap();
        let raw = ConsensusSchemeId::MlDsa44
            .sign(&[11; 32], payload, GRANDPA_CONTEXT, None)
            .unwrap();
        let slh = AuthoritySignature::Ml(
            subtensor_pq_consensus::PqAuthoritySignature::new(
                ConsensusSchemeId::MlDsa44,
                raw.clone(),
            )
            .unwrap(),
        );
        assert!(verify_signature(payload, &public, &slh, 10, Some(10)));
        assert!(!verify_signature(payload, &public, &slh, 9, Some(10)));
        assert!(!verify_signature(payload, &public, &slh, 10, None));
        assert!(!verify_signature(payload, &public, &slh, 10, Some(11)));

        for scheme in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa65,
            ConsensusSchemeId::MlDsa87,
        ] {
            let public =
                PqAuthorityId::new(scheme, scheme.public_from_seed(&[12; 32]).unwrap()).unwrap();
            let signature = AuthoritySignature::Ml(
                subtensor_pq_consensus::PqAuthoritySignature::new(
                    scheme,
                    scheme
                        .sign(&[12; 32], payload, GRANDPA_CONTEXT, None)
                        .unwrap(),
                )
                .unwrap(),
            );
            let encoded = signature.encode();
            assert_eq!(
                AuthoritySignature::decode(&mut encoded.as_slice()).unwrap(),
                signature
            );
            assert_eq!(&encoded[..3], &[0xff, 0xff, scheme as u8]);
            assert!(verify_signature(payload, &public, &signature, 10, Some(10)));
            for other in [
                ConsensusSchemeId::MlDsa44,
                ConsensusSchemeId::MlDsa65,
                ConsensusSchemeId::MlDsa87,
            ] {
                let wrong = AuthoritySignature::Ml(
                    subtensor_pq_consensus::PqAuthoritySignature::new(
                        other,
                        other
                            .sign(&[12; 32], payload, GRANDPA_CONTEXT, None)
                            .unwrap(),
                    )
                    .unwrap(),
                );
                assert_eq!(
                    verify_signature(payload, &public, &wrong, 10, Some(10)),
                    other == scheme,
                );
            }
        }

        let deterministic = ConsensusSchemeId::MlDsa44
            .sign(&[11; 32], payload, GRANDPA_CONTEXT, None)
            .unwrap();
        assert_eq!(raw, deterministic);
    }

    #[test]
    fn ml_keystore_uses_tagged_authority_and_adds_wire_prefix() {
        use sp_core::crypto::KeyTypeId;
        use sp_keystore::{Error, Keystore};

        struct TestKeystore(sp_keystore::testing::MemoryKeystore);
        impl Keystore for TestKeystore {
            fn sign_with(
                &self,
                id: KeyTypeId,
                crypto_id: sp_core::crypto::CryptoTypeId,
                public: &[u8],
                msg: &[u8],
            ) -> Result<Option<Vec<u8>>, Error> {
                let authority = PqAuthorityId::new(
                    ConsensusSchemeId::MlDsa44,
                    ConsensusSchemeId::MlDsa44
                        .public_from_seed(&[11; 32])
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(id, KEY_TYPE);
                assert_eq!(crypto_id, subtensor_pq_consensus::PQ_CRYPTO_ID);
                assert_eq!(public, authority.to_raw_vec());
                Ok(ConsensusSchemeId::MlDsa44.sign(&[11; 32], msg, GRANDPA_CONTEXT, None))
            }
            fn sr25519_public_keys(&self, id: KeyTypeId) -> Vec<sp_core::sr25519::Public> {
                self.0.sr25519_public_keys(id)
            }
            fn sr25519_generate_new(
                &self,
                id: KeyTypeId,
                seed: Option<&str>,
            ) -> Result<sp_core::sr25519::Public, Error> {
                self.0.sr25519_generate_new(id, seed)
            }
            fn sr25519_sign(
                &self,
                id: KeyTypeId,
                public: &sp_core::sr25519::Public,
                msg: &[u8],
            ) -> Result<Option<sp_core::sr25519::Signature>, Error> {
                self.0.sr25519_sign(id, public, msg)
            }
            fn sr25519_vrf_sign(
                &self,
                id: KeyTypeId,
                public: &sp_core::sr25519::Public,
                data: &sp_core::sr25519::vrf::VrfSignData,
            ) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, Error> {
                self.0.sr25519_vrf_sign(id, public, data)
            }
            fn sr25519_vrf_pre_output(
                &self,
                id: KeyTypeId,
                public: &sp_core::sr25519::Public,
                input: &sp_core::sr25519::vrf::VrfInput,
            ) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, Error> {
                self.0.sr25519_vrf_pre_output(id, public, input)
            }
            fn ed25519_public_keys(&self, id: KeyTypeId) -> Vec<sp_core::ed25519::Public> {
                self.0.ed25519_public_keys(id)
            }
            fn ed25519_generate_new(
                &self,
                id: KeyTypeId,
                seed: Option<&str>,
            ) -> Result<sp_core::ed25519::Public, Error> {
                self.0.ed25519_generate_new(id, seed)
            }
            fn ed25519_sign(
                &self,
                id: KeyTypeId,
                public: &sp_core::ed25519::Public,
                msg: &[u8],
            ) -> Result<Option<sp_core::ed25519::Signature>, Error> {
                self.0.ed25519_sign(id, public, msg)
            }
            fn ecdsa_public_keys(&self, id: KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
                self.0.ecdsa_public_keys(id)
            }
            fn ecdsa_generate_new(
                &self,
                id: KeyTypeId,
                seed: Option<&str>,
            ) -> Result<sp_core::ecdsa::Public, Error> {
                self.0.ecdsa_generate_new(id, seed)
            }
            fn ecdsa_sign(
                &self,
                id: KeyTypeId,
                public: &sp_core::ecdsa::Public,
                msg: &[u8],
            ) -> Result<Option<sp_core::ecdsa::Signature>, Error> {
                self.0.ecdsa_sign(id, public, msg)
            }
            fn ecdsa_sign_prehashed(
                &self,
                id: KeyTypeId,
                public: &sp_core::ecdsa::Public,
                msg: &[u8; 32],
            ) -> Result<Option<sp_core::ecdsa::Signature>, Error> {
                self.0.ecdsa_sign_prehashed(id, public, msg)
            }
            fn insert(&self, id: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
                self.0.insert(id, suri, public)
            }
            fn keys(&self, id: KeyTypeId) -> Result<Vec<Vec<u8>>, Error> {
                self.0.keys(id)
            }
            fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
                self.0.has_keys(public_keys)
            }
        }
        let public = PqAuthorityId::new(
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa44
                .public_from_seed(&[11; 32])
                .unwrap(),
        )
        .unwrap();
        let signed = sign_message_with_activation(
            std::sync::Arc::new(TestKeystore(Default::default())),
            finality_grandpa::Message::Prevote(finality_grandpa::Prevote {
                target_hash: [1; 32],
                target_number: 1,
            }),
            public.clone(),
            1,
            1,
            Some(1),
        )
        .unwrap();
        let AuthoritySignature::Ml(signature) = signed.signature else {
            panic!("expected ML signature")
        };
        assert_eq!(signature.scheme, ConsensusSchemeId::MlDsa44);
        assert_eq!(signature.signature.len(), 2420);
    }
}

/// An opaque type used to represent the key ownership proof at the runtime API
/// boundary. The inner value is an encoded representation of the actual key
/// ownership proof which will be parameterized when defining the runtime. At
/// the runtime API boundary this type is unknown and as such we keep this
/// opaque representation, implementors of the runtime API will have to make
/// sure that all usages of `OpaqueKeyOwnershipProof` refer to the same type.
pub type OpaqueKeyOwnershipProof = OpaqueValue;

sp_api::decl_runtime_apis! {
    /// APIs for integrating the GRANDPA finality gadget into runtimes.
    /// This should be implemented on the runtime side.
    ///
    /// This is primarily used for negotiating authority-set changes for the
    /// gadget. GRANDPA uses a signaling model of changing authority sets:
    /// changes should be signaled with a delay of N blocks, and then automatically
    /// applied in the runtime after those N blocks have passed.
    ///
    /// The consensus protocol will coordinate the handoff externally.
    #[api_version(3)]
    pub trait GrandpaApi {
        /// Get the current GRANDPA authorities and weights. This should not change except
        /// for when changes are scheduled and the corresponding delay has passed.
        ///
        /// When called at block B, it will return the set of authorities that should be
        /// used to finalize descendants of this block (B+1, B+2, ...). The block B itself
        /// is finalized by the authorities from block B-1.
        fn grandpa_authorities() -> AuthorityList;

        /// Submits an unsigned extrinsic to report an equivocation. The caller
        /// must provide the equivocation proof and a key ownership proof
        /// (should be obtained using `generate_key_ownership_proof`). The
        /// extrinsic will be unsigned and should only be accepted for local
        /// authorship (not to be broadcast to the network). This method returns
        /// `None` when creation of the extrinsic fails, e.g. if equivocation
        /// reporting is disabled for the given runtime (i.e. this method is
        /// hardcoded to return `None`). Only useful in an offchain context.
        fn submit_report_equivocation_unsigned_extrinsic(
            equivocation_proof: EquivocationProof<Block::Hash, NumberFor<Block>>,
            key_owner_proof: OpaqueKeyOwnershipProof,
        ) -> Option<()>;

        /// Generates a proof of key ownership for the given authority in the
        /// given set. An example usage of this module is coupled with the
        /// session historical module to prove that a given authority key is
        /// tied to a given staking identity during a specific session. Proofs
        /// of key ownership are necessary for submitting equivocation reports.
        /// NOTE: even though the API takes a `set_id` as parameter the current
        /// implementations ignore this parameter and instead rely on this
        /// method being called at the correct block height, i.e. any point at
        /// which the given set id is live on-chain. Future implementations will
        /// instead use indexed data through an offchain worker, not requiring
        /// older states to be available.
        fn generate_key_ownership_proof(
            set_id: SetId,
            authority_id: AuthorityId,
        ) -> Option<OpaqueKeyOwnershipProof>;

        /// Get current GRANDPA authority set id.
        fn current_set_id() -> SetId;
    }

    /// Runtime selection of the post-quantum consensus signature schemes.
    #[api_version(2)]
    pub trait PqGrandpaConsensusApi {
        /// First Aura slot that must use SLH-DSA-SHAKE-128s.
        fn pq_aura_from_slot() -> Option<u64>;
        /// First GRANDPA authority set ID that must use SLH-DSA-SHAKE-128s.
        /// `None` means SLH-DSA is not activated.
        fn pq_grandpa_from_set_id() -> Option<SetId>;
    }
}
