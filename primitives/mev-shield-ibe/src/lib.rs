#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeAll, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_core::H256;
use sp_runtime::BoundedVec;
use sp_runtime::traits::ConstU32;

pub const MEV_SHIELD_IBE_VERSION: u16 = 1;
pub const MEV_SHIELD_IBE_MAGIC: [u8; 4] = *b"MSI2";

pub const KEY_ID_LEN: usize = 16;
/// Exact MEV Shield v2 target-block lookahead.
///
/// A client submitting an encrypted v2 transaction while the best
/// runtime block is `B` must build the IBE identity for `B + 2`.
/// This extra block is load-bearing: block `B + 1` finalizes the
/// ordering boundary, validators release partial keys after that
/// finality point, and block `B + 2` drains the queue.
pub const IBE_TARGET_LOOKAHEAD_BLOCKS: u64 = 2;

/// Client/helper constructor for the exact v2 target block.
pub fn target_block_for_submission(current_block: u64) -> u64 {
    current_block.saturating_add(IBE_TARGET_LOOKAHEAD_BLOCKS)
}

pub const IBE_DOMAIN: &[u8] = b"bittensor.mev-shield.v2.block-identity";
pub const IBE_CONDITIONAL_DOMAIN: &[u8] = b"bittensor.mev-shield.v2.conditional-identity";

/// Discriminates standard per-block IBE identities from content-addressed
/// generic conditional IBE identities.
#[derive(
    Clone,
    Copy,
    Default,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum IbeIdentityKind {
    /// Standard per-block identity (regular MEV Shield v2 queue and `AtBlock` fast-path).
    #[default]
    #[codec(index = 0)]
    Block,
    /// Content-addressed generic conditional identity bound to `(not_before_block, condition_hash)`.
    /// All entries sharing `(epoch, key_id, not_before_block, condition_hash)` unlock together
    /// using a single combined IBE key once the condition fires and finalizes.
    #[codec(index = 1)]
    Conditional {
        condition_hash: H256,
        not_before_block: u64,
    },
}

/// Pre-runtime digest engine id used to deliver threshold-IBE block-key release
/// bundles before runtime initialization.
pub const IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID: [u8; 4] = *b"ibek";

pub const COMPRESSED_IDENTITY_KEY_LEN: usize = 48;

/// BLS12-381 compressed G2 master public key.
pub const COMPRESSED_MASTER_PUBLIC_KEY_LEN: usize = 96;

pub const COMPRESSED_IDENTITY_KEY_LEN_U32: u32 = 48;
pub const COMPRESSED_MASTER_PUBLIC_KEY_LEN_U32: u32 = 96;

/// v2 envelope stored in PR-2533 PendingExtrinsics.
///
/// Important: this ciphertext encrypts the signed inner extrinsic, not a RuntimeCall.
#[subtensor_macros::freeze_struct("d1904a1f68dc401a")]
#[derive(Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct IbeEncryptedExtrinsicV1 {
    /// Must be `MSI2`, so existing v1 ML-KEM ciphertexts cannot be misdecoded as v2.
    pub magic: [u8; 4],

    pub version: u16,

    /// Epoch whose IBE master public key was used.
    pub epoch: u64,

    /// The block-number IBE identity. Clients target current_block + 2.
    pub target_block: u64,

    /// Identifies the epoch DKG output / master public key.
    pub key_id: [u8; KEY_ID_LEN],

    /// Hash of the plaintext signed inner extrinsic. Used for dedup/accountability.
    pub commitment: H256,

    /// Canonically serialized `tle::tlock::TLECiphertext<TinyBLS381>`.
    pub ciphertext: Vec<u8>,
}

impl IbeEncryptedExtrinsicV1 {
    pub fn is_v2_prefixed(bytes: &[u8]) -> bool {
        bytes.starts_with(&MEV_SHIELD_IBE_MAGIC)
    }

    #[allow(clippy::result_unit_err)]
    pub fn decode_v2(bytes: &[u8]) -> Result<Self, ()> {
        let envelope = Self::decode_all(&mut &bytes[..]).map_err(|_| ())?;

        if envelope.magic != MEV_SHIELD_IBE_MAGIC || envelope.version != MEV_SHIELD_IBE_VERSION {
            return Err(());
        }

        Ok(envelope)
    }
}

#[subtensor_macros::freeze_struct("92d91e8de9c05dd1")]
#[derive(
    Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct IbeEpochPublicKey {
    pub epoch: u64,
    pub key_id: [u8; KEY_ID_LEN],

    /// Compressed BLS12-381 G2 master public key: g2^msk.
    pub master_public_key: BoundedMasterPublicKey,

    /// Total active stake weight represented by this DKG.
    pub total_weight: u128,
    pub threshold_weight: u128,
    pub public_atoms: BoundedDkgPublicShareAtoms,
    pub first_block: u64,
    pub last_block: u64,
}

pub type BoundedMasterPublicKey = BoundedVec<u8, ConstU32<COMPRESSED_MASTER_PUBLIC_KEY_LEN_U32>>;

pub type BoundedIdentityKey = BoundedVec<u8, ConstU32<COMPRESSED_IDENTITY_KEY_LEN_U32>>;
/// Maximum stake-quantized DKG public share atoms stored in an epoch output.
pub const MAX_DKG_PUBLIC_SHARE_ATOMS: u32 = 4096;
/// Compressed g2^s_i public share for one weighted Shamir atom.
pub type BoundedPublicShare = BoundedVec<u8, ConstU32<COMPRESSED_MASTER_PUBLIC_KEY_LEN_U32>>;

#[subtensor_macros::freeze_struct("62d532ec790fec4c")]
#[derive(
    Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct IbeDkgPublicShareAtomV1 {
    pub share_id: u32,
    pub weight: u128,
    pub public_share: BoundedPublicShare,
}

pub type BoundedDkgPublicShareAtoms =
    BoundedVec<IbeDkgPublicShareAtomV1, ConstU32<MAX_DKG_PUBLIC_SHARE_ATOMS>>;

#[subtensor_macros::freeze_struct("783b1b2664cb324")]
#[derive(
    Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct IbeBlockDecryptionKeyV1 {
    pub version: u16,
    pub epoch: u64,
    pub target_block: u64,
    pub key_id: [u8; KEY_ID_LEN],
    pub identity_kind: IbeIdentityKind,

    /// d_id = H(identity)^msk.
    pub identity_decryption_key: BoundedIdentityKey,

    /// Finalized block proving the encrypted ordering (or condition trigger) was locked before release.
    pub finalized_ordering_block_number: u64,
    pub finalized_ordering_block_hash: H256,
}

/// Maximum number of self-verifying combined block decryption keys allowed in a
/// single pre-runtime digest item.
pub const MAX_IBE_BLOCK_KEYS_PER_DIGEST: u32 = 32;

/// Maximum number of DKG authorities/attestations accepted in one epoch publication.
pub const MAX_DKG_AUTHORITIES: u32 = 1024;

pub type BoundedIbeBlockDecryptionKeys =
    BoundedVec<IbeBlockDecryptionKeyV1, ConstU32<MAX_IBE_BLOCK_KEYS_PER_DIGEST>>;

#[subtensor_macros::freeze_struct("2307705f10021331")]
#[derive(
    Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct IbeBlockDecryptionKeyPreRuntimeDigestData {
    /// Self-verifying threshold-combined identity decryption keys supplied in the
    /// header pre-runtime digest. Each key is verified on-chain against the epoch
    /// master public key via a single BLS12-381 pairing check.
    pub keys: BoundedIbeBlockDecryptionKeys,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum DkgWeightingError {
    NoActiveValidators,
    NoEligibleValidators,
    ExcludedStakeTooLarge,
    TooManyAtoms,
    ArithmeticOverflow,
}

/// Exact `ceil(numerator / denominator)` with overflow protection.
pub fn ceil_div_u128(numerator: u128, denominator: u128) -> Result<u128, DkgWeightingError> {
    if denominator == 0 {
        return Err(DkgWeightingError::ArithmeticOverflow);
    }
    numerator
        .checked_add(denominator.saturating_sub(1))
        .ok_or(DkgWeightingError::ArithmeticOverflow)
        .map(|x| x / denominator)
}

/// Exact `ceil(2 * total_weight / 3)` quorum threshold (matching >= 2/3 of active stake).
pub fn ceil_two_thirds(total_weight: u128) -> Result<u128, DkgWeightingError> {
    total_weight
        .checked_mul(2)
        .and_then(|x| x.checked_add(2))
        .map(|x| x / 3)
        .ok_or(DkgWeightingError::ArithmeticOverflow)
}

/// Minimum atom quorum required so that reconstructed shares represent >= 2/3
/// of total active stake even after zero-share cutoff excludes small validators.
pub fn threshold_atoms_for_active_stake(
    total_stake: u128,
    eligible_stake: u128,
    total_atoms: u128,
) -> Result<u128, DkgWeightingError> {
    if total_stake == 0 || eligible_stake == 0 || total_atoms == 0 {
        return Err(DkgWeightingError::NoEligibleValidators);
    }
    let numerator = total_stake
        .checked_mul(2)
        .and_then(|x| x.checked_mul(total_atoms))
        .ok_or(DkgWeightingError::ArithmeticOverflow)?;
    let denominator = eligible_stake
        .checked_mul(3)
        .ok_or(DkgWeightingError::ArithmeticOverflow)?;
    let threshold = ceil_div_u128(numerator, denominator)?;
    if threshold == 0 {
        return Err(DkgWeightingError::NoEligibleValidators);
    }
    if threshold > total_atoms {
        return Err(DkgWeightingError::ExcludedStakeTooLarge);
    }
    Ok(threshold)
}

/// Canonical `(total_atoms, threshold_atoms)` shared by runtime validation and node DKG.
pub fn expected_dkg_atom_weights(
    stakes: &[u128],
    max_atoms: u32,
) -> Result<(u128, u128), DkgWeightingError> {
    if max_atoms == 0 {
        return Err(DkgWeightingError::TooManyAtoms);
    }
    let total_atoms = u128::from(max_atoms);
    let mut total_stake = 0u128;
    let mut has_active = false;
    for &stake in stakes {
        if stake == 0 {
            continue;
        }
        has_active = true;
        total_stake = total_stake
            .checked_add(stake)
            .ok_or(DkgWeightingError::ArithmeticOverflow)?;
    }
    if !has_active || total_stake == 0 {
        return Err(DkgWeightingError::NoActiveValidators);
    }
    let mut eligible_stake = 0u128;
    for &stake in stakes {
        if stake == 0 {
            continue;
        }
        let scaled = stake
            .checked_mul(total_atoms)
            .ok_or(DkgWeightingError::ArithmeticOverflow)?;
        if scaled / total_stake == 0 {
            continue;
        }
        eligible_stake = eligible_stake
            .checked_add(stake)
            .ok_or(DkgWeightingError::ArithmeticOverflow)?;
    }
    if eligible_stake == 0 {
        return Err(DkgWeightingError::NoEligibleValidators);
    }
    let threshold = threshold_atoms_for_active_stake(total_stake, eligible_stake, total_atoms)?;
    Ok((total_atoms, threshold))
}

#[subtensor_macros::freeze_struct("749056dc9a029c85")]
#[derive(Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct IbePendingIdentity {
    pub epoch: u64,
    pub target_block: u64,
    pub key_id: [u8; KEY_ID_LEN],
    pub identity_kind: IbeIdentityKind,
    pub first_queue_index: u32,
    pub last_queue_index: u32,
}

#[subtensor_macros::freeze_struct("8d559db7b948f6fb")]
#[derive(Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct IbePartialDecryptionKeyShareV1 {
    pub version: u16,
    pub epoch: u64,
    pub target_block: u64,
    pub key_id: [u8; KEY_ID_LEN],
    pub identity_kind: IbeIdentityKind,

    pub finalized_ordering_block_number: u64,
    pub finalized_ordering_block_hash: H256,

    /// Weighted Shamir atom id, not validator index.
    pub share_id: u32,
    pub weight: u128,

    /// Compressed g2^s_i.
    pub public_share: Vec<u8>,

    /// Compressed H(identity)^s_i.
    pub partial_identity_key: Vec<u8>,
}

pub fn plaintext_commitment(inner_signed_extrinsic: &[u8]) -> H256 {
    H256::from(sp_core::blake2_256(inner_signed_extrinsic))
}

/// The semantic IBE identity is `target_block`.
/// The other fields are domain-separation context so the same block number
/// cannot be replayed across chains, epochs, or DKG outputs.
pub fn block_identity_bytes(
    genesis_hash: H256,
    epoch: u64,
    target_block: u64,
    key_id: [u8; KEY_ID_LEN],
) -> Vec<u8> {
    (IBE_DOMAIN, genesis_hash, epoch, target_block, key_id).encode()
}

/// Content-addressed IBE identity for generic conditional encrypted transactions.
/// Domain-separated from `IBE_DOMAIN` and bound to `(not_before_block, condition_hash)`.
pub fn conditional_identity_bytes(
    genesis_hash: H256,
    epoch: u64,
    key_id: [u8; KEY_ID_LEN],
    not_before_block: u64,
    condition_hash: H256,
) -> Vec<u8> {
    (
        IBE_CONDITIONAL_DOMAIN,
        genesis_hash,
        epoch,
        key_id,
        not_before_block,
        condition_hash,
    )
        .encode()
}

pub fn identity_domain(kind: IbeIdentityKind) -> &'static [u8] {
    match kind {
        IbeIdentityKind::Block => IBE_DOMAIN,
        IbeIdentityKind::Conditional { .. } => IBE_CONDITIONAL_DOMAIN,
    }
}

pub fn identity_bytes(
    genesis_hash: H256,
    epoch: u64,
    target_block: u64,
    key_id: [u8; KEY_ID_LEN],
    kind: IbeIdentityKind,
) -> Vec<u8> {
    match kind {
        IbeIdentityKind::Block => block_identity_bytes(genesis_hash, epoch, target_block, key_id),
        IbeIdentityKind::Conditional {
            condition_hash,
            not_before_block,
        } => conditional_identity_bytes(
            genesis_hash,
            epoch,
            key_id,
            not_before_block,
            condition_hash,
        ),
    }
}

pub fn block_key_storage_key(
    epoch: u64,
    target_block: u64,
    key_id: [u8; KEY_ID_LEN],
) -> (u64, u64, [u8; KEY_ID_LEN]) {
    (epoch, target_block, key_id)
}

pub fn conditional_key_storage_key(
    epoch: u64,
    key_id: [u8; KEY_ID_LEN],
    not_before_block: u64,
    condition_hash: H256,
) -> (u64, [u8; KEY_ID_LEN], u64, H256) {
    (epoch, key_id, not_before_block, condition_hash)
}

#[cfg(test)]
mod mev_shield_ibe_primitive_unit_tests {
    use super::*;

    fn envelope() -> IbeEncryptedExtrinsicV1 {
        IbeEncryptedExtrinsicV1 {
            magic: MEV_SHIELD_IBE_MAGIC,
            version: MEV_SHIELD_IBE_VERSION,
            epoch: 3,
            target_block: 42,
            key_id: [7; KEY_ID_LEN],
            commitment: H256::repeat_byte(9),
            ciphertext: vec![1, 2, 3, 4],
        }
    }

    #[test]
    fn target_block_helper_is_exact_b_plus_two() {
        assert_eq!(IBE_TARGET_LOOKAHEAD_BLOCKS, 2);
        assert_eq!(target_block_for_submission(40), 42);
    }

    #[test]
    fn v2_envelope_round_trips_and_rejects_bad_magic_or_version() {
        let good = envelope();
        let encoded = good.encode();
        assert!(IbeEncryptedExtrinsicV1::is_v2_prefixed(&encoded));
        assert_eq!(IbeEncryptedExtrinsicV1::decode_v2(&encoded).unwrap(), good);

        let mut bad_magic = envelope();
        bad_magic.magic = *b"BAD!";
        assert!(IbeEncryptedExtrinsicV1::decode_v2(&bad_magic.encode()).is_err());

        let mut bad_version = envelope();
        bad_version.version = MEV_SHIELD_IBE_VERSION + 1;
        assert!(IbeEncryptedExtrinsicV1::decode_v2(&bad_version.encode()).is_err());
    }

    #[test]
    fn block_identity_is_domain_separated() {
        let genesis = H256::repeat_byte(1);
        let identity = block_identity_bytes(genesis, 1, 10, [2; KEY_ID_LEN]);
        assert_ne!(
            identity,
            block_identity_bytes(genesis, 2, 10, [2; KEY_ID_LEN])
        );
        assert_ne!(
            identity,
            block_identity_bytes(genesis, 1, 11, [2; KEY_ID_LEN])
        );
        assert_ne!(
            identity,
            block_identity_bytes(genesis, 1, 10, [3; KEY_ID_LEN])
        );
        let cond_hash = H256::repeat_byte(0xAB);
        let cond_id = conditional_identity_bytes(genesis, 1, [2; KEY_ID_LEN], 10, cond_hash);
        assert_ne!(identity, cond_id);
        assert_ne!(
            cond_id,
            conditional_identity_bytes(genesis, 1, [2; KEY_ID_LEN], 11, cond_hash)
        );
        assert_ne!(
            cond_id,
            conditional_identity_bytes(genesis, 1, [2; KEY_ID_LEN], 10, H256::repeat_byte(0xAC))
        );
    }

    #[test]
    fn plaintext_commitment_changes_with_plaintext() {
        assert_ne!(plaintext_commitment(b"a"), plaintext_commitment(b"b"));
        assert_eq!(plaintext_commitment(b"same"), plaintext_commitment(b"same"));
    }

    #[test]
    fn decode_v2_rejects_trailing_bytes() {
        let mut encoded = envelope().encode();
        encoded.push(0xFF);
        assert!(IbeEncryptedExtrinsicV1::decode_v2(&encoded).is_err());
    }

    #[test]
    fn expected_dkg_atom_weights_handles_excluded_stake_without_overflow() {
        // 64 eligible validators + 10% excluded dust stake at max_atoms = 4096
        let mut stakes = vec![1_000_000u128; 64]; // 64M eligible
        stakes.extend(vec![10_000u128; 700]); // 7M excluded (~9.86%)
        let (total, threshold) = expected_dkg_atom_weights(&stakes, 4096).unwrap();
        assert_eq!(total, 4096);
        assert!(threshold > 2731 && threshold < 4096);
    }
}
