use std::{collections::BTreeMap, ops::Mul};

use ark_ec::Group;
use ark_ff::{Field, One, Zero};
use ark_serialize::{CanonicalDeserialize, CanonicalSerialize};
use codec::{Decode, Encode};
use sp_core::H256;
use stp_mev_shield_ibe::{
    BoundedIdentityKey, IbeBlockDecryptionKeyV1, IbeEpochPublicKey, IbeIdentityKind,
    IbePartialDecryptionKeyShareV1, KEY_ID_LEN, MEV_SHIELD_IBE_VERSION, identity_bytes,
    identity_domain,
};
use tle::{curves::drand::TinyBLS381, ibe::fullident::Identity};
use w3f_bls::EngineBLS;

pub type Scalar = <TinyBLS381 as EngineBLS>::Scalar;
pub type PublicShare = <TinyBLS381 as EngineBLS>::PublicKeyGroup;
pub type IdentityKeyShare = <TinyBLS381 as EngineBLS>::SignatureGroup;

/// Volatile zeroization helper for sensitive key/scalar byte buffers.
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference into `bytes`.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// Verify that a persisted secret atom satisfies `g2^{secret_scalar} == public_share`
/// and that `public_share` is a valid non-identity G2 point.
pub fn verify_secret_atom(atom: &WeightedSecretShareAtom) -> bool {
    let Ok(scalar) = Scalar::deserialize_compressed(&mut &atom.secret_scalar[..]) else {
        return false;
    };
    let Ok(public_share) = PublicShare::deserialize_compressed(&mut &atom.public.public_share[..])
    else {
        return false;
    };
    if public_share.is_zero() {
        return false;
    }
    <PublicShare as Group>::generator().mul(scalar) == public_share
}

/// Verify a combined per-block or content-addressed conditional identity key `sk_id`
/// against `epoch_key.master_public_key` via `e(MPK, H(id)) == e(g2, sk_id)`.
pub fn verify_identity_key(
    genesis_hash: H256,
    epoch_key: &IbeEpochPublicKey,
    target_block: u64,
    identity_kind: IbeIdentityKind,
    identity_decryption_key: &[u8],
) -> bool {
    let Ok(master_public) =
        PublicShare::deserialize_compressed(&mut &epoch_key.master_public_key[..])
    else {
        return false;
    };
    if master_public.is_zero() {
        return false;
    }
    let Ok(identity_key) =
        IdentityKeyShare::deserialize_compressed(&mut &identity_decryption_key[..])
    else {
        return false;
    };
    if identity_key.is_zero() {
        return false;
    }
    let id = identity_for_kind(
        genesis_hash,
        epoch_key.epoch,
        target_block,
        epoch_key.key_id,
        identity_kind,
    );
    let q_id = id.public::<TinyBLS381>();
    let g2 = <PublicShare as Group>::generator();
    TinyBLS381::pairing(master_public, q_id) == TinyBLS381::pairing(g2, identity_key)
}

#[subtensor_macros::freeze_struct("d498a709856e8dcc")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct PublicShareAtom {
    pub share_id: u32,
    pub weight: u128,

    /// Compressed g2^s_i.
    pub public_share: Vec<u8>,
}

#[subtensor_macros::freeze_struct("97a125d6747c2ef5")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct WeightedSecretShareAtom {
    pub public: PublicShareAtom,

    /// Compressed scalar s_i.
    pub secret_scalar: Vec<u8>,
}

#[subtensor_macros::freeze_struct("31e4fa1da0e9aca8")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct EpochDkgPublicOutput {
    pub epoch_key: IbeEpochPublicKey,

    /// All public weighted Shamir atoms for this epoch/key_id.
    ///
    /// Remote shares are accepted only if their share_id, weight, and public_share
    /// match one of these atoms.
    pub public_atoms: Vec<PublicShareAtom>,
}

#[subtensor_macros::freeze_struct("9cac0b66d6fb3f8a")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct EpochSecretShareBundle {
    pub public: EpochDkgPublicOutput,

    /// Local validator authority id/account bytes for diagnostics.
    pub validator_authority: Vec<u8>,

    /// Only this validator’s secret atoms.
    pub local_atoms: Vec<WeightedSecretShareAtom>,
}

impl EpochDkgPublicOutput {
    pub fn public_atom(&self, share_id: u32) -> Option<&PublicShareAtom> {
        self.public_atoms
            .iter()
            .find(|atom| atom.share_id == share_id)
    }

    pub fn total_public_weight(&self) -> u128 {
        self.public_atoms
            .iter()
            .fold(0u128, |acc, atom| acc.saturating_add(atom.weight))
    }
}

impl EpochSecretShareBundle {
    pub fn epoch_key(&self) -> &IbeEpochPublicKey {
        &self.public.epoch_key
    }
}

pub fn identity_for_kind(
    genesis_hash: H256,
    epoch: u64,
    target_block: u64,
    key_id: [u8; KEY_ID_LEN],
    identity_kind: IbeIdentityKind,
) -> Identity {
    let bytes = identity_bytes(genesis_hash, epoch, target_block, key_id, identity_kind);
    let domain = identity_domain(identity_kind);

    Identity::new(domain, vec![bytes])
}

pub fn derive_partial_identity_key(
    genesis_hash: H256,
    bundle: &EpochSecretShareBundle,
    target_block: u64,
    identity_kind: IbeIdentityKind,
    atom: &WeightedSecretShareAtom,
    finalized_ordering_block_number: u64,
    finalized_ordering_block_hash: H256,
) -> Result<IbePartialDecryptionKeyShareV1, String> {
    let epoch_key = bundle.epoch_key();

    let id = identity_for_kind(
        genesis_hash,
        epoch_key.epoch,
        target_block,
        epoch_key.key_id,
        identity_kind,
    );

    let scalar = Scalar::deserialize_compressed(&mut &atom.secret_scalar[..])
        .map_err(|e| format!("bad secret scalar: {e:?}"))?;

    let partial = id.public::<TinyBLS381>().mul(scalar);

    let mut partial_identity_key = Vec::new();

    partial
        .serialize_compressed(&mut partial_identity_key)
        .map_err(|e| format!("serialize partial identity key: {e:?}"))?;

    Ok(IbePartialDecryptionKeyShareV1 {
        version: MEV_SHIELD_IBE_VERSION,
        epoch: epoch_key.epoch,
        target_block,
        key_id: epoch_key.key_id,
        identity_kind,
        finalized_ordering_block_number,
        finalized_ordering_block_hash,
        share_id: atom.public.share_id,
        weight: atom.public.weight,
        public_share: atom.public.public_share.clone(),
        partial_identity_key,
    })
}

pub fn verify_partial_identity_key(
    genesis_hash: H256,
    public_atom: &PublicShareAtom,
    share: &IbePartialDecryptionKeyShareV1,
) -> bool {
    if share.version != MEV_SHIELD_IBE_VERSION {
        return false;
    }

    if share.share_id != public_atom.share_id {
        return false;
    }

    if share.weight != public_atom.weight {
        return false;
    }

    if share.public_share != public_atom.public_share {
        return false;
    }

    let id = identity_for_kind(
        genesis_hash,
        share.epoch,
        share.target_block,
        share.key_id,
        share.identity_kind,
    );

    let Ok(public_share) = PublicShare::deserialize_compressed(&mut &share.public_share[..]) else {
        return false;
    };
    if public_share.is_zero() {
        return false;
    }

    let Ok(partial_key) =
        IdentityKeyShare::deserialize_compressed(&mut &share.partial_identity_key[..])
    else {
        return false;
    };
    if partial_key.is_zero() {
        return false;
    }

    let q_id = id.public::<TinyBLS381>();
    let g2 = <PublicShare as Group>::generator();

    // e(g2^s_i, H(identity)) == e(g2, H(identity)^s_i)
    TinyBLS381::pairing(public_share, q_id) == TinyBLS381::pairing(g2, partial_key)
}

#[allow(clippy::arithmetic_side_effects)]
fn lagrange_coeff_at_zero(id: u32, ids: &[u32]) -> Option<Scalar> {
    let x_i = Scalar::from(u64::from(id));

    let mut num = Scalar::one();
    let mut den = Scalar::one();

    for other in ids {
        if *other == id {
            continue;
        }

        let x_j = Scalar::from(u64::from(*other));
        num *= -x_j;
        den *= x_i - x_j;
    }

    den.inverse().map(|inverse| num * inverse)
}

#[allow(clippy::arithmetic_side_effects)]
pub fn combine_identity_key(
    genesis_hash: H256,
    public_output: &EpochDkgPublicOutput,
    target_block: u64,
    identity_kind: IbeIdentityKind,
    expected_ordering_hash: Option<H256>,
    shares: &[IbePartialDecryptionKeyShareV1],
) -> Result<IbeBlockDecryptionKeyV1, String> {
    let epoch_key = &public_output.epoch_key;
    let expected_finalized_ordering_block_number = target_block
        .checked_sub(1)
        .ok_or_else(|| "target block has no predecessor ordering block".to_string())?;
    let mut grouped =
        BTreeMap::<(u64, H256), BTreeMap<u32, &IbePartialDecryptionKeyShareV1>>::new();

    for share in shares {
        if share.version != MEV_SHIELD_IBE_VERSION
            || share.epoch != epoch_key.epoch
            || share.target_block != target_block
            || share.key_id != epoch_key.key_id
            || share.identity_kind != identity_kind
            || share.finalized_ordering_block_number != expected_finalized_ordering_block_number
            || share.finalized_ordering_block_hash == H256::zero()
        {
            continue;
        }
        if let Some(expected_hash) = expected_ordering_hash
            && share.finalized_ordering_block_hash != expected_hash
        {
            continue;
        }
        let Some(public_atom) = public_output.public_atom(share.share_id) else {
            continue;
        };
        if share.weight != public_atom.weight || share.public_share != public_atom.public_share {
            continue;
        }
        grouped
            .entry((
                share.finalized_ordering_block_number,
                share.finalized_ordering_block_hash,
            ))
            .or_default()
            .entry(share.share_id)
            .or_insert(share);
    }

    let mut selected_finality = None;
    let mut selected_shares = Vec::<(u32, &IbePartialDecryptionKeyShareV1)>::new();
    for (finality, by_id) in grouped {
        let mut quorum = Vec::new();
        let mut total_weight = 0u128;
        for (share_id, share) in by_id {
            quorum.push((share_id, share));
            total_weight = total_weight.saturating_add(share.weight);
            if total_weight >= epoch_key.threshold_weight {
                break;
            }
        }
        if total_weight >= epoch_key.threshold_weight {
            selected_finality = Some(finality);
            selected_shares = quorum;
            break;
        }
    }

    let Some((finalized_number, finalized_hash)) = selected_finality else {
        return Err(format!(
            "not enough stake weight for a single finalized ordering point; need {}",
            epoch_key.threshold_weight
        ));
    };

    let ids: Vec<u32> = selected_shares.iter().map(|(id, _)| *id).collect();
    let mut acc = IdentityKeyShare::zero();
    for (share_id, share) in &selected_shares {
        let partial =
            IdentityKeyShare::deserialize_compressed(&mut &share.partial_identity_key[..])
                .map_err(|e| format!("bad partial identity key: {e:?}"))?;
        let lambda = lagrange_coeff_at_zero(*share_id, &ids)
            .ok_or_else(|| "duplicate or invalid share ids in interpolation set".to_string())?;
        acc += partial.mul(lambda);
    }

    let mut identity_decryption_key = Vec::new();
    acc.serialize_compressed(&mut identity_decryption_key)
        .map_err(|e| format!("serialize combined identity key: {e:?}"))?;

    // Verify the combined key against the epoch master public key; if an unverified
    // or corrupted share slipped in, fall back to pairing-filtering individual shares.
    if !verify_identity_key(
        genesis_hash,
        epoch_key,
        target_block,
        identity_kind,
        &identity_decryption_key,
    ) {
        let mut verified = Vec::new();
        let mut weight = 0u128;
        for (share_id, share) in selected_shares {
            let Some(public_atom) = public_output.public_atom(share_id) else {
                continue;
            };
            if verify_partial_identity_key(genesis_hash, public_atom, share) {
                verified.push((share_id, share));
                weight = weight.saturating_add(share.weight);
                if weight >= epoch_key.threshold_weight {
                    break;
                }
            }
        }
        if weight < epoch_key.threshold_weight {
            return Err("combined identity key failed verification against epoch MPK".into());
        }
        let verified_ids: Vec<u32> = verified.iter().map(|(id, _)| *id).collect();
        let mut verified_acc = IdentityKeyShare::zero();
        for (share_id, share) in verified {
            let partial =
                IdentityKeyShare::deserialize_compressed(&mut &share.partial_identity_key[..])
                    .map_err(|e| format!("bad partial identity key: {e:?}"))?;
            let lambda = lagrange_coeff_at_zero(share_id, &verified_ids)
                .ok_or_else(|| "duplicate or invalid share ids in interpolation set".to_string())?;
            verified_acc += partial.mul(lambda);
        }
        identity_decryption_key.clear();
        verified_acc
            .serialize_compressed(&mut identity_decryption_key)
            .map_err(|e| format!("serialize verified combined identity key: {e:?}"))?;
        if !verify_identity_key(
            genesis_hash,
            epoch_key,
            target_block,
            identity_kind,
            &identity_decryption_key,
        ) {
            return Err("verified combined identity key failed MPK pairing check".into());
        }
    }

    let bounded_key: BoundedIdentityKey = identity_decryption_key
        .try_into()
        .map_err(|_| "identity key has wrong length".to_string())?;

    Ok(IbeBlockDecryptionKeyV1 {
        version: MEV_SHIELD_IBE_VERSION,
        epoch: epoch_key.epoch,
        target_block,
        key_id: epoch_key.key_id,
        identity_kind,
        identity_decryption_key: bounded_key,
        finalized_ordering_block_number: finalized_number,
        finalized_ordering_block_hash: finalized_hash,
    })
}
