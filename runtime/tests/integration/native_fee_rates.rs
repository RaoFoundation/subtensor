//! Pin the spec 467 native fee rates with hand arithmetic, independent of `compute_fee`.

#![allow(clippy::expect_used)]

use frame_support::dispatch::{DispatchClass, GetDispatchInfo};
use frame_support::traits::{Get, Hooks};
use frame_support::weights::{Weight, WeightToFee};
use node_subtensor_runtime::{
    BlockWeights, BuildStorage, MaximumMultiplier, Runtime, RuntimeCall, RuntimeGenesisConfig,
    SubtensorModule, System, TransactionPayment,
};
use pallet_transaction_payment::{Multiplier, MultiplierUpdate, NextFeeMultiplier};
use sp_runtime::FixedPointNumber;
use sp_runtime::traits::Zero;
use subtensor_runtime_common::{AccountId, BlockNumber, TaoBalance};
use subtensor_transaction_fee::{LinearLengthToFee, LinearWeightToFee};

/// Rao per ref_time unit, in parts per billion (`LinearWeightToFee`).
const WEIGHT_FEE_PPB: u128 = 250_000;
/// Rao per encoded byte, in parts per billion (`LinearLengthToFee`).
const LENGTH_FEE_PPB: u128 = 500_000_000;
const PPB: u128 = 1_000_000_000;

/// `Perbill * N` rounds to the nearest integer and breaks ties downward.
fn nearest_rao(units: u128, ppb: u128) -> u64 {
    let scaled = units.saturating_mul(ppb);
    let quotient = scaled / PPB;
    let remainder = scaled % PPB;
    let round_up = u128::from(remainder.saturating_mul(2) > PPB);
    u64::try_from(quotient.saturating_add(round_up)).expect("fee fits u64")
}

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

#[test]
fn weight_to_fee_charges_a_quarter_rao_per_thousand_ref_time() {
    new_test_ext().execute_with(|| {
        let fee = |ref_time: u64| {
            LinearWeightToFee::<Runtime>::weight_to_fee(&Weight::from_parts(ref_time, u64::MAX))
        };
        assert_eq!(fee(0), TaoBalance::new(0));
        // One EVM gas maps to 40_000 ref_time: 10 rao, the same as the 10 gwei default gas price.
        assert_eq!(fee(40_000), TaoBalance::new(10));
        assert_eq!(fee(1_000_000_000), TaoBalance::new(250_000));
        // `transfer_keep_alive` call weight on 467: 56_012.75 rounds to nearest.
        assert_eq!(fee(224_051_000), TaoBalance::new(56_013));
        assert_eq!(fee(u64::MAX), TaoBalance::new(4_611_686_018_427_388));
        // proof_size never prices.
        assert_eq!(
            LinearWeightToFee::<Runtime>::weight_to_fee(&Weight::from_parts(0, u64::MAX)),
            TaoBalance::new(0)
        );
    });
}

#[test]
fn length_to_fee_charges_half_a_rao_per_byte() {
    new_test_ext().execute_with(|| {
        let fee =
            |len: u64| LinearLengthToFee::<Runtime>::weight_to_fee(&Weight::from_parts(len, 0));
        assert_eq!(fee(0), TaoBalance::new(0));
        // Half a rao is a tie and rounds down.
        assert_eq!(fee(1), TaoBalance::new(0));
        assert_eq!(fee(3), TaoBalance::new(1));
        assert_eq!(fee(150), TaoBalance::new(75));
        assert_eq!(fee(151), TaoBalance::new(75));
        assert_eq!(fee(u64::MAX), TaoBalance::new(u64::MAX / 2));
    });
}

#[test]
fn storage_fee_parameters_apply_to_the_shared_runtime_quote_immediately() {
    new_test_ext().execute_with(|| {
        let call = RuntimeCall::Balances(pallet_balances::Call::<Runtime>::transfer_keep_alive {
            dest: AccountId::from([2_u8; 32]).into(),
            value: TaoBalance::new(1_000_000_000),
        });
        let info = call.get_dispatch_info();
        subtensor_transaction_fee::transaction_fee_parameters::WeightFeePerRefTime::<Runtime>::put(
            sp_runtime::Perbill::zero(),
        );
        subtensor_transaction_fee::transaction_fee_parameters::LengthFeePerByte::<Runtime>::put(
            sp_runtime::Perbill::zero(),
        );
        subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<Runtime>::put(
            sp_runtime::FixedU128::from_u32(0),
        );
        pallet_transaction_payment::NextFeeMultiplier::<Runtime>::put(
            sp_runtime::FixedU128::from_u32(0),
        );
        assert_eq!(
            TransactionPayment::compute_fee(147, &info, TaoBalance::new(0)),
            TaoBalance::new(0)
        );
        assert_eq!(
            subtensor_transaction_fee::RuntimeMinimumFeeMultiplier::<Runtime>::get(),
            sp_runtime::FixedU128::from_u32(0)
        );
        assert_eq!(
            <<Runtime as pallet_transaction_payment::Config>::OperationalFeeMultiplier as Get<
                u8,
            >>::get(),
            5_u8
        );
        assert_eq!(
            <Runtime as pallet_subtensor::Config>::KeySwapCost::get(),
            TaoBalance::new(100_000_000)
        );
        assert_eq!(
            <Runtime as pallet_subtensor::Config>::KeySwapOnSubnetCost::get(),
            TaoBalance::new(1_000_000)
        );
        assert_eq!(
            SubtensorModule::get_key_swap_cost(),
            TaoBalance::new(100_000_000)
        );
        assert_eq!(
            SubtensorModule::get_key_swap_on_subnet_cost(),
            TaoBalance::new(1_000_000)
        );
        subtensor_transaction_fee::transaction_fee_parameters::ColdkeySwapCost::<Runtime>::put(
            TaoBalance::new(0),
        );
        subtensor_transaction_fee::transaction_fee_parameters::HotkeySwapCost::<Runtime>::put(
            TaoBalance::new(0),
        );
        // Metadata constants stay static for CheckMetadataHash / SDK compatibility.
        assert_eq!(
            <Runtime as pallet_subtensor::Config>::KeySwapCost::get(),
            TaoBalance::new(100_000_000)
        );
        assert_eq!(
            <Runtime as pallet_subtensor::Config>::KeySwapOnSubnetCost::get(),
            TaoBalance::new(1_000_000)
        );
        // Runtime execution reads the root-tunable storage immediately.
        assert_eq!(SubtensorModule::get_key_swap_cost(), TaoBalance::new(0));
        assert_eq!(
            SubtensorModule::get_key_swap_on_subnet_cost(),
            TaoBalance::new(0)
        );
    });
}

#[test]
fn plain_transfer_fee_matches_hand_arithmetic() {
    new_test_ext().execute_with(|| {
        let call = RuntimeCall::Balances(pallet_balances::Call::<Runtime>::transfer_keep_alive {
            dest: AccountId::from([2_u8; 32]).into(),
            value: TaoBalance::new(1_000_000_000),
        });
        let info = call.get_dispatch_info();
        let len: u32 = 147;

        let base_extrinsic = BlockWeights::get()
            .get(DispatchClass::Normal)
            .base_extrinsic
            .ref_time();
        let expected = nearest_rao(u128::from(base_extrinsic), WEIGHT_FEE_PPB)
            .saturating_add(nearest_rao(u128::from(len), LENGTH_FEE_PPB))
            .saturating_add(nearest_rao(
                u128::from(info.total_weight().ref_time()),
                WEIGHT_FEE_PPB,
            ));

        let quoted = TransactionPayment::compute_fee(len, &info, TaoBalance::new(0));
        assert_eq!(quoted, TaoBalance::new(expected));
        // Roughly 0.00007 TAO: under half the 0.000166 TAO a plain transfer cost on 466.
        assert!((60_000..=100_000).contains(&expected), "{expected} rao");
    });
}

#[test]
fn targeted_fee_adjustment_pins_threshold_step_and_bounds() {
    new_test_ext().execute_with(|| {
        let max_normal = BlockWeights::get()
            .get(DispatchClass::Normal)
            .max_total
            .expect("normal max_total configured")
            .ref_time();
        let target = max_normal / 4; // 25% of Normal capacity, independent of TargetBlockFullness.
        let min = Multiplier::saturating_from_rational(1, 5);
        let max = Multiplier::saturating_from_integer(1);
        subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<Runtime>::put(
            min,
        );
        assert_eq!(
            subtensor_transaction_fee::RuntimeMinimumFeeMultiplier::<Runtime>::get(),
            min
        );
        assert_eq!(
            <Runtime as pallet_transaction_payment::Config>::FeeMultiplierUpdate::min(),
            min
        );
        assert_eq!(MaximumMultiplier::get(), max);

        let finalize = |block: BlockNumber, normal_ref_time: u64| {
            System::set_block_consumed_resources(Weight::from_parts(normal_ref_time, 0), 0);
            <TransactionPayment as Hooks<BlockNumber>>::on_finalize(block);
            NextFeeMultiplier::<Runtime>::get()
        };

        // First empty block from 1.0x: 1 - (0.005 * 0.25 - 0.5 * (0.005 * 0.25)^2) = 0.99875078125.
        let first_empty = finalize(1, 0);
        assert_eq!(first_empty, Multiplier::from_inner(998_750_781_250_000_000));

        // Exactly at 25% leaves the multiplier unchanged; 1 ps below drops, 1 ps above rises.
        assert_eq!(finalize(2, target), first_empty);
        assert!(finalize(3, target - 1) < first_empty);

        // Floor clamps on empty blocks and rises strictly 1 ps above 25%.
        NextFeeMultiplier::<Runtime>::put(min);
        assert_eq!(finalize(4, 0), min);
        assert!(finalize(5, target + 1) > min);

        // A zero floor must still recover promptly under congestion, despite
        // the proportional upstream adjustment rounding to zero at that floor.
        subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<Runtime>::put(
            Multiplier::zero(),
        );
        NextFeeMultiplier::<Runtime>::put(Multiplier::zero());
        let recovered = finalize(6, target + 1);
        assert!(recovered > Multiplier::from_inner(1));
        assert_eq!(finalize(6, target), recovered);

        // Ceiling clamps at 1.0x even on 100%-full blocks.
        NextFeeMultiplier::<Runtime>::put(max);
        assert_eq!(finalize(6, max_normal), max);

        // Even if storage somehow holds a floor above 1.0x (1.5x), on_finalize must not panic.
        let above_max = Multiplier::saturating_from_rational(3, 2);
        subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<Runtime>::put(
            above_max,
        );
        NextFeeMultiplier::<Runtime>::put(above_max);
        assert_eq!(finalize(7, max_normal), max);
        assert_eq!(finalize(8, 0), max);

        // Restore floor to min before the remaining decay check.
        subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<Runtime>::put(
            min,
        );
        NextFeeMultiplier::<Runtime>::put(max);

        // Heavy Mandatory/Operational load with zero Normal weight still decays the multiplier.
        System::set_block_consumed_resources(Weight::zero(), 0);
        System::register_extra_weight_unchecked(
            Weight::from_parts(2_500_000_000_000, 0),
            DispatchClass::Mandatory,
        );
        System::register_extra_weight_unchecked(
            Weight::from_parts(500_000_000_000, 0),
            DispatchClass::Operational,
        );
        <TransactionPayment as Hooks<BlockNumber>>::on_finalize(9);
        assert_eq!(NextFeeMultiplier::<Runtime>::get(), first_empty);
    });
}
