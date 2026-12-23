#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use approx::assert_abs_diff_eq;
use frame_support::weights::WeightMeter;
use frame_support::{assert_noop, assert_ok};
use sp_arithmetic::Perquintill;
use sp_runtime::DispatchError;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{NetUid, Token};
use subtensor_swap_interface::{Order as OrderT, SwapHandler};

use super::*;
use crate::mock::*;
use crate::pallet::swap_step::*;

// Run all tests:
// cargo test --package pallet-subtensor-swap --lib -- pallet::tests --nocapture

#[allow(dead_code)]
fn get_min_price() -> U64F64 {
    U64F64::from_num(Pallet::<Test>::min_price_inner::<TaoBalance>())
        / U64F64::from_num(1_000_000_000)
}

#[allow(dead_code)]
fn get_max_price() -> U64F64 {
    U64F64::from_num(Pallet::<Test>::max_price_inner::<TaoBalance>())
        / U64F64::from_num(1_000_000_000)
}

mod dispatchables {
    use super::*;

    /// Commits prior state so the overlay contains only writes performed by `f`.
    /// Same-value writes remain visible, unlike comparisons based on the storage root.
    fn written_keys(ext: &mut sp_io::TestExternalities, f: impl FnOnce()) -> Vec<Vec<u8>> {
        ext.commit_all().unwrap();
        ext.execute_with(f);
        ext.overlayed_changes()
            .changes()
            .map(|(key, _)| key.clone())
            .collect()
    }

    #[test]
    fn test_default_fee_rate_preserves_subnet_overrides_and_allows_zero() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);
            let other_netuid = NetUid::from(2);
            assert_eq!(DefaultFeeRateStore::<Test>::get(), 33);
            assert_eq!(FeeRate::<Test>::get(netuid), 33);
            assert_noop!(
                Swap::set_default_fee_rate(RuntimeOrigin::signed(666), 0),
                DispatchError::BadOrigin
            );
            assert_ok!(Swap::set_default_fee_rate(RuntimeOrigin::root(), 0));
            assert_eq!(DefaultFeeRateStore::<Test>::get(), 0);
            assert_eq!(Swap::effective_fee_rate(netuid), 0);
            assert_ok!(Swap::set_fee_rate(RuntimeOrigin::root(), netuid, 500));
            assert_ok!(Swap::set_default_fee_rate(RuntimeOrigin::root(), 22));
            assert_eq!(Swap::effective_fee_rate(netuid), 500);
            assert_eq!(Swap::effective_fee_rate(other_netuid), 22);
            // Explicit zero override must be distinguished from an absent override.
            assert_ok!(Swap::set_fee_rate(RuntimeOrigin::root(), netuid, 0));
            assert_eq!(Swap::effective_fee_rate(netuid), 0);
            assert_eq!(Swap::effective_fee_rate(other_netuid), 22);
            assert_ok!(Swap::clear_fee_rate(RuntimeOrigin::root(), netuid));
            assert_eq!(Swap::effective_fee_rate(netuid), 22);
            assert_eq!(FeeRate::<Test>::get(netuid), 33);
            assert_noop!(
                Swap::set_default_fee_rate(RuntimeOrigin::root(), MaxFeeRate::get() + 1),
                Error::<Test>::FeeRateTooHigh
            );
        });
    }

    #[test]
    fn test_set_fee_rate() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);
            let fee_rate = 500; // 0.76% fee

            assert_noop!(
                Swap::set_fee_rate(RuntimeOrigin::signed(666), netuid, fee_rate),
                DispatchError::BadOrigin
            );

            assert_ok!(Swap::set_fee_rate(RuntimeOrigin::root(), netuid, fee_rate));

            // Check that fee rate was set correctly
            assert_eq!(Swap::effective_fee_rate(netuid), fee_rate);

            // Verify fee rate validation - should fail if too high
            let too_high_fee = MaxFeeRate::get() + 1;
            assert_noop!(
                Swap::set_fee_rate(RuntimeOrigin::root(), netuid, too_high_fee),
                Error::<Test>::FeeRateTooHigh
            );
        });
    }

    fn perquintill_to_f64(p: Perquintill) -> f64 {
        let parts = p.deconstruct() as f64;
        parts / 1_000_000_000_000_000_000_f64
    }

    /// cargo test --package pallet-subtensor-swap --lib -- pallet::tests::dispatchables::test_adjust_protocol_liquidity_happy --exact --nocapture
    #[test]
    fn test_adjust_protocol_liquidity_happy() {
        // test case: tao_delta, alpha_delta
        [
            (0_u64, 0_u64),
            (0_u64, 1_u64),
            (1_u64, 0_u64),
            (1_u64, 1_u64),
            (0_u64, 10_u64),
            (10_u64, 0_u64),
            (10_u64, 10_u64),
            (0_u64, 100_u64),
            (100_u64, 0_u64),
            (100_u64, 100_u64),
            (0_u64, 1_000_u64),
            (1_000_u64, 0_u64),
            (1_000_u64, 1_000_u64),
            (1_000_000_u64, 0_u64),
            (0_u64, 1_000_000_u64),
            (1_000_000_u64, 1_000_000_u64),
            (1_000_000_000_u64, 0_u64),
            (0_u64, 1_000_000_000_u64),
            (1_000_000_000_u64, 1_000_000_000_u64),
            (1_000_000_000_000_u64, 0_u64),
            (0_u64, 1_000_000_000_000_u64),
            (1_000_000_000_000_u64, 1_000_000_000_000_u64),
            (1_u64, 2_u64),
            (2_u64, 1_u64),
            (10_u64, 20_u64),
            (20_u64, 10_u64),
            (100_u64, 200_u64),
            (200_u64, 100_u64),
            (1_000_u64, 2_000_u64),
            (2_000_u64, 1_000_u64),
            (1_000_000_u64, 2_000_000_u64),
            (2_000_000_u64, 1_000_000_u64),
            (1_000_000_000_u64, 2_000_000_000_u64),
            (2_000_000_000_u64, 1_000_000_000_u64),
            (1_000_000_000_000_u64, 2_000_000_000_000_u64),
            (2_000_000_000_000_u64, 1_000_000_000_000_u64),
            (1_234_567_u64, 2_432_765_u64),
            (1_234_567_u64, 2_432_765_890_u64),
        ]
        .into_iter()
        .for_each(|(tao_delta, alpha_delta)| {
            new_test_ext().execute_with(|| {
                let netuid = NetUid::from(1);
                let tao_delta = TaoBalance::from(tao_delta);
                let alpha_delta = AlphaBalance::from(alpha_delta);

                // Initialize reserves and price
                let tao = TaoBalance::from(1_000_000_000_000_u64);
                let alpha = AlphaBalance::from(4_000_000_000_000_u64);
                TaoReserve::set_mock_reserve(netuid, tao);
                AlphaReserve::set_mock_reserve(netuid, alpha);
                let price_before = Swap::current_price(netuid);

                // Adjust reserves
                Swap::adjust_protocol_liquidity(netuid, tao_delta, alpha_delta);
                TaoReserve::set_mock_reserve(netuid, tao + tao_delta);
                AlphaReserve::set_mock_reserve(netuid, alpha + alpha_delta);

                // Check that price didn't change
                let price_after = Swap::current_price(netuid);
                assert_abs_diff_eq!(
                    price_before.to_num::<f64>(),
                    price_after.to_num::<f64>(),
                    epsilon = price_before.to_num::<f64>() / 1_000_000_000_000.
                );

                // Check that reserve weight was properly updated
                let new_tao = u64::from(tao + tao_delta) as f64;
                let new_alpha = u64::from(alpha + alpha_delta) as f64;
                let expected_quote_weight =
                    new_tao / (new_alpha * price_before.to_num::<f64>() + new_tao);
                let expected_quote_weight_delta = expected_quote_weight - 0.5;
                let res_weights = SwapBalancer::<Test>::get(netuid);
                let actual_quote_weight_delta =
                    perquintill_to_f64(res_weights.get_quote_weight()) - 0.5;
                let eps = expected_quote_weight / 1_000_000_000_000.;
                assert_abs_diff_eq!(
                    expected_quote_weight_delta,
                    actual_quote_weight_delta,
                    epsilon = eps
                );
            });
        });
    }

    #[test]
    fn test_adjust_protocol_liquidity_materializes_tao_when_reservoiring_tao() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);

            let tao = TaoBalance::from(1_000_u64);
            let alpha = AlphaBalance::from(1_000_u64);
            TaoReserve::set_mock_reserve(netuid, tao);
            AlphaReserve::set_mock_reserve(netuid, alpha);

            let (price_active_tao, price_active_alpha) = Swap::adjust_protocol_liquidity(
                netuid,
                TaoBalance::from(200_000_u64),
                AlphaBalance::from(1_000_u64),
            );

            assert_eq!(price_active_tao, TaoBalance::ZERO);
            assert_eq!(price_active_alpha, AlphaBalance::from(1_000_u64));
            assert_eq!(
                BalancerTaoReservoir::<Test>::get(netuid),
                TaoBalance::from(200_000_u64)
            );
            assert_eq!(
                BalancerAlphaReservoir::<Test>::get(netuid),
                AlphaBalance::ZERO
            );
            assert!(!BalancerAlphaReservoir::<Test>::contains_key(netuid));
        });
    }

    #[test]
    fn test_adjust_protocol_liquidity_materializes_alpha_when_reservoiring_alpha() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);

            let tao = TaoBalance::from(1_000_u64);
            let alpha = AlphaBalance::from(1_000_u64);
            TaoReserve::set_mock_reserve(netuid, tao);
            AlphaReserve::set_mock_reserve(netuid, alpha);

            let (price_active_tao, price_active_alpha) = Swap::adjust_protocol_liquidity(
                netuid,
                TaoBalance::from(1_000_u64),
                AlphaBalance::from(200_000_u64),
            );

            assert_eq!(price_active_tao, TaoBalance::from(1_000_u64));
            assert_eq!(price_active_alpha, AlphaBalance::ZERO);
            assert_eq!(BalancerTaoReservoir::<Test>::get(netuid), TaoBalance::ZERO);
            assert!(!BalancerTaoReservoir::<Test>::contains_key(netuid));
            assert_eq!(
                BalancerAlphaReservoir::<Test>::get(netuid),
                AlphaBalance::from(200_000_u64)
            );
        });
    }

    #[test]
    fn test_adjust_protocol_liquidity_retries_reservoir_with_new_injection() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);

            let mut tao = TaoBalance::from(1_000_u64);
            let mut alpha = AlphaBalance::from(1_000_u64);
            TaoReserve::set_mock_reserve(netuid, tao);
            AlphaReserve::set_mock_reserve(netuid, alpha);

            let (price_active_tao, price_active_alpha) = Swap::adjust_protocol_liquidity(
                netuid,
                TaoBalance::from(200_000_u64),
                AlphaBalance::from(1_000_u64),
            );
            assert_eq!(price_active_tao, TaoBalance::ZERO);
            assert_eq!(price_active_alpha, AlphaBalance::from(1_000_u64));
            tao += price_active_tao;
            alpha += price_active_alpha;
            TaoReserve::set_mock_reserve(netuid, tao);
            AlphaReserve::set_mock_reserve(netuid, alpha);

            let (price_active_tao, price_active_alpha) = Swap::adjust_protocol_liquidity(
                netuid,
                TaoBalance::from(1_000_u64),
                AlphaBalance::from(200_000_u64),
            );

            assert!(price_active_tao >= TaoBalance::from(1_000_u64));
            assert!(price_active_alpha >= AlphaBalance::from(200_000_u64));
            assert_eq!(BalancerTaoReservoir::<Test>::get(netuid), TaoBalance::ZERO);
            assert_eq!(
                BalancerAlphaReservoir::<Test>::get(netuid),
                AlphaBalance::ZERO
            );
            assert!(!BalancerTaoReservoir::<Test>::contains_key(netuid));
            assert!(!BalancerAlphaReservoir::<Test>::contains_key(netuid));
        });
    }

    #[test]
    fn test_adjust_protocol_liquidity_activates_reservoir_amounts() {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);

            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_000_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_u64));
            BalancerTaoReservoir::<Test>::insert(netuid, TaoBalance::from(10_000_u64));
            BalancerAlphaReservoir::<Test>::insert(netuid, AlphaBalance::from(20_000_u64));

            let tao_delta = TaoBalance::from(300_u64);
            let alpha_delta = AlphaBalance::from(400_u64);
            let (price_active_tao, price_active_alpha) =
                Swap::adjust_protocol_liquidity(netuid, tao_delta, alpha_delta);

            assert_eq!(price_active_tao, TaoBalance::from(10_300_u64));
            assert_eq!(price_active_alpha, AlphaBalance::from(20_400_u64));
            assert_eq!(BalancerTaoReservoir::<Test>::get(netuid), TaoBalance::ZERO);
            assert_eq!(
                BalancerAlphaReservoir::<Test>::get(netuid),
                AlphaBalance::ZERO
            );
            assert!(!BalancerTaoReservoir::<Test>::contains_key(netuid));
            assert!(!BalancerAlphaReservoir::<Test>::contains_key(netuid));
        });
    }

    #[test]
    fn test_adjust_protocol_liquidity_skips_unchanged_storage_writes() {
        let netuid = NetUid::from(1);
        let balancer_key = SwapBalancer::<Test>::hashed_key_for(netuid);
        let tao_key = BalancerTaoReservoir::<Test>::hashed_key_for(netuid);
        let alpha_key = BalancerAlphaReservoir::<Test>::hashed_key_for(netuid);
        let mut ext = new_test_ext();

        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_000_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_u64));
            SwapBalancer::<Test>::insert(netuid, Balancer::default());
        });

        // A zero injection leaves an existing balancer unchanged and both reservoirs absent.
        let written = written_keys(&mut ext, || {
            assert_eq!(
                Swap::adjust_protocol_liquidity(netuid, TaoBalance::ZERO, AlphaBalance::ZERO),
                (TaoBalance::ZERO, AlphaBalance::ZERO)
            );
        });
        assert!(!written.contains(&balancer_key));
        assert!(!written.contains(&tao_key));
        assert!(!written.contains(&alpha_key));

        // A deferred TAO balance that remains deferred is not written back either.
        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_u64));
            BalancerTaoReservoir::<Test>::insert(netuid, TaoBalance::from(200_000_u64));
        });
        let written = written_keys(&mut ext, || {
            assert_eq!(
                Swap::adjust_protocol_liquidity(netuid, TaoBalance::ZERO, AlphaBalance::ZERO),
                (TaoBalance::ZERO, AlphaBalance::ZERO)
            );
        });
        assert!(!written.contains(&balancer_key));
        assert!(!written.contains(&tao_key));
        assert!(!written.contains(&alpha_key));
    }

    #[test]
    fn test_adjust_protocol_liquidity_writes_only_changed_storage() {
        let netuid = NetUid::from(1);
        let balancer_key = SwapBalancer::<Test>::hashed_key_for(netuid);
        let tao_key = BalancerTaoReservoir::<Test>::hashed_key_for(netuid);
        let alpha_key = BalancerAlphaReservoir::<Test>::hashed_key_for(netuid);
        let mut ext = new_test_ext();

        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_000_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_u64));
            SwapBalancer::<Test>::insert(netuid, Balancer::default());
        });

        // A one-sided injection updates the balancer but does not touch absent reservoirs.
        let written = written_keys(&mut ext, || {
            assert_eq!(
                Swap::adjust_protocol_liquidity(
                    netuid,
                    TaoBalance::from(100_u64),
                    AlphaBalance::ZERO
                ),
                (TaoBalance::from(100_u64), AlphaBalance::ZERO)
            );
        });
        assert!(written.contains(&balancer_key));
        assert!(!written.contains(&tao_key));
        assert!(!written.contains(&alpha_key));

        // Existing reservoirs are removed when they become price-active.
        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_100_u64));
            BalancerTaoReservoir::<Test>::insert(netuid, TaoBalance::from(100_u64));
            BalancerAlphaReservoir::<Test>::insert(netuid, AlphaBalance::from(100_u64));
        });
        let written = written_keys(&mut ext, || {
            let (active_tao, active_alpha) =
                Swap::adjust_protocol_liquidity(netuid, TaoBalance::ZERO, AlphaBalance::ZERO);
            assert_eq!(active_tao, TaoBalance::from(100_u64));
            assert_eq!(active_alpha, AlphaBalance::from(100_u64));
        });
        assert!(written.contains(&tao_key));
        assert!(written.contains(&alpha_key));

        // Explicit zero rows are still removed, preserving the old storage representation.
        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_200_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_100_u64));
            BalancerTaoReservoir::<Test>::insert(netuid, TaoBalance::ZERO);
            BalancerAlphaReservoir::<Test>::insert(netuid, AlphaBalance::ZERO);
        });
        let written = written_keys(&mut ext, || {
            Swap::adjust_protocol_liquidity(netuid, TaoBalance::ZERO, AlphaBalance::ZERO);
            assert!(!BalancerTaoReservoir::<Test>::contains_key(netuid));
            assert!(!BalancerAlphaReservoir::<Test>::contains_key(netuid));
        });
        assert!(written.contains(&tao_key));
        assert!(written.contains(&alpha_key));
    }

    #[test]
    fn test_adjust_protocol_liquidity_materializes_absent_default_balancer() {
        let netuid = NetUid::from(1);
        let balancer_key = SwapBalancer::<Test>::hashed_key_for(netuid);
        let mut ext = new_test_ext();

        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_000_u64));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_u64));
            SwapBalancer::<Test>::remove(netuid);
        });

        let written = written_keys(&mut ext, || {
            Swap::adjust_protocol_liquidity(netuid, TaoBalance::ZERO, AlphaBalance::ZERO);
            assert!(SwapBalancer::<Test>::contains_key(netuid));
        });
        assert!(written.contains(&balancer_key));
    }

    /// This test case verifies that small gradual injections (like emissions in every block)
    /// in the worst case
    ///   - Do not cause price to change
    ///   - Result in the same weight change as one large injection
    ///
    /// This is a long test that only tests validity of weights math. Run again if changing
    /// Balancer::update_weights_for_added_liquidity
    ///
    /// cargo test --package pallet-subtensor-swap --lib -- pallet::tests::dispatchables::test_adjust_protocol_liquidity_deltas --exact --nocapture
    #[ignore]
    #[test]
    fn test_adjust_protocol_liquidity_deltas() {
        // The number of times (blocks) over which gradual injections will be made
        // One year price drift due to precision is under 1e-6
        const ITERATIONS: u64 = 2_700_000;
        const PRICE_PRECISION: f64 = 0.000_001;
        const PREC_LARGE_DELTA: f64 = 0.001;
        const WEIGHT_PRECISION: f64 = 0.000_000_000_000_000_001;

        let initial_tao_reserve = TaoBalance::from(1_000_000_000_000_000_u64);
        let initial_alpha_reserve = AlphaBalance::from(10_000_000_000_000_000_u64);

        // test case: tao_delta, alpha_delta, price_precision
        [
            (0_u64, 0_u64, PRICE_PRECISION),
            (0_u64, 1_u64, PRICE_PRECISION),
            (1_u64, 0_u64, PRICE_PRECISION),
            (1_u64, 1_u64, PRICE_PRECISION),
            (0_u64, 10_u64, PRICE_PRECISION),
            (10_u64, 0_u64, PRICE_PRECISION),
            (10_u64, 10_u64, PRICE_PRECISION),
            (0_u64, 100_u64, PRICE_PRECISION),
            (100_u64, 0_u64, PRICE_PRECISION),
            (100_u64, 100_u64, PRICE_PRECISION),
            (0_u64, 987_u64, PRICE_PRECISION),
            (987_u64, 0_u64, PRICE_PRECISION),
            (876_u64, 987_u64, PRICE_PRECISION),
            (0_u64, 1_000_u64, PRICE_PRECISION),
            (1_000_u64, 0_u64, PRICE_PRECISION),
            (1_000_u64, 1_000_u64, PRICE_PRECISION),
            (0_u64, 1_234_u64, PRICE_PRECISION),
            (1_234_u64, 0_u64, PRICE_PRECISION),
            (1_234_u64, 4_321_u64, PRICE_PRECISION),
            (1_234_000_u64, 4_321_000_u64, PREC_LARGE_DELTA),
            (1_234_u64, 4_321_000_u64, PREC_LARGE_DELTA),
        ]
        .into_iter()
        .for_each(|(tao_delta, alpha_delta, price_precision)| {
            new_test_ext().execute_with(|| {
                let netuid1 = NetUid::from(1);

                let tao_delta = TaoBalance::from(tao_delta);
                let alpha_delta = AlphaBalance::from(alpha_delta);

                // Initialize realistically large reserves
                let mut tao = initial_tao_reserve;
                let mut alpha = initial_alpha_reserve;
                TaoReserve::set_mock_reserve(netuid1, tao);
                AlphaReserve::set_mock_reserve(netuid1, alpha);
                let price_before = Swap::current_price(netuid1);

                // Adjust reserves gradually
                for _ in 0..ITERATIONS {
                    Swap::adjust_protocol_liquidity(netuid1, tao_delta, alpha_delta);
                    tao += tao_delta;
                    alpha += alpha_delta;
                    TaoReserve::set_mock_reserve(netuid1, tao);
                    AlphaReserve::set_mock_reserve(netuid1, alpha);
                }
                // Check that price didn't change
                let price_after = Swap::current_price(netuid1);
                assert_abs_diff_eq!(
                    price_before.to_num::<f64>(),
                    price_after.to_num::<f64>(),
                    epsilon = price_precision
                );

                /////////////////////////
                // Now do one-time big injection with another netuid and compare weights
                let netuid2 = NetUid::from(2);

                // Initialize same large reserves
                TaoReserve::set_mock_reserve(netuid2, initial_tao_reserve);
                AlphaReserve::set_mock_reserve(netuid2, initial_alpha_reserve);

                // Adjust reserves by one large amount at once
                let tao_delta_once = TaoBalance::from(ITERATIONS * u64::from(tao_delta));
                let alpha_delta_once = AlphaBalance::from(ITERATIONS * u64::from(alpha_delta));
                Swap::adjust_protocol_liquidity(netuid2, tao_delta_once, alpha_delta_once);
                TaoReserve::set_mock_reserve(netuid2, initial_tao_reserve + tao_delta_once);
                AlphaReserve::set_mock_reserve(netuid2, initial_alpha_reserve + alpha_delta_once);

                // Compare reserve weights for netuid 1 and 2
                let res_weights1 = SwapBalancer::<Test>::get(netuid1);
                let res_weights2 = SwapBalancer::<Test>::get(netuid2);
                let actual_quote_weight1 = perquintill_to_f64(res_weights1.get_quote_weight());
                let actual_quote_weight2 = perquintill_to_f64(res_weights2.get_quote_weight());
                assert_abs_diff_eq!(
                    actual_quote_weight1,
                    actual_quote_weight2,
                    epsilon = WEIGHT_PRECISION
                );
            });
        });
    }

    /// Should work ok when initial alpha is zero
    /// cargo test --package pallet-subtensor-swap --lib -- pallet::tests::dispatchables::test_adjust_protocol_liquidity_zero_alpha --exact --nocapture
    #[test]
    fn test_adjust_protocol_liquidity_zero_alpha() {
        // test case: tao_delta, alpha_delta
        [
            (0_u64, 0_u64),
            (0_u64, 1_u64),
            (1_u64, 0_u64),
            (1_u64, 1_u64),
            (0_u64, 10_u64),
            (10_u64, 0_u64),
            (10_u64, 10_u64),
            (0_u64, 100_u64),
            (100_u64, 0_u64),
            (100_u64, 100_u64),
            (0_u64, 1_000_u64),
            (1_000_u64, 0_u64),
            (1_000_u64, 1_000_u64),
            (1_000_000_u64, 0_u64),
            (0_u64, 1_000_000_u64),
            (1_000_000_u64, 1_000_000_u64),
            (1_000_000_000_u64, 0_u64),
            (0_u64, 1_000_000_000_u64),
            (1_000_000_000_u64, 1_000_000_000_u64),
            (1_000_000_000_000_u64, 0_u64),
            (0_u64, 1_000_000_000_000_u64),
            (1_000_000_000_000_u64, 1_000_000_000_000_u64),
            (1_u64, 2_u64),
            (2_u64, 1_u64),
            (10_u64, 20_u64),
            (20_u64, 10_u64),
            (100_u64, 200_u64),
            (200_u64, 100_u64),
            (1_000_u64, 2_000_u64),
            (2_000_u64, 1_000_u64),
            (1_000_000_u64, 2_000_000_u64),
            (2_000_000_u64, 1_000_000_u64),
            (1_000_000_000_u64, 2_000_000_000_u64),
            (2_000_000_000_u64, 1_000_000_000_u64),
            (1_000_000_000_000_u64, 2_000_000_000_000_u64),
            (2_000_000_000_000_u64, 1_000_000_000_000_u64),
            (1_234_567_u64, 2_432_765_u64),
            (1_234_567_u64, 2_432_765_890_u64),
        ]
        .into_iter()
        .for_each(|(tao_delta, alpha_delta)| {
            new_test_ext().execute_with(|| {
                let netuid = NetUid::from(1);

                let tao_delta = TaoBalance::from(tao_delta);
                let alpha_delta = AlphaBalance::from(alpha_delta);

                // Initialize reserves and price
                // broken state: Zero price because of zero alpha reserve
                let tao = TaoBalance::from(1_000_000_000_000_u64);
                let alpha = AlphaBalance::from(0_u64);
                TaoReserve::set_mock_reserve(netuid, tao);
                AlphaReserve::set_mock_reserve(netuid, alpha);
                let price_before = Swap::current_price(netuid);
                assert_eq!(price_before, U64F64::from_num(0));
                let new_tao = u64::from(tao + tao_delta) as f64;
                let new_alpha = u64::from(alpha + alpha_delta) as f64;

                // Adjust reserves
                Swap::adjust_protocol_liquidity(netuid, tao_delta, alpha_delta);
                TaoReserve::set_mock_reserve(netuid, tao + tao_delta);
                AlphaReserve::set_mock_reserve(netuid, alpha + alpha_delta);

                let res_weights = SwapBalancer::<Test>::get(netuid);
                let actual_quote_weight = perquintill_to_f64(res_weights.get_quote_weight());

                // Check that price didn't change
                let price_after = Swap::current_price(netuid);
                if new_alpha == 0. {
                    // If the pool state is still broken (∆x = 0), no change
                    assert_eq!(actual_quote_weight, 0.5);
                    assert_eq!(price_after, U64F64::from_num(0));
                } else {
                    // Price got fixed
                    let expected_price = new_tao / new_alpha;
                    assert_abs_diff_eq!(
                        expected_price,
                        price_after.to_num::<f64>(),
                        epsilon = price_before.to_num::<f64>() / 1_000_000_000_000.
                    );
                    assert_eq!(actual_quote_weight, 0.5);
                }
            });
        });
    }
}

#[test]
fn test_swap_initialization() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);

        // Setup reserves
        let tao = TaoBalance::from(1_000_000_000u64);
        let alpha = AlphaBalance::from(4_000_000_000u64);
        TaoReserve::set_mock_reserve(netuid, tao);
        AlphaReserve::set_mock_reserve(netuid, alpha);

        assert_ok!(Pallet::<Test>::maybe_initialize_palswap(netuid, None));
        assert!(PalSwapInitialized::<Test>::get(netuid));

        // Verify current price is set
        let price = Pallet::<Test>::current_price(netuid);
        let expected_price = U64F64::from_num(0.25_f64);
        assert_abs_diff_eq!(
            price.to_num::<f64>(),
            expected_price.to_num::<f64>(),
            epsilon = 0.000000001
        );

        // Verify that swap reserve weight is initialized
        let reserve_weight = SwapBalancer::<Test>::get(netuid);
        assert_eq!(
            reserve_weight.get_quote_weight(),
            Perquintill::from_rational(1_u64, 2_u64),
        );
    });
}

#[test]
fn test_swap_initialization_with_price() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);

        // Setup reserves, tao / alpha = 0.25
        let tao = TaoBalance::from(1_000_000_000u64);
        let alpha = AlphaBalance::from(4_000_000_000u64);
        TaoReserve::set_mock_reserve(netuid, tao);
        AlphaReserve::set_mock_reserve(netuid, alpha);

        // Initialize with 0.2 price
        assert_ok!(Pallet::<Test>::maybe_initialize_palswap(
            netuid,
            Some(U64F64::from(1u16) / U64F64::from(5u16))
        ));
        assert!(PalSwapInitialized::<Test>::get(netuid));

        // Verify current price is set to 0.2
        let price = Pallet::<Test>::current_price(netuid);
        let expected_price = U64F64::from_num(0.2_f64);
        assert_abs_diff_eq!(
            price.to_num::<f64>(),
            expected_price.to_num::<f64>(),
            epsilon = 0.000000001
        );
    });
}

// cargo test --package pallet-subtensor-swap --lib -- pallet::tests::test_swap_basic --exact --nocapture
#[test]
fn test_swap_basic() {
    new_test_ext().execute_with(|| {
        fn perform_test<Order>(
            netuid: NetUid,
            order: Order,
            limit_price: f64,
            price_should_grow: bool,
        ) where
            Order: OrderT,
            BasicSwapStep<Test, Order::PaidIn, Order::PaidOut>:
                SwapStep<Test, Order::PaidIn, Order::PaidOut>,
        {
            let swap_amount = order.amount().to_u64();

            // Setup swap
            // Price is 0.25
            let initial_tao_reserve = TaoBalance::from(1_000_000_000_u64);
            let initial_alpha_reserve = AlphaBalance::from(4_000_000_000_u64);
            TaoReserve::set_mock_reserve(netuid, initial_tao_reserve);
            AlphaReserve::set_mock_reserve(netuid, initial_alpha_reserve);
            assert_ok!(Pallet::<Test>::maybe_initialize_palswap(netuid, None));

            // Get current price
            let current_price_before = Pallet::<Test>::current_price(netuid);

            // Get reserves
            let tao_reserve = TaoReserve::reserve(netuid.into()).to_u64();
            let alpha_reserve = AlphaReserve::reserve(netuid.into()).to_u64();

            // Expected fee amount
            let fee_rate = Swap::effective_fee_rate(netuid) as f64 / u16::MAX as f64;
            let expected_fee = (swap_amount as f64 * fee_rate) as u64;

            // Calculate expected output amount using f64 math
            // This is a simple case when w1 = w2 = 0.5, so there's no
            // exponentiation needed
            let x = alpha_reserve as f64;
            let y = tao_reserve as f64;
            let expected_output_amount = if price_should_grow {
                x * (1.0 - y / (y + (swap_amount - expected_fee) as f64))
            } else {
                y * (1.0 - x / (x + (swap_amount - expected_fee) as f64))
            };

            // Swap
            let limit_price_fixed = U64F64::from_num(limit_price);
            let swap_result =
                Pallet::<Test>::do_swap(netuid, order.clone(), limit_price_fixed, false, false)
                    .unwrap();
            assert_abs_diff_eq!(
                swap_result.amount_paid_out.to_u64(),
                expected_output_amount as u64,
                epsilon = 1
            );

            assert_abs_diff_eq!(
                swap_result.paid_in_reserve_delta() as u64,
                (swap_amount - expected_fee),
                epsilon = 1
            );
            assert_abs_diff_eq!(
                swap_result.paid_out_reserve_delta() as i64,
                -(expected_output_amount as i64),
                epsilon = 1
            );

            // Update reserves (because it happens outside of do_swap in stake_utils)
            if price_should_grow {
                TaoReserve::set_mock_reserve(
                    netuid,
                    TaoBalance::from(
                        (u64::from(initial_tao_reserve) as i128
                            + swap_result.paid_in_reserve_delta()) as u64,
                    ),
                );
                AlphaReserve::set_mock_reserve(
                    netuid,
                    AlphaBalance::from(
                        (u64::from(initial_alpha_reserve) as i128
                            + swap_result.paid_out_reserve_delta()) as u64,
                    ),
                );
            } else {
                TaoReserve::set_mock_reserve(
                    netuid,
                    TaoBalance::from(
                        (u64::from(initial_tao_reserve) as i128
                            + swap_result.paid_out_reserve_delta()) as u64,
                    ),
                );
                AlphaReserve::set_mock_reserve(
                    netuid,
                    AlphaBalance::from(
                        (u64::from(initial_alpha_reserve) as i128
                            + swap_result.paid_in_reserve_delta()) as u64,
                    ),
                );
            }

            // Assert that price movement is in correct direction
            let current_price_after = Pallet::<Test>::current_price(netuid);
            assert_eq!(
                current_price_after >= current_price_before,
                price_should_grow
            );
        }

        // Current price is 0.25
        // Test case is (order_type, liquidity, limit_price, output_amount)
        perform_test(1.into(), GetAlphaForTao::with_amount(1_000), 1000.0, true);
        perform_test(1.into(), GetAlphaForTao::with_amount(2_000), 1000.0, true);
        perform_test(1.into(), GetAlphaForTao::with_amount(123_456), 1000.0, true);
        perform_test(2.into(), GetTaoForAlpha::with_amount(1_000), 0.0001, false);
        perform_test(2.into(), GetTaoForAlpha::with_amount(2_000), 0.0001, false);
        perform_test(
            2.into(),
            GetTaoForAlpha::with_amount(123_456),
            0.0001,
            false,
        );
        perform_test(
            3.into(),
            GetAlphaForTao::with_amount(1_000_000_000),
            1000.0,
            true,
        );
        perform_test(
            3.into(),
            GetAlphaForTao::with_amount(10_000_000_000_u64),
            1000.0,
            true,
        );
    });
}

// cargo test --package pallet-subtensor-swap --lib -- pallet::impls::tests::test_swap_precision_edge_case --exact --show-output
#[test]
fn test_swap_precision_edge_case() {
    // Test case: tao_reserve, alpha_reserve, swap_amount
    [
        (1_000_u64, 1_000_u64, 999_500_u64),
        (1_000_000_u64, 1_000_000_u64, 999_500_000_u64),
    ]
    .into_iter()
    .for_each(|(tao_reserve, alpha_reserve, swap_amount)| {
        new_test_ext().execute_with(|| {
            let netuid = NetUid::from(1);
            let order = GetTaoForAlpha::with_amount(swap_amount);

            // Very low reserves
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(tao_reserve));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(alpha_reserve));

            // Minimum possible limit price
            let limit_price: U64F64 = get_min_price();
            println!("limit_price = {:?}", limit_price);

            // Swap
            let swap_result =
                Pallet::<Test>::do_swap(netuid, order, limit_price, false, true).unwrap();

            assert!(swap_result.amount_paid_out > TaoBalance::ZERO);
        });
    });
}

#[test]
fn test_convert_deltas() {
    new_test_ext().execute_with(|| {
        for (tao, alpha, w_quote, delta_in) in [
            (1500, 1000, 0.5, 1),
            (1500, 1000, 0.5, 10000),
            (1500, 1000, 0.5, 1000000),
            (1500, 1000, 0.5, u64::MAX),
            (1, 1000000, 0.5, 1),
            (1, 1000000, 0.5, 10000),
            (1, 1000000, 0.5, 1000000),
            (1, 1000000, 0.5, u64::MAX),
            (1000000, 1, 0.5, 1),
            (1000000, 1, 0.5, 10000),
            (1000000, 1, 0.5, 1000000),
            (1000000, 1, 0.5, u64::MAX),
            (1500, 1000, 0.50000001, 1),
            (1500, 1000, 0.50000001, 10000),
            (1500, 1000, 0.50000001, 1000000),
            (1500, 1000, 0.50000001, u64::MAX),
            (1, 1000000, 0.50000001, 1),
            (1, 1000000, 0.50000001, 10000),
            (1, 1000000, 0.50000001, 1000000),
            (1, 1000000, 0.50000001, u64::MAX),
            (1000000, 1, 0.50000001, 1),
            (1000000, 1, 0.50000001, 10000),
            (1000000, 1, 0.50000001, 1000000),
            (1000000, 1, 0.50000001, u64::MAX),
            (1500, 1000, 0.49999999, 1),
            (1500, 1000, 0.49999999, 10000),
            (1500, 1000, 0.49999999, 1000000),
            (1500, 1000, 0.49999999, u64::MAX),
            (1, 1000000, 0.49999999, 1),
            (1, 1000000, 0.49999999, 10000),
            (1, 1000000, 0.49999999, 1000000),
            (1, 1000000, 0.49999999, u64::MAX),
            (1000000, 1, 0.49999999, 1),
            (1000000, 1, 0.49999999, 10000),
            (1000000, 1, 0.49999999, 1000000),
            (1000000, 1, 0.49999999, u64::MAX),
            // Low quote weight
            (1500, 1000, 0.1, 1),
            (1500, 1000, 0.1, 10000),
            (1500, 1000, 0.1, 1000000),
            (1500, 1000, 0.1, u64::MAX),
            (1, 1000000, 0.1, 1),
            (1, 1000000, 0.1, 10000),
            (1, 1000000, 0.1, 1000000),
            (1, 1000000, 0.1, u64::MAX),
            (1000000, 1, 0.1, 1),
            (1000000, 1, 0.1, 10000),
            (1000000, 1, 0.1, 1000000),
            (1000000, 1, 0.1, u64::MAX),
            // High quote weight
            (1500, 1000, 0.9, 1),
            (1500, 1000, 0.9, 10000),
            (1500, 1000, 0.9, 1000000),
            (1500, 1000, 0.9, u64::MAX),
            (1, 1000000, 0.9, 1),
            (1, 1000000, 0.9, 10000),
            (1, 1000000, 0.9, 1000000),
            (1, 1000000, 0.9, u64::MAX),
            (1000000, 1, 0.9, 1),
            (1000000, 1, 0.9, 10000),
            (1000000, 1, 0.9, 1000000),
            (1000000, 1, 0.9, u64::MAX),
        ] {
            // Initialize reserves and weights
            let netuid = NetUid::from(1);
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(tao));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(alpha));
            assert_ok!(Pallet::<Test>::maybe_initialize_palswap(netuid, None));

            let w_accuracy = 1_000_000_000_f64;
            let w_quote_pt =
                Perquintill::from_rational((w_quote * w_accuracy) as u128, w_accuracy as u128);
            let bal = Balancer::new(w_quote_pt).unwrap();
            SwapBalancer::<Test>::insert(netuid, &bal);

            // Calculate expected swap results (buy and sell) using f64 math
            let y = tao as f64;
            let x = alpha as f64;
            let d = delta_in as f64;
            let w1_div_w2 = (1. - w_quote) / w_quote;
            let w2_div_w1 = w_quote / (1. - w_quote);
            let expected_sell = y * (1. - (x / (x + d)).powf(w1_div_w2));
            let expected_buy = x * (1. - (y / (y + d)).powf(w2_div_w1));

            let sell_step = BasicSwapStep::<Test, AlphaBalance, TaoBalance>::new(
                alpha.into(),
                tao.into(),
                bal.clone(),
                0,
                U64F64::from_num(0),
            );
            let buy_step = BasicSwapStep::<Test, TaoBalance, AlphaBalance>::new(
                alpha.into(),
                tao.into(),
                bal,
                0,
                U64F64::from_num(0),
            );
            assert_abs_diff_eq!(
                u64::from(SwapStep::convert_deltas(&sell_step, delta_in.into())),
                expected_sell as u64,
                epsilon = 2u64
            );
            assert_abs_diff_eq!(
                u64::from(SwapStep::convert_deltas(&buy_step, delta_in.into())),
                expected_buy as u64,
                epsilon = 2u64
            );
        }
    });
}

#[test]
fn test_rollback_works() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);

        assert_eq!(
            Pallet::<Test>::do_swap(
                netuid,
                GetAlphaForTao::with_amount(1_000_000),
                u64::MAX.into(),
                false,
                true
            )
            .unwrap(),
            Pallet::<Test>::do_swap(
                netuid,
                GetAlphaForTao::with_amount(1_000_000),
                u64::MAX.into(),
                false,
                false
            )
            .unwrap()
        );
    })
}

#[test]
fn test_swap_rejects_input_over_1000x_input_reserve() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000));

        assert_noop!(
            Pallet::<Test>::do_swap(
                netuid,
                GetTaoForAlpha::with_amount(1_000_001),
                get_min_price(),
                true,
                false,
            ),
            Error::<Test>::SwapInputTooLarge
        );
        assert_noop!(
            Pallet::<Test>::do_swap(
                netuid,
                GetAlphaForTao::with_amount(1_000_001),
                get_max_price(),
                true,
                false,
            ),
            Error::<Test>::SwapInputTooLarge
        );
    });
}

#[test]
fn test_sim_swap_rejects_input_over_1000x_input_reserve() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000));

        assert_noop!(
            Pallet::<Test>::sim_swap(netuid, GetTaoForAlpha::with_amount(1_001_000)),
            Error::<Test>::SwapInputTooLarge
        );
        assert_noop!(
            Pallet::<Test>::sim_swap(netuid, GetAlphaForTao::with_amount(1_001_000)),
            Error::<Test>::SwapInputTooLarge
        );
    });
}

#[test]
fn test_swap_allows_input_at_1000x_input_reserve() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000));

        assert_ok!(Pallet::<Test>::do_swap(
            netuid,
            GetTaoForAlpha::with_amount(1_000_000),
            get_min_price(),
            true,
            true,
        ));
        assert_ok!(Pallet::<Test>::do_swap(
            netuid,
            GetAlphaForTao::with_amount(1_000_000),
            get_max_price(),
            true,
            true,
        ));
    });
}

#[allow(dead_code)]
fn bbox(t: U64F64, a: U64F64, b: U64F64) -> U64F64 {
    if t < a {
        a
    } else if t > b {
        b
    } else {
        t
    }
}

#[allow(dead_code)]
fn print_current_price(netuid: NetUid) {
    let current_price = Pallet::<Test>::current_price(netuid);
    log::trace!("Current price: {current_price:.6}");
}

/// Reservoir liquidity is already materialized but not price-active; direct
/// cleanup materializes it into the reserve abstraction before clearing.
#[test]
fn test_clear_protocol_liquidity_clears_nonzero_reservoirs() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(202);

        // Insert map values
        FeeRate::<Test>::insert(netuid, 1_000);
        PalSwapInitialized::<Test>::insert(netuid, true);
        BalancerTaoReservoir::<Test>::insert(netuid, TaoBalance::from(12_345_u64));
        BalancerAlphaReservoir::<Test>::insert(netuid, AlphaBalance::from(67_890_u64));
        let w_quote_pt = Perquintill::from_rational(1u128, 2u128);
        let bal = Balancer::new(w_quote_pt).unwrap();
        SwapBalancer::<Test>::insert(netuid, bal);

        // Sanity: PalSwap is not initialized
        assert!(PalSwapInitialized::<Test>::get(netuid));

        // ACT
        assert!(Pallet::<Test>::do_clear_protocol_liquidity(
            netuid,
            &mut WeightMeter::with_limit(Weight::from_parts(u64::MAX, u64::MAX))
        ));

        assert!(!FeeRate::<Test>::contains_key(netuid));
        assert!(!PalSwapInitialized::<Test>::contains_key(netuid));
        assert!(!SwapBalancer::<Test>::contains_key(netuid));
        assert!(!BalancerTaoReservoir::<Test>::contains_key(netuid));
        assert!(!BalancerAlphaReservoir::<Test>::contains_key(netuid));
    });
}

#[test]
fn test_clear_protocol_liquidity_green_path() {
    new_test_ext().execute_with(|| {
        // --- Arrange ---
        let netuid = NetUid::from(1);

        // Initialize swap state
        assert_ok!(Pallet::<Test>::maybe_initialize_palswap(netuid, None));
        assert!(
            PalSwapInitialized::<Test>::get(netuid),
            "Swap must be initialized"
        );

        // --- Act ---
        // Green path: just clear protocol liquidity and wipe all V3 state.
        assert!(Pallet::<Test>::do_clear_protocol_liquidity(
            netuid,
            &mut WeightMeter::with_limit(Weight::from_parts(u64::MAX, u64::MAX))
        ));

        // Flags
        assert!(!PalSwapInitialized::<Test>::contains_key(netuid));

        // Knobs removed
        assert!(!FeeRate::<Test>::contains_key(netuid));

        // --- And it's idempotent ---
        assert!(Pallet::<Test>::do_clear_protocol_liquidity(
            netuid,
            &mut WeightMeter::with_limit(Weight::from_parts(u64::MAX, u64::MAX))
        ));
        assert!(!PalSwapInitialized::<Test>::contains_key(netuid));
    });
}

// cargo test --package pallet-subtensor-swap --lib -- pallet::tests::test_migrate_swapv3_to_balancer --exact --nocapture
#[test]
fn test_migrate_swapv3_to_balancer() {
    use crate::migrations::migrate_swapv3_to_balancer::deprecated_swap_maps;
    use substrate_fixed::types::U64F64;

    new_test_ext().execute_with(|| {
        let migration =
            crate::migrations::migrate_swapv3_to_balancer::migrate_swapv3_to_balancer::<Test>;
        let netuid = NetUid::from(1);

        // Insert deprecated maps values
        deprecated_swap_maps::AlphaSqrtPrice::<Test>::insert(netuid, U64F64::from_num(1.23));
        deprecated_swap_maps::ScrapReservoirTao::<Test>::insert(netuid, TaoBalance::from(9876));
        deprecated_swap_maps::ScrapReservoirAlpha::<Test>::insert(netuid, AlphaBalance::from(9876));

        // Insert reserves that do not match the 1.23 price
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1_000_000_000));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(4_000_000_000_u64));

        // Run migration
        migration();

        // Test that values are removed from state
        assert!(!deprecated_swap_maps::AlphaSqrtPrice::<Test>::contains_key(
            netuid
        ));
        assert!(!deprecated_swap_maps::ScrapReservoirAlpha::<Test>::contains_key(netuid));

        // Test that subnet price is still 1.23^2
        assert_abs_diff_eq!(
            Swap::current_price(netuid).to_num::<f64>(),
            1.23 * 1.23,
            epsilon = 0.1
        );
    });
}

#[test]
fn test_migrate_swapv3_to_balancer_falls_back_to_default_when_price_init_fails() {
    use crate::migrations::migrate_swapv3_to_balancer::deprecated_swap_maps;
    use substrate_fixed::types::U64F64;

    new_test_ext().execute_with(|| {
        let migration =
            crate::migrations::migrate_swapv3_to_balancer::migrate_swapv3_to_balancer::<Test>;
        let migration_name =
            frame_support::BoundedVec::truncate_from(b"migrate_swapv3_to_balancer".to_vec());
        let netuid = NetUid::from(1);

        deprecated_swap_maps::AlphaSqrtPrice::<Test>::insert(netuid, U64F64::from_num(1));
        deprecated_swap_maps::ScrapReservoirTao::<Test>::insert(netuid, TaoBalance::from(9876));
        deprecated_swap_maps::ScrapReservoirAlpha::<Test>::insert(netuid, AlphaBalance::from(9876));

        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(1));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_000_000_u64));

        migration();

        assert!(!deprecated_swap_maps::AlphaSqrtPrice::<Test>::contains_key(
            netuid
        ));
        assert!(!deprecated_swap_maps::ScrapReservoirTao::<Test>::contains_key(netuid));
        assert!(!deprecated_swap_maps::ScrapReservoirAlpha::<Test>::contains_key(netuid));
        assert!(PalSwapInitialized::<Test>::get(netuid));
        assert_eq!(
            SwapBalancer::<Test>::get(netuid).get_quote_weight(),
            Perquintill::from_rational(1_u64, 2_u64)
        );
        assert!(HasMigrationRun::<Test>::get(&migration_name));
    });
}

#[test]
fn test_swap_storage_cleanup_is_wired_and_cleanup_only() {
    use frame_support::traits::Hooks;
    use sp_io::hashing::twox_128;

    new_test_ext().execute_with(|| {
        let legacy_items = [
            "AlphaSqrtPrice",
            "CurrentTick",
            "EnabledUserLiquidity",
            "FeeGlobalTao",
            "FeeGlobalAlpha",
            "LastPositionId",
            "ScrapReservoirTao",
            "ScrapReservoirAlpha",
            "Ticks",
            "TickIndexBitmapWords",
            "SwapV3Initialized",
            "CurrentLiquidity",
            "Positions",
        ];
        let legacy_keys: sp_std::vec::Vec<_> = legacy_items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut key = [twox_128(b"Swap"), twox_128(item.as_bytes())].concat();
                key.push(index as u8);
                sp_io::storage::set(&key, &[1]);
                key
            })
            .collect();

        let zero_netuid = NetUid::from(1);
        let pending_netuid = NetUid::from(2);
        BalancerTaoReservoir::<Test>::insert(zero_netuid, TaoBalance::ZERO);
        BalancerAlphaReservoir::<Test>::insert(zero_netuid, AlphaBalance::ZERO);
        BalancerTaoReservoir::<Test>::insert(pending_netuid, TaoBalance::from(10));
        BalancerAlphaReservoir::<Test>::insert(pending_netuid, AlphaBalance::from(20));

        <Pallet<Test> as Hooks<u64>>::on_runtime_upgrade();
        for (item, key) in legacy_items.iter().zip(legacy_keys) {
            assert!(
                sp_io::storage::get(&key).is_none(),
                "legacy prefix {item} was not cleared"
            );
        }
        assert!(!BalancerTaoReservoir::<Test>::contains_key(zero_netuid));
        assert!(!BalancerAlphaReservoir::<Test>::contains_key(zero_netuid));
        assert_eq!(
            BalancerTaoReservoir::<Test>::get(pending_netuid),
            TaoBalance::from(10)
        );
        assert_eq!(
            BalancerAlphaReservoir::<Test>::get(pending_netuid),
            AlphaBalance::from(20)
        );

        let migration_name = BoundedVec::truncate_from(b"migrate_swap_storage_cleanup_v2".to_vec());
        assert!(HasMigrationRun::<Test>::get(migration_name));
    });
}

// PROTECTED_REGRESSION: a fixed-point underflow on a skewed pool must not fill a buy above its limit price; changes require explicit human approval.
#[test]
fn test_skewed_buy_underflow_does_not_bypass_limit_price() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let tao_reserve = 100_000_000_000_u64;
        let alpha_reserve = 100_000_000_000_u64;
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(tao_reserve));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(alpha_reserve));

        // w2 = 0.95, w1 = 0.05 -> w2 / w1 = 19; 10x input underflows exp_quote_base to 0.
        let skewed = Balancer::new(Perquintill::from_rational(95u128, 100u128)).unwrap();
        assert_eq!(
            skewed.exp_quote_base(tao_reserve, tao_reserve * 10),
            U64F64::from_num(0)
        );
        SwapBalancer::<Test>::insert(netuid, skewed.clone());
        PalSwapInitialized::<Test>::insert(netuid, true);

        let spot = Pallet::<Test>::current_price(netuid);
        let limit_price = spot * U64F64::from_num(2);
        let res = Pallet::<Test>::do_swap(
            netuid,
            GetAlphaForTao::with_amount(tao_reserve * 1_000),
            limit_price,
            false,
            false,
        )
        .unwrap();

        let expected_net = skewed.calculate_quote_delta_in(spot, limit_price, tao_reserve);
        assert_abs_diff_eq!(res.amount_paid_in.to_u64(), expected_net, epsilon = 2);
        assert!(res.amount_paid_in.to_u64() + res.fee_paid.to_u64() < tao_reserve);
        assert!(alpha_reserve - res.amount_paid_out.to_u64() >= MinimumReserves::get().get());
        let post_price = skewed.calculate_price(
            alpha_reserve - res.amount_paid_out.to_u64(),
            tao_reserve + res.amount_paid_in.to_u64(),
        );
        assert!(post_price <= limit_price + U64F64::from_num(0.001));
    });
}

// PROTECTED_REGRESSION: a swap must never drain a reserve to zero and disable the pool; changes require explicit human approval.
#[test]
fn test_swap_prevents_zero_reserve_and_rolls_back_on_error() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let min_res = MinimumReserves::get().get();

        // Skewed buy and sell whose exp_scaled underflows to 0 round output down to reserve - 1
        // so reserves never reach 0 and 1000x limit-probe calls succeed on skewed pools too.
        for (is_buy, quote_pct) in [(true, 95u128), (false, 5u128)] {
            let reserve = 100_000_000_000_u64;
            TaoReserve::set_mock_reserve(netuid, TaoBalance::from(reserve));
            AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(reserve));
            SwapBalancer::<Test>::insert(
                netuid,
                Balancer::new(Perquintill::from_rational(quote_pct, 100u128)).unwrap(),
            );
            PalSwapInitialized::<Test>::insert(netuid, true);

            for simulate in [false, true] {
                if is_buy {
                    let res = Pallet::<Test>::do_swap(
                        netuid,
                        GetAlphaForTao::with_amount(reserve * 1_000),
                        U64F64::from_bits(u128::MAX),
                        false,
                        simulate,
                    )
                    .unwrap();
                    assert_eq!(res.amount_paid_out.to_u64(), reserve - 1);
                } else {
                    let res = Pallet::<Test>::do_swap(
                        netuid,
                        GetTaoForAlpha::with_amount(reserve * 1_000),
                        U64F64::from_num(0),
                        false,
                        simulate,
                    )
                    .unwrap();
                    assert_eq!(res.amount_paid_out.to_u64(), reserve - 1);
                }
            }
        }

        // Balanced 50/50 1000x probe (as used by get_max_amount_add/remove) leaves >= 1 and succeeds.
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(500_000_000_u64));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(500_000_000_u64));
        SwapBalancer::<Test>::insert(netuid, Balancer::default());
        let probe = Pallet::<Test>::do_swap(
            netuid,
            GetTaoForAlpha::with_amount(500_000_000_u64 * 1_000),
            U64F64::from_num(0),
            false,
            true,
        )
        .unwrap();
        assert!(500_000_000_u64 - probe.amount_paid_out.to_u64() >= 1);

        // Zero-input swap on a zero-input-reserve pool returns (0, 0, 0).
        assert_eq!(
            Balancer::default().exp_base_quote(0, 0),
            U64F64::from_num(1)
        );
        assert_eq!(
            Balancer::default().exp_quote_base(0, 0),
            U64F64::from_num(1)
        );
        TaoReserve::set_mock_reserve(netuid, TaoBalance::ZERO);
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(min_res * 10));
        let zero_in = Pallet::<Test>::do_swap(
            netuid,
            GetAlphaForTao::with_amount(0u64),
            U64F64::from_bits(u128::MAX),
            false,
            true,
        )
        .unwrap();
        assert_eq!(
            (
                zero_in.amount_paid_in,
                zero_in.amount_paid_out,
                zero_in.fee_paid
            ),
            (TaoBalance::ZERO, AlphaBalance::ZERO, TaoBalance::ZERO)
        );

        // Failing swap on an uninitialized pool rolls back PalSwapInitialized and SwapBalancer.
        let fresh = NetUid::from(99);
        TaoReserve::set_mock_reserve(fresh, TaoBalance::from(1_000_u64));
        AlphaReserve::set_mock_reserve(fresh, AlphaBalance::from(1_000_u64));
        assert!(!PalSwapInitialized::<Test>::contains_key(fresh));
        assert_noop!(
            Pallet::<Test>::do_swap(
                fresh,
                GetAlphaForTao::with_amount(100_u64),
                U64F64::from_num(0),
                false,
                false,
            ),
            Error::<Test>::PriceLimitExceeded
        );
        assert!(!PalSwapInitialized::<Test>::contains_key(fresh));
        assert!(!SwapBalancer::<Test>::contains_key(fresh));
    });
}

#[test]
fn test_near_depletion_limit_swap_clamps_and_equal_weight_limit_delta() {
    new_test_ext().execute_with(|| {
        // Near-depletion buy: w_quote = 0.95, tao = 100_000, alpha = 1_000_000_000,
        // requested = 10_000_000, limit = 1_000_000. True post-swap reserve << 1 rao,
        // so the limit must clamp input to 266_384 rao instead of taking all 10_000_000.
        let netuid = NetUid::from(77);
        TaoReserve::set_mock_reserve(netuid, TaoBalance::from(100_000_u64));
        AlphaReserve::set_mock_reserve(netuid, AlphaBalance::from(1_000_000_000_u64));
        let bal = Balancer::new(Perquintill::from_percent(95)).unwrap();
        SwapBalancer::<Test>::insert(netuid, bal);
        PalSwapInitialized::<Test>::insert(netuid, true);

        let res = Pallet::<Test>::do_swap(
            netuid,
            GetAlphaForTao::with_amount(10_000_000_u64),
            U64F64::from_num(1_000_000_u64),
            true,
            true,
        )
        .unwrap();
        assert_eq!(res.amount_paid_in, TaoBalance::from(266_384_u64));

        // 50/50 limit delta hits exact integer square-root boundaries (sqrt(9) == 3).
        let half = Balancer::default();
        assert_eq!(
            half.calculate_quote_delta_in(
                U64F64::from_num(1_u64),
                U64F64::from_num(9_u64),
                1_000_000_000_u64,
            ),
            2_000_000_000_u64
        );
    });
}

#[test]
fn test_prepare_commit_and_reuse_parity() {
    use subtensor_swap_interface::SwapHandler;

    // 1. Uninitialized pool: prepare_swap writes zero keys; commit_prepared_swap matches
    //    do_swap(..., simulate = false) writes and final state bit-for-bit.
    let mut ext_prepared = new_test_ext();
    let mut ext_direct = new_test_ext();
    let netuid = NetUid::from(91);
    let tao = TaoBalance::from(1_000_000_000_000_u64);
    let alpha = AlphaBalance::from(2_000_000_000_000_u64);
    let amount_in = TaoBalance::from(10_000_000_000_u64);
    let max_limit = Pallet::<Test>::max_price_inner::<TaoBalance>();
    let order = GetAlphaForTao::with_amount(amount_in);

    for ext in [&mut ext_prepared, &mut ext_direct] {
        ext.execute_with(|| {
            TaoReserve::set_mock_reserve(netuid, tao);
            AlphaReserve::set_mock_reserve(netuid, alpha);
            FeeRate::<Test>::insert(netuid, 196);
        });
        ext.commit_all().unwrap();
    }

    let mut prepared_out = None;
    ext_prepared.execute_with(|| {
        prepared_out =
            Some(Pallet::<Test>::prepare_swap(netuid, order.clone(), max_limit, false).unwrap());
    });
    assert!(
        ext_prepared.overlayed_changes().changes().next().is_none(),
        "prepare_swap must not write storage"
    );
    let prepared = prepared_out.unwrap();
    assert!(!prepared.initialized);
    assert!(prepared.full_fill_target_price.is_some());

    ext_prepared.execute_with(|| {
        Pallet::<Test>::commit_prepared_swap(&prepared);
    });
    let direct_result = ext_direct.execute_with(|| {
        <Pallet<Test> as SwapHandler>::swap(netuid, order.clone(), max_limit, false, false).unwrap()
    });

    assert_eq!(prepared.result, direct_result);
    let mut prep_keys: Vec<_> = ext_prepared
        .overlayed_changes()
        .changes()
        .map(|(k, _)| k.clone())
        .collect();
    let mut direct_keys: Vec<_> = ext_direct
        .overlayed_changes()
        .changes()
        .map(|(k, _)| k.clone())
        .collect();
    prep_keys.sort();
    direct_keys.sort();
    assert_eq!(prep_keys, direct_keys);
    assert!(!prep_keys.is_empty());
    for key in &prep_keys {
        let prep_val = ext_prepared.execute_with(|| sp_io::storage::get(key));
        let direct_val = ext_direct.execute_with(|| sp_io::storage::get(key));
        assert_eq!(prep_val, direct_val);
    }

    // 2. Reuse checks for buy and sell orders (same limit, looser limit, tighter valid limit,
    //    tighter invalid limit, beyond current price, mismatched amount/netuid/drop_fees,
    //    and clamped partial fill).
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(92);
        let other_netuid = NetUid::from(93);
        TaoReserve::set_mock_reserve(netuid, tao);
        AlphaReserve::set_mock_reserve(netuid, alpha);
        SwapBalancer::<Test>::insert(
            netuid,
            Balancer::new(Perquintill::from_percent(40)).unwrap(),
        );
        PalSwapInitialized::<Test>::insert(netuid, true);
        FeeRate::<Test>::insert(netuid, 196);

        let buy_order = GetAlphaForTao::with_amount(TaoBalance::from(5_000_000_000_u64));
        let buy_prep =
            Pallet::<Test>::prepare_swap(netuid, buy_order.clone(), max_limit, false).unwrap();
        let buy_target = buy_prep.full_fill_target_price.unwrap();
        let buy_target_scaled = buy_target
            .saturating_mul(U64F64::from_num(1_000_000_000_u64))
            .saturating_to_num::<u64>();
        let buy_curr_scaled = buy_prep
            .current_price
            .saturating_mul(U64F64::from_num(1_000_000_000_u64))
            .saturating_to_num::<u64>();

        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep, netuid, &buy_order, max_limit, false
        ));
        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep,
            netuid,
            &buy_order,
            TaoBalance::from(buy_target_scaled.saturating_add(1)),
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep,
            netuid,
            &buy_order,
            TaoBalance::from(buy_target_scaled.saturating_sub(1)),
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep,
            netuid,
            &buy_order,
            TaoBalance::from(buy_curr_scaled),
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep,
            other_netuid,
            &buy_order,
            max_limit,
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep,
            netuid,
            &GetAlphaForTao::with_amount(TaoBalance::from(4_999_999_999_u64)),
            max_limit,
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &buy_prep, netuid, &buy_order, max_limit, true
        ));

        // Clamped buy: reusable ONLY for the exact same price limit.
        let tight_buy_limit = TaoBalance::from(buy_target_scaled.saturating_sub(1));
        let clamped_buy =
            Pallet::<Test>::prepare_swap(netuid, buy_order.clone(), tight_buy_limit, false)
                .unwrap();
        assert!(clamped_buy.full_fill_target_price.is_none());
        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &clamped_buy,
            netuid,
            &buy_order,
            tight_buy_limit,
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &clamped_buy,
            netuid,
            &buy_order,
            max_limit,
            false
        ));

        // Full-fill sell prepared at min_price: reusable at 0 ("no floor"), min_price,
        // and any floor <= target_price (below current_price); rejected above target_price.
        let min_limit = Pallet::<Test>::min_price_inner::<TaoBalance>();
        let sell_order = GetTaoForAlpha::with_amount(AlphaBalance::from(5_000_000_000_u64));
        let sell_prep =
            Pallet::<Test>::prepare_swap(netuid, sell_order.clone(), min_limit, false).unwrap();
        let sell_target = sell_prep.full_fill_target_price.unwrap();
        let sell_target_scaled = sell_target
            .saturating_mul(U64F64::from_num(1_000_000_000_u64))
            .saturating_to_num::<u64>();
        let sell_curr_scaled = sell_prep
            .current_price
            .saturating_mul(U64F64::from_num(1_000_000_000_u64))
            .saturating_to_num::<u64>();

        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &sell_prep,
            netuid,
            &sell_order,
            TaoBalance::ZERO,
            false
        ));
        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &sell_prep,
            netuid,
            &sell_order,
            min_limit,
            false
        ));
        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &sell_prep,
            netuid,
            &sell_order,
            TaoBalance::from(sell_target_scaled),
            false
        ));
        let direct_zero_floor = <Pallet<Test> as SwapHandler>::swap(
            netuid,
            sell_order.clone(),
            TaoBalance::ZERO,
            false,
            true,
        )
        .unwrap();
        assert_eq!(sell_prep.result, direct_zero_floor);
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &sell_prep,
            netuid,
            &sell_order,
            TaoBalance::from(sell_target_scaled.saturating_add(10)),
            false
        ));
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &sell_prep,
            netuid,
            &sell_order,
            TaoBalance::from(sell_curr_scaled.saturating_add(1)),
            false
        ));

        // Clamped sell: rejected when limit changes to 0 ("no floor").
        let tight_sell_limit = TaoBalance::from(sell_target_scaled.saturating_add(10));
        let clamped_sell =
            Pallet::<Test>::prepare_swap(netuid, sell_order.clone(), tight_sell_limit, false)
                .unwrap();
        assert!(clamped_sell.full_fill_target_price.is_none());
        assert!(!Pallet::<Test>::can_reuse_prepared_swap(
            &clamped_sell,
            netuid,
            &sell_order,
            TaoBalance::ZERO,
            false
        ));
        assert!(Pallet::<Test>::can_reuse_prepared_swap(
            &clamped_sell,
            netuid,
            &sell_order,
            tight_sell_limit,
            false
        ));
    });
}

#[test]
fn test_current_price_variants_parity() {
    use subtensor_swap_interface::SwapHandler;

    new_test_ext().execute_with(|| {
        // Stable subnet (mechanism 0): returns 1 without loading reserves.
        let stable = NetUid::from(0);
        TaoReserve::set_mock_reserve(stable, TaoBalance::from(500_u64));
        AlphaReserve::set_mock_reserve(stable, AlphaBalance::from(100_u64));
        let expected_stable = <Pallet<Test> as SwapHandler>::current_alpha_price(stable);
        assert_eq!(expected_stable, U64F64::from_num(1));
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_reserves(stable),
            (expected_stable, None, None)
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_mechanism(stable, 0),
            expected_stable
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_alpha_reserve(
                stable,
                AlphaBalance::from(100_u64)
            ),
            expected_stable
        );

        // Dynamic subnet with zero alpha reserve: returns (0, None, Some(0)).
        let empty_dyn = NetUid::from(77);
        TaoReserve::set_mock_reserve(empty_dyn, TaoBalance::from(500_u64));
        AlphaReserve::set_mock_reserve(empty_dyn, AlphaBalance::ZERO);
        let expected_empty = <Pallet<Test> as SwapHandler>::current_alpha_price(empty_dyn);
        assert_eq!(expected_empty, U64F64::from_num(0));
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_reserves(empty_dyn),
            (expected_empty, None, Some(AlphaBalance::ZERO))
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_mechanism(empty_dyn, 1),
            expected_empty
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_alpha_reserve(
                empty_dyn,
                AlphaBalance::ZERO
            ),
            expected_empty
        );

        // Dynamic subnet with non-zero reserves: returns exact spot and both loaded reserves.
        let dyn_net = NetUid::from(78);
        let tao = TaoBalance::from(3_000_000_000_000_u64);
        let alpha = AlphaBalance::from(6_000_000_000_000_u64);
        TaoReserve::set_mock_reserve(dyn_net, tao);
        AlphaReserve::set_mock_reserve(dyn_net, alpha);
        let expected_dyn = <Pallet<Test> as SwapHandler>::current_alpha_price(dyn_net);
        assert!(expected_dyn > U64F64::from_num(0));
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_reserves(dyn_net),
            (expected_dyn, Some(tao), Some(alpha))
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_mechanism(dyn_net, 1),
            expected_dyn
        );
        assert_eq!(
            <Pallet<Test> as SwapHandler>::current_alpha_price_with_alpha_reserve(dyn_net, alpha),
            expected_dyn
        );
    });
}
