use crate::PqScheme;
use fips204::{
    ml_dsa_65,
    traits::{KeyGen, SerDes, Signer, Verifier},
};

pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;
pub const ML_DSA_65_SIGNATURE_LEN: u32 = 3309;
pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";

pub fn valid_public_key(scheme: PqScheme, public: &[u8]) -> bool {
    match scheme {
        PqScheme::MlDsa65 => <[u8; ML_DSA_65_PUBLIC_KEY_LEN]>::try_from(public)
            .ok()
            .and_then(|bytes| ml_dsa_65::PublicKey::try_from_bytes(bytes).ok())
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
    }
}

/// Wallet-only signing. Uses the exact FIPS 204 ξ input to `KeyGen_internal`.
#[cfg(any(test, feature = "std"))]
pub fn ml_dsa_65_public_from_seed(seed: &[u8; 32]) -> [u8; ML_DSA_65_PUBLIC_KEY_LEN] {
    let (public, _) = ml_dsa_65::KG::keygen_from_seed(seed);
    public.into_bytes()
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

/// Deterministic cross-wallet derivation. No password normalization or extra hashing occurs here.
/// `substrate_seed` is the complete 64-byte substrate-bip39 seed, including an optional password.
#[cfg(feature = "std")]
pub fn derive_pq_seed(substrate_seed: &[u8; 64]) -> [u8; 32] {
    use blake2::{Digest, digest::consts::U32};
    type Blake2b256 = blake2::Blake2b<U32>;
    let mut hasher = Blake2b256::new();
    hasher.update(substrate_seed);
    hasher.update(b"bittensor/ml-dsa-65");
    hasher.finalize().into()
}

#[cfg(feature = "derive")]
pub fn derive_pq_seed_from_mnemonic(mnemonic: &str, password: &str) -> Option<[u8; 32]> {
    let parsed = bip39::Mnemonic::parse_normalized(mnemonic).ok()?;
    let (entropy, len) = parsed.to_entropy_array();
    let seed = substrate_bip39::seed_from_entropy(entropy.get(..len)?, password).ok()?;
    Some(derive_pq_seed(&seed))
}
