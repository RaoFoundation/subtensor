#![allow(unused, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]
use super::mock::*;
use crate::*;
use alloc::{collections::BTreeMap, vec::Vec};
use approx::assert_abs_diff_eq;
use sp_core::U256;
use substrate_fixed::types::{I64F64, I96F32, U64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};

fn u64f64(x: f64) -> U64F64 {
    U64F64::from_num(x)
}

fn i64f64(x: f64) -> I64F64 {
    I64F64::from_num(x)
}

fn i96f32(x: f64) -> I96F32 {
    I96F32::from_num(x)
}

#[test]
fn inplace_pow_normalize_all_zero_inputs_no_panic_and_unchanged() {
    let mut m: BTreeMap<NetUid, U64F64> = BTreeMap::new();
    m.insert(NetUid::from(1), u64f64(0.0));
    m.insert(NetUid::from(2), u64f64(0.0));
    m.insert(NetUid::from(3), u64f64(0.0));

    let before = m.clone();
    // p = 1.0 (doesn't matter here)
    SubtensorModule::inplace_pow_normalize(&mut m, u64f64(1.0));

    // Expect unchanged (sum becomes 0 → safe_div handles, or branch skips)
    for (k, v_before) in before {
        let v_after = m.get(&k).copied().unwrap();
        assert_abs_diff_eq!(
            v_after.to_num::<f64>(),
            v_before.to_num::<f64>(),
            epsilon = 1e-18
        );
    }
}

#[test]
fn inplace_pow_normalize_tiny_values_no_panic() {
    use alloc::collections::BTreeMap;

    // Very small inputs so that scaling branch is skipped in inplace_pow_normalize
    let mut m: BTreeMap<NetUid, U64F64> = BTreeMap::new();
    m.insert(NetUid::from(10), u64f64(1e-9));
    m.insert(NetUid::from(11), u64f64(2e-9));
    m.insert(NetUid::from(12), u64f64(3e-9));

    let before = m.clone();
    SubtensorModule::inplace_pow_normalize(&mut m, u64f64(2.0)); // p = 2

    let sum = (1 + 4 + 9) as f64;
    for (k, v_before) in before {
        let v_after = m.get(&k).copied().unwrap();
        let mut expected = v_before.to_num::<f64>();
        expected *= 1e18 * expected / sum;
        assert_abs_diff_eq!(
            v_after.to_num::<f64>(),
            expected,
            epsilon = expected / 100.0
        );
    }
}

#[test]
fn inplace_pow_normalize_large_values_no_overflow_and_sum_to_one() {
    use alloc::collections::BTreeMap;

    let mut m: BTreeMap<NetUid, U64F64> = BTreeMap::new();
    m.insert(NetUid::from(1), u64f64(1e9));
    m.insert(NetUid::from(2), u64f64(5e9));
    m.insert(NetUid::from(3), u64f64(1e10));

    SubtensorModule::inplace_pow_normalize(&mut m, u64f64(2.0)); // p = 2

    // Sum ≈ 1
    let sum: f64 = m.values().map(|v| v.to_num::<f64>()).sum();
    assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-9);

    // Each value is finite and within [0, 1]
    for (k, v) in &m {
        let f = v.to_num::<f64>();
        assert!(f.is_finite(), "value for {k:?} not finite");
        assert!(
            (0.0..=1.0).contains(&f),
            "value for {k:?} out of [0,1]: {f}"
        );
    }
}

#[test]
fn inplace_pow_normalize_regular_case_relative_proportions_preserved() {
    use alloc::collections::BTreeMap;

    // With p = 1, normalization should yield roughly same proportions
    let mut m: BTreeMap<NetUid, U64F64> = BTreeMap::new();
    m.insert(NetUid::from(7), u64f64(2.0));
    m.insert(NetUid::from(8), u64f64(3.0));
    m.insert(NetUid::from(9), u64f64(5.0));

    SubtensorModule::inplace_pow_normalize(&mut m, u64f64(1.0)); // p = 1

    let a = m.get(&NetUid::from(7)).copied().unwrap().to_num::<f64>();
    let b = m.get(&NetUid::from(8)).copied().unwrap().to_num::<f64>();
    let c = m.get(&NetUid::from(9)).copied().unwrap().to_num::<f64>();

    assert_abs_diff_eq!(a, 0.2_f64, epsilon = 0.001);
    assert_abs_diff_eq!(b, 0.3_f64, epsilon = 0.001);
    assert_abs_diff_eq!(c, 0.5_f64, epsilon = 0.001);

    // The sum of shares is 1.0 with good precision
    let sum = a + b + c;
    assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-12);
}

#[test]
fn inplace_pow_normalize_fractional_exponent() {
    use alloc::collections::BTreeMap;

    [1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 2.0]
        .into_iter()
        .for_each(|p| {
            let mut m: BTreeMap<NetUid, U64F64> = BTreeMap::new();
            m.insert(NetUid::from(7), u64f64(2.0));
            m.insert(NetUid::from(8), u64f64(3.0));
            m.insert(NetUid::from(9), u64f64(5.0));

            SubtensorModule::inplace_pow_normalize(&mut m, u64f64(p));

            let a = m.get(&NetUid::from(7)).copied().unwrap().to_num::<f64>();
            let b = m.get(&NetUid::from(8)).copied().unwrap().to_num::<f64>();
            let c = m.get(&NetUid::from(9)).copied().unwrap().to_num::<f64>();

            let sum = (2.0_f64).powf(p) + (3.0_f64).powf(p) + (5.0_f64).powf(p);
            let expected_a = (2.0_f64).powf(p) / sum;
            let expected_b = (3.0_f64).powf(p) / sum;
            let expected_c = (5.0_f64).powf(p) / sum;

            assert_abs_diff_eq!(a, expected_a, epsilon = expected_a / 100.0);
            assert_abs_diff_eq!(b, expected_b, epsilon = expected_b / 100.0);
            assert_abs_diff_eq!(c, expected_c, epsilon = expected_c / 100.0);

            // The sum of shares is 1.0 with good precision
            let sum = a + b + c;
            assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-12);
        })
}

#[test]
fn get_shares_ignores_root_prop_storage_when_prices_and_burns_match() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(70);
        let owner_coldkey = U256::from(71);
        let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

        // Equal prices and equal miner-burn values should produce equal shares,
        // regardless of the stored root proportion.
        SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
        SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));
        MinerBurned::<Test>::insert(n1, U96F32::saturating_from_num(0.0));
        MinerBurned::<Test>::insert(n2, U96F32::saturating_from_num(0.0));

        // Deliberately make root-prop unequal. The old formula would weight
        // these equal-price subnets as 1.0 : 0.1 and fail the equality checks.
        RootProp::<Test>::insert(n1, U96F32::saturating_from_num(1.0));
        RootProp::<Test>::insert(n2, U96F32::saturating_from_num(0.1));

        assert_abs_diff_eq!(
            RootProp::<Test>::get(n1).to_num::<f64>(),
            1.0_f64,
            epsilon = 1e-9
        );
        assert_abs_diff_eq!(
            RootProp::<Test>::get(n2).to_num::<f64>(),
            0.1_f64,
            epsilon = 1e-9
        );

        let shares = SubtensorModule::get_shares(&[n1, n2]);
        let s1 = shares.get(&n1).copied().unwrap().to_num::<f64>();
        let s2 = shares.get(&n2).copied().unwrap().to_num::<f64>();

        assert_abs_diff_eq!(s1, 0.5_f64, epsilon = 1e-9);
        assert_abs_diff_eq!(s2, 0.5_f64, epsilon = 1e-9);
        assert_abs_diff_eq!(s1 + s2, 1.0_f64, epsilon = 1e-9);
    });
}

/// Emission shares are purely EMA-price based: `MinerBurned` does not reweight
/// them. Two subnets with equal EMA prices get equal shares, whatever share of
/// its miner emission each one's owner withholds, also when one or both
/// withhold all of it.
#[test]
fn get_shares_ignores_miner_burn() {
    for (burned_1, burned_2) in [(0.25, 0.75), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.0, 0.0)] {
        new_test_ext(1).execute_with(|| {
            let owner_hotkey = U256::from(90);
            let owner_coldkey = U256::from(91);
            let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
            let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

            SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
            SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));
            MinerBurned::<Test>::insert(n1, U96F32::saturating_from_num(burned_1));
            MinerBurned::<Test>::insert(n2, U96F32::saturating_from_num(burned_2));

            let shares = SubtensorModule::get_shares(&[n1, n2]);
            let s1 = shares.get(&n1).copied().unwrap().to_num::<f64>();
            let s2 = shares.get(&n2).copied().unwrap().to_num::<f64>();

            // Equal prices are equal shares, before the emission gate and after it.
            let price_shares = SubtensorModule::get_shares_price_ema(&[n1, n2]);
            assert_abs_diff_eq!(price_shares[&n1].to_num::<f64>(), 0.5, epsilon = 1e-9);
            assert_abs_diff_eq!(price_shares[&n2].to_num::<f64>(), 0.5, epsilon = 1e-9);
            assert_abs_diff_eq!(s1, 0.5, epsilon = 1e-9);
            assert_abs_diff_eq!(s2, 0.5, epsilon = 1e-9);
            // The record itself is not touched.
            assert_abs_diff_eq!(
                MinerBurned::<Test>::get(n1).to_num::<f64>(),
                burned_1,
                epsilon = 1e-9
            );
            assert_abs_diff_eq!(
                MinerBurned::<Test>::get(n2).to_num::<f64>(),
                burned_2,
                epsilon = 1e-9
            );
        });
    }
}

/// A different price still gives a different share, with the same miner burn:
/// the price is the one input.
#[test]
fn get_shares_follow_the_price_alone() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(92);
        let owner_coldkey = U256::from(93);
        let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

        SubnetMovingPrice::<Test>::insert(n1, i96f32(3.0));
        SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));
        // The subnet with the higher price withholds all of its miner emission.
        MinerBurned::<Test>::insert(n1, U96F32::saturating_from_num(1.0));
        MinerBurned::<Test>::insert(n2, U96F32::saturating_from_num(0.0));

        let price_shares = SubtensorModule::get_shares_price_ema(&[n1, n2]);
        assert_abs_diff_eq!(price_shares[&n1].to_num::<f64>(), 0.75, epsilon = 1e-9);
        assert_abs_diff_eq!(price_shares[&n2].to_num::<f64>(), 0.25, epsilon = 1e-9);

        let shares = SubtensorModule::get_shares(&[n1, n2]);
        let s1 = shares[&n1].to_num::<f64>();
        let s2 = shares[&n2].to_num::<f64>();
        // The emission gate is as it was: on price shares of 0.75 and 0.25, with the
        // default h = 3, its bar is 0.25 and the final shares are 81/95 and 14/95.
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            0.25,
            epsilon = 1e-9
        );
        assert_abs_diff_eq!(s1, 81.0 / 95.0, epsilon = 1e-6);
        assert_abs_diff_eq!(s2, 14.0 / 95.0, epsilon = 1e-6);
        assert_abs_diff_eq!(s1 + s2, 1.0, epsilon = 1e-9);
    });
}

/// A subnet inside the network immunity period, counted from the later of its
/// registration and first emission, carries no price weight on either Stage-1 path
/// and takes its share on the first block past immunity.
#[test]
fn get_shares_skip_subnets_inside_network_immunity() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(94);
        let owner_coldkey = U256::from(95);
        let mature = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let immune = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let nets = [mature, immune];
        let period = SubtensorModule::get_network_immunity_period();

        PriceGateEnabled::<Test>::put(false);
        SubnetMovingPrice::<Test>::insert(mature, i96f32(1.0));
        SubnetMovingPrice::<Test>::insert(immune, i96f32(3.0));
        SubnetTAO::<Test>::insert(mature, TaoBalance::from(1_000_000_000_000_u64));
        SubnetTAO::<Test>::insert(immune, TaoBalance::from(1_000_000_000_000_u64));

        for liquidity_k in [0, 1_000_000_000_000_u64] {
            FlowPriceLiquidityK::<Test>::put(liquidity_k);
            NetworkRegisteredAt::<Test>::insert(immune, 10);
            FirstEmissionBlockNumber::<Test>::insert(immune, 0);

            // Last block of immunity, then the first block past it.
            System::set_block_number(period + 9);
            let shares = SubtensorModule::get_shares(&nets);
            assert_abs_diff_eq!(shares[&mature].to_num::<f64>(), 1.0, epsilon = 1e-9);
            assert_eq!(shares[&immune], u64f64(0.0));
            System::set_block_number(period + 10);
            let shares = SubtensorModule::get_shares(&nets);
            assert_abs_diff_eq!(shares[&immune].to_num::<f64>(), 0.75, epsilon = 1e-9);

            // A later first emission moves the boundary.
            FirstEmissionBlockNumber::<Test>::insert(immune, 11);
            assert_eq!(SubtensorModule::get_shares(&nets)[&immune], u64f64(0.0));
            System::set_block_number(period + 11);
            let shares = SubtensorModule::get_shares(&nets);
            assert_abs_diff_eq!(shares[&immune].to_num::<f64>(), 0.75, epsilon = 1e-9);

            // With no price beyond immunity the raw price shares are kept.
            NetworkRegisteredAt::<Test>::insert(immune, period + 11);
            assert_eq!(SubtensorModule::get_shares(&[immune])[&immune], u64f64(1.0));
        }

        // Weight charges the immunity period and two reads per subnet.
        let db = frame_support::weights::constants::RocksDbWeight::get();
        TotalNetworks::<Test>::put(128);
        assert!(SubtensorModule::flow_gate_weight().all_gte(db.reads(6 + 128 + 1 + 2 * 128)));
    });
}

/// Empty candidate set: no panic, empty map, bar stays unset.
#[test]
fn emission_gate_empty_set_no_panic() {
    new_test_ext(1).execute_with(|| {
        System::set_block_number(0);
        assert_eq!(EmissionGateBar::<Test>::get().to_num::<f64>(), 0.0);

        let shares = SubtensorModule::get_shares(&[]);
        assert!(shares.is_empty());
        assert_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            0.0,
            "empty set must not write a bar"
        );
    });
}

/// Single subnet: gets the whole share; bar equals that share (q-mass of one).
#[test]
fn emission_gate_one_subnet_full_share() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(80);
        let owner_coldkey = U256::from(81);
        let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

        System::set_block_number(0);
        SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
        MinerBurned::<Test>::insert(n1, U96F32::saturating_from_num(0.0));

        let shares = SubtensorModule::get_shares(&[n1]);
        let s1 = shares.get(&n1).copied().unwrap().to_num::<f64>();
        assert_abs_diff_eq!(s1, 1.0_f64, epsilon = 1e-9);

        // q-mass of a single share-1 distribution lands at theta = 1.
        // gate(1) = 1/2, but after renormalizing a singleton the share is still 1.
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            1.0_f64,
            epsilon = 1e-9
        );
    });
}

/// Two-subnet 1:2 prices through the default gate (q = 0.61, h = 3) → 1/10 : 9/10.
#[test]
fn emission_gate_concentrates_1_to_2_price_split() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(82);
        let owner_coldkey = U256::from(83);
        let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

        // Pin to q-mass (quantile) mode; this test asserts quantile bar selection.
        EmissionBarRank::<Test>::set(0);

        System::set_block_number(0);
        SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
        SubnetMovingPrice::<Test>::insert(n2, i96f32(2.0));
        MinerBurned::<Test>::insert(n1, U96F32::saturating_from_num(0.0));
        MinerBurned::<Test>::insert(n2, U96F32::saturating_from_num(0.0));

        let shares = SubtensorModule::get_shares(&[n1, n2]);
        let s1 = shares.get(&n1).copied().unwrap().to_num::<f64>();
        let s2 = shares.get(&n2).copied().unwrap().to_num::<f64>();

        // Linear 1/3 : 2/3; q-mass bar lands on 2/3; gated weights normalize to 1/10 : 9/10.
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            2.0 / 3.0,
            epsilon = 1e-9
        );
        assert_abs_diff_eq!(s1, 0.1_f64, epsilon = 1e-6);
        assert_abs_diff_eq!(s2, 0.9_f64, epsilon = 1e-6);
        assert_abs_diff_eq!(s1 + s2, 1.0_f64, epsilon = 1e-9);
    });
}

/// Stale theta ≫ equal shares with max h can underflow every gated product to
/// zero; the gate must restore the ungated distribution instead of stranding
/// the block's emission.
#[test]
fn emission_gate_underflow_restores_ungated_shares() {
    new_test_ext(1).execute_with(|| {
        // theta = 1, 256 equal shares (1/256), h = 8 → ratio = 256; safe_pow
        // saturates near 2^64, gate rounds to the smallest U64F64, and
        // share * gate underflows every entry to zero.
        EmissionGateBar::<Test>::put(u64f64(1.0));
        EmissionGateExponent::<Test>::set(u64f64(8.0));

        let equal = u64f64(1.0 / 256.0);
        let mut shares: BTreeMap<NetUid, U64F64> =
            (1u16..=256).map(|i| (NetUid::from(i), equal)).collect();

        SubtensorModule::apply_emission_gate(&mut shares);

        let sum: f64 = shares.values().map(|v| v.to_num::<f64>()).sum();
        assert!(
            sum > 0.0,
            "gated underflow must not strand emission (sum was {sum})"
        );
        assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-9);
        for v in shares.values() {
            assert_abs_diff_eq!(v.to_num::<f64>(), 1.0 / 256.0, epsilon = 1e-9);
        }
    });
}

/// Bar is sticky mid-interval and recomputes on the cadence boundary when the
/// demand distribution has changed.
#[test]
fn emission_gate_bar_update_cadence() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(84);
        let owner_coldkey = U256::from(85);
        let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        let n3 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

        // Pin to q-mass (quantile) mode; this test asserts quantile bar selection.
        EmissionBarRank::<Test>::set(0);

        System::set_block_number(0);
        // Shares 0.7, 0.2, 0.1. q = 0.61 crosses on the first → theta = 0.7.
        SubnetMovingPrice::<Test>::insert(n1, i96f32(7.0));
        SubnetMovingPrice::<Test>::insert(n2, i96f32(2.0));
        SubnetMovingPrice::<Test>::insert(n3, i96f32(1.0));
        for n in [n1, n2, n3] {
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        let _ = SubtensorModule::get_shares(&[n1, n2, n3]);
        let bar_head = EmissionGateBar::<Test>::get().to_num::<f64>();
        assert_abs_diff_eq!(bar_head, 0.7_f64, epsilon = 1e-9);

        // Flatten to equal thirds. Mid-interval: bar sticky at 0.6.
        SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
        SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));
        SubnetMovingPrice::<Test>::insert(n3, i96f32(1.0));
        System::set_block_number(179);
        let _ = SubtensorModule::get_shares(&[n1, n2, n3]);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            bar_head,
            epsilon = 1e-9
        );

        // At the cadence boundary: q = 0.61 over equal thirds crosses on the
        // second share → theta = 1/3.
        System::set_block_number(SubtensorModule::EMISSION_BAR_UPDATE_INTERVAL);
        let _ = SubtensorModule::get_shares(&[n1, n2, n3]);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            1.0 / 3.0,
            epsilon = 1e-9
        );
    });
}

/// The upgrade-active default: rank mode at N = 32.
#[test]
fn emission_bar_rank_default_is_32() {
    new_test_ext(1).execute_with(|| {
        assert_eq!(EmissionBarRank::<Test>::get(), 32);
    });
}

/// Rank mode pins theta to the Nth-largest share: five subnets with distinct
/// prices 5:4:3:2:1 and rank 3 → theta is the 3rd-largest share (3/15).
#[test]
fn emission_bar_rank_selects_nth_largest_share() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(86);
        let owner_coldkey = U256::from(87);
        let nets: Vec<NetUid> = (0..5)
            .map(|_| add_dynamic_network(&owner_hotkey, &owner_coldkey))
            .collect();

        EmissionBarRank::<Test>::set(3);

        System::set_block_number(0);
        for (i, n) in nets.iter().enumerate() {
            SubnetMovingPrice::<Test>::insert(n, i96f32((5 - i) as f64));
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        let _ = SubtensorModule::get_shares(&nets);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            3.0 / 15.0,
            epsilon = 1e-9
        );
    });
}

/// Zero-demand subnets are excluded from rank selection: prices 3:2:0:1 with
/// rank 3 → theta is the 3rd-largest positive share (1/6), not the zero.
#[test]
fn emission_bar_rank_ignores_zero_shares() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(88);
        let owner_coldkey = U256::from(89);
        let nets: Vec<NetUid> = (0..4)
            .map(|_| add_dynamic_network(&owner_hotkey, &owner_coldkey))
            .collect();

        EmissionBarRank::<Test>::set(3);

        System::set_block_number(0);
        for (n, price) in nets.iter().zip([3.0, 2.0, 0.0, 1.0]) {
            SubnetMovingPrice::<Test>::insert(n, i96f32(price));
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        let _ = SubtensorModule::get_shares(&nets);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            1.0 / 6.0,
            epsilon = 1e-9
        );
    });
}

/// Ties at the bar: prices 3:2:2:1 with rank 3 → theta = 2/8; both tied
/// subnets sit exactly at the gate midpoint.
#[test]
fn emission_bar_rank_ties_at_bar() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(90);
        let owner_coldkey = U256::from(91);
        let nets: Vec<NetUid> = (0..4)
            .map(|_| add_dynamic_network(&owner_hotkey, &owner_coldkey))
            .collect();

        EmissionBarRank::<Test>::set(3);

        System::set_block_number(0);
        for (n, price) in nets.iter().zip([3.0, 2.0, 2.0, 1.0]) {
            SubnetMovingPrice::<Test>::insert(n, i96f32(price));
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        let _ = SubtensorModule::get_shares(&nets);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            2.0 / 8.0,
            epsilon = 1e-9
        );
    });
}

/// The mainnet-default path: rank 32 with fewer than 32 subnets falls back to
/// the smallest positive share, so every subnet passes at or above the gate
/// midpoint and no emission is stranded.
#[test]
fn emission_bar_rank_fewer_subnets_than_rank_falls_back_to_smallest() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(92);
        let owner_coldkey = U256::from(93);
        let nets: Vec<NetUid> = (0..3)
            .map(|_| add_dynamic_network(&owner_hotkey, &owner_coldkey))
            .collect();

        // Deliberately no EmissionBarRank override: exercise the default (32).
        assert_eq!(EmissionBarRank::<Test>::get(), 32);

        System::set_block_number(0);
        for (n, price) in nets.iter().zip([5.0, 3.0, 2.0]) {
            SubnetMovingPrice::<Test>::insert(n, i96f32(price));
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        let shares = SubtensorModule::get_shares(&nets);

        // theta = smallest positive share (2/10).
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            2.0 / 10.0,
            epsilon = 1e-9
        );

        // Everyone passes: each post-gate share is at least half its pre-gate
        // linear share (gate ≥ 1/2 for s ≥ theta), and mass is fully allocated.
        let sum: f64 = shares.values().map(|v| v.to_num::<f64>()).sum();
        assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-9);
        for (n, linear) in nets.iter().zip([0.5, 0.3, 0.2]) {
            let gated = shares.get(n).copied().unwrap().to_num::<f64>();
            assert!(
                gated >= linear * 0.5 / (0.5 + 0.3 + 0.2),
                "subnet {n:?} gated share {gated} fell below the everyone-passes floor"
            );
        }
    });
}

/// The setter stores the new rank and kills the bar, forcing a recompute on
/// the next shares evaluation even mid-cadence-interval.
#[test]
fn set_emission_bar_rank_updates_and_forces_recompute() {
    new_test_ext(1).execute_with(|| {
        let owner_hotkey = U256::from(94);
        let owner_coldkey = U256::from(95);
        let nets: Vec<NetUid> = (0..3)
            .map(|_| add_dynamic_network(&owner_hotkey, &owner_coldkey))
            .collect();

        System::set_block_number(0);
        for (n, price) in nets.iter().zip([5.0, 3.0, 2.0]) {
            SubnetMovingPrice::<Test>::insert(n, i96f32(price));
            MinerBurned::<Test>::insert(n, U96F32::saturating_from_num(0.0));
        }

        // Establish a bar under the default rank (32 → smallest share, 0.2).
        let _ = SubtensorModule::get_shares(&nets);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            0.2_f64,
            epsilon = 1e-9
        );

        // Change the rank mid-interval: the bar is killed immediately...
        SubtensorModule::set_emission_bar_rank(1);
        assert_eq!(EmissionBarRank::<Test>::get(), 1);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            0.0_f64,
            epsilon = 1e-18
        );

        // ...and the next evaluation recomputes with the new rank even though
        // block 179 is not a cadence boundary (rank 1 → largest share, 0.5).
        System::set_block_number(179);
        let _ = SubtensorModule::get_shares(&nets);
        assert_abs_diff_eq!(
            EmissionGateBar::<Test>::get().to_num::<f64>(),
            0.5_f64,
            epsilon = 1e-9
        );
    });
}

// /// Normal (moderate, non-zero) EMA flows across 3 subnets.
// /// Expect: shares sum to ~1 and are monotonic with flows.
// #[test]
// fn get_shares_normal_flows_three_subnets() {
//     new_test_ext(1).execute_with(|| {
//         let owner_hotkey = U256::from(10);
//         let owner_coldkey = U256::from(20);

//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n3 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         let block_num = FlowHalfLife::<Test>::get();
//         System::set_block_number(block_num);

//         // Set (block_number, flow) with reasonable positive flows
//         SubnetEmaTaoFlow::<Test>::insert(n1, (block_num, i64f64(1_000.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (block_num, i64f64(3_000.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n3, (block_num, i64f64(6_000.0)));

//         let subnets = vec![n1, n2, n3];
//         let shares = SubtensorModule::get_shares(&subnets);

//         // Sum ≈ 1
//         let sum: f64 = shares.values().map(|v| v.to_num::<f64>()).sum();
//         assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-9);

//         // Each share in [0,1] and finite
//         for (k, v) in &shares {
//             let f = v.to_num::<f64>();
//             assert!(f.is_finite(), "share for {k:?} not finite");
//             assert!(
//                 (0.0..=1.0).contains(&f),
//                 "share for {k:?} out of [0,1]: {f}"
//             );
//         }

//         // Monotonicity with the flows: share(n3) > share(n2) > share(n1)
//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();
//         let s3 = shares.get(&n3).unwrap().to_num::<f64>();
//         assert!(
//             s3 > s2 && s2 > s1,
//             "expected s3 > s2 > s1; got {s1}, {s2}, {s3}"
//         );
//     });
// }

// /// Very low (but non-zero) EMA flows across 2 subnets.
// /// Expect: shares sum to ~1 and higher-flow subnet gets higher share.
// #[test]
// fn get_shares_low_flows_sum_one_and_ordering() {
//     new_test_ext(1).execute_with(|| {
//         let owner_hotkey = U256::from(11);
//         let owner_coldkey = U256::from(21);

//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         let block_num = FlowHalfLife::<Test>::get();
//         System::set_block_number(block_num);

//         // Tiny flows to exercise precision/scaling path
//         SubnetEmaTaoFlow::<Test>::insert(n1, (block_num, i64f64(1e-9)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (block_num, i64f64(2e-9)));

//         let subnets = vec![n1, n2];
//         let shares = SubtensorModule::get_shares(&subnets);

//         let sum: f64 = shares.values().map(|v| v.to_num::<f64>()).sum();
//         assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-8);

//         for (k, v) in &shares {
//             let f = v.to_num::<f64>();
//             assert!(f.is_finite(), "share for {k:?} not finite");
//             assert!(
//                 (0.0..=1.0).contains(&f),
//                 "share for {k:?} out of [0,1]: {f}"
//             );
//         }

//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();
//         assert!(
//             s2 > s1,
//             "expected s2 > s1 with higher flow; got s1={s1}, s2={s2}"
//         );
//     });
// }

// /// High EMA flows across 2 subnets.
// /// Expect: no overflow, shares sum to ~1, and ordering follows flows.
// #[test]
// fn get_shares_high_flows_sum_one_and_ordering() {
//     new_test_ext(1).execute_with(|| {
//         let owner_hotkey = U256::from(12);
//         let owner_coldkey = U256::from(22);

//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         let block_num = FlowHalfLife::<Test>::get();
//         System::set_block_number(block_num);

//         // Large but safe flows for I64F64
//         SubnetEmaTaoFlow::<Test>::insert(n1, (block_num, i64f64(9.0e11)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (block_num, i64f64(1.8e12)));

//         let subnets = vec![n1, n2];
//         let shares = SubtensorModule::get_shares(&subnets);

//         let sum: f64 = shares.values().map(|v| v.to_num::<f64>()).sum();
//         assert_abs_diff_eq!(sum, 1.0_f64, epsilon = 1e-9);

//         for (k, v) in &shares {
//             let f = v.to_num::<f64>();
//             assert!(f.is_finite(), "share for {k:?} not finite");
//             assert!(
//                 (0.0..=1.0).contains(&f),
//                 "share for {k:?} out of [0,1]: {f}"
//             );
//         }

//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();
//         assert!(
//             s2 > s1,
//             "expected s2 > s1 with higher flow; got s1={s1}, s2={s2}"
//         );
//     });
// }

/// Helper to (re)seed EMA price & flow at the *current* block.
fn seed_price_and_flow(n1: NetUid, n2: NetUid, price1: f64, price2: f64, flow1: f64, flow2: f64) {
    let now = frame_system::Pallet::<Test>::block_number();
    SubnetMovingPrice::<Test>::insert(n1, i96f32(price1));
    SubnetMovingPrice::<Test>::insert(n2, i96f32(price2));
    SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(flow1)));
    SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(flow2)));
}

// /// If one subnet has a negative EMA flow and the other positive,
// /// the negative one should contribute no weight (treated as zero),
// /// so the positive-flow subnet gets the full share.
// #[test]
// fn get_shares_negative_vs_positive_flow() {
//     new_test_ext(1).execute_with(|| {
//         // 2 subnets
//         let owner_hotkey = U256::from(60);
//         let owner_coldkey = U256::from(61);
//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         // Configure blending window and current block
//         let half_life: u64 = FlowHalfLife::<Test>::get();
//         FlowNormExponent::<Test>::set(u64f64(1.0));
//         frame_system::Pallet::<Test>::set_block_number(half_life);
//         TaoFlowCutoff::<Test>::set(I64F64::from_num(0));

//         // Equal EMA prices so price side doesn't bias
//         SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
//         SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));

//         // Set flows: n1 negative, n2 positive
//         let now = frame_system::Pallet::<Test>::block_number();
//         SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(-100.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(500.0)));

//         let shares = SubtensorModule::get_shares(&[n1, n2]);
//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();

//         // Sum ~ 1
//         assert_abs_diff_eq!(s1 + s2, 1.0_f64, epsilon = 1e-9);
//         // Negative flow subnet should not get weight from flow; with equal prices mid-window,
//         // positive-flow subnet should dominate and get all the allocation.
//         assert!(
//             s2 > 0.999_999 && s1 < 1e-6,
//             "expected s2≈1, s1≈0; got s1={s1}, s2={s2}"
//         );
//     });
// }

// /// If both subnets have negative EMA flows, flows should contribute zero weight
// #[test]
// fn get_shares_both_negative_flows_zero_emission() {
//     new_test_ext(1).execute_with(|| {
//         // 2 subnets
//         let owner_hotkey = U256::from(60);
//         let owner_coldkey = U256::from(61);
//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         // Configure blending window and current block
//         let half_life: u64 = FlowHalfLife::<Test>::get();
//         FlowNormExponent::<Test>::set(u64f64(1.0));
//         frame_system::Pallet::<Test>::set_block_number(half_life);
//         TaoFlowCutoff::<Test>::set(I64F64::from_num(0));

//         // Equal EMA prices so price side doesn't bias
//         SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
//         SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));

//         // Set flows
//         let now = frame_system::Pallet::<Test>::block_number();
//         SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(-100.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(-200.0)));

//         let shares = SubtensorModule::get_shares(&[n1, n2]);
//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();

//         assert!(
//             s1 < 1e-20 && s2 < 1e-20,
//             "expected s2≈0, s1≈0; got s1={s1}, s2={s2}"
//         );
//     });
// }

// /// If both subnets have positive EMA flows lower than or equal to cutoff, flows should contribute zero weight
// #[test]
// fn get_shares_both_below_cutoff_zero_emission() {
//     new_test_ext(1).execute_with(|| {
//         // 2 subnets
//         let owner_hotkey = U256::from(60);
//         let owner_coldkey = U256::from(61);
//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         // Configure blending window and current block
//         let half_life: u64 = FlowHalfLife::<Test>::get();
//         FlowNormExponent::<Test>::set(u64f64(1.0));
//         frame_system::Pallet::<Test>::set_block_number(half_life);
//         TaoFlowCutoff::<Test>::set(I64F64::from_num(2_000));

//         // Equal EMA prices so price side doesn't bias
//         SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
//         SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));

//         // Set flows
//         let now = frame_system::Pallet::<Test>::block_number();
//         SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(1000.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(2000.0)));

//         let shares = SubtensorModule::get_shares(&[n1, n2]);
//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();

//         assert!(
//             s1 < 1e-20 && s2 < 1e-20,
//             "expected s2≈0, s1≈0; got s1={s1}, s2={s2}"
//         );
//     });
// }

// /// If one subnet has positive EMA flow lower than cutoff, the other gets full emission
// #[test]
// fn get_shares_one_below_cutoff_other_full_emission() {
//     new_test_ext(1).execute_with(|| {
//         [(1000.0, 2000.00001), (1000.0, 2000.001), (1000.0, 5000.0)]
//             .into_iter()
//             .for_each(|(flow1, flow2)| {
//                 // 2 subnets
//                 let owner_hotkey = U256::from(60);
//                 let owner_coldkey = U256::from(61);
//                 let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//                 let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//                 // Configure blending window and current block
//                 let half_life: u64 = FlowHalfLife::<Test>::get();
//                 FlowNormExponent::<Test>::set(u64f64(1.0));
//                 frame_system::Pallet::<Test>::set_block_number(half_life);
//                 TaoFlowCutoff::<Test>::set(I64F64::from_num(2_000));

//                 // Equal EMA prices (price side doesn't bias)
//                 SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
//                 SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));

//                 // Set flows
//                 let now = frame_system::Pallet::<Test>::block_number();
//                 SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(flow1)));
//                 SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(flow2)));

//                 let shares = SubtensorModule::get_shares(&[n1, n2]);
//                 let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//                 let s2 = shares.get(&n2).unwrap().to_num::<f64>();

//                 // Sum ~ 1
//                 assert_abs_diff_eq!(s1 + s2, 1.0_f64, epsilon = 1e-9);
//                 assert!(
//                     s2 > 0.999_999 && s1 < 1e-6,
//                     "expected s2≈1, s1≈0; got s1={s1}, s2={s2}"
//                 );
//             });
//     });
// }

// /// If subnets have negative EMA flows, but they are above the cut-off, emissions are proportional
// /// for all except the bottom one, which gets nothing
// #[test]
// fn get_shares_both_negative_above_cutoff() {
//     new_test_ext(1).execute_with(|| {
//         // 2 subnets
//         let owner_hotkey = U256::from(60);
//         let owner_coldkey = U256::from(61);
//         let n1 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n2 = add_dynamic_network(&owner_hotkey, &owner_coldkey);
//         let n3 = add_dynamic_network(&owner_hotkey, &owner_coldkey);

//         // Configure blending window and current block
//         let half_life: u64 = FlowHalfLife::<Test>::get();
//         FlowNormExponent::<Test>::set(u64f64(1.0));
//         frame_system::Pallet::<Test>::set_block_number(half_life);
//         TaoFlowCutoff::<Test>::set(I64F64::from_num(-1000.0));

//         // Equal EMA prices so price side doesn't bias
//         SubnetMovingPrice::<Test>::insert(n1, i96f32(1.0));
//         SubnetMovingPrice::<Test>::insert(n2, i96f32(1.0));
//         SubnetMovingPrice::<Test>::insert(n3, i96f32(1.0));

//         // Set flows
//         let now = frame_system::Pallet::<Test>::block_number();
//         SubnetEmaTaoFlow::<Test>::insert(n1, (now, i64f64(-100.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n2, (now, i64f64(-300.0)));
//         SubnetEmaTaoFlow::<Test>::insert(n3, (now, i64f64(-400.0)));

//         let shares = SubtensorModule::get_shares(&[n1, n2, n3]);
//         let s1 = shares.get(&n1).unwrap().to_num::<f64>();
//         let s2 = shares.get(&n2).unwrap().to_num::<f64>();
//         let s3 = shares.get(&n3).unwrap().to_num::<f64>();

//         assert_abs_diff_eq!(s1, 0.75, epsilon = s1 / 100.0);
//         assert_abs_diff_eq!(s2, 0.25, epsilon = s2 / 100.0);
//         assert_abs_diff_eq!(s3, 0.0, epsilon = 1e-9);
//         assert_abs_diff_eq!(s1 + s2 + s3, 1.0, epsilon = 1e-9);
//     });
// }
