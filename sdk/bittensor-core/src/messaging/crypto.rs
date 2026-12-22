//! Wallet-native signing (`sr25519` and `ed25519`), universal zero-setup DM encryption
//! (Ristretto255 + X25519 + XChaCha20-Poly1305), and domain-separated derivations.

#![allow(clippy::indexing_slicing)]

use crate::keys::{Keypair as WalletKeypair, CRYPTO_ED25519, CRYPTO_SR25519};
use crate::messaging::{blake2_256, AccountId, Error, SpaceId, StatementSignature, Topic};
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
    signing_context, ExpansionMode, Keypair as SrKeypair, MiniSecretKey, PublicKey as SrPublicKey,
    SecretKey as SrSecretKey, Signature as SrSignature,
};
use sha2::{Digest as Sha2Digest, Sha512};
use zeroize::{Zeroize, Zeroizing};

const SUBSTRATE_CTX: &[u8] = b"substrate";
const ZERO_NONCE: [u8; 24] = [0u8; 24];

/// Encrypted DM envelope supporting zero-setup delivery to any `sr25519` or `ed25519` address.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct DmEnvelope {
    pub salt: [u8; 24],
    pub sr_wrap: Option<([u8; 32], [u8; 48])>,
    pub ed_wrap: Option<([u8; 32], [u8; 48])>,
    pub ciphertext: Vec<u8>,
}

enum InnerKey {
    Sr25519(SrKeypair),
    Ed25519(EdSigningKey),
}

/// Signing and DM-encryption key bound to a chain `genesis` hash, constructed from a
/// Bittensor `sr25519` or `ed25519` wallet keypair.
pub struct WalletKey {
    genesis: [u8; 32],
    inner: InnerKey,
}

impl WalletKey {
    /// Wrap a Bittensor wallet `Keypair` (`sr25519` or `ed25519` with private key material).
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

    /// Construct directly from a 32-byte sr25519 mini-secret seed (testing / Rust callers).
    pub fn from_sr25519_seed(genesis: [u8; 32], seed: [u8; 32]) -> Result<Self, Error> {
        let mini = MiniSecretKey::from_bytes(&seed).map_err(|_| Error::InvalidKey)?;
        Ok(Self {
            genesis,
            inner: InnerKey::Sr25519(mini.expand_to_keypair(ExpansionMode::Ed25519)),
        })
    }

    /// Construct directly from a 32-byte ed25519 seed (testing / Rust callers).
    pub fn from_ed25519_seed(genesis: [u8; 32], seed: [u8; 32]) -> Self {
        Self {
            genesis,
            inner: InnerKey::Ed25519(EdSigningKey::from(seed)),
        }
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
            InnerKey::Ed25519(sk) => {
                let raw: [u8; 32] = (*sk).into();
                Zeroizing::new(raw)
            }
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

    /// Encrypts `plaintext` directly to any `sr25519` or `ed25519` recipient address without
    /// needing to know which key scheme the recipient uses.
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

        let sr_wrap = if let Some(point) = CompressedRistretto(*recipient)
            .decompress()
            .filter(|p| !p.is_identity())
        {
            let eph_pub = core::ops::Mul::mul(r_sr, RISTRETTO_BASEPOINT_POINT)
                .compress()
                .to_bytes();
            let shared_pt = core::ops::Mul::mul(r_sr, point);
            if shared_pt.is_identity() {
                None
            } else {
                let mut shared = shared_pt.compress().to_bytes();
                let mut wk = dm_sr_wrap_key(&self.genesis, &shared, &eph_pub, recipient, &salt);
                shared.zeroize();
                let sealed = seal_xchacha_zero(&wk, aad, &*mk);
                wk.zeroize();
                let ct: [u8; 48] = sealed?.try_into().map_err(|_| Error::CryptoFailed)?;
                Some((eph_pub, ct))
            }
        } else {
            None
        };
        r_sr.zeroize();

        let ed_wrap = if let Some(ed_pt) = CompressedEdwardsY(*recipient)
            .decompress()
            .filter(|p| !p.is_small_order())
        {
            let mont_b = ed_pt.to_montgomery();
            let eph_pub = X25519_BASEPOINT.mul_clamped(*r_ed).to_bytes();
            let mut shared = mont_b.mul_clamped(*r_ed).to_bytes();
            if shared == [0u8; 32] {
                None
            } else {
                let mut wk = dm_ed_wrap_key(&self.genesis, &shared, &eph_pub, recipient, &salt);
                shared.zeroize();
                let sealed = seal_xchacha_zero(&wk, aad, &*mk);
                wk.zeroize();
                let ct: [u8; 48] = sealed?.try_into().map_err(|_| Error::CryptoFailed)?;
                Some((eph_pub, ct))
            }
        } else {
            None
        };

        if sr_wrap.is_none() && ed_wrap.is_none() {
            return Err(Error::InvalidKey);
        }

        let mut body_key = dm_body_key(&self.genesis, &mk, &salt);
        let ciphertext = seal_xchacha_zero(&body_key, aad, plaintext);
        body_key.zeroize();
        let env = DmEnvelope {
            salt,
            sr_wrap,
            ed_wrap,
            ciphertext: ciphertext?,
        };
        Ok(env.encode())
    }

    /// Decrypts a DM envelope as either the recipient (`outgoing_recipient == None`) or the
    /// original sender (`outgoing_recipient == Some(target_key)`).
    pub fn open_dm(
        &self,
        aad: &[u8],
        encoded: &[u8],
        outgoing_recipient: Option<&AccountId>,
    ) -> Result<Vec<u8>, Error> {
        let env = DmEnvelope::decode_all(&mut &*encoded)
            .map_err(|_| Error::InvalidPayload("malformed DM envelope"))?;
        if env.encode() != encoded {
            return Err(Error::InvalidPayload("non-canonical DM envelope"));
        }

        let mut mk_bytes = Zeroizing::new(if let Some(recipient) = outgoing_recipient {
            let eph_seed = self.ephemeral_seed(recipient, &env.salt);
            let mut unwrapped: Option<Vec<u8>> = None;
            if let Some((eph_pub, ct)) = env.sr_wrap {
                let mut r_sr = Scalar::from_bytes_mod_order_wide(&eph_seed);
                if let Some(point) = CompressedRistretto(*recipient)
                    .decompress()
                    .filter(|p| !p.is_identity())
                {
                    let mut shared = core::ops::Mul::mul(r_sr, point).compress().to_bytes();
                    let mut wk =
                        dm_sr_wrap_key(&self.genesis, &shared, &eph_pub, recipient, &env.salt);
                    shared.zeroize();
                    let res = open_xchacha_zero(&wk, aad, &ct);
                    wk.zeroize();
                    if let Ok(plain) = res {
                        unwrapped = Some(plain);
                    }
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
                        let mut shared = ed_pt.to_montgomery().mul_clamped(*r_ed).to_bytes();
                        let mut wk =
                            dm_ed_wrap_key(&self.genesis, &shared, &eph_pub, recipient, &env.salt);
                        shared.zeroize();
                        let res = open_xchacha_zero(&wk, aad, &ct);
                        wk.zeroize();
                        if let Ok(plain) = res {
                            unwrapped = Some(plain);
                        }
                    }
                }
            }
            unwrapped.ok_or(Error::CryptoFailed)?
        } else {
            let my_pub = self.public();
            match &self.inner {
                InnerKey::Sr25519(kp) => {
                    let (eph_pub, ct) = env.sr_wrap.ok_or(Error::CryptoFailed)?;
                    let point = CompressedRistretto(eph_pub)
                        .decompress()
                        .filter(|p| !p.is_identity())
                        .ok_or(Error::CryptoFailed)?;
                    let mut raw = kp.secret.to_bytes();
                    let mut scalar_bytes = [0u8; 32];
                    scalar_bytes.copy_from_slice(&raw[..32]);
                    raw.zeroize();
                    let mut scalar = Scalar::from_bytes_mod_order(scalar_bytes);
                    scalar_bytes.zeroize();
                    let mut shared = core::ops::Mul::mul(scalar, point).compress().to_bytes();
                    scalar.zeroize();
                    let mut wk =
                        dm_sr_wrap_key(&self.genesis, &shared, &eph_pub, &my_pub, &env.salt);
                    shared.zeroize();
                    let res = open_xchacha_zero(&wk, aad, &ct);
                    wk.zeroize();
                    res?
                }
                InnerKey::Ed25519(sk) => {
                    let (eph_pub, ct) = env.ed_wrap.ok_or(Error::CryptoFailed)?;
                    let mut seed: [u8; 32] = (*sk).into();
                    let mut digest = Sha512::digest(seed);
                    seed.zeroize();
                    let mut scalar_bytes = Zeroizing::new([0u8; 32]);
                    scalar_bytes.copy_from_slice(&digest[..32]);
                    digest.zeroize();
                    let mut shared = MontgomeryPoint(eph_pub)
                        .mul_clamped(*scalar_bytes)
                        .to_bytes();
                    if shared == [0u8; 32] {
                        return Err(Error::CryptoFailed);
                    }
                    let mut wk =
                        dm_ed_wrap_key(&self.genesis, &shared, &eph_pub, &my_pub, &env.salt);
                    shared.zeroize();
                    let res = open_xchacha_zero(&wk, aad, &ct);
                    wk.zeroize();
                    res?
                }
            }
        });

        let mut mk: [u8; 32] = mk_bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error::CryptoFailed)?;
        mk_bytes.zeroize();
        let mut body_key = dm_body_key(&self.genesis, &mk, &env.salt);
        mk.zeroize();
        let plain = open_xchacha_zero(&body_key, aad, &env.ciphertext);
        body_key.zeroize();
        plain
    }
}

/// Verifies a statement signature (`sr25519` or `ed25519`) under `signer`.
pub fn verify_signature(signer: &[u8; 32], message: &[u8], signature: &StatementSignature) -> bool {
    match signature {
        StatementSignature::Sr25519(sig_bytes) => {
            let Ok(pk) = SrPublicKey::from_bytes(signer) else {
                return false;
            };
            let Ok(sig) = SrSignature::from_bytes(sig_bytes) else {
                return false;
            };
            pk.verify_simple(SUBSTRATE_CTX, message, &sig).is_ok()
        }
        StatementSignature::Ed25519(sig_bytes) => {
            let Ok(vk) = EdVerificationKey::try_from(*signer) else {
                return false;
            };
            vk.verify(&ed25519_zebra::Signature::from(*sig_bytes), message)
                .is_ok()
        }
    }
}

fn seal_xchacha_zero(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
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
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(
            XNonce::from_slice(&ZERO_NONCE),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| Error::CryptoFailed)
}

/// Space ID matching on-chain `MessagingSpaces`: `H("samp/space", g)` for general, or
/// `H("samp/space", g, netuid_le16, counter_le64)` for a subnet.
pub fn space_id(genesis: &[u8; 32], subnet: Option<(u16, u64)>) -> SpaceId {
    match subnet {
        None => blake2_256(&[b"samp/space", genesis]),
        Some((netuid, counter)) => blake2_256(&[
            b"samp/space",
            genesis,
            &netuid.to_le_bytes(),
            &counter.to_le_bytes(),
        ]),
    }
}

/// Per-recipient DM topic: `H("samp/inbox", g, recipient_key)`.
pub fn dm_topic(genesis: &[u8; 32], recipient: &AccountId) -> Topic {
    blake2_256(&[b"samp/inbox", genesis, recipient])
}

fn dm_sr_wrap_key(
    genesis: &[u8; 32],
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient: &AccountId,
    salt: &[u8; 24],
) -> [u8; 32] {
    blake2_256(&[b"samp/dm-sr", genesis, shared, eph_pub, recipient, salt])
}

fn dm_ed_wrap_key(
    genesis: &[u8; 32],
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient: &AccountId,
    salt: &[u8; 24],
) -> [u8; 32] {
    blake2_256(&[b"samp/dm-ed", genesis, shared, eph_pub, recipient, salt])
}

fn dm_body_key(genesis: &[u8; 32], mk: &[u8; 32], salt: &[u8; 24]) -> [u8; 32] {
    blake2_256(&[b"samp/dm-body", genesis, mk, salt])
}
