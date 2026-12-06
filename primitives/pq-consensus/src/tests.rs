// Test failures deliberately use the shortest panic-based assertions.
#![allow(clippy::indexing_slicing, clippy::unwrap_used)]

use super::*;
use ::slh_dsa::Shake128s;
use ::slh_dsa::signature::Keypair as _;
use sp_core::Pair as _;
#[cfg(feature = "std")]
use std::time::Instant;

#[test]
fn measure_ml_signature_sizes_and_times() {
    println!("hardware: bb-server c7a.4xlarge, not reference hardware");
    for scheme in [
        ConsensusSchemeId::MlDsa44,
        ConsensusSchemeId::MlDsa65,
        ConsensusSchemeId::MlDsa87,
    ] {
        let seed = [scheme as u8; 32];
        let public = scheme.public_from_seed(&seed).unwrap();
        const ITERATIONS: usize = 32;
        let start = Instant::now();
        let signatures = (0..ITERATIONS)
            .map(|i| {
                scheme
                    .sign(&seed, &(i as u64).encode(), AURA_CONTEXT, None)
                    .unwrap()
            })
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
    assert_eq!(
        public.clone().into_bytes().as_slice(),
        other.verifying_key().to_bytes().as_slice()
    );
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
    assert!(SlhDsaShake128s::verify(
        &public,
        b"header",
        AURA_CONTEXT,
        &signature
    ));
    assert!(!SlhDsaShake128s::verify(
        &public,
        b"other",
        AURA_CONTEXT,
        &signature
    ));
    assert!(!SlhDsaShake128s::verify(
        &public,
        b"header",
        GRANDPA_CONTEXT,
        &signature
    ));
    assert!(!SlhDsaShake128s::verify(
        &public,
        b"header",
        AURA_CONTEXT,
        &signature[..7855]
    ));
    assert!(!SlhDsaShake128s::verify(
        &public[..31],
        b"header",
        AURA_CONTEXT,
        &signature
    ));
    let mut corrupted = signature.clone();
    corrupted[100] ^= 1;
    assert!(!SlhDsaShake128s::verify(
        &public,
        b"header",
        AURA_CONTEXT,
        &corrupted
    ));
}

#[test]
fn substrate_pair_roundtrip_and_application_wrappers() {
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let (pair, seed) = slh_dsa::Pair::from_phrase(phrase, None).unwrap();
    assert_eq!(seed.as_ref(), derive_seed(&pair_seed(phrase)).as_slice());
    let restored = slh_dsa::Pair::from_seed_slice(seed.as_ref()).unwrap();
    assert_eq!(pair.public(), restored.public());
    let signature = pair.sign(b"substrate pair");
    assert!(slh_dsa::Pair::verify(
        &signature,
        b"substrate pair",
        &pair.public()
    ));
    let (aura_pair, _) = aura::Pair::from_phrase(phrase, None).unwrap();
    let (grandpa_pair, _) = grandpa::Pair::from_phrase(phrase, None).unwrap();
    assert_eq!(
        aura_pair.public().into_inner().0,
        grandpa_pair.public().into_inner().0
    );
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
    for scheme in [
        ConsensusSchemeId::MlDsa44,
        ConsensusSchemeId::MlDsa65,
        ConsensusSchemeId::MlDsa87,
    ] {
        let public = PqAuthorityId::new(scheme, scheme.public_from_seed(&seed).unwrap()).unwrap();
        let signature = scheme.sign(&seed, b"header", AURA_CONTEXT, None).unwrap();
        assert_eq!(signature.len(), scheme.signature_len());
        assert_eq!(public.size_hint(), 1 + scheme.public_len());
        let decoded = PqAuthorityId::decode(&mut public.encode().as_slice()).unwrap();
        assert_eq!(decoded, public);
        let genesis = serde_json::to_vec(&public).unwrap();
        assert_eq!(
            serde_json::from_slice::<PqAuthorityId>(&genesis).unwrap(),
            public
        );
        let bytes = serde_json::to_value(public.encode()).unwrap();
        assert_eq!(
            serde_json::from_value::<PqAuthorityId>(bytes).unwrap(),
            public
        );
        assert!(scheme.verify(public.as_ref(), b"header", AURA_CONTEXT, &signature));
        assert!(!scheme.verify(public.as_ref(), b"other", AURA_CONTEXT, &signature));
        for other in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa65,
            ConsensusSchemeId::MlDsa87,
        ] {
            assert_eq!(
                other.verify(public.as_ref(), b"header", AURA_CONTEXT, &signature),
                other == scheme
            );
        }
    }
    let legacy = PqAuthorityId::Legacy([7; 32]);
    assert_eq!(
        PqAuthorityId::from(sp_core::ed25519::Public::from_raw([7; 32])),
        legacy
    );
    assert_eq!(
        PqAuthorityId::from(sp_core::sr25519::Public::from_raw([7; 32])),
        legacy
    );
    assert_eq!(legacy.encode(), [7; 32]);
    assert_eq!(
        PqAuthorityId::decode(&mut [7; 32].as_slice()).unwrap(),
        legacy
    );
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
        serde_json::json!("not-a-legacy-authority"),
        serde_json::json!(vec![0x82, 0]),
    ] {
        assert!(serde_json::from_value::<PqAuthorityId>(malformed).is_err());
    }
}
