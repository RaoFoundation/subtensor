//! Wallet-native signing (`sr25519`/`ed25519`), universal DM encryption (Ristretto255 + X25519),
//! and symmetric-key private group encryption (`XChaCha20-Poly1305`).

#![allow(clippy::indexing_slicing)]

use crate::keys::{Keypair as WalletKeypair, CRYPTO_ED25519, CRYPTO_SR25519};
use crate::messaging::{blake2_256, AccountId, Error, StatementSignature, Topic};
use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use codec::{Decode, DecodeAll, Encode};
use curve25519_dalek::{
    constants::{RISTRETTO_BASEPOINT_POINT, X25519_BASEPOINT},
    edwards::CompressedEdwardsY,
    montgomery::MontgomeryPoint,
    ristretto::CompressedRistretto,
    scalar::Scalar,
    traits::IsIdentity,
};
use ed25519_zebra::{SigningKey as EdSigningKey, VerificationKey as EdVerificationKey};
use rand_core::{CryptoRng, RngCore};
use schnorrkel::{
    signing_context, Keypair as SrKeypair, PublicKey as SrPublicKey, SecretKey as SrSecretKey,
    Signature as SrSignature,
};
use sha2::{Digest as Sha2Digest, Sha512};
use zeroize::{Zeroize, Zeroizing};

const SUBSTRATE_CTX: &[u8] = b"substrate";
const ZERO_NONCE: [u8; 24] = [0u8; 24];

/// Encrypted DM envelope supporting delivery to any `sr25519` or `ed25519` address.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct DmEnvelope {
    pub salt: [u8; 24],
    pub sr_wrap: Option<([u8; 32], [u8; 48])>,
    pub ed_wrap: Option<([u8; 32], [u8; 48])>,
    pub ciphertext: Vec<u8>,
}

/// Encrypted private group envelope keyed by a shared 32-byte symmetric key.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct GroupEnvelope {
    pub salt: [u8; 24],
    pub ciphertext: Vec<u8>,
}

enum InnerKey {
    Sr25519(SrKeypair),
    Ed25519(EdSigningKey),
}

/// Signing and DM-encryption key bound to a chain `genesis` hash.
pub struct WalletKey {
    genesis: [u8; 32],
    inner: InnerKey,
}

impl WalletKey {
    pub fn from_keypair(genesis: [u8; 32], kp: &WalletKeypair) -> Result<Self, Error> {
        let mut raw = kp.private_key_bytes().ok_or(Error::InvalidKey)?;
        let res = match kp.crypto_type() {
            CRYPTO_SR25519 => {
                let sk = SrSecretKey::from_bytes(&raw).map_err(|_| Error::InvalidKey)?;
                Ok(Self {
                    genesis,
                    inner: InnerKey::Sr25519(SrKeypair::from(sk)),
                })
            }
            CRYPTO_ED25519 => {
                let mut seed: [u8; 32] =
                    raw.as_slice().try_into().map_err(|_| Error::InvalidKey)?;
                let sk = EdSigningKey::from(seed);
                seed.zeroize();
                Ok(Self {
                    genesis,
                    inner: InnerKey::Ed25519(sk),
                })
            }
            _ => Err(Error::InvalidKey),
        };
        raw.zeroize();
        res
    }

    pub fn genesis(&self) -> [u8; 32] {
        self.genesis
    }

    pub fn public(&self) -> [u8; 32] {
        match &self.inner {
            InnerKey::Sr25519(kp) => kp.public.to_bytes(),
            InnerKey::Ed25519(sk) => EdVerificationKey::from(sk).into(),
        }
    }

    pub fn sign(&self, message: &[u8]) -> StatementSignature {
        match &self.inner {
            InnerKey::Sr25519(kp) => StatementSignature::Sr25519(
                kp.sign(signing_context(SUBSTRATE_CTX).bytes(message))
                    .to_bytes(),
            ),
            InnerKey::Ed25519(sk) => StatementSignature::Ed25519(sk.sign(message).to_bytes()),
        }
    }

    fn secret_seed(&self) -> Zeroizing<[u8; 32]> {
        match &self.inner {
            InnerKey::Sr25519(kp) => {
                let mut raw = kp.secret.to_bytes();
                let mut out = Zeroizing::new([0u8; 32]);
                out.copy_from_slice(&raw[..32]);
                raw.zeroize();
                out
            }
            InnerKey::Ed25519(sk) => Zeroizing::new((*sk).into()),
        }
    }

    fn ephemeral_seed(&self, recipient: &AccountId, salt: &[u8; 24]) -> Zeroizing<[u8; 64]> {
        let seed = self.secret_seed();
        let mut h = Sha512::new();
        h.update(b"samp/dm-eph");
        h.update(self.genesis);
        h.update(*seed);
        h.update(recipient);
        h.update(salt);
        let mut digest = h.finalize();
        let mut out = Zeroizing::new([0u8; 64]);
        out.copy_from_slice(&digest);
        digest.zeroize();
        out
    }

    pub fn seal_dm<R: RngCore + CryptoRng>(
        &self,
        recipient: &AccountId,
        aad: &[u8],
        plaintext: &[u8],
        rng: &mut R,
    ) -> Result<Vec<u8>, Error> {
        let mut salt = [0u8; 24];
        rng.fill_bytes(&mut salt);
        let mut mk = Zeroizing::new([0u8; 32]);
        rng.fill_bytes(&mut *mk);

        let eph_seed = self.ephemeral_seed(recipient, &salt);
        let mut r_sr = Scalar::from_bytes_mod_order_wide(&eph_seed);
        let mut r_ed = Zeroizing::new([0u8; 32]);
        r_ed.copy_from_slice(&eph_seed[..32]);

        let sr_wrap = CompressedRistretto(*recipient)
            .decompress()
            .filter(|p| !p.is_identity())
            .and_then(|point| {
                let shared_pt = core::ops::Mul::mul(r_sr, point);
                if shared_pt.is_identity() {
                    return None;
                }
                let eph_pub = core::ops::Mul::mul(r_sr, RISTRETTO_BASEPOINT_POINT)
                    .compress()
                    .to_bytes();
                let shared = Zeroizing::new(shared_pt.compress().to_bytes());
                wrap_mk(
                    b"samp/dm-sr",
                    &self.genesis,
                    &shared,
                    &eph_pub,
                    recipient,
                    &salt,
                    aad,
                    &mk,
                )
                .ok()
                .map(|ct| (eph_pub, ct))
            });
        r_sr.zeroize();

        let ed_wrap = CompressedEdwardsY(*recipient)
            .decompress()
            .filter(|p| !p.is_small_order())
            .and_then(|ed_pt| {
                let shared = Zeroizing::new(ed_pt.to_montgomery().mul_clamped(*r_ed).to_bytes());
                if *shared == [0u8; 32] {
                    return None;
                }
                let eph_pub = X25519_BASEPOINT.mul_clamped(*r_ed).to_bytes();
                wrap_mk(
                    b"samp/dm-ed",
                    &self.genesis,
                    &shared,
                    &eph_pub,
                    recipient,
                    &salt,
                    aad,
                    &mk,
                )
                .ok()
                .map(|ct| (eph_pub, ct))
            });

        if sr_wrap.is_none() && ed_wrap.is_none() {
            return Err(Error::InvalidKey);
        }

        let body_key = Zeroizing::new(blake2_256(&[b"samp/dm-body", &self.genesis, &*mk, &salt]));
        let ciphertext = seal_xchacha_zero(&body_key, aad, plaintext)?;
        Ok(DmEnvelope {
            salt,
            sr_wrap,
            ed_wrap,
            ciphertext,
        }
        .encode())
    }

    pub fn open_dm(
        &self,
        aad: &[u8],
        encoded: &[u8],
        outgoing_recipient: Option<&AccountId>,
    ) -> Result<Vec<u8>, Error> {
        let env = DmEnvelope::decode_all(&mut &*encoded)
            .map_err(|_| Error::InvalidPayload("malformed DM envelope"))?;

        let mk_bytes = Zeroizing::new(if let Some(recipient) = outgoing_recipient {
            let eph_seed = self.ephemeral_seed(recipient, &env.salt);
            let mut unwrapped: Option<Vec<u8>> = None;
            if let Some((eph_pub, ct)) = env.sr_wrap {
                let mut r_sr = Scalar::from_bytes_mod_order_wide(&eph_seed);
                if let Some(point) = CompressedRistretto(*recipient)
                    .decompress()
                    .filter(|p| !p.is_identity())
                {
                    let shared =
                        Zeroizing::new(core::ops::Mul::mul(r_sr, point).compress().to_bytes());
                    unwrapped = unwrap_mk(
                        b"samp/dm-sr",
                        &self.genesis,
                        &shared,
                        &eph_pub,
                        recipient,
                        &env.salt,
                        aad,
                        &ct,
                    )
                    .ok();
                }
                r_sr.zeroize();
            }
            if unwrapped.is_none() {
                if let Some((eph_pub, ct)) = env.ed_wrap {
                    let mut r_ed = Zeroizing::new([0u8; 32]);
                    r_ed.copy_from_slice(&eph_seed[..32]);
                    if let Some(ed_pt) = CompressedEdwardsY(*recipient)
                        .decompress()
                        .filter(|p| !p.is_small_order())
                    {
                        let shared =
                            Zeroizing::new(ed_pt.to_montgomery().mul_clamped(*r_ed).to_bytes());
                        unwrapped = unwrap_mk(
                            b"samp/dm-ed",
                            &self.genesis,
                            &shared,
                            &eph_pub,
                            recipient,
                            &env.salt,
                            aad,
                            &ct,
                        )
                        .ok();
                    }
                }
            }
            unwrapped.ok_or(Error::CryptoFailed)?
        } else {
            let my_pub = self.public();
            match &self.inner {
                InnerKey::Sr25519(_) => {
                    let (eph_pub, ct) = env.sr_wrap.ok_or(Error::CryptoFailed)?;
                    let point = CompressedRistretto(eph_pub)
                        .decompress()
                        .filter(|p| !p.is_identity())
                        .ok_or(Error::CryptoFailed)?;
                    let seed = self.secret_seed();
                    let mut scalar = Scalar::from_bytes_mod_order(*seed);
                    let shared =
                        Zeroizing::new(core::ops::Mul::mul(scalar, point).compress().to_bytes());
                    scalar.zeroize();
                    unwrap_mk(
                        b"samp/dm-sr",
                        &self.genesis,
                        &shared,
                        &eph_pub,
                        &my_pub,
                        &env.salt,
                        aad,
                        &ct,
                    )?
                }
                InnerKey::Ed25519(sk) => {
                    let (eph_pub, ct) = env.ed_wrap.ok_or(Error::CryptoFailed)?;
                    let seed = Zeroizing::new(<[u8; 32]>::from(*sk));
                    let mut digest = Sha512::digest(*seed);
                    let mut scalar_bytes = Zeroizing::new([0u8; 32]);
                    scalar_bytes.copy_from_slice(&digest[..32]);
                    digest.zeroize();
                    let shared = Zeroizing::new(
                        MontgomeryPoint(eph_pub)
                            .mul_clamped(*scalar_bytes)
                            .to_bytes(),
                    );
                    if *shared == [0u8; 32] {
                        return Err(Error::CryptoFailed);
                    }
                    unwrap_mk(
                        b"samp/dm-ed",
                        &self.genesis,
                        &shared,
                        &eph_pub,
                        &my_pub,
                        &env.salt,
                        aad,
                        &ct,
                    )?
                }
            }
        });

        let mk = Zeroizing::new(
            <[u8; 32]>::try_from(mk_bytes.as_slice()).map_err(|_| Error::CryptoFailed)?,
        );
        let body_key = Zeroizing::new(blake2_256(&[
            b"samp/dm-body",
            &self.genesis,
            &*mk,
            &env.salt,
        ]));
        open_xchacha_zero(&body_key, aad, &env.ciphertext)
    }
}

/// Verifies a statement signature (`sr25519` or `ed25519`) under `signer`.
pub fn verify_signature(signer: &[u8; 32], message: &[u8], signature: &StatementSignature) -> bool {
    match signature {
        StatementSignature::Sr25519(sig_bytes) => SrPublicKey::from_bytes(signer)
            .ok()
            .zip(SrSignature::from_bytes(sig_bytes).ok())
            .is_some_and(|(pk, sig)| pk.verify_simple(SUBSTRATE_CTX, message, &sig).is_ok()),
        StatementSignature::Ed25519(sig_bytes) => {
            EdVerificationKey::try_from(*signer).is_ok_and(|vk| {
                vk.verify(&ed25519_zebra::Signature::from(*sig_bytes), message)
                    .is_ok()
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wrap_mk(
    label: &[u8],
    genesis: &[u8; 32],
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient: &AccountId,
    salt: &[u8; 24],
    aad: &[u8],
    mk: &[u8; 32],
) -> Result<[u8; 48], Error> {
    let wk = Zeroizing::new(blake2_256(&[
        label, genesis, shared, eph_pub, recipient, salt,
    ]));
    seal_xchacha_zero(&wk, aad, mk)?
        .try_into()
        .map_err(|_| Error::CryptoFailed)
}

#[allow(clippy::too_many_arguments)]
fn unwrap_mk(
    label: &[u8],
    genesis: &[u8; 32],
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient: &AccountId,
    salt: &[u8; 24],
    aad: &[u8],
    ct: &[u8; 48],
) -> Result<Vec<u8>, Error> {
    let wk = Zeroizing::new(blake2_256(&[
        label, genesis, shared, eph_pub, recipient, salt,
    ]));
    open_xchacha_zero(&wk, aad, ct)
}

fn seal_xchacha_zero(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    XChaCha20Poly1305::new(key.into())
        .encrypt(
            XNonce::from_slice(&ZERO_NONCE),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| Error::CryptoFailed)
}

fn open_xchacha_zero(key: &[u8; 32], aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&ZERO_NONCE),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| Error::CryptoFailed)
}

/// Per-recipient DM topic: `H("samp/inbox", g, recipient_key)`.
pub fn dm_topic(genesis: &[u8; 32], recipient: &AccountId) -> Topic {
    blake2_256(&[b"samp/inbox", genesis, recipient])
}

/// Private group topic derived from its shared 32-byte symmetric key: `H("samp/group-topic", g, K)`.
pub fn group_topic(genesis: &[u8; 32], group_key: &[u8; 32]) -> Topic {
    blake2_256(&[b"samp/group-topic", genesis, group_key])
}

/// Encrypts `plaintext` for a symmetric-key private group.
pub fn seal_group<R: RngCore + CryptoRng>(
    genesis: &[u8; 32],
    group_key: &[u8; 32],
    aad: &[u8],
    plaintext: &[u8],
    rng: &mut R,
) -> Result<Vec<u8>, Error> {
    let mut salt = [0u8; 24];
    rng.fill_bytes(&mut salt);
    let body_key = Zeroizing::new(blake2_256(&[b"samp/group-body", genesis, group_key, &salt]));
    let ciphertext = seal_xchacha_zero(&body_key, aad, plaintext)?;
    Ok(GroupEnvelope { salt, ciphertext }.encode())
}

/// Decrypts a symmetric-key private group envelope.
pub fn open_group(
    genesis: &[u8; 32],
    group_key: &[u8; 32],
    aad: &[u8],
    encoded: &[u8],
) -> Result<Vec<u8>, Error> {
    let env = GroupEnvelope::decode_all(&mut &*encoded)
        .map_err(|_| Error::InvalidPayload("malformed group envelope"))?;
    let body_key = Zeroizing::new(blake2_256(&[
        b"samp/group-body",
        genesis,
        group_key,
        &env.salt,
    ]));
    open_xchacha_zero(&body_key, aad, &env.ciphertext)
}
