//! In-guest BIP-39 mnemonic + PBKDF2 + Substrate SURI (hard/soft/password) +
//! Ledger + EVM statement supporting P-384 rolling, ML-DSA-65, SLH-DSA-SHAKE-128s,
//! and `pallet-hashed-accounts` V1 rotating Sr25519 / Ed25519 wallets.
#![no_std]
extern crate alloc;

use alloc::{borrow::Cow, format, vec::Vec};
use blake2::{Blake2b, Digest, digest::consts::U32};
use hmac::Hmac;
use pq_seed_statement::{
    CLASSICAL_EVM_SECP256K1_BIP32, CLASSICAL_LEDGER_ED25519_BIP32, CLASSICAL_SR25519,
    EvmPublicInputs, KEY_ALG_ML_DSA_65, KEY_ALG_P384_ROLLING, KEY_ALG_SLH_DSA_SHAKE128S,
    PQ_PUBLIC_LEN, PublicInputs, derivation, key_commitment_hash,
};
use schnorrkel::{
    ExpansionMode, MiniSecretKey,
    derive::{ChainCode, Derivation},
};
use sha2::Sha512;
use zeroize::{Zeroize, Zeroizing};

pub const CLASSICAL_ED25519: u8 = 1;
pub const SLH_PUBLIC_LEN: usize = 32;
pub const P384_PUBLIC_LEN: usize = 49;
/// Protocol key-algorithm tag for `pallet-hashed-accounts` V1 rotating Sr25519.
pub const KEY_ALG_HASHED_V1_SR25519: u8 = 3;
/// Protocol key-algorithm tag for `pallet-hashed-accounts` V1 rotating Ed25519.
pub const KEY_ALG_HASHED_V1_ED25519: u8 = 4;
pub const HASHED_V1_COMMITMENT_LEN: usize = 32;
pub const SECRET_KIND_MNEMONIC: u8 = 0;
pub const SECRET_KIND_RAW: u8 = 1;
pub const MAX_SURI_JUNCTIONS: usize = 16;

type Blake2b256 = Blake2b<U32>;

struct ZeroizeBytes(Vec<u8>);
impl Drop for ZeroizeBytes {
    fn drop(&mut self) {
        self.0.as_mut_slice().zeroize();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuriJunction {
    pub hard: bool,
    pub chain_code: [u8; 32],
}

fn blake2_256(data: &[u8]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(data);
    h.finalize().into()
}

fn scale_compact_u32(value: u32, out: &mut Vec<u8>) {
    if value < 1 << 6 {
        out.push((value as u8) << 2);
    } else if value < 1 << 14 {
        let v = ((value as u16) << 2) | 0b01;
        out.extend_from_slice(&v.to_le_bytes());
    } else if value < 1 << 30 {
        let v = (value << 2) | 0b10;
        out.extend_from_slice(&v.to_le_bytes());
    } else {
        out.push(0b11);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn encode_junction_code(code: &str) -> [u8; 32] {
    let mut cc = [0u8; 32];
    if let Ok(n) = code.parse::<u64>() {
        cc[..8].copy_from_slice(&n.to_le_bytes());
        return cc;
    }
    let bytes = code.as_bytes();
    let mut encoded = Vec::with_capacity(5 + bytes.len());
    scale_compact_u32(
        u32::try_from(bytes.len()).expect("junction length fits in u32"),
        &mut encoded,
    );
    encoded.extend_from_slice(bytes);
    if encoded.len() > 32 {
        cc = blake2_256(&encoded);
    } else {
        cc[..encoded.len()].copy_from_slice(&encoded);
    }
    cc
}

/// Parse a Substrate SURI junction suffix (e.g. `""`, `"//hard"`, `"/soft"`, `"//0/1//Alice"`).
/// Password (`///password`) is passed separately and must not appear here.
pub fn parse_suri_path(path: &str) -> Vec<SuriJunction> {
    if path.is_empty() {
        return Vec::new();
    }
    assert!(path.starts_with('/'), "SURI path must start with '/'");
    assert!(
        !path.contains("///"),
        "password must be supplied separately, not inside SURI path"
    );
    let mut junctions = Vec::new();
    let mut rest = path;
    while !rest.is_empty() {
        let (hard, after_slash) = if let Some(s) = rest.strip_prefix("//") {
            (true, s)
        } else if let Some(s) = rest.strip_prefix('/') {
            (false, s)
        } else {
            panic!("invalid SURI path separator");
        };
        let end = after_slash.find('/').unwrap_or(after_slash.len());
        let segment = &after_slash[..end];
        assert!(!segment.is_empty(), "empty SURI junction segment");
        junctions.push(SuriJunction {
            hard,
            chain_code: encode_junction_code(segment),
        });
        assert!(
            junctions.len() <= MAX_SURI_JUNCTIONS,
            "too many SURI derivation junctions"
        );
        rest = &after_slash[end..];
    }
    junctions
}

/// Substrate BIP-39 mini-secret derivation (matches `substrate_bip39::mini_secret_from_entropy`).
pub fn substrate_mini_secret_from_mnemonic(mnemonic: &str, password: &str) -> Zeroizing<[u8; 32]> {
    let parsed =
        parity_bip39::Mnemonic::parse_normalized(mnemonic).expect("invalid BIP-39 mnemonic");
    let (entropy, len) = parsed.to_entropy_array();
    let entropy = Zeroizing::new(entropy);
    assert!(
        (16..=32).contains(&len) && len % 4 == 0,
        "invalid BIP-39 entropy length"
    );
    let mut salt = ZeroizeBytes(Vec::with_capacity(8 + password.len()));
    salt.0.extend_from_slice(b"mnemonic");
    salt.0.extend_from_slice(password.as_bytes());
    let mut seed = Zeroizing::new([0u8; 64]);
    pbkdf2::pbkdf2::<Hmac<Sha512>>(&entropy[..len], salt.0.as_slice(), 2048, seed.as_mut())
        .expect("valid PBKDF2 parameters");
    let mut mini = Zeroizing::new([0u8; 32]);
    mini.copy_from_slice(&seed[..32]);
    mini
}

/// Standard BIP-39 64-byte seed derivation (for Ledger & EVM).
pub fn bip39_seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> Zeroizing<[u8; 64]> {
    let parsed =
        parity_bip39::Mnemonic::parse_normalized(mnemonic).expect("invalid BIP-39 mnemonic");
    let mut normalized_passphrase = Cow::Borrowed(passphrase);
    parity_bip39::Mnemonic::normalize_utf8_cow(&mut normalized_passphrase);
    let mut salt = ZeroizeBytes(Vec::from(&b"mnemonic"[..]));
    salt.0.extend_from_slice(normalized_passphrase.as_bytes());
    if let Cow::Owned(owned) = normalized_passphrase {
        drop(ZeroizeBytes(owned.into_bytes()));
    }
    let normalized = ZeroizeBytes(format!("{parsed}").into_bytes());
    let mut seed = Zeroizing::new([0u8; 64]);
    pbkdf2::pbkdf2::<Hmac<Sha512>>(
        normalized.0.as_slice(),
        salt.0.as_slice(),
        2048,
        seed.as_mut(),
    )
    .expect("valid PBKDF2 parameters");
    seed
}

fn derive_ed25519_hard_junction(secret_seed: &[u8; 32], cc: &[u8; 32]) -> [u8; 32] {
    // Matches `sp_core::ed25519`: `("Ed25519HDKD", secret_seed, cc).using_encoded(blake2_256)`.
    // SCALE encoding of `"Ed25519HDKD"` (len 11): compact byte `11 << 2 = 44`, then 11 ASCII bytes.
    let mut buf = Zeroizing::new([0u8; 1 + 11 + 32 + 32]);
    buf[0] = (11u8) << 2;
    buf[1..12].copy_from_slice(b"Ed25519HDKD");
    buf[12..44].copy_from_slice(secret_seed);
    buf[44..76].copy_from_slice(cc);
    blake2_256(buf.as_ref())
}

/// Deterministic zero RNG passed only to `schnorrkel::SecretKey::derived_key_simple_rng`.
/// Soft derivation uses the RNG solely to refresh the signing nonce; both the derived
/// scalar (`SecretKey::key`) and subsequent public-key / hard-junction outputs are
/// strictly deterministic and independent of the nonce.
struct ZeroNonceRng;
impl rand_core::RngCore for ZeroNonceRng {
    fn next_u32(&mut self) -> u32 {
        0
    }
    fn next_u64(&mut self) -> u64 {
        0
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        dest.fill(0);
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        dest.fill(0);
        Ok(())
    }
}
impl rand_core::CryptoRng for ZeroNonceRng {}

pub fn derive_substrate_public(
    mini_secret: &[u8; 32],
    scheme: u8,
    junctions: &[SuriJunction],
) -> [u8; 32] {
    match scheme {
        CLASSICAL_SR25519 => {
            let mut secret = MiniSecretKey::from_bytes(mini_secret)
                .expect("32-byte mini secret")
                .expand(ExpansionMode::Ed25519);
            for j in junctions {
                if j.hard {
                    secret = secret
                        .hard_derive_mini_secret_key(Some(ChainCode(j.chain_code)), b"")
                        .0
                        .expand(ExpansionMode::Ed25519);
                } else {
                    secret = secret
                        .derived_key_simple_rng(ChainCode(j.chain_code), &[], ZeroNonceRng)
                        .0;
                }
            }
            secret.to_public().to_bytes()
        }
        CLASSICAL_ED25519 => {
            let mut seed = Zeroizing::new(*mini_secret);
            for j in junctions {
                assert!(j.hard, "Ed25519 does not support soft SURI derivation");
                *seed = derive_ed25519_hard_junction(&seed, &j.chain_code);
            }
            ed25519_dalek::SigningKey::from_bytes(&seed)
                .verifying_key()
                .to_bytes()
        }
        _ => panic!("unsupported Substrate classical scheme"),
    }
}

pub fn validate_pq_commitment(alg: u8, pq_public: &[u8], expected_hash: &[u8; 32]) {
    match alg {
        KEY_ALG_P384_ROLLING => assert_eq!(pq_public.len(), P384_PUBLIC_LEN),
        KEY_ALG_ML_DSA_65 => assert_eq!(pq_public.len(), PQ_PUBLIC_LEN),
        KEY_ALG_SLH_DSA_SHAKE128S => assert_eq!(pq_public.len(), SLH_PUBLIC_LEN),
        KEY_ALG_HASHED_V1_SR25519 | KEY_ALG_HASHED_V1_ED25519 => {
            assert_eq!(pq_public.len(), HASHED_V1_COMMITMENT_LEN);
            assert_ne!(
                pq_public, &[0u8; HASHED_V1_COMMITMENT_LEN],
                "zero rotating wallet initial commitment"
            );
        }
        _ => panic!("unsupported PQ key algorithm"),
    }
    assert_eq!(
        *expected_hash,
        key_commitment_hash(alg, pq_public),
        "PQ commitment hash mismatch"
    );
}

fn parse_bip32_path_bytes(path: &[u8]) -> Vec<u32> {
    assert!(path.len() % 4 == 0, "invalid BIP-32 path encoding");
    path.chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")))
        .collect()
}

/// Core guest statement returning the exact 98-byte (`PublicInputs`) or
/// 86-byte (`EvmPublicInputs`) protocol journal bytes.
#[allow(clippy::too_many_arguments)]
pub fn prove_mnemonic_statement(
    statement: u8,
    address: &[u8],
    pq_scheme: u8,
    pq_public_hash: [u8; 32],
    genesis_hash: [u8; 32],
    pq_public: &[u8],
    secret_kind: u8,
    secret: &[u8],
    passphrase: &[u8],
    path: &[u8],
) -> Vec<u8> {
    validate_pq_commitment(pq_scheme, pq_public, &pq_public_hash);

    match statement {
        CLASSICAL_SR25519 | CLASSICAL_ED25519 => {
            let address: [u8; 32] = address.try_into().expect("32-byte Substrate address");
            let mini_secret = match secret_kind {
                SECRET_KIND_MNEMONIC => {
                    let mnemonic = core::str::from_utf8(secret).expect("UTF-8 mnemonic");
                    let password = core::str::from_utf8(passphrase).expect("UTF-8 password");
                    substrate_mini_secret_from_mnemonic(mnemonic, password)
                }
                SECRET_KIND_RAW => {
                    assert!(
                        passphrase.is_empty(),
                        "raw mini-secret must not carry a passphrase"
                    );
                    Zeroizing::new(secret.try_into().expect("32-byte mini secret"))
                }
                _ => panic!("unsupported secret kind"),
            };
            let suri_path = core::str::from_utf8(path).expect("UTF-8 SURI path");
            let junctions = parse_suri_path(suri_path);
            let derived = derive_substrate_public(&mini_secret, statement, &junctions);
            assert_eq!(derived, address, "derived Substrate public key != address");
            PublicInputs {
                address,
                scheme: statement,
                pq_scheme,
                pq_public_hash,
                genesis_hash,
            }
            .journal()
            .to_vec()
        }
        CLASSICAL_LEDGER_ED25519_BIP32 => {
            let address: [u8; 32] = address.try_into().expect("32-byte Ledger address");
            let seed = match secret_kind {
                SECRET_KIND_MNEMONIC => {
                    let mnemonic = core::str::from_utf8(secret).expect("UTF-8 mnemonic");
                    let pass = core::str::from_utf8(passphrase).expect("UTF-8 passphrase");
                    bip39_seed_from_mnemonic(mnemonic, pass)
                }
                SECRET_KIND_RAW => {
                    assert!(
                        passphrase.is_empty(),
                        "raw seed must not carry a passphrase"
                    );
                    Zeroizing::new(secret.try_into().expect("64-byte BIP-39 seed"))
                }
                _ => panic!("unsupported secret kind"),
            };
            let bip32 = parse_bip32_path_bytes(path);
            let derived = derivation::derive_ledger_ed25519_public(&seed, &bip32);
            assert_eq!(derived, address, "derived Ledger public key != address");
            PublicInputs {
                address,
                scheme: statement,
                pq_scheme,
                pq_public_hash,
                genesis_hash,
            }
            .journal()
            .to_vec()
        }
        CLASSICAL_EVM_SECP256K1_BIP32 => {
            let address: [u8; 20] = address.try_into().expect("20-byte EVM address");
            let seed = match secret_kind {
                SECRET_KIND_MNEMONIC => {
                    let mnemonic = core::str::from_utf8(secret).expect("UTF-8 mnemonic");
                    let pass = core::str::from_utf8(passphrase).expect("UTF-8 passphrase");
                    bip39_seed_from_mnemonic(mnemonic, pass)
                }
                SECRET_KIND_RAW => {
                    assert!(
                        passphrase.is_empty(),
                        "raw seed must not carry a passphrase"
                    );
                    Zeroizing::new(secret.try_into().expect("64-byte BIP-39 seed"))
                }
                _ => panic!("unsupported secret kind"),
            };
            let bip32 = parse_bip32_path_bytes(path);
            let derived = derivation::derive_evm_secp256k1_address(&seed, &bip32);
            assert_eq!(derived, address, "derived EVM address != target");
            EvmPublicInputs {
                address,
                scheme: statement,
                pq_scheme,
                pq_public_hash,
                genesis_hash,
            }
            .journal()
            .to_vec()
        }
        _ => panic!("unsupported migration statement"),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    const DEV_PHRASE: &str =
        "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    // Known Substrate //Alice sr25519 public key: 0xd43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d
    const ALICE_SR25519_PUB: [u8; 32] = [
        0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f,
        0xd6, 0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d,
        0xa2, 0x7d,
    ];

    // Known Substrate //Alice ed25519 public key: 0x88dc3417d5058ec4b4503e0c12ea1a0a89be200fe98922423d4334014fa6b0ee
    const ALICE_ED25519_PUB: [u8; 32] = [
        0x88, 0xdc, 0x34, 0x17, 0xd5, 0x05, 0x8e, 0xc4, 0xb4, 0x50, 0x3e, 0x0c, 0x12, 0xea, 0x1a,
        0x0a, 0x89, 0xbe, 0x20, 0x0f, 0xe9, 0x89, 0x22, 0x42, 0x3d, 0x43, 0x34, 0x01, 0x4f, 0xa6,
        0xb0, 0xee,
    ];

    #[test]
    fn substrate_dev_alice_sr25519_and_ed25519_match_known_vectors() {
        let initial_commitment = [0x42u8; 32];
        let sr_hash = key_commitment_hash(KEY_ALG_HASHED_V1_SR25519, &initial_commitment);
        let ed_hash = key_commitment_hash(KEY_ALG_HASHED_V1_ED25519, &initial_commitment);
        let genesis = [0x99u8; 32];

        let sr_journal = prove_mnemonic_statement(
            CLASSICAL_SR25519,
            &ALICE_SR25519_PUB,
            KEY_ALG_HASHED_V1_SR25519,
            sr_hash,
            genesis,
            &initial_commitment,
            SECRET_KIND_MNEMONIC,
            DEV_PHRASE.as_bytes(),
            b"",
            b"//Alice",
        );
        assert_eq!(sr_journal.len(), 98);
        assert_eq!(&sr_journal[..32], &ALICE_SR25519_PUB);
        assert_eq!(sr_journal[32], CLASSICAL_SR25519);
        assert_eq!(sr_journal[33], KEY_ALG_HASHED_V1_SR25519);
        assert_eq!(&sr_journal[34..66], &sr_hash);
        assert_eq!(&sr_journal[66..98], &genesis);

        let ed_journal = prove_mnemonic_statement(
            CLASSICAL_ED25519,
            &ALICE_ED25519_PUB,
            KEY_ALG_HASHED_V1_ED25519,
            ed_hash,
            genesis,
            &initial_commitment,
            SECRET_KIND_MNEMONIC,
            DEV_PHRASE.as_bytes(),
            b"",
            b"//Alice",
        );
        assert_eq!(ed_journal.len(), 98);
        assert_eq!(&ed_journal[..32], &ALICE_ED25519_PUB);
        assert_eq!(ed_journal[32], CLASSICAL_ED25519);
        assert_eq!(ed_journal[33], KEY_ALG_HASHED_V1_ED25519);
    }

    #[test]
    fn substrate_soft_numeric_and_password_derivations_and_evm_rotating_work() {
        // Test soft + numeric + password SURI path for Sr25519.
        let mini = substrate_mini_secret_from_mnemonic(DEV_PHRASE, "hunter2");
        let junctions =
            parse_suri_path("//0/soft-child//longer-than-thirty-two-bytes-junction-segment");
        assert_eq!(junctions.len(), 3);
        assert!(junctions[0].hard);
        assert!(!junctions[1].hard);
        assert!(junctions[2].hard);
        let derived = derive_substrate_public(&mini, CLASSICAL_SR25519, &junctions);
        let initial_commitment = [0x11u8; 32];
        let sr_hash = key_commitment_hash(KEY_ALG_HASHED_V1_SR25519, &initial_commitment);
        let journal = prove_mnemonic_statement(
            CLASSICAL_SR25519,
            &derived,
            KEY_ALG_HASHED_V1_SR25519,
            sr_hash,
            [0xaa; 32],
            &initial_commitment,
            SECRET_KIND_MNEMONIC,
            DEV_PHRASE.as_bytes(),
            b"hunter2",
            b"//0/soft-child//longer-than-thirty-two-bytes-junction-segment",
        );
        assert_eq!(journal.len(), 98);

        // EVM mnemonic -> HashedV1 rotating Ed25519.
        let evm_seed = bip39_seed_from_mnemonic(DEV_PHRASE, "");
        let evm_path: Vec<u32> = alloc::vec![0x8000_002c, 0x8000_003c, 0x8000_0000, 0, 0];
        let evm_addr = derivation::derive_evm_secp256k1_address(&evm_seed, &evm_path);
        let path_bytes: Vec<u8> = evm_path.iter().flat_map(|w| w.to_le_bytes()).collect();
        let evm_commitment = [0x77u8; 32];
        let evm_hash = key_commitment_hash(KEY_ALG_HASHED_V1_ED25519, &evm_commitment);
        let evm_journal = prove_mnemonic_statement(
            CLASSICAL_EVM_SECP256K1_BIP32,
            &evm_addr,
            KEY_ALG_HASHED_V1_ED25519,
            evm_hash,
            [0xbb; 32],
            &evm_commitment,
            SECRET_KIND_MNEMONIC,
            DEV_PHRASE.as_bytes(),
            b"",
            &path_bytes,
        );
        assert_eq!(evm_journal.len(), 86);
        assert_eq!(&evm_journal[..20], &evm_addr);
        assert_eq!(evm_journal[20], CLASSICAL_EVM_SECP256K1_BIP32);
        assert_eq!(evm_journal[21], KEY_ALG_HASHED_V1_ED25519);
    }

    #[test]
    fn existing_pq_algorithms_and_zero_commitment_rejection_work() {
        for (alg, payload_len) in [
            (KEY_ALG_P384_ROLLING, P384_PUBLIC_LEN),
            (KEY_ALG_ML_DSA_65, PQ_PUBLIC_LEN),
            (KEY_ALG_SLH_DSA_SHAKE128S, SLH_PUBLIC_LEN),
        ] {
            let payload = alloc::vec![0x55u8; payload_len];
            let expected = key_commitment_hash(alg, &payload);
            validate_pq_commitment(alg, &payload, &expected);
        }
        let zero = [0u8; 32];
        let zero_hash = key_commitment_hash(KEY_ALG_HASHED_V1_SR25519, &zero);
        assert!(
            std::panic::catch_unwind(|| {
                validate_pq_commitment(KEY_ALG_HASHED_V1_SR25519, &zero, &zero_hash)
            })
            .is_err()
        );
        let unknown_hash = key_commitment_hash(99, &[0x55u8; 32]);
        assert!(
            std::panic::catch_unwind(|| {
                validate_pq_commitment(99, &[0x55u8; 32], &unknown_hash)
            })
            .is_err()
        );
    }

    #[test]
    fn ed25519_rejects_soft_derivation() {
        let mini = substrate_mini_secret_from_mnemonic(DEV_PHRASE, "");
        let junctions = parse_suri_path("/soft");
        let res = std::panic::catch_unwind(|| {
            derive_substrate_public(&mini, CLASSICAL_ED25519, &junctions)
        });
        assert!(res.is_err());
    }
}
