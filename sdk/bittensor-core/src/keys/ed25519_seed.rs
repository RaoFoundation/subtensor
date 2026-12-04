//! Derive the seed before constructing the single, wiping Ed25519 signing key.

use codec::Encode;
use parity_bip39::{Language, Mnemonic};
use sp_core::crypto::{AddressUri, DeriveJunction, SecretStringError, DEV_PHRASE};
use zeroize::{Zeroize, Zeroizing};

pub(super) fn from_phrase(
    phrase: &str,
    password: Option<&str>,
) -> Result<Zeroizing<[u8; 32]>, SecretStringError> {
    let mnemonic = Mnemonic::parse_in(Language::English, phrase)
        .map_err(|_| SecretStringError::InvalidPhrase)?;
    let entropy = Zeroizing::new(mnemonic.to_entropy_array());
    let (bytes, len) = &*entropy;
    let expanded = Zeroizing::new(
        substrate_bip39::seed_from_entropy(&bytes[..*len], password.unwrap_or_default())
            .map_err(|_| SecretStringError::InvalidSeed)?,
    );
    let mut seed = Zeroizing::new([0; 32]);
    seed.copy_from_slice(&expanded[..32]);
    Ok(seed)
}

pub(super) fn from_uri(uri: &str) -> Result<Zeroizing<[u8; 32]>, SecretStringError> {
    let uri = AddressUri::parse(uri)?;
    let phrase = uri.phrase.unwrap_or(DEV_PHRASE);
    let mut seed = if let Some(hex) = phrase.strip_prefix("0x") {
        // sp-core strips one prefix before its hex decoder accepts another.
        let mut seed = Zeroizing::new([0; 32]);
        hex::decode_to_slice(hex.strip_prefix("0x").unwrap_or(hex), &mut *seed)
            .map_err(|_| SecretStringError::InvalidSeed)?;
        seed
    } else {
        from_phrase(phrase, uri.pass)?
    };

    for path in uri.paths {
        let DeriveJunction::Hard(mut chain_code) = DeriveJunction::from(path) else {
            return Err(SecretStringError::InvalidPath);
        };
        // Same SCALE preimage as sp_core::ed25519::derive_hard_junction.
        let preimage = Zeroizing::new(("Ed25519HDKD", &*seed, &chain_code).encode());
        chain_code.zeroize();
        *seed = sp_core::hashing::blake2_256(&preimage);
    }
    Ok(seed)
}
