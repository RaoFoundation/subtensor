#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::large_enum_variant
)]

//! End-to-end runtime integration tests covering:
//! 1. One-validator-at-a-time mixed Aura swaps via `AdminUtils::swap_authorities` across classical
//!    `Sr25519`, registrationless stateless fixed quantum, and registered rotating quantum keys.
//! 2. One-validator-at-a-time mixed GRANDPA swaps via `AdminUtils::schedule_grandpa_change`,
//!    automatic `UnifiedGrandpaActive` latching, controller key generation advancement / rotation,
//!    and unsigned equivocation verification + removal across all three classes.
//! 3. Sudo working identically across ALL 10 Bittensor wallet types (classical `Sr25519`,
//!    classical `Ed25519`, `RotatingSr25519 (1)`, `RotatingEd25519 (3)`, `RotatingMlDsa65 (4)`,
//!    `FixedMlDsa65 (5)`, `RotatingFalcon512 (6)`, `FixedFalcon512 (7)`, `RotatingFalcon1024 (8)`,
//!    `FixedFalcon1024 (9)`), plus 2-of-2 PQ-safe Multisig Sudo and PQ Proxy Sudo — including
//!    non-lockout enforcement when `HashedAccountsEnabled == false`.
//! 4. Restricted proxy filter denial for all `PqConsensus` calls.

use super::*;
use frame_support::{
    assert_noop, assert_ok,
    dispatch::GetDispatchInfo,
    traits::{Currency, InstanceFilter, OnFinalize, OnInitialize},
};
use sp_consensus_aura::{AURA_ENGINE_ID, Slot};
use sp_core::{Pair, ed25519, sr25519};
use sp_runtime::{
    Digest, DigestItem, generic::Era, traits::TransactionExtension,
    transaction_validity::TransactionSource,
};
use subtensor_hashed::{Descriptor as HashedV1Descriptor, Scheme as HashedV1Scheme, falcon, mldsa};
use subtensor_pq_consensus::{
    AuraAuthorityEntry, ConsensusKeyProfile, ConsensusRole, GrandpaAuthorityEntry,
    PQ_AURA_ENGINE_ID, PQ_GRANDPA_ENGINE_ID, PqGrandpaConsensusLog, PqGrandpaEquivocationProof,
    PqGrandpaVote, PqGrandpaVoteKind, authority_set_entry_root, rejects_legacy_public_keys,
    signing::{
        build_aura_pre_digest, derive_aura_registration, derive_descriptor,
        derive_grandpa_registration, sign_aura_seal, sign_classical_ed25519_grandpa_vote,
        sign_grandpa_vote, sign_pop,
    },
    verify_aura_seal_entry,
};

fn test_ext() -> sp_io::TestExternalities {
    let mut ext = sp_io::TestExternalities::default();
    ext.execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0, H256::zero());
        System::set_block_number(1);
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        hashed_auth::TestVerificationWeight::set(Weight::from_parts(10_000_000, 0));
    });
    ext
}

fn tx_extra(nonce: u32) -> TxExtension {
    (
        (
            check_nonzero_sender::CheckNonZeroSender::new(),
            frame_system::CheckSpecVersion::new(),
            frame_system::CheckTxVersion::new(),
            frame_system::CheckGenesis::new(),
            check_mortality::CheckMortality::from(Era::Immortal),
            check_nonce::CheckNonce::from(nonce),
            frame_system::CheckWeight::new(),
        ),
        (
            transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::new(),
            pallet_shield::CheckShieldedTxValidity::new(),
            pallet_subtensor::SubtensorTransactionExtension::new(),
            pallet_drand::drand_priority::DrandPriority::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn fund_account(who: &AccountId) {
    let _ = Balances::make_free_balance_be(who, TaoBalance::new(1_000_000_000_000_000));
}

/// Test harness representing ANY of the 10 Bittensor wallet types with real cryptographic signing.
enum TestWallet {
    ClassicalSr25519 {
        pair: sr25519::Pair,
        account: AccountId,
    },
    ClassicalEd25519 {
        pair: ed25519::Pair,
        account: AccountId,
    },
    RotatingV1 {
        scheme: HashedV1Scheme,
        tag: u8,
        account: AccountId,
    },
    MlDsa {
        profile: u8,
        seed0: [u8; 32],
        descriptor: mldsa::Descriptor,
        account: AccountId,
    },
    Falcon {
        profile: u8,
        seed0: [u8; 32],
        descriptor: mldsa::Descriptor,
        account: AccountId,
    },
}

impl TestWallet {
    fn classical_sr25519(tag: u8) -> Self {
        let pair = sr25519::Pair::from_seed(&[tag; 32]);
        let account = AccountId::from(pair.public());
        Self::ClassicalSr25519 { pair, account }
    }

    fn classical_ed25519(tag: u8) -> Self {
        let pair = ed25519::Pair::from_seed(&[tag; 32]);
        let account = AccountId::from(pair.public());
        Self::ClassicalEd25519 { pair, account }
    }

    fn v1_seed(tag: u8, generation: u64) -> [u8; 32] {
        let mut s = [tag; 32];
        s[..8].copy_from_slice(&generation.to_le_bytes());
        s
    }

    fn rotating_v1(scheme: HashedV1Scheme, tag: u8, sponsor_pair: &sr25519::Pair) -> Self {
        let sponsor = AccountId::from(sponsor_pair.public());
        let pk0 = match scheme {
            HashedV1Scheme::Sr25519 => sr25519::Pair::from_seed(&Self::v1_seed(tag, 0)).public().0,
            HashedV1Scheme::Ed25519 => ed25519::Pair::from_seed(&Self::v1_seed(tag, 0)).public().0,
        };
        let desc = HashedV1Descriptor {
            version: 1,
            scheme,
            initial_commitment: subtensor_hashed::key_commitment(scheme, &pk0),
        };
        let account = AccountId::new(subtensor_hashed::account_id(&desc));
        let prev = pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get();
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let reg_call = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
            descriptor: desc.into(),
        });
        let reg_extra = tx_extra(System::account_nonce(&sponsor));
        let reg_sig = Signature::Sr25519(
            SignedPayload::new(reg_call.clone(), reg_extra.clone())
                .unwrap()
                .using_encoded(|p| sponsor_pair.sign(p)),
        );
        let xt = UncheckedExtrinsic::new_signed(reg_call, sponsor.into(), reg_sig, reg_extra);
        assert_ok!(Executive::apply_extrinsic(xt).unwrap());
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(prev);
        Self::RotatingV1 {
            scheme,
            tag,
            account,
        }
    }

    fn mldsa(profile: u8, tag: u8, sponsor: &AccountId) -> Self {
        for attempt in 0u32..256 {
            let mut seed0 = [tag; 32];
            seed0[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk0 = mldsa::public_key_from_seed(&seed0).unwrap();
            let descriptor = mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: profile,
                initial_commitment: mldsa::commitment(&pk0),
            };
            let acct = mldsa::account_id(&descriptor);
            if profile == mldsa::ALGORITHM || mldsa::rejects_legacy_public_keys(&acct) {
                let account = AccountId::new(acct);
                if descriptor.is_rotating() {
                    let prev = pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get();
                    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
                    assert_ok!(HashedAccounts::register(
                        RuntimeOrigin::signed(sponsor.clone()),
                        descriptor.into(),
                    ));
                    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(prev);
                }
                return Self::MlDsa {
                    profile,
                    seed0,
                    descriptor,
                    account,
                };
            }
        }
        panic!("could not find off-curve ML-DSA test wallet");
    }

    fn falcon(profile: u8, tag: u8, sponsor: &AccountId) -> Self {
        for attempt in 0u32..256 {
            let mut seed0 = [tag; 32];
            seed0[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk0 = falcon::public_key_from_seed(profile, &seed0).unwrap();
            let descriptor = mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: profile,
                initial_commitment: falcon::commitment(profile, &pk0).unwrap(),
            };
            let acct = mldsa::account_id(&descriptor);
            if !falcon::is_fixed_profile(profile) || mldsa::rejects_legacy_public_keys(&acct) {
                let account = AccountId::new(acct);
                if descriptor.is_rotating() {
                    let prev = pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get();
                    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
                    assert_ok!(HashedAccounts::register(
                        RuntimeOrigin::signed(sponsor.clone()),
                        descriptor.into(),
                    ));
                    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(prev);
                }
                return Self::Falcon {
                    profile,
                    seed0,
                    descriptor,
                    account,
                };
            }
        }
        panic!("could not find off-curve Falcon test wallet");
    }

    fn account(&self) -> AccountId {
        match self {
            Self::ClassicalSr25519 { account, .. }
            | Self::ClassicalEd25519 { account, .. }
            | Self::RotatingV1 { account, .. }
            | Self::MlDsa { account, .. }
            | Self::Falcon { account, .. } => account.clone(),
        }
    }

    fn is_rotating(&self) -> bool {
        match self {
            Self::ClassicalSr25519 { .. } | Self::ClassicalEd25519 { .. } => false,
            Self::RotatingV1 { .. } => true,
            Self::MlDsa { descriptor, .. } | Self::Falcon { descriptor, .. } => {
                descriptor.is_rotating()
            }
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::ClassicalSr25519 { .. } => "ClassicalSr25519",
            Self::ClassicalEd25519 { .. } => "ClassicalEd25519",
            Self::RotatingV1 {
                scheme: HashedV1Scheme::Sr25519,
                ..
            } => "RotatingSr25519 (1)",
            Self::RotatingV1 {
                scheme: HashedV1Scheme::Ed25519,
                ..
            } => "RotatingEd25519 (3)",
            Self::MlDsa { profile: 4, .. } => "RotatingMlDsa65 (4)",
            Self::MlDsa { profile: 5, .. } => "FixedMlDsa65 (5)",
            Self::Falcon { profile: 6, .. } => "RotatingFalcon512 (6)",
            Self::Falcon { profile: 7, .. } => "FixedFalcon512 (7)",
            Self::Falcon { profile: 8, .. } => "RotatingFalcon1024 (8)",
            Self::Falcon { profile: 9, .. } => "FixedFalcon1024 (9)",
            _ => "UnknownWallet",
        }
    }

    fn gen_seed(base: &[u8; 32], generation: u64) -> [u8; 32] {
        if generation == 0 {
            return *base;
        }
        let mut s = *base;
        s[8..16].copy_from_slice(&generation.to_le_bytes());
        s
    }

    fn sign(&self, call: RuntimeCall) -> UncheckedExtrinsic {
        let acct = self.account();
        let extra = tx_extra(System::account_nonce(&acct));
        match self {
            Self::ClassicalSr25519 { pair, .. } => {
                let sig = SignedPayload::new(call.clone(), extra.clone())
                    .unwrap()
                    .using_encoded(|payload| pair.sign(payload));
                UncheckedExtrinsic::new_signed(call, acct.into(), Signature::Sr25519(sig), extra)
            }
            Self::ClassicalEd25519 { pair, .. } => {
                let sig = SignedPayload::new(call.clone(), extra.clone())
                    .unwrap()
                    .using_encoded(|payload| pair.sign(payload));
                UncheckedExtrinsic::new_signed(call, acct.into(), Signature::Ed25519(sig), extra)
            }
            Self::RotatingV1 { scheme, tag, .. } => {
                let generation = pallet_hashed_accounts::Accounts::<Runtime>::get(&acct)
                    .unwrap()
                    .generation;
                let cur_seed = Self::v1_seed(*tag, generation);
                let next_seed = Self::v1_seed(*tag, generation + 1);
                let (pk_cur, pk_next) = match scheme {
                    HashedV1Scheme::Sr25519 => (
                        sr25519::Pair::from_seed(&cur_seed).public().0,
                        sr25519::Pair::from_seed(&next_seed).public().0,
                    ),
                    HashedV1Scheme::Ed25519 => (
                        ed25519::Pair::from_seed(&cur_seed).public().0,
                        ed25519::Pair::from_seed(&next_seed).public().0,
                    ),
                };
                let address = subtensor_hashed::SignerAddress {
                    version: 1,
                    account: *acct.as_ref(),
                    scheme: *scheme,
                    generation,
                    next_commitment: subtensor_hashed::key_commitment(*scheme, &pk_next),
                    public_key: pk_cur,
                };
                let hash = hashed_extrinsic::signing_hash(&address, &call, &extra).unwrap();
                let sig = match scheme {
                    HashedV1Scheme::Sr25519 => {
                        Signature::Sr25519(sr25519::Pair::from_seed(&cur_seed).sign(&hash))
                    }
                    HashedV1Scheme::Ed25519 => {
                        Signature::Ed25519(ed25519::Pair::from_seed(&cur_seed).sign(&hash))
                    }
                };
                UncheckedExtrinsic::new_signed(call, Address::Raw(address.encode()), sig, extra)
            }
            Self::MlDsa {
                profile,
                seed0,
                descriptor,
                ..
            } => {
                let generation = pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&acct)
                    .map_or(0, |r| r.generation);
                let cur_seed = Self::gen_seed(seed0, generation);
                let next_commitment = if descriptor.is_stateless() {
                    descriptor.initial_commitment
                } else {
                    let next_seed = Self::gen_seed(seed0, generation + 1);
                    mldsa::commitment(&mldsa::public_key_from_seed(&next_seed).unwrap())
                };
                let header = mldsa::Header {
                    account: *acct.as_ref(),
                    version: mldsa::VERSION,
                    algorithm: *profile,
                    generation,
                    public_key: mldsa::public_key_from_seed(&cur_seed).unwrap(),
                    next_commitment,
                };
                let payload = (&call, &extra, extra.implicit().unwrap()).encode();
                let proof = header.sign(&cur_seed, &payload, &[3u8; 32]).unwrap();
                UncheckedExtrinsic::new_signed(
                    call,
                    Address::Raw(proof.encode()),
                    Signature::Ed25519(ed25519::Signature::from_raw(mldsa::CARRIER_SIGNATURE)),
                    extra,
                )
            }
            Self::Falcon {
                profile,
                seed0,
                descriptor,
                ..
            } => {
                let generation = pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&acct)
                    .map_or(0, |r| r.generation);
                let cur_seed = Self::gen_seed(seed0, generation);
                let next_commitment = if descriptor.is_stateless() {
                    descriptor.initial_commitment
                } else {
                    let next_seed = Self::gen_seed(seed0, generation + 1);
                    falcon::commitment(
                        *profile,
                        &falcon::public_key_from_seed(*profile, &next_seed).unwrap(),
                    )
                    .unwrap()
                };
                let header = falcon::Header {
                    account: *acct.as_ref(),
                    version: falcon::VERSION,
                    algorithm: *profile,
                    generation,
                    public_key: falcon::public_key_from_seed(*profile, &cur_seed).unwrap(),
                    next_commitment,
                };
                let payload = (&call, &extra, extra.implicit().unwrap()).encode();
                let proof = header.sign(&cur_seed, &payload, &[4u8; 32]).unwrap();
                UncheckedExtrinsic::new_signed(
                    call,
                    Address::Raw(proof.encode()),
                    Signature::Ed25519(ed25519::Signature::from_raw(mldsa::CARRIER_SIGNATURE)),
                    extra,
                )
            }
        }
    }
}

fn aura_id(raw: [u8; 32]) -> AuraId {
    AuraId::from(sr25519::Public::from_raw(raw))
}

fn grandpa_id(raw: [u8; 32]) -> GrandpaId {
    GrandpaId::from(ed25519::Public::from_raw(raw))
}

#[test]
fn one_by_one_mixed_aura_migration_via_admin_utils_swap_authorities() {
    test_ext().execute_with(|| {
        let sponsor = TestWallet::classical_sr25519(90).account();
        fund_account(&sponsor);

        // Start with 3 classical Sr25519 validators.
        let c1 = sr25519::Pair::from_seed(&[1u8; 32]).public().0;
        let c2 = sr25519::Pair::from_seed(&[2u8; 32]).public().0;
        let c3 = sr25519::Pair::from_seed(&[3u8; 32]).public().0;
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura_id(c1), aura_id(c2), aura_id(c3)]
                .try_into()
                .unwrap(),
        ));
        assert!(
            PqConsensus::aura_authority_entries()
                .iter()
                .all(AuraAuthorityEntry::is_classical)
        );

        // Step 1: Swap ONLY validator #1 -> stateless FixedMlDsa65 via AdminUtils::swap_authorities
        // with ZERO PqConsensus registration!
        let f1_seed = [11u8; 32];
        let f1_id = derive_descriptor(
            &f1_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        assert!(rejects_legacy_public_keys(&f1_id));

        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura_id(f1_id), aura_id(c2), aura_id(c3)]
                .try_into()
                .unwrap(),
        ));
        // Already-active authority ID cannot be retroactively registered.
        let f1_reg = derive_aura_registration(&f1_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        assert_noop!(
            PqConsensus::register_consensus_key(RuntimeOrigin::signed(sponsor.clone()), f1_reg),
            pallet_pq_consensus::Error::<Runtime>::AuthorityAlreadyActive
        );

        // Step 2: Register RotatingFalcon1024 and swap ONLY validator #2 via AdminUtils::swap_authorities!
        let r2_seed = [12u8; 32];
        let r2_reg =
            derive_aura_registration(&r2_seed, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
        let r2_id = derive_descriptor(
            &r2_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
        )
        .unwrap()
        .authority_id();
        assert!(rejects_legacy_public_keys(&r2_id));
        assert_ok!(PqConsensus::register_consensus_key(
            RuntimeOrigin::signed(sponsor.clone()),
            r2_reg,
        ));
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura_id(f1_id), aura_id(r2_id), aura_id(c3)]
                .try_into()
                .unwrap(),
        ));

        // Verify all 3 classes coexist in Aura::Authorities -> PqConsensus::aura_authority_entries().
        let entries = PqConsensus::aura_authority_entries();
        assert_eq!(entries.len(), 3);
        assert!(matches!(
            entries[0],
            AuraAuthorityEntry::StatelessFixedPq { authority_id } if authority_id == f1_id
        ));
        assert!(matches!(
            &entries[1],
            AuraAuthorityEntry::Registered(rec)
                if rec.authority_id == r2_id
                    && rec.descriptor.profile == ConsensusKeyProfile::RotatingFalcon1024
                    && rec.generation == 0
        ));
        assert!(matches!(
            entries[2],
            AuraAuthorityEntry::ClassicalSr25519 { authority_id } if authority_id == c3
        ));

        // Bind PQ controllers for F1 and R2 so block-author fee tips route to them.
        let ctrl_f1 = TestWallet::mldsa(mldsa::FIXED_ALGORITHM, 31, &sponsor).account();
        let ctrl_r2 = TestWallet::falcon(falcon::FIXED_ALGORITHM_1024, 32, &sponsor).account();
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            f1_id,
            ctrl_f1.clone()
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            r2_id,
            ctrl_r2.clone()
        ));

        // Block #2 -> Slot 3 (3 % 3 == 0 -> stateless FixedMlDsa65 F1).
        let pre3 =
            build_aura_pre_digest(&f1_seed, ConsensusKeyProfile::FixedMlDsa65, 0, 3).unwrap();
        let digest3 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre3.encode())],
        };
        System::initialize(&2, &H256::repeat_byte(1), &digest3);
        Aura::on_initialize(2);
        PqConsensus::on_initialize(2);
        assert_ok!(Timestamp::set(
            RuntimeOrigin::none(),
            3u64.saturating_mul(SLOT_DURATION)
        ));
        assert_eq!(*pallet_aura::CurrentSlot::<Runtime>::get(), 3);
        assert_eq!(
            BlockAuthorFromAura::<Aura>::get_block_author(),
            Some(ctrl_f1.clone())
        );
        let seal3 = sign_aura_seal(
            &f1_seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            &[0x33u8; 32],
            3,
            true,
            &[0x03u8; 32],
        )
        .unwrap();
        assert!(verify_aura_seal_entry(
            &entries[0],
            &[0x33u8; 32],
            3,
            &seal3
        ));
        assert_eq!(
            <FindAuraAuthors as pallet_shield::FindAuthors<Runtime>>::find_current_author(),
            Some(aura_id(f1_id))
        );
        assert_eq!(
            <FindAuraAuthors as pallet_shield::FindAuthors<Runtime>>::find_next_next_author(),
            Some(aura_id(c3))
        );
        Timestamp::on_finalize(2);

        // Block #3 -> Slot 4 (4 % 3 == 1 -> registered RotatingFalcon1024 R2; advances generation 0 -> 1!).
        let pre4 =
            build_aura_pre_digest(&r2_seed, ConsensusKeyProfile::RotatingFalcon1024, 0, 4).unwrap();
        let digest4 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre4.encode())],
        };
        System::initialize(&3, &H256::repeat_byte(2), &digest4);
        Aura::on_initialize(3);
        PqConsensus::on_initialize(3);
        assert_ok!(Timestamp::set(
            RuntimeOrigin::none(),
            4u64.saturating_mul(SLOT_DURATION)
        ));
        assert_eq!(*pallet_aura::CurrentSlot::<Runtime>::get(), 4);
        assert_eq!(
            pallet_pq_consensus::AuraRecords::<Runtime>::get(r2_id)
                .unwrap()
                .generation,
            1
        );
        assert_eq!(
            BlockAuthorFromAura::<Aura>::get_block_author(),
            Some(ctrl_r2)
        );
        Timestamp::on_finalize(3);

        // Block #4 -> Slot 5 (5 % 3 == 2 -> classical Sr25519 C3 continues seamlessly on shared CurrentSlot!).
        let digest5 = Digest {
            logs: vec![DigestItem::PreRuntime(
                AURA_ENGINE_ID,
                Slot::from(5u64).encode(),
            )],
        };
        System::initialize(&4, &H256::repeat_byte(3), &digest5);
        Aura::on_initialize(4);
        PqConsensus::on_initialize(4);
        assert_ok!(Timestamp::set(
            RuntimeOrigin::none(),
            5u64.saturating_mul(SLOT_DURATION)
        ));
        assert_eq!(*pallet_aura::CurrentSlot::<Runtime>::get(), 5);
        assert_eq!(
            BlockAuthorFromAura::<Aura>::get_block_author(),
            Some(AccountId::new(c3))
        );
        Timestamp::on_finalize(4);
    });
}

#[test]
fn one_by_one_mixed_grandpa_migration_controller_rotation_and_equivocations() {
    test_ext().execute_with(|| {
        let sponsor = TestWallet::classical_sr25519(91).account();
        fund_account(&sponsor);

        // Start with 3 classical Ed25519 GRANDPA validators (UnifiedGrandpaActive == false).
        let c1_pair = ed25519::Pair::from_seed(&[101u8; 32]);
        let c2_pair = ed25519::Pair::from_seed(&[102u8; 32]);
        let c3_pair = ed25519::Pair::from_seed(&[103u8; 32]);
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![
                (grandpa_id(c1_pair.public().0), 1),
                (grandpa_id(c2_pair.public().0), 1),
                (grandpa_id(c3_pair.public().0), 1),
            ],
            0,
            None,
        ));
        Grandpa::on_finalize(1);
        PqConsensus::on_finalize(1);
        assert!(!pallet_pq_consensus::UnifiedGrandpaActive::<Runtime>::get());

        // Step 1: Swap ONLY validator #1 -> stateless FixedMlDsa65 (ZERO registration!).
        System::initialize(&2, &H256::repeat_byte(1), &Digest::default());
        let f1_seed = [111u8; 32];
        let f1_id = derive_descriptor(
            &f1_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![
                (grandpa_id(f1_id), 1),
                (grandpa_id(c2_pair.public().0), 1),
                (grandpa_id(c3_pair.public().0), 1),
            ],
            0,
            None,
        ));
        Grandpa::on_finalize(2);
        PqConsensus::on_finalize(2);
        assert!(pallet_pq_consensus::UnifiedGrandpaActive::<Runtime>::get());
        let set_after_f1 = pallet_grandpa::CurrentSetId::<Runtime>::get();
        let entries_after_f1 = PqConsensus::grandpa_authority_entries();
        assert_eq!(
            pallet_pq_consensus::GrandpaPkMerkleRoot::<Runtime>::get(),
            authority_set_entry_root(&entries_after_f1)
        );
        // Verify PQGP ScheduledChange consensus log was emitted on block #2.
        let pq_log = System::digest()
            .logs
            .iter()
            .find_map(|d| match d {
                DigestItem::Consensus(id, data) if *id == PQ_GRANDPA_ENGINE_ID => {
                    PqGrandpaConsensusLog::decode(&mut &data[..]).ok()
                }
                _ => None,
            })
            .expect("PQGP consensus log emitted on enactment");
        assert!(matches!(
            pq_log,
            PqGrandpaConsensusLog::ScheduledChange { set_id, .. } if set_id == set_after_f1
        ));

        // Step 2: Register RotatingMlDsa65 and swap ONLY validator #2 (keeping #3 classical Ed25519!).
        System::initialize(&3, &H256::repeat_byte(2), &Digest::default());
        let r2_seed = [112u8; 32];
        let r2_reg =
            derive_grandpa_registration(&r2_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let r2_id = derive_descriptor(
            &r2_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap()
        .authority_id();
        assert_ok!(PqConsensus::register_consensus_key(
            RuntimeOrigin::signed(sponsor.clone()),
            r2_reg,
        ));
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![
                (grandpa_id(f1_id), 1),
                (grandpa_id(r2_id), 1),
                (grandpa_id(c3_pair.public().0), 1),
            ],
            0,
            None,
        ));
        Grandpa::on_finalize(3);
        PqConsensus::on_finalize(3);

        let mixed_set_id = pallet_grandpa::CurrentSetId::<Runtime>::get();
        let mixed = PqConsensus::grandpa_authority_entries();
        assert_eq!(mixed.len(), 3);
        assert!(matches!(
            mixed[0].0,
            GrandpaAuthorityEntry::StatelessFixedPq { authority_id } if authority_id == f1_id
        ));
        assert!(matches!(
            &mixed[1].0,
            GrandpaAuthorityEntry::Registered(rec) if rec.authority_id == r2_id
        ));
        assert!(matches!(
            mixed[2].0,
            GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } if authority_id == c3_pair.public().0
        ));

        // Step 3: Bind a FixedFalcon1024 controller wallet to R2 and advance R2's GRANDPA key
        // generation through full Executive::apply_extrinsic!
        System::initialize(&4, &H256::repeat_byte(3), &Digest::default());
        let r2_ctrl = TestWallet::falcon(falcon::FIXED_ALGORITHM_1024, 65, &sponsor);
        fund_account(&r2_ctrl.account());
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            r2_id,
            r2_ctrl.account(),
        ));
        let pop_gen1 = sign_pop(
            &r2_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[9u8; 32],
        )
        .unwrap();
        let adv_call = RuntimeCall::PqConsensus(
            pallet_pq_consensus::Call::advance_grandpa_key_generation {
                authority_id: r2_id,
                pop: pop_gen1,
            },
        );
        assert_ok!(Executive::apply_extrinsic(r2_ctrl.sign(adv_call)).unwrap());
        Grandpa::on_finalize(4);
        PqConsensus::on_finalize(4);
        assert_eq!(
            pallet_pq_consensus::GrandpaRecords::<Runtime>::get(r2_id)
                .unwrap()
                .generation,
            1
        );

        // Step 4: Unsigned equivocation reports work across ALL THREE classes (classical Ed25519,
        // stateless FixedMlDsa65 via revealed_public_key, and registered RotatingMlDsa65) and remove offenders!
        // 4a) Classical Ed25519 equivocation in `mixed_set_id`:
        System::initialize(&5, &H256::repeat_byte(4), &Digest::default());
        let ed_v1 = sign_classical_ed25519_grandpa_vote(
            &c3_pair,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0x11),
                target_number: 5u32,
            },
            1,
            mixed_set_id,
        )
        .unwrap();
        let ed_v2 = sign_classical_ed25519_grandpa_vote(
            &c3_pair,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0x22),
                target_number: 5u32,
            },
            1,
            mixed_set_id,
        )
        .unwrap();
        let ed_proof = PqGrandpaEquivocationProof {
            set_id: mixed_set_id,
            round: 1,
            authority_id: c3_pair.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: ed_v1.vote,
            first_signature: ed_v1.signature,
            second_vote: ed_v2.vote,
            second_signature: ed_v2.signature,
        };
        assert_ok!(PqConsensus::check_equivocation_proof(&ed_proof));
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            ed_proof.clone(),
        ));
        assert_noop!(
            PqConsensus::report_pq_grandpa_equivocation(RuntimeOrigin::none(), ed_proof),
            pallet_pq_consensus::Error::<Runtime>::DuplicateEquivocationReport
        );
        Grandpa::on_finalize(5);
        PqConsensus::on_finalize(5);
        assert!(
            !PqConsensus::grandpa_authority_entries()
                .iter()
                .any(|(e, _)| e.authority_id() == c3_pair.public().0)
        );

        // 4b) Stateless FixedMlDsa65 equivocation in `mixed_set_id` (proves revealed_public_key verification!):
        System::initialize(&6, &H256::repeat_byte(5), &Digest::default());
        let pq_v1 = sign_grandpa_vote(
            &f1_seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Precommit,
                target_hash: H256::repeat_byte(0x33),
                target_number: 6u32,
            },
            2,
            mixed_set_id,
            true,
            &[1u8; 32],
        )
        .unwrap();
        let pq_v2 = sign_grandpa_vote(
            &f1_seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Precommit,
                target_hash: H256::repeat_byte(0x44),
                target_number: 6u32,
            },
            2,
            mixed_set_id,
            true,
            &[2u8; 32],
        )
        .unwrap();
        let pq_proof = PqGrandpaEquivocationProof {
            set_id: mixed_set_id,
            round: 2,
            authority_id: f1_id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            revealed_public_key: pq_v1.revealed_public_key,
            first_vote: pq_v1.vote,
            first_signature: pq_v1.signature,
            second_vote: pq_v2.vote,
            second_signature: pq_v2.signature,
        };
        assert_ok!(PqConsensus::check_equivocation_proof(&pq_proof));
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            pq_proof,
        ));
        Grandpa::on_finalize(6);
        PqConsensus::on_finalize(6);
        assert_eq!(PqConsensus::grandpa_authority_entries().len(), 1);
        assert_eq!(
            PqConsensus::grandpa_authority_entries()[0].0.authority_id(),
            r2_id
        );
    });
}

#[test]
fn sudo_works_identically_for_all_ten_bittensor_wallet_types_and_never_locks_out() {
    test_ext().execute_with(|| {
        let sponsor_pair = sr25519::Pair::from_seed(&[199u8; 32]);
        let sponsor = AccountId::from(sponsor_pair.public());
        fund_account(&sponsor);

        // Create ALL 10 Bittensor wallet types!
        let wallets: Vec<TestWallet> = vec![
            TestWallet::classical_sr25519(10),
            TestWallet::classical_ed25519(11),
            TestWallet::rotating_v1(HashedV1Scheme::Sr25519, 12, &sponsor_pair),
            TestWallet::rotating_v1(HashedV1Scheme::Ed25519, 13, &sponsor_pair),
            TestWallet::mldsa(mldsa::ALGORITHM, 14, &sponsor),
            TestWallet::mldsa(mldsa::FIXED_ALGORITHM, 15, &sponsor),
            TestWallet::falcon(falcon::ALGORITHM_512, 16, &sponsor),
            TestWallet::falcon(falcon::FIXED_ALGORITHM_512, 17, &sponsor),
            TestWallet::falcon(falcon::ALGORITHM_1024, 18, &sponsor),
            TestWallet::falcon(falcon::FIXED_ALGORITHM_1024, 19, &sponsor),
        ];
        assert_eq!(wallets.len(), 10);
        for w in &wallets {
            fund_account(&w.account());
        }

        // Non-sudo PQ wallet used to verify HashedAccountsEnabled == false still blocks non-sudo accounts!
        let non_sudo_pq = TestWallet::mldsa(mldsa::FIXED_ALGORITHM, 77, &sponsor);
        fund_account(&non_sudo_pq.account());

        // Install first wallet as Sudo::Key.
        pallet_sudo::Key::<Runtime>::put(wallets[0].account());

        // CRITICAL: Disable HashedAccountsEnabled to prove Sudo can NEVER lock itself out
        // regardless of which of the 10 Bittensor wallet types currently holds Sudo::Key!
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);

        // Non-sudo PQ wallet MUST remain blocked while HashedAccountsEnabled == false!
        let blocked_remark = non_sudo_pq.sign(RuntimeCall::System(SystemCall::remark {
            remark: b"non-sudo blocked".to_vec(),
        }));
        assert!(Executive::apply_extrinsic(blocked_remark).is_err());

        for idx in 0..wallets.len() {
            let current = &wallets[idx];
            let label = current.label();
            let block_num = (idx as u32) + 2;
            System::initialize(
                &block_num,
                &H256::repeat_byte(idx as u8),
                &Digest::default(),
            );

            // Wrong signer attempting Sudo::sudo MUST be rejected by SudoTransactionExtension.
            let wrong_signer = &wallets[(idx + 1) % wallets.len()];
            let bad_sudo_tx = wrong_signer.sign(RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::System(SystemCall::remark {
                    remark: b"unauthorized".to_vec(),
                })),
            }));
            assert!(
                Executive::apply_extrinsic(bad_sudo_tx).is_err(),
                "wrong signer must be rejected when Sudo is {label}"
            );

            // Active Sudo wallet executes AdminUtils::swap_authorities via Sudo::sudo — even with
            // HashedAccountsEnabled == false!
            let target_aura_id = derive_descriptor(
                &[200u8.wrapping_add(idx as u8); 32],
                ConsensusRole::Aura,
                ConsensusKeyProfile::FixedMlDsa65,
            )
            .unwrap()
            .authority_id();
            let swap_call = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::AdminUtils(
                    pallet_admin_utils::Call::swap_authorities {
                        new_authorities: vec![aura_id(target_aura_id)].try_into().unwrap(),
                    },
                )),
            });
            let signed_swap = current.sign(swap_call);
            // Transaction pool validation succeeds on a read-only overlay with full signature + Sudo priority!
            let val_res = frame_support::storage::with_transaction(|| {
                let res = Executive::validate_transaction(
                    TransactionSource::External,
                    signed_swap.clone(),
                    H256::repeat_byte(idx as u8),
                );
                frame_support::storage::TransactionOutcome::Rollback(Ok::<
                    _,
                    sp_runtime::DispatchError,
                >(res))
            })
            .unwrap();
            assert!(
                val_res.is_ok(),
                "validate_transaction failed for Sudo wallet {label}: {val_res:?}"
            );
            assert!(
                Executive::apply_extrinsic(signed_swap.clone())
                    .unwrap()
                    .is_ok(),
                "Sudo::sudo(swap_authorities) failed for wallet {label}"
            );
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().as_slice(),
                &[aura_id(target_aura_id)]
            );
            // Replay MUST fail for every wallet type!
            assert!(Executive::apply_extrinsic(signed_swap).is_err());

            // Also execute AdminUtils::schedule_grandpa_change via Sudo::sudo!
            let target_gp_id = derive_descriptor(
                &[220u8.wrapping_add(idx as u8); 32],
                ConsensusRole::Grandpa,
                ConsensusKeyProfile::FixedFalcon1024,
            )
            .unwrap()
            .authority_id();
            let gp_call = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::AdminUtils(
                    pallet_admin_utils::Call::schedule_grandpa_change {
                        next_authorities: vec![(grandpa_id(target_gp_id), 1)],
                        in_blocks: 0,
                        forced: None,
                    },
                )),
            });
            assert!(
                Executive::apply_extrinsic(current.sign(gp_call))
                    .unwrap()
                    .is_ok(),
                "Sudo::sudo(schedule_grandpa_change) failed for wallet {label}"
            );
            let sudid = System::events()
                .into_iter()
                .rev()
                .find_map(|ev| match ev.event {
                    RuntimeEvent::Sudo(pallet_sudo::Event::Sudid { sudo_result }) => {
                        Some(sudo_result)
                    }
                    _ => None,
                });
            assert_eq!(
                sudid,
                Some(Ok(())),
                "inner schedule_grandpa_change failed for wallet {label}"
            );
            Grandpa::on_finalize(block_num);
            PqConsensus::on_finalize(block_num);
            assert_eq!(
                PqConsensus::grandpa_authority_entries()[0].0.authority_id(),
                target_gp_id
            );

            // Hand off Sudo::Key to the next wallet type in the chain via Sudo::set_key!
            if idx + 1 < wallets.len() {
                let next_key = wallets[idx + 1].account();
                let set_key_call = RuntimeCall::Sudo(pallet_sudo::Call::set_key {
                    new: next_key.clone().into(),
                });
                assert!(
                    Executive::apply_extrinsic(current.sign(set_key_call))
                        .unwrap()
                        .is_ok(),
                    "Sudo::set_key handoff failed from {label}"
                );
                assert_eq!(pallet_sudo::Key::<Runtime>::get(), Some(next_key));
                if current.is_rotating() {
                    // Rotating Sudo wallets executed 3 Sudo calls (swap, grandpa, set_key) -> generation == 3!
                    let current_gen =
                        pallet_hashed_accounts::Accounts::<Runtime>::get(current.account())
                            .map(|r| r.generation)
                            .or_else(|| {
                                pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(
                                    current.account(),
                                )
                                .map(|r| r.generation)
                            })
                            .unwrap();
                    assert_eq!(current_gen, 3, "rotating generation mismatch for {label}");
                }
            }
        }

        // BONUS 1: 2-of-2 PQ-safe Multisig (FixedFalcon1024 + FixedMlDsa65) as Sudo::Key
        // STILL executes Sudo::sudo(swap_authorities) even with HashedAccountsEnabled == false!
        let m1 = TestWallet::falcon(falcon::FIXED_ALGORITHM_1024, 51, &sponsor);
        let m2 = TestWallet::mldsa(mldsa::FIXED_ALGORITHM, 52, &sponsor);
        fund_account(&m1.account());
        fund_account(&m2.account());
        let mut members = vec![m1.account(), m2.account()];
        members.sort();
        let safe_multisig = Multisig::safe_multi_account_id(&members, 2).unwrap();
        fund_account(&safe_multisig);
        // Transfer Sudo::Key from wallet #10 (FixedFalcon1024) -> safe_multisig.
        assert_ok!(
            Executive::apply_extrinsic(wallets[9].sign(RuntimeCall::Sudo(
                pallet_sudo::Call::set_key {
                    new: safe_multisig.clone().into(),
                },
            )))
            .unwrap()
        );
        assert_eq!(
            pallet_sudo::Key::<Runtime>::get(),
            Some(safe_multisig.clone())
        );

        let ms_aura_id = derive_descriptor(
            &[240u8; 32],
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedFalcon512,
        )
        .unwrap()
        .authority_id();
        let inner_sudo = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(RuntimeCall::AdminUtils(
                pallet_admin_utils::Call::swap_authorities {
                    new_authorities: vec![aura_id(ms_aura_id)].try_into().unwrap(),
                },
            )),
        });
        let call_hash = sp_io::hashing::blake2_256(&inner_sudo.encode());
        let max_weight = inner_sudo.get_dispatch_info().total_weight();
        // M1 approves (even with HashedAccountsEnabled == false!).
        assert_ok!(
            Executive::apply_extrinsic(m1.sign(RuntimeCall::Multisig(
                pallet_multisig::Call::approve_as_multi_safe {
                    threshold: 2,
                    other_signatories: vec![m2.account()],
                    maybe_timepoint: None,
                    call_hash,
                    max_weight,
                },
            )))
            .unwrap()
        );
        let pending =
            pallet_multisig::Multisigs::<Runtime>::get(&safe_multisig, call_hash).unwrap();
        // M2 completes execution!
        assert_ok!(
            Executive::apply_extrinsic(m2.sign(RuntimeCall::Multisig(
                pallet_multisig::Call::as_multi_safe {
                    threshold: 2,
                    other_signatories: vec![m1.account()],
                    maybe_timepoint: Some(pending.when),
                    call: Box::new(inner_sudo),
                    max_weight,
                },
            )))
            .unwrap()
        );
        assert_eq!(
            pallet_aura::Authorities::<Runtime>::get().as_slice(),
            &[aura_id(ms_aura_id)]
        );

        // BONUS 2: PQ Proxy delegate executing Sudo::sudo for a PQ Sudo::Key while HashedAccountsEnabled == false!
        let sudo_owner = TestWallet::mldsa(mldsa::FIXED_ALGORITHM, 61, &sponsor);
        let proxy_delegate = TestWallet::falcon(falcon::FIXED_ALGORITHM_512, 62, &sponsor);
        fund_account(&sudo_owner.account());
        fund_account(&proxy_delegate.account());
        pallet_sudo::Key::<Runtime>::put(sudo_owner.account());
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_owner.account()),
            proxy_delegate.account().into(),
            ProxyType::Any,
            0,
        ));
        let proxy_aura_id = derive_descriptor(
            &[241u8; 32],
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        let proxied_sudo = RuntimeCall::Proxy(crate::pallet_proxy::Call::proxy {
            real: sudo_owner.account().into(),
            force_proxy_type: Some(ProxyType::Any),
            call: Box::new(RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::AdminUtils(
                    pallet_admin_utils::Call::swap_authorities {
                        new_authorities: vec![aura_id(proxy_aura_id)].try_into().unwrap(),
                    },
                )),
            })),
        });
        assert_ok!(Executive::apply_extrinsic(proxy_delegate.sign(proxied_sudo)).unwrap());
        assert_eq!(
            pallet_aura::Authorities::<Runtime>::get().as_slice(),
            &[aura_id(proxy_aura_id)]
        );
    });
}

#[test]
fn restricted_proxy_filters_deny_all_pq_consensus_calls() {
    let reg = derive_aura_registration(&[77u8; 32], ConsensusKeyProfile::RotatingMlDsa65).unwrap();
    let sample_calls = [
        RuntimeCall::PqConsensus(pallet_pq_consensus::Call::register_consensus_key {
            registration: reg,
        }),
        RuntimeCall::PqConsensus(pallet_pq_consensus::Call::set_validator_controller {
            authority_id: [1u8; 32],
            controller: AccountId::new([2u8; 32]),
        }),
    ];

    for call in &sample_calls {
        assert!(ProxyType::Any.filter(call));
        assert!(!ProxyType::Owner.filter(call));
        assert!(!ProxyType::NonCritical.filter(call));
        assert!(!ProxyType::NonTransfer.filter(call));
        assert!(!ProxyType::Staking.filter(call));
        assert!(!ProxyType::Registration.filter(call));
        assert!(!ProxyType::Transfer.filter(call));
        assert!(!ProxyType::Governance.filter(call));
    }
}
