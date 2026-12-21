#![allow(clippy::expect_used, clippy::panic)]

use frame_support::dispatch::{DispatchClass, GetDispatchInfo};
use node_subtensor_runtime::{
    BlockWeights, BuildStorage, Runtime, RuntimeCall, RuntimeGenesisConfig, SubtensorModule,
    System, TxExtension, check_mortality, check_nonce, check_nonzero_sender, sudo_wrapper,
    transaction_payment_wrapper::ChargeTransactionPaymentWrapper,
};
use pallet_subtensor::weights::WeightInfo;
use sp_runtime::{generic::Era, traits::TransactionExtension};
use sp_std::collections::btree_set::BTreeSet;
use subtensor_runtime_common::{AccountId, NetUid, TaoBalance};

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn expected_root_claim_weight(limit: u32) -> frame_support::weights::Weight {
    pallet_subtensor::Pallet::<Runtime>::root_claim_weight_for_work(
        limit,
        pallet_subtensor::Pallet::<Runtime>::basket_pending_work_bound(),
    )
    // FRAME folds the runtime's dispatch-extension weight into `call_weight`.
    .saturating_add(
        pallet_subtensor::weights::SubstrateWeight::<Runtime>::check_coldkey_swap_extension(),
    )
}

fn assert_call_fits_normal_limit(call: RuntimeCall) {
    let extensions: TxExtension = (
        (
            check_nonzero_sender::CheckNonZeroSender::<Runtime>::new(),
            frame_system::CheckSpecVersion::<Runtime>::new(),
            frame_system::CheckTxVersion::<Runtime>::new(),
            frame_system::CheckGenesis::<Runtime>::new(),
            check_mortality::CheckMortality::<Runtime>::from(Era::Immortal),
            check_nonce::CheckNonce::<Runtime>::from(0),
            frame_system::CheckWeight::<Runtime>::new(),
        ),
        (
            ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::<Runtime>::new(),
            pallet_shield::CheckShieldedTxValidity::<Runtime>::new(),
            pallet_subtensor::SubtensorTransactionExtension::<Runtime>::new(),
            pallet_drand::drand_priority::DrandPriority::<Runtime>::new(),
            pallet_pq_keys::CheckPqBinding::<Runtime>::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(true),
    );

    let mut dispatch_info = call.get_dispatch_info();
    dispatch_info.extension_weight = extensions.weight(&call);
    let Some(max_extrinsic) = BlockWeights::get().get(DispatchClass::Normal).max_extrinsic else {
        panic!("normal extrinsics have a configured maximum");
    };

    assert!(
        dispatch_info.total_weight().all_lte(max_extrinsic),
        "call total weight {:?} exceeds normal max extrinsic {max_extrinsic:?}",
        dispatch_info.total_weight()
    );
}

// PROTECTED_REGRESSION: legacy hotkey swap with extensions fits normal extrinsic limit; changes require explicit human approval.
#[test]
#[allow(deprecated)]
fn legacy_hotkey_swap_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        for netuid in [None, Some(NetUid::ROOT), Some(NetUid::from(1))] {
            let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_hotkey {
                hotkey: AccountId::new([1u8; 32]),
                new_hotkey: AccountId::new([2u8; 32]),
                netuid,
            });
            assert_call_fits_normal_limit(call);
        }
    });
}

// PROTECTED_REGRESSION: hotkey swap v2 with extensions fits normal extrinsic limit; changes require explicit human approval.
#[test]
fn hotkey_swap_v2_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        for netuid in [None, Some(NetUid::ROOT), Some(NetUid::from(1))] {
            for keep_stake in [false, true] {
                let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_hotkey_v2 {
                    hotkey: AccountId::new([1u8; 32]),
                    new_hotkey: AccountId::new([2u8; 32]),
                    netuid,
                    keep_stake,
                });
                assert_call_fits_normal_limit(call);
            }
        }
    });
}

// PROTECTED_REGRESSION: claim root with extensions fits normal extrinsic limit; changes require explicit human approval.
#[test]
fn claim_root_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::claim_root {
            subnets: BTreeSet::from([NetUid::ROOT]),
        });
        assert_eq!(
            call.get_dispatch_info().call_weight,
            expected_root_claim_weight(pallet_subtensor::MAX_ROOT_CLAIM_WORK)
        );
        assert_call_fits_normal_limit(call);
    });
}

// PROTECTED_REGRESSION: claim root with hotkey with extensions fits normal extrinsic limit; changes require explicit human approval.
#[test]
fn claim_root_with_hotkey_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        let extension =
            pallet_subtensor::weights::SubstrateWeight::<Runtime>::check_coldkey_swap_extension();
        let hotkey = AccountId::new([1u8; 32]);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::claim_root_with_hotkey {
            hotkey: hotkey.clone(),
        });
        // The declaration is sized from the validator's fund. This validator has no fund,
        // so the call declares the smallest envelope.
        assert_eq!(
            call.get_dispatch_info().call_weight,
            pallet_subtensor::Pallet::<Runtime>::root_claim_hotkey_min_declared_weight()
                .saturating_add(extension)
        );
        assert_call_fits_normal_limit(call.clone());

        // The worst case must fit too. A fund above the admission ceiling
        // (`MAX_ROOT_CLAIM_HOTKEY_WORK` claim units) declares the largest envelope: here
        // one queued dividend credit for each claim unit, on subnets the fund does not hold.
        for netuid in 1..=pallet_subtensor::MAX_ROOT_CLAIM_HOTKEY_WORK as u16 {
            pallet_subtensor::PendingBasketDeposits::<Runtime>::insert(
                &hotkey,
                NetUid::from(netuid),
                subtensor_runtime_common::AlphaBalance::from(1),
            );
        }
        assert_eq!(
            call.get_dispatch_info().call_weight,
            pallet_subtensor::Pallet::<Runtime>::root_claim_hotkey_declared_weight()
                .saturating_add(extension)
        );
        assert_call_fits_normal_limit(call);
    });
}

#[test]
fn redeem_basket_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        let extension =
            pallet_subtensor::weights::SubstrateWeight::<Runtime>::check_coldkey_swap_extension();
        let payout = pallet_subtensor::Pallet::<Runtime>::redeem_basket_payout_weight();
        let cleanup = pallet_subtensor::Pallet::<Runtime>::redeem_basket_cleanup_weight();
        let hotkey = AccountId::new([1u8; 32]);
        let make_call = |shares| {
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::redeem_basket {
                hotkey: hotkey.clone(),
                shares,
                min_tao_out: TaoBalance::from(0),
            })
        };
        let call = make_call(None);
        assert_eq!(
            call.get_dispatch_info().call_weight,
            pallet_subtensor::Pallet::<Runtime>::root_claim_hotkey_min_declared_weight()
                .saturating_add(payout)
                .saturating_add(cleanup)
                .saturating_add(extension)
        );
        assert_call_fits_normal_limit(call.clone());

        for netuid in 1..=pallet_subtensor::MAX_ROOT_CLAIM_HOTKEY_WORK as u16 {
            pallet_subtensor::PendingBasketDeposits::<Runtime>::insert(
                &hotkey,
                NetUid::from(netuid),
                subtensor_runtime_common::AlphaBalance::from(1),
            );
        }
        let zero_call = make_call(Some(0));
        assert_eq!(
            zero_call.get_dispatch_info().call_weight,
            <Runtime as frame_system::Config>::DbWeight::get()
                .reads(1)
                .saturating_add(extension)
        );
        assert_call_fits_normal_limit(zero_call);

        assert_eq!(
            call.get_dispatch_info().call_weight,
            pallet_subtensor::Pallet::<Runtime>::root_claim_hotkey_declared_weight()
                .saturating_add(payout)
                .saturating_add(cleanup)
                .saturating_add(extension)
        );
        assert_call_fits_normal_limit(call);
    });
}

// PROTECTED_REGRESSION: testnet claim root with hotkey with extensions fits normal extrinsic limit; changes require explicit human approval.
#[test]
fn testnet_claim_root_with_hotkey_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(
            0_u32,
            "8f9cf856bf558a14440e75569c9e58594757048d7b3a84b5d25f6bd978263105"
                .parse::<sp_core::H256>()
                .expect("valid testnet genesis hash"),
        );
        // The old testnet-only reservation failed even for an empty basket.
        let oversized = expected_root_claim_weight(1_025);
        let max = BlockWeights::get()
            .get(DispatchClass::Normal)
            .max_extrinsic
            .expect("normal extrinsic limit exists");
        assert!(!oversized.all_lte(max));

        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::claim_root_with_hotkey {
            hotkey: AccountId::new([1u8; 32]),
        });
        assert_call_fits_normal_limit(call);
    });
}

// PROTECTED_REGRESSION: swap basket many at leg cap fits normal extrinsic limit; changes require explicit human approval.
#[test]
fn swap_basket_many_at_leg_cap_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        let hotkey = AccountId::new([1u8; 32]);
        let expected = pallet_subtensor::Pallet::<Runtime>::swap_basket_many_declared_weight_for(
            &hotkey,
            pallet_subtensor::MAX_BASKET_SWAP_LEGS,
        )
        .saturating_add(
            pallet_subtensor::weights::SubstrateWeight::<Runtime>::check_coldkey_swap_extension(),
        );
        let leg = (
            NetUid::from(1),
            NetUid::from(2),
            subtensor_runtime_common::AlphaBalance::from(1),
            0,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_basket_many {
            hotkey,
            legs: vec![leg; pallet_subtensor::MAX_BASKET_SWAP_LEGS as usize]
                .try_into()
                .expect("leg cap is bounded"),
        });
        assert_eq!(call.get_dispatch_info().call_weight, expected);
        assert_call_fits_normal_limit(call);
    });
}

#[test]
fn reset_bonds_commitment_with_extensions_fits_normal_extrinsic_limit() {
    new_test_ext().execute_with(|| {
        let make_call = |field: pallet_commitments::Data| {
            RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                netuid: NetUid::from(1),
                info: Box::new(pallet_commitments::CommitmentInfo {
                    fields: vec![field].try_into().expect("one field fits"),
                }),
            })
        };
        let plain = make_call(pallet_commitments::Data::None);
        let reset = make_call(pallet_commitments::Data::ResetBondsFlag);
        let db = <Runtime as frame_system::Config>::DbWeight::get();
        assert_eq!(
            reset.get_dispatch_info().call_weight,
            plain
                .get_dispatch_info()
                .call_weight
                .saturating_add(db.writes(1))
                .saturating_add(SubtensorModule::reset_bonds_weight())
        );
        assert_call_fits_normal_limit(reset);
    });
}
