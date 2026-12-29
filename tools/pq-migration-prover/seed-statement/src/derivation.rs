//! BIP32 key derivations shared by native clients and RISC Zero guests.
//!
//! These are deterministic, side-effect-free computations. Secret intermediates
//! are zeroized on drop. The BIP-39 PBKDF2 expansion is deliberately host-only.
use alloc::vec::Vec;
use ed25519_dalek::{SigningKey, VerifyingKey};
use hmac::{Hmac, Mac};
use k256::{
    ProjectivePoint, Scalar, SecretKey,
    elliptic_curve::{PrimeField, sec1::ToEncodedPoint},
};
use sha2::{Digest, Sha256, Sha512};
use tiny_keccak::{Hasher, Keccak};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const MAX_DERIVATION_DEPTH: usize = 8;
const HARDENED: u32 = 0x8000_0000;

pub fn validate_path(path: &[u32]) {
    assert!(
        !path.is_empty() && path.len() <= MAX_DERIVATION_DEPTH,
        "BIP32 path depth must be between 1 and 8"
    );
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
struct LedgerXprv {
    kl: [u8; 32],
    kr: [u8; 32],
    chain_code: [u8; 32],
}

impl LedgerXprv {
    fn from_seed(seed: &[u8; 64]) -> Self {
        let mut chain_input = Zeroizing::new([0u8; 65]);
        chain_input[0] = 1;
        chain_input[1..].copy_from_slice(seed);
        let chain_code = hmac_sha256(b"ed25519 seed", chain_input.as_ref());
        let mut private = Zeroizing::new(hmac_sha512(b"ed25519 seed", seed));
        while private[31] & 0x20 != 0 {
            private = Zeroizing::new(hmac_sha512(b"ed25519 seed", private.as_ref()));
        }
        private[0] &= 0xf8;
        private[31] &= 0x7f;
        private[31] |= 0x40;
        let mut kl = [0; 32];
        kl.copy_from_slice(&private[..32]);
        let mut kr = [0; 32];
        kr.copy_from_slice(&private[32..]);
        Self { kl, kr, chain_code }
    }

    fn derive_hardened(&mut self, index: u32) {
        assert!(index & HARDENED != 0, "Ledger paths must be hardened");
        let mut data = Zeroizing::new([0u8; 69]);
        data[1..33].copy_from_slice(&self.kl);
        data[33..65].copy_from_slice(&self.kr);
        data[65..].copy_from_slice(&index.to_le_bytes());
        let mut z = Zeroizing::new(hmac_sha512(&self.chain_code, data.as_ref()));
        data[0] = 1;
        let chain_code = hmac_sha512(&self.chain_code, data.as_ref());
        self.chain_code.copy_from_slice(&chain_code[32..]);

        // The reference uses 28-byte little-endian addition for kL and 32-byte
        // little-endian wrapping addition for kR. No curve reduction occurs here.
        let mut carry = 0u16;
        for byte in 0..28 {
            let sum = u16::from(self.kl[byte]) + 8 * u16::from(z[byte]) + carry;
            self.kl[byte] = sum as u8;
            carry = sum >> 8;
        }
        #[allow(clippy::needless_range_loop)]
        for byte in 28..32 {
            let sum = u16::from(self.kl[byte]) + carry;
            self.kl[byte] = sum as u8;
            carry = sum >> 8;
        }
        let mut carry = 0u16;
        for byte in 0..32 {
            let sum = u16::from(self.kr[byte]) + u16::from(z[32 + byte]) + carry;
            self.kr[byte] = sum as u8;
            carry = sum >> 8;
        }
        z.zeroize();
    }
}

/// Polkadot generic Ledger app (Zondax / polkadot-js hdLedger), not SLIP-10.
/// The final kL is intentionally used as an RFC8032 Ed25519 seed.
pub fn derive_ledger_ed25519_seed(seed: &[u8; 64], path: &[u32]) -> [u8; 32] {
    validate_path(path);
    let mut xprv = LedgerXprv::from_seed(seed);
    for &index in path {
        xprv.derive_hardened(index);
    }
    xprv.kl
}

pub fn derive_ledger_ed25519_public(seed: &[u8; 64], path: &[u32]) -> [u8; 32] {
    let secret = Zeroizing::new(derive_ledger_ed25519_seed(seed, path));
    VerifyingKey::from(&SigningKey::from_bytes(&secret)).to_bytes()
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
struct Secp256k1Xprv {
    scalar: [u8; 32],
    chain_code: [u8; 32],
}

fn secp_scalar(bytes: &[u8; 32]) -> Option<Scalar> {
    Scalar::from_repr((*bytes).into()).into()
}

fn secp_public(secret: &Secp256k1Xprv) -> k256::EncodedPoint {
    let scalar = secp_scalar(&secret.scalar).expect("validated BIP32 scalar");
    (ProjectivePoint::GENERATOR * scalar).to_encoded_point(true)
}

impl Secp256k1Xprv {
    fn from_seed(seed: &[u8; 64]) -> Self {
        let master = Zeroizing::new(hmac_sha512(b"Bitcoin seed", seed));
        assert!(
            secp_scalar(master[..32].try_into().expect("32 bytes")).is_some(),
            "BIP32 master IL is invalid"
        );
        let mut scalar = [0; 32];
        scalar.copy_from_slice(&master[..32]);
        let mut chain_code = [0; 32];
        chain_code.copy_from_slice(&master[32..]);
        Self { scalar, chain_code }
    }

    fn derive(&mut self, index: u32) {
        let mut data = Zeroizing::new([0u8; 37]);
        if index & HARDENED != 0 {
            data[1..33].copy_from_slice(&self.scalar);
        } else {
            let encoded = secp_public(self);
            data[..33].copy_from_slice(encoded.as_bytes());
        }
        data[33..].copy_from_slice(&index.to_be_bytes());
        let mut child = Zeroizing::new(hmac_sha512(&self.chain_code, data.as_ref()));
        let il = secp_scalar(child[..32].try_into().expect("32 bytes"));
        let Some(il) = il else {
            // BIP32 requires proceeding to the next index. Raw-index interfaces
            // cannot silently substitute that index, so reject this negligible case.
            panic!("BIP32 child IL is invalid");
        };
        let parent = secp_scalar(&self.scalar).expect("validated BIP32 parent");
        let sum = il + parent;
        assert!(!bool::from(sum.is_zero()), "BIP32 child key is zero");
        self.scalar = sum.to_bytes().into();
        self.chain_code.copy_from_slice(&child[32..]);
        child.zeroize();
    }
}

fn keccak256(bytes: &[u8]) -> [u8; 32] {
    let mut output = [0; 32];
    let mut hash = Keccak::v256();
    hash.update(bytes);
    hash.finalize(&mut output);
    output
}

/// Standard BIP32 secp256k1, including hardened and non-hardened CKDpriv.
pub fn derive_evm_secp256k1_address(seed: &[u8; 64], path: &[u32]) -> [u8; 20] {
    validate_path(path);
    let mut xprv = Secp256k1Xprv::from_seed(seed);
    for &index in path {
        xprv.derive(index);
    }
    let secret = SecretKey::from_bytes((&xprv.scalar).into()).expect("validated BIP32 key");
    let public = secret.public_key().to_encoded_point(false);
    let encoded = public.as_bytes();
    let hash = keccak256(&encoded[1..]);
    hash[12..].try_into().expect("20 bytes")
}

/// SCALE encoding of a u32 vector; part of the wallet PQ-seed domain input.
pub fn scale_path(path: &[u32]) -> Vec<u8> {
    assert!(path.len() < 64, "derivation path too deep");
    let mut encoded = Vec::with_capacity(1 + path.len() * 4);
    encoded.push((path.len() as u8) << 2);
    for index in path {
        encoded.extend_from_slice(&index.to_le_bytes());
    }
    encoded
}

/// PQ ξ derives from the unbroken BIP-39 preimage, never from a classical leaf key.
pub fn pq_seed_from_bip39(seed: &[u8; 64], path: &[u32], domain: &[u8]) -> [u8; 32] {
    validate_path(path);
    let mut hash = crate::Blake2b256::new();
    hash.update(seed);
    hash.update(domain);
    hash.update(scale_path(path));
    hash.finalize().into()
}

pub fn try_validate_path(path: &[u32]) -> Result<(), &'static str> {
    if path.is_empty() || path.len() > MAX_DERIVATION_DEPTH {
        return Err("BIP32 path depth must be between 1 and 8");
    }
    Ok(())
}

pub fn try_validate_ledger_path(path: &[u32]) -> Result<(), &'static str> {
    try_validate_path(path)?;
    if path.iter().any(|&index| index & HARDENED == 0) {
        return Err("Ledger paths must be hardened");
    }
    Ok(())
}

pub fn try_derive_ledger_ed25519_seed(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<[u8; 32], &'static str> {
    try_validate_ledger_path(path)?;
    Ok(derive_ledger_ed25519_seed(seed, path))
}

pub fn try_derive_ledger_ed25519_public(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<[u8; 32], &'static str> {
    try_validate_ledger_path(path)?;
    Ok(derive_ledger_ed25519_public(seed, path))
}

pub fn try_derive_evm_secp256k1_address(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<[u8; 20], &'static str> {
    try_validate_path(path)?;
    let master = Zeroizing::new(hmac_sha512(b"Bitcoin seed", seed));
    let master_il: &[u8; 32] = master[..32].try_into().expect("32 bytes");
    if secp_scalar(master_il).is_none() {
        return Err("BIP32 master IL is invalid");
    }
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(master_il);
    let mut chain_code = [0u8; 32];
    chain_code.copy_from_slice(&master[32..]);
    let mut xprv = Secp256k1Xprv { scalar, chain_code };
    for &index in path {
        let mut data = Zeroizing::new([0u8; 37]);
        if index & HARDENED != 0 {
            data[1..33].copy_from_slice(&xprv.scalar);
        } else {
            let encoded = secp_public(&xprv);
            data[..33].copy_from_slice(encoded.as_bytes());
        }
        data[33..].copy_from_slice(&index.to_be_bytes());
        let mut child = Zeroizing::new(hmac_sha512(&xprv.chain_code, data.as_ref()));
        let child_il: &[u8; 32] = child[..32].try_into().expect("32 bytes");
        let Some(il) = secp_scalar(child_il) else {
            return Err("BIP32 child IL is invalid");
        };
        let Some(parent) = secp_scalar(&xprv.scalar) else {
            return Err("BIP32 parent key is invalid");
        };
        let sum = il + parent;
        if bool::from(sum.is_zero()) {
            return Err("BIP32 child key is zero");
        }
        xprv.scalar = sum.to_bytes().into();
        xprv.chain_code.copy_from_slice(&child[32..]);
        child.zeroize();
    }
    let secret =
        SecretKey::from_bytes((&xprv.scalar).into()).map_err(|_| "invalid secp256k1 key")?;
    let public = secret.public_key().to_encoded_point(false);
    let encoded = public.as_bytes();
    let hash = keccak256(&encoded[1..]);
    Ok(hash[12..].try_into().expect("20 bytes"))
}

pub fn try_pq_seed_from_bip39(
    seed: &[u8; 64],
    path: &[u32],
    domain: &[u8],
) -> Result<[u8; 32], &'static str> {
    try_validate_path(path)?;
    Ok(pq_seed_from_bip39(seed, path, domain))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn ledger_path(coin: u32, account: u32, index: u32) -> [u32; 5] {
        [
            44 | HARDENED,
            coin | HARDENED,
            account | HARDENED,
            HARDENED,
            index | HARDENED,
        ]
    }

    #[test]
    fn ledger_rejects_non_hardened_path() {
        let seed = [7; 64];
        let result = std::panic::catch_unwind(|| derive_ledger_ed25519_public(&seed, &[0]));
        assert!(result.is_err());
    }

    #[test]
    fn fallible_derivation_validates_paths_without_panicking() {
        let seed = [7; 64];
        assert!(try_validate_path(&[]).is_err());
        assert!(try_validate_path(&[HARDENED; MAX_DERIVATION_DEPTH + 1]).is_err());
        assert!(try_validate_ledger_path(&[44 | HARDENED, 354 | HARDENED, 0]).is_err());
        assert!(try_derive_ledger_ed25519_seed(&seed, &[0]).is_err());
        assert!(try_derive_ledger_ed25519_public(&seed, &[0]).is_err());
        assert!(try_derive_evm_secp256k1_address(&seed, &[]).is_err());
        assert!(try_pq_seed_from_bip39(&seed, &[], crate::LEDGER_PQ_DOMAIN).is_err());

        let path = ledger_path(354, 0, 0);
        assert_eq!(
            try_derive_ledger_ed25519_public(&seed, &path).unwrap(),
            derive_ledger_ed25519_public(&seed, &path)
        );
        let evm_path = [44 | HARDENED, 60 | HARDENED, HARDENED, 0, 0];
        assert_eq!(
            try_derive_evm_secp256k1_address(&seed, &evm_path).unwrap(),
            derive_evm_secp256k1_address(&seed, &evm_path)
        );
        assert_eq!(
            try_pq_seed_from_bip39(&seed, &path, crate::LEDGER_PQ_DOMAIN).unwrap(),
            pq_seed_from_bip39(&seed, &path, crate::LEDGER_PQ_DOMAIN)
        );
    }

    #[cfg(feature = "host-mnemonic")]
    mod host_mnemonic_tests {
        use super::*;
        use alloc::vec::Vec;

        fn hex(bytes: &[u8]) -> Vec<u8> {
            let alphabet = b"0123456789abcdef";
            bytes
                .iter()
                .flat_map(|byte| {
                    [
                        alphabet[(byte >> 4) as usize],
                        alphabet[(byte & 15) as usize],
                    ]
                })
                .collect()
        }

        fn assert_hex(actual: &[u8], expected: &str) {
            assert_eq!(hex(actual), expected.as_bytes());
        }

        const ABANDON: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        const MNE_1: &str = "open jelly jeans corn ketchup supreme brief element armed lens vault weather original scissors rug priority vicious lesson raven spot gossip powder person volcano";

        fn seed(phrase: &str, passphrase: &str) -> [u8; 64] {
            crate::bip39_seed_from_mnemonic(phrase, passphrase)
        }

        #[test]
        fn bip39_passphrase_nfkd_normalization_matches_standard() {
            // NFC ("caf\u{00e9}") and NFD ("cafe\u{0301}") must derive the identical BIP-39 seed.
            let nfc = seed(ABANDON, "caf\u{00e9}");
            let nfd = seed(ABANDON, "cafe\u{0301}");
            assert_eq!(nfc, nfd);
            let parsed = parity_bip39::Mnemonic::parse_normalized(ABANDON).unwrap();
            assert_eq!(nfc, parsed.to_seed("caf\u{00e9}"));
            assert_eq!(nfd, parsed.to_seed("cafe\u{0301}"));
            // Compatibility decomposition (NFKD): fullwidth Latin vs ASCII.
            assert_eq!(seed(ABANDON, "\u{ff21}\u{ff22}"), seed(ABANDON, "AB"));
            assert_ne!(nfc, seed(ABANDON, "cafe"));
        }

        #[test]
        fn ledger_matches_polkadot_js_vectors() {
            let abandon = seed(ABANDON, "");
            let mne = seed(MNE_1, "testing");
            assert_hex(
                &derive_ledger_ed25519_seed(&abandon, &ledger_path(354, 0, 0)),
                "e8c68348586d53e4e8d1a864b0e4e17c75e4eb06e0c63c1432bef2ba29e69d41",
            );
            assert_hex(
                &derive_ledger_ed25519_public(&abandon, &ledger_path(354, 0, 0)),
                "45ba94a6b068f7330138bdb2f94e4c3fb89fc8b972c62cc398bd9e97147f79cb",
            );
            assert_hex(
                &derive_ledger_ed25519_public(&abandon, &ledger_path(354, 0, 1)),
                "26d2f335f575f7ba324d407ce6c5e7cecbde5fdcece2b3584db0c3149a5c8680",
            );
            assert_hex(
                &derive_ledger_ed25519_seed(&mne, &ledger_path(354, 0, 0)),
                "3890e8db837eba3f8f25215c753e1091062298ce671a51441e7ef89a7adc4f48",
            );
            assert_hex(
                &derive_ledger_ed25519_seed(&abandon, &ledger_path(434, 0, 0)),
                "98cb4e14e0e08ea876f88d728545ea7572dc07dbbe69f1731c418fb827e69d41",
            );
            // @polkadot/util-crypto derives f05d29... for MNE_1 plus the 25th
            // word "testing". f06730... is the same path without that passphrase.
            assert_hex(
                &derive_ledger_ed25519_seed(&mne, &ledger_path(434, 5, 7)),
                "f05d29e3fc9090386625bbd71e78fefd45141586f9b1e41c87d473997edc4f48",
            );
            let no_passphrase = seed(MNE_1, "");
            assert_hex(
                &derive_ledger_ed25519_seed(&no_passphrase, &ledger_path(434, 5, 7)),
                "f06730efb1e6ea59ac752a7c3620fade3909062fb88597856cc3af72045fa65a",
            );
        }

        #[test]
        fn evm_matches_independently_verified_vectors() {
            let seed = seed(ABANDON, "");
            let first = [44 | HARDENED, 60 | HARDENED, HARDENED, 0, 0];
            let second = [44 | HARDENED, 60 | HARDENED, HARDENED, 0, 1];
            assert_hex(
                &derive_evm_secp256k1_address(&seed, &first),
                "9858effd232b4033e47d90003d41ec34ecaeda94",
            );
            assert_hex(
                &derive_evm_secp256k1_address(&seed, &second),
                "6fac4d18c912343bf86fa7049364dd4e424ab9c0",
            );
        }

        #[test]
        fn guest_statement_rejects_an_uncommitted_pq_public_hash() {
            let seed = seed(ABANDON, "");
            let path = ledger_path(354, 0, 0);
            let encoded_path = scale_path(&path)[1..].to_vec();
            let pq_seed = pq_seed_from_bip39(&seed, &path, crate::LEDGER_PQ_DOMAIN);
            let unrelated = pq_seed_from_bip39(&seed, &path, b"another-domain");
            let public = [7; crate::PQ_PUBLIC_LEN];
            let input = crate::PublicInputs {
                address: derive_ledger_ed25519_public(&seed, &path),
                scheme: crate::CLASSICAL_LEDGER_ED25519_BIP32,
                pq_scheme: crate::KEY_ALG_ML_DSA_65,
                pq_public_hash: crate::key_commitment_hash(crate::KEY_ALG_ML_DSA_65, &unrelated),
                genesis_hash: [0x42; 32],
            };
            assert!(
                std::panic::catch_unwind(|| {
                    crate::prove_ledger_statement(seed, encoded_path, input, &public)
                })
                .is_err()
            );
            assert_eq!(public.len(), crate::PQ_PUBLIC_LEN);
            assert_ne!(pq_seed, unrelated);
        }

        #[test]
        fn pq_seed_matches_independent_blake2b_vector() {
            // Independent host calculation:
            // BLAKE2b-256(BIP39 seed || domain || SCALE([44', 354', 0', 0', 0'])).
            let seed = seed(ABANDON, "");
            let path = ledger_path(354, 0, 0);
            assert_hex(
                &scale_path(&path),
                "142c00008062010080000000800000008000000080",
            );
            assert_hex(
                &pq_seed_from_bip39(&seed, &path, b"bittensor/ml-dsa-65/ledger-ed25519"),
                "ea9520a5ba040f9dbef83162be632dc14f13c37f952e168238f025acf85d1b0a",
            );
        }
    }
}
