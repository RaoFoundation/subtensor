use crate::{KeyAlg, KeyCommitment, PqScheme};
use alloc::{string::ToString, vec::Vec};
use fips204::{
    ml_dsa_44, ml_dsa_65,
    traits::{KeyGen, SerDes, Signer, Verifier},
};
use fips205::traits::{KeyGen as _, SerDes as _, Signer as _, Verifier as _};

pub const ML_DSA_44_PUBLIC_KEY_LEN: usize = 1312;
pub const ML_DSA_44_SIGNATURE_LEN: u32 = 2420;
pub const ML_DSA_44_BINDING_DOMAIN: &[u8; 27] = b"bittensor/pq-bind/ml-dsa-44";
pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;
pub const ML_DSA_65_SIGNATURE_LEN: u32 = 3309;
pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";
pub const SLH_DSA_SHAKE_128S_PUBLIC_KEY_LEN: usize = 32;
pub const SLH_DSA_SHAKE_128S_SIGNATURE_LEN: u32 = 7856;
pub const SLH_BINDING_DOMAIN: &[u8; 36] = b"bittensor/pq-bind/slh-dsa-shake-128s";
pub const H160_BIND_DOMAIN: &[u8; 22] = b"bittensor/pq-bind-h160";
pub const H160_COMMITMENT_BIND_DOMAIN: &[u8] = b"bittensor/pq-bind-h160-commitment";
pub const KEY_COMMITMENT_DOMAIN: &[u8] = b"bittensor/pq-keys/commitment/v1";
pub const KEY_ALG_HASHED_V1_SR25519: u8 = 3;
pub const KEY_ALG_HASHED_V1_ED25519: u8 = 4;
pub const P384_TRANSACTION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1/transaction";
pub const P384_TRANSITION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1/transition";
pub const P384_DERIVATION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1";
pub const P384_PUBLIC_KEY_LEN: usize = 49;
pub const P384_SIGNATURE_LEN: usize = 96;

/// Commit to an algorithm-tagged public key without making the key an account identifier.
pub fn key_commitment(alg: KeyAlg, public: &[u8]) -> KeyCommitment {
    let mut input = Vec::with_capacity(
        KEY_COMMITMENT_DOMAIN
            .len()
            .saturating_add(1)
            .saturating_add(public.len()),
    );
    input.extend_from_slice(KEY_COMMITMENT_DOMAIN);
    input.push(alg.protocol_byte());
    input.extend_from_slice(public);
    KeyCommitment {
        alg,
        hash: sp_core::H256(sp_io::hashing::blake2_256(&input)),
    }
}

pub fn supported_commitment(commitment: &KeyCommitment) -> bool {
    !commitment.hash.is_zero() && matches!(commitment.alg, KeyAlg::P384Rolling | KeyAlg::MlDsa65)
}

pub fn valid_p384_public_key(public: &[u8; P384_PUBLIC_KEY_LEN]) -> bool {
    p384::ecdsa::VerifyingKey::from_sec1_bytes(public).is_ok()
}

/// SHA-384 prehash with low-S canonical signatures. `next` is part of the signed payload.
pub fn p384_signing_payload(payload: &[u8], next: &sp_core::H256) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        P384_TRANSACTION_DOMAIN
            .len()
            .saturating_add(payload.len())
            .saturating_add(32),
    );
    message.extend_from_slice(P384_TRANSACTION_DOMAIN);
    message.extend_from_slice(payload);
    message.extend_from_slice(next.as_bytes());
    message
}

/// SHA-384 prehash with low-S canonical signatures for algorithm-tagged transitions.
pub fn p384_transition_signing_payload(
    payload: &[u8],
    next_alg: u8,
    next_hash: &sp_core::H256,
) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        P384_TRANSITION_DOMAIN
            .len()
            .saturating_add(payload.len())
            .saturating_add(33),
    );
    message.extend_from_slice(P384_TRANSITION_DOMAIN);
    message.extend_from_slice(payload);
    message.push(next_alg);
    message.extend_from_slice(next_hash.as_bytes());
    message
}

fn verify_p384_prehash_digest(
    public: &[u8; P384_PUBLIC_KEY_LEN],
    signature: &[u8; P384_SIGNATURE_LEN],
    digest: &[u8],
) -> bool {
    use p384::ecdsa::signature::hazmat::PrehashVerifier;
    use p384::elliptic_curve::scalar::IsHigh;
    let Ok(signature) = p384::ecdsa::Signature::from_slice(signature) else {
        return false;
    };
    if bool::from(signature.s().is_high()) {
        return false;
    }
    let Ok(key) = p384::ecdsa::VerifyingKey::from_sec1_bytes(public) else {
        return false;
    };
    key.verify_prehash(digest, &signature).is_ok()
}

pub fn verify_p384_rolling(
    public: &[u8; P384_PUBLIC_KEY_LEN],
    signature: &[u8; P384_SIGNATURE_LEN],
    payload: &[u8],
    next: &sp_core::H256,
) -> bool {
    use sha2::{Digest, Sha384};
    let mut hasher = Sha384::new();
    hasher.update(P384_TRANSACTION_DOMAIN);
    hasher.update(payload);
    hasher.update(next.as_bytes());
    let digest = hasher.finalize();
    verify_p384_prehash_digest(public, signature, &digest)
}

pub fn verify_p384_rolling_transition(
    public: &[u8; P384_PUBLIC_KEY_LEN],
    signature: &[u8; P384_SIGNATURE_LEN],
    payload: &[u8],
    next_alg: u8,
    next_hash: &sp_core::H256,
) -> bool {
    use sha2::{Digest, Sha384};
    let mut hasher = Sha384::new();
    hasher.update(P384_TRANSITION_DOMAIN);
    hasher.update(payload);
    hasher.update([next_alg]);
    hasher.update(next_hash.as_bytes());
    let digest = hasher.finalize();
    verify_p384_prehash_digest(public, signature, &digest)
}

#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn derive_p384_scalar(seed: &[u8], index: u32) -> Option<p384::SecretKey> {
    use blake2::{Digest, digest::consts::U64};
    use p384::elliptic_curve::{Curve, bigint::U384};
    let mut counter = 0u32;
    loop {
        let mut h = blake2::Blake2b::<U64>::new();
        h.update(seed);
        h.update(P384_DERIVATION_DOMAIN);
        h.update(index.to_le_bytes());
        h.update(counter.to_le_bytes());
        let digest = h.finalize();
        let digest: [u8; 48] = digest.as_slice().get(..48)?.try_into().ok()?;
        let scalar = U384::from_be_slice(&digest);
        let reduced = scalar.rem(p384::NistP384::ORDER.as_nz_ref());
        if bool::from(!reduced.is_zero()) {
            let mut bytes = [0u8; 48];
            bytes.copy_from_slice(&reduced.to_be_bytes());
            return p384::SecretKey::from_slice(&bytes).ok();
        }
        counter = counter.checked_add(1)?;
    }
}

#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn p384_public_from_scalar(secret: &p384::SecretKey) -> [u8; P384_PUBLIC_KEY_LEN] {
    use p384::elliptic_curve::sec1::ToSec1Point;
    let encoded = secret.public_key().to_sec1_point(true);
    let mut public = [0u8; P384_PUBLIC_KEY_LEN];
    if let Some(bytes) = encoded.as_bytes().get(..P384_PUBLIC_KEY_LEN) {
        public.copy_from_slice(bytes);
    }
    public
}

#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn sign_p384_rolling(
    secret: &p384::SecretKey,
    payload: &[u8],
    next: &sp_core::H256,
) -> Option<[u8; P384_SIGNATURE_LEN]> {
    use p384::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
    use sha2::{Digest, Sha384};
    let digest = Sha384::digest(p384_signing_payload(payload, next));
    let signature: Signature = SigningKey::from(secret).sign_prehash(&digest).ok()?;
    let signature = signature.normalize_s();
    signature.to_bytes().as_slice().try_into().ok()
}

#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn sign_p384_rolling_transition(
    secret: &p384::SecretKey,
    payload: &[u8],
    next_alg: u8,
    next_hash: &sp_core::H256,
) -> Option<[u8; P384_SIGNATURE_LEN]> {
    use p384::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
    use sha2::{Digest, Sha384};
    let digest = Sha384::digest(p384_transition_signing_payload(
        payload, next_alg, next_hash,
    ));
    let signature: Signature = SigningKey::from(secret).sign_prehash(&digest).ok()?;
    let signature = signature.normalize_s();
    signature.to_bytes().as_slice().try_into().ok()
}

pub fn key_alg_label(alg: KeyAlg) -> &'static str {
    match alg {
        KeyAlg::P384Rolling => "p384-rolling",
        KeyAlg::MlDsa65 => "ml-dsa-65",
        KeyAlg::SlhDsaShake128s => "slh-dsa-shake-128s",
        KeyAlg::MlDsa44 => "ml-dsa-44",
    }
}

/// Byte-for-byte EIP-191 personal_sign statement shared by runtime and clients.
pub fn h160_bind_message(genesis: &[u8; 32], address: &sp_core::H160, public: &[u8]) -> Vec<u8> {
    use alloc::fmt::Write;
    let mut message = alloc::string::String::new();
    // Formatting fixed-size hexadecimal values and a fixed scheme cannot fail.
    let _ = write!(
        message,
        "{}\ngenesis: 0x{}\naddress: {address:?}\nscheme: ml-dsa-65\npq_key: 0x{}",
        alloc::string::String::from_utf8_lossy(H160_BIND_DOMAIN),
        hex::encode(genesis),
        hex::encode(sp_io::hashing::blake2_256(public)),
    );
    message.into_bytes()
}

/// Byte-for-byte EIP-191 personal_sign statement for H160 commitment bindings.
pub fn h160_commitment_bind_message(
    genesis: &[u8; 32],
    address: &sp_core::H160,
    commitment: &KeyCommitment,
) -> Vec<u8> {
    use alloc::fmt::Write;
    let mut message = alloc::string::String::new();
    let _ = write!(
        message,
        "{}\ngenesis: 0x{}\naddress: 0x{}\nalg: {}\ncommitment: 0x{}",
        alloc::string::String::from_utf8_lossy(H160_COMMITMENT_BIND_DOMAIN),
        hex::encode(genesis),
        hex::encode(address.as_bytes()),
        key_alg_label(commitment.alg),
        hex::encode(commitment.hash.as_bytes()),
    );
    message.into_bytes()
}

pub fn ethereum_message_hash(message: &[u8]) -> [u8; 32] {
    let mut prefixed = b"\x19Ethereum Signed Message:\n".to_vec();
    prefixed.extend_from_slice(message.len().to_string().as_bytes());
    prefixed.extend_from_slice(message);
    sp_io::hashing::keccak_256(&prefixed)
}

/// Reject high-s signatures before secp256k1 recovery to prevent malleability.
pub fn recover_eip191_signer(message: &[u8], signature: &[u8; 65]) -> Option<sp_core::H160> {
    let s = &signature[32..64];
    // secp256k1 n/2, big endian.
    const HALF_ORDER: [u8; 32] =
        hex_literal::hex!("7fffffffffffffffffffffffffffffff5d576e7357a4501ddfe92f46681b20a0");
    if s > HALF_ORDER.as_slice() || ![0, 1, 27, 28].contains(&signature[64]) {
        return None;
    }
    let mut recoverable = *signature;
    recoverable[64] = signature[64] % 27;
    let hash = ethereum_message_hash(message);
    let recovered = sp_io::crypto::secp256k1_ecdsa_recover(&recoverable, &hash).ok()?;
    let hash = sp_io::hashing::keccak_256(&recovered);
    Some(sp_core::H160::from_slice(&hash[12..]))
}

/// Reject high-s signatures before secp256k1 recovery to prevent malleability.
pub fn recover_h160_bind_signer(
    genesis: &[u8; 32],
    address: &sp_core::H160,
    public: &[u8],
    signature: &[u8; 65],
) -> Option<sp_core::H160> {
    recover_eip191_signer(&h160_bind_message(genesis, address, public), signature)
}

/// Reject high-s signatures before secp256k1 recovery for commitment bindings.
pub fn recover_h160_commitment_signer(
    genesis: &[u8; 32],
    address: &sp_core::H160,
    commitment: &KeyCommitment,
    signature: &[u8; 65],
) -> Option<sp_core::H160> {
    recover_eip191_signer(
        &h160_commitment_bind_message(genesis, address, commitment),
        signature,
    )
}

/// Payload signed by ML-DSA, with a fixed-size domain array (no Vec length).
pub fn h160_bind_pq_payload(genesis: &[u8; 32], address: &sp_core::H160) -> Vec<u8> {
    codec::Encode::encode(&(genesis, address, H160_BIND_DOMAIN))
}

pub fn valid_public_key(scheme: PqScheme, public: &[u8]) -> bool {
    match scheme {
        PqScheme::MlDsa44 => <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(public)
            .ok()
            .and_then(|bytes| ml_dsa_44::PublicKey::try_from_bytes(bytes).ok())
            .is_some(),
        PqScheme::MlDsa65 => <[u8; ML_DSA_65_PUBLIC_KEY_LEN]>::try_from(public)
            .ok()
            .and_then(|bytes| ml_dsa_65::PublicKey::try_from_bytes(bytes).ok())
            .is_some(),
        PqScheme::SlhDsaShake128s => <[u8; SLH_DSA_SHAKE_128S_PUBLIC_KEY_LEN]>::try_from(public)
            .ok()
            .and_then(|bytes| fips205::slh_dsa_shake_128s::PublicKey::try_from_bytes(bytes).ok())
            .is_some(),
    }
}

pub fn verify_pq_signature(
    scheme: PqScheme,
    public: &[u8],
    signature: &[u8],
    payload: &[u8],
) -> bool {
    match scheme {
        PqScheme::MlDsa44 => {
            let Ok(public) = <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(public) else {
                return false;
            };
            let Ok(signature) = <[u8; ML_DSA_44_SIGNATURE_LEN as usize]>::try_from(signature)
            else {
                return false;
            };
            ml_dsa_44::PublicKey::try_from_bytes(public)
                .map(|key| key.verify(payload, &signature, PQ_TRANSACTION_CONTEXT))
                .unwrap_or(false)
        }
        PqScheme::MlDsa65 => {
            let Ok(public) = <[u8; ML_DSA_65_PUBLIC_KEY_LEN]>::try_from(public) else {
                return false;
            };
            let Ok(signature) = <[u8; 3309]>::try_from(signature) else {
                return false;
            };
            ml_dsa_65::PublicKey::try_from_bytes(public)
                .map(|key| key.verify(payload, &signature, PQ_TRANSACTION_CONTEXT))
                .unwrap_or(false)
        }
        PqScheme::SlhDsaShake128s => {
            let Ok(public) = <[u8; SLH_DSA_SHAKE_128S_PUBLIC_KEY_LEN]>::try_from(public) else {
                return false;
            };
            let Ok(signature) = <[u8; 7856]>::try_from(signature) else {
                return false;
            };
            fips205::slh_dsa_shake_128s::PublicKey::try_from_bytes(public)
                .map(|key| key.verify(payload, &signature, PQ_TRANSACTION_CONTEXT))
                .unwrap_or(false)
        }
    }
}

/// Wallet-only signing. Uses the exact FIPS 204 ξ input to `KeyGen_internal`.
#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn ml_dsa_44_public_from_seed(seed: &[u8; 32]) -> [u8; ML_DSA_44_PUBLIC_KEY_LEN] {
    let (public, _) = ml_dsa_44::KG::keygen_from_seed(seed);
    public.into_bytes()
}

pub fn sign_ml_dsa_44(
    seed: &[u8; 32],
    message: &[u8],
    context: &[u8],
    randomness: &[u8; 32],
) -> Option<[u8; ML_DSA_44_SIGNATURE_LEN as usize]> {
    let (_, private) = ml_dsa_44::KG::keygen_from_seed(seed);
    private
        .try_sign_with_seed(randomness, message, context)
        .ok()
}

/// Derive FIPS 204 ML-DSA-44 ξ from a Substrate mini secret or raw 32-byte seed.
pub fn derive_ml_dsa_44_seed(mini_secret: &[u8; 32]) -> [u8; 32] {
    use blake2::{Digest, digest::consts::U32};
    type Blake2b256 = blake2::Blake2b<U32>;
    let mut hasher = Blake2b256::new();
    hasher.update(mini_secret);
    hasher.update(b"bittensor/ml-dsa-44");
    hasher.finalize().into()
}

/// Wallet-only signing. Uses the exact FIPS 204 ξ input to `KeyGen_internal`.
#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn ml_dsa_65_public_from_seed(seed: &[u8; 32]) -> [u8; ML_DSA_65_PUBLIC_KEY_LEN] {
    let (public, _) = ml_dsa_65::KG::keygen_from_seed(seed);
    public.into_bytes()
}

pub fn sign_slh_dsa_shake_128s(
    seed: &[u8; 48],
    message: &[u8],
    context: &[u8],
) -> Option<[u8; 7856]> {
    let sk_seed = <&[u8; 16]>::try_from(&seed[..16]).ok()?;
    let sk_prf = <&[u8; 16]>::try_from(&seed[16..32]).ok()?;
    let pk_seed = <&[u8; 16]>::try_from(&seed[32..]).ok()?;
    let (_, private) = fips205::slh_dsa_shake_128s::KG::keygen_from_seed(sk_seed, sk_prf, pk_seed);
    // Deterministic signing keeps wallet, SDK, and consensus signatures reproducible
    // and avoids requiring an operating-system RNG in the runtime.
    private.try_sign_deterministic(message, context).ok()
}

#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
pub fn derive_slh_dsa_shake_128s_seed(mini_secret: &[u8; 32]) -> [u8; 48] {
    use sha3::{
        Shake256,
        digest::{ExtendableOutput, Update, XofReader},
    };
    let mut shake = Shake256::default();
    shake.update(b"bittensor/slh-dsa-shake-128s/v1");
    shake.update(mini_secret);
    let mut result = [0; 48];
    shake.finalize_xof().read(&mut result);
    result
}

pub fn sign_ml_dsa_65(
    seed: &[u8; 32],
    message: &[u8],
    context: &[u8],
    randomness: &[u8; 32],
) -> Option<[u8; 3309]> {
    let (_, private) = ml_dsa_65::KG::keygen_from_seed(seed);
    private
        .try_sign_with_seed(randomness, message, context)
        .ok()
}

/// Derive FIPS 204 ξ from a Substrate mini secret or a raw 32-byte seed.
pub fn derive_pq_seed(mini_secret: &[u8; 32]) -> [u8; 32] {
    use blake2::{Digest, digest::consts::U32};
    type Blake2b256 = blake2::Blake2b<U32>;
    let mut hasher = Blake2b256::new();
    hasher.update(mini_secret);
    hasher.update(b"bittensor/ml-dsa-65");
    hasher.finalize().into()
}

#[cfg(feature = "derive")]
pub fn derive_pq_seed_from_mnemonic(mnemonic: &str, password: &str) -> Option<[u8; 32]> {
    let parsed = bip39::Mnemonic::parse_normalized(mnemonic).ok()?;
    let (entropy, len) = parsed.to_entropy_array();
    let mini_secret =
        substrate_bip39::mini_secret_from_entropy(entropy.get(..len)?, password).ok()?;
    Some(derive_pq_seed(mini_secret.as_bytes()))
}
