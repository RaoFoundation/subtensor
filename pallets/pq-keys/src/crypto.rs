use crate::PqScheme;
use alloc::{string::ToString, vec::Vec};
use fips204::{
    ml_dsa_65,
    traits::{KeyGen, SerDes, Signer, Verifier},
};

pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;
pub const ML_DSA_65_SIGNATURE_LEN: u32 = 3309;
pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";
pub const H160_BIND_DOMAIN: &[u8; 22] = b"bittensor/pq-bind-h160";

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

fn ethereum_message_hash(message: &[u8]) -> [u8; 32] {
    let mut prefixed = b"\x19Ethereum Signed Message:\n".to_vec();
    prefixed.extend_from_slice(message.len().to_string().as_bytes());
    prefixed.extend_from_slice(message);
    sp_io::hashing::keccak_256(&prefixed)
}

/// Reject high-s signatures before secp256k1 recovery to prevent malleability.
pub fn recover_h160_bind_signer(
    genesis: &[u8; 32],
    address: &sp_core::H160,
    public: &[u8],
    signature: &[u8; 65],
) -> Option<sp_core::H160> {
    let s = &signature[32..64];
    // secp256k1 n/2, big endian.
    const HALF_ORDER: [u8; 32] =
        hex_literal::hex!("7fffffffffffffffffffffffffffffff5d576e7357a4501ddfe92f46681b20a0");
    if s > HALF_ORDER.as_slice() || ![0, 1, 27, 28].contains(&signature[64]) {
        return None;
    }
    let mut recoverable = *signature;
    recoverable[64] = signature[64] % 27;
    let hash = ethereum_message_hash(&h160_bind_message(genesis, address, public));
    let recovered = sp_io::crypto::secp256k1_ecdsa_recover(&recoverable, &hash).ok()?;
    let hash = sp_io::hashing::keccak_256(&recovered);
    Some(sp_core::H160::from_slice(&hash[12..]))
}

/// Payload signed by ML-DSA, with a fixed-size domain array (no Vec length).
pub fn h160_bind_pq_payload(genesis: &[u8; 32], address: &sp_core::H160) -> Vec<u8> {
    codec::Encode::encode(&(genesis, address, H160_BIND_DOMAIN))
}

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
#[cfg(any(test, feature = "std", feature = "runtime-benchmarks"))]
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
