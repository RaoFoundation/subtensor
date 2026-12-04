#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::large_enum_variant
)]

//! End-to-end runtime integration tests covering:
//! 1. One-validator-at-a-time mixed Aura swaps via `AdminUtils::swap_authorities` across classical
//!    `Sr25519`, stateless fixed quantum, and zero-registration auto-registering rotating quantum keys.
//! 2. One-validator-at-a-time mixed GRANDPA swaps via `AdminUtils::schedule_grandpa_change`,
//!    automatic `UnifiedGrandpaActive` latching, zero-registration gen-0 voting + bootstrap generation
//!    advancement (`gen 0 -> 1 -> 2`), and unsigned equivocation verification + removal across all classes.
//! 3. Sudo working identically across ALL 10 Bittensor wallet types (classical `Sr25519`,
//!    classical `Ed25519`, `RotatingSr25519 (1)`, `RotatingEd25519 (3)`, `RotatingMlDsa65 (4)`,
//!    `FixedMlDsa65 (5)`, `RotatingFalcon512 (6)`, `FixedFalcon512 (7)`, `RotatingFalcon1024 (8)`,
//!    `FixedFalcon1024 (9)`), plus 2-of-2 PQ-safe Multisig Sudo and PQ Proxy Sudo — including
//!    non-lockout enforcement when `HashedAccountsEnabled == false`.
//! 4. Off-curve zero-registration auto-registration for ALL 5 rotating user and Sudo account
//!    profiles (including Sudo non-lockout with `HashedAccountsEnabled == false` and rejection of
//!    unregistered on-curve rotating accounts).
//! 5. Restricted proxy filter denial for all `PqConsensus` calls.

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
    PqGrandpaVote, PqGrandpaVoteKind, authority_set_entry_root, descriptor_account_id,
    rejects_legacy_public_keys,
    signing::{
        build_aura_pre_digest, derive_descriptor, dev_off_curve_master_seed, sign_aura_seal,
        sign_classical_ed25519_grandpa_vote, sign_grandpa_vote, sign_pop,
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
        seed0: [u8; 32],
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

    fn rotating_v1(scheme: HashedV1Scheme, tag: u8, sponsor_pair: &sr25519::Pair) -> Self {
        let sponsor = AccountId::from(sponsor_pair.public());
        let seed0 = [tag; 32];
        let pk0 = match scheme {
            HashedV1Scheme::Sr25519 => sr25519::Pair::from_seed(&seed0).public().0,
            HashedV1Scheme::Ed25519 => ed25519::Pair::from_seed(&seed0).public().0,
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
            seed0,
            account,
        }
    }

    /// Derive a zero-registration rotating V1 wallet (`off_curve = true` for auto-registration,
    /// `off_curve = false` for testing rejection of unregistered on-curve rotating accounts).
    fn rotating_v1_unregistered(scheme: HashedV1Scheme, tag: u8, off_curve: bool) -> Self {
        for attempt in 0u32..512 {
            let mut seed0 = [tag; 32];
            seed0[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk0 = match scheme {
                HashedV1Scheme::Sr25519 => sr25519::Pair::from_seed(&seed0).public().0,
                HashedV1Scheme::Ed25519 => ed25519::Pair::from_seed(&seed0).public().0,
            };
            let desc = HashedV1Descriptor {
                version: 1,
                scheme,
                initial_commitment: subtensor_hashed::key_commitment(scheme, &pk0),
            };
            let raw = subtensor_hashed::account_id(&desc);
            if mldsa::rejects_legacy_public_keys(&raw) == off_curve {
                return Self::RotatingV1 {
                    scheme,
                    seed0,
                    account: AccountId::new(raw),
                };
            }
        }
        panic!("could not find matching V1 rotating wallet");
    }

    /// Derive a zero-registration rotating ML-DSA-65 wallet (`off_curve = true` or `false`).
    fn mldsa_rotating_unregistered(tag: u8, off_curve: bool) -> Self {
        for attempt in 0u32..512 {
            let mut seed0 = [tag; 32];
            seed0[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk0 = mldsa::public_key_from_seed(&seed0).unwrap();
            let descriptor = mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: mldsa::ALGORITHM,
                initial_commitment: mldsa::commitment(&pk0),
            };
            let raw = mldsa::account_id(&descriptor);
            if mldsa::rejects_legacy_public_keys(&raw) == off_curve {
                return Self::MlDsa {
                    profile: mldsa::ALGORITHM,
                    seed0,
                    descriptor,
                    account: AccountId::new(raw),
                };
            }
        }
        panic!("could not find matching rotating ML-DSA wallet");
    }

    /// Derive a zero-registration rotating Falcon wallet (`off_curve = true` or `false`).
    fn falcon_rotating_unregistered(profile: u8, tag: u8, off_curve: bool) -> Self {
        for attempt in 0u32..512 {
            let mut seed0 = [tag; 32];
            seed0[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk0 = falcon::public_key_from_seed(profile, &seed0).unwrap();
            let descriptor = mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: profile,
                initial_commitment: falcon::commitment(profile, &pk0).unwrap(),
            };
            let raw = mldsa::account_id(&descriptor);
            if mldsa::rejects_legacy_public_keys(&raw) == off_curve {
                return Self::Falcon {
                    profile,
                    seed0,
                    descriptor,
                    account: AccountId::new(raw),
                };
            }
        }
        panic!("could not find matching rotating Falcon wallet");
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
            Self::RotatingV1 { scheme, seed0, .. } => {
                let generation = pallet_hashed_accounts::Accounts::<Runtime>::get(&acct)
                    .map_or(0, |r| r.generation);
                let cur_seed = Self::gen_seed(seed0, generation);
                let next_seed = Self::gen_seed(seed0, generation + 1);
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
        let f1_id = descriptor_account_id(
            &derive_descriptor(&f1_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        assert!(rejects_legacy_public_keys(&f1_id));

        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura_id(f1_id), aura_id(c2), aura_id(c3)]
                .try_into()
                .unwrap(),
        ));

        // Step 2: Swap ONLY validator #2 -> off-curve RotatingFalcon1024 directly via AdminUtils::swap_authorities
        // with ZERO prior registration! It auto-registers atomically on its first generation-0 block.
        let r2_seed =
            dev_off_curve_master_seed("//RtAuraR2", ConsensusKeyProfile::RotatingFalcon1024)
                .unwrap();
        let r2_id = descriptor_account_id(
            &derive_descriptor(&r2_seed, ConsensusKeyProfile::RotatingFalcon1024).unwrap(),
        );
        assert!(rejects_legacy_public_keys(&r2_id));
        assert!(pallet_pq_consensus::AuraRecords::<Runtime>::get(r2_id).is_none());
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
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == f1_id
        ));
        assert!(matches!(
            entries[1],
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == r2_id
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
            build_aura_pre_digest(&f1_seed, ConsensusKeyProfile::FixedMlDsa65, 0, 3, true).unwrap();
        assert!(pre3.initial_commitment.is_none());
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

        // Block #3 -> Slot 4 (4 % 3 == 1 -> zero-registration RotatingFalcon1024 R2;
        // auto-registers AuraRecords[r2_id] and advances generation 0 -> 1 atomically!).
        let pre4 = build_aura_pre_digest(
            &r2_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            4,
            true,
        )
        .unwrap();
        assert!(pre4.initial_commitment.is_some());
        let seal4 = sign_aura_seal(
            &r2_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[0x44u8; 32],
            4,
            true,
            &[0x04u8; 32],
        )
        .unwrap();
        assert!(verify_aura_seal_entry(
            &entries[1],
            &[0x44u8; 32],
            4,
            &seal4
        ));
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

        // Block #5 -> Slot 7 (7 % 3 == 1 -> R2 now Registered at generation 1 -> advances to generation 2!).
        let pre7 = build_aura_pre_digest(
            &r2_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            1,
            7,
            false,
        )
        .unwrap();
        assert!(pre7.initial_commitment.is_none());
        let digest7 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre7.encode())],
        };
        System::initialize(&5, &H256::repeat_byte(4), &digest7);
        Aura::on_initialize(5);
        PqConsensus::on_initialize(5);
        assert_ok!(Timestamp::set(
            RuntimeOrigin::none(),
            7u64.saturating_mul(SLOT_DURATION)
        ));
        assert_eq!(
            pallet_pq_consensus::AuraRecords::<Runtime>::get(r2_id)
                .unwrap()
                .generation,
            2
        );
        Timestamp::on_finalize(5);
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
        let f1_id = descriptor_account_id(
            &derive_descriptor(&f1_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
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

        // Step 2: Swap ONLY validator #2 -> off-curve RotatingMlDsa65 directly via AdminUtils::schedule_grandpa_change
        // with ZERO prior registration (keeping #3 classical Ed25519!).
        System::initialize(&3, &H256::repeat_byte(2), &Digest::default());
        let r2_seed =
            dev_off_curve_master_seed("//RtGpR2", ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let r2_id = descriptor_account_id(
            &derive_descriptor(&r2_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap(),
        );
        assert!(pallet_pq_consensus::GrandpaRecords::<Runtime>::get(r2_id).is_none());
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
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == f1_id
        ));
        assert!(matches!(
            mixed[1].0,
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == r2_id
        ));
        assert!(matches!(
            mixed[2].0,
            GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } if authority_id == c3_pair.public().0
        ));

        // Step 3: Bind a FixedFalcon1024 controller wallet to R2 and advance R2's GRANDPA key
        // generation 0 -> 1 via bootstrap_gen0_pop through full Executive::apply_extrinsic!
        System::initialize(&4, &H256::repeat_byte(3), &Digest::default());
        let r2_ctrl = TestWallet::falcon(falcon::FIXED_ALGORITHM_1024, 65, &sponsor);
        fund_account(&r2_ctrl.account());
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            r2_id,
            r2_ctrl.account(),
        ));
        let pop_gen0 = sign_pop(
            &r2_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[8u8; 32],
        )
        .unwrap();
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
                bootstrap_gen0_pop: Some(pop_gen0),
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
            let target_aura_id = descriptor_account_id(
                &derive_descriptor(
                    &[200u8.wrapping_add(idx as u8); 32],
                    ConsensusKeyProfile::FixedMlDsa65,
                )
                .unwrap(),
            );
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
            let target_gp_id = descriptor_account_id(
                &derive_descriptor(
                    &[220u8.wrapping_add(idx as u8); 32],
                    ConsensusKeyProfile::FixedFalcon1024,
                )
                .unwrap(),
            );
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

        let ms_aura_id = descriptor_account_id(
            &derive_descriptor(&[240u8; 32], ConsensusKeyProfile::FixedFalcon512).unwrap(),
        );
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
        let proxy_aura_id = descriptor_account_id(
            &derive_descriptor(&[241u8; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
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
fn zero_registration_off_curve_rotating_accounts_and_sudo_auto_register_on_first_tx() {
    test_ext().execute_with(|| {
        let recipient = AccountId::new([0xEEu8; 32]);
        let expected_deposit =
            pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();

        // 1. ALL 5 rotating account profiles auto-register atomically on their first normal tx
        //    with ZERO prior `HashedAccounts::register` call!
        let user_wallets = [
            TestWallet::rotating_v1_unregistered(HashedV1Scheme::Sr25519, 151, true),
            TestWallet::rotating_v1_unregistered(HashedV1Scheme::Ed25519, 152, true),
            TestWallet::mldsa_rotating_unregistered(153, true),
            TestWallet::falcon_rotating_unregistered(falcon::ALGORITHM_512, 154, true),
            TestWallet::falcon_rotating_unregistered(falcon::ALGORITHM_1024, 155, true),
        ];

        for (idx, wallet) in user_wallets.iter().enumerate() {
            let acct = wallet.account();
            assert!(
                rejects_legacy_public_keys(acct.as_ref()),
                "{} must be off-curve",
                wallet.label()
            );
            assert!(
                !HashedAccounts::is_protected(&acct),
                "{} must start unregistered",
                wallet.label()
            );
            fund_account(&acct);

            // First tx (generation 0): normal transfer -> auto-registers at generation 1!
            let before = Balances::free_balance(&recipient);
            let transfer_amount = TaoBalance::new(10_000_000_000);
            let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient.clone().into(),
                value: transfer_amount,
            });
            assert_ok!(Executive::apply_extrinsic(wallet.sign(transfer.clone())).unwrap());
            assert_eq!(Balances::free_balance(&recipient), before + transfer_amount);
            assert!(
                HashedAccounts::is_protected(&acct),
                "{} must be registered after gen-0 tx",
                wallet.label()
            );
            assert_eq!(
                Balances::reserved_balance(&acct),
                expected_deposit,
                "{} must reserve registration deposit",
                wallet.label()
            );
            assert_eq!(System::account_nonce(&acct), 1);
            assert_eq!(
                pallet_hashed_accounts::EvmAliases::<Runtime>::get(HashedAccounts::evm_alias(
                    &acct
                )),
                Some(acct.clone())
            );
            match wallet {
                TestWallet::RotatingV1 { .. } => {
                    assert_eq!(
                        pallet_hashed_accounts::Accounts::<Runtime>::get(&acct)
                            .unwrap()
                            .generation,
                        1
                    );
                }
                _ => {
                    assert_eq!(
                        pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&acct)
                            .unwrap()
                            .generation,
                        1
                    );
                }
            }

            // Second tx (generation 1): uses normal registered rotating path -> generation 2!
            let before2 = Balances::free_balance(&recipient);
            assert_ok!(Executive::apply_extrinsic(wallet.sign(transfer)).unwrap());
            assert_eq!(
                Balances::free_balance(&recipient),
                before2 + transfer_amount
            );
            assert_eq!(System::account_nonce(&acct), 2);
            match wallet {
                TestWallet::RotatingV1 { .. } => {
                    assert_eq!(
                        pallet_hashed_accounts::Accounts::<Runtime>::get(&acct)
                            .unwrap()
                            .generation,
                        2
                    );
                }
                _ => {
                    assert_eq!(
                        pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&acct)
                            .unwrap()
                            .generation,
                        2
                    );
                }
            }

            // 2. Same rotating profile set directly as Sudo via 1-call `Sudo::set_key` with ZERO
            //    `HashedAccounts::register`, even when `HashedAccountsEnabled == false`!
            let sudo_tag = 170u8.saturating_add(idx as u8);
            let sudo_wallet = match idx {
                0 => TestWallet::rotating_v1_unregistered(HashedV1Scheme::Sr25519, sudo_tag, true),
                1 => TestWallet::rotating_v1_unregistered(HashedV1Scheme::Ed25519, sudo_tag, true),
                2 => TestWallet::mldsa_rotating_unregistered(sudo_tag, true),
                3 => {
                    TestWallet::falcon_rotating_unregistered(falcon::ALGORITHM_512, sudo_tag, true)
                }
                _ => {
                    TestWallet::falcon_rotating_unregistered(falcon::ALGORITHM_1024, sudo_tag, true)
                }
            };
            let sudo_acct = sudo_wallet.account();
            assert!(!HashedAccounts::is_protected(&sudo_acct));
            fund_account(&sudo_acct);
            pallet_sudo::Key::<Runtime>::put(sudo_acct.clone());

            // Disable HashedAccountsEnabled to prove zero-registration Sudo never bricks!
            pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);
            let target_aura_id = descriptor_account_id(
                &derive_descriptor(&[sudo_tag; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
            );
            let sudo_swap = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::AdminUtils(
                    pallet_admin_utils::Call::swap_authorities {
                        new_authorities: vec![aura_id(target_aura_id)].try_into().unwrap(),
                    },
                )),
            });
            assert_ok!(Executive::apply_extrinsic(sudo_wallet.sign(sudo_swap)).unwrap());
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().as_slice(),
                &[aura_id(target_aura_id)]
            );
            assert!(HashedAccounts::is_protected(&sudo_acct));
            // Deposit waived for active Sudo override so Sudo can never lock out.
            assert_eq!(Balances::reserved_balance(&sudo_acct), TaoBalance::new(0));

            // Second Sudo call (generation 1) continues cleanly while disabled!
            let sudo_reenable = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(RuntimeCall::AdminUtils(
                    pallet_admin_utils::Call::sudo_set_hashed_accounts_enabled { enabled: true },
                )),
            });
            assert_ok!(Executive::apply_extrinsic(sudo_wallet.sign(sudo_reenable)).unwrap());
            assert!(pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get());
        }

        // 3. Negative security check: unregistered ON-CURVE rotating accounts MUST remain rejected!
        let on_curve_wallets = [
            TestWallet::rotating_v1_unregistered(HashedV1Scheme::Sr25519, 201, false),
            TestWallet::mldsa_rotating_unregistered(202, false),
            TestWallet::falcon_rotating_unregistered(falcon::ALGORITHM_512, 203, false),
        ];
        for wallet in &on_curve_wallets {
            let acct = wallet.account();
            assert!(!rejects_legacy_public_keys(acct.as_ref()));
            fund_account(&acct);
            let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient.clone().into(),
                value: TaoBalance::new(1_000_000_000),
            });
            assert_eq!(
                Executive::apply_extrinsic(wallet.sign(transfer)),
                Err(
                    sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                        sp_runtime::transaction_validity::InvalidTransaction::BadProof
                    )
                ),
                "unregistered on-curve {} must be rejected",
                wallet.label()
            );
            assert!(!HashedAccounts::is_protected(&acct));
        }

        // 4. Unfunded off-curve rotating accounts must be rejected before committing any state!
        let unfunded_mldsa = TestWallet::mldsa_rotating_unregistered(204, true);
        let unfunded_v1 = TestWallet::rotating_v1_unregistered(HashedV1Scheme::Sr25519, 205, true);
        let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: recipient.clone().into(),
            value: TaoBalance::new(1_000_000_000),
        });
        assert!(Executive::apply_extrinsic(unfunded_mldsa.sign(transfer.clone())).is_err());
        assert!(!HashedAccounts::is_protected(&unfunded_mldsa.account()));
        assert!(Executive::apply_extrinsic(unfunded_v1.sign(transfer)).is_err());
        assert!(!HashedAccounts::is_protected(&unfunded_v1.account()));
    });
}

#[test]
fn restricted_proxy_filters_deny_all_pq_consensus_calls() {
    let pop = sign_pop(
        &[77u8; 32],
        ConsensusRole::Grandpa,
        ConsensusKeyProfile::RotatingMlDsa65,
        1,
        &[0x11u8; 32],
    )
    .unwrap();
    let sample_calls = [
        RuntimeCall::PqConsensus(pallet_pq_consensus::Call::set_validator_controller {
            authority_id: [1u8; 32],
            controller: AccountId::new([2u8; 32]),
        }),
        RuntimeCall::PqConsensus(pallet_pq_consensus::Call::advance_grandpa_key_generation {
            authority_id: [1u8; 32],
            pop,
            bootstrap_gen0_pop: None,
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

#[test]
fn v1_off_curve_auto_register_pre_admits_combined_fee_deposit_and_rejects_forged_sig() {
    test_ext().execute_with(|| {
        let recipient = AccountId::new([0xE1u8; 32]);
        let deposit = pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();
        assert!(deposit > TaoBalance::new(0));

        for (scheme, tag) in [
            (HashedV1Scheme::Sr25519, 210u8),
            (HashedV1Scheme::Ed25519, 211u8),
        ] {
            let wallet = TestWallet::rotating_v1_unregistered(scheme, tag, true);
            let acct = wallet.account();
            assert!(rejects_legacy_public_keys(acct.as_ref()));

            // 1. Account holds `deposit` only (deposit <= free < deposit + fee):
            //    MUST be rejected at `validate_transaction` with `InvalidTransaction::Payment`
            //    instead of passing pool validation and failing during `prepare`!
            let _ = Balances::deposit_creating(&acct, deposit);
            let remark_call = RuntimeCall::System(frame_system::Call::remark {
                remark: vec![0x42u8; 16],
            });
            let xt_underfunded = wallet.sign(remark_call.clone());
            assert_eq!(
                Executive::validate_transaction(
                    TransactionSource::External,
                    xt_underfunded,
                    H256::zero(),
                ),
                Err(
                    sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                        sp_runtime::transaction_validity::InvalidTransaction::Payment
                    )
                )
            );
            assert!(!HashedAccounts::is_registered(&acct));

            // 2. Fund adequately, then test stale nonce & forged signature pre-admission.
            let _ = Balances::deposit_creating(&acct, TaoBalance::new(10_000_000_000));
            // Forged signature (corrupted signature bytes) must fail with BadProof.
            let UncheckedExtrinsic::Legacy(mut forged_inner) = wallet.sign(remark_call.clone());
            if let sp_runtime::generic::Preamble::Signed(_, ref mut sig, _) =
                forged_inner.0.preamble
            {
                *sig = match scheme {
                    HashedV1Scheme::Sr25519 => {
                        Signature::Sr25519(sr25519::Signature::from_raw([0xAAu8; 64]))
                    }
                    HashedV1Scheme::Ed25519 => {
                        Signature::Ed25519(ed25519::Signature::from_raw([0xBBu8; 64]))
                    }
                };
            }
            assert_eq!(
                Executive::validate_transaction(
                    TransactionSource::External,
                    UncheckedExtrinsic::Legacy(forged_inner),
                    H256::zero(),
                ),
                Err(
                    sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                        sp_runtime::transaction_validity::InvalidTransaction::BadProof
                    )
                )
            );

            // Stale nonce (simulate account nonce = 1 while tx uses nonce 0) -> InvalidTransaction::Stale!
            frame_system::Pallet::<Runtime>::inc_account_nonce(&acct);
            let UncheckedExtrinsic::Legacy(mut stale_inner) = wallet.sign(remark_call.clone());
            if let sp_runtime::generic::Preamble::Signed(_, _, ref mut ext) = stale_inner.0.preamble
            {
                ext.0.0.5 = crate::check_nonce::CheckNonce::from(0);
            }
            assert_eq!(
                Executive::validate_transaction(
                    TransactionSource::External,
                    UncheckedExtrinsic::Legacy(stale_inner),
                    H256::zero(),
                ),
                Err(
                    sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                        sp_runtime::transaction_validity::InvalidTransaction::Stale
                    )
                )
            );
            // Reset nonce back to 0 and verify valid funded V1 auto-registration passes both
            // `validate_transaction` and `apply_extrinsic`.
            frame_system::Account::<Runtime>::mutate(&acct, |info| info.nonce = 0);
            let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient.clone().into(),
                value: TaoBalance::new(1_000_000),
            });
            let valid_xt = wallet.sign(transfer);
            assert_ok!(Executive::validate_transaction(
                TransactionSource::External,
                valid_xt.clone(),
                H256::zero(),
            ));
            assert_ok!(Executive::apply_extrinsic(valid_xt).unwrap());
            assert!(HashedAccounts::is_registered(&acct));
        }
    });
}

#[test]
fn auto_register_advance_reserves_before_mutating_and_rolls_back_atomically() {
    test_ext().execute_with(|| {
        let deposit = pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();
        assert!(deposit > TaoBalance::new(0));

        // 1. V1 off-curve wallet: obtain a genuine `ValidatedProof` while funded, then drain
        //    the account before `advance_with_override` so `reserve` fails BEFORE `on_auto_register`,
        //    leaving legacy backing TAO and swap announcements untouched!
        let v1_wallet = TestWallet::rotating_v1_unregistered(HashedV1Scheme::Sr25519, 220, true);
        let v1_acct = v1_wallet.account();
        let (v1_scheme, v1_pk0) = match &v1_wallet {
            TestWallet::RotatingV1 { scheme, seed0, .. } => {
                (*scheme, sr25519::Pair::from_seed(seed0).public().0)
            }
            _ => unreachable!(),
        };
        let initial_fund = deposit.saturating_add(TaoBalance::new(1_000_000));
        let _ = Balances::deposit_creating(&v1_acct, initial_fund);
        let validated_v1 = HashedAccounts::check_authorization_with_override(
            &v1_acct,
            v1_scheme,
            &v1_pk0,
            0,
            [0x55u8; 32],
            false,
        )
        .unwrap();
        let _ = Balances::slash(&v1_acct, initial_fund);
        assert_eq!(Balances::free_balance(&v1_acct), TaoBalance::new(0));

        use pallet_evm::AddressMapping;
        let v1_alias = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&v1_acct)[..20]);
        let v1_backing = pallet_evm::HashedAddressMapping::<BlakeTwo256>::into_account_id(v1_alias);
        let backing_amount = TaoBalance::new(5_000_000);
        let _ = Balances::deposit_creating(&v1_backing, backing_amount);
        let new_coldkey = AccountId::new([0x99u8; 32]);
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(
            &v1_acct,
            (10u32, H256::from(sp_core::blake2_256(new_coldkey.as_ref()))),
        );
        assert!(HashedAccounts::advance_with_override(&validated_v1, false).is_err());
        assert_eq!(Balances::free_balance(&v1_backing), backing_amount);
        assert!(pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::contains_key(&v1_acct));
        assert!(!HashedAccounts::is_registered(&v1_acct));

        // 2. Same check when `reserve` succeeds but `on_auto_register` fails (hotkey owned by
        //    classical coldkey) -> `with_transaction` rolls back the deposit reservation too!
        let _ = Balances::deposit_creating(&v1_acct, initial_fund);
        let classical_owner = AccountId::new([0x11u8; 32]);
        pallet_subtensor::Owner::<Runtime>::insert(&v1_acct, classical_owner);
        assert!(HashedAccounts::advance_with_override(&validated_v1, false).is_err());
        assert_eq!(Balances::reserved_balance(&v1_acct), TaoBalance::new(0));
        assert_eq!(Balances::free_balance(&v1_backing), backing_amount);
        assert!(!HashedAccounts::is_registered(&v1_acct));

        // 3. ML-DSA rotating off-curve wallet: reserve fails before `on_auto_register`!
        let pq_wallet = TestWallet::mldsa_rotating_unregistered(221, true);
        let pq_acct = pq_wallet.account();
        let (pq_profile, pq_pk0) = match &pq_wallet {
            TestWallet::MlDsa { profile, seed0, .. } => {
                (*profile, mldsa::public_key_from_seed(seed0).unwrap())
            }
            _ => unreachable!(),
        };
        let _ = Balances::deposit_creating(&pq_acct, initial_fund);
        let validated_pq = HashedAccounts::check_mldsa_authorization_with_override(
            &pq_acct,
            pq_profile,
            &pq_pk0,
            0,
            [0x66u8; 64],
            false,
        )
        .unwrap();
        let _ = Balances::slash(&pq_acct, initial_fund);
        assert_eq!(Balances::free_balance(&pq_acct), TaoBalance::new(0));

        let pq_alias = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&pq_acct)[..20]);
        let pq_backing = pallet_evm::HashedAddressMapping::<BlakeTwo256>::into_account_id(pq_alias);
        let _ = Balances::deposit_creating(&pq_backing, backing_amount);
        assert!(HashedAccounts::advance_mldsa_with_override(&validated_pq, false).is_err());
        assert_eq!(Balances::free_balance(&pq_backing), backing_amount);
        assert!(!HashedAccounts::is_registered_mldsa(&pq_acct));
    });
}

#[test]
fn validator_controller_isolation_enforces_separate_off_curve_unregistered_session_keys() {
    use subtensor_pq_consensus::{
        descriptor_is_off_curve,
        signing::{derive_consensus_session_seed, dev_master_seed},
    };

    test_ext().execute_with(|| {
        let controller_wallet = TestWallet::classical_sr25519(71);
        let controller_acct = controller_wallet.account();
        let controller_bytes: [u8; 32] = *controller_acct.as_ref();
        let controller_seed = dev_master_seed("//ValidatorController71");
        fund_account(&controller_acct);

        // Derive independent role-separated off-curve session credentials for Aura & GRANDPA.
        let (aura_seed, aura_raw, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_bytes,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
        )
        .unwrap();
        let (gp_seed, gp_raw, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_bytes,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
        )
        .unwrap();
        assert_ne!(aura_raw, gp_raw);
        assert_ne!(aura_raw, controller_bytes);
        assert_ne!(gp_raw, controller_bytes);

        // Activate Aura & GRANDPA authorities.
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura_id(aura_raw)].try_into().unwrap(),
        ));
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(grandpa_id(gp_raw), 1)],
            0,
            None,
        ));
        Grandpa::on_finalize(1);
        PqConsensus::on_finalize(1);

        // 1. Self-controlling authority MUST be rejected by `set_validator_controller`.
        assert_noop!(
            PqConsensus::set_validator_controller(
                RuntimeOrigin::root(),
                aura_raw,
                AccountId::new(aura_raw),
            ),
            pallet_pq_consensus::Error::<Runtime>::InvalidDescriptor
        );
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            aura_raw,
            controller_acct.clone(),
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            gp_raw,
            controller_acct.clone(),
        ));

        // 2. Rotating Aura onto an active GRANDPA authority ID MUST fail (`AuthorityAlreadyExists`).
        let gp_desc = derive_descriptor(&gp_seed, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
        let gp_as_aura_pop = sign_pop(
            &gp_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[1u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_acct.clone()),
                ConsensusRole::Aura,
                aura_raw,
                gp_desc,
                gp_as_aura_pop,
            ),
            pallet_pq_consensus::Error::<Runtime>::AuthorityAlreadyExists
        );

        // 3. Rotating onto a wallet registered in `pallet_hashed_accounts` MUST fail.
        let spending_seed = dev_off_curve_master_seed(
            "//RegisteredSpendingWallet",
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap();
        let spending_desc =
            derive_descriptor(&spending_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let spending_mldsa_desc = mldsa::Descriptor {
            version: mldsa::VERSION,
            algorithm: mldsa::ALGORITHM,
            initial_commitment: subtensor_pq_consensus::descriptor_initial_commitment(
                &spending_desc,
            ),
        };
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(controller_acct.clone()),
            spending_mldsa_desc.into(),
        ));
        let spending_pop = sign_pop(
            &spending_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[2u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_acct.clone()),
                ConsensusRole::Aura,
                aura_raw,
                spending_desc,
                spending_pop,
            ),
            pallet_pq_consensus::Error::<Runtime>::InvalidDescriptor
        );

        // 4. Rotating onto an on-curve rotating descriptor MUST fail.
        let (on_curve_seed, on_curve_desc) = (0u8..=255)
            .find_map(|b| {
                let s = [b; 32];
                let d = derive_descriptor(&s, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
                (!descriptor_is_off_curve(&d)).then_some((s, d))
            })
            .unwrap();
        let on_curve_pop = sign_pop(
            &on_curve_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[3u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_acct.clone()),
                ConsensusRole::Aura,
                aura_raw,
                on_curve_desc,
                on_curve_pop,
            ),
            pallet_pq_consensus::Error::<Runtime>::InvalidDescriptor
        );

        // 5. Rotating onto a fresh derived off-curve session credential (session_index = 1) succeeds!
        let (next_aura_seed, next_aura_raw, next_aura_desc, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_bytes,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
        )
        .unwrap();
        assert_ne!(next_aura_raw, aura_raw);
        let next_pop = sign_pop(
            &next_aura_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[4u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::rotate_controller_consensus_key(
            RuntimeOrigin::signed(controller_acct.clone()),
            ConsensusRole::Aura,
            aura_raw,
            next_aura_desc,
            next_pop,
        ));
        assert_eq!(
            pallet_aura::Authorities::<Runtime>::get().as_slice(),
            &[aura_id(next_aura_raw)]
        );
        assert_eq!(
            pallet_pq_consensus::ValidatorControllers::<Runtime>::get(next_aura_raw),
            Some(controller_acct)
        );
        let _ = aura_seed;
    });
}
