// Test failures deliberately use the shortest panic-based assertions.
#![allow(clippy::indexing_slicing, clippy::unwrap_used)]

use super::*;
use ::slh_dsa::{signature::Keypair as _, Shake128s};
use sp_core::Pair as _;
#[cfg(feature = "std")]
use std::time::Instant;

#[test]
fn measure_ml_signature_sizes_and_times() {
	println!("hardware: bb-server c7a.4xlarge, not reference hardware");
	for scheme in
		[ConsensusSchemeId::MlDsa44, ConsensusSchemeId::MlDsa65, ConsensusSchemeId::MlDsa87]
	{
		let seed = [scheme as u8; 32];
		let public = scheme.public_from_seed(&seed).unwrap();
		const ITERATIONS: usize = 32;
		let start = Instant::now();
		let signatures = (0..ITERATIONS)
			.map(|i| scheme.sign(&seed, &(i as u64).encode(), AURA_CONTEXT, None).unwrap())
			.collect::<Vec<_>>();
		let signing = start.elapsed();
		let start = Instant::now();
		for (i, signature) in signatures.iter().enumerate() {
			assert!(scheme.verify(&public, &(i as u64).encode(), AURA_CONTEXT, signature));
		}
		let verification = start.elapsed();
		println!(
			"{:?}: public={} signature={} sign_avg_ms={:.3} verify_avg_ms={:.3} iterations={}",
			scheme,
			public.len(),
			signatures[0].len(),
			signing.as_secs_f64() * 1000.0 / ITERATIONS as f64,
			verification.as_secs_f64() * 1000.0 / ITERATIONS as f64,
			ITERATIONS
		);
	}
}

fn seed() -> [u8; 48] {
	derive_seed(&[7; 32])
}

#[test]
fn slh_matches_independent_implementation() {
	let seed = seed();
	let (public, _) = slh_keygen(&seed).unwrap();
	let other = ::slh_dsa::SigningKey::<Shake128s>::slh_keygen_internal(
		&seed[..16],
		&seed[16..32],
		&seed[32..],
	);
	assert_eq!(public.clone().into_bytes().as_slice(), other.verifying_key().to_bytes().as_slice());
	let message = b"cross implementation test";
	let context = AURA_CONTEXT;
	let signature = SlhDsaShake128s::sign(&seed, message, context, None).unwrap();
	let other_signature =
		::slh_dsa::Signature::<Shake128s>::try_from(signature.as_slice()).unwrap();
	other
		.verifying_key()
		.try_verify_with_context(message, context, &other_signature)
		.unwrap();
	let signature = other.try_sign_with_context(message, context, None).unwrap();
	assert!(SlhDsaShake128s::verify(
		&public.into_bytes(),
		message,
		context,
		signature.to_bytes().as_slice()
	));
}

#[test]
fn derivation_is_stable_and_domain_separated() {
	let expected = hex_literal::hex!(
        "ff61e73306ae1928f9c8084fcbfc497915253d010b68e47839e858bc89877338dd3c9f1e7ef4335b065d65dc622095ff"
    );
	assert_eq!(derive_seed(&[0; 32]), expected);
	assert_eq!(derive_seed(&[0; 32]), derive_seed(&[0; 32]));
	assert_ne!(derive_seed(&[0; 32]), derive_seed(&[1; 32]));
}

#[test]
fn contexts_and_malformed_inputs_are_rejected() {
	let seed = seed();
	let public = SlhDsaShake128s::public_from_seed(&seed).unwrap();
	let signature = SlhDsaShake128s::sign(&seed, b"header", AURA_CONTEXT, None).unwrap();
	assert!(SlhDsaShake128s::verify(&public, b"header", AURA_CONTEXT, &signature));
	assert!(!SlhDsaShake128s::verify(&public, b"other", AURA_CONTEXT, &signature));
	assert!(!SlhDsaShake128s::verify(&public, b"header", GRANDPA_CONTEXT, &signature));
	assert!(!SlhDsaShake128s::verify(&public, b"header", AURA_CONTEXT, &signature[..7855]));
	assert!(!SlhDsaShake128s::verify(&public[..31], b"header", AURA_CONTEXT, &signature));
	let mut corrupted = signature.clone();
	corrupted[100] ^= 1;
	assert!(!SlhDsaShake128s::verify(&public, b"header", AURA_CONTEXT, &corrupted));
}

#[test]
fn substrate_pair_roundtrip_and_application_wrappers() {
	let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
	let (pair, seed) = slh_dsa::Pair::from_phrase(phrase, None).unwrap();
	assert_eq!(seed.as_ref(), derive_seed(&pair_seed(phrase)).as_slice());
	let restored = slh_dsa::Pair::from_seed_slice(seed.as_ref()).unwrap();
	assert_eq!(pair.public(), restored.public());
	let signature = pair.sign(b"substrate pair");
	assert!(slh_dsa::Pair::verify(&signature, b"substrate pair", &pair.public()));
	let (aura_pair, _) = aura::Pair::from_phrase(phrase, None).unwrap();
	let (grandpa_pair, _) = grandpa::Pair::from_phrase(phrase, None).unwrap();
	assert_eq!(aura_pair.public().into_inner().0, grandpa_pair.public().into_inner().0);
}

#[cfg(feature = "std")]
fn pair_seed(phrase: &str) -> [u8; 32] {
	sp_core::sr25519::Pair::from_phrase(phrase, None).unwrap().1
}

#[test]
fn scheme_metadata_matches_fips() {
	assert_eq!(ConsensusScheme::PUBLIC_LEN, 1312);
	assert_eq!(ConsensusScheme::SIGNATURE_LEN, 2420);
	assert_eq!(ConsensusScheme::SEED_LEN, 32);
	assert_eq!(MlDsa65::PUBLIC_LEN, 1952);
	assert_eq!(MlDsa65::SIGNATURE_LEN, 3309);
	assert_eq!(MlDsa87::PUBLIC_LEN, 2592);
	assert_eq!(MlDsa87::SIGNATURE_LEN, 4627);
}

#[cfg(feature = "serde")]
#[test]
fn ml_schemes_verify_with_explicit_scheme_and_mixed_authorities() {
	let seed = [19; 32];
	for scheme in
		[ConsensusSchemeId::MlDsa44, ConsensusSchemeId::MlDsa65, ConsensusSchemeId::MlDsa87]
	{
		let public = PqAuthorityId::new(scheme, scheme.public_from_seed(&seed).unwrap()).unwrap();
		let signature = scheme.sign(&seed, b"header", AURA_CONTEXT, None).unwrap();
		assert_eq!(signature.len(), scheme.signature_len());
		let encoded = public.encode();
		assert!(encoded.len() <= PqAuthorityId::max_encoded_len());
		assert_eq!(encoded[0], 1);
		assert_eq!(encoded[1], scheme as u8);
		let decoded = PqAuthorityId::decode(&mut encoded.as_slice()).unwrap();
		assert_eq!(decoded, public);
		assert_eq!(public.keystore_public_bytes().as_ref(), encoded.as_slice());
		let genesis = serde_json::to_vec(&public).unwrap();
		assert_eq!(serde_json::from_slice::<PqAuthorityId>(&genesis).unwrap(), public);
		let bytes = serde_json::to_value(encoded).unwrap();
		assert_eq!(serde_json::from_value::<PqAuthorityId>(bytes).unwrap(), public);
		assert!(scheme.verify(public.as_ref(), b"header", AURA_CONTEXT, &signature));
		assert!(!scheme.verify(public.as_ref(), b"other", AURA_CONTEXT, &signature));
		for other in
			[ConsensusSchemeId::MlDsa44, ConsensusSchemeId::MlDsa65, ConsensusSchemeId::MlDsa87]
		{
			assert_eq!(
				other.verify(public.as_ref(), b"header", AURA_CONTEXT, &signature),
				other == scheme
			);
		}
	}
	assert_eq!(
		PqAuthorityId::new(ConsensusSchemeId::MlDsa87, vec![0; MlDsa87::PUBLIC_LEN])
			.unwrap()
			.encode()
			.len(),
		PqAuthorityId::max_encoded_len()
	);
	let legacy = PqAuthorityId::Legacy([7; 32]);
	assert_eq!(PqAuthorityId::from(sp_core::ed25519::Public::from_raw([7; 32])), legacy);
	assert_eq!(PqAuthorityId::from(sp_core::sr25519::Public::from_raw([7; 32])), legacy);
	let expected_legacy = [vec![0u8], vec![7u8; 32]].concat();
	assert_eq!(legacy.encode(), expected_legacy);
	assert_eq!(legacy.keystore_public_bytes().as_ref(), &[7u8; 32]);
	assert_eq!(PqAuthorityId::decode(&mut expected_legacy.as_slice()).unwrap(), legacy);
	assert!(PqAuthorityId::from_raw_vec(&[7; 32]).is_none());
	assert_eq!(PqAuthorityId::from_raw_vec(&expected_legacy).unwrap(), legacy);
	assert_eq!(PqAuthorityId::try_from(&expected_legacy[..]).unwrap(), legacy);
	assert!(PqAuthorityId::try_from([7u8; 32].as_slice()).is_err());
	// Trailing bytes must be rejected by TryFrom / from_raw_vec (#58).
	let mut with_trailing = expected_legacy.clone();
	with_trailing.push(0x99);
	assert!(PqAuthorityId::try_from(with_trailing.as_slice()).is_err());
	assert!(PqAuthorityId::from_raw_vec(&with_trailing).is_none());
	// SLH 32-byte raw public key is distinct from Legacy in encoded/keystore form and
	// generic ByteArray conversions must preserve identity without turning SLH into Legacy (#58).
	let slh = PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, vec![7; 32]).unwrap();
	assert_eq!(slh.raw_public_bytes(), &[7; 32]);
	assert_ne!(slh.encoded_bytes(), legacy.encoded_bytes());
	assert_eq!(PqAuthorityId::from_raw_vec(&slh.encoded_bytes()).unwrap(), slh);
	fn generic_roundtrip<T: sp_core::crypto::ByteArray>(value: &T) -> Result<T, ()> {
		T::from_slice(&value.to_raw_vec())
	}
	assert_eq!(generic_roundtrip(&slh).unwrap(), slh);
	assert_eq!(generic_roundtrip(&legacy).unwrap(), legacy);
	assert!(<PqAuthorityId as sp_core::crypto::ByteArray>::from_slice(
		<PqAuthorityId as sp_core::crypto::ByteArray>::as_slice(&slh),
	)
	.is_err());
	// Reject wrong PQ length and invalid variant tags.
	assert!(PqAuthorityId::decode(&mut [1u8, 2, 0].as_slice()).is_err());
	assert!(PqAuthorityId::decode(&mut [2u8; 33].as_slice()).is_err());
	let legacy_ss58 = sp_core::ed25519::Public::from_raw([7; 32]).to_ss58check();
	assert_eq!(
		serde_json::from_str::<PqAuthorityId>(&format!("\"{legacy_ss58}\"")).unwrap(),
		legacy
	);
	assert_eq!(
		serde_json::from_value::<PqAuthorityId>(serde_json::to_value([7; 32]).unwrap()).unwrap(),
		legacy
	);
	for malformed in [
		serde_json::json!("0x82"),
		serde_json::json!("0x8200"),
		serde_json::json!("0x010200"),
		serde_json::json!("not-a-legacy-authority"),
		serde_json::json!(vec![0x82, 0]),
	] {
		assert!(serde_json::from_value::<PqAuthorityId>(malformed).is_err());
	}
}
