use codec::{DecodeAll, Encode};
use node_subtensor_runtime::api;
use sp_core::{Pair, crypto::key_types, ed25519, sr25519};
use sp_keystore::{Keystore, KeystoreExt, testing::MemoryKeystore};
use std::sync::Arc;

// Losing seeded Aura and GRANDPA keys prevents a classical validator quorum from finalizing.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn seeded_session_api_installs_signable_classical_validator_keys()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Arc::new(MemoryKeystore::new());
    let mut ext = sp_io::TestExternalities::default();
    ext.register_extension(KeystoreExt::from(store.clone()));
    ext.execute_with(|| {
        for seed in ["//One", "//Two"] {
            let args = Some(seed.as_bytes().to_vec()).encode();
            let generated = api::dispatch("SessionKeys_generate_session_keys", &args)
                .ok_or("session key generation API unavailable")?;
            let bundle = Vec::<u8>::decode_all(&mut &generated[..])?;
            let aura = sr25519::Pair::from_string(seed, None)?.public();
            let grandpa = ed25519::Pair::from_string(seed, None)?.public();
            assert_eq!(bundle, (aura, grandpa).encode());

            let result = api::dispatch("SessionKeys_decode_session_keys", &bundle.encode())
                .ok_or("session key decoding API unavailable")?;
            let decoded =
                Option::<Vec<(Vec<u8>, sp_core::crypto::KeyTypeId)>>::decode_all(&mut &result[..])?
                    .ok_or("generated session key bundle could not be decoded")?;
            assert_eq!(
                decoded,
                vec![
                    (aura.0.to_vec(), key_types::AURA),
                    (grandpa.0.to_vec(), key_types::GRANDPA)
                ]
            );

            let payload = b"validator readiness";
            let seal = store
                .sr25519_sign(key_types::AURA, &aura, payload)?
                .ok_or("generated AURA key missing from keystore")?;
            assert!(sr25519::Pair::verify(&seal, payload, &aura));
            let vote = store
                .ed25519_sign(key_types::GRANDPA, &grandpa, payload)?
                .ok_or("generated GRANDPA key missing from keystore")?;
            assert!(ed25519::Pair::verify(&vote, payload, &grandpa));
        }
        Ok(())
    })
}
