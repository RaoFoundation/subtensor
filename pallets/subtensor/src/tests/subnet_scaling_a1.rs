#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use super::mock::*;
use crate::*;
use alloc::collections::{BTreeMap, BTreeSet};
use frame_support::{assert_ok, traits::Get};
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

/// A1.1: `get_block_emission_for_issuance_with` matches `get_block_emission_for_issuance`
/// bit-for-bit across issuance regimes, including halving boundaries and the supply cap.
#[test]
fn a1_1_block_emission_hoisted_matches_public_helper() {
    new_test_ext(1).execute_with(|| {
        let total_supply = I96F32::saturating_from_num(TotalSupply::<Test>::get());
        let default_block_emission =
            I96F32::saturating_from_num(DefaultBlockEmission::<Test>::get());
        for issuance in [
            0u64,
            1,
            1_000_000_000,
            10_499_999_999_999_999,
            10_500_000_000_000_000,
            15_750_000_000_000_000,
            20_999_999_999_999_999,
            21_000_000_000_000_000,
            u64::MAX,
        ] {
            assert_eq!(
                SubtensorModule::get_block_emission_for_issuance(issuance),
                SubtensorModule::get_block_emission_for_issuance_with(
                    issuance,
                    total_supply,
                    default_block_emission,
                ),
                "mismatch at issuance={issuance}"
            );
        }
    });
}

/// A1.2: Hoisted root TAO / TaoWeight / default validator share matches
/// `baseline_root_emission_share` bit-for-bit, ignores legacy `SubnetOwnerCut` storage
/// (uses `InitialSubnetOwnerCut`), and reads post-injection alpha issuance in `emit_to_subnets`.
#[test]
fn a1_2_hoisted_baseline_root_share_matches_exact_post_injection_issuance() {
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(10);
        let owner_ck = U256::from(11);
        let n1 = add_dynamic_network(&owner_hk, &owner_ck);
        let n2 = add_dynamic_network(&owner_hk, &owner_ck);

        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(500_000_000_000_000_u64));
        SubtensorModule::set_tao_weight(u64::MAX / 5);
        // Mutating deprecated `SubnetOwnerCut` must have no effect on `baseline_root_emission_share`.
        SubnetOwnerCut::<Test>::set(u16::MAX / 2);

        SubnetAlphaIn::<Test>::insert(n1, AlphaBalance::from(100_000_000_000_u64));
        SubnetAlphaOut::<Test>::insert(n1, AlphaBalance::from(250_000_000_000_u64));
        SubnetTAO::<Test>::insert(n1, TaoBalance::from(50_000_000_000_u64));

        SubnetAlphaIn::<Test>::insert(n2, AlphaBalance::from(800_000_000_000_u64));
        SubnetAlphaOut::<Test>::insert(n2, AlphaBalance::from(900_000_000_000_u64));
        SubnetTAO::<Test>::insert(n2, TaoBalance::from(200_000_000_000_u64));

        let default_validator = SubtensorModule::emission_weight_to_fixed(
            SubtensorModule::default_validator_emission(),
        );
        let weighted_root_tao = SubtensorModule::weighted_root_tao();
        for net in [n1, n2] {
            let direct = SubtensorModule::baseline_root_emission_share(net);
            let hoisted = SubtensorModule::baseline_root_emission_share_with(
                default_validator,
                weighted_root_tao,
                SubtensorModule::get_alpha_issuance(net),
            );
            assert_eq!(direct.to_bits(), hoisted.to_bits());
        }

        // Run `emit_to_subnets` and verify the accumulated `PendingRootAlphaDivs` uses the
        // post-injection (post-swap + post-mint_alpha) alpha issuance.
        let mut subnet_emissions = BTreeMap::new();
        subnet_emissions.insert(n1, U96F32::from_num(500_000_000u64));
        subnet_emissions.insert(n2, U96F32::from_num(500_000_000u64));
        let credit = SubtensorModule::mint_tao(TaoBalance::from(1_000_000_000u64));
        SubtensorModule::emit_to_subnets(&[n1, n2], &subnet_emissions, credit, true);

        for net in [n1, n2] {
            let alpha_out = SubnetAlphaOutEmission::<Test>::get(net);
            let baseline = SubtensorModule::baseline_root_emission_share(net);
            let expected_root = U96F32::saturating_from_num(alpha_out)
                .saturating_mul(baseline)
                .saturating_to_num::<u64>();
            assert_eq!(
                PendingRootAlphaDivs::<Test>::get(net),
                AlphaBalance::from(expected_root),
                "root alpha for {net:?} must match post-injection baseline_root_emission_share"
            );
        }
    });
}

/// A1.3: `try_set_pending_children` applies pending children on consumed epoch slots
/// (including skipped inconsistent slots), preserves `all_netuids` order under Null-epoch
/// reordering, skips non-due / cap-deferred subnets, and preserves the block-0 default check.
#[test]
fn a1_3_try_set_pending_children_consumed_skipped_reordered_and_block_zero() {
    // 1. Normal due slot vs non-due vs cap-deferred vs skipped inconsistent slot + Null reorder.
    new_test_ext(10).execute_with(|| {
        // Disable stake threshold so scheduled children apply cleanly.
        StakeThreshold::<Test>::set(0);
        PendingChildKeyCooldown::<Test>::set(0);
        crate::MaxEpochsPerBlock::<Test>::set(2);

        let n_consistent = NetUid::from(1);
        let n_non_due = NetUid::from(2);
        let n_deferred = NetUid::from(3);
        let n_null_skipped = NetUid::from(4);

        for net in [n_consistent, n_non_due, n_deferred, n_null_skipped] {
            add_network(net, 10, 0);
        }
        // Make n_null_skipped a Null subnet so `epoch_schedule_for_block` places it FIRST
        // (reordered ahead of n_consistent) with cap = 1. Give it duplicate hotkeys in `Keys`
        // so `is_epoch_input_state_consistent` returns false -> it gets SKIPPED (does NOT
        // consume the cap, DOES write LastEpochBlock, IS included in consumed_epoch_slots),
        // then n_consistent runs and consumes the cap of 1, and n_deferred is deferred!
        SubtensorModule::set_epoch_consensus(n_null_skipped, EpochConsensus::Null);
        let dup_hk = U256::from(999);
        Keys::<Test>::insert(n_null_skipped, 0, dup_hk);
        Keys::<Test>::insert(n_null_skipped, 1, dup_hk);

        // Register parents and schedule pending children on all 4 subnets.
        let ck1 = U256::from(101);
        let p1 = U256::from(201);
        let c1 = U256::from(301);
        register_ok_neuron(n_consistent, p1, ck1, 0);
        assert_ok!(SubtensorModule::do_schedule_children(
            RuntimeOrigin::signed(ck1),
            p1,
            n_consistent,
            vec![(1_000, c1)],
        ));

        let ck2 = U256::from(102);
        let p2 = U256::from(202);
        let c2 = U256::from(302);
        register_ok_neuron(n_non_due, p2, ck2, 0);
        assert_ok!(SubtensorModule::do_schedule_children(
            RuntimeOrigin::signed(ck2),
            p2,
            n_non_due,
            vec![(2_000, c2)],
        ));

        let ck_def = U256::from(104);
        let p_def = U256::from(204);
        let c_def = U256::from(304);
        register_ok_neuron(n_deferred, p_def, ck_def, 0);
        assert_ok!(SubtensorModule::do_schedule_children(
            RuntimeOrigin::signed(ck_def),
            p_def,
            n_deferred,
            vec![(4_000, c_def)],
        ));

        let p3 = U256::from(203);
        let c3 = U256::from(303);
        Owner::<Test>::insert(p3, U256::from(103));
        PendingChildKeys::<Test>::insert(n_null_skipped, p3, (vec![(3_000, c3)], 0u64));

        // Move to block 20: n_consistent, n_deferred, and n_null_skipped are due; n_non_due is NOT.
        LastEpochBlock::<Test>::insert(n_consistent, 10);
        LastEpochBlock::<Test>::insert(n_deferred, 10);
        LastEpochBlock::<Test>::insert(n_null_skipped, 10);
        LastEpochBlock::<Test>::insert(n_non_due, 19);
        for net in [n_consistent, n_non_due, n_deferred, n_null_skipped] {
            BlocksSinceLastStep::<Test>::insert(net, 0);
        }

        System::set_block_number(20);
        System::reset_events();
        assert_ok!(SubtensorModule::block_step_for(&[
            NetUid::ROOT,
            n_consistent,
            n_non_due,
            n_deferred,
            n_null_skipped,
        ]));

        // n_consistent ran and applied children; n_null_skipped was skipped (EpochSkipped) but
        // consumed its slot (wrote LastEpochBlock) so it ALSO applied children; n_non_due and
        // n_deferred (EpochDeferred) both stayed pending.
        assert!(!PendingChildKeys::<Test>::contains_key(n_consistent, p1));
        assert_eq!(SubtensorModule::get_children(&p1, n_consistent), vec![(1_000, c1)]);
        assert!(!PendingChildKeys::<Test>::contains_key(n_null_skipped, p3));
        assert_eq!(SubtensorModule::get_children(&p3, n_null_skipped), vec![(3_000, c3)]);
        assert!(PendingChildKeys::<Test>::contains_key(n_non_due, p2));
        assert!(SubtensorModule::get_children(&p2, n_non_due).is_empty());
        assert!(PendingChildKeys::<Test>::contains_key(n_deferred, p_def));
        assert!(SubtensorModule::get_children(&p_def, n_deferred).is_empty());

        let events = System::events();
        assert!(events.iter().any(|rec| matches!(
            rec.event,
            RuntimeEvent::SubtensorModule(Event::EpochSkipped { netuid, block: 20 })
                if netuid == n_null_skipped
        )));
        assert!(events.iter().any(|rec| matches!(
            rec.event,
            RuntimeEvent::SubtensorModule(Event::EpochDeferred { netuid, from_block: 20, to_block: 21 })
                if netuid == n_deferred
        )));

        // Event order must match `all_netuids` order (`n_consistent` before `n_null_skipped`),
        // NOT the Null-reordered `slot_order` (`n_null_skipped` first).
        let set_children_netuids: Vec<NetUid> = events
            .into_iter()
            .filter_map(|rec| match rec.event {
                RuntimeEvent::SubtensorModule(Event::SetChildren(_, netuid, _)) => Some(netuid),
                _ => None,
            })
            .collect();
        assert_eq!(set_children_netuids, vec![n_consistent, n_null_skipped]);
    });

    // 2. Genesis / block-0 edge case: `LastEpochBlock` defaults to `0 == block_number`
    //    even when no epoch fires; `block_step` must still apply pending children.
    new_test_ext(0).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let net = NetUid::from(1);
        add_network(net, 100, 0);
        let p = U256::from(401);
        let c = U256::from(402);
        Owner::<Test>::insert(p, U256::from(400));
        PendingChildKeys::<Test>::insert(net, p, (vec![(5_000, c)], 0u64));
        LastEpochBlock::<Test>::remove(net); // defaults to 0

        assert_eq!(System::block_number(), 0);
        assert_ok!(SubtensorModule::block_step());
        assert!(
            !PendingChildKeys::<Test>::contains_key(net, p),
            "block-0 fallback must preserve legacy LastEpochBlock == 0 trigger"
        );
        assert_eq!(SubtensorModule::get_children(&p, net), vec![(5_000, c)]);
    });
}

/// A1.4: `drain_pending_weighing` uses the post-increment `BlocksSinceLastStep` value for
/// the `BlocksSinceLastStep > tempo` safety-net trigger.
#[test]
fn a1_4_blocks_since_last_step_safety_net_uses_post_increment_value() {
    new_test_ext(50).execute_with(|| {
        let net = NetUid::from(1);
        add_network(net, 10, 0);

        // Anchor `LastEpochBlock` at 49 so `current_block - last = 1 < tempo`, and no PendingEpochAt.
        LastEpochBlock::<Test>::insert(net, 49);
        PendingEpochAt::<Test>::insert(net, 0);

        // Pre-increment = 9 -> post-increment = 10 == tempo (NOT > tempo) -> must NOT fire.
        BlocksSinceLastStep::<Test>::insert(net, 9);
        let (emitted, _, consumed) = SubtensorModule::drain_pending_weighing(&[net], 50);
        assert!(emitted.is_empty());
        assert!(consumed.is_empty());
        assert_eq!(BlocksSinceLastStep::<Test>::get(net), 10);

        // Next block: pre-increment = 10 -> post-increment = 11 > tempo -> MUST fire!
        let (emitted, _, consumed) = SubtensorModule::drain_pending_weighing(&[net], 51);
        assert!(emitted.contains_key(&net));
        assert_eq!(consumed, vec![net]);
        assert_eq!(BlocksSinceLastStep::<Test>::get(net), 0);
        assert_eq!(LastEpochBlock::<Test>::get(net), 51);
    });
}

/// A1.7 + A1.8: Single `SubnetMechanism` read in `update_moving_prices_for` plus
/// `try_get` write-skipping on `SubnetMovingPrice` preserving absent-key materialization.
#[test]
fn a1_7_and_a1_8_moving_price_mechanism_sharing_and_key_presence() {
    let mut ext = new_test_ext(10);
    let mut started_dyn = NetUid::from(0);
    let mut unstarted_dyn = NetUid::from(0);
    let mut stable = NetUid::from(0);

    ext.execute_with(|| {
        let hk = U256::from(50);
        let ck = U256::from(51);
        started_dyn = add_dynamic_network(&hk, &ck);
        unstarted_dyn = add_dynamic_network_without_emission_block(&hk, &ck);
        stable = NetUid::from(99);
        add_network(stable, 10, 0);
        SubnetMechanism::<Test>::insert(stable, 0);

        // Make started_dyn have spot == 0 and absent SubnetMovingPrice so new_moving == 0 (the default).
        SubnetAlphaIn::<Test>::insert(started_dyn, AlphaBalance::ZERO);
        SubnetTAO::<Test>::insert(started_dyn, TaoBalance::from(100_u64));
        SubnetMovingPrice::<Test>::remove(started_dyn);
        SubnetMovingPrice::<Test>::remove(unstarted_dyn);
        SubnetMovingPrice::<Test>::remove(stable);
        FirstEmissionBlockNumber::<Test>::insert(started_dyn, 5);
    });
    ext.commit_all().unwrap();

    // Step 1: Absent `SubnetMovingPrice` on started dynamic subnet MUST be materialized even when 0.
    ext.execute_with(|| {
        SubtensorModule::update_moving_prices();
        assert!(
            SubnetMovingPrice::<Test>::contains_key(started_dyn),
            "absent SubnetMovingPrice key must be materialized even when value equals default 0"
        );
        assert_eq!(
            SubnetMovingPrice::<Test>::get(started_dyn),
            I96F32::from_num(0)
        );
        // Unstarted dynamic subnet and stable subnet do NOT write `SubnetMovingPrice`,
        // while `SubnetFastMovingPrice` / `SubnetGammaPrice` still follow exact semantics.
        assert!(!SubnetMovingPrice::<Test>::contains_key(unstarted_dyn));
        assert!(SubnetFastMovingPrice::<Test>::contains_key(unstarted_dyn));
        assert!(!SubnetMovingPrice::<Test>::contains_key(stable));
        assert_eq!(SubnetGammaPrice::<Test>::get(stable), U64F64::from_num(1));
    });
    ext.commit_all().unwrap();

    // Step 2: With `SubnetMovingPrice` now present at 0 and `spot == 0`, next update produces
    // identical `0`, so the write MUST be skipped in the storage overlay.
    let moving_key = SubnetMovingPrice::<Test>::hashed_key_for(started_dyn);
    ext.execute_with(|| {
        System::set_block_number(11);
        SubtensorModule::update_moving_prices();
    });
    let written_keys: BTreeSet<Vec<u8>> = ext
        .overlayed_changes()
        .changes()
        .map(|(k, _)| k.to_vec())
        .collect();
    assert!(
        !written_keys.contains(&moving_key),
        "unchanged SubnetMovingPrice write should be skipped when key is already present"
    );

    // Step 3: Raise spot price above 0 with a non-trivial EMA step -> `SubnetMovingPrice` updates.
    ext.execute_with(|| {
        SubnetMovingAlpha::<Test>::put(I96F32::from_num(0.5));
        EMAPriceHalvingBlocks::<Test>::insert(started_dyn, 1);
        SubnetAlphaIn::<Test>::insert(started_dyn, AlphaBalance::from(100_000_000_000_u64));
        SubnetTAO::<Test>::insert(started_dyn, TaoBalance::from(50_000_000_000_u64));
        System::set_block_number(12);
        SubtensorModule::update_moving_prices();
        assert!(SubnetMovingPrice::<Test>::get(started_dyn) > I96F32::from_num(0));
    });
}

/// A1.8: Absent-key materialization and unchanged-write skipping for `SubnetAlphaOutEmission`,
/// `SubnetAlphaInEmission`, `SubnetTaoInEmission`, `SubnetExcessTao`, and `RootProp`.
#[test]
fn a1_8_emission_and_root_prop_key_presence_and_write_skipping() {
    let mut ext = new_test_ext(10);
    let mut net = NetUid::from(0);

    ext.execute_with(|| {
        let hk = U256::from(60);
        let ck = U256::from(61);
        net = add_dynamic_network(&hk, &ck);
        // Disable pool-side emission and zero root TAO so all four zero-guarded fields AND
        // steady `SubnetAlphaOutEmission` can be tested for absent -> materialized -> skipped.
        SubnetEmissionEnabled::<Test>::insert(net, false);
        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::ZERO);

        SubnetAlphaInEmission::<Test>::remove(net);
        SubnetTaoInEmission::<Test>::remove(net);
        SubnetExcessTao::<Test>::remove(net);
        SubnetAlphaOutEmission::<Test>::remove(net);
        RootProp::<Test>::remove(net);
    });
    ext.commit_all().unwrap();

    // First block: ALL 5 keys are absent -> MUST be materialized even when value == 0.
    ext.execute_with(|| {
        let mut emissions = BTreeMap::new();
        emissions.insert(net, U96F32::from_num(0u64));
        let credit = SubtensorModule::mint_tao(TaoBalance::ZERO);
        SubtensorModule::emit_to_subnets(&[net], &emissions, credit, false);
        SubtensorModule::update_root_prop();

        assert!(SubnetAlphaInEmission::<Test>::contains_key(net));
        assert_eq!(SubnetAlphaInEmission::<Test>::get(net), AlphaBalance::ZERO);
        assert!(SubnetTaoInEmission::<Test>::contains_key(net));
        assert_eq!(SubnetTaoInEmission::<Test>::get(net), TaoBalance::ZERO);
        assert!(SubnetExcessTao::<Test>::contains_key(net));
        assert_eq!(SubnetExcessTao::<Test>::get(net), TaoBalance::ZERO);
        assert!(SubnetAlphaOutEmission::<Test>::contains_key(net));
        assert_eq!(
            SubnetAlphaOutEmission::<Test>::get(net),
            AlphaBalance::from(1_000_000_000_u64)
        );
        assert!(RootProp::<Test>::contains_key(net));
        assert_eq!(RootProp::<Test>::get(net), U96F32::from_num(0));
    });
    ext.commit_all().unwrap();

    // Second block: all 5 keys are present with the exact same values -> ALL 5 writes skipped!
    let k_alpha_in = SubnetAlphaInEmission::<Test>::hashed_key_for(net);
    let k_tao_in = SubnetTaoInEmission::<Test>::hashed_key_for(net);
    let k_excess = SubnetExcessTao::<Test>::hashed_key_for(net);
    let k_alpha_out = SubnetAlphaOutEmission::<Test>::hashed_key_for(net);
    let k_root_prop = RootProp::<Test>::hashed_key_for(net);

    ext.execute_with(|| {
        let mut emissions = BTreeMap::new();
        emissions.insert(net, U96F32::from_num(0u64));
        let credit = SubtensorModule::mint_tao(TaoBalance::ZERO);
        SubtensorModule::emit_to_subnets(&[net], &emissions, credit, false);
        SubtensorModule::update_root_prop();
    });

    let written_keys: BTreeSet<Vec<u8>> = ext
        .overlayed_changes()
        .changes()
        .map(|(k, _)| k.to_vec())
        .collect();
    assert!(!written_keys.contains(&k_alpha_in));
    assert!(!written_keys.contains(&k_tao_in));
    assert!(!written_keys.contains(&k_excess));
    assert!(!written_keys.contains(&k_alpha_out));
    assert!(!written_keys.contains(&k_root_prop));
}

/// A1.9: Reusing `SubnetAlphaIn` between `get_alpha_issuance` and
/// `current_alpha_price_with_alpha_reserve` yields bit-identical `get_subnet_terms`.
#[test]
fn a1_9_get_subnet_terms_reuses_alpha_in_with_exact_parity() {
    new_test_ext(1).execute_with(|| {
        let hk = U256::from(70);
        let ck = U256::from(71);
        let dyn_net = add_dynamic_network(&hk, &ck);
        let zero_alpha_net = add_dynamic_network(&hk, &ck);
        let stable_net = NetUid::from(98);
        add_network(stable_net, 10, 0);
        SubnetMechanism::<Test>::insert(stable_net, 0);

        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(100_000_000_000_u64));
        SubtensorModule::set_tao_weight(u64::MAX / 2);

        SubnetAlphaIn::<Test>::insert(dyn_net, AlphaBalance::from(400_000_000_000_u64));
        SubnetAlphaOut::<Test>::insert(dyn_net, AlphaBalance::from(600_000_000_000_u64));
        SubnetTAO::<Test>::insert(dyn_net, TaoBalance::from(100_000_000_000_u64));

        SubnetAlphaIn::<Test>::insert(zero_alpha_net, AlphaBalance::ZERO);
        SubnetAlphaOut::<Test>::insert(zero_alpha_net, AlphaBalance::from(50_000_000_000_u64));
        SubnetTAO::<Test>::insert(zero_alpha_net, TaoBalance::from(10_000_000_000_u64));

        SubnetAlphaIn::<Test>::insert(stable_net, AlphaBalance::from(200_000_000_000_u64));
        SubnetAlphaOut::<Test>::insert(stable_net, AlphaBalance::from(300_000_000_000_u64));
        SubnetTAO::<Test>::insert(stable_net, TaoBalance::from(200_000_000_000_u64));

        let mut emissions = BTreeMap::new();
        emissions.insert(dyn_net, U96F32::from_num(500_000_000_u64));
        emissions.insert(zero_alpha_net, U96F32::from_num(200_000_000_u64));
        emissions.insert(stable_net, U96F32::from_num(300_000_000_u64));

        let (tao_in, alpha_in, alpha_out, excess_tao) =
            SubtensorModule::get_subnet_terms(&emissions);

        let weighted_root_tao = SubtensorModule::weighted_root_tao();
        for (&net, &tao_em) in &emissions {
            let alpha_issuance = SubtensorModule::get_alpha_issuance(net);
            let expected_alpha_out = U96F32::saturating_from_num(
                SubtensorModule::get_block_emission_for_issuance(alpha_issuance.into())
                    .unwrap_or(0),
            );
            let price = U96F32::saturating_from_num(
                <Test as Config>::SwapInterface::current_alpha_price(net),
            );
            let mut expected_tao_in = tao_em;
            let mut expected_alpha_in = tao_em.checked_div(price).unwrap_or(U96F32::from_num(0));
            let rp = crate::subnets::emission_weights::root_proportion_from_weighted(
                weighted_root_tao,
                U96F32::from_num(alpha_issuance),
            );
            let cap = rp.saturating_mul(expected_alpha_out);
            if expected_alpha_in > cap {
                expected_alpha_in = cap;
                expected_tao_in = expected_alpha_in.saturating_mul(price);
            }
            let expected_excess = tao_em.saturating_sub(expected_tao_in);

            assert_eq!(tao_in[&net].to_bits(), expected_tao_in.to_bits());
            assert_eq!(alpha_in[&net].to_bits(), expected_alpha_in.to_bits());
            assert_eq!(alpha_out[&net].to_bits(), expected_alpha_out.to_bits());
            assert_eq!(excess_tao[&net].to_bits(), expected_excess.to_bits());
        }
    });
}

/// A1.10: `evaluate_emission_gate` live (`mutate_bar = true`) and read-only (`mutate_bar = false`)
/// produce bit-identical shares & raw total prices while live skips `price_mult_map`, and
/// `apply_emission_gate` restores exact ungated shares on fixed-point underflow without cloning.
#[test]
fn a1_10_emission_gate_live_vs_reporting_parity_and_underflow_restore() {
    new_test_ext(100).execute_with(|| {
        let hk = U256::from(80);
        let ck = U256::from(81);
        let n1 = add_dynamic_network(&hk, &ck);
        let n2 = add_dynamic_network(&hk, &ck);
        let n3 = add_dynamic_network(&hk, &ck);

        SubnetMovingPrice::<Test>::insert(n1, I96F32::from_num(0.8));
        SubnetMovingPrice::<Test>::insert(n2, I96F32::from_num(0.3));
        SubnetMovingPrice::<Test>::insert(n3, I96F32::from_num(0.05));
        SubnetTAO::<Test>::insert(n1, TaoBalance::from(50_000_000_000_u64));
        SubnetTAO::<Test>::insert(n2, TaoBalance::from(30_000_000_000_u64));
        SubnetTAO::<Test>::insert(n3, TaoBalance::from(10_000_000_000_u64));

        // Exercise the non-fast-path multi-stage pipeline with price gate + flow gate + lambda.
        PriceGateEnabled::<Test>::put(true);
        FlowGateEnabled::<Test>::put(true);
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(0.5));
        EmissionBarRank::<Test>::put(2);
        EmissionGateExponent::<Test>::put(U64F64::from_num(4));
        EmissionGateBar::<Test>::put(U64F64::from_num(0.25));

        let subnets = [n1, n2, n3];
        let (ro_shares, ro_total, ro_infos) =
            SubtensorModule::evaluate_emission_gate(&subnets, false);
        let (live_shares, live_total, live_infos) =
            SubtensorModule::evaluate_emission_gate(&subnets, true);

        assert_eq!(ro_shares, live_shares);
        assert_eq!(ro_total.to_bits(), live_total.to_bits());
        assert!(live_infos.is_empty());
        assert_eq!(ro_infos.len(), 3);
        for info in &ro_infos {
            assert_eq!(
                info.final_weight,
                live_shares[&info.netuid].to_bits(),
                "read-only final_weight must match live share"
            );
            assert!(
                info.price_gate_mult < U64F64::from_num(1).to_bits(),
                "read-only path must still populate price_gate_mult"
            );
        }

        // Underflow fallback in `apply_emission_gate`: extreme bar + exponent zeros every gated
        // product, so `shares` must remain bit-for-bit identical to the ungated input.
        EmissionGateBar::<Test>::put(U64F64::from_num(1_000_000));
        EmissionGateExponent::<Test>::put(U64F64::from_num(100));
        let mut shares = BTreeMap::new();
        shares.insert(n1, U64F64::from_bits(1));
        shares.insert(n2, U64F64::from_bits(2));
        shares.insert(n3, U64F64::from_num(0));
        let ungated_before = shares.clone();
        SubtensorModule::apply_emission_gate(&mut shares);
        assert_eq!(
            shares, ungated_before,
            "underflow must preserve exact ungated shares without mutating them"
        );
    });
}

/// A1.3 (F1): Nonzero-block paths where `LastEpochBlock == current_block` before `block_step`
/// (`migrate_dynamic_tempo`, `apply_tempo_with_cycle_reset`, `init_new_network` with stagger 0,
/// same-block `drain_pending` + `block_step`, `tempo == 0`, and cap-deferred subnets with
/// pre-set `LastEpochBlock == current_block`) must still trigger `try_set_pending_children`.
#[test]
fn a1_3_nonzero_block_preseeded_last_epoch_block_paths() {
    // (a) `migrate_dynamic_tempo` at nonzero block 9:
    //     n_mig = 1, tempo = 10 -> (9 + 1 + 1) % 11 == 0 -> LastEpochBlock = 9 == current_block.
    //     n_other = 2, tempo = 10 -> (9 + 2 + 1) % 11 == 1 -> LastEpochBlock = 8 != current_block.
    new_test_ext(9).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let n_mig = NetUid::from(1);
        let n_other = NetUid::from(2);
        add_network(n_mig, 10, 0);
        add_network(n_other, 10, 0);

        let p1 = U256::from(1001);
        let c1 = U256::from(1002);
        Owner::<Test>::insert(p1, U256::from(1000));
        PendingChildKeys::<Test>::insert(n_mig, p1, (vec![(1_000, c1)], 0u64));

        let p2 = U256::from(1003);
        let c2 = U256::from(1004);
        Owner::<Test>::insert(p2, U256::from(1000));
        PendingChildKeys::<Test>::insert(n_other, p2, (vec![(2_000, c2)], 0u64));

        let _ = crate::migrations::migrate_dynamic_tempo::migrate_dynamic_tempo::<Test>();
        assert_eq!(LastEpochBlock::<Test>::get(n_mig), 9);
        assert_eq!(LastEpochBlock::<Test>::get(n_other), 8);

        assert_ok!(SubtensorModule::block_step());
        // No epoch ran on n_mig (BlocksSinceLastStep incremented from 0 -> 1), yet pending
        // children MUST be applied because `LastEpochBlock == current_block`.
        assert_eq!(BlocksSinceLastStep::<Test>::get(n_mig), 1);
        assert!(!PendingChildKeys::<Test>::contains_key(n_mig, p1));
        assert_eq!(SubtensorModule::get_children(&p1, n_mig), vec![(1_000, c1)]);
        // n_other had LastEpochBlock == 8 != 9 -> stayed pending.
        assert!(PendingChildKeys::<Test>::contains_key(n_other, p2));
        assert!(SubtensorModule::get_children(&p2, n_other).is_empty());
    });

    // (b) `apply_tempo_with_cycle_reset` at nonzero block 30 before direct `block_step()`.
    new_test_ext(30).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let net = NetUid::from(1);
        add_network(net, 10, 0);
        LastEpochBlock::<Test>::insert(net, 25);

        let p = U256::from(1101);
        let c = U256::from(1102);
        Owner::<Test>::insert(p, U256::from(1100));
        PendingChildKeys::<Test>::insert(net, p, (vec![(1_500, c)], 0u64));

        SubtensorModule::apply_tempo_with_cycle_reset(net, 20);
        assert_eq!(LastEpochBlock::<Test>::get(net), 30);

        assert_ok!(SubtensorModule::block_step());
        assert!(!PendingChildKeys::<Test>::contains_key(net, p));
        assert_eq!(SubtensorModule::get_children(&p, net), vec![(1_500, c)]);
    });

    // (c) `init_new_network` with stagger == 0 (`netuid % tempo == 0`) vs non-zero stagger
    //     at nonzero block 35 before direct `block_step()`.
    new_test_ext(35).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let n_zero_stagger = NetUid::from(10);
        let n_nonzero_stagger = NetUid::from(11);
        SubtensorModule::init_new_network(n_zero_stagger, 10);
        SubtensorModule::init_new_network(n_nonzero_stagger, 10);
        assert_eq!(LastEpochBlock::<Test>::get(n_zero_stagger), 35);
        assert_eq!(LastEpochBlock::<Test>::get(n_nonzero_stagger), 34);

        let p1 = U256::from(1201);
        let c1 = U256::from(1202);
        Owner::<Test>::insert(p1, U256::from(1200));
        PendingChildKeys::<Test>::insert(n_zero_stagger, p1, (vec![(2_500, c1)], 0u64));

        let p2 = U256::from(1203);
        let c2 = U256::from(1204);
        Owner::<Test>::insert(p2, U256::from(1200));
        PendingChildKeys::<Test>::insert(n_nonzero_stagger, p2, (vec![(2_600, c2)], 0u64));

        assert_ok!(SubtensorModule::block_step());
        assert!(!PendingChildKeys::<Test>::contains_key(n_zero_stagger, p1));
        assert_eq!(
            SubtensorModule::get_children(&p1, n_zero_stagger),
            vec![(2_500, c1)]
        );
        assert!(PendingChildKeys::<Test>::contains_key(
            n_nonzero_stagger,
            p2
        ));
    });

    // (d) Same-block `drain_pending` followed by direct `block_step()`.
    new_test_ext(40).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let net = NetUid::from(1);
        add_network(net, 10, 0);
        LastEpochBlock::<Test>::insert(net, 30);

        let drained = SubtensorModule::drain_pending(&[net], 40);
        assert!(drained.contains_key(&net));
        assert_eq!(LastEpochBlock::<Test>::get(net), 40);

        let p = U256::from(1301);
        let c = U256::from(1302);
        Owner::<Test>::insert(p, U256::from(1300));
        PendingChildKeys::<Test>::insert(net, p, (vec![(3_500, c)], 0u64));

        assert_ok!(SubtensorModule::block_step());
        assert!(!PendingChildKeys::<Test>::contains_key(net, p));
        assert_eq!(SubtensorModule::get_children(&p, net), vec![(3_500, c)]);
    });

    // (e) `tempo == 0` subnets at nonzero block 50 (fallback read when `observed_last == None`).
    new_test_ext(50).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let n_match = NetUid::from(1);
        let n_miss = NetUid::from(2);
        add_network(n_match, 0, 0);
        add_network(n_miss, 0, 0);
        LastEpochBlock::<Test>::insert(n_match, 50);
        LastEpochBlock::<Test>::insert(n_miss, 49);

        let p1 = U256::from(1401);
        let c1 = U256::from(1402);
        Owner::<Test>::insert(p1, U256::from(1400));
        PendingChildKeys::<Test>::insert(n_match, p1, (vec![(4_100, c1)], 0u64));

        let p2 = U256::from(1403);
        let c2 = U256::from(1404);
        Owner::<Test>::insert(p2, U256::from(1400));
        PendingChildKeys::<Test>::insert(n_miss, p2, (vec![(4_200, c2)], 0u64));

        assert_ok!(SubtensorModule::block_step());
        assert!(!PendingChildKeys::<Test>::contains_key(n_match, p1));
        assert_eq!(
            SubtensorModule::get_children(&p1, n_match),
            vec![(4_100, c1)]
        );
        assert!(PendingChildKeys::<Test>::contains_key(n_miss, p2));
    });

    // (f) Cap-deferred subnets with pre-set `LastEpochBlock == current_block` via
    //     `PendingEpochAt` and `BlocksSinceLastStep > tempo`, vs normal cap-deferred.
    new_test_ext(60).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        crate::MaxEpochsPerBlock::<Test>::set(1);

        let n_blocker = NetUid::from(1);
        let n_def_pending = NetUid::from(2);
        let n_def_safety = NetUid::from(3);
        let n_def_normal = NetUid::from(4);
        for net in [n_blocker, n_def_pending, n_def_safety, n_def_normal] {
            add_network(net, 10, 0);
            BlocksSinceLastStep::<Test>::insert(net, 0);
            PendingEpochAt::<Test>::insert(net, 0);
        }

        // n_blocker runs and consumes the single cap slot.
        LastEpochBlock::<Test>::insert(n_blocker, 50);
        // n_def_pending triggers via PendingEpochAt (observed_last == None) and has LastEpochBlock == 60.
        LastEpochBlock::<Test>::insert(n_def_pending, 60);
        PendingEpochAt::<Test>::insert(n_def_pending, 60);
        // n_def_safety triggers via BlocksSinceLastStep (10 -> 11 > 10, observed_last == None)
        // and has LastEpochBlock == 60.
        LastEpochBlock::<Test>::insert(n_def_safety, 60);
        BlocksSinceLastStep::<Test>::insert(n_def_safety, 10);
        // n_def_normal triggers via LastEpochBlock (observed_last == Some(50) != Some(60)).
        LastEpochBlock::<Test>::insert(n_def_normal, 50);

        let pairs = [
            (n_blocker, U256::from(1501), U256::from(1502), 5_100u64),
            (n_def_pending, U256::from(1503), U256::from(1504), 5_200u64),
            (n_def_safety, U256::from(1505), U256::from(1506), 5_300u64),
            (n_def_normal, U256::from(1507), U256::from(1508), 5_400u64),
        ];
        for (net, p, c, prop) in pairs {
            Owner::<Test>::insert(p, U256::from(1500));
            PendingChildKeys::<Test>::insert(net, p, (vec![(prop, c)], 0u64));
        }

        System::reset_events();
        assert_ok!(SubtensorModule::block_step_for(&[
            n_blocker,
            n_def_pending,
            n_def_safety,
            n_def_normal,
        ]));

        // All three deferred subnets emit EpochDeferred.
        let events = System::events();
        for net in [n_def_pending, n_def_safety, n_def_normal] {
            assert!(events.iter().any(|rec| matches!(
                rec.event,
                RuntimeEvent::SubtensorModule(Event::EpochDeferred {
                    netuid,
                    from_block: 60,
                    to_block: 61,
                }) if netuid == net
            )));
        }

        // n_blocker, n_def_pending, and n_def_safety all had final LastEpochBlock == 60;
        // n_def_normal remained at 50 and stayed pending.
        assert!(!PendingChildKeys::<Test>::contains_key(
            n_blocker, pairs[0].1
        ));
        assert!(!PendingChildKeys::<Test>::contains_key(
            n_def_pending,
            pairs[1].1
        ));
        assert!(!PendingChildKeys::<Test>::contains_key(
            n_def_safety,
            pairs[2].1
        ));
        assert!(PendingChildKeys::<Test>::contains_key(
            n_def_normal,
            pairs[3].1
        ));

        let set_children_netuids: Vec<NetUid> = events
            .into_iter()
            .filter_map(|rec| match rec.event {
                RuntimeEvent::SubtensorModule(Event::SetChildren(_, netuid, _)) => Some(netuid),
                _ => None,
            })
            .collect();
        assert_eq!(
            set_children_netuids,
            vec![n_blocker, n_def_pending, n_def_safety]
        );
    });
}

/// A1.3 (F1): `NetUid::ROOT` and `block_number == 0` preserve exact `LastEpochBlock == block_number`
/// semantics and `all_netuids` ordering (including explicit nonzero `LastEpochBlock` at block 0).
#[test]
fn a1_3_root_and_block_zero_exact_semantics() {
    // (a) `NetUid::ROOT` at nonzero block 25: ignored when LastEpochBlock != 25,
    //     applied in exact `all_netuids` position when LastEpochBlock == 25.
    for root_matches in [false, true] {
        new_test_ext(25).execute_with(|| {
            StakeThreshold::<Test>::set(0);
            let n1 = NetUid::from(1);
            let n2 = NetUid::from(2);
            add_network(n1, 10, 0);
            add_network(n2, 10, 0);
            LastEpochBlock::<Test>::insert(n1, 15);
            LastEpochBlock::<Test>::insert(n2, 15);
            LastEpochBlock::<Test>::insert(NetUid::ROOT, if root_matches { 25 } else { 24 });

            let p1 = U256::from(2001);
            let c1 = U256::from(2002);
            Owner::<Test>::insert(p1, U256::from(2000));
            PendingChildKeys::<Test>::insert(n1, p1, (vec![(1_000, c1)], 0u64));

            let p_root = U256::from(2003);
            let c_root = U256::from(2004);
            Owner::<Test>::insert(p_root, U256::from(2000));
            PendingChildKeys::<Test>::insert(NetUid::ROOT, p_root, (vec![(2_000, c_root)], 0u64));

            let p2 = U256::from(2005);
            let c2 = U256::from(2006);
            Owner::<Test>::insert(p2, U256::from(2000));
            PendingChildKeys::<Test>::insert(n2, p2, (vec![(3_000, c2)], 0u64));

            System::reset_events();
            // Place NetUid::ROOT between n1 and n2 to verify exact `all_netuids` order.
            assert_ok!(SubtensorModule::block_step_for(&[n1, NetUid::ROOT, n2]));

            assert!(!PendingChildKeys::<Test>::contains_key(n1, p1));
            assert!(!PendingChildKeys::<Test>::contains_key(n2, p2));
            assert_eq!(
                !PendingChildKeys::<Test>::contains_key(NetUid::ROOT, p_root),
                root_matches
            );

            let set_children_netuids: Vec<NetUid> = System::events()
                .into_iter()
                .filter_map(|rec| match rec.event {
                    RuntimeEvent::SubtensorModule(Event::SetChildren(_, netuid, _)) => Some(netuid),
                    _ => None,
                })
                .collect();
            let expected = if root_matches {
                vec![n1, NetUid::ROOT, n2]
            } else {
                vec![n1, n2]
            };
            assert_eq!(set_children_netuids, expected);
        });
    }

    // (b) `block_number == 0`: default `0` anchor triggers (including ROOT and tempo == 0),
    //     while an explicit nonzero anchor MUST NOT trigger.
    new_test_ext(0).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        let n_default = NetUid::from(1);
        let n_tempo0_default = NetUid::from(2);
        let n_explicit_nonzero = NetUid::from(3);
        let n_tempo0_nonzero = NetUid::from(4);

        add_network(n_default, 100, 0);
        add_network(n_tempo0_default, 0, 0);
        add_network(n_explicit_nonzero, 100, 0);
        add_network(n_tempo0_nonzero, 0, 0);

        LastEpochBlock::<Test>::remove(NetUid::ROOT);
        LastEpochBlock::<Test>::remove(n_default);
        LastEpochBlock::<Test>::remove(n_tempo0_default);
        LastEpochBlock::<Test>::insert(n_explicit_nonzero, 5);
        LastEpochBlock::<Test>::insert(n_tempo0_nonzero, 5);

        let entries = [
            (NetUid::ROOT, U256::from(2101), U256::from(2102), true),
            (n_default, U256::from(2103), U256::from(2104), true),
            (n_tempo0_default, U256::from(2105), U256::from(2106), true),
            (
                n_explicit_nonzero,
                U256::from(2107),
                U256::from(2108),
                false,
            ),
            (n_tempo0_nonzero, U256::from(2109), U256::from(2110), false),
        ];
        for (net, p, c, _) in entries {
            Owner::<Test>::insert(p, U256::from(2100));
            PendingChildKeys::<Test>::insert(net, p, (vec![(1_000, c)], 0u64));
        }

        assert_ok!(SubtensorModule::block_step_for(&[
            NetUid::ROOT,
            n_default,
            n_tempo0_default,
            n_explicit_nonzero,
            n_tempo0_nonzero,
        ]));

        for (net, p, _, should_apply) in entries {
            assert_eq!(
                !PendingChildKeys::<Test>::contains_key(net, p),
                should_apply,
                "block-0 mismatch for {net:?}"
            );
        }
    });

    // (c) `NetUid::ROOT` at block 0 with explicit nonzero `LastEpochBlock` must NOT trigger.
    new_test_ext(0).execute_with(|| {
        StakeThreshold::<Test>::set(0);
        LastEpochBlock::<Test>::insert(NetUid::ROOT, 5);
        let p = U256::from(2201);
        let c = U256::from(2202);
        Owner::<Test>::insert(p, U256::from(2200));
        PendingChildKeys::<Test>::insert(NetUid::ROOT, p, (vec![(1_000, c)], 0u64));

        assert_ok!(SubtensorModule::block_step_for(&[NetUid::ROOT]));
        assert!(PendingChildKeys::<Test>::contains_key(NetUid::ROOT, p));
    });
}

/// A1.3 (F1 + skeptic): `should_run_epoch_with_tempo` exposes `observed_last_epoch_block` for
/// reuse without redundant reads, and `drain_pending_weighing_with_epoch_set` returns the exact
/// `BTreeSet<NetUid>` of `{netuid | LastEpochBlock::get(netuid) == current_block}` across a
/// mixed batch of non-due, pre-seeded, due, skipped inconsistent, `tempo == 0`, and cap-deferred
/// subnets.
#[test]
fn a1_3_should_run_epoch_with_tempo_and_epoch_set_equivalence() {
    new_test_ext(100).execute_with(|| {
        let net = NetUid::from(1);
        add_network(net, 10, 0);

        // tempo == 0 -> (false, None)
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 0, Some(0)),
            (false, None)
        );

        // PendingEpochAt due -> (true, None)
        PendingEpochAt::<Test>::insert(net, 100);
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 10, Some(0)),
            (true, None)
        );
        PendingEpochAt::<Test>::insert(net, 0);

        // Safety-net blocks_since_last_step > tempo -> (true, None)
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 10, Some(11)),
            (true, None)
        );

        // Normal non-due tempo > 0 -> (false, Some(last)) (read reused!)
        LastEpochBlock::<Test>::insert(net, 95);
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 10, Some(5)),
            (false, Some(95))
        );

        // Normal pre-seeded LastEpochBlock == current_block -> (false, Some(current_block))
        LastEpochBlock::<Test>::insert(net, 100);
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 10, Some(1)),
            (false, Some(100))
        );

        // Normal due via LastEpochBlock -> (true, Some(last))
        LastEpochBlock::<Test>::insert(net, 90);
        assert_eq!(
            SubtensorModule::should_run_epoch_with_tempo(net, 100, 10, Some(5)),
            (true, Some(90))
        );

        // Mixed 20-subnet batch verifying exact set equality with final storage state.
        crate::MaxEpochsPerBlock::<Test>::set(2);
        let mut subnets = Vec::new();
        for id in 2u16..=21u16 {
            let n = NetUid::from(id);
            let tempo = if id == 18 || id == 19 { 0 } else { 10 };
            add_network(n, tempo, 0);
            BlocksSinceLastStep::<Test>::insert(n, 0);
            PendingEpochAt::<Test>::insert(n, 0);
            match id {
                // Due skipped inconsistent BEFORE the cap is filled (4 subnets: do not consume
                // cap, DO write LastEpochBlock = 100)
                2..=5 => {
                    LastEpochBlock::<Test>::insert(n, 90);
                    let dup = U256::from(9000 + u64::from(id));
                    Keys::<Test>::insert(n, 0, dup);
                    Keys::<Test>::insert(n, 1, dup);
                }
                // Due consistent (take the 2 cap slots)
                6 | 7 => LastEpochBlock::<Test>::insert(n, 90),
                // Cap-deferred via PendingEpochAt with LastEpochBlock == 100
                8 => {
                    LastEpochBlock::<Test>::insert(n, 100);
                    PendingEpochAt::<Test>::insert(n, 100);
                }
                // Cap-deferred via normal LastEpochBlock == 90
                9 => LastEpochBlock::<Test>::insert(n, 90),
                // Pre-seeded non-due (LastEpochBlock == 100)
                10 | 11 => LastEpochBlock::<Test>::insert(n, 100),
                // Normal non-due (LastEpochBlock == 95)
                12..=17 => LastEpochBlock::<Test>::insert(n, 95),
                // tempo == 0 with LastEpochBlock == 100 vs 95
                18 => LastEpochBlock::<Test>::insert(n, 100),
                19 => LastEpochBlock::<Test>::insert(n, 95),
                // Cap-deferred via safety net with LastEpochBlock == 100
                20 => {
                    LastEpochBlock::<Test>::insert(n, 100);
                    BlocksSinceLastStep::<Test>::insert(n, 10);
                }
                // Normal non-due
                _ => LastEpochBlock::<Test>::insert(n, 98),
            }
            subnets.push(n);
        }

        let (_, _, epoch_set) =
            SubtensorModule::drain_pending_weighing_with_epoch_set(&subnets, 100);
        let expected_from_storage: BTreeSet<NetUid> = subnets
            .iter()
            .copied()
            .filter(|&n| LastEpochBlock::<Test>::get(n) == 100)
            .collect();
        assert_eq!(epoch_set, expected_from_storage);
        // Sanity check: includes skipped (2..=5), running (6,7), deferred-matching (8,20),
        // pre-seeded (10,11), and tempo==0 matching (18); excludes deferred-non-matching (9)
        // and non-due (12..=17, 19, 21).
        for expected_id in [2u16, 3, 4, 5, 6, 7, 8, 10, 11, 18, 20] {
            assert!(epoch_set.contains(&NetUid::from(expected_id)));
        }
        for excluded_id in [9u16, 12, 13, 14, 15, 16, 17, 19, 21] {
            assert!(!epoch_set.contains(&NetUid::from(excluded_id)));
        }
    });
}
