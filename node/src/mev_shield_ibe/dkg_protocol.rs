//! Dealerless, stake-weighted epoch-ahead DKG for MeV Shield v2.
//!
//! Protocol summary:
//! 1. Runtime exposes the epoch N+2 authority/stake/HPKE-key plan during epoch N.
//! 2. Each authority creates a Shamir polynomial of degree threshold_atoms - 1.
//! 3. Each authority broadcasts coefficient commitments and encrypted shares for every atom.
//! 4. Recipients decrypt only their own atom shares, verify them against commitments, and vote.
//! 5. Once accepted dealer weight is >= 2/3 of active stake, every validator derives the same
//!    epoch public output and its local secret atoms, persists them, and publishes a threshold
//!    attestation for the epoch public key.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Mul,
};

use ark_ec::Group;
use ark_ff::{PrimeField, UniformRand, Zero};
use ark_serialize::{CanonicalDeserialize, CanonicalSerialize};
use chacha20poly1305::{
    AeadCore, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use codec::{Decode, Encode};
use mev_shield_ibe_runtime_api::DkgConsensusSource;
use rand_core::{CryptoRng, RngCore};
use sp_core::{H256, Pair, blake2_256};
use stp_mev_shield_ibe::{
    BoundedDkgPublicShareAtoms, BoundedMasterPublicKey, BoundedPublicShare,
    IbeDkgPublicShareAtomV1, IbeEpochPublicKey, KEY_ID_LEN, MEV_SHIELD_IBE_VERSION,
};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

use super::crypto::{
    EpochDkgPublicOutput, EpochSecretShareBundle, PublicShare, PublicShareAtom, Scalar,
    WeightedSecretShareAtom, zeroize_bytes,
};
use super::dkg_weighting::{ActiveValidatorStake, DkgAtomPlan, plan_stake_weighted_atoms};

#[subtensor_macros::freeze_struct("4acb8cefc65d3547")]
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Debug, Encode, Decode)]
pub struct DkgRoundId {
    pub epoch: u64,
    pub key_id: [u8; KEY_ID_LEN],
    pub first_block: u64,
    pub last_block: u64,
    pub genesis_hash: H256,
}

#[subtensor_macros::freeze_struct("75383659b93a31b6")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct DkgDealerCommitmentV1 {
    pub version: u16,
    pub round: DkgRoundId,
    pub dealer_authority_id: Vec<u8>,
    pub dealer_stake: u128,
    /// Compressed g2^{a_i}, one item per polynomial coefficient.
    pub coefficient_commitments: Vec<Vec<u8>>,
    /// Schnorr PoK commitment `R = g2^k` proving knowledge of `a_{d,0}` (defeats rogue-key attacks).
    pub pok_commitment: Vec<u8>,
    /// Schnorr PoK scalar response `z = k + c * a_{d,0}`.
    pub pok_response: Vec<u8>,
    /// SCALE encoded encrypted shares. Broadcast; only recipient can decrypt its entry.
    pub encrypted_shares: Vec<DkgEncryptedShareV1>,
    /// Signature by the consensus/session authority over `dkg_dealer_commitment_payload_hash`.
    pub authority_signature: Vec<u8>,
}

#[subtensor_macros::freeze_struct("2683623657c7a320")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct DkgEncryptedShareV1 {
    pub sender_authority_id: Vec<u8>,
    pub recipient_authority_id: Vec<u8>,
    pub share_id: u32,
    pub sender_x25519_public_key: [u8; 32],
    pub recipient_x25519_public_key: [u8; 32],
    pub nonce: [u8; 24],
    /// XChaCha20-Poly1305 ciphertext of DkgPlainShareV1.
    pub ciphertext: Vec<u8>,
}

#[subtensor_macros::freeze_struct("2106aa278b64fa3d")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct DkgPlainShareV1 {
    pub version: u16,
    pub round: DkgRoundId,
    pub dealer_authority_id: Vec<u8>,
    pub recipient_authority_id: Vec<u8>,
    pub share_id: u32,
    /// Compressed scalar f_dealer(share_id).
    pub secret_scalar: Vec<u8>,
}

#[subtensor_macros::freeze_struct("15849353b55e082d")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct DkgAcceptanceVoteV1 {
    pub version: u16,
    pub round: DkgRoundId,
    pub voter_authority_id: Vec<u8>,
    pub accepted_dealer_authority_id: Vec<u8>,
    pub vote_hash: H256,
    pub authority_signature: Vec<u8>,
}

#[subtensor_macros::freeze_struct("12daef498bb7e0c7")]
#[derive(Clone, Debug, Encode, Decode)]
pub struct DkgOutputAttestationV1 {
    pub version: u16,
    pub round: DkgRoundId,
    pub consensus_source: DkgConsensusSource,
    /// Output key_id uniquely binding the finalized `(master_public_key, QUAL)` output.
    pub output_key_id: [u8; KEY_ID_LEN],
    pub authority_id: Vec<u8>,
    pub stake: u128,
    pub public_output_hash: H256,
    pub authority_signature: Vec<u8>,
}

#[derive(Clone)]
pub struct LocalDkgKeys {
    /// Primary local authority id used when constructing messages.
    pub authority_id: Vec<u8>,
    /// All consensus authority ids controlled by this node.  During the POA->POS
    /// transition the same node may control both Aura and BABE keys; incoming
    /// encrypted shares for either key should be accepted if the runtime plan
    /// selected that key.
    pub authority_ids: Vec<Vec<u8>>,
    pub x25519_secret: StaticSecret,
    pub x25519_public: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct VerifiedDealerShare {
    pub dealer_authority_id: Vec<u8>,
    pub share_id: u32,
    pub scalar: Scalar,
}

#[derive(Default, Clone, Debug)]
pub struct DkgRoundAccumulator {
    pub commitments: BTreeMap<Vec<u8>, DkgDealerCommitmentV1>,
    pub accepted_votes: BTreeMap<(Vec<u8>, Vec<u8>), DkgAcceptanceVoteV1>,
    pub local_verified_shares: BTreeMap<(Vec<u8>, u32), VerifiedDealerShare>,
    /// Keyed by `(public_output_hash, authority_id)` so competing QUAL views never clobber each other.
    pub output_attestations: BTreeMap<(H256, Vec<u8>), DkgOutputAttestationV1>,
}

pub fn derive_key_id(
    genesis_hash: H256,
    epoch: u64,
    first_block: u64,
    last_block: u64,
    plan_hash: H256,
) -> [u8; KEY_ID_LEN] {
    let h = blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.key-id",
            genesis_hash,
            epoch,
            first_block,
            last_block,
            plan_hash,
        )
            .encode(),
    );
    let mut key_id = [0u8; KEY_ID_LEN];
    key_id.copy_from_slice(&h[..KEY_ID_LEN]);
    key_id
}

/// Derive the canonical published epoch `key_id` binding `master_public_key` and `QUAL`,
/// ensuring distinct qualified dealer sets never collide or overwrite bundles on disk.
pub fn derive_output_key_id(
    genesis_hash: H256,
    epoch: u64,
    consensus_source: DkgConsensusSource,
    first_block: u64,
    last_block: u64,
    master_public_key: &[u8],
    qual_hash: H256,
) -> [u8; KEY_ID_LEN] {
    let h = blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.output-key-id",
            genesis_hash,
            epoch,
            consensus_source,
            first_block,
            last_block,
            master_public_key,
            qual_hash,
        )
            .encode(),
    );
    let mut key_id = [0u8; KEY_ID_LEN];
    key_id.copy_from_slice(&h[..KEY_ID_LEN]);
    key_id
}

pub fn qual_dealers_hash(accepted_dealers: &[DkgDealerCommitmentV1]) -> H256 {
    let mut items: Vec<(Vec<u8>, H256)> = accepted_dealers
        .iter()
        .map(|d| {
            (
                d.dealer_authority_id.clone(),
                dealer_commitment_payload_hash(d),
            )
        })
        .collect();
    items.sort();
    H256::from(blake2_256(
        &(b"bittensor.mev-shield.v2.dkg.qual", items).encode(),
    ))
}

pub fn dealer_commitment_payload_hash(msg: &DkgDealerCommitmentV1) -> H256 {
    H256::from(blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.dealer-commitment",
            &msg.round,
            &msg.dealer_authority_id,
            msg.dealer_stake,
            &msg.coefficient_commitments,
            &msg.pok_commitment,
            &msg.pok_response,
            &msg.encrypted_shares,
        )
            .encode(),
    ))
}

pub fn acceptance_vote_payload_hash(msg: &DkgAcceptanceVoteV1) -> H256 {
    H256::from(blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.acceptance-vote",
            &msg.round,
            &msg.voter_authority_id,
            &msg.accepted_dealer_authority_id,
            msg.vote_hash,
        )
            .encode(),
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn epoch_publication_payload_hash(
    genesis_hash: H256,
    epoch: u64,
    key_id: [u8; KEY_ID_LEN],
    first_block: u64,
    last_block: u64,
    consensus_source: DkgConsensusSource,
    master_public_key: &[u8],
    total_weight: u128,
    threshold_weight: u128,
    public_atoms: &[IbeDkgPublicShareAtomV1],
) -> H256 {
    mev_shield_ibe_runtime_api::dkg_public_output_hash(
        genesis_hash,
        epoch,
        key_id,
        first_block,
        last_block,
        consensus_source,
        master_public_key,
        total_weight,
        threshold_weight,
        public_atoms,
    )
}

pub fn output_attestation_payload_hash(msg: &DkgOutputAttestationV1) -> H256 {
    mev_shield_ibe_runtime_api::dkg_attestation_payload_hash(
        msg.round.genesis_hash,
        msg.round.epoch,
        msg.output_key_id,
        msg.consensus_source,
        msg.public_output_hash,
        &msg.authority_id,
        msg.stake,
    )
}

pub fn verify_sr25519_authority_signature(
    authority_id: &[u8],
    payload_hash: H256,
    signature: &[u8],
) -> bool {
    let Ok(public_bytes) = <[u8; 32]>::try_from(authority_id) else {
        return false;
    };
    let Ok(signature_bytes) = <[u8; 64]>::try_from(signature) else {
        return false;
    };
    let public = sp_core::sr25519::Public::from_raw(public_bytes);
    let signature = sp_core::sr25519::Signature::from_raw(signature_bytes);
    sp_core::sr25519::Pair::verify(&signature, payload_hash.as_fixed_bytes(), &public)
}

fn scalar_to_bytes(s: Scalar) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    s.serialize_compressed(&mut out)
        .map_err(|e| format!("serialize scalar: {e:?}"))?;
    Ok(out)
}

pub fn scalar_from_bytes_for_worker(bytes: &[u8]) -> Result<Scalar, String> {
    Scalar::deserialize_compressed(&mut &bytes[..])
        .map_err(|e| format!("deserialize scalar: {e:?}"))
}

fn public_share_to_bytes(p: PublicShare) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    p.serialize_compressed(&mut out)
        .map_err(|e| format!("serialize public share: {e:?}"))?;
    Ok(out)
}

fn public_share_from_bytes(bytes: &[u8]) -> Result<PublicShare, String> {
    PublicShare::deserialize_compressed(&mut &bytes[..])
        .map_err(|e| format!("deserialize public share: {e:?}"))
}

#[allow(clippy::arithmetic_side_effects)]
fn evaluate_poly(coefficients: &[Scalar], x: Scalar) -> Scalar {
    let mut acc = Scalar::zero();
    for coeff in coefficients.iter().rev() {
        acc *= x;
        acc += coeff;
    }
    acc
}

#[allow(clippy::arithmetic_side_effects)]
fn commitment_eval(commitments: &[PublicShare], x: Scalar) -> PublicShare {
    // Horner's method minimizes group operations.
    let mut acc = PublicShare::zero();
    for c in commitments.iter().rev() {
        acc = acc.mul(x);
        acc += *c;
    }
    acc
}

fn schnorr_pok_challenge(
    round: &DkgRoundId,
    dealer_authority_id: &[u8],
    c0_bytes: &[u8],
    pok_r_bytes: &[u8],
) -> Scalar {
    let hash = blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.schnorr-pok",
            round,
            dealer_authority_id,
            c0_bytes,
            pok_r_bytes,
        )
            .encode(),
    );
    Scalar::from_le_bytes_mod_order(&hash)
}

/// Returns `true` iff `pk` is a contributory (non-low-order, non-zero) Curve25519 point.
pub fn is_valid_x25519_public_key(pk: &[u8; 32]) -> bool {
    if pk == &[0u8; 32] {
        return false;
    }
    let probe = StaticSecret::from([7u8; 32]);
    probe
        .diffie_hellman(&X25519PublicKey::from(*pk))
        .was_contributory()
}

fn share_aead_aad(
    round: &DkgRoundId,
    sender_authority_id: &[u8],
    recipient_authority_id: &[u8],
    share_id: u32,
    sender_x25519_public_key: &[u8; 32],
    recipient_x25519_public_key: &[u8; 32],
) -> Vec<u8> {
    (
        b"bittensor.mev-shield.v2.dkg.share-aad",
        round,
        sender_authority_id,
        recipient_authority_id,
        share_id,
        sender_x25519_public_key,
        recipient_x25519_public_key,
    )
        .encode()
}

fn hpke_key(
    local_secret: &StaticSecret,
    remote_public: [u8; 32],
    round: &DkgRoundId,
    share_id: u32,
) -> Result<[u8; 32], String> {
    let shared = local_secret.diffie_hellman(&X25519PublicKey::from(remote_public));
    if !shared.was_contributory() {
        return Err("non-contributory X25519 shared secret (low-order public key)".into());
    }
    Ok(blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.hpke",
            shared.as_bytes(),
            round,
            share_id,
        )
            .encode(),
    ))
}

pub fn encrypt_share<R: RngCore + CryptoRng>(
    rng: &mut R,
    sender_authority_id: Vec<u8>,
    sender_secret: &StaticSecret,
    sender_public: [u8; 32],
    recipient_public: [u8; 32],
    round: &DkgRoundId,
    plain: &DkgPlainShareV1,
) -> Result<DkgEncryptedShareV1, String> {
    let mut key = hpke_key(sender_secret, recipient_public, round, plain.share_id)?;
    let cipher = XChaCha20Poly1305::new((&key).into());
    zeroize_bytes(&mut key);
    let nonce = XChaCha20Poly1305::generate_nonce(rng);
    let mut plaintext_bytes = plain.encode();
    let aad = share_aead_aad(
        round,
        &sender_authority_id,
        &plain.recipient_authority_id,
        plain.share_id,
        &sender_public,
        &recipient_public,
    );
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext_bytes.as_ref(),
                aad: aad.as_ref(),
            },
        )
        .map_err(|_| "encrypt DKG share".to_string());
    zeroize_bytes(&mut plaintext_bytes);
    let ciphertext = ciphertext?;
    let mut nonce_bytes = [0u8; 24];
    nonce_bytes.copy_from_slice(&nonce);
    Ok(DkgEncryptedShareV1 {
        sender_authority_id,
        recipient_authority_id: plain.recipient_authority_id.clone(),
        share_id: plain.share_id,
        sender_x25519_public_key: sender_public,
        recipient_x25519_public_key: recipient_public,
        nonce: nonce_bytes,
        ciphertext,
    })
}

pub fn decrypt_share(
    local_secret: &StaticSecret,
    expected_sender_x25519_public: [u8; 32],
    round: &DkgRoundId,
    encrypted: &DkgEncryptedShareV1,
) -> Result<DkgPlainShareV1, String> {
    if encrypted.sender_x25519_public_key != expected_sender_x25519_public {
        return Err("encrypted share sender X25519 key does not match authenticated key".into());
    }
    let mut key = hpke_key(
        local_secret,
        expected_sender_x25519_public,
        round,
        encrypted.share_id,
    )?;
    let cipher = XChaCha20Poly1305::new((&key).into());
    zeroize_bytes(&mut key);
    let aad = share_aead_aad(
        round,
        &encrypted.sender_authority_id,
        &encrypted.recipient_authority_id,
        encrypted.share_id,
        &expected_sender_x25519_public,
        &encrypted.recipient_x25519_public_key,
    );
    let mut plaintext = cipher
        .decrypt(
            XNonce::from_slice(&encrypted.nonce),
            Payload {
                msg: encrypted.ciphertext.as_ref(),
                aad: aad.as_ref(),
            },
        )
        .map_err(|_| "decrypt DKG share".to_string())?;
    let plain_res = DkgPlainShareV1::decode(&mut &plaintext[..])
        .map_err(|e| format!("decode DKG plain share: {e:?}"));
    zeroize_bytes(&mut plaintext);
    let plain = plain_res?;
    if plain.round != *round
        || plain.share_id != encrypted.share_id
        || plain.dealer_authority_id != encrypted.sender_authority_id
        || plain.recipient_authority_id != encrypted.recipient_authority_id
    {
        return Err("decrypted DKG share does not match envelope".into());
    }
    Ok(plain)
}

#[allow(clippy::arithmetic_side_effects)]
pub fn verify_dealer_commitment_structure_and_pok(
    commitment: &DkgDealerCommitmentV1,
    expected_threshold_atoms: usize,
) -> Result<(), String> {
    if expected_threshold_atoms == 0 {
        return Err("expected threshold is zero".into());
    }
    if commitment.coefficient_commitments.len() != expected_threshold_atoms {
        return Err(format!(
            "dealer polynomial commitment count {} != threshold {}",
            commitment.coefficient_commitments.len(),
            expected_threshold_atoms
        ));
    }
    let c0_bytes = commitment
        .coefficient_commitments
        .first()
        .ok_or_else(|| "empty dealer commitment".to_string())?;
    let c0 = public_share_from_bytes(c0_bytes)?;
    if c0.is_zero() {
        return Err("dealer constant commitment C_0 is point at infinity".into());
    }
    for coeff_bytes in commitment.coefficient_commitments.iter().skip(1) {
        let _ = public_share_from_bytes(coeff_bytes)?;
    }

    // Verify Schnorr Proof of Knowledge of a_{d,0} against C_0 = g2^{a_{d,0}}.
    let pok_r = public_share_from_bytes(&commitment.pok_commitment)?;
    if pok_r.is_zero() {
        return Err("dealer Schnorr PoK commitment is point at infinity".into());
    }
    let pok_z = scalar_from_bytes_for_worker(&commitment.pok_response)?;
    let challenge = schnorr_pok_challenge(
        &commitment.round,
        &commitment.dealer_authority_id,
        c0_bytes,
        &commitment.pok_commitment,
    );
    let lhs = <PublicShare as Group>::generator().mul(pok_z);
    let rhs = pok_r + c0.mul(challenge);
    if lhs != rhs {
        return Err("dealer Schnorr PoK verification failed".into());
    }
    Ok(())
}

#[allow(clippy::arithmetic_side_effects)]
pub fn build_dealer_commitment<R: RngCore + CryptoRng>(
    rng: &mut R,
    round: DkgRoundId,
    local: &LocalDkgKeys,
    local_stake: u128,
    atom_plan: &DkgAtomPlan<Vec<u8>>,
    authority_signature: Vec<u8>,
) -> Result<DkgDealerCommitmentV1, String> {
    let threshold_atoms: usize = atom_plan
        .threshold_weight
        .try_into()
        .map_err(|_| "threshold too large")?;
    if threshold_atoms == 0 {
        return Err("threshold is zero".into());
    }

    let mut coefficients: Vec<Scalar> = (0..threshold_atoms).map(|_| Scalar::rand(rng)).collect();
    if let Some(c0) = coefficients.first_mut() {
        while c0.is_zero() {
            *c0 = Scalar::rand(rng);
        }
    }
    let generator = <PublicShare as Group>::generator();
    let coefficient_commitments: Vec<Vec<u8>> = coefficients
        .iter()
        .map(|c| public_share_to_bytes(generator.mul(*c)))
        .collect::<Result<_, _>>()?;

    // Schnorr PoK of a_{d,0} bound to (round, dealer_authority_id, C_0, R).
    let a0 = *coefficients
        .first()
        .ok_or_else(|| "empty dealer polynomial".to_string())?;
    let c0_bytes = coefficient_commitments
        .first()
        .ok_or_else(|| "empty dealer commitments".to_string())?;
    let mut pok_nonce = Scalar::rand(rng);
    while pok_nonce.is_zero() {
        pok_nonce = Scalar::rand(rng);
    }
    let pok_commitment = public_share_to_bytes(generator.mul(pok_nonce))?;
    let challenge = schnorr_pok_challenge(&round, &local.authority_id, c0_bytes, &pok_commitment);
    let pok_response = scalar_to_bytes(pok_nonce + challenge * a0)?;

    let mut encrypted_shares = Vec::with_capacity(atom_plan.atoms.len());
    for atom in &atom_plan.atoms {
        if !is_valid_x25519_public_key(&atom.dkg_x25519_public_key) {
            continue;
        }
        let x = Scalar::from(u64::from(atom.share_id));
        let y = evaluate_poly(&coefficients, x);
        let mut secret_scalar = scalar_to_bytes(y)?;
        let plain = DkgPlainShareV1 {
            version: MEV_SHIELD_IBE_VERSION,
            round: round.clone(),
            dealer_authority_id: local.authority_id.clone(),
            recipient_authority_id: atom.authority_id.clone(),
            share_id: atom.share_id,
            secret_scalar: secret_scalar.clone(),
        };
        zeroize_bytes(&mut secret_scalar);
        let encrypted = encrypt_share(
            rng,
            local.authority_id.clone(),
            &local.x25519_secret,
            local.x25519_public,
            atom.dkg_x25519_public_key,
            &round,
            &plain,
        )?;
        encrypted_shares.push(encrypted);
    }

    Ok(DkgDealerCommitmentV1 {
        version: MEV_SHIELD_IBE_VERSION,
        round,
        dealer_authority_id: local.authority_id.clone(),
        dealer_stake: local_stake,
        coefficient_commitments,
        pok_commitment,
        pok_response,
        encrypted_shares,
        authority_signature,
    })
}

pub fn verify_plain_share(
    dealer: &DkgDealerCommitmentV1,
    share: &DkgPlainShareV1,
    expected_threshold_atoms: usize,
) -> Result<(), String> {
    if dealer.version != MEV_SHIELD_IBE_VERSION || share.version != MEV_SHIELD_IBE_VERSION {
        return Err("bad DKG version".into());
    }
    if dealer.round != share.round || dealer.dealer_authority_id != share.dealer_authority_id {
        return Err("DKG share round/dealer mismatch".into());
    }
    if share.share_id == 0 {
        return Err("share_id 0 is invalid".into());
    }
    if dealer.coefficient_commitments.len() != expected_threshold_atoms {
        return Err(format!(
            "dealer commitment degree mismatch: {} != {}",
            dealer.coefficient_commitments.len(),
            expected_threshold_atoms
        ));
    }
    let commitments: Vec<PublicShare> = dealer
        .coefficient_commitments
        .iter()
        .map(|c| public_share_from_bytes(c))
        .collect::<Result<_, _>>()?;
    let scalar = scalar_from_bytes_for_worker(&share.secret_scalar)?;
    let lhs = <PublicShare as Group>::generator().mul(scalar);
    let rhs = commitment_eval(&commitments, Scalar::from(u64::from(share.share_id)));
    if lhs != rhs {
        return Err("DKG share does not verify against dealer commitment".into());
    }
    Ok(())
}

#[allow(clippy::arithmetic_side_effects)]
pub fn finalize_local_output(
    round: &DkgRoundId,
    consensus_source: DkgConsensusSource,
    atom_plan: &DkgAtomPlan<Vec<u8>>,
    local_authority: &[u8],
    accepted_dealers: &[DkgDealerCommitmentV1],
    local_verified_shares: &[VerifiedDealerShare],
) -> Result<EpochSecretShareBundle, String> {
    let threshold_atoms: usize = atom_plan
        .threshold_weight
        .try_into()
        .map_err(|_| "threshold too large")?;
    if threshold_atoms == 0 {
        return Err("threshold is zero".into());
    }
    let accepted_ids: BTreeSet<Vec<u8>> = accepted_dealers
        .iter()
        .map(|d| d.dealer_authority_id.clone())
        .collect();
    if accepted_ids.is_empty() {
        return Err("no accepted DKG dealers".into());
    }

    // Validate every dealer's polynomial degree and Schnorr PoK, and pre-sum coefficient
    // commitments ONCE (`O(D * t)` G2 decompressions instead of `O(N * D * t)`).
    let mut summed_commitments = vec![PublicShare::zero(); threshold_atoms];
    for dealer in accepted_dealers {
        verify_dealer_commitment_structure_and_pok(dealer, threshold_atoms)?;
        for (acc, coeff_bytes) in summed_commitments
            .iter_mut()
            .zip(dealer.coefficient_commitments.iter())
        {
            *acc += public_share_from_bytes(coeff_bytes)?;
        }
    }
    let master_public = *summed_commitments
        .first()
        .ok_or_else(|| "empty summed commitments".to_string())?;
    if master_public.is_zero() {
        return Err("combined master public key is point at infinity".into());
    }
    let master_public_bytes = public_share_to_bytes(master_public)?;
    let master_public_key: BoundedMasterPublicKey = master_public_bytes
        .clone()
        .try_into()
        .map_err(|_| "master public key has wrong length".to_string())?;

    let qual_hash = qual_dealers_hash(accepted_dealers);
    let output_key_id = derive_output_key_id(
        round.genesis_hash,
        round.epoch,
        consensus_source,
        round.first_block,
        round.last_block,
        &master_public_bytes,
        qual_hash,
    );

    let mut by_share: BTreeMap<u32, Scalar> = BTreeMap::new();
    let mut local_share_ids = BTreeSet::<u32>::new();
    for atom in &atom_plan.atoms {
        if atom.authority_id.as_slice() == local_authority {
            local_share_ids.insert(atom.share_id);
        }
    }
    for share in local_verified_shares {
        if accepted_ids.contains(&share.dealer_authority_id)
            && local_share_ids.contains(&share.share_id)
        {
            by_share
                .entry(share.share_id)
                .and_modify(|s| *s += share.scalar)
                .or_insert(share.scalar);
        }
    }

    let mut public_atoms = Vec::with_capacity(atom_plan.atoms.len());
    let mut local_atoms = Vec::new();
    let generator = <PublicShare as Group>::generator();

    for atom in &atom_plan.atoms {
        let public = commitment_eval(&summed_commitments, Scalar::from(u64::from(atom.share_id)));
        let public_atom = PublicShareAtom {
            share_id: atom.share_id,
            weight: atom.weight,
            public_share: public_share_to_bytes(public)?,
        };
        if atom.authority_id.as_slice() == local_authority {
            let scalar = by_share
                .get(&atom.share_id)
                .ok_or_else(|| format!("missing local verified share {}", atom.share_id))?;
            let check = generator.mul(*scalar);
            if check != public {
                return Err(format!(
                    "local scalar/public mismatch for share_id {}",
                    atom.share_id
                ));
            }
            local_atoms.push(WeightedSecretShareAtom {
                public: public_atom.clone(),
                secret_scalar: scalar_to_bytes(*scalar)?,
            });
        }
        public_atoms.push(public_atom);
    }

    let epoch_public_atoms_vec = public_atoms
        .iter()
        .map(|atom| -> Result<IbeDkgPublicShareAtomV1, String> {
            let public_share: BoundedPublicShare = atom
                .public_share
                .clone()
                .try_into()
                .map_err(|_| "public DKG atom has wrong length".to_string())?;
            Ok(IbeDkgPublicShareAtomV1 {
                share_id: atom.share_id,
                weight: atom.weight,
                public_share,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let epoch_public_atoms: BoundedDkgPublicShareAtoms = epoch_public_atoms_vec
        .try_into()
        .map_err(|_| "too many DKG public atoms".to_string())?;
    let epoch_key = IbeEpochPublicKey {
        epoch: round.epoch,
        key_id: output_key_id,
        master_public_key,
        total_weight: atom_plan.total_weight,
        threshold_weight: atom_plan.threshold_weight,
        public_atoms: epoch_public_atoms,
        first_block: round.first_block,
        last_block: round.last_block,
    };

    Ok(EpochSecretShareBundle {
        public: EpochDkgPublicOutput {
            epoch_key,
            public_atoms,
        },
        validator_authority: local_authority.to_vec(),
        local_atoms,
    })
}

pub fn plan_from_runtime_authorities(
    authorities: Vec<(Vec<u8>, u128, [u8; 32])>,
    max_atoms: u32,
) -> Result<DkgAtomPlan<Vec<u8>>, String> {
    let validators = authorities
        .into_iter()
        .map(
            |(authority_id, stake, dkg_x25519_public_key)| ActiveValidatorStake {
                authority_id,
                stake,
                dkg_x25519_public_key,
            },
        )
        .collect::<Vec<_>>();
    let plan = plan_stake_weighted_atoms(&validators, max_atoms)
        .map_err(|e| format!("stake-weighted DKG plan failed: {e:?}"))?;
    if plan.threshold_weight == 0 || plan.threshold_weight > plan.total_weight {
        return Err(format!(
            "bad DKG threshold {} for total weight {}",
            plan.threshold_weight, plan.total_weight
        ));
    }
    Ok(plan)
}

pub fn round_id_hash(round: &DkgRoundId) -> H256 {
    H256::from(blake2_256(
        &(b"bittensor.mev-shield.v2.dkg.round-id".as_slice(), round).encode(),
    ))
}

pub fn dkg_transport_key_payload_hash_raw(
    epoch: u64,
    round_hash: H256,
    authority_id: &[u8],
    dkg_x25519_public_key: &[u8; 32],
) -> H256 {
    H256::from(blake2_256(
        &(
            b"mev-shield-ibe:dkg-transport-key:v2".as_slice(),
            epoch,
            round_hash,
            authority_id,
            dkg_x25519_public_key,
        )
            .encode(),
    ))
}

pub fn dkg_transport_key_payload_hash(
    round: &DkgRoundId,
    authority_id: &[u8],
    dkg_x25519_public_key: &[u8; 32],
) -> H256 {
    dkg_transport_key_payload_hash_raw(
        round.epoch,
        round_id_hash(round),
        authority_id,
        dkg_x25519_public_key,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod mev_shield_dkg_protocol_unit_tests {
    use super::*;

    fn round() -> DkgRoundId {
        DkgRoundId {
            epoch: 7,
            key_id: [9; KEY_ID_LEN],
            first_block: 700,
            last_block: 799,
            genesis_hash: H256::repeat_byte(0x42),
        }
    }

    fn encrypted_share(share_id: u32) -> DkgEncryptedShareV1 {
        DkgEncryptedShareV1 {
            sender_authority_id: b"dealer".to_vec(),
            recipient_authority_id: b"recipient".to_vec(),
            share_id,
            sender_x25519_public_key: [1; 32],
            recipient_x25519_public_key: [2; 32],
            nonce: [3; 24],
            ciphertext: vec![share_id as u8; 8],
        }
    }

    #[test]
    fn key_id_is_domain_separated_by_epoch_window_and_plan_hash() {
        let genesis = H256::repeat_byte(1);
        let a = derive_key_id(genesis, 10, 100, 199, H256::repeat_byte(2));
        assert_ne!(
            a,
            derive_key_id(genesis, 11, 100, 199, H256::repeat_byte(2))
        );
        assert_ne!(
            a,
            derive_key_id(genesis, 10, 101, 199, H256::repeat_byte(2))
        );
        assert_ne!(
            a,
            derive_key_id(genesis, 10, 100, 200, H256::repeat_byte(2))
        );
        assert_ne!(
            a,
            derive_key_id(genesis, 10, 100, 199, H256::repeat_byte(3))
        );
    }

    #[test]
    fn dealer_commitment_hash_ignores_signature_and_binds_payload() {
        let mut msg = DkgDealerCommitmentV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            round: round(),
            dealer_authority_id: b"dealer".to_vec(),
            dealer_stake: 10,
            coefficient_commitments: vec![vec![1, 2, 3]],
            pok_commitment: vec![4, 5, 6],
            pok_response: vec![7, 8, 9],
            encrypted_shares: vec![encrypted_share(1)],
            authority_signature: vec![1; 64],
        };

        let original = dealer_commitment_payload_hash(&msg);
        msg.authority_signature = vec![2; 64];
        assert_eq!(original, dealer_commitment_payload_hash(&msg));

        msg.encrypted_shares.push(encrypted_share(2));
        assert_ne!(original, dealer_commitment_payload_hash(&msg));
    }

    #[test]
    fn acceptance_vote_hash_ignores_signature_and_binds_voter_dealer_and_hash() {
        let mut vote = DkgAcceptanceVoteV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            round: round(),
            voter_authority_id: b"voter".to_vec(),
            accepted_dealer_authority_id: b"dealer".to_vec(),
            vote_hash: H256::repeat_byte(9),
            authority_signature: vec![1; 64],
        };

        let original = acceptance_vote_payload_hash(&vote);
        vote.authority_signature = vec![2; 64];
        assert_eq!(original, acceptance_vote_payload_hash(&vote));

        vote.accepted_dealer_authority_id = b"other".to_vec();
        assert_ne!(original, acceptance_vote_payload_hash(&vote));
    }

    #[test]
    fn output_publication_hash_binds_all_public_parameters() {
        let genesis = H256::repeat_byte(0xAA);
        let key_id = [1; KEY_ID_LEN];
        let hash = epoch_publication_payload_hash(
            genesis,
            7,
            key_id,
            70,
            79,
            DkgConsensusSource::PoaAuraRootValidators,
            &[8; 96],
            100,
            67,
            &[],
        );

        assert_ne!(
            hash,
            epoch_publication_payload_hash(
                H256::repeat_byte(0xBB),
                7,
                key_id,
                70,
                79,
                DkgConsensusSource::PoaAuraRootValidators,
                &[8; 96],
                100,
                67,
                &[]
            )
        );
        assert_ne!(
            hash,
            epoch_publication_payload_hash(
                genesis,
                7,
                key_id,
                70,
                79,
                DkgConsensusSource::PosBabeRootValidators,
                &[8; 96],
                100,
                67,
                &[]
            )
        );
        assert_ne!(
            hash,
            epoch_publication_payload_hash(
                genesis,
                7,
                key_id,
                70,
                79,
                DkgConsensusSource::PoaAuraRootValidators,
                &[9; 96],
                100,
                67,
                &[]
            )
        );
    }

    #[test]
    fn low_order_x25519_public_keys_are_rejected() {
        // All-zero and u=1 (order-4 low-order point on Curve25519).
        assert!(!is_valid_x25519_public_key(&[0u8; 32]));
        let mut u_one = [0u8; 32];
        u_one[0] = 1;
        assert!(!is_valid_x25519_public_key(&u_one));

        let secret = StaticSecret::from([42u8; 32]);
        let valid_pk = X25519PublicKey::from(&secret).to_bytes();
        assert!(is_valid_x25519_public_key(&valid_pk));
    }

    #[test]
    fn rogue_key_without_valid_pok_and_wrong_degree_are_rejected() {
        let r = round();
        let g = <PublicShare as Group>::generator();
        let secret_a = Scalar::from(7u64);
        let secret_b = Scalar::from(11u64);
        let c0 = public_share_to_bytes(g.mul(secret_a)).unwrap();
        let c1 = public_share_to_bytes(g.mul(secret_b)).unwrap();

        let bogus = DkgDealerCommitmentV1 {
            version: MEV_SHIELD_IBE_VERSION,
            round: r.clone(),
            dealer_authority_id: b"rogue".to_vec(),
            dealer_stake: 100,
            coefficient_commitments: vec![c0.clone(), c1.clone()],
            pok_commitment: c1.clone(),
            pok_response: scalar_to_bytes(Scalar::from(123u64)).unwrap(),
            encrypted_shares: Vec::new(),
            authority_signature: Vec::new(),
        };
        assert!(verify_dealer_commitment_structure_and_pok(&bogus, 2).is_err());

        // Wrong polynomial degree (3 != threshold 2) rejected.
        let mut wrong_degree = bogus.clone();
        wrong_degree.coefficient_commitments.push(c0);
        assert!(verify_dealer_commitment_structure_and_pok(&wrong_degree, 2).is_err());
    }
}
