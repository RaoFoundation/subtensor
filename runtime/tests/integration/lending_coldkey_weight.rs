//! Production-runtime admission bound for lending positions in a coldkey swap.

#![allow(clippy::expect_used)]

use frame_support::{
    BoundedVec,
    traits::{Currency as _, ReservableCurrency as _},
    weights::Weight,
};
use node_subtensor_runtime::{
    Balances, BuildStorage, ExistentialDeposit, Runtime, RuntimeGenesisConfig, RuntimeOrigin,
    SubtensorModule,
};
use pallet_lending::{
    BuyLongPositions, HolderPositions,
    math::RateSums,
    types::{LongAccrual, LongPosition, Side},
};
use pallet_subtensor::{LendingInterface as _, swap::swap_coldkey::ColdkeySwapWork};
use sp_runtime::TokenError;
use subtensor_runtime_common::{AccountId, NetUid, TaoBalance};

#[test]
fn a_full_sparse_lending_holder_exceeds_the_normal_swap_envelope() {
    let ext = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds");
    sp_io::TestExternalities::from(ext).execute_with(|| {
        let old = AccountId::from([1_u8; 32]);
        let new = AccountId::from([2_u8; 32]);
        let positions: BoundedVec<
            (Side, NetUid),
            <Runtime as pallet_lending::Config>::MaxPositionsPerHolder,
        > = (0..256)
            .map(|i| (Side::BuyLong, NetUid::from(i)))
            .collect::<Vec<_>>()
            .try_into()
            .expect("the compile-time holder cap is 256");
        HolderPositions::<Runtime>::insert(&old, positions);
        assert_eq!(
            <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_positions(&old, &new),
            256
        );

        let declared = SubtensorModule::swap_coldkey_declared_weight();
        let empty = <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_actual_weight(0);
        let fitted = <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_weight(
            declared.saturating_sub(empty),
        );
        assert!(fitted.all_lte(declared));
        assert!(fitted.ref_time() > empty.ref_time());
        assert!(
            !<Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_actual_weight(256)
                .all_lte(fitted),
            "unused non-lending headroom cannot admit an unmeasured atomic re-key"
        );

        let actual = SubtensorModule::swap_coldkey_actual_weight(ColdkeySwapWork {
            lending_positions:
                <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_positions(&old, &new),
            ..SubtensorModule::coldkey_swap_work(&old, &new)
        });
        assert!(
            actual.all_lte(declared),
            "the direct fitted-lending check, not unrelated call weight, rejects this swap: \
             actual={actual:?}, declared={declared:?}"
        );
    });
}

#[test]
fn an_otherwise_admissible_full_holder_is_rejected_before_mutation() {
    let ext = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds");
    sp_io::TestExternalities::from(ext).execute_with(|| {
        let old = AccountId::from([3_u8; 32]);
        let new = AccountId::from([4_u8; 32]);
        let positions: BoundedVec<
            (Side, NetUid),
            <Runtime as pallet_lending::Config>::MaxPositionsPerHolder,
        > = (0..256)
            .map(|i| {
                let netuid = NetUid::from(i);
                BuyLongPositions::<Runtime>::insert(
                    netuid,
                    &old,
                    LongPosition {
                        lifted_tao: 0,
                        lifted_alpha: 0,
                        collateral: 1,
                        hotkey: old.clone(),
                        opened_at: 0,
                        accrual: LongAccrual {
                            seen: RateSums::default(),
                            remainder: 0,
                        },
                        charge_by: u32::MAX,
                    },
                );
                (Side::BuyLong, netuid)
            })
            .collect::<Vec<_>>()
            .try_into()
            .expect("the compile-time holder cap is 256");
        HolderPositions::<Runtime>::insert(&old, positions.clone());
        let before = sp_io::storage::root(sp_runtime::StateVersion::V1);

        let error = SubtensorModule::do_swap_coldkey(&old, &new)
            .expect_err("combined work exceeds the normal extrinsic envelope");
        assert_eq!(
            error,
            pallet_subtensor::Error::<Runtime>::ColdkeySwapTooHeavy.into()
        );
        assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), before);
        assert_eq!(HolderPositions::<Runtime>::get(&old), positions);
        assert!(HolderPositions::<Runtime>::get(&new).is_empty());
    });
}

#[test]
fn an_empty_swap_leaves_lending_capacity_in_the_declaration() {
    let declared = SubtensorModule::swap_coldkey_declared_weight();
    let fixed = declared.saturating_sub(
        <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_actual_weight(0),
    );
    let fitted = <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_weight(fixed);
    assert!(fitted.any_gt(Weight::zero()));
    let admitted = (0..=256u32)
        .take_while(|&n| {
            <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_actual_weight(n).ref_time()
                <= fitted.ref_time()
        })
        .last()
        .unwrap_or(0);
    assert!(
        admitted >= 25,
        "coldkey swap lending budget must admit at least 25 positions, got {admitted}"
    );
}

#[test]
fn rollback_after_lending_rekey_charges_lending_weight() {
    let ext = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds");
    sp_io::TestExternalities::from(ext).execute_with(|| {
        let old = AccountId::from([5_u8; 32]);
        let new = AccountId::from([6_u8; 32]);
        let count = 5_u32;
        let positions: BoundedVec<
            (Side, NetUid),
            <Runtime as pallet_lending::Config>::MaxPositionsPerHolder,
        > = (0..count as u16)
            .map(|i| {
                let netuid = NetUid::from(i);
                BuyLongPositions::<Runtime>::insert(
                    netuid,
                    &old,
                    LongPosition {
                        lifted_tao: 0,
                        lifted_alpha: 0,
                        collateral: 1,
                        hotkey: old.clone(),
                        opened_at: 0,
                        accrual: LongAccrual {
                            seen: RateSums::default(),
                            remainder: 0,
                        },
                        charge_by: u32::MAX,
                    },
                );
                (Side::BuyLong, netuid)
            })
            .collect::<Vec<_>>()
            .try_into()
            .expect("5 positions fit inside MaxPositionsPerHolder");
        HolderPositions::<Runtime>::insert(&old, positions.clone());

        let ed = ExistentialDeposit::get();
        let swap_cost = SubtensorModule::get_key_swap_cost();
        let _ = Balances::deposit_creating(&old, swap_cost + ed + TaoBalance::from(2));
        // Reserve 1 rao so `old` holds a consumer ref and cannot be reaped; the remaining
        // 1 rao above ED fails `transfer_all_tao_and_kill` into empty `new` with BelowMinimum
        // after `T::Lending::on_coldkey_swap` has already executed for all 20 positions.
        Balances::reserve(&old, TaoBalance::from(1)).expect("reserve 1 rao");
        let before = sp_io::storage::root(sp_runtime::StateVersion::V1);

        let err = SubtensorModule::swap_coldkey(RuntimeOrigin::signed(old.clone()), new.clone())
            .expect_err("1 rao transfer into an empty destination must fail");
        assert_eq!(err.error, TokenError::BelowMinimum.into());
        let actual = err
            .post_info
            .actual_weight
            .expect("rollback must report actual weight");
        let lending_weight =
            <Runtime as pallet_subtensor::Config>::Lending::coldkey_swap_actual_weight(count);
        assert!(
            actual.all_gte(lending_weight),
            "rollback must charge executed lending weight: actual={actual:?}, lending={lending_weight:?}"
        );
        assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), before);
        assert_eq!(HolderPositions::<Runtime>::get(&old), positions);
        assert!(HolderPositions::<Runtime>::get(&new).is_empty());
    });
}
