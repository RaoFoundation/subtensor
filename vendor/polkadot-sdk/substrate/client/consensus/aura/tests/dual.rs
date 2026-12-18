use codec::{Decode, Encode};
use sc_consensus_aura::{seal_on_blocking_worker, verify, AuraScheme, AuraSeal, PqAuraPair};
use sp_application_crypto::sr25519;
use sp_core::{crypto::Pair as _, sr25519::Pair as SrPair};
use sp_keystore::{Keystore, KeystorePtr};
use std::sync::{Arc, Mutex};
use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthorityId, PQ_CRYPTO_ID};

fn authority(scheme: ConsensusSchemeId) -> (PqAuthorityId, [u8; 32]) {
	let seed = [11; 32];
	(PqAuthorityId::new(scheme, scheme.public_from_seed(&seed).unwrap()).unwrap(), seed)
}

#[test]
fn seal_encoding_is_raw_and_strict() {
	let legacy = AuraSeal::new(AuraScheme::Legacy, vec![7; 64]).unwrap();
	assert_eq!(legacy.encode(), vec![7; 64]);
	assert_eq!(AuraSeal::decode(&mut vec![7; 64].as_slice()).unwrap(), legacy);
	for scheme in
		[ConsensusSchemeId::MlDsa44, ConsensusSchemeId::MlDsa65, ConsensusSchemeId::MlDsa87]
	{
		let mut bytes = vec![7; scheme.signature_len() + 1];
		bytes[0] = scheme as u8;
		let seal = AuraSeal::new(AuraScheme::Pq(scheme), bytes.clone()).unwrap();
		assert_eq!(seal.encode(), bytes);
		assert_eq!(AuraSeal::decode(&mut bytes.as_slice()).unwrap(), seal);
		assert!(AuraSeal::new(AuraScheme::Pq(scheme), vec![7; 64]).is_none());
		bytes[0] = 0;
		assert!(AuraSeal::new(AuraScheme::Pq(scheme), bytes).is_none());
	}
	assert!(AuraSeal::new(AuraScheme::Legacy, vec![7; 2421]).is_none());
	assert!(AuraSeal::decode(&mut vec![7; 65].as_slice()).is_err());
}

#[test]
fn explicit_scheme_controls_verification_and_switch_is_inclusive() {
	let message = b"pre-header hash";
	let legacy_pair = SrPair::from_seed(&[9; 32]);
	let public = PqAuthorityId::Legacy(legacy_pair.public().into());
	let legacy = AuraSeal::try_from(AsRef::<[u8]>::as_ref(&legacy_pair.sign(message))).unwrap();
	assert!(verify(&legacy, AuraScheme::Legacy, message, &public));
	assert!(!verify(&legacy, AuraScheme::Pq(ConsensusSchemeId::MlDsa44), message, &public));

	let (public, seed) = authority(ConsensusSchemeId::MlDsa44);
	let raw = ConsensusSchemeId::MlDsa44
		.sign(&seed, message, subtensor_pq_consensus::AURA_CONTEXT, None)
		.unwrap();
	let seal =
		AuraSeal::new(AuraScheme::Pq(ConsensusSchemeId::MlDsa44), [&[2], raw.as_slice()].concat())
			.unwrap();
	assert!(verify(&seal, AuraScheme::Pq(ConsensusSchemeId::MlDsa44), message, &public));
	assert!(!verify(&seal, AuraScheme::Legacy, message, &public));
	assert!(!verify(&seal, AuraScheme::Pq(ConsensusSchemeId::MlDsa65), message, &public));
	assert!(!verify(&seal, AuraScheme::Pq(ConsensusSchemeId::MlDsa44), b"other", &public));

	assert_eq!(AuraScheme::for_slot(Some(10.into()), 9.into()), AuraScheme::Legacy);
	assert_eq!(
		AuraScheme::for_slot(Some(10.into()), 10.into()),
		AuraScheme::Pq(ConsensusSchemeId::MlDsa44)
	);
	assert_eq!(AuraScheme::for_slot(None, u64::MAX.into()), AuraScheme::Legacy);
}

#[test]
fn mixed_levels_verify_and_cross_scheme_seals_fail() {
	let message = b"message";
	for scheme in
		[ConsensusSchemeId::MlDsa44, ConsensusSchemeId::MlDsa65, ConsensusSchemeId::MlDsa87]
	{
		let (public, seed) = authority(scheme);
		let signature =
			scheme.sign(&seed, message, subtensor_pq_consensus::AURA_CONTEXT, None).unwrap();
		let seal =
			AuraSeal::new(AuraScheme::Pq(scheme), [&[scheme as u8], signature.as_slice()].concat())
				.unwrap();
		assert!(verify(&seal, AuraScheme::Pq(scheme), message, &public));
		let other = if scheme == ConsensusSchemeId::MlDsa44 {
			ConsensusSchemeId::MlDsa65
		} else {
			ConsensusSchemeId::MlDsa44
		};
		assert!(!verify(&seal, AuraScheme::Pq(other), message, &public));
	}
}

struct TestMlKeystore {
	scheme: ConsensusSchemeId,
	seed: [u8; 32],
	public: PqAuthorityId,
	crypto_ids: Mutex<Vec<sp_core::crypto::CryptoTypeId>>,
	inner: sp_keystore::testing::MemoryKeystore,
}

impl Keystore for TestMlKeystore {
	fn sign_with(
		&self,
		id: sp_core::crypto::KeyTypeId,
		crypto_id: sp_core::crypto::CryptoTypeId,
		public: &[u8],
		msg: &[u8],
	) -> Result<Option<Vec<u8>>, sp_keystore::Error> {
		self.crypto_ids.lock().expect("test mutex").push(crypto_id);
		if crypto_id != PQ_CRYPTO_ID ||
			public != self.public.to_raw_vec() ||
			id != sp_application_crypto::key_types::AURA
		{
			return Ok(None);
		}
		let signature =
			self.scheme.sign(&self.seed, msg, subtensor_pq_consensus::AURA_CONTEXT, None);
		// The node keystore returns the exact FIPS signature. AuraSeal carries
		// the scheme prefix separately in its raw wire encoding.
		Ok(signature)
	}

	fn sr25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::sr25519::Public> {
		self.inner.sr25519_public_keys(id)
	}
	fn sr25519_generate_new(
		&self,
		id: sp_core::crypto::KeyTypeId,
		seed: Option<&str>,
	) -> Result<sp_core::sr25519::Public, sp_keystore::Error> {
		self.inner.sr25519_generate_new(id, seed)
	}
	fn sr25519_sign(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::sr25519::Public,
		msg: &[u8],
	) -> Result<Option<sp_core::sr25519::Signature>, sp_keystore::Error> {
		self.inner.sr25519_sign(id, public, msg)
	}
	fn sr25519_vrf_sign(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::sr25519::Public,
		data: &sp_core::sr25519::vrf::VrfSignData,
	) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, sp_keystore::Error> {
		self.inner.sr25519_vrf_sign(id, public, data)
	}
	fn sr25519_vrf_pre_output(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::sr25519::Public,
		input: &sp_core::sr25519::vrf::VrfInput,
	) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, sp_keystore::Error> {
		self.inner.sr25519_vrf_pre_output(id, public, input)
	}
	fn ed25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ed25519::Public> {
		self.inner.ed25519_public_keys(id)
	}
	fn ed25519_generate_new(
		&self,
		id: sp_core::crypto::KeyTypeId,
		seed: Option<&str>,
	) -> Result<sp_core::ed25519::Public, sp_keystore::Error> {
		self.inner.ed25519_generate_new(id, seed)
	}
	fn ed25519_sign(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::ed25519::Public,
		msg: &[u8],
	) -> Result<Option<sp_core::ed25519::Signature>, sp_keystore::Error> {
		self.inner.ed25519_sign(id, public, msg)
	}
	fn ecdsa_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
		self.inner.ecdsa_public_keys(id)
	}
	fn ecdsa_generate_new(
		&self,
		id: sp_core::crypto::KeyTypeId,
		seed: Option<&str>,
	) -> Result<sp_core::ecdsa::Public, sp_keystore::Error> {
		self.inner.ecdsa_generate_new(id, seed)
	}
	fn ecdsa_sign(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::ecdsa::Public,
		msg: &[u8],
	) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
		self.inner.ecdsa_sign(id, public, msg)
	}
	fn ecdsa_sign_prehashed(
		&self,
		id: sp_core::crypto::KeyTypeId,
		public: &sp_core::ecdsa::Public,
		msg: &[u8; 32],
	) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
		self.inner.ecdsa_sign_prehashed(id, public, msg)
	}
	fn insert(&self, id: sp_core::crypto::KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
		self.inner.insert(id, suri, public)
	}
	fn keys(&self, id: sp_core::crypto::KeyTypeId) -> Result<Vec<Vec<u8>>, sp_keystore::Error> {
		self.inner.keys(id)
	}
	fn has_keys(&self, public_keys: &[(Vec<u8>, sp_core::crypto::KeyTypeId)]) -> bool {
		public_keys.iter().all(|(public, id)| {
			public.as_slice() == self.public.to_raw_vec() &&
				*id == sp_application_crypto::key_types::AURA
		})
	}
}

#[tokio::test(flavor = "current_thread")]
async fn ml_keystore_signing_runs_on_blocking_worker() {
	let (public, seed) = authority(ConsensusSchemeId::MlDsa44);
	let store = Arc::new(TestMlKeystore {
		scheme: ConsensusSchemeId::MlDsa44,
		seed,
		public: public.clone(),
		crypto_ids: Default::default(),
		inner: Default::default(),
	});
	let seal = seal_on_blocking_worker::<PqAuraPair>(
		b"hash".to_vec(),
		AuraScheme::Pq(ConsensusSchemeId::MlDsa44),
		public.clone(),
		store.clone() as KeystorePtr,
	);
	tokio::pin!(seal);
	assert!(
		tokio::time::timeout(std::time::Duration::from_millis(100), async {
			assert!(futures::poll!(&mut seal).is_pending());
			tokio::time::sleep(std::time::Duration::from_millis(50)).await;
		})
		.await
		.is_ok(),
		"ML signing blocked the only reactor thread"
	);
	let seal = seal.await.unwrap();
	assert_eq!(seal.as_ref().len(), 2421);
	assert_eq!(*store.crypto_ids.lock().expect("test mutex"), vec![PQ_CRYPTO_ID]);
	assert!(verify(&seal, AuraScheme::Pq(ConsensusSchemeId::MlDsa44), b"hash", &public));

	let store = sp_keystore::testing::MemoryKeystore::new();
	let legacy_public = store
		.sr25519_generate_new(sp_application_crypto::key_types::AURA, None)
		.unwrap();
	let public = PqAuthorityId::Legacy(legacy_public.into());
	let legacy = store
		.sr25519_sign(sp_application_crypto::key_types::AURA, &legacy_public, b"hash")
		.unwrap()
		.unwrap();
	let legacy = AuraSeal::new(AuraScheme::Legacy, legacy.0.to_vec()).unwrap();
	assert!(verify(&legacy, AuraScheme::Legacy, b"hash", &public));
	assert_eq!(sr25519::CRYPTO_ID.0, *b"sr25");
}

#[test]
fn scheme_selection_enforces_activation_slot_boundary() {
	use sc_consensus_aura::AuraConsensusPair;

	let legacy = PqAuthorityId::Legacy([7; 32]);
	let (pq, _) = authority(ConsensusSchemeId::MlDsa44);
	// Before activation slot (slot 9 < 10): only legacy keys are valid.
	assert_eq!(PqAuraPair::scheme(&legacy, Some(10.into()), 9.into()), Some(AuraScheme::Legacy));
	assert_eq!(PqAuraPair::scheme(&pq, Some(10.into()), 9.into()), None);
	// At and after activation slot (slot 10 >= 10): only PQ keys are valid.
	assert_eq!(PqAuraPair::scheme(&legacy, Some(10.into()), 10.into()), None);
	assert_eq!(
		PqAuraPair::scheme(&pq, Some(10.into()), 10.into()),
		Some(AuraScheme::Pq(ConsensusSchemeId::MlDsa44))
	);
	// Unscheduled: only legacy keys are valid.
	assert_eq!(PqAuraPair::scheme(&legacy, None, 10.into()), Some(AuraScheme::Legacy));
	assert_eq!(PqAuraPair::scheme(&pq, None, 10.into()), None);
}

#[test]
fn slh_aura_seal_uses_unified_pq_crypto_id() {
	use sc_consensus_aura::AuraConsensusPair;
	use subtensor_pq_consensus::{derive_seed, PqConsensusScheme, SlhDsaShake128s};

	let seed = derive_seed(&[21; 32]);
	let public = PqAuthorityId::new(
		ConsensusSchemeId::SlhDsaShake128s,
		SlhDsaShake128s::public_from_seed(&seed).unwrap(),
	)
	.unwrap();

	struct TestSlhKeystore {
		seed: [u8; 48],
		public: PqAuthorityId,
		crypto_ids: Mutex<Vec<sp_core::crypto::CryptoTypeId>>,
		inner: sp_keystore::testing::MemoryKeystore,
	}
	impl Keystore for TestSlhKeystore {
		fn sign_with(
			&self,
			id: sp_core::crypto::KeyTypeId,
			crypto_id: sp_core::crypto::CryptoTypeId,
			public: &[u8],
			msg: &[u8],
		) -> Result<Option<Vec<u8>>, sp_keystore::Error> {
			self.crypto_ids.lock().expect("test mutex").push(crypto_id);
			if crypto_id != PQ_CRYPTO_ID ||
				public != self.public.to_raw_vec() ||
				id != sp_application_crypto::key_types::AURA
			{
				return Ok(None);
			}
			Ok(SlhDsaShake128s::sign(&self.seed, msg, subtensor_pq_consensus::AURA_CONTEXT, None))
		}
		fn sr25519_public_keys(
			&self,
			id: sp_core::crypto::KeyTypeId,
		) -> Vec<sp_core::sr25519::Public> {
			self.inner.sr25519_public_keys(id)
		}
		fn sr25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::sr25519::Public, sp_keystore::Error> {
			self.inner.sr25519_generate_new(id, seed)
		}
		fn sr25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::sr25519::Signature>, sp_keystore::Error> {
			self.inner.sr25519_sign(id, public, msg)
		}
		fn sr25519_vrf_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			data: &sp_core::sr25519::vrf::VrfSignData,
		) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, sp_keystore::Error> {
			self.inner.sr25519_vrf_sign(id, public, data)
		}
		fn sr25519_vrf_pre_output(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			input: &sp_core::sr25519::vrf::VrfInput,
		) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, sp_keystore::Error> {
			self.inner.sr25519_vrf_pre_output(id, public, input)
		}
		fn ed25519_public_keys(
			&self,
			id: sp_core::crypto::KeyTypeId,
		) -> Vec<sp_core::ed25519::Public> {
			self.inner.ed25519_public_keys(id)
		}
		fn ed25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ed25519::Public, sp_keystore::Error> {
			self.inner.ed25519_generate_new(id, seed)
		}
		fn ed25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ed25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ed25519::Signature>, sp_keystore::Error> {
			self.inner.ed25519_sign(id, public, msg)
		}
		fn ecdsa_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
			self.inner.ecdsa_public_keys(id)
		}
		fn ecdsa_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ecdsa::Public, sp_keystore::Error> {
			self.inner.ecdsa_generate_new(id, seed)
		}
		fn ecdsa_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.inner.ecdsa_sign(id, public, msg)
		}
		fn ecdsa_sign_prehashed(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8; 32],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.inner.ecdsa_sign_prehashed(id, public, msg)
		}
		fn insert(
			&self,
			id: sp_core::crypto::KeyTypeId,
			suri: &str,
			public: &[u8],
		) -> Result<(), ()> {
			self.inner.insert(id, suri, public)
		}
		fn keys(&self, id: sp_core::crypto::KeyTypeId) -> Result<Vec<Vec<u8>>, sp_keystore::Error> {
			self.inner.keys(id)
		}
		fn has_keys(&self, public_keys: &[(Vec<u8>, sp_core::crypto::KeyTypeId)]) -> bool {
			public_keys.iter().all(|(p, id)| {
				p.as_slice() == self.public.to_raw_vec() &&
					*id == sp_application_crypto::key_types::AURA
			})
		}
	}

	let store = Arc::new(TestSlhKeystore {
		seed,
		public: public.clone(),
		crypto_ids: Default::default(),
		inner: Default::default(),
	});
	let scheme = PqAuraPair::scheme(&public, Some(10.into()), 10.into()).unwrap();
	assert_eq!(scheme, AuraScheme::Pq(ConsensusSchemeId::SlhDsaShake128s));
	let seal =
		PqAuraPair::seal(b"slh-hash", scheme, &public, &(store.clone() as KeystorePtr)).unwrap();
	assert_eq!(*store.crypto_ids.lock().expect("test mutex"), vec![PQ_CRYPTO_ID]);
	assert!(verify(&seal, scheme, b"slh-hash", &public));
}

#[test]
fn aura_seal_rejects_oversized_and_bad_length_inputs() {
	assert!(AuraSeal::try_from([0u8; 63].as_slice()).is_err());
	assert!(AuraSeal::try_from([0u8; 65].as_slice()).is_err());
	assert!(AuraSeal::try_from(vec![2u8; 10_000].as_slice()).is_err());
	assert!(AuraSeal::decode(&mut vec![2u8; 10_000].as_slice()).is_err());
}
