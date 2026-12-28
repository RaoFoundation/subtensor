//! Subtensor's dual-scheme Aura pair and raw seal codec.

use codec::{Codec, Decode, Encode};
use sp_application_crypto::sr25519;
use sp_consensus_aura::Slot;
use sp_core::{
	crypto::{ByteArray, Derive, DeriveError, DeriveJunction, Pair, SecretStringError},
	sr25519::{Pair as SrPair, Signature as SrSignature},
};
use sp_keystore::{Keystore, KeystorePtr};
use std::{fmt::Debug, hash::Hash};
use subtensor_pq_consensus::{
	slh_dsa::Public, ConsensusSchemeId, PqAuthorityId, PqConsensusScheme, AURA_CONTEXT,
	PQ_CRYPTO_ID,
};

const LEGACY_SEAL_LEN: usize = 64;
const MAX_SEAL_LEN: usize =
	1 + <subtensor_pq_consensus::SlhDsaShake128s as PqConsensusScheme>::SIGNATURE_LEN;

fn pq_scheme(tag: u8) -> Option<ConsensusSchemeId> {
	match tag {
		1 => Some(ConsensusSchemeId::SlhDsaShake128s),
		2 => Some(ConsensusSchemeId::MlDsa44),
		3 => Some(ConsensusSchemeId::MlDsa65),
		4 => Some(ConsensusSchemeId::MlDsa87),
		_ => None,
	}
}

/// Aura operations which support both fixed-size legacy keys and variable-size PQ keys.
pub trait AuraConsensusPair: Send + Sync + Sized + 'static {
	/// Authority identifier used by the verifier and authoring worker.
	type Public: Codec + Clone + Eq + Debug + Hash + Send + Sync + 'static;
	/// Authority identifier carried on the legacy `AuraApi::authorities` runtime API.
	type ApiAuthorityId: Codec + Debug;
	/// Signature stored in the Aura seal digest.
	type Signature: Codec + Clone + Eq + Debug + Send + Sync + 'static;

	/// Convert a classical `AuraApi::authorities` entry into `Self::Public`.
	fn from_api_authority(id: Self::ApiAuthorityId) -> Self::Public;

	/// Decode an exact-length raw `AuraApi_authorities` payload from an older runtime.
	fn decode_legacy_authorities(raw: &[u8]) -> Option<Vec<Self::Public>>;

	/// Raw signer used in pre-upgrade Aura equivocation records, when this pair wraps it.
	fn legacy_equivocation_id(_public: &Self::Public) -> Option<&[u8; 32]> {
		None
	}

	/// Claim a slot when the expected authority is available locally.
	fn claim_slot(
		slot: Slot,
		scheme: AuraScheme,
		authorities: &[Self::Public],
		keystore: &KeystorePtr,
	) -> Option<Self::Public>;

	/// Sign a pre-header hash with the selected seal scheme.
	fn seal(
		header_hash: &[u8],
		scheme: AuraScheme,
		public: &Self::Public,
		keystore: &KeystorePtr,
	) -> Result<Self::Signature, String>;

	/// Select the seal scheme for `public` at `slot` given the PQ activation boundary `from_slot`.
	///
	/// Returns `None` when `public` does not match the active phase (e.g., a PQ key before
	/// `from_slot` or a legacy key at or after `from_slot`).
	fn scheme(public: &Self::Public, from_slot: Option<Slot>, slot: Slot) -> Option<AuraScheme>;

	/// Select the scheme of the scheduled author from the parent state's roster.
	fn roster_scheme(
		public: &Self::Public,
		authorities: &[Self::Public],
		from_slot: Option<Slot>,
		slot: Slot,
	) -> Option<AuraScheme> {
		if Self::legacy_equivocation_id(public).is_some() &&
			authorities.iter().any(|id| {
				Self::scheme(id, from_slot, slot).is_some_and(|s| matches!(s, AuraScheme::Pq(_)))
			}) {
			return Some(AuraScheme::Legacy)
		}
		Self::scheme(public, from_slot, slot)
	}

	/// Verify a seal using the selected scheme and expected authority.
	fn verify_scheme(
		seal: &Self::Signature,
		scheme: AuraScheme,
		message: &[u8],
		public: &Self::Public,
	) -> bool;
}

impl<P> AuraConsensusPair for P
where
	P: Pair + Send + Sync + 'static,
	P::Public: sp_application_crypto::AppPublic + Codec + Debug,
	P::Signature: Codec + Debug + TryFrom<Vec<u8>>,
{
	type Public = <P as Pair>::Public;
	type ApiAuthorityId = <P as Pair>::Public;
	type Signature = <P as Pair>::Signature;

	fn from_api_authority(id: Self::ApiAuthorityId) -> Self::Public {
		id
	}

	fn decode_legacy_authorities(raw: &[u8]) -> Option<Vec<Self::Public>> {
		codec::DecodeAll::decode_all(&mut &raw[..]).ok()
	}

	fn claim_slot(
		slot: Slot,
		_scheme: AuraScheme,
		authorities: &[Self::Public],
		keystore: &KeystorePtr,
	) -> Option<Self::Public> {
		crate::standalone::slot_author::<Self>(slot, authorities)
			.filter(|public| {
				keystore.has_keys(&[(public.to_raw_vec(), sp_application_crypto::key_types::AURA)])
			})
			.cloned()
	}

	fn seal(
		header_hash: &[u8],
		scheme: AuraScheme,
		public: &Self::Public,
		keystore: &KeystorePtr,
	) -> Result<Self::Signature, String> {
		if scheme != AuraScheme::Legacy {
			return Err("the legacy Aura pair only supports classical seals".into())
		}
		let bytes = Keystore::sign_with(
			keystore.as_ref(),
			<Self::Public as sp_application_crypto::AppCrypto>::ID,
			<Self::Public as sp_application_crypto::AppCrypto>::CRYPTO_ID,
			public.as_slice(),
			header_hash,
		)
		.map_err(|error| error.to_string())?
		.ok_or_else(|| "Aura key is not available".to_owned())?;
		bytes
			.as_slice()
			.try_into()
			.map_err(|_| "Aura keystore returned a non-canonical seal length".into())
	}

	fn scheme(_public: &Self::Public, _from_slot: Option<Slot>, _slot: Slot) -> Option<AuraScheme> {
		Some(AuraScheme::Legacy)
	}

	fn verify_scheme(
		seal: &Self::Signature,
		scheme: AuraScheme,
		message: &[u8],
		public: &Self::Public,
	) -> bool {
		scheme == AuraScheme::Legacy && <P as Pair>::verify(seal, message, public)
	}
}

/// Scheme selected from parent runtime state and the expected authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuraScheme {
	/// Sr25519, with the original 64-byte seal.
	Legacy,
	/// Post-quantum seal with an explicit scheme tag.
	Pq(ConsensusSchemeId),
}

impl AuraScheme {
	/// Select the fallback scheme when the authority list contains legacy keys.
	pub fn for_slot(from_slot: Option<Slot>, slot: Slot) -> Self {
		match from_slot {
			Some(from) if slot >= from => Self::Pq(ConsensusSchemeId::MlDsa44),
			_ => Self::Legacy,
		}
	}
}

/// Raw Aura seal. Its encoding has no SCALE enum discriminator.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct AuraSeal(Vec<u8>);

fn is_valid_seal_slice(bytes: &[u8]) -> bool {
	bytes.len() == LEGACY_SEAL_LEN ||
		bytes
			.first()
			.copied()
			.and_then(pq_scheme)
			.is_some_and(|scheme| bytes.len() == 1 + scheme.signature_len())
}

impl TryFrom<Vec<u8>> for AuraSeal {
	type Error = ();

	fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
		is_valid_seal_slice(&bytes).then_some(Self(bytes)).ok_or(())
	}
}

impl AuraSeal {
	/// Construct a seal, rejecting every non-canonical length or mismatched scheme.
	pub fn new(scheme: AuraScheme, bytes: Vec<u8>) -> Option<Self> {
		let valid = match scheme {
			AuraScheme::Legacy => bytes.len() == LEGACY_SEAL_LEN,
			AuraScheme::Pq(scheme) =>
				bytes.len() == 1 + scheme.signature_len() &&
					bytes.first().copied().and_then(pq_scheme) == Some(scheme),
		};
		valid.then_some(Self(bytes))
	}

	fn verify(&self, scheme: AuraScheme, message: &[u8], public: &PqAuthorityId) -> bool {
		match scheme {
			AuraScheme::Legacy => public.legacy_bytes().is_some_and(|public| {
				SrSignature::try_from(self.0.as_slice())
					.ok()
					.is_some_and(|signature| SrPair::verify(&signature, message, &(*public).into()))
			}),
			AuraScheme::Pq(scheme) =>
				public.scheme() == Some(scheme) &&
					self.0.first().copied().and_then(pq_scheme) == Some(scheme) &&
					self.0.len() == 1 + scheme.signature_len() &&
					scheme.verify(public.as_ref(), message, AURA_CONTEXT, &self.0[1..]),
		}
	}
}

impl Encode for AuraSeal {
	fn encode_to<T: codec::Output + ?Sized>(&self, dest: &mut T) {
		dest.write(&self.0)
	}
}

impl Decode for AuraSeal {
	fn decode<I: codec::Input>(input: &mut I) -> Result<Self, codec::Error> {
		const ERR: &str = "Aura seal has an unknown scheme or non-canonical length";
		if let Some(remaining) = input.remaining_len()? {
			if remaining == 0 || remaining > MAX_SEAL_LEN {
				return Err(ERR.into());
			}
			let first = input.read_byte()?;
			let expected_valid = remaining == LEGACY_SEAL_LEN ||
				pq_scheme(first).is_some_and(|scheme| remaining == 1 + scheme.signature_len());
			if !expected_valid {
				return Err(ERR.into());
			}
			let mut bytes = vec![0u8; remaining];
			bytes[0] = first;
			input.read(&mut bytes[1..])?;
			return Ok(Self(bytes));
		}

		let first = input.read_byte().map_err(|_| codec::Error::from(ERR))?;
		let max_len = pq_scheme(first)
			.map_or(LEGACY_SEAL_LEN, |scheme| LEGACY_SEAL_LEN.max(1 + scheme.signature_len()));
		let mut bytes = Vec::with_capacity(max_len);
		bytes.push(first);
		while let Ok(byte) = input.read_byte() {
			if bytes.len() >= max_len {
				return Err(ERR.into());
			}
			bytes.push(byte);
		}
		bytes.try_into().map_err(|_| ERR.into())
	}
}

impl AsRef<[u8]> for AuraSeal {
	fn as_ref(&self) -> &[u8] {
		&self.0
	}
}

impl AsMut<[u8]> for AuraSeal {
	fn as_mut(&mut self) -> &mut [u8] {
		&mut self.0
	}
}

impl TryFrom<&[u8]> for AuraSeal {
	type Error = ();

	fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
		is_valid_seal_slice(bytes).then(|| Self(bytes.to_vec())).ok_or(())
	}
}

impl ByteArray for AuraSeal {
	const LEN: usize = MAX_SEAL_LEN;
}
impl Derive for AuraSeal {}

/// Legacy pair used by stock Aura workers; the production PQ worker uses `PqAuraPair`.
#[derive(Clone)]
pub struct AuraPair(SrPair);

impl sp_core::crypto::CryptoType for AuraPair {
	type Pair = AuraPair;
}

impl Pair for AuraPair {
	type Public = sp_consensus_aura::sr25519::AuthorityId;
	type Seed = <SrPair as Pair>::Seed;
	type Signature = sp_consensus_aura::sr25519::AuthoritySignature;
	type ProofOfPossession = sp_consensus_aura::sr25519::AuthoritySignature;

	fn derive<Iter: Iterator<Item = DeriveJunction>>(
		&self,
		path: Iter,
		seed: Option<Self::Seed>,
	) -> Result<(Self, Option<Self::Seed>), DeriveError> {
		self.0.derive(path, seed).map(|(pair, seed)| (Self(pair), seed))
	}

	fn from_seed_slice(seed: &[u8]) -> Result<Self, SecretStringError> {
		SrPair::from_seed_slice(seed).map(Self)
	}

	#[cfg(feature = "full_crypto")]
	fn sign(&self, message: &[u8]) -> Self::Signature {
		self.0.sign(message).into()
	}

	fn verify<M: AsRef<[u8]>>(
		signature: &Self::Signature,
		message: M,
		public: &Self::Public,
	) -> bool {
		SrPair::verify(&signature.clone().into_inner(), message, &public.clone().into_inner())
	}

	fn public(&self) -> Self::Public {
		self.0.public().into()
	}

	fn to_raw_vec(&self) -> Vec<u8> {
		self.0.to_raw_vec()
	}
}

/// Byte-oriented pair used only to drive the dual-scheme Aura worker and verifier.
pub struct PqAuraPair;

impl AuraConsensusPair for PqAuraPair {
	type Public = PqAuthorityId;
	type ApiAuthorityId = sp_consensus_aura::sr25519::AuthorityId;
	type Signature = AuraSeal;

	fn from_api_authority(id: Self::ApiAuthorityId) -> Self::Public {
		PqAuthorityId::Legacy(id.into_inner().0)
	}

	fn decode_legacy_authorities(raw: &[u8]) -> Option<Vec<Self::Public>> {
		PqAuthorityId::decode_legacy_authorities(raw)
	}

	fn legacy_equivocation_id(public: &Self::Public) -> Option<&[u8; 32]> {
		public.legacy_bytes()
	}

	fn claim_slot(
		slot: Slot,
		scheme: AuraScheme,
		authorities: &[Self::Public],
		keystore: &KeystorePtr,
	) -> Option<Self::Public> {
		let public = crate::standalone::slot_author::<Self>(slot, authorities)?;
		let has_key = match scheme {
			AuraScheme::Legacy => public.legacy_bytes().is_some_and(|public| {
				keystore
					.sr25519_public_keys(sp_application_crypto::key_types::AURA)
					.into_iter()
					.any(|key| AsRef::<[u8]>::as_ref(&key) == public)
			}),
			AuraScheme::Pq(scheme) =>
				public.scheme() == Some(scheme) &&
					keystore.has_keys(&[(
						public.to_raw_vec(),
						sp_application_crypto::key_types::AURA,
					)]),
		};
		has_key.then(|| public.clone())
	}

	fn seal(
		header_hash: &[u8],
		scheme: AuraScheme,
		public: &Self::Public,
		keystore: &KeystorePtr,
	) -> Result<Self::Signature, String> {
		let crypto_id = match scheme {
			AuraScheme::Legacy => sr25519::CRYPTO_ID,
			AuraScheme::Pq(_) => PQ_CRYPTO_ID,
		};
		let public_key = match scheme {
			AuraScheme::Legacy => public.legacy_bytes().map(|public| public.to_vec()),
			AuraScheme::Pq(expected) if public.scheme() == Some(expected) =>
				Some(public.to_raw_vec()),
			AuraScheme::Pq(_) => None,
		}
		.ok_or_else(|| "Aura authority and seal scheme do not match".to_owned())?;
		let bytes = Keystore::sign_with(
			keystore.as_ref(),
			sp_application_crypto::key_types::AURA,
			crypto_id,
			&public_key,
			header_hash,
		)
		.map_err(|error| error.to_string())?
		.ok_or_else(|| "Aura key is not available".to_owned())?;
		let bytes = match scheme {
			AuraScheme::Legacy => bytes,
			AuraScheme::Pq(scheme) => [&[scheme as u8], bytes.as_slice()].concat(),
		};
		AuraSeal::new(scheme, bytes)
			.ok_or_else(|| "Aura keystore returned a non-canonical seal length".into())
	}

	fn scheme(public: &Self::Public, from_slot: Option<Slot>, slot: Slot) -> Option<AuraScheme> {
		let pq_active = from_slot.is_some_and(|from| slot >= from);
		match (public.scheme(), pq_active) {
			(None, false) => Some(AuraScheme::Legacy),
			(Some(scheme), true) => Some(AuraScheme::Pq(scheme)),
			_ => None,
		}
	}

	fn verify_scheme(
		seal: &Self::Signature,
		scheme: AuraScheme,
		message: &[u8],
		public: &Self::Public,
	) -> bool {
		seal.verify(scheme, message, public)
	}
}
impl sp_core::crypto::CryptoType for PqAuraPair {
	type Pair = AuraPair;
}

/// Verify using the explicitly selected scheme, not signature shape inference.
pub fn verify(seal: &AuraSeal, scheme: AuraScheme, message: &[u8], public: &PqAuthorityId) -> bool {
	seal.verify(scheme, message, public)
}

/// Convert a legacy SLH public key to its historical 32-byte authority ID.
pub fn slh_public_to_authority_id(public: &Public) -> PqAuthorityId {
	PqAuthorityId::Legacy(public.0)
}

/// Construct a signature with the production SLH context for node integration tests.
#[doc(hidden)]
pub fn sign_slh_for_test(pair: &subtensor_pq_consensus::slh_dsa::Pair, message: &[u8]) -> AuraSeal {
	AuraSeal::new(
		AuraScheme::Pq(ConsensusSchemeId::SlhDsaShake128s),
		[&[1], pair.sign_with_context(message, AURA_CONTEXT).as_ref()].concat(),
	)
	.expect("tagged SLH seal has canonical length")
}
