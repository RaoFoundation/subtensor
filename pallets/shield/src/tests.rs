use crate::mock::*;
use crate::{
    AuthorKeys, CurrentKey, Error, ExtrinsicLifetime, HasMigrationRun, MaxExtrinsicWeight,
    MaxPendingExtrinsicsLimit, NextKey, NextKeyExpiresAt, NextPendingExtrinsicIndex,
    OnInitializeWeight, PendingExtrinsic, PendingExtrinsics, PendingIbeSubmissionDeposits,
    PendingKey, PendingKeyExpiresAt,
};
use codec::Encode;
use frame_support::{BoundedVec, assert_noop, assert_ok, traits::Hooks};
use sp_runtime::testing::TestSignature;
use sp_runtime::traits::{Block as BlockT, Hash};
use stp_shield::{MLKEM768_ENC_KEY_LEN, ShieldEncKey, ShieldKeystore, ShieldedTransaction};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use ml_kem::{
    EncodedSizeUser, MlKem768Params,
    kem::{Encapsulate, EncapsulationKey},
};
use rand_chacha::{ChaChaRng, rand_core::SeedableRng};
use stc_shield::MemoryShieldKeystore;
fn run_mev_shield_on_initialize_at(block: u64) {
    System::set_block_number(block);
    MevShield::on_initialize(System::block_number());
}

/// Simulates a 3-validator round-robin (authors 1, 2, 3) over 5 blocks.
/// Each block calls `announce_next_key` and verifies the full pipeline:
/// CurrentKey, PendingKey, NextKey, AuthorKeys, expirations, and
/// `is_shielded_using_current_key`.
#[test]
fn key_rotation_round_robin() {
    new_test_ext().execute_with(|| {
        let key_of =
            |n: u8| -> ShieldEncKey { BoundedVec::truncate_from(vec![n; MLKEM768_ENC_KEY_LEN]) };
        let hash_of = |pk: &ShieldEncKey| sp_io::hashing::twox_128(&pk[..]);

        // 3 validators in round-robin: 1, 2, 3, 1, 2.
        let authors = [1u8, 2, 3, 1, 2];
        let next_next = |block: usize| -> Option<u8> { authors.get(block + 2).copied() };

        // ── Block 1: author=1, next_next=3 ──────────────────────────────
        // Pipeline is empty; author(3) has no AuthorKeys yet.
        System::set_block_number(1);
        set_authors(Some(author(1)), next_next(0).map(author));
        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(key_of(1)),
        ));

        assert!(CurrentKey::<Test>::get().is_none());
        assert!(PendingKey::<Test>::get().is_none());
        assert!(NextKey::<Test>::get().is_none());
        assert_eq!(AuthorKeys::<Test>::get(author(1)), Some(key_of(1)));
        assert!(PendingKeyExpiresAt::<Test>::get().is_none());
        assert!(NextKeyExpiresAt::<Test>::get().is_none());
        // Nothing in PendingKey → is_shielded always false.
        assert!(!MevShield::is_shielded_using_current_key(&[0xFF; 16]));

        // ── Block 2: author=2, next_next=1 ──────────────────────────────
        // author(1) registered in block 1 → NextKey picks up key_of(1).
        System::set_block_number(2);
        set_authors(Some(author(2)), next_next(1).map(author));
        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(key_of(2)),
        ));

        assert!(CurrentKey::<Test>::get().is_none());
        assert!(PendingKey::<Test>::get().is_none());
        assert_eq!(NextKey::<Test>::get(), Some(key_of(1)));
        assert_eq!(AuthorKeys::<Test>::get(author(2)), Some(key_of(2)));
        assert!(PendingKeyExpiresAt::<Test>::get().is_none());
        assert_eq!(NextKeyExpiresAt::<Test>::get(), Some(5)); // 2 + 3

        // ── Block 3: author=3, next_next=2 ──────────────────────────────
        // NextKey(key_of(1)) → PendingKey; next_next=author(2) has key_of(2) → NextKey.
        System::set_block_number(3);
        set_authors(Some(author(3)), next_next(2).map(author));
        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(key_of(3)),
        ));

        assert!(CurrentKey::<Test>::get().is_none());
        assert_eq!(PendingKey::<Test>::get(), Some(key_of(1)));
        assert_eq!(NextKey::<Test>::get(), Some(key_of(2)));
        assert_eq!(AuthorKeys::<Test>::get(author(3)), Some(key_of(3)));
        assert_eq!(PendingKeyExpiresAt::<Test>::get(), Some(5)); // 3 + 2
        assert_eq!(NextKeyExpiresAt::<Test>::get(), Some(6)); // 3 + 3
        // PendingKey = key_of(1) → is_shielded matches its hash.
        assert!(MevShield::is_shielded_using_current_key(&hash_of(&key_of(
            1
        ))));
        assert!(!MevShield::is_shielded_using_current_key(&hash_of(
            &key_of(2)
        )));
        assert!(!MevShield::is_shielded_using_current_key(&[0xFF; 16]));

        // ── Block 4: author=1, next_next=out of bounds ──────────────────
        // Full pipeline: PendingKey(key_of(1)) → CurrentKey, NextKey(key_of(2)) → PendingKey.
        System::set_block_number(4);
        set_authors(Some(author(1)), next_next(3).map(author));
        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(key_of(1)),
        ));

        assert_eq!(CurrentKey::<Test>::get(), Some(key_of(1)));
        assert_eq!(PendingKey::<Test>::get(), Some(key_of(2)));
        assert!(NextKey::<Test>::get().is_none());
        assert_eq!(AuthorKeys::<Test>::get(author(1)), Some(key_of(1)));
        assert_eq!(PendingKeyExpiresAt::<Test>::get(), Some(6)); // 4 + 2
        assert!(NextKeyExpiresAt::<Test>::get().is_none());
        // PendingKey = key_of(2).
        assert!(MevShield::is_shielded_using_current_key(&hash_of(&key_of(
            2
        ))));
        assert!(!MevShield::is_shielded_using_current_key(&hash_of(
            &key_of(1)
        )));

        // ── Block 5: author=2, next_next=none ───────────────────────────
        // PendingKey(key_of(2)) → CurrentKey; pipeline drains.
        System::set_block_number(5);
        set_authors(Some(author(2)), None);
        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(key_of(2)),
        ));

        assert_eq!(CurrentKey::<Test>::get(), Some(key_of(2)));
        assert!(PendingKey::<Test>::get().is_none());
        assert!(NextKey::<Test>::get().is_none());
        assert!(PendingKeyExpiresAt::<Test>::get().is_none());
        assert!(NextKeyExpiresAt::<Test>::get().is_none());
    });
}

/// AuthorKeys is read *before* being updated, so when current == next_next
/// the NextKey picks up the old key, not the newly announced one.
#[test]
fn announce_rotations_use_pre_update_author_keys() {
    new_test_ext().execute_with(|| {
        set_authors(Some(author(1)), Some(author(1)));

        let old_pk = valid_pk();
        let new_pk = valid_pk_b();
        AuthorKeys::<Test>::insert(author(1), old_pk.clone());

        assert_ok!(MevShield::announce_next_key(
            RuntimeOrigin::none(),
            Some(new_pk.clone()),
        ));

        assert_eq!(NextKey::<Test>::get(), Some(old_pk));
        assert_eq!(AuthorKeys::<Test>::get(author(1)), Some(new_pk));
    });
}

#[test]
fn announce_rejects_signed_origin() {
    new_test_ext().execute_with(|| {
        set_authors(Some(author(1)), None);
        assert_noop!(
            MevShield::announce_next_key(RuntimeOrigin::signed(1), Some(valid_pk())),
            sp_runtime::DispatchError::BadOrigin
        );
    });
}

#[test]
fn announce_rejects_bad_pk_length() {
    new_test_ext().execute_with(|| {
        set_authors(Some(author(1)), None);
        let bad_pk: ShieldEncKey = BoundedVec::truncate_from(vec![0x01; 100]);

        assert_noop!(
            MevShield::announce_next_key(RuntimeOrigin::none(), Some(bad_pk)),
            Error::<Test>::BadEncKeyLen
        );
    });
}

#[test]
fn announce_none_pk_removes_author_key() {
    new_test_ext().execute_with(|| {
        set_authors(Some(author(1)), None);
        AuthorKeys::<Test>::insert(author(1), valid_pk());

        assert_ok!(MevShield::announce_next_key(RuntimeOrigin::none(), None));

        assert!(AuthorKeys::<Test>::get(author(1)).is_none());
    });
}

#[test]
fn announce_fails_when_no_current_author() {
    new_test_ext().execute_with(|| {
        set_authors(None, None);

        assert_noop!(
            MevShield::announce_next_key(RuntimeOrigin::none(), Some(valid_pk())),
            Error::<Test>::Unreachable
        );
    });
}

#[test]
fn submit_encrypted_emits_event() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);

        let ciphertext = BoundedVec::truncate_from(vec![0xAA; 64]);
        let who: u64 = 1;

        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(who),
            ciphertext.clone(),
        ));

        let expected_id = <Test as frame_system::Config>::Hashing::hash_of(&(who, &ciphertext));

        System::assert_last_event(
            crate::Event::<Test>::EncryptedSubmitted {
                id: expected_id,
                who,
            }
            .into(),
        );
    });
}

#[test]
fn submit_encrypted_rejects_unsigned() {
    new_test_ext().execute_with(|| {
        let ciphertext = BoundedVec::truncate_from(vec![0xAA; 64]);

        assert_noop!(
            MevShield::submit_encrypted(RuntimeOrigin::none(), ciphertext),
            sp_runtime::DispatchError::BadOrigin
        );
    });
}

#[test]
fn try_decode_shielded_tx_parses_bare_submit_encrypted() {
    new_test_ext().execute_with(|| {
        let key_hash = [0xAB; 16];
        let kem_ct = vec![0xCC; 32];
        let nonce = [0xDD; 24];
        let aead_ct = vec![0xEE; 64];

        let ciphertext = build_wire_ciphertext(&key_hash, &kem_ct, &nonce, &aead_ct);
        let call = RuntimeCall::MevShield(crate::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(ciphertext),
        });
        let uxt = DecodableExtrinsic::new_bare(call);

        let result = crate::Pallet::<Test>::try_decode_shielded_tx::<
            DecodableBlock,
            frame_system::ChainContext<Test>,
        >(uxt);
        assert!(result.is_some());

        let shielded = result.unwrap();
        assert_eq!(shielded.key_hash, key_hash);
        assert_eq!(shielded.kem_ct, kem_ct);
        assert_eq!(shielded.nonce, nonce);
        assert_eq!(shielded.aead_ct, aead_ct);
    });
}

#[test]
fn try_decode_shielded_tx_returns_none_for_non_shield_call() {
    new_test_ext().execute_with(|| {
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
        let uxt = DecodableExtrinsic::new_bare(call);

        let result = crate::Pallet::<Test>::try_decode_shielded_tx::<
            DecodableBlock,
            frame_system::ChainContext<Test>,
        >(uxt);
        assert!(result.is_none());
    });
}

#[test]
fn try_decode_shielded_tx_returns_none_for_bad_signature() {
    new_test_ext().execute_with(|| {
        let ciphertext = build_wire_ciphertext(&[0xAB; 16], &[0xCC; 32], &[0xDD; 24], &[0xEE; 64]);
        let call = RuntimeCall::MevShield(crate::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(ciphertext),
        });
        let bad_sig = TestSignature(1, vec![0xFF; 32]);
        let uxt = DecodableExtrinsic::new_signed(call, 1u64, bad_sig, ());

        let result = crate::Pallet::<Test>::try_decode_shielded_tx::<
            DecodableBlock,
            frame_system::ChainContext<Test>,
        >(uxt);
        assert!(result.is_none());
    });
}

#[test]
fn try_decode_shielded_tx_returns_none_for_malformed_ciphertext() {
    new_test_ext().execute_with(|| {
        let call = RuntimeCall::MevShield(crate::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(vec![0u8; 5]),
        });
        let uxt = DecodableExtrinsic::new_bare(call);

        let result = crate::Pallet::<Test>::try_decode_shielded_tx::<
            DecodableBlock,
            frame_system::ChainContext<Test>,
        >(uxt);
        assert!(result.is_none());
    });
}

#[test]
fn try_decode_shielded_tx_returns_none_when_depth_exceeded() {
    new_test_ext().execute_with(|| {
        let ciphertext = build_wire_ciphertext(&[0xAB; 16], &[0xCC; 32], &[0xDD; 24], &[0xEE; 64]);
        let inner = RuntimeCall::MevShield(crate::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(ciphertext),
        });
        let call = nest_call(inner, 8);
        let uxt = DecodableExtrinsic::new_bare(call);

        let result = crate::Pallet::<Test>::try_decode_shielded_tx::<
            DecodableBlock,
            frame_system::ChainContext<Test>,
        >(uxt);
        assert!(result.is_none());
    });
}

#[test]
fn try_unshield_tx_decrypts_extrinsic() {
    let mut rng = ChaChaRng::from_seed([42u8; 32]);
    let keystore = MemoryShieldKeystore::new();

    // Client side: read the announced encapsulation key and encapsulate.
    let pk_bytes = keystore.next_enc_key().unwrap();
    let enc_key =
        EncapsulationKey::<MlKem768Params>::from_bytes(pk_bytes.as_slice().try_into().unwrap());
    let (kem_ct, shared_secret) = enc_key.encapsulate(&mut rng).unwrap();

    // Build the inner extrinsic that we'll encrypt.
    let inner_call = RuntimeCall::System(frame_system::Call::remark {
        remark: vec![1, 2, 3],
    });
    let inner_uxt = <Block as BlockT>::Extrinsic::new_bare(inner_call);
    let plaintext = inner_uxt.encode();

    // AEAD encrypt the extrinsic bytes.
    let nonce = [42u8; 24];
    let cipher = XChaCha20Poly1305::new(shared_secret.as_slice().into());
    let aead_ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &[],
            },
        )
        .unwrap();

    // Roll keystore so next -> current (author side).
    keystore.roll_for_next_slot().unwrap();
    let dec_key_bytes = keystore.current_dec_key().unwrap();

    let shielded_tx = ShieldedTransaction {
        key_hash: [0u8; 16],
        kem_ct: kem_ct.as_slice().to_vec(),
        nonce,
        aead_ct,
    };

    let result = crate::Pallet::<Test>::try_unshield_tx::<Block>(dec_key_bytes, shielded_tx);
    assert!(result.is_some());

    let decoded = result.unwrap();
    assert_eq!(decoded.encode(), inner_uxt.encode());
}

#[test]
fn publish_ibe_epoch_public_key_requires_worker_public_atoms() {
    use mev_shield_ibe_runtime_api::{
        DkgAuthorityInfo, DkgConsensusKeyKind, DkgConsensusSource, DkgOutputAttestation,
        EpochDkgPublication,
    };
    use stp_mev_shield_ibe::IbeDkgPublicShareAtomV1;

    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        let authority_id = vec![7u8; 32];
        set_dkg_authorities(vec![DkgAuthorityInfo {
            hotkey_account_id: vec![8u8; 32],
            consensus_key_kind: DkgConsensusKeyKind::AuraSr25519,
            authority_id: authority_id.clone(),
            stake: 1,
            dkg_x25519_public_key: [9u8; 32],
        }]);

        let public_atoms: Vec<IbeDkgPublicShareAtomV1> = (1u32..=64)
            .map(|share_id| IbeDkgPublicShareAtomV1 {
                share_id,
                weight: 1,
                public_share: BoundedVec::truncate_from(vec![
                    0x44;
                    stp_mev_shield_ibe::COMPRESSED_MASTER_PUBLIC_KEY_LEN
                ]),
            })
            .collect();
        let mut publication = EpochDkgPublication {
            epoch: 0,
            key_id: [3u8; stp_mev_shield_ibe::KEY_ID_LEN],
            first_block: 0,
            last_block: 99,
            consensus_source: DkgConsensusSource::PoaAuraRootValidators,
            master_public_key: vec![0x55; stp_mev_shield_ibe::COMPRESSED_MASTER_PUBLIC_KEY_LEN],
            total_weight: 64,
            threshold_weight: 43,
            public_atoms,
            public_output_hash: sp_core::H256::default(),
            attestations: Vec::new(),
        };
        publication.public_output_hash = MevShield::dkg_public_output_hash(&publication);
        publication.attestations = vec![DkgOutputAttestation {
            authority_id: authority_id.clone(),
            stake: 1,
            public_output_hash: publication.public_output_hash,
            signature: Vec::new(),
        }];

        let mut missing_atoms = publication.clone();
        missing_atoms.public_atoms = Vec::new();
        missing_atoms.public_output_hash = MevShield::dkg_public_output_hash(&missing_atoms);
        missing_atoms.attestations[0].public_output_hash = missing_atoms.public_output_hash;
        assert_noop!(
            MevShield::publish_ibe_epoch_public_key(RuntimeOrigin::none(), missing_atoms),
            Error::<Test>::BadIbeDkgPublication
        );

        assert_ok!(MevShield::publish_ibe_epoch_public_key(
            RuntimeOrigin::none(),
            publication
        ));
        let stored = crate::IbeEpochKeys::<Test>::get(0).expect("epoch key stored");
        assert_eq!(stored.public_atoms.len(), 64);
    });
}

mod migration_tests {
    use super::*;
    use crate::migrations::migrate_clear_v1_storage::migrate_clear_v1_storage;
    use sp_io::hashing::twox_128;

    #[test]
    fn migrate_clear_v1_storage_works() {
        new_test_ext().execute_with(|| {
            // Seed legacy storage that should be cleared.
            seed_legacy_map("Submissions", 5);
            seed_legacy_map("KeyHashByBlock", 3);
            CurrentKey::<Test>::put(valid_pk());

            // Current storage that must survive.
            NextKey::<Test>::put(valid_pk());
            AuthorKeys::<Test>::insert(author(1), valid_pk_b());

            // Sanity: legacy values exist.
            assert_eq!(count_keys("Submissions"), 5);
            assert_eq!(count_keys("KeyHashByBlock"), 3);
            assert!(CurrentKey::<Test>::get().is_some());

            migrate_clear_v1_storage::<Test>();

            // Legacy storage cleared.
            assert_eq!(count_keys("Submissions"), 0);
            assert_eq!(count_keys("KeyHashByBlock"), 0);
            assert!(CurrentKey::<Test>::get().is_none());

            // Current storage untouched.
            assert_eq!(NextKey::<Test>::get(), Some(valid_pk()));
            assert_eq!(AuthorKeys::<Test>::get(author(1)), Some(valid_pk_b()));

            // Migration was recorded.
            let mig_key = BoundedVec::truncate_from(b"migrate_clear_v1_storage".to_vec());
            assert!(HasMigrationRun::<Test>::get(&mig_key));

            // Idempotent: re-run doesn't touch new data.
            CurrentKey::<Test>::put(valid_pk_b());
            migrate_clear_v1_storage::<Test>();
            assert_eq!(CurrentKey::<Test>::get(), Some(valid_pk_b()));
        });
    }

    fn seed_legacy_map(storage_name: &str, count: u32) {
        let mut prefix = Vec::new();
        prefix.extend_from_slice(&twox_128(b"MevShield"));
        prefix.extend_from_slice(&twox_128(storage_name.as_bytes()));

        for i in 0..count {
            let mut key = prefix.clone();
            key.extend_from_slice(&i.to_le_bytes());
            sp_io::storage::set(&key, &[1u8; 32]);
        }
    }

    fn count_keys(storage_name: &str) -> u32 {
        let mut prefix = Vec::new();
        prefix.extend_from_slice(&twox_128(b"MevShield"));
        prefix.extend_from_slice(&twox_128(storage_name.as_bytes()));

        let mut count = 0u32;
        let mut next_key = sp_io::storage::next_key(&prefix);
        while let Some(key) = next_key {
            if !key.starts_with(&prefix) {
                break;
            }
            count += 1;
            next_key = sp_io::storage::next_key(&key);
        }
        count
    }
}

// ---------------------------------------------------------------------------
// Encrypted extrinsics storage tests
// ---------------------------------------------------------------------------

mod encrypted_extrinsics_tests {
    use super::*;

    #[test]
    fn store_encrypted_works() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            let call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            let encoded_call = BoundedVec::truncate_from(call.encode());
            let who: u64 = 1;

            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(who),
                encoded_call.clone(),
            ));

            // Verify the extrinsic was stored at index 0 with account ID
            let expected = PendingExtrinsic::<Test> {
                who,
                encrypted_call: encoded_call,
                submitted_at: 1,
            };
            assert_eq!(PendingExtrinsics::<Test>::get(0), Some(expected));
            assert_eq!(NextPendingExtrinsicIndex::<Test>::get(), 1);
            assert_eq!(PendingExtrinsics::<Test>::count(), 1);

            // Verify event was emitted with index
            System::assert_last_event(
                crate::Event::<Test>::ExtrinsicStored { index: 0, who }.into(),
            );
        });
    }

    #[test]
    fn on_initialize_decodes_and_dispatches() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Store an encoded remark call
            let call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            let encoded_call = BoundedVec::truncate_from(call.encode());

            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                encoded_call,
            ));

            // Verify there's a pending extrinsic
            assert_eq!(NextPendingExtrinsicIndex::<Test>::get(), 1);
            assert_eq!(PendingExtrinsics::<Test>::count(), 1);
            assert!(PendingExtrinsics::<Test>::get(0).is_some());

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify storage was cleared but NextPendingExtrinsicIndex stays (unique auto-increment)
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert_eq!(NextPendingExtrinsicIndex::<Test>::get(), 1);
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);

            // Verify ExtrinsicDispatched event was emitted
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 0 }.into());
        });
    }

    #[test]
    fn on_initialize_handles_decode_failure() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Store invalid bytes that can't be decoded as a call
            let invalid_bytes = BoundedVec::truncate_from(vec![0xFF, 0xFF, 0xFF, 0xFF]);

            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                invalid_bytes,
            ));

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify storage was cleared
            assert!(PendingExtrinsics::<Test>::get(0).is_none());

            // Verify ExtrinsicDecodeFailed event was emitted
            System::assert_has_event(
                crate::Event::<Test>::ExtrinsicDecodeFailed { index: 0 }.into(),
            );
        });
    }

    #[test]
    fn on_initialize_handles_dispatch_failure() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // A root-only call dispatched from a signed origin will fail.
            let failing_call =
                RuntimeCall::System(frame_system::Call::set_heap_pages { pages: 64 });

            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(failing_call.encode()),
            ));

            // Verify there is 1 pending extrinsic
            assert_eq!(NextPendingExtrinsicIndex::<Test>::get(), 1);
            assert_eq!(PendingExtrinsics::<Test>::count(), 1);
            assert!(PendingExtrinsics::<Test>::get(0).is_some());

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify storage was cleared
            assert!(PendingExtrinsics::<Test>::get(0).is_none());

            // Verify the call failed
            System::assert_has_event(
                crate::Event::<Test>::ExtrinsicDispatchFailed {
                    index: 0,
                    error: sp_runtime::DispatchError::BadOrigin,
                }
                .into(),
            );
        });
    }

    #[test]
    fn store_encrypted_rejects_when_full() {
        new_test_ext().execute_with(|| {
            let max = MaxPendingExtrinsicsLimit::<Test>::get();

            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
            let encoded_call = BoundedVec::truncate_from(call.encode());

            // Fill up the pending extrinsics storage to max
            for _ in 0..max {
                assert_ok!(MevShield::store_encrypted(
                    RuntimeOrigin::signed(1),
                    encoded_call.clone(),
                ));
            }

            // The next one should fail
            assert_noop!(
                MevShield::store_encrypted(RuntimeOrigin::signed(1), encoded_call),
                Error::<Test>::TooManyPendingExtrinsics
            );
        });
    }

    #[test]
    fn on_initialize_processes_mixed_success_and_failure() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Store a valid call
            let valid_call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(valid_call.encode()),
            ));

            // Store invalid bytes
            let invalid_bytes = BoundedVec::truncate_from(vec![0xFF, 0xFF]);
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                invalid_bytes,
            ));

            // Store another valid call
            let valid_call2 = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![4, 5, 6],
            });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(valid_call2.encode()),
            ));

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify storage was cleared
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert!(PendingExtrinsics::<Test>::get(1).is_none());
            assert!(PendingExtrinsics::<Test>::get(2).is_none());

            // Verify correct events were emitted
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 0 }.into());
            System::assert_has_event(
                crate::Event::<Test>::ExtrinsicDecodeFailed { index: 1 }.into(),
            );
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 2 }.into());
        });
    }

    #[test]
    fn on_initialize_expires_old_extrinsics() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Store an extrinsic at block 1
            let call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            // Verify the extrinsic was stored with submitted_at = 1
            let pending = PendingExtrinsics::<Test>::get(0).unwrap();
            assert_eq!(pending.submitted_at, 1);

            // Run on_initialize at block 12 (1 + 10 + 1 = 12, which is > MAX_EXTRINSIC_LIFETIME)
            // MAX_EXTRINSIC_LIFETIME is 10, so at block 12, age is 11 which exceeds the limit
            System::set_block_number(12);
            run_mev_shield_on_initialize_at(12);

            // Verify storage was cleared
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);

            // Verify ExtrinsicExpired event was emitted (not ExtrinsicDispatched)
            System::assert_has_event(crate::Event::<Test>::ExtrinsicExpired { index: 0 }.into());
        });
    }

    #[test]
    fn on_initialize_does_not_expire_recent_extrinsics() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Store an extrinsic at block 1
            let call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            // Run on_initialize at block 11 (age is 10, which equals MAX_EXTRINSIC_LIFETIME)
            // Should NOT expire since we check age > MAX, not age >=
            System::set_block_number(11);
            run_mev_shield_on_initialize_at(11);

            // Verify storage was cleared (extrinsic was dispatched, not expired)
            assert!(PendingExtrinsics::<Test>::get(0).is_none());

            // Verify ExtrinsicDispatched event was emitted (not ExtrinsicExpired)
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 0 }.into());
        });
    }

    #[test]
    fn on_initialize_emits_dispatch_failed_on_bad_origin() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // set_heap_pages requires Root origin, so dispatching with Signed will fail
            let call = RuntimeCall::System(frame_system::Call::set_heap_pages { pages: 10 });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify storage was cleared
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);

            // Verify ExtrinsicDispatchFailed event was emitted
            System::assert_has_event(
                crate::Event::<Test>::ExtrinsicDispatchFailed {
                    index: 0,
                    error: sp_runtime::DispatchError::BadOrigin,
                }
                .into(),
            );
        });
    }

    #[test]
    fn on_initialize_handles_missing_slots() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Manually create a gap in indices by directly manipulating storage
            let call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1, 2, 3],
            });
            let pending = PendingExtrinsic::<Test> {
                who: 1,
                encrypted_call: BoundedVec::truncate_from(call.encode()),
                submitted_at: 1,
            };

            // Insert at index 5, leaving 0-4 empty
            PendingExtrinsics::<Test>::insert(5, pending);
            NextPendingExtrinsicIndex::<Test>::put(6);

            // Run on_initialize - should handle the gap and process index 5
            run_mev_shield_on_initialize_at(2);

            // Verify the extrinsic at index 5 was processed
            assert!(PendingExtrinsics::<Test>::get(5).is_none());
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);

            // Verify ExtrinsicDispatched event for index 5
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 5 }.into());
        });
    }

    #[test]
    fn multiple_accounts_dispatch_with_correct_origins() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            let user_a: u64 = 100;
            let user_b: u64 = 200;

            // User A submits a remark_with_event
            let call_a =
                RuntimeCall::System(frame_system::Call::remark_with_event { remark: vec![0xAA] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(user_a),
                BoundedVec::truncate_from(call_a.encode()),
            ));

            // User B submits a remark_with_event
            let call_b =
                RuntimeCall::System(frame_system::Call::remark_with_event { remark: vec![0xBB] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(user_b),
                BoundedVec::truncate_from(call_b.encode()),
            ));

            // Run on_initialize
            run_mev_shield_on_initialize_at(2);

            // Verify both events have correct senders
            let hash_a = <Test as frame_system::Config>::Hashing::hash(&[0xAAu8]);
            let hash_b = <Test as frame_system::Config>::Hashing::hash(&[0xBBu8]);

            System::assert_has_event(
                frame_system::Event::<Test>::Remarked {
                    sender: user_a,
                    hash: hash_a,
                }
                .into(),
            );
            System::assert_has_event(
                frame_system::Event::<Test>::Remarked {
                    sender: user_b,
                    hash: hash_b,
                }
                .into(),
            );
        });
    }

    #[test]
    fn expiration_mixed_with_valid_extrinsics() {
        new_test_ext().execute_with(|| {
            // Submit first extrinsic at block 1
            System::set_block_number(1);
            let old_call = RuntimeCall::System(frame_system::Call::remark { remark: vec![0x01] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(old_call.encode()),
            ));

            // Submit second extrinsic at block 10
            System::set_block_number(10);
            let new_call = RuntimeCall::System(frame_system::Call::remark { remark: vec![0x02] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(2),
                BoundedVec::truncate_from(new_call.encode()),
            ));

            // Run on_initialize at block 12
            // First extrinsic: age = 12 - 1 = 11 > 10, should expire
            // Second extrinsic: age = 12 - 10 = 2 <= 10, should dispatch
            System::set_block_number(12);
            run_mev_shield_on_initialize_at(12);

            // Verify both were removed from storage
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert!(PendingExtrinsics::<Test>::get(1).is_none());
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);

            // Verify first expired, second dispatched
            System::assert_has_event(crate::Event::<Test>::ExtrinsicExpired { index: 0 }.into());
            System::assert_has_event(crate::Event::<Test>::ExtrinsicDispatched { index: 1 }.into());
        });
    }

    #[test]
    fn set_max_pending_extrinsics_number_works() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Default is 100
            assert_eq!(MaxPendingExtrinsicsLimit::<Test>::get(), 100);

            assert_ok!(MevShield::set_max_pending_extrinsics_number(
                RuntimeOrigin::root(),
                50,
            ));

            assert_eq!(MaxPendingExtrinsicsLimit::<Test>::get(), 50);

            System::assert_last_event(
                crate::Event::<Test>::MaxPendingExtrinsicsNumberSet { value: 50 }.into(),
            );
        });
    }

    #[test]
    fn set_max_pending_extrinsics_number_rejects_signed_origin() {
        new_test_ext().execute_with(|| {
            assert_noop!(
                MevShield::set_max_pending_extrinsics_number(RuntimeOrigin::signed(1), 50),
                sp_runtime::DispatchError::BadOrigin
            );
        });
    }

    #[test]
    fn set_max_pending_extrinsics_number_enforced_on_store() {
        new_test_ext().execute_with(|| {
            // Set limit to 2
            assert_ok!(MevShield::set_max_pending_extrinsics_number(
                RuntimeOrigin::root(),
                2,
            ));

            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
            let encoded_call = BoundedVec::truncate_from(call.encode());

            // First two should succeed
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                encoded_call.clone(),
            ));
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                encoded_call.clone(),
            ));

            // Third should fail
            assert_noop!(
                MevShield::store_encrypted(RuntimeOrigin::signed(1), encoded_call),
                Error::<Test>::TooManyPendingExtrinsics
            );
        });
    }

    #[test]
    fn set_on_initialize_weight_works() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            assert_eq!(
                OnInitializeWeight::<Test>::get(),
                crate::DEFAULT_ON_INITIALIZE_WEIGHT
            );

            assert_ok!(MevShield::set_on_initialize_weight(
                RuntimeOrigin::root(),
                1_000_000,
            ));

            assert_eq!(OnInitializeWeight::<Test>::get(), 1_000_000);

            System::assert_last_event(
                crate::Event::<Test>::OnInitializeWeightSet { value: 1_000_000 }.into(),
            );
        });
    }

    #[test]
    fn set_on_initialize_weight_rejects_signed_origin() {
        new_test_ext().execute_with(|| {
            assert_noop!(
                MevShield::set_on_initialize_weight(RuntimeOrigin::signed(1), 1_000_000),
                sp_runtime::DispatchError::BadOrigin
            );
        });
    }

    #[test]
    fn set_on_initialize_weight_rejects_above_absolute_max() {
        new_test_ext().execute_with(|| {
            // Exactly at absolute max should succeed
            assert_ok!(MevShield::set_on_initialize_weight(
                RuntimeOrigin::root(),
                crate::MAX_ON_INITIALIZE_WEIGHT,
            ));

            // Above absolute max should fail
            assert_noop!(
                MevShield::set_on_initialize_weight(
                    RuntimeOrigin::root(),
                    crate::MAX_ON_INITIALIZE_WEIGHT + 1,
                ),
                Error::<Test>::WeightExceedsAbsoluteMax
            );
        });
    }

    #[test]
    fn set_on_initialize_weight_enforced_on_processing() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Set weight to 0 so nothing can be processed
            assert_ok!(MevShield::set_on_initialize_weight(
                RuntimeOrigin::root(),
                0,
            ));

            // Store an extrinsic
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            assert_eq!(PendingExtrinsics::<Test>::count(), 1);

            // Run on_initialize — should postpone due to weight limit
            run_mev_shield_on_initialize_at(2);

            // Extrinsic should still be pending (postponed)
            assert_eq!(PendingExtrinsics::<Test>::count(), 1);
            System::assert_has_event(crate::Event::<Test>::ExtrinsicPostponed { index: 0 }.into());
        });
    }

    #[test]
    fn set_stored_extrinsic_lifetime_works() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            assert_eq!(
                ExtrinsicLifetime::<Test>::get(),
                crate::DEFAULT_EXTRINSIC_LIFETIME
            );

            assert_ok!(MevShield::set_stored_extrinsic_lifetime(
                RuntimeOrigin::root(),
                20
            ));

            assert_eq!(ExtrinsicLifetime::<Test>::get(), 20);

            System::assert_last_event(
                crate::Event::<Test>::ExtrinsicLifetimeSet { value: 20 }.into(),
            );
        });
    }

    #[test]
    fn set_stored_extrinsic_lifetime_rejects_signed_origin() {
        new_test_ext().execute_with(|| {
            assert_noop!(
                MevShield::set_stored_extrinsic_lifetime(RuntimeOrigin::signed(1), 20),
                sp_runtime::DispatchError::BadOrigin
            );
        });
    }

    #[test]
    fn set_stored_extrinsic_lifetime_enforced_on_expiration() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Set lifetime to 2 blocks
            assert_ok!(MevShield::set_stored_extrinsic_lifetime(
                RuntimeOrigin::root(),
                2
            ));

            // Store an extrinsic at block 1
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            // At block 4: age = 4 - 1 = 3 > 2, should expire
            System::set_block_number(4);
            run_mev_shield_on_initialize_at(4);

            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);
            System::assert_has_event(crate::Event::<Test>::ExtrinsicExpired { index: 0 }.into());
        });
    }

    #[test]
    fn set_max_extrinsic_weight_works() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            assert_eq!(
                MaxExtrinsicWeight::<Test>::get(),
                crate::DEFAULT_MAX_EXTRINSIC_WEIGHT
            );

            assert_ok!(MevShield::set_max_extrinsic_weight(
                RuntimeOrigin::root(),
                1_000_000,
            ));

            assert_eq!(MaxExtrinsicWeight::<Test>::get(), 1_000_000);

            System::assert_last_event(
                crate::Event::<Test>::MaxExtrinsicWeightSet { value: 1_000_000 }.into(),
            );
        });
    }

    #[test]
    fn set_max_extrinsic_weight_rejects_signed_origin() {
        new_test_ext().execute_with(|| {
            assert_noop!(
                MevShield::set_max_extrinsic_weight(RuntimeOrigin::signed(1), 1_000_000),
                sp_runtime::DispatchError::BadOrigin
            );
        });
    }

    #[test]
    fn set_max_extrinsic_weight_rejects_above_absolute_max() {
        new_test_ext().execute_with(|| {
            // Exactly at absolute max should succeed
            assert_ok!(MevShield::set_max_extrinsic_weight(
                RuntimeOrigin::root(),
                crate::MAX_ON_INITIALIZE_WEIGHT,
            ));

            // Above absolute max should fail
            assert_noop!(
                MevShield::set_max_extrinsic_weight(
                    RuntimeOrigin::root(),
                    crate::MAX_ON_INITIALIZE_WEIGHT + 1,
                ),
                Error::<Test>::WeightExceedsAbsoluteMax
            );
        });
    }

    #[test]
    fn max_extrinsic_weight_is_enforced() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);

            // Set per-extrinsic weight to 0 so all extrinsics exceed the limit
            assert_ok!(MevShield::set_max_extrinsic_weight(
                RuntimeOrigin::root(),
                0,
            ));

            // Store an extrinsic
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
            assert_ok!(MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(call.encode()),
            ));

            assert_eq!(PendingExtrinsics::<Test>::count(), 1);

            // Run on_initialize — should remove the extrinsic (weight exceeded)
            run_mev_shield_on_initialize_at(2);

            // Extrinsic should be removed (not postponed)
            assert_eq!(PendingExtrinsics::<Test>::count(), 0);
            assert!(PendingExtrinsics::<Test>::get(0).is_none());
            System::assert_has_event(
                crate::Event::<Test>::ExtrinsicWeightExceeded { index: 0 }.into(),
            );
        });
    }
}

#[test]
fn ibe_v2_submit_accepts_built_target_in_build_block_or_next_block() {
    new_test_ext().execute_with(|| {
        let key_id = [1; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(1, key_id, 1, 100),
        ));

        // At build block B=10, the client-built target B+2 is accepted, and
        // the runtime also accepts the one-block-later inclusion window.
        System::set_block_number(10);
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(1, 10, key_id, 1)
            ),
            Error::<Test>::InvalidIbeTargetWindow
        );
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(1, 11, key_id, 2),
        ));
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(2),
            test_ibe_envelope(1, 12, key_id, 3),
        ));
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(3),
                test_ibe_envelope(1, 13, key_id, 4)
            ),
            Error::<Test>::InvalidIbeTargetWindow
        );

        // The same transaction target B+2 is still valid if the outer
        // submit_encrypted lands in B+1, then stale once B+2 begins.
        System::set_block_number(11);
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(3),
            test_ibe_envelope(1, 12, key_id, 5),
        ));
        System::set_block_number(12);
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(4),
                test_ibe_envelope(1, 12, key_id, 6)
            ),
            Error::<Test>::InvalidIbeTargetWindow
        );
    });
}

#[test]
fn ibe_v2_submit_requires_epoch_key_and_active_key_window() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [2; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(7, 12, key_id, 1)
            ),
            Error::<Test>::UnknownIbeEpoch
        );

        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(7, key_id, 20, 30),
        ));
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(7, 12, key_id, 2)
            ),
            Error::<Test>::IbeEpochKeyInactive
        );
    });
}

#[test]
fn ibe_v2_submit_rejects_wrong_key_id_and_duplicate_commitment() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [3; stp_mev_shield_ibe::KEY_ID_LEN];
        let wrong_key_id = [4; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(8, key_id, 1, 100),
        ));

        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(8, 12, wrong_key_id, 1)
            ),
            Error::<Test>::WrongIbeEpochKey
        );

        let envelope = test_ibe_envelope(8, 12, key_id, 9);
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            envelope.clone()
        ));
        frame_support::assert_noop!(
            MevShield::submit_encrypted(RuntimeOrigin::signed(1), envelope),
            Error::<Test>::DuplicateIbeCommitment
        );
    });
}

#[test]
fn ibe_v2_commitments_are_unique_across_regular_and_conditional_queues() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x31; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(31, key_id, 1, 100),
        ));

        let envelope = test_ibe_envelope(31, 12, key_id, 0x77);
        frame_support::assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            envelope.clone(),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            8,
        ));
        // Same submitter cannot duplicate commitment across conditional and regular queues.
        frame_support::assert_noop!(
            MevShield::submit_encrypted(RuntimeOrigin::signed(1), envelope.clone()),
            Error::<Test>::DuplicateIbeCommitment
        );
        // Different submitter is NOT blocked (prevents permissionless mempool commitment griefing).
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(2),
            envelope
        ));
    });

    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x32; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(32, key_id, 1, 100),
        ));

        let envelope = test_ibe_envelope(32, 12, key_id, 0x78);
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            envelope.clone(),
        ));
        // Same submitter cannot duplicate commitment across regular and conditional queues.
        frame_support::assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                envelope.clone(),
                crate::ConditionalIbeCondition::AtBlock { block: 12 },
                8,
            ),
            Error::<Test>::DuplicateIbeCommitment
        );
        // Different submitter is NOT blocked.
        frame_support::assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(2),
            envelope,
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            8,
        ));
    });
}

#[test]
fn ibe_v2_pending_identities_group_by_epoch_target_and_key() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [5; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(9, key_id, 1, 100),
        ));

        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(9, 12, key_id, 1),
        ));
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(2),
            test_ibe_envelope(9, 12, key_id, 2),
        ));

        let identities = MevShield::pending_ibe_identities(10);
        assert_eq!(identities.len(), 1);
        assert_eq!(identities[0].epoch, 9);
        assert_eq!(identities[0].target_block, 12);
        assert_eq!(identities[0].key_id, key_id);
        assert_eq!(identities[0].first_queue_index, 0);
        assert_eq!(identities[0].last_queue_index, 1);
        assert_eq!(MevShield::pending_encrypted_queue_len(), 2);
    });
}

#[test]
fn ibe_v2_submission_reserves_deposit_and_refunds_on_success() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [7; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(11, key_id, 1, 100),
        ));

        let deposit = 10u64;
        let initial = Balances::free_balance(1);
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(11, 12, key_id, 0xAA),
        ));
        assert_eq!(Balances::reserved_balance(1), deposit);
        assert_eq!(Balances::free_balance(1), initial.saturating_sub(deposit));
        assert!(PendingIbeSubmissionDeposits::<Test>::get(0).is_some());

        run_mev_shield_on_initialize_at(12);

        assert_eq!(Balances::reserved_balance(1), 0);
        assert_eq!(Balances::free_balance(1), initial);
        assert!(PendingIbeSubmissionDeposits::<Test>::get(0).is_none());
        System::assert_has_event(
            crate::Event::<Test>::IbeSubmissionDepositRefunded {
                index: 0,
                who: 1,
                amount: deposit,
            }
            .into(),
        );
    });
}

#[test]
fn ibe_v2_submission_forfeits_deposit_on_invalid_or_failed_inner() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [8; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(12, key_id, 1, 100),
        ));

        let deposit = 10u64;
        let initial = Balances::free_balance(1);
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(12, 12, key_id, 0xBB),
        ));
        assert_eq!(Balances::reserved_balance(1), deposit);

        run_mev_shield_on_initialize_at(12);

        assert_eq!(Balances::reserved_balance(1), 0);
        assert_eq!(Balances::free_balance(1), initial.saturating_sub(deposit));
        assert!(PendingIbeSubmissionDeposits::<Test>::get(0).is_none());
        System::assert_has_event(
            crate::Event::<Test>::IbeSubmissionDepositForfeited {
                index: 0,
                who: 1,
                amount: deposit,
            }
            .into(),
        );
    });
}

#[test]
fn ibe_v2_future_target_waits_without_postponed_event() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [15; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(15, key_id, 1, 100),
        ));

        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(15, 12, key_id, 0xCC),
        ));
        assert_eq!(PendingExtrinsics::<Test>::count(), 1);

        System::reset_events();
        run_mev_shield_on_initialize_at(11);

        assert_eq!(PendingExtrinsics::<Test>::count(), 1);
        assert!(!MevShield::has_due_ibe_queue_head());
        assert!(!System::events().iter().any(|record| {
            matches!(
                record.event,
                RuntimeEvent::MevShield(crate::Event::<Test>::ExtrinsicPostponed { index: 0 })
            )
        }));

        run_mev_shield_on_initialize_at(12);

        assert_eq!(PendingExtrinsics::<Test>::count(), 1);
        assert!(MevShield::has_due_ibe_queue_head());
        System::assert_has_event(crate::Event::<Test>::ExtrinsicPostponed { index: 0 }.into());
    });
}

#[test]
fn ibe_v2_missing_block_key_keeps_due_entry_queued() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [13; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(13, key_id, 1, 100),
        ));

        let deposit = 10u64;
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(13, 12, key_id, 0xCC),
        ));
        assert_eq!(Balances::reserved_balance(1), deposit);

        run_mev_shield_on_initialize_at(12);

        assert_eq!(PendingExtrinsics::<Test>::count(), 1);
        assert!(PendingExtrinsics::<Test>::get(0).is_some());
        assert!(PendingIbeSubmissionDeposits::<Test>::get(0).is_some());
        assert_eq!(Balances::reserved_balance(1), deposit);
        assert!(MevShield::has_due_ibe_queue_head());
        System::assert_has_event(crate::Event::<Test>::ExtrinsicPostponed { index: 0 }.into());
    });
}

#[test]
fn conditional_missing_block_key_keeps_fired_entry_queued() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [14; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(14, key_id, 1, 100),
        ));

        let deposit = 10u64;
        frame_support::assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(14, 12, key_id, 0xCC),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            5,
        ));
        assert_eq!(Balances::reserved_balance(1), deposit);

        run_mev_shield_on_initialize_at(12);

        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 1);
        assert!(crate::PendingConditionalIbeQueue::<Test>::get(0).is_some());
        assert!(crate::PendingConditionalIbeSubmissionDeposits::<Test>::get(0).is_some());
        assert_eq!(Balances::reserved_balance(1), deposit);
        assert!(MevShield::has_fired_conditional_ibe());
        System::assert_has_event(crate::Event::<Test>::ExtrinsicPostponed { index: 0 }.into());
    });
}

#[test]
fn ibe_block_key_release_bundle_requires_exact_predecessor_finality_point_before_verifier() {
    new_test_ext().execute_with(|| {
        System::set_block_number(20);
        let key_id = [6; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(10, key_id, 1, 100),
        ));
        let base_key = stp_mev_shield_ibe::IbeBlockDecryptionKeyV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            epoch: 10,
            target_block: 20,
            key_id,
            identity_kind: stp_mev_shield_ibe::IbeIdentityKind::Block,
            identity_decryption_key: BoundedVec::truncate_from(vec![
                0x77;
                stp_mev_shield_ibe::COMPRESSED_IDENTITY_KEY_LEN
            ]),
            finalized_ordering_block_number: 19,
            finalized_ordering_block_hash: sp_core::H256::repeat_byte(1),
        };

        let mut too_old = base_key.clone();
        too_old.finalized_ordering_block_number = 18;
        assert!(matches!(
            MevShield::validate_ibe_block_decryption_key_release(&too_old),
            Err(Error::<Test>::InvalidIbeFinalityPoint)
        ));

        let mut too_late = base_key.clone();
        too_late.finalized_ordering_block_number = 20;
        assert!(matches!(
            MevShield::validate_ibe_block_decryption_key_release(&too_late),
            Err(Error::<Test>::InvalidIbeFinalityPoint)
        ));

        // The exact predecessor finality point passes timing validation and then
        // reaches the mock verifier, which is deliberately configured to fail.
        assert!(matches!(
            MevShield::validate_ibe_block_decryption_key_release(&base_key),
            Err(Error::<Test>::InvalidIbeBlockDecryptionKey)
        ));
    });
}

#[test]
fn conditional_atblock_codec_index_is_stable_for_future_variants() {
    let condition = crate::ConditionalIbeCondition::AtBlock { block: 42 };
    let encoded = condition.encode();
    assert_eq!(encoded.first().copied(), Some(0));

    let decoded = <crate::ConditionalIbeCondition as codec::Decode>::decode(&mut &encoded[..]);
    assert!(matches!(
        decoded,
        Ok(crate::ConditionalIbeCondition::AtBlock { block: 42 })
    ));
    assert_eq!(condition.target_block(), 42);
    assert!(!condition.is_fired(41));
    assert!(condition.is_fired(42));
}

#[test]
fn conditional_submission_weight_scales_with_lifetime() {
    new_test_ext().execute_with(|| {
        let condition = crate::ConditionalIbeCondition::AtBlock { block: 20 };
        let one_block = MevShield::conditional_encrypted_submission_weight(&condition, 1);
        let many_blocks = MevShield::conditional_encrypted_submission_weight(&condition, 10);
        assert!(many_blocks.ref_time() > one_block.ref_time());
    });
}

#[test]
fn fired_conditional_entries_are_visible_to_ibe_key_discovery() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [9u8; stp_mev_shield_ibe::KEY_ID_LEN];
        let commitment = sp_core::H256::repeat_byte(7);
        let condition = crate::ConditionalIbeCondition::AtBlock { block: 10 };
        let condition_hash = condition.condition_hash();
        let eval_weight = condition.estimated_eval_weight();
        crate::PendingConditionalIbeQueue::<Test>::insert(
            0,
            crate::PendingConditionalIbe::<Test> {
                who: 1,
                encrypted_call: BoundedVec::truncate_from(vec![0xAA; 32]),
                condition,
                condition_hash,
                trigger_mode: crate::TriggerMode::AutoPoll,
                state: crate::ConditionalEntryState::Pending,
                eval_weight,
                consecutive_eval_errors: 0,
                submitted_at: 1,
                expires_at: 20,
                epoch: 3,
                target_block: 10,
                key_id,
                commitment,
            },
        );
        crate::ActiveConditionalWatchlist::<Test>::insert(0, ());

        let identities = MevShield::pending_ibe_identities(16);
        assert!(identities.iter().any(|identity| {
            identity.epoch == 3 && identity.target_block == 10 && identity.key_id == key_id
        }));
    });
}

#[test]
fn conditional_queue_processes_sparse_indices_in_numeric_order() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x42; stp_mev_shield_ibe::KEY_ID_LEN];

        for index in [256u32, 1u32] {
            let condition = crate::ConditionalIbeCondition::AtBlock { block: 10 };
            let condition_hash = condition.condition_hash();
            let eval_weight = condition.estimated_eval_weight();
            crate::PendingConditionalIbeQueue::<Test>::insert(
                index,
                crate::PendingConditionalIbe::<Test> {
                    who: 1,
                    encrypted_call: test_ibe_envelope(4, 10, key_id, 0xAA),
                    condition,
                    condition_hash,
                    trigger_mode: crate::TriggerMode::AutoPoll,
                    state: crate::ConditionalEntryState::Pending,
                    eval_weight,
                    consecutive_eval_errors: 0,
                    submitted_at: 1,
                    expires_at: 20,
                    epoch: 4,
                    target_block: 10,
                    key_id,
                    commitment: sp_core::H256::repeat_byte(u8::try_from(index).unwrap_or(u8::MAX)),
                },
            );
            crate::ActiveConditionalWatchlist::<Test>::insert(index, ());
        }

        let _ = MevShield::process_conditional_ibe_queue();
        let executed = System::events()
            .into_iter()
            .filter_map(|record| match record.event {
                RuntimeEvent::MevShield(crate::Event::ConditionalIbeExecuted {
                    index,
                    success: true,
                }) => Some(index),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(executed, vec![1, 256]);
    });
}

#[test]
fn fired_conditional_entry_postpones_when_dispatch_would_exceed_budget() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x43; stp_mev_shield_ibe::KEY_ID_LEN];
        OnInitializeWeight::<Test>::put(crate::CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME);

        let condition = crate::ConditionalIbeCondition::AtBlock { block: 10 };
        let condition_hash = condition.condition_hash();
        let eval_weight = condition.estimated_eval_weight();
        crate::PendingConditionalIbeQueue::<Test>::insert(
            0,
            crate::PendingConditionalIbe::<Test> {
                who: 1,
                encrypted_call: test_ibe_envelope(4, 10, key_id, 0xAA),
                condition,
                condition_hash,
                trigger_mode: crate::TriggerMode::AutoPoll,
                state: crate::ConditionalEntryState::Pending,
                eval_weight,
                consecutive_eval_errors: 0,
                submitted_at: 1,
                expires_at: 20,
                epoch: 4,
                target_block: 10,
                key_id,
                commitment: sp_core::H256::repeat_byte(0x43),
            },
        );
        crate::ActiveConditionalWatchlist::<Test>::insert(0, ());

        let _ = MevShield::process_conditional_ibe_queue();

        assert!(crate::PendingConditionalIbeQueue::<Test>::get(0).is_some());
        System::assert_has_event(crate::Event::<Test>::ExtrinsicPostponed { index: 0 }.into());
        assert!(!System::events().into_iter().any(|record| matches!(
            record.event,
            RuntimeEvent::MevShield(crate::Event::ConditionalIbeExecuted { index: 0, .. })
        )));
    });
}

#[test]
fn expired_conditional_entries_are_not_key_release_identities() {
    new_test_ext().execute_with(|| {
        System::set_block_number(30);
        let key_id = [8u8; stp_mev_shield_ibe::KEY_ID_LEN];
        let condition = crate::ConditionalIbeCondition::AtBlock { block: 10 };
        let condition_hash = condition.condition_hash();
        let eval_weight = condition.estimated_eval_weight();
        crate::PendingConditionalIbeQueue::<Test>::insert(
            0,
            crate::PendingConditionalIbe::<Test> {
                who: 1,
                encrypted_call: BoundedVec::truncate_from(vec![0xBB; 32]),
                condition,
                condition_hash,
                trigger_mode: crate::TriggerMode::AutoPoll,
                state: crate::ConditionalEntryState::Pending,
                eval_weight,
                consecutive_eval_errors: 0,
                submitted_at: 1,
                expires_at: 29,
                epoch: 4,
                target_block: 10,
                key_id,
                commitment: sp_core::H256::repeat_byte(8),
            },
        );
        crate::ActiveConditionalWatchlist::<Test>::insert(0, ());

        let identities = MevShield::pending_ibe_identities(16);
        assert!(!identities.iter().any(|identity| {
            identity.epoch == 4 && identity.target_block == 10 && identity.key_id == key_id
        }));
    });
}

#[test]
fn ibe_v2_missing_key_holds_fifo_then_drains_after_key_available() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x21; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(21, key_id, 1, 100),
        ));

        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(21, 12, key_id, 0xCC),
        ));
        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(2),
            test_ibe_envelope(21, 12, key_id, 0xAA),
        ));

        run_mev_shield_on_initialize_at(12);

        assert_eq!(PendingExtrinsics::<Test>::count(), 2);
        assert!(PendingExtrinsics::<Test>::get(0).is_some());
        assert!(PendingExtrinsics::<Test>::get(1).is_some());
        System::assert_has_event(
            crate::Event::<Test>::IbeBlockKeyUnavailable {
                index: 0,
                epoch: 21,
                target_block: 12,
                key_id,
            }
            .into(),
        );
        assert!(!System::events().into_iter().any(|record| matches!(
            record.event,
            RuntimeEvent::MevShield(crate::Event::IbeEncryptedExtrinsicExecuted { index: 1, .. })
        )));

        let mut pending = PendingExtrinsics::<Test>::get(0).expect("pending entry exists");
        pending.encrypted_call = test_ibe_envelope(21, 12, key_id, 0xAA);
        PendingExtrinsics::<Test>::insert(0, pending);
        System::reset_events();

        run_mev_shield_on_initialize_at(13);

        assert_eq!(PendingExtrinsics::<Test>::count(), 0);
        let executed = System::events()
            .into_iter()
            .filter_map(|record| match record.event {
                RuntimeEvent::MevShield(crate::Event::IbeEncryptedExtrinsicExecuted {
                    index,
                    success: true,
                }) => Some(index),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(executed, vec![0, 1]);
    });
}

#[test]
fn ibe_v2_per_sender_cap_is_released_after_queue_drain() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x22; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(22, key_id, 1, 100),
        ));

        for commitment_byte in 1u8..=8 {
            frame_support::assert_ok!(MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(22, 12, key_id, commitment_byte),
            ));
        }
        assert_eq!(crate::PendingIbeBySubmitter::<Test>::get(1), 8);
        frame_support::assert_noop!(
            MevShield::submit_encrypted(
                RuntimeOrigin::signed(1),
                test_ibe_envelope(22, 12, key_id, 9),
            ),
            Error::<Test>::TooManyPendingIbeForSender
        );

        for index in 0u32..8 {
            let mut pending = PendingExtrinsics::<Test>::get(index).expect("pending entry exists");
            pending.encrypted_call = test_ibe_envelope(22, 12, key_id, 0xAA);
            PendingExtrinsics::<Test>::insert(index, pending);
        }

        run_mev_shield_on_initialize_at(12);

        assert_eq!(PendingExtrinsics::<Test>::count(), 0);
        assert_eq!(crate::PendingIbeBySubmitter::<Test>::get(1), 0);
        assert_eq!(Balances::reserved_balance(1), 0);

        frame_support::assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(22, 14, key_id, 9),
        ));
    });
}

#[test]
fn legacy_store_encrypted_is_disabled_once_v2_bootstrap_is_ready() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x23; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(23, key_id, 1, 100),
        ));
        assert!(MevShield::ibe_v2_submission_bootstrap_ready(10));

        let legacy_call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
        frame_support::assert_noop!(
            MevShield::store_encrypted(
                RuntimeOrigin::signed(1),
                BoundedVec::truncate_from(legacy_call.encode()),
            ),
            Error::<Test>::BadIbeEnvelope
        );

        frame_support::assert_ok!(MevShield::store_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(23, 12, key_id, 0xAA),
        ));
    });
}

#[test]
fn conditional_missing_key_expires_and_refunds_after_lifetime() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x24; stp_mev_shield_ibe::KEY_ID_LEN];
        frame_support::assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(24, key_id, 1, 100),
        ));

        frame_support::assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(24, 12, key_id, 0xCC),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            2,
        ));
        assert_eq!(Balances::reserved_balance(1), 10);

        run_mev_shield_on_initialize_at(12);
        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 1);
        System::assert_has_event(
            crate::Event::<Test>::IbeBlockKeyUnavailable {
                index: 0,
                epoch: 24,
                target_block: 12,
                key_id,
            }
            .into(),
        );

        run_mev_shield_on_initialize_at(13);
        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 0);
        assert_eq!(Balances::reserved_balance(1), 0);
        assert!(crate::PendingConditionalIbeSubmissionDeposits::<Test>::get(0).is_none());
        System::assert_has_event(crate::Event::<Test>::ConditionalIbeExpired { index: 0 }.into());
    });
}

#[test]
fn epoch_ahead_snapshot_promotes_future_poa_handoff_to_pos_before_dkg_output() {
    new_test_ext().execute_with(|| {
        System::set_block_number(0);
        let epoch = crate::IBE_DKG_EPOCHS_AHEAD;
        let aura_authority = mev_shield_ibe_runtime_api::DkgAuthorityInfo {
            hotkey_account_id: vec![1; 32],
            consensus_key_kind: mev_shield_ibe_runtime_api::DkgConsensusKeyKind::AuraSr25519,
            authority_id: vec![2; 32],
            stake: 10,
            dkg_x25519_public_key: [3; 32],
        };
        crate::IbeDkgAuthoritySnapshots::<Test>::insert(epoch, vec![aura_authority]);
        crate::IbeDkgConsensusSources::<Test>::insert(
            epoch,
            mev_shield_ibe_runtime_api::DkgConsensusSource::PoaAuraRootValidators,
        );

        let babe_authorities = vec![babe_dkg_authority(9, 10), babe_dkg_authority(10, 20)];
        set_dkg_authorities(babe_authorities.clone());

        let _ = MevShield::ensure_epoch_ahead_dkg_snapshots();

        let stored = crate::IbeDkgAuthoritySnapshots::<Test>::get(epoch);
        assert_eq!(stored.len(), babe_authorities.len());
        assert!(stored.iter().all(|authority| {
            authority.consensus_key_kind
                == mev_shield_ibe_runtime_api::DkgConsensusKeyKind::BabeSr25519
        }));
        assert_eq!(
            crate::IbeDkgConsensusSources::<Test>::get(epoch),
            Some(mev_shield_ibe_runtime_api::DkgConsensusSource::PosBabeRootValidators),
        );
    });
}

#[test]
fn npos_transition_snapshot_hook_validates_and_freezes_authorities() {
    new_test_ext().execute_with(|| {
            let epoch = 77;

            frame_support::assert_noop!(
                MevShield::install_npos_dkg_authority_snapshot_from_transition(epoch, Vec::new()),
                Error::<Test>::BadIbeDkgAuthoritySnapshot
            );

            let mut wrong_kind = babe_dkg_authority(1, 10);
            wrong_kind.consensus_key_kind =
                mev_shield_ibe_runtime_api::DkgConsensusKeyKind::AuraSr25519;
            frame_support::assert_noop!(
                MevShield::install_npos_dkg_authority_snapshot_from_transition(
                    epoch,
                    vec![wrong_kind],
                ),
                Error::<Test>::BadIbeDkgAuthoritySnapshot
            );

            frame_support::assert_noop!(
                MevShield::install_npos_dkg_authority_snapshot_from_transition(
                    epoch,
                    vec![babe_dkg_authority(2, 10), babe_dkg_authority(2, 20)],
                ),
                Error::<Test>::BadIbeDkgAuthoritySnapshot
            );

            let authorities = vec![babe_dkg_authority(3, 10), babe_dkg_authority(4, 20)];
            frame_support::assert_ok!(
                MevShield::install_npos_dkg_authority_snapshot_from_transition(
                    epoch,
                    authorities.clone(),
                )
            );

            let stored = crate::IbeNposDkgAuthoritySnapshots::<Test>::get(epoch);
            assert_eq!(stored.len(), authorities.len());
            assert!(
                stored
                    .iter()
                    .any(|authority| authority.authority_id == authorities[0].authority_id)
            );
            assert!(
                stored
                    .iter()
                    .any(|authority| authority.authority_id == authorities[1].authority_id)
            );

            let source = format!("{:?}", crate::IbeDkgConsensusSources::<Test>::get(epoch));
            assert!(source.contains("PosBabeRootValidators"));
        });
}

// Prevents MEV bots from wrapping a victim's intentionally unshielded mempool extrinsic
// inside MEVShield v2 (`submit_encrypted`) to hijack execution ordering or sandwich it.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn regression_v2_rejects_third_party_wrapping_unshielded_extrinsic_and_forfeits_deposit() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x61; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(61, key_id, 1, 100),
        ));

        let attacker = 1u64;
        let victim = 2u64;
        let recipient = 3u64;
        let deposit = 10u64;

        let attacker_before = Balances::free_balance(attacker);
        let victim_before = Balances::free_balance(victim);
        let recipient_before = Balances::free_balance(recipient);

        // Victim signed a plain unshielded balance transfer (no `MevShield::shieldable` opt-in).
        let victim_unshielded = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(victim),
            call: RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient,
                value: 500,
            }),
        };
        // Attacker wraps victim's unshielded tx in v2 `submit_encrypted`.
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(attacker),
            test_ibe_envelope_with_inner(61, 12, key_id, 0x01, &victim_unshielded),
        ));

        // Attacker also attempts to wrap an unsigned / bare inner extrinsic.
        let bare_inner = MockInnerExtrinsic {
            signer: MockInnerSigner::Unsigned,
            call: RuntimeCall::System(frame_system::Call::remark { remark: vec![1] }),
        };
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(attacker),
            test_ibe_envelope_with_inner(61, 12, key_id, 0x02, &bare_inner),
        ));

        run_mev_shield_on_initialize_at(12);

        // Both hijacked entries are rejected, removed, and their deposits forfeited.
        assert_eq!(PendingExtrinsics::<Test>::count(), 0);
        assert_eq!(Balances::reserved_balance(attacker), 0);
        assert_eq!(
            Balances::free_balance(attacker),
            attacker_before.saturating_sub(deposit.saturating_mul(2))
        );
        // Victim's unshielded transfer must NOT have executed.
        assert_eq!(Balances::free_balance(victim), victim_before);
        assert_eq!(Balances::free_balance(recipient), recipient_before);

        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicInvalid { index: 0 }.into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeSubmissionDepositForfeited {
                index: 0,
                who: attacker,
                amount: deposit,
            }
            .into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicInvalid { index: 1 }.into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeSubmissionDepositForfeited {
                index: 1,
                who: attacker,
                amount: deposit,
            }
            .into(),
        );
    });
}

// Preserves legitimate third-party MEV Shield relay workflows (e.g. tao.app external and
// personal relays) via `MevShield::shieldable`, enforces optional relayer pinning against
// unauthorized bots, and keeps self-submitted shielded extrinsics transparent without wrapping.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn regression_v2_allows_third_party_relay_with_shieldable_and_enforces_relayer_pin() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x62; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(62, key_id, 1, 100),
        ));

        let open_relay = 1u64;
        let user = 2u64;
        let recipient = 3u64;
        let pinned_relay = 100u64;
        let unauthorized_bot = 200u64;
        let deposit = 10u64;

        let open_relay_before = Balances::free_balance(open_relay);
        let pinned_relay_before = Balances::free_balance(pinned_relay);
        let bot_before = Balances::free_balance(unauthorized_bot);
        let user_before = Balances::free_balance(user);
        let recipient_before = Balances::free_balance(recipient);

        // 1. Open third-party relay (`relayer: None`, e.g. tao.app relay pool) succeeds.
        let open_relayed = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(user),
            call: RuntimeCall::MevShield(crate::Call::shieldable {
                relayer: None,
                call: Box::new(RuntimeCall::Balances(
                    pallet_balances::Call::transfer_keep_alive {
                        dest: recipient,
                        value: 500,
                    },
                )),
            }),
        };
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(open_relay),
            test_ibe_envelope_with_inner(62, 12, key_id, 0x11, &open_relayed),
        ));

        // 2. Pinned relay (`relayer: Some(pinned_relay)`, e.g. personal relay):
        //    - unauthorized bot attempting to submit it is rejected and loses its deposit;
        //    - authorized pinned relay succeeds and receives its deposit refund.
        let pinned_relayed = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(user),
            call: RuntimeCall::MevShield(crate::Call::shieldable {
                relayer: Some(pinned_relay),
                call: Box::new(RuntimeCall::Balances(
                    pallet_balances::Call::transfer_keep_alive {
                        dest: recipient,
                        value: 250,
                    },
                )),
            }),
        };
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(unauthorized_bot),
            test_ibe_envelope_with_inner(62, 12, key_id, 0x12, &pinned_relayed),
        ));
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(pinned_relay),
            test_ibe_envelope_with_inner(62, 12, key_id, 0x13, &pinned_relayed),
        ));

        // 3. Self-submitted v2 tx (`outer_submitter == inner_signer`) needs no wrapper.
        let self_submitted = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(user),
            call: RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient,
                value: 100,
            }),
        };
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(user),
            test_ibe_envelope_with_inner(62, 12, key_id, 0x14, &self_submitted),
        ));

        run_mev_shield_on_initialize_at(12);

        assert_eq!(PendingExtrinsics::<Test>::count(), 0);
        // Open relay and pinned relay succeeded and got their deposits refunded.
        assert_eq!(Balances::free_balance(open_relay), open_relay_before);
        assert_eq!(Balances::free_balance(pinned_relay), pinned_relay_before);
        // Unauthorized bot's attempt was rejected and its deposit forfeited.
        assert_eq!(
            Balances::free_balance(unauthorized_bot),
            bot_before.saturating_sub(deposit)
        );
        // Exactly 500 + 250 + 100 = 850 transferred from user to recipient (bot's copy did not run).
        assert_eq!(Balances::free_balance(user), user_before.saturating_sub(850));
        assert_eq!(
            Balances::free_balance(recipient),
            recipient_before.saturating_add(850)
        );

        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicExecuted {
                index: 0,
                success: true,
            }
            .into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicInvalid { index: 1 }.into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicExecuted {
                index: 2,
                success: true,
            }
            .into(),
        );
        System::assert_has_event(
            crate::Event::<Test>::IbeEncryptedExtrinsicExecuted {
                index: 3,
                success: true,
            }
            .into(),
        );
    });
}

// Ensures the Section 8 conditional encrypted queue enforces the same anti-hijack
// and third-party `MevShield::shieldable` authorization checks as the regular v2 queue.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn regression_v2_conditional_queue_blocks_unshielded_hijack_and_allows_shieldable_relay() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x63; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(63, key_id, 1, 100),
        ));

        let attacker = 1u64;
        let victim = 2u64;
        let recipient = 3u64;
        let relay = 100u64;
        let deposit = 10u64;

        let attacker_before = Balances::free_balance(attacker);
        let relay_before = Balances::free_balance(relay);
        let victim_before = Balances::free_balance(victim);
        let recipient_before = Balances::free_balance(recipient);

        let hijacked = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(victim),
            call: RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient,
                value: 400,
            }),
        };
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(attacker),
            test_ibe_envelope_with_inner(63, 12, key_id, 0x21, &hijacked),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            5,
        ));

        let authorized_relayed = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(victim),
            call: RuntimeCall::MevShield(crate::Call::shieldable {
                relayer: Some(relay),
                call: Box::new(RuntimeCall::Balances(
                    pallet_balances::Call::transfer_keep_alive {
                        dest: recipient,
                        value: 300,
                    },
                )),
            }),
        };
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(relay),
            test_ibe_envelope_with_inner(63, 12, key_id, 0x22, &authorized_relayed),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            5,
        ));

        run_mev_shield_on_initialize_at(12);

        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 0);
        assert_eq!(
            Balances::free_balance(attacker),
            attacker_before.saturating_sub(deposit)
        );
        assert_eq!(Balances::free_balance(relay), relay_before);
        // Only the 300 authorized relayed transfer executed; the 400 hijacked transfer did not.
        assert_eq!(
            Balances::free_balance(victim),
            victim_before.saturating_sub(300)
        );
        assert_eq!(
            Balances::free_balance(recipient),
            recipient_before.saturating_add(300)
        );

        System::assert_has_event(crate::Event::<Test>::ConditionalIbeInvalid { index: 0 }.into());
        System::assert_has_event(
            crate::Event::<Test>::ConditionalIbeExecuted {
                index: 1,
                success: true,
            }
            .into(),
        );
    });
}

#[test]
fn shieldable_rejects_nested_mev_shield_calls() {
    new_test_ext().execute_with(|| {
        let inner_shield = RuntimeCall::MevShield(crate::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(vec![0u8; 4]),
        });
        assert_noop!(
            MevShield::shieldable(
                RuntimeOrigin::signed(1),
                None,
                Box::new(inner_shield.clone())
            ),
            Error::<Test>::NestedShieldCallNotAllowed
        );

        let nested_shieldable = RuntimeCall::MevShield(crate::Call::shieldable {
            relayer: None,
            call: Box::new(RuntimeCall::System(frame_system::Call::remark {
                remark: vec![1],
            })),
        });
        assert_noop!(
            MevShield::shieldable(RuntimeOrigin::signed(1), None, Box::new(nested_shieldable)),
            Error::<Test>::NestedShieldCallNotAllowed
        );
        assert!(!MevShield::is_authorized_shield_submission(
            &1,
            &1,
            &RuntimeCall::MevShield(crate::Call::shieldable {
                relayer: None,
                call: Box::new(inner_shield),
            }),
        ));

        // Direct plaintext execution of `shieldable` outside IBE queue drain is forbidden.
        let valid_inner = RuntimeCall::System(frame_system::Call::remark { remark: vec![7] });
        assert_noop!(
            MevShield::shieldable(RuntimeOrigin::signed(1), None, Box::new(valid_inner)),
            Error::<Test>::ShieldableCallMustBeEncrypted
        );
    });
}

#[test]
fn v2_future_target_ahead_of_due_target_cannot_invert_fifo_or_disable_preemption() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x71; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(71, key_id, 1, 100),
        ));

        // Attacker inserts target_block = 12 (index 0) ahead of victim's target_block = 11 (index 1).
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(71, 12, key_id, 0xAA),
        ));
        assert_ok!(MevShield::submit_encrypted(
            RuntimeOrigin::signed(2),
            test_ibe_envelope(71, 11, key_id, 0xAA),
        ));

        // At block 11, `due_ibe_queue_head_at(11)` MUST still see index 1 (target 11).
        let due = MevShield::due_ibe_queue_head_at(11).expect("victim at target 11 must be due");
        assert_eq!(due.target_block, 11);
        assert_eq!(due.first_queue_index, 1);

        // Drainage at block 11 executes index 1 while leaving index 0 (target 12) queued.
        run_mev_shield_on_initialize_at(11);
        assert!(PendingExtrinsics::<Test>::get(1).is_none());
        assert!(PendingExtrinsics::<Test>::get(0).is_some());
        assert!(!MevShield::has_due_ibe_queue_head());
    });
}

#[test]
fn conditional_atblock_is_discoverable_at_predecessor_block_for_key_release() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x72; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(72, key_id, 1, 100),
        ));
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(72, 12, key_id, 0xAA),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            5,
        ));

        // At block 11 (T - 1 finality), the AtBlock(12) entry must already be exposed to
        // `pending_ibe_identities` so validators unlock partial keys before block 12 builds.
        System::set_block_number(11);
        let identities = MevShield::pending_ibe_identities(16);
        assert!(
            identities
                .iter()
                .any(|id| id.epoch == 72 && id.target_block == 12)
        );
    });
}

#[test]
fn ensure_ibe_dkg_liveness_extends_epoch_zero_and_active_epoch_in_place() {
    new_test_ext().execute_with(|| {
        // EpochLength = 100 -> Epoch 0 covers 0..=99.
        let key_id_0 = [0x80; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(0, key_id_0, 0, 99),
        ));
        System::set_block_number(98);
        let _ = MevShield::ensure_ibe_dkg_liveness();
        let extended_0 = crate::IbeEpochKeys::<Test>::get(0).expect("epoch 0 key exists");
        assert_eq!(extended_0.last_block, 100);

        // Now install Epoch 1 (100..=199) and advance to block 198: must extend Epoch 1, NOT Epoch 0!
        let key_id_1 = [0x81; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(1, key_id_1, 100, 199),
        ));
        System::set_block_number(198);
        let _ = MevShield::ensure_ibe_dkg_liveness();
        let extended_1 = crate::IbeEpochKeys::<Test>::get(1).expect("epoch 1 key exists");
        let untouched_0 = crate::IbeEpochKeys::<Test>::get(0).expect("epoch 0 key exists");
        assert_eq!(extended_1.last_block, 200);
        assert_eq!(untouched_0.last_block, 100);
    });
}

#[test]
fn missing_conditional_key_releases_plaintext_preemption_after_grace_window() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x82; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(82, key_id, 1, 100),
        ));
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_ibe_envelope(82, 12, key_id, 0xCC),
            crate::ConditionalIbeCondition::AtBlock { block: 12 },
            50,
        ));

        // Within grace window (blocks 12..=16), plaintext preemption is blocked.
        run_mev_shield_on_initialize_at(12);
        assert!(MevShield::has_fired_conditional_ibe());
        run_mev_shield_on_initialize_at(12 + crate::MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS);
        assert!(MevShield::has_fired_conditional_ibe());

        // Past grace window, plaintext traffic is no longer halted indefinitely.
        run_mev_shield_on_initialize_at(12 + crate::MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS + 1);
        assert!(!MevShield::has_fired_conditional_ibe());
    });
}

fn authorized_subtensor_storage_key(
    item: &[u8],
) -> BoundedVec<u8, frame_support::pallet_prelude::ConstU32<128>> {
    let mut raw = Vec::with_capacity(32);
    raw.extend_from_slice(&sp_io::hashing::twox_128(b"SubtensorModule"));
    raw.extend_from_slice(&sp_io::hashing::twox_128(item));
    BoundedVec::truncate_from(raw)
}

#[test]
fn generic_storage_compare_autopoll_fires_unlocks_identity_and_executes() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x90; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(0, key_id, 0, 99),
        ));

        // Unauthorized pallet prefix (`System`) must be rejected.
        let mut forbidden_key = Vec::with_capacity(32);
        forbidden_key.extend_from_slice(&sp_io::hashing::twox_128(b"System"));
        forbidden_key.extend_from_slice(&sp_io::hashing::twox_128(b"Number"));
        let bad_cond = crate::ConditionalIbeCondition::StorageCompare {
            key: BoundedVec::truncate_from(forbidden_key),
            op: crate::StorageCompareOp::Exists,
        };
        let inner = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(1),
            call: RuntimeCall::System(frame_system::Call::remark {
                remark: b"generic-cond".to_vec(),
            }),
        };
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xA1, &inner),
                bad_cond,
                20,
            ),
            Error::<Test>::InvalidConditionalIbeCondition
        );

        // `EvmStaticCall` returns `UnsupportedCondition` on the default `()` evaluator.
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xA2, &inner),
                crate::ConditionalIbeCondition::EvmStaticCall {
                    target: sp_core::H160::repeat_byte(0x11),
                    input: Default::default(),
                    gas_limit: 50_000,
                },
                20,
            ),
            Error::<Test>::UnsupportedCondition
        );

        // Authorized `SubtensorModule` storage predicate: fires when u64 value >= 100.
        let price_key = authorized_subtensor_storage_key(b"AlphaPriceTest");
        sp_io::storage::set(price_key.as_slice(), &50u64.to_le_bytes());

        let condition = crate::ConditionalIbeCondition::StorageCompare {
            key: price_key.clone(),
            op: crate::StorageCompareOp::U64 {
                op: crate::CompareOp::Ge,
                value: 100,
            },
        };
        let cond_hash = condition.condition_hash();
        let balance_before = Balances::free_balance(1);

        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xA3, &inner),
            condition.clone(),
            20,
        ));
        assert!(crate::ActiveAutoPollWeight::<Test>::get().ref_time() > 0);
        assert_eq!(Balances::reserved_balance(1), 10);

        // Unsolicited conditional key for an unfired condition must be rejected.
        set_accept_conditional_key(true);
        let unsolicited_key = stp_mev_shield_ibe::IbeBlockDecryptionKeyV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            epoch: 0,
            target_block: 14,
            key_id,
            identity_kind: stp_mev_shield_ibe::IbeIdentityKind::Conditional {
                condition_hash: cond_hash,
                not_before_block: 12,
            },
            identity_decryption_key: BoundedVec::truncate_from(vec![
                0x33;
                stp_mev_shield_ibe::COMPRESSED_IDENTITY_KEY_LEN
            ]),
            finalized_ordering_block_number: 13,
            finalized_ordering_block_hash: sp_core::H256::repeat_byte(0x13),
        };
        System::set_block_number(14);
        assert!(matches!(
            MevShield::store_ibe_block_decryption_key_from_preruntime_digest(unsolicited_key),
            Err(Error::<Test>::InvalidIbeBlockDecryptionKey)
        ));

        // At block 14, price is still 50 (< 100) -> stays Pending and does not fire.
        run_mev_shield_on_initialize_at(14);
        assert_eq!(
            crate::PendingConditionalIbeQueue::<Test>::get(0)
                .unwrap()
                .state,
            crate::ConditionalEntryState::Pending
        );
        assert!(MevShield::pending_ibe_identities(16).is_empty());

        // Price rises to 120 (>= 100) -> fires in block 15 `on_initialize`.
        sp_io::storage::set(price_key.as_slice(), &120u64.to_le_bytes());
        run_mev_shield_on_initialize_at(15);
        assert_eq!(
            crate::PendingConditionalIbeQueue::<Test>::get(0)
                .unwrap()
                .state,
            crate::ConditionalEntryState::Fired { fired_at: 15 }
        );
        // ActiveAutoPollWeight is released on fire, and block 15 itself is NOT preempted.
        assert_eq!(
            crate::ActiveAutoPollWeight::<Test>::get(),
            frame_support::weights::Weight::zero()
        );
        assert!(!MevShield::has_fired_conditional_ibe());

        // Discovery exposes the conditional identity targeting block 16 (= fired_at + 1).
        let pending_ids = MevShield::pending_ibe_identities(16);
        assert_eq!(pending_ids.len(), 1);
        assert_eq!(pending_ids[0].target_block, 16);
        assert_eq!(
            pending_ids[0].identity_kind,
            stp_mev_shield_ibe::IbeIdentityKind::Conditional {
                condition_hash: cond_hash,
                not_before_block: 12,
            }
        );

        // Deliver conditional key at block 16 -> decrypts, executes, refunds deposit!
        System::set_block_number(16);
        let cond_key = stp_mev_shield_ibe::IbeBlockDecryptionKeyV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            epoch: 0,
            target_block: 16,
            key_id,
            identity_kind: stp_mev_shield_ibe::IbeIdentityKind::Conditional {
                condition_hash: cond_hash,
                not_before_block: 12,
            },
            identity_decryption_key: BoundedVec::truncate_from(vec![
                0x44;
                stp_mev_shield_ibe::COMPRESSED_IDENTITY_KEY_LEN
            ]),
            finalized_ordering_block_number: 15,
            finalized_ordering_block_hash: sp_core::H256::repeat_byte(0x15),
        };
        assert!(matches!(
            MevShield::store_ibe_block_decryption_key_from_preruntime_digest(cond_key),
            Ok(true)
        ));
        assert!(crate::ReleasedConditionKeys::<Test>::contains_key((
            0, key_id, 12, cond_hash,
        )));

        run_mev_shield_on_initialize_at(16);
        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 0);
        assert!(
            crate::FiredConditionalIdentities::<Test>::get((0, key_id, 12, cond_hash)).is_none()
        );
        assert_eq!(Balances::free_balance(1), balance_before);
        assert_eq!(Balances::reserved_balance(1), 0);
        System::assert_has_event(
            crate::Event::<Test>::ConditionalIbeExecuted {
                index: 0,
                success: true,
            }
            .into(),
        );

        // Replay protection: if a conditional identity key was already released for a
        // future `not_before_block`, new submissions targeting it are rejected.
        crate::ReleasedConditionKeys::<Test>::insert((0, key_id, 18, cond_hash), 16);
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 18, key_id, 0xA4, &inner),
                condition,
                20,
            ),
            Error::<Test>::ConditionKeyAlreadyReleased
        );
    });
}

#[test]
fn generic_keeper_triggered_has_zero_autopoll_overhead_and_pays_bounty() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x91; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(0, key_id, 0, 99),
        ));

        let flag_key = authorized_subtensor_storage_key(b"KeeperFlag");
        let condition = crate::ConditionalIbeCondition::StorageCompare {
            key: flag_key.clone(),
            op: crate::StorageCompareOp::Exists,
        };
        let cond_hash = condition.condition_hash();
        let inner = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(1),
            call: RuntimeCall::System(frame_system::Call::remark {
                remark: b"keeper-exec".to_vec(),
            }),
        };

        let submitter_before = Balances::free_balance(1);
        let keeper_before = Balances::free_balance(2);

        assert_ok!(MevShield::submit_conditional_encrypted_with_mode(
            RuntimeOrigin::signed(1),
            test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xB1, &inner),
            condition,
            50,
            crate::TriggerMode::KeeperTriggered { keeper_bounty: 500 },
        ));

        // Zero AutoPoll overhead: absent from watchlist & ActiveAutoPollWeight == 0.
        assert_eq!(
            crate::ActiveAutoPollWeight::<Test>::get(),
            frame_support::weights::Weight::zero()
        );
        assert!(!crate::ActiveConditionalWatchlist::<Test>::contains_key(0));
        assert_eq!(crate::PendingKeeperConditionalCount::<Test>::get(), 1);
        assert_eq!(Balances::reserved_balance(1), 510);

        // Before condition is met, triggerable RPC returns empty and trigger fails.
        System::set_block_number(12);
        assert_eq!(
            MevShield::triggerable_keeper_conditionals(16),
            (vec![], vec![])
        );
        assert_noop!(
            MevShield::trigger_conditional(RuntimeOrigin::signed(2), 0),
            Error::<Test>::ConditionNotMet
        );

        // Satisfy condition -> keeper discovers & triggers it, earning the 500 bounty!
        sp_io::storage::set(flag_key.as_slice(), &[1u8]);
        assert_eq!(
            MevShield::triggerable_keeper_conditionals(16),
            (vec![0], vec![])
        );
        assert_ok!(MevShield::trigger_conditional(RuntimeOrigin::signed(2), 0));
        assert_eq!(Balances::free_balance(2), keeper_before + 500);
        assert_eq!(Balances::reserved_balance(1), 10);
        assert!(crate::ActiveConditionalWatchlist::<Test>::contains_key(0));

        // Re-triggering or cancelling an already-fired entry must fail.
        assert_noop!(
            MevShield::trigger_conditional(RuntimeOrigin::signed(2), 0),
            Error::<Test>::ConditionalAlreadyFired
        );
        assert_noop!(
            MevShield::cancel_conditional_encrypted(RuntimeOrigin::signed(1), 0),
            Error::<Test>::ConditionalAlreadyFired
        );

        // Deliver conditional key at block 13 and execute!
        set_accept_conditional_key(true);
        System::set_block_number(13);
        let cond_key = stp_mev_shield_ibe::IbeBlockDecryptionKeyV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            epoch: 0,
            target_block: 13,
            key_id,
            identity_kind: stp_mev_shield_ibe::IbeIdentityKind::Conditional {
                condition_hash: cond_hash,
                not_before_block: 12,
            },
            identity_decryption_key: BoundedVec::truncate_from(vec![
                0x55;
                stp_mev_shield_ibe::COMPRESSED_IDENTITY_KEY_LEN
            ]),
            finalized_ordering_block_number: 12,
            finalized_ordering_block_hash: sp_core::H256::repeat_byte(0x12),
        };
        assert!(matches!(
            MevShield::store_ibe_block_decryption_key_from_preruntime_digest(cond_key),
            Ok(true)
        ));
        run_mev_shield_on_initialize_at(13);

        assert_eq!(crate::PendingConditionalIbeQueue::<Test>::count(), 0);
        assert_eq!(crate::PendingKeeperConditionalCount::<Test>::get(), 0);
        // Submitter paid the 500 bounty and got the 10 execution deposit refunded.
        assert_eq!(Balances::free_balance(1), submitter_before - 500);
        assert_eq!(Balances::reserved_balance(1), 0);
    });
}

#[test]
fn generic_combinator_cancel_expire_eval_errors_and_budget_caps() {
    new_test_ext().execute_with(|| {
        System::set_block_number(10);
        let key_id = [0x92; stp_mev_shield_ibe::KEY_ID_LEN];
        assert_ok!(MevShield::set_ibe_epoch_public_key(
            RuntimeOrigin::root(),
            test_ibe_epoch_key(0, key_id, 0, 99),
        ));

        let k1 = authorized_subtensor_storage_key(b"CombA");
        let k2 = authorized_subtensor_storage_key(b"CombB");
        let inner = MockInnerExtrinsic {
            signer: MockInnerSigner::Signed(1),
            call: RuntimeCall::System(frame_system::Call::remark {
                remark: b"comb".to_vec(),
            }),
        };

        // Invalid combinators: empty leaves, `Not` with 2 leaves.
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xC1, &inner),
                crate::ConditionalIbeCondition::Combinator {
                    op: crate::CombinatorOp::All,
                    leaves: Default::default(),
                },
                10,
            ),
            Error::<Test>::InvalidConditionalIbeCondition
        );
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xC2, &inner),
                crate::ConditionalIbeCondition::Combinator {
                    op: crate::CombinatorOp::Not,
                    leaves: BoundedVec::truncate_from(vec![
                        crate::ConditionalLeaf::AtBlock { block: 12 },
                        crate::ConditionalLeaf::AtBlock { block: 13 },
                    ]),
                },
                10,
            ),
            Error::<Test>::InvalidConditionalIbeCondition
        );

        // Phase-1 retention horizon check: epoch_key.last_block = 99, EpochLength = 100,
        // MAX_CONDITIONAL_RETENTION_EPOCHS = 3 => max_retention = 399.
        // At block 10, lifetime 390 => expires_at = 400 > 399 => rejected!
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xC3, &inner),
                crate::ConditionalIbeCondition::StorageCompare {
                    key: k1.clone(),
                    op: crate::StorageCompareOp::Exists,
                },
                390,
            ),
            Error::<Test>::InvalidConditionalIbeCondition
        );

        // Valid `All([Exists(k1), AtBlock(15)])` submitted in `AutoPoll`.
        let comb_all = crate::ConditionalIbeCondition::Combinator {
            op: crate::CombinatorOp::All,
            leaves: BoundedVec::truncate_from(vec![
                crate::ConditionalLeaf::StorageCompare {
                    key: k1.clone(),
                    op: crate::StorageCompareOp::Exists,
                },
                crate::ConditionalLeaf::AtBlock { block: 15 },
            ]),
        };
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xC4, &inner),
            comb_all,
            20,
        ));
        // Non-submitter cannot cancel.
        assert_noop!(
            MevShield::cancel_conditional_encrypted(RuntimeOrigin::signed(2), 0),
            Error::<Test>::NotConditionalSubmitter
        );
        // Submitter cancels cleanly -> refunds deposit & frees ActiveAutoPollWeight.
        assert_ok!(MevShield::cancel_conditional_encrypted(
            RuntimeOrigin::signed(1),
            0
        ));
        assert_eq!(
            crate::ActiveAutoPollWeight::<Test>::get(),
            frame_support::weights::Weight::zero()
        );
        assert_eq!(Balances::reserved_balance(1), 0);

        // Test `KeeperTriggered` expiry bounty via `expire_conditional`.
        let keeper_before = Balances::free_balance(2);
        assert_ok!(MevShield::submit_conditional_encrypted_with_mode(
            RuntimeOrigin::signed(1),
            test_conditional_ibe_envelope_with_inner(0, 12, key_id, 0xC5, &inner),
            crate::ConditionalIbeCondition::StorageCompare {
                key: k1.clone(),
                op: crate::StorageCompareOp::Exists,
            },
            5, // expires_at = 15
            crate::TriggerMode::KeeperTriggered { keeper_bounty: 250 },
        ));
        System::set_block_number(15);
        assert_noop!(
            MevShield::expire_conditional(RuntimeOrigin::signed(2), 1),
            Error::<Test>::ConditionalNotExpired
        );
        System::set_block_number(16);
        assert_eq!(
            MevShield::triggerable_keeper_conditionals(16),
            (vec![], vec![1])
        );
        assert_ok!(MevShield::expire_conditional(RuntimeOrigin::signed(2), 1));
        assert_eq!(Balances::free_balance(2), keeper_before + 250);
        assert_eq!(Balances::reserved_balance(1), 0);
        assert_eq!(crate::PendingKeeperConditionalCount::<Test>::get(), 0);

        // Test consecutive evaluation error auto-expiry (5 errors -> auto-removed + deposit refunded).
        // Put 3 bytes (wrong length for u64!) at `k2` -> evaluates to `ConditionEvalOutcome::Error`.
        sp_io::storage::set(k2.as_slice(), &[1u8, 2, 3]);
        assert_ok!(MevShield::submit_conditional_encrypted(
            RuntimeOrigin::signed(1),
            test_conditional_ibe_envelope_with_inner(0, 18, key_id, 0xC6, &inner),
            crate::ConditionalIbeCondition::StorageCompare {
                key: k2,
                op: crate::StorageCompareOp::U64 {
                    op: crate::CompareOp::Eq,
                    value: 1,
                },
            },
            20,
        ));
        for block in 18u64..22u64 {
            run_mev_shield_on_initialize_at(block);
            assert!(crate::PendingConditionalIbeQueue::<Test>::contains_key(2));
        }
        // 5th consecutive error at block 22 auto-expires entry 2 and refunds deposit.
        run_mev_shield_on_initialize_at(22);
        assert!(!crate::PendingConditionalIbeQueue::<Test>::contains_key(2));
        assert_eq!(Balances::reserved_balance(1), 0);
        System::assert_has_event(
            crate::Event::<Test>::ConditionalIbeEvalFailed { index: 2 }.into(),
        );

        // Test `AutoPollWeightBudgetExceeded` cap.
        crate::ActiveAutoPollWeight::<Test>::put(frame_support::weights::Weight::from_parts(
            crate::MAX_CONDITIONAL_AUTOPOLL_WEIGHT_PER_BLOCK,
            0,
        ));
        assert_noop!(
            MevShield::submit_conditional_encrypted(
                RuntimeOrigin::signed(1),
                test_conditional_ibe_envelope_with_inner(0, 24, key_id, 0xC7, &inner),
                crate::ConditionalIbeCondition::StorageCompare {
                    key: k1,
                    op: crate::StorageCompareOp::Exists,
                },
                10,
            ),
            Error::<Test>::AutoPollWeightBudgetExceeded
        );
    });
}
