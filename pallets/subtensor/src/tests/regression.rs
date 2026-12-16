//! Critical regressions involving significant losses or unavailable functionality.
//! Existing tests are protected by the explicit-human-approval rule in AGENTS.md.

use super::claim_root::{fund_pool, register_on_root};
use super::mock::*;
use crate::{
    BasketRate, BasketShares, BurnIncreaseMult, ChainIdentityV2, CheckColdkeySwap,
    ColdkeySwapAnnouncementDelay, ColdkeySwapAnnouncements, ColdkeySwapDestinationReservations,
    ColdkeySwapDisputes, ColdkeySwapReservedDestination, ColdkeySwapV2PolicySnapshots, Error,
    FirstEmissionBlockNumber, IdentitiesV2, IsNetworkMember, MechanismCountCurrent,
    PendingBasketDeposits, PendingValidatorEmission, RootClaimableThreshold, SubnetAlphaOut,
    SubnetEpochIndex, SubnetLimit, SubnetMechanism, SubnetOwnerHotkey, SubtokenEnabled,
    TotalNetworks, WeightCommits, Weights, subnets::mechanism::GLOBAL_MAX_SUBNET_COUNT,
};
use alloc::collections::BTreeMap;
use frame_support::{
    assert_noop, assert_ok,
    dispatch::{DispatchClass, GetDispatchInfo},
    traits::ExtendedDispatchable,
};
use pallet_subtensor_proxy::{Announcements, Call as ProxyCall, Proxies};
use sp_core::U256;
use sp_runtime::traits::Hash;
use sp_std::collections::btree_set::BTreeSet;
use substrate_fixed::types::{I96F32, U64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, MechId, NetUid, ProxyType, TaoBalance, Token};

// Legacy SDKs must not compose an immediate self-swap from the former Root call's named fields.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
#[allow(clippy::expect_used, clippy::panic)]
fn coldkey_swap_metadata_requires_a_distinct_destination_field() {
    use scale_info::{TypeDef, TypeInfo};

    let metadata = crate::Call::<Test>::type_info();
    let TypeDef::Variant(calls) = metadata.type_def else {
        panic!("pallet calls must be variants");
    };
    let swap = calls
        .variants
        .iter()
        .find(|call| call.name == "swap_coldkey")
        .expect("the immediate coldkey swap must be exposed");
    assert_eq!(
        swap.fields
            .iter()
            .map(|field| field.name)
            .collect::<Vec<_>>(),
        [Some("destination_coldkey")]
    );
}

// Owners must be able to rotate an active lock while refusing locked payments.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn coldkey_swap_moves_active_lock_without_payment_consent() {
    for source_rejects_payments in [true, false] {
        new_test_ext(1).execute_with(|| {
            let source = U256::from(4_201);
            let destination = U256::from(4_202);
            let hotkey = U256::from(4_203);
            let netuid = add_dynamic_network(&hotkey, &source);
            let locked = AlphaBalance::from(2_000_000_u64);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &source, netuid, locked,
            );
            assert_ok!(SubtensorModule::do_lock_stake(
                &source, netuid, &hotkey, locked
            ));
            assert_ok!(SubtensorModule::set_reject_locked_alpha(
                RuntimeOrigin::signed(source),
                source_rejects_payments,
            ));
            IdentitiesV2::<Test>::insert(destination, ChainIdentityV2::default());
            assert!(SubtensorModule::account_rejects_locked_alpha(&destination));

            add_balance_to_coldkey_account(
                &source,
                ExistentialDeposit::get() + SubtensorModule::get_key_swap_cost(),
            );
            assert_ok!(SubtensorModule::swap_coldkey(
                RuntimeOrigin::signed(source),
                destination,
            ));
            assert_eq!(
                SubtensorModule::get_current_locked(&source, netuid),
                AlphaBalance::ZERO
            );
            assert_eq!(
                SubtensorModule::get_current_locked(&destination, netuid),
                locked
            );
            assert!(SubtensorModule::account_rejects_locked_alpha(&destination));
        });
    }
}

// A paid, pre-upgrade V2 swap must remain executable with the active lock it accepted.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn paid_v491_v2_coldkey_swap_can_move_its_existing_lock() {
    new_test_ext(1).execute_with(|| {
        let source = U256::from(4_201);
        let destination = U256::from(4_202);
        let hotkey = U256::from(4_203);
        let netuid = add_dynamic_network(&hotkey, &source);
        let locked = AlphaBalance::from(2_000_000_u64);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey, &source, netuid, locked,
        );
        assert_ok!(SubtensorModule::do_lock_stake(
            &source, netuid, &hotkey, locked
        ));
        let ed = ExistentialDeposit::get();
        add_balance_to_coldkey_account(&source, ed);
        add_balance_to_coldkey_account(&destination, ed);
        assert!(SubtensorModule::account_rejects_locked_alpha(&destination));

        // Restore the commitment and reservation that v491 stored after charging the fee.
        let when = System::block_number();
        let hash = <Test as frame_system::Config>::Hashing::hash_of(&(
            b"coldkey-swap-v2-policy",
            &destination,
            false,
        ));
        ColdkeySwapAnnouncements::<Test>::insert(source, (when, hash));
        ColdkeySwapV2PolicySnapshots::<Test>::insert(source, false);
        ColdkeySwapDestinationReservations::<Test>::insert(destination, source);
        ColdkeySwapReservedDestination::<Test>::insert(source, destination);

        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(source),
            destination,
        ));
        assert_eq!(
            SubtensorModule::get_current_locked(&destination, netuid),
            locked
        );
        assert!(!ColdkeySwapAnnouncements::<Test>::contains_key(source));
    });
}

// Already-paid v491 swaps must move their locks into destinations eligible under v491.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn paid_v491_v2_coldkey_swap_preserves_legacy_lock_admission_and_live_lock_terms() {
    for opts_into_locked_alpha in [false, true] {
        new_test_ext(1).execute_with(|| {
            let source = U256::from(4_201);
            let destination = U256::from(4_202);
            let hotkey = U256::from(4_203);
            let netuid = add_dynamic_network(&hotkey, &source);
            let locked = AlphaBalance::from(2_000_000_u64);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &source, netuid, locked,
            );
            assert_ok!(SubtensorModule::set_perpetual_lock(
                RuntimeOrigin::signed(source),
                netuid,
                true,
            ));
            assert_ok!(SubtensorModule::do_lock_stake(
                &source, netuid, &hotkey, locked
            ));

            if opts_into_locked_alpha {
                assert_ok!(SubtensorModule::set_reject_locked_alpha(
                    RuntimeOrigin::signed(destination),
                    false,
                ));
            } else {
                IdentitiesV2::<Test>::insert(destination, ChainIdentityV2::default());
            }
            let when = System::block_number();
            let hash = <Test as frame_system::Config>::Hashing::hash_of(&(
                b"coldkey-swap-v2-policy",
                &destination,
                false,
            ));
            ColdkeySwapAnnouncements::<Test>::insert(source, (when, hash));
            ColdkeySwapV2PolicySnapshots::<Test>::insert(source, false);
            ColdkeySwapDestinationReservations::<Test>::insert(destination, source);
            ColdkeySwapReservedDestination::<Test>::insert(source, destination);
            let ed = ExistentialDeposit::get();
            add_balance_to_coldkey_account(&source, ed);
            add_balance_to_coldkey_account(&destination, ed);

            assert_ok!(SubtensorModule::swap_coldkey_announced(
                RuntimeOrigin::signed(source),
                destination,
            ));
            assert_eq!(
                SubtensorModule::get_current_locked(&destination, netuid),
                locked
            );
            assert_eq!(
                SubtensorModule::is_perpetual_lock(&destination, netuid),
                opts_into_locked_alpha
            );
            assert_eq!(
                SubtensorModule::account_rejects_locked_alpha(&destination),
                !opts_into_locked_alpha
            );
        });
    }
}

// A paid v491 V2 swap to a previously blank destination keeps v491 lock admission.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn paid_v491_v2_coldkey_swap_to_previously_blank_destination_moves_the_lock() {
    new_test_ext(1).execute_with(|| {
        let source = U256::from(4_201);
        let destination = U256::from(4_202);
        let hotkey = U256::from(4_203);
        let netuid = add_dynamic_network(&hotkey, &source);
        let locked = AlphaBalance::from(2_000_000_u64);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey, &source, netuid, locked,
        );
        assert_ok!(SubtensorModule::do_lock_stake(
            &source, netuid, &hotkey, locked
        ));
        add_balance_to_coldkey_account(&source, ExistentialDeposit::get());

        let when = System::block_number();
        let hash = <Test as frame_system::Config>::Hashing::hash_of(&(
            b"coldkey-swap-v2-policy",
            &destination,
            true,
        ));
        ColdkeySwapAnnouncements::<Test>::insert(source, (when, hash));
        ColdkeySwapV2PolicySnapshots::<Test>::insert(source, true);
        ColdkeySwapDestinationReservations::<Test>::insert(destination, source);
        ColdkeySwapReservedDestination::<Test>::insert(source, destination);
        let identity = ChainIdentityV2 {
            name: b"Destination".to_vec(),
            ..Default::default()
        };
        IdentitiesV2::<Test>::insert(destination, identity.clone());

        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(source),
            destination,
        ));
        assert_eq!(
            SubtensorModule::get_current_locked(&destination, netuid),
            locked
        );
        assert_eq!(IdentitiesV2::<Test>::get(destination), Some(identity));
        assert!(!SubtensorModule::same_coldkey_lineage(
            &source,
            &destination
        ));
    });
}

// A paid v491 hash announcement must still move eligible locks after upgrade.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
#[allow(clippy::expect_used)]
fn paid_v491_hash_coldkey_swap_keeps_its_original_lock_admission() {
    for pre_upgrade in [true, false] {
        new_test_ext(1).execute_with(|| {
            let source = U256::from(4_201);
            let destination = U256::from(4_202);
            let hotkey = U256::from(4_203);
            let netuid = add_dynamic_network(&hotkey, &source);
            let locked = AlphaBalance::from(2_000_000_u64);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &source, netuid, locked,
            );
            assert_ok!(SubtensorModule::do_lock_stake(
                &source, netuid, &hotkey, locked
            ));
            let identity = ChainIdentityV2 {
                name: b"Destination".to_vec(),
                ..Default::default()
            };
            IdentitiesV2::<Test>::insert(destination, identity.clone());

            let hash = <Test as frame_system::Config>::Hashing::hash_of(&destination);
            let ed = ExistentialDeposit::get();
            if pre_upgrade {
                add_balance_to_coldkey_account(&source, ed);
                ColdkeySwapAnnouncements::<Test>::insert(source, (System::block_number(), hash));
            } else {
                add_balance_to_coldkey_account(&source, ed);
                ColdkeySwapAnnouncements::<Test>::insert(
                    source,
                    (
                        System::block_number() + ColdkeySwapAnnouncementDelay::<Test>::get(),
                        hash,
                    ),
                );
            }
            let (when, _) = ColdkeySwapAnnouncements::<Test>::get(source).expect("announced");
            System::set_block_number(when);
            let locked_at_execution = SubtensorModule::get_current_locked(&source, netuid);
            assert!(locked_at_execution > AlphaBalance::ZERO);
            assert_ok!(SubtensorModule::swap_coldkey_announced(
                RuntimeOrigin::signed(source),
                destination,
            ));
            assert_eq!(
                SubtensorModule::get_current_locked(&destination, netuid),
                locked_at_execution
            );
            assert_eq!(
                SubtensorModule::get_current_locked(&source, netuid),
                AlphaBalance::ZERO
            );
            assert!(SubtensorModule::account_rejects_locked_alpha(&destination));
            assert_eq!(IdentitiesV2::<Test>::get(destination), Some(identity));
        });
    }
}

// PROTECTED_REGRESSION: a full hotkey swap must not block the destination hotkey from registering on unrelated subnets; changes require explicit human approval.
#[test]
fn full_hotkey_swap_preserves_registration_on_unrelated_subnets() {
    new_test_ext(1).execute_with(|| {
        let old_hotkey = U256::from(4_201);
        let new_hotkey = U256::from(4_202);
        let coldkey = U256::from(4_203);
        let member_netuid = NetUid::from(21);
        let unrelated_netuid = NetUid::from(22);

        add_network(member_netuid, 1, 0);
        add_network(unrelated_netuid, 1, 0);
        register_ok_neuron(member_netuid, old_hotkey, coldkey, 0);

        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &old_hotkey,
            &new_hotkey,
            &coldkey,
            &mut frame_support::weights::Weight::zero(),
            false,
        ));

        assert!(IsNetworkMember::<Test>::get(new_hotkey, member_netuid));
        assert!(!IsNetworkMember::<Test>::contains_key(
            new_hotkey,
            unrelated_netuid
        ));

        register_ok_neuron(unrelated_netuid, new_hotkey, coldkey, 0);
        assert!(IsNetworkMember::<Test>::get(new_hotkey, unrelated_netuid));
    });
}

// PROTECTED_REGRESSION: a historical false membership row must not block a subnet-scoped
// hotkey swap; changes require explicit human approval.
#[test]
fn false_membership_row_does_not_block_subnet_hotkey_swap() {
    new_test_ext(1).execute_with(|| {
        let old_hotkey = U256::from(4_211);
        let new_hotkey = U256::from(4_212);
        let coldkey = U256::from(4_213);
        let netuid = NetUid::from(23);

        add_network(netuid, 1, 0);
        register_ok_neuron(netuid, old_hotkey, coldkey, 0);
        add_balance_to_coldkey_account(&coldkey, 1_000_000_000_000_u64.into());
        IsNetworkMember::<Test>::insert(new_hotkey, netuid, false);

        assert!(!SubtensorModule::is_hotkey_registered_on_specific_network(
            &new_hotkey,
            netuid
        ));
        assert_ok!(SubtensorModule::do_swap_hotkey(
            RuntimeOrigin::signed(coldkey),
            &old_hotkey,
            &new_hotkey,
            Some(netuid),
            false,
        ));
        assert!(IsNetworkMember::<Test>::get(new_hotkey, netuid));
    });
}

// PROTECTED_REGRESSION: a tiny volatile holding must not strand earned root dividends; changes require explicit human approval.
#[test]
fn small_out_of_band_holding_allows_dividend_settlement_and_actual_claim() {
    new_test_ext(1).execute_with(|| {
        let hotkey = U256::from(4_301);
        let coldkey = U256::from(4_302);
        let owner = U256::from(4_303);
        let held = add_dynamic_network(&U256::from(4_304), &owner);
        let origin = add_dynamic_network(&U256::from(4_305), &owner);
        for netuid in [held, origin] {
            remove_owner_registration_stake(netuid);
            fund_pool(netuid);
        }
        SubtensorModule::set_tao_weight(u64::MAX);
        super::claim_root::zero_claim_threshold();
        fund_with_claimable_dividends(hotkey, coldkey, 0, &[held], &[]);
        // This position is 0.1% of the cash-backed fund. A 10% spot move
        // breaches the old per-pool gate but shifts the fund by only ~0.01%.
        crate::SubnetTAO::<Test>::mutate(held, |tao| {
            *tao = tao.saturating_add(tao.saturating_div(10u64.into()));
        });
        let credit = 1_000_000_000u64;
        SubnetAlphaOut::<Test>::mutate(origin, |alpha| {
            *alpha = alpha.saturating_add(credit.into());
        });
        SubtensorModule::enqueue_basket_deposit(&hotkey, origin, credit.into());
        let (_, _, completed) = SubtensorModule::flush_basket_deposits_for_hotkey(&hotkey);
        assert!(completed);
        assert!(!PendingBasketDeposits::<Test>::contains_key(hotkey, origin));
        assert!(BasketRate::<Test>::get(hotkey) > I96F32::from_num(1));
        assert_ok!(SubtensorModule::claim_root(
            RuntimeOrigin::signed(coldkey),
            BTreeSet::new(),
        ));
        let paid_root = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            NetUid::ROOT,
        )
        .to_u64();
        // Existing cash alone is insufficient: this asserts the earned dividend
        // actually became claimable root stake, not just an empty successful call.
        assert!(paid_root > ROOT_STAKE + FUND_CASH + credit / 2);
    });
}

// PROTECTED_REGRESSION: PR #3319 must not extinguish an exited claimant's alpha rights at a depressed origin price; changes require explicit human approval.
#[test]
fn deferred_origin_cannot_use_another_claimant_groups_price_budget() {
    new_test_ext(1).execute_with(|| {
        let hot = U256::from(4_401);
        let alice = U256::from(4_402);
        let bob = U256::from(4_403);
        let owner = U256::from(4_404);
        let depressed = add_dynamic_network(&U256::from(4_405), &owner);
        let healthy = add_dynamic_network(&U256::from(4_406), &owner);
        for netuid in [depressed, healthy] {
            remove_owner_registration_stake(netuid);
            fund_pool(netuid);
        }
        register_on_root(&hot, 0);
        SubtensorModule::set_tao_weight(u64::MAX);
        super::claim_root::zero_claim_threshold();
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hot,
            &alice,
            NetUid::ROOT,
            ROOT_STAKE.into(),
        );

        let alice_alpha = 100_000_000u64;
        SubnetAlphaOut::<Test>::mutate(depressed, |alpha| {
            *alpha = alpha.saturating_add(alice_alpha.into());
        });
        SubtensorModule::enqueue_root_dividend(&hot, depressed, alice_alpha.into());
        let original_tao = crate::SubnetTAO::<Test>::get(depressed);
        crate::SubnetTAO::<Test>::insert(depressed, original_tao.saturating_div(100u64.into()));
        let (_, _, ready) = SubtensorModule::flush_basket_deposits_for_hotkey(&hot);
        assert!(ready);
        assert!(crate::DeferredBasketRates::<Test>::contains_key(
            hot, depressed
        ));

        // Alice fully exits before Bob joins. Their dividend rights must not mix.
        let removed = SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            &hot,
            &alice,
            NetUid::ROOT,
            ROOT_STAKE.into(),
        );
        assert_ok!(
            SubtensorModule::remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                &hot, &alice, removed,
            )
        );
        SubtensorModule::maybe_remove_staking_hotkey(&hot, &alice);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hot,
            &bob,
            NetUid::ROOT,
            ROOT_STAKE.into(),
        );
        assert_ok!(
            SubtensorModule::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                &hot, &bob, ROOT_STAKE,
            )
        );
        let bob_alpha = 10_000_000_000u64;
        SubnetAlphaOut::<Test>::mutate(healthy, |alpha| {
            *alpha = alpha.saturating_add(bob_alpha.into());
        });
        SubtensorModule::enqueue_root_dividend(&hot, healthy, bob_alpha.into());
        let escrow = SubtensorModule::get_beta_escrow_account_id();
        assert_eq!(SubtensorModule::get_basket_holdings(&hot).len(), 0);

        // The bad origin is down 99%, but contributes under 1% batch error.
        // Bob's healthy dividend can settle without closing Alice's alpha rights.
        SubtensorModule::settle_basket_deposits_for_test(&hot);
        assert_eq!(
            PendingBasketDeposits::<Test>::get(hot, depressed),
            alice_alpha.into()
        );
        assert!(crate::DeferredBasketRates::<Test>::contains_key(
            hot, depressed
        ));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hot, &escrow, depressed),
            AlphaBalance::ZERO,
        );
        assert!(!PendingBasketDeposits::<Test>::contains_key(hot, healthy));
        assert!(SubtensorModule::get_basket_owed_shares(&hot, &bob) > bob_alpha * 98 / 100);
        assert_eq!(SubtensorModule::get_basket_owed_shares(&hot, &alice), 0);

        // The price recovers. Alice must receive her original dividend's value,
        // not the ~1% share allocation permanently fixed at the depressed price.
        crate::SubnetTAO::<Test>::insert(depressed, original_tao);
        assert_ok!(SubtensorModule::claim_root(
            RuntimeOrigin::signed(alice),
            BTreeSet::new()
        ));
        let paid =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hot, &alice, NetUid::ROOT)
                .to_u64();
        assert!(
            paid >= alice_alpha * 99 / 100,
            "Alice recovered only {paid}"
        );
        assert!(!PendingBasketDeposits::<Test>::contains_key(hot, depressed));
        assert!(!crate::DeferredBasketRates::<Test>::contains_key(
            hot, depressed
        ));
        assert_ok!(SubtensorModule::claim_root(
            RuntimeOrigin::signed(alice),
            BTreeSet::new()
        ));
        assert_eq!(SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hot, &alice, NetUid::ROOT,
        ).to_u64(), paid);
    });
}

// PROTECTED_REGRESSION: PR #3319 must retain deferred alpha rights when positive holding quotes round to the same value; changes require explicit human approval.
#[test]
fn deferred_zero_marginal_credit_survives_until_actual_claim() {
    // Integer rounding and a price-limit-clamped quote both have this failure
    // mode. The latter can strand a large credit rather than just atomic dust.
    for (held, alice_alpha, depressed_tao) in [
        (1_500_000_000_000u64, 10_000_000_000u64, 4_000_000u64),
        (1_500_000_000u64, 10_000u64, 10_000_000u64),
    ] {
        new_test_ext(1).execute_with(|| {
            let hot = U256::from(4_501);
            let alice = U256::from(4_502);
            let bob = U256::from(4_503);
            let owner = U256::from(4_504);
            let depressed = add_dynamic_network(&U256::from(4_505), &owner);
            let healthy = add_dynamic_network(&U256::from(4_506), &owner);
            for netuid in [depressed, healthy] {
                remove_owner_registration_stake(netuid);
                fund_pool(netuid);
            }
            register_on_root(&hot, 0);
            SubtensorModule::set_tao_weight(u64::MAX);
            super::claim_root::zero_claim_threshold();
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &alice,
                NetUid::ROOT,
                ROOT_STAKE.into(),
            );
            let escrow = SubtensorModule::get_beta_escrow_account_id();
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &escrow,
                depressed,
                held.into(),
            );
            let original_tao = crate::SubnetTAO::<Test>::get(depressed);
            crate::SubnetTAO::<Test>::insert(depressed, original_tao.saturating_div(2u64.into()));
            SubnetAlphaOut::<Test>::mutate(depressed, |alpha| {
                *alpha = alpha.saturating_add(alice_alpha.into());
            });
            SubtensorModule::enqueue_root_dividend(&hot, depressed, alice_alpha.into());
            let (_, _, ready) = SubtensorModule::flush_basket_deposits_for_hotkey(&hot);
            assert!(ready);
            assert!(crate::DeferredBasketRates::<Test>::contains_key(
                hot, depressed
            ));

            let removed = SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &alice,
                NetUid::ROOT,
                ROOT_STAKE.into(),
            );
            assert_ok!(
                SubtensorModule::remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                    &hot, &alice, removed,
                )
            );
            SubtensorModule::maybe_remove_staking_hotkey(&hot, &alice);
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &bob,
                NetUid::ROOT,
                ROOT_STAKE.into(),
            );
            assert_ok!(
                SubtensorModule::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                    &hot, &bob, ROOT_STAKE,
                )
            );

            // Bob owns the existing basket. Cash keeps the held-price impact below
            // 0.1% even after a further price drop; Alice owns only her deferred alpha.
            let cash = 1_000_000_000_000_000u64;
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &escrow,
                NetUid::ROOT,
                cash.into(),
            );
            let Some(root_account) = SubtensorModule::get_subnet_account_id(NetUid::ROOT) else {
                panic!("root subnet must have a funding account");
            };
            add_balance_to_coldkey_account(&root_account, cash.into());
            BasketShares::<Test>::insert(hot, cash);
            BasketRate::<Test>::insert(hot, I96F32::from_num(1_000_000));
            crate::SubnetTAO::<Test>::insert(
                depressed,
                subtensor_runtime_common::TaoBalance::from(depressed_tao),
            );
            let before = SubtensorModule::try_realizable_tao_for_alpha(depressed, held);
            let after =
                SubtensorModule::try_realizable_tao_for_alpha(depressed, held + alice_alpha);
            assert!(matches!(before, Ok(Some(value)) if value > 0));
            assert_eq!(
                before, after,
                "nonterminal marginal quote must round to zero"
            );

            let bob_payout_before = SubtensorModule::get_basket_payout_tao(&hot, &bob);
            let bob_alpha = 1_000_000_000u64;
            SubnetAlphaOut::<Test>::mutate(healthy, |alpha| {
                *alpha = alpha.saturating_add(bob_alpha.into());
            });
            SubtensorModule::enqueue_root_dividend(&hot, healthy, bob_alpha.into());
            SubtensorModule::settle_basket_deposits_for_test(&hot);
            assert_eq!(
                PendingBasketDeposits::<Test>::get(hot, depressed),
                alice_alpha.into()
            );
            assert!(crate::DeferredBasketRates::<Test>::contains_key(
                hot, depressed
            ));
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &hot, &escrow, depressed,
                )
                .to_u64(),
                held
            );
            assert!(!PendingBasketDeposits::<Test>::contains_key(hot, healthy));
            assert!(
                SubtensorModule::get_basket_payout_tao(&hot, &bob)
                    > bob_payout_before + bob_alpha * 98 / 100
            );
            assert_eq!(SubtensorModule::get_basket_owed_shares(&hot, &alice), 0);

            // Recovery must turn the preserved alpha into a real payout to Alice.
            crate::SubnetTAO::<Test>::insert(depressed, original_tao);
            let restored_value =
                SubtensorModule::realizable_tao_for_alpha(depressed, held + alice_alpha)
                    - SubtensorModule::realizable_tao_for_alpha(depressed, held);
            assert!(restored_value > 0);
            assert_ok!(SubtensorModule::claim_root(
                RuntimeOrigin::signed(alice),
                BTreeSet::new()
            ));
            let paid = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hot,
                &alice,
                NetUid::ROOT,
            )
            .to_u64();
            assert!(
                paid >= restored_value * 99 / 100,
                "Alice recovered only {paid} of {restored_value}"
            );
            assert!(!PendingBasketDeposits::<Test>::contains_key(hot, depressed));
            assert!(!crate::DeferredBasketRates::<Test>::contains_key(
                hot, depressed
            ));
            assert_ok!(SubtensorModule::claim_root(
                RuntimeOrigin::signed(alice),
                BTreeSet::new()
            ));
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &hot,
                    &alice,
                    NetUid::ROOT,
                )
                .to_u64(),
                paid
            );
        });
    }
}

const ROOT_STAKE: u64 = 1_000_000_000;
const FUND_CASH: u64 = 1_000_000_000;
const PENDING_DUST: u64 = 1_000;

fn priced_subnets() -> Vec<NetUid> {
    // Match the reported production threshold instead of disabling claim checks.
    RootClaimableThreshold::<Test>::insert(NetUid::ROOT, I96F32::from_num(500_000));
    SubtensorModule::set_tao_weight(u64::MAX);
    (1..=SubnetLimit::<Test>::get())
        .map(|index| {
            // Install live, priced subnets directly: repeated registration's
            // escalating lock cost is unrelated to claim admission.
            let netuid = NetUid::from(index);
            SubtensorModule::init_new_network(netuid, 360);
            SubtokenEnabled::<Test>::insert(netuid, true);
            FirstEmissionBlockNumber::<Test>::insert(netuid, 0);
            SubnetMechanism::<Test>::insert(netuid, 1);
            BurnIncreaseMult::<Test>::insert(netuid, U64F64::from_num(1));
            fund_pool(netuid);
            netuid
        })
        .collect()
}

fn fund_with_claimable_dividends(
    hotkey: U256,
    coldkey: U256,
    uid: u16,
    holdings: &[NetUid],
    pending: &[NetUid],
) {
    register_on_root(&hotkey, uid);
    mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey,
        &coldkey,
        NetUid::ROOT,
        ROOT_STAKE.into(),
    );
    let escrow = SubtensorModule::get_beta_escrow_account_id();
    for netuid in holdings {
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &escrow,
            *netuid,
            1_000_000u64.into(),
        );
    }
    mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey,
        &escrow,
        NetUid::ROOT,
        FUND_CASH.into(),
    );
    // The sole root staker owns all existing fund shares. Claims must redeem
    // actual funded holdings, not merely pass admission with no entitlement.
    BasketShares::<Test>::insert(hotkey, ROOT_STAKE);
    BasketRate::<Test>::insert(hotkey, I96F32::from_num(1));
    assert_eq!(
        SubtensorModule::get_basket_owed_shares(&hotkey, &coldkey),
        ROOT_STAKE
    );
    for netuid in pending {
        SubnetAlphaOut::<Test>::mutate(netuid, |alpha| {
            *alpha = alpha.saturating_add(PENDING_DUST.into());
        });
        SubtensorModule::enqueue_basket_deposit(&hotkey, *netuid, PENDING_DUST.into());
    }
}

fn assert_dust_queue_unchanged(hotkey: U256, subnets: &[NetUid]) {
    assert_eq!(
        PendingBasketDeposits::<Test>::iter_prefix(hotkey).count(),
        subnets.len()
    );
    for netuid in subnets {
        assert_eq!(
            PendingBasketDeposits::<Test>::get(hotkey, netuid),
            AlphaBalance::from(PENDING_DUST)
        );
    }
}

/// F-0033: a full 129-position fund must remain redeemable while all 128 subnet
/// credits are below threshold, including after a drain that leaves them queued.
// PROTECTED_REGRESSION: F-0033 full-basket claims must pay while dividend dust remains queued; changes require explicit human approval.
#[test]
fn f0033_full_root_basket_pays_dividends_with_a_full_dust_queue() {
    new_test_ext(1).execute_with(|| {
        let subnets = priced_subnets();
        assert_eq!(subnets.len(), 128);
        let (hotkey, coldkey) = (U256::from(4_201), U256::from(4_202));
        fund_with_claimable_dividends(hotkey, coldkey, 0, &subnets, &subnets);
        assert_eq!(SubtensorModule::get_basket_holdings(&hotkey).len(), 129);

        let (_, _, completed) = SubtensorModule::flush_basket_deposits_for_hotkey(&hotkey);
        assert!(completed);
        assert_dust_queue_unchanged(hotkey, &subnets);

        assert_ok!(SubtensorModule::claim_root_with_hotkey(
            RuntimeOrigin::signed(coldkey),
            hotkey
        ));
        let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            NetUid::ROOT,
        )
        .to_u64();
        assert!(stake >= ROOT_STAKE.saturating_add(FUND_CASH));
        assert_eq!(BasketShares::<Test>::get(hotkey), 0);
        assert_dust_queue_unchanged(hotkey, &subnets);
    });
}

/// F-0033: two 127-position funds exactly fill the coldkey's 256-unit holdings
/// budget. Their persistent dividend queues must use the separate pending axis.
// PROTECTED_REGRESSION: F-0033 coldkey-wide claims must pay both funds with pending dust; changes require explicit human approval.
#[test]
fn f0033_coldkey_wide_claim_pays_both_large_funds_with_pending_dust() {
    new_test_ext(1).execute_with(|| {
        let subnets = priced_subnets();
        let coldkey = U256::from(4_212);
        let hotkeys = [U256::from(4_211), U256::from(4_213)];
        let holdings: Vec<_> = subnets.iter().copied().take(126).collect();
        for (uid, hotkey) in [0_u16, 1_u16].into_iter().zip(hotkeys) {
            fund_with_claimable_dividends(hotkey, coldkey, uid, &holdings, &subnets);
            assert_eq!(SubtensorModule::get_basket_holdings(&hotkey).len(), 127);
        }

        assert_ok!(SubtensorModule::claim_root(
            RuntimeOrigin::signed(coldkey),
            BTreeSet::new()
        ));
        for hotkey in hotkeys {
            let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &coldkey,
                NetUid::ROOT,
            )
            .to_u64();
            assert!(stake >= ROOT_STAKE.saturating_add(FUND_CASH));
            assert_eq!(BasketShares::<Test>::get(hotkey), 0);
            assert_dust_queue_unchanged(hotkey, &subnets);
        }
    });
}

// PROTECTED_REGRESSION: oversized pending baskets must make bounded progress and cannot permanently freeze root principal; changes require explicit human approval.
#[test]
fn oversized_pending_basket_recovers_root_stake_without_a_larger_transaction_weight() {
    new_test_ext(1).execute_with(|| {
        let row_count = crate::MAX_ROOT_CLAIM_WORK.saturating_add(44);
        SubnetLimit::<Test>::put(row_count as u16);
        let subnets = priced_subnets();
        assert_eq!(subnets.len(), row_count as usize);

        let hotkey = U256::from(4_301);
        let incumbent = U256::from(4_302);
        let newcomer = U256::from(4_303);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &incumbent, &hotkey
        ));
        register_on_root(&hotkey, 0);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &incumbent,
            NetUid::ROOT,
            ROOT_STAKE.into(),
        );
        for netuid in &subnets {
            SubnetAlphaOut::<Test>::mutate(netuid, |alpha| {
                *alpha = alpha.saturating_add(1_000_000u64.into())
            });
            SubtensorModule::enqueue_basket_deposit(
                &hotkey,
                *netuid,
                AlphaBalance::from(1_000_000u64),
            );
        }
        RootClaimableThreshold::<Test>::insert(NetUid::ROOT, I96F32::from_num(0));
        SubtokenEnabled::<Test>::insert(NetUid::ROOT, true);
        crate::SubnetAlphaIn::<Test>::insert(NetUid::ROOT, AlphaBalance::from(10_000_000_000u64));
        add_balance_to_coldkey_account(&newcomer, 2_000_000_000u64.into());

        let shares_before = BasketShares::<Test>::get(hotkey);
        let first = SubtensorModule::add_stake(
            RuntimeOrigin::signed(newcomer),
            hotkey,
            NetUid::ROOT,
            1_000_000_000u64.into(),
        );
        assert_eq!(
            first,
            Err(crate::Error::<Test>::BasketDepositPending.into())
        );
        assert_eq!(
            PendingBasketDeposits::<Test>::iter_prefix(hotkey).count(),
            row_count as usize,
            "a failed dispatch is transactional and must not partially settle dividends"
        );

        SubtensorModule::flush_pending_basket_deposits_block();
        assert_eq!(
            PendingBasketDeposits::<Test>::iter_prefix(hotkey).count(),
            44,
            "the free block drain must commit one bounded recovery chunk"
        );
        SubtensorModule::flush_pending_basket_deposits_block();
        assert_eq!(
            PendingBasketDeposits::<Test>::iter_prefix(hotkey).count(),
            0
        );
        assert!(BasketShares::<Test>::get(hotkey) > shares_before);

        let stake_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &newcomer,
            NetUid::ROOT,
        );
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(newcomer),
            hotkey,
            NetUid::ROOT,
            1_000_000_000u64.into(),
        ));
        let stake_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &newcomer,
            NetUid::ROOT,
        );
        let added = stake_after.saturating_sub(stake_before);
        assert!(
            added.to_u64() > 0,
            "the recovered add_stake must move principal"
        );

        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(newcomer),
            hotkey,
            NetUid::ROOT,
            added,
        ));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &newcomer,
                NetUid::ROOT,
            ),
            stake_before
        );
    });
}

// PROTECTED_REGRESSION: lease dust must not block termination or strand the synthetic account's stake; changes require explicit human approval.
#[test]
fn lease_termination_hands_over_dust_below_the_transfer_minimum() {
    use super::leasing::{setup_crowdloan, setup_leased_network};
    use crate::{
        Error, Lock, OwnerCutAutoLockEnabled, SubnetLeases, SubnetOwner, SubnetOwnerHotkey,
        SubnetUidToLeaseId,
    };
    use frame_support::{assert_noop, storage::with_storage_layer, traits::Get};
    use sp_runtime::Percent;

    for locked in [false, true] {
        for pool_tao in [1u64, 1_000_000_000] {
            new_test_ext(1).execute_with(|| {
                let beneficiary = U256::from(1);
                setup_crowdloan(
                    0,
                    10_000_000_000,
                    1_000_000_000_000,
                    beneficiary,
                    &[(U256::from(2), 990_000_000_000)],
                );
                let end_block = 500;
                let (lease_id, lease) = setup_leased_network(
                    beneficiary,
                    Percent::from_percent(30),
                    Some(end_block),
                    None,
                );
                run_to_block(end_block + 1);
                remove_owner_registration_stake(lease.netuid);
                setup_reserves(lease.netuid, pool_tao.into(), 1_000_000_000u64.into());
                let dust = AlphaBalance::from(1_000u64);
                assert!(dust.to_u64() < crate::DefaultMinTransfer::<Test>::get().to_u64());
                SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                    &lease.hotkey,
                    &lease.coldkey,
                    lease.netuid,
                    dust,
                );
                let destination = U256::from(100_003);
                assert_ok!(SubtensorModule::create_account_if_non_existent(
                    &beneficiary,
                    &destination
                ));
                // Ordinary transfers retain their minimum, even when the protocol handover is exempt.
                assert_noop!(
                    with_storage_layer(|| SubtensorModule::transfer_stake_within_subnet(
                        &lease.coldkey,
                        &lease.hotkey,
                        &beneficiary,
                        &destination,
                        lease.netuid,
                        dust,
                    )),
                    Error::<Test>::AmountTooLow
                );
                if locked {
                    OwnerCutAutoLockEnabled::<Test>::insert(lease.netuid, true);
                    SubtensorModule::auto_lock_owner_cut(lease.netuid, dust);
                    assert!(Lock::<Test>::contains_key((
                        lease.coldkey,
                        lease.netuid,
                        lease.hotkey
                    )));
                }
                assert_ok!(SubtensorModule::terminate_lease(
                    RuntimeOrigin::signed(beneficiary),
                    lease_id,
                    destination,
                ));
                assert_eq!(SubnetOwner::<Test>::get(lease.netuid), beneficiary);
                assert_eq!(SubnetOwnerHotkey::<Test>::get(lease.netuid), destination);
                assert_eq!(
                    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                        &lease.hotkey,
                        &lease.coldkey,
                        lease.netuid,
                    ),
                    AlphaBalance::ZERO,
                );
                assert_eq!(
                    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                        &destination,
                        &beneficiary,
                        lease.netuid,
                    ),
                    dust,
                );
                assert!(!Lock::<Test>::contains_key((
                    lease.coldkey,
                    lease.netuid,
                    lease.hotkey
                )));
                if locked {
                    let Some(lock) = Lock::<Test>::get((beneficiary, lease.netuid, destination))
                    else {
                        panic!("the dust lock must follow the handed-over stake");
                    };
                    assert_eq!(lock.locked_mass, dust);
                }
                assert!(!SubnetLeases::<Test>::contains_key(lease_id));
                assert!(!SubnetUidToLeaseId::<Test>::contains_key(lease.netuid));
            });
        }
    }
}

fn lease_regression_funded(
    stake: u64,
    end_block: u64,
) -> (
    u32,
    crate::subnets::leasing::SubnetLeaseOf<Test>,
    U256,
    U256,
) {
    use super::leasing::{setup_crowdloan, setup_leased_network};
    use sp_runtime::Percent;
    let beneficiary = U256::from(1);
    let contributor = U256::from(2);
    let destination = U256::from(100_003);
    setup_crowdloan(
        0,
        10_000_000_000,
        1_000_000_000_000,
        beneficiary,
        &[(contributor, 990_000_000_000)],
    );
    let (id, lease) = setup_leased_network(
        beneficiary,
        Percent::from_percent(30),
        Some(end_block),
        None,
    );
    remove_owner_registration_stake(lease.netuid);
    setup_reserves(
        lease.netuid,
        1_000_000_000_000u64.into(),
        1_000_000_000_000u64.into(),
    );
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &lease.hotkey,
        &lease.coldkey,
        lease.netuid,
        stake.into(),
    );
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        &beneficiary,
        &destination
    ));
    (id, lease, contributor, destination)
}

fn lease_regression_conviction_winner(
    lease: &crate::subnets::leasing::SubnetLeaseOf<Test>,
    now: u64,
) -> (U256, U256) {
    use crate::staking::lock::LockState;
    use crate::{DecayingHotkeyLock, Lock, NetworkRegisteredAt, SubnetOwner, SubnetOwnerHotkey};
    let coldkey = U256::from(20);
    let hotkey = U256::from(21);
    let mass = AlphaBalance::from(1_000_000_000_000u64);
    System::set_block_number(now);
    NetworkRegisteredAt::<Test>::insert(lease.netuid, 0);
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        &coldkey, &hotkey
    ));
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey,
        &coldkey,
        lease.netuid,
        mass,
    );
    let source = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
        &lease.hotkey,
        &lease.coldkey,
        lease.netuid,
    );
    SubnetAlphaOut::<Test>::insert(lease.netuid, mass.saturating_add(source));
    let state = LockState {
        locked_mass: mass,
        conviction: U64F64::from_num(mass.to_u64()),
        last_update: now,
    };
    Lock::<Test>::insert((coldkey, lease.netuid, hotkey), state.clone());
    DecayingHotkeyLock::<Test>::insert(lease.netuid, hotkey, state);
    SubtensorModule::change_subnet_owner_if_needed(lease.netuid);
    assert_eq!(SubnetOwner::<Test>::get(lease.netuid), coldkey);
    assert_eq!(SubnetOwnerHotkey::<Test>::get(lease.netuid), hotkey);
    (coldkey, hotkey)
}

// PROTECTED_REGRESSION: final accumulated lease dividends must reach their contributors instead of the beneficiary; changes require explicit human approval.
#[test]
fn lease_final_accrual_reaches_contributors_before_residual_handover() {
    use crate::{AccumulatedLeaseDividends, SubnetLeaseShares, SubnetLeases};
    for ended_hook_first in [false, true] {
        new_test_ext(1).execute_with(|| {
            let (id, lease, contributor, destination) =
                lease_regression_funded(60_000_000_000, 500);
            let cut = AlphaBalance::from(10_000_000_000u64);
            SubtensorModule::distribute_leased_network_dividends(id, cut);
            let accrued = AccumulatedLeaseDividends::<Test>::get(id);
            assert_eq!(accrued, AlphaBalance::from(3_000_000_000u64));
            let owed = AlphaBalance::from(
                SubnetLeaseShares::<Test>::get(id, contributor)
                    .saturating_mul(U64F64::from_num(accrued.to_u64()))
                    .to_num::<u64>(),
            );
            assert!(owed > AlphaBalance::from(2_900_000_000u64));
            System::set_block_number(501); // Not a scheduled distribution block.
            if ended_hook_first {
                SubtensorModule::distribute_leased_network_dividends(id, AlphaBalance::ZERO);
                assert_eq!(
                    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                        &lease.hotkey,
                        &contributor,
                        lease.netuid,
                    ),
                    owed
                );
            }
            assert_ok!(SubtensorModule::terminate_lease(
                RuntimeOrigin::signed(lease.beneficiary),
                id,
                destination,
            ));
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &lease.hotkey,
                    &contributor,
                    lease.netuid,
                ),
                owed
            );
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &destination,
                    &lease.beneficiary,
                    lease.netuid,
                ),
                AlphaBalance::from(60_000_000_000u64) - owed
            );
            SubtensorModule::distribute_leased_network_dividends(id, AlphaBalance::ZERO);
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &lease.hotkey,
                    &contributor,
                    lease.netuid,
                ),
                owed
            );
            assert!(!SubnetLeases::<Test>::contains_key(id));
        });
    }
}

// PROTECTED_REGRESSION: a sub-minimum contributor debt must not freeze the beneficiary's locked lease stake; changes require explicit human approval.
#[test]
fn lease_dust_debt_does_not_hold_back_locked_owner_stake() {
    use crate::{Lock, OwnerCutAutoLockEnabled, SubnetLeaseUnpaidDividends, SubnetLeases};
    new_test_ext(1).execute_with(|| {
        let (id, lease, contributor, destination) = lease_regression_funded(55_000_000_000, 500);
        let owner_lock = AlphaBalance::from(50_000_000_000u64);
        OwnerCutAutoLockEnabled::<Test>::insert(lease.netuid, true);
        SubtensorModule::auto_lock_owner_cut(lease.netuid, owner_lock);
        let debt = AlphaBalance::from(1_000_000u64);
        SubnetLeaseUnpaidDividends::<Test>::insert(id, contributor, debt);
        System::set_block_number(501);
        assert_ok!(SubtensorModule::terminate_lease(
            RuntimeOrigin::signed(lease.beneficiary),
            id,
            destination,
        ));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &lease.hotkey,
                &contributor,
                lease.netuid,
            ),
            debt
        );
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &destination,
                &lease.beneficiary,
                lease.netuid,
            ),
            AlphaBalance::from(55_000_000_000u64) - debt
        );
        assert!(
            Lock::<Test>::get((lease.beneficiary, lease.netuid, destination))
                .is_some_and(|lock| lock.locked_mass > AlphaBalance::from(49_000_000_000u64))
        );
        assert!(
            SubnetLeaseUnpaidDividends::<Test>::iter_prefix(id)
                .next()
                .is_none()
        );
        assert!(!SubnetLeases::<Test>::contains_key(id));
    });
}

// PROTECTED_REGRESSION: terminated lease retries must preserve a conviction winner and recover outstanding funds without removing the proxy twice; changes require explicit human approval.
#[test]
fn lease_retry_after_conviction_takeover_recovers_funds_without_reclaiming_ownership() {
    use crate::{SubnetLeaseUnpaidDividends, SubnetLeases, SubnetOwner, SubnetOwnerHotkey};
    for (use_hook, legacy_record) in [(false, false), (true, false), (false, true), (true, true)] {
        new_test_ext(1).execute_with(|| {
            let (id, lease, contributor, destination) =
                lease_regression_funded(55_000_000_000, 500);
            let debt = AlphaBalance::from(100_000_000_000u64);
            SubnetLeaseUnpaidDividends::<Test>::insert(id, contributor, debt);
            System::set_block_number(501);
            assert_ok!(SubtensorModule::terminate_lease(
                RuntimeOrigin::signed(lease.beneficiary),
                id,
                destination,
            ));
            assert!(SubnetLeases::<Test>::contains_key(id));
            if legacy_record {
                // Pre-upgrade partial terminations have no new marker, but their proxy was removed.
                crate::SubnetLeaseTerminationHotkey::<Test>::remove(id);
            }
            let (winner, winner_hotkey) =
                lease_regression_conviction_winner(&lease, crate::staking::lock::ONE_YEAR + 501);
            assert_ok!(SubtensorModule::terminate_lease(
                RuntimeOrigin::signed(lease.beneficiary),
                id,
                destination,
            ));
            assert_eq!(SubnetOwner::<Test>::get(lease.netuid), winner);
            assert_eq!(SubnetOwnerHotkey::<Test>::get(lease.netuid), winner_hotkey);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &lease.hotkey,
                &lease.coldkey,
                lease.netuid,
                debt,
            );
            if use_hook {
                SubtensorModule::distribute_leased_network_dividends(id, AlphaBalance::ZERO);
            } else {
                assert_ok!(SubtensorModule::terminate_lease(
                    RuntimeOrigin::signed(lease.beneficiary),
                    id,
                    destination,
                ));
            }
            assert_eq!(SubnetOwner::<Test>::get(lease.netuid), winner);
            assert_eq!(SubnetOwnerHotkey::<Test>::get(lease.netuid), winner_hotkey);
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &lease.hotkey,
                    &contributor,
                    lease.netuid,
                ),
                debt
            );
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &destination,
                    &lease.beneficiary,
                    lease.netuid,
                ),
                AlphaBalance::from(55_000_000_000u64)
            );
            assert!(!SubnetLeases::<Test>::contains_key(id));
        });
    }
}

// PROTECTED_REGRESSION: lease termination after a conviction takeover must not leave ghost locks or debit the winner's owner bucket; changes require explicit human approval.
#[test]
fn lease_termination_after_conviction_takeover_preserves_lock_buckets() {
    use crate::{DecayingHotkeyLock, Lock, OwnerCutAutoLockEnabled};
    new_test_ext(1).execute_with(|| {
        let end = crate::staking::lock::ONE_YEAR + 1_000;
        let (id, lease, _contributor, destination) = lease_regression_funded(55_000_000_000, end);
        System::set_block_number(crate::staking::lock::ONE_YEAR + 1);
        OwnerCutAutoLockEnabled::<Test>::insert(lease.netuid, true);
        SubtensorModule::auto_lock_owner_cut(lease.netuid, 5_000_000_000u64.into());
        let (_winner, winner_hotkey) =
            lease_regression_conviction_winner(&lease, crate::staking::lock::ONE_YEAR + 1);
        assert!(
            DecayingHotkeyLock::<Test>::get(lease.netuid, lease.hotkey)
                .is_some_and(|lock| lock.locked_mass != AlphaBalance::ZERO)
        );
        System::set_block_number(end + 1);
        assert_ok!(SubtensorModule::terminate_lease(
            RuntimeOrigin::signed(lease.beneficiary),
            id,
            destination,
        ));
        assert!(!Lock::<Test>::contains_key((
            lease.coldkey,
            lease.netuid,
            lease.hotkey
        )));
        assert!(!DecayingHotkeyLock::<Test>::contains_key(
            lease.netuid,
            lease.hotkey
        ));
        assert!(
            DecayingHotkeyLock::<Test>::get(lease.netuid, winner_hotkey)
                .is_some_and(|lock| lock.locked_mass > AlphaBalance::from(900_000_000_000u64))
        );
        let Some(beneficiary_lock) =
            Lock::<Test>::get((lease.beneficiary, lease.netuid, destination))
        else {
            panic!("the beneficiary must receive the actual retained lock");
        };
        assert_eq!(
            DecayingHotkeyLock::<Test>::get(lease.netuid, destination).map(|lock| lock.locked_mass),
            Some(beneficiary_lock.locked_mass)
        );
    });
}

// PROTECTED_REGRESSION: a coldkey swap must not prevent a delayed proxy controller from cancelling a takeover announcement; changes require explicit human approval.
#[test]
#[allow(clippy::unwrap_used)]
fn proxy_controller_can_cancel_only_its_own_announcements_during_coldkey_swap() {
    new_test_ext(1).execute_with(|| {
        let pure = U256::from(4_901);
        let controller = U256::from(4_902);
        let other_controller = U256::from(4_903);
        let attacker = U256::from(4_904);
        for account in [pure, controller, other_controller] {
            add_balance_to_coldkey_account(&account, TaoBalance::new(1_000_000_000));
        }
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(pure),
            controller,
            ProxyType::Any,
            3,
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(pure),
            other_controller,
            ProxyType::Any,
            3,
        ));

        let takeover_call = RuntimeCall::Proxy(ProxyCall::add_proxy {
            delegate: attacker,
            proxy_type: ProxyType::Any,
            delay: 0,
        });
        let first_hash = <Test as frame_system::Config>::Hashing::hash_of(&takeover_call);
        let second_hash = <Test as frame_system::Config>::Hashing::hash_of(&RuntimeCall::System(
            frame_system::Call::remark { remark: vec![2] },
        ));
        for hash in [first_hash, second_hash] {
            assert_ok!(Proxy::announce(
                RuntimeOrigin::signed(controller),
                pure,
                hash,
            ));
        }
        assert_ok!(Proxy::announce(
            RuntimeOrigin::signed(other_controller),
            pure,
            first_hash,
        ));

        ColdkeySwapAnnouncements::<Test>::insert(
            controller,
            (
                System::block_number(),
                <Test as frame_system::Config>::Hashing::hash_of(&U256::from(4_905)),
            ),
        );
        let remove = |call_hash| {
            RuntimeCall::Proxy(ProxyCall::remove_announcement {
                real: pure,
                call_hash,
            })
        };
        assert_ok!(<CheckColdkeySwap<Test> as ExtendedDispatchable<
            RuntimeCall,
        >>::dispatch_with_extension(
            RuntimeOrigin::signed(controller),
            remove(first_hash),
        ));
        assert_eq!(Announcements::<Test>::get(controller).0.len(), 1);
        assert_eq!(Announcements::<Test>::get(other_controller).0.len(), 1);

        System::set_block_number(System::block_number() + 3);
        let execute_takeover = RuntimeCall::Proxy(ProxyCall::proxy_announced {
            delegate: controller,
            real: pure,
            force_proxy_type: Some(ProxyType::Any),
            call: Box::new(takeover_call),
        });
        assert!(
            <CheckColdkeySwap<Test> as ExtendedDispatchable<RuntimeCall>>::dispatch_with_extension(
                RuntimeOrigin::signed(attacker),
                execute_takeover,
            )
            .is_err()
        );
        assert!(
            !Proxies::<Test>::get(pure)
                .0
                .iter()
                .any(|definition| definition.delegate == attacker)
        );

        // A dispute keeps every other controller action frozen, but must not freeze cancellation.
        ColdkeySwapDisputes::<Test>::insert(controller, System::block_number());
        let announce = RuntimeCall::Proxy(ProxyCall::announce {
            real: pure,
            call_hash: first_hash,
        });
        assert_eq!(
            <CheckColdkeySwap<Test> as ExtendedDispatchable<RuntimeCall>>::dispatch_with_extension(
                RuntimeOrigin::signed(controller),
                announce,
            )
            .unwrap_err()
            .error,
            Error::<Test>::ColdkeySwapDisputed.into(),
        );
        assert_ok!(<CheckColdkeySwap<Test> as ExtendedDispatchable<
            RuntimeCall,
        >>::dispatch_with_extension(
            RuntimeOrigin::signed(controller),
            remove(second_hash),
        ));
        assert!(Announcements::<Test>::get(controller).0.is_empty());

        // remove_announcement has no delegate argument: entering the pallet as `controller`
        // cannot touch an announcement stored under a different delegate.
        assert!(
            <CheckColdkeySwap<Test> as ExtendedDispatchable<RuntimeCall>>::dispatch_with_extension(
                RuntimeOrigin::signed(controller),
                remove(first_hash),
            )
            .is_err()
        );
        assert_eq!(Announcements::<Test>::get(other_controller).0.len(), 1);
    });
}

// PROTECTED_REGRESSION: a coldkey swap after the owner hotkey changes must not count a lock to that hotkey twice and hand the subnet to its coldkey (finney SN24, block 9503363); changes require explicit human approval.
#[test]
fn coldkey_swap_after_owner_hotkey_change_keeps_the_subnet() {
    use crate::{
        DecayingLock, HotkeyLock, Lock, NetworkRegisteredAt, SubnetOwner, SubnetOwnerHotkey,
        SubnetProtocolAlpha,
    };
    new_test_ext(1).execute_with(|| {
        let owner = U256::from(5_001);
        let new_owner = U256::from(5_002);
        let hotkey_coldkey = U256::from(5_003);
        let hotkey = U256::from(5_004);
        let netuid = add_dynamic_network(&U256::from(5_005), &owner);
        let locked = AlphaBalance::from(1_000_000_000u64);

        // The owner locks to a hotkey of another coldkey, then makes it the owner hotkey.
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &hotkey_coldkey,
            &hotkey
        ));
        register_ok_neuron(netuid, hotkey, hotkey_coldkey, 0);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey, &owner, netuid, locked,
        );
        DecayingLock::<Test>::insert(owner, netuid, false);
        assert_ok!(SubtensorModule::do_lock_stake(
            &owner, netuid, &hotkey, locked
        ));
        assert_ok!(SubtensorModule::do_set_sn_owner_hotkey(
            RuntimeOrigin::signed(owner),
            netuid,
            &hotkey,
        ));

        // The lock is 12.5% of the eligible alpha, below the 18% takeover threshold.
        System::set_block_number(crate::staking::lock::ONE_YEAR + 1);
        NetworkRegisteredAt::<Test>::insert(netuid, 0);
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(8_000_000_000u64));
        SubnetProtocolAlpha::<Test>::insert(netuid, AlphaBalance::ZERO);
        let conviction = SubtensorModule::hotkey_conviction(&hotkey, netuid);

        assert_ok!(SubtensorModule::set_reject_locked_alpha(
            RuntimeOrigin::signed(new_owner),
            false,
        ));
        assert_ok!(SubtensorModule::do_swap_coldkey(&owner, &new_owner));

        assert_eq!(
            Lock::<Test>::get((new_owner, netuid, hotkey)).map(|lock| lock.locked_mass),
            Some(locked)
        );
        assert_eq!(
            HotkeyLock::<Test>::get(netuid, hotkey).map(|lock| lock.locked_mass),
            Some(locked)
        );
        assert_eq!(
            SubtensorModule::hotkey_conviction(&hotkey, netuid),
            conviction
        );

        SubtensorModule::change_subnet_owner_if_needed(netuid);
        assert_eq!(SubnetOwner::<Test>::get(netuid), new_owner);
        assert_eq!(SubnetOwnerHotkey::<Test>::get(netuid), hotkey);
    });
}

// Rotating a hotkey with a full or subnet swap must take its gamma deposit with it, so the old,
// possibly compromised, hotkey cannot spend what is left and the new hotkey can.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn hotkey_swap_takes_gamma_spending_from_the_old_hotkey() {
    use super::gamma::{
        GAMMA, OWNER_COLDKEY, OWNER_HOTKEY, TAO, deposit, gamma_subnet, mint, spend,
    };
    for subnet_swap in [false, true] {
        new_test_ext(1).execute_with(|| {
            let netuid = gamma_subnet();
            let new_hotkey = 99;
            mint(netuid, OWNER_COLDKEY, OWNER_HOTKEY, TAO);
            assert_ok!(spend(netuid, OWNER_HOTKEY, GAMMA));
            let left = deposit(netuid, OWNER_HOTKEY).balance.to_u64();
            add_balance_to_coldkey_account(&U256::from(OWNER_COLDKEY), (10 * TAO).into());
            System::set_block_number(System::block_number() + 1_000);
            assert_ok!(SubtensorModule::swap_hotkey_v2(
                RuntimeOrigin::signed(U256::from(OWNER_COLDKEY)),
                U256::from(OWNER_HOTKEY),
                U256::from(new_hotkey),
                subnet_swap.then_some(netuid),
                false
            ));
            assert_eq!(
                spend(netuid, OWNER_HOTKEY, crate::MIN_GAMMA_AMOUNT),
                Err(Error::<Test>::GammaDepositDoesNotExist.into())
            );
            assert_ok!(spend(netuid, new_hotkey, left));
            assert_eq!(deposit(netuid, new_hotkey).balance.to_u64(), 0);
        });
    }
}

// Childkey dividends must remain backed by recorded alpha issuance. This scenario
// deliberately uses different coldkey owners: CKBurn only applies to dividends
// delegated between those owners, so same-owner fixtures cannot expose the issue.
// get_parent_child_dividends_distribution recycles the configured burn amount,
// reducing SubnetAlphaOut and TotalAlphaIssuance. The following dividend allocation
// then normalizes the remaining recipient weights against the ORIGINAL pending
// budget, and distribute_dividends_and_incentives still credits that full budget.
// Consequently a nonzero childkey burn can reduce issuance without reducing the
// alpha actually paid to stakers, leaving outstanding stake without backing.
// The issue is dormant with the current default CKBurn. Do not set CKBurn here:
// this test must exercise the configured policy and fail on actual conservation,
// rather than merely asserting a configuration value. Before enabling childkey
// burn, fix the payout budget and recycle accounting together, including rounding;
// do not update this expectation to permit unbacked alpha or suppress the test.
// PROTECTED_REGRESSION: childkey payouts must conserve issued alpha; changes require explicit human approval.
#[test]
fn childkey_dividend_payouts_remain_backed_by_alpha_issuance() {
    new_test_ext(1).execute_with(|| {
        let parent = U256::from(4_101);
        let child = U256::from(4_102);
        let parent_owner = U256::from(4_103);
        let child_owner = U256::from(4_104);
        let netuid = NetUid::from(20);
        add_network(netuid, 1, 0);
        register_ok_neuron(netuid, parent, parent_owner, 0);
        register_ok_neuron(netuid, child, child_owner, 0);
        for (hotkey, coldkey) in [(parent, parent_owner), (child, child_owner)] {
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &coldkey, netuid, 1_000_000_000u64.into(),
            );
        }
        mock_set_children_no_epochs(netuid, &parent, &[(u64::MAX, child)]);
        crate::ChildkeyTake::<Test>::insert(child, netuid, sp_runtime::PerU16::zero());
        let stake_before = SubtensorModule::get_stake_for_hotkey_on_subnet(&parent, netuid)
            .to_u64() + SubtensorModule::get_stake_for_hotkey_on_subnet(&child, netuid).to_u64();
        let issuance_before = pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid).to_u64();
        let outstanding_before = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let budget = AlphaBalance::from(1_000_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, budget));
        let (incentives, (dividends, root_dividends)) =
            SubtensorModule::calculate_dividend_and_incentive_distribution(
                netuid, AlphaBalance::ZERO, budget,
                vec![(child, AlphaBalance::ZERO, budget)], SubtensorModule::get_tao_weight(),
            );
        SubtensorModule::distribute_dividends_and_incentives(
            netuid, AlphaBalance::ZERO, incentives, dividends, root_dividends,
        );
        let paid = SubtensorModule::get_stake_for_hotkey_on_subnet(&parent, netuid).to_u64()
            + SubtensorModule::get_stake_for_hotkey_on_subnet(&child, netuid).to_u64()
            - stake_before;
        let issued = pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid).to_u64()
            - issuance_before;
        let outstanding = SubnetAlphaOut::<Test>::get(netuid).to_u64() - outstanding_before;
        assert!(paid > 0, "the conservation check must cover actual stake payouts");
        assert!(paid.abs_diff(issued) <= 2,
            "childkey stake payouts ({paid}) must match net issued alpha ({issued}); CKBurn must not recycle alpha that is still paid");
        assert!(paid.abs_diff(outstanding) <= 2,
            "childkey stake payouts ({paid}) must match newly outstanding alpha ({outstanding})");
    });
}

// PROTECTED_REGRESSION: reject on-chain CKBurn overrides in try-runtime while payouts can exceed issued alpha; changes require explicit human approval.
#[cfg(feature = "try-runtime")]
#[test]
fn try_state_rejects_enabled_childkey_burn() {
    use frame_support::traits::Hooks;

    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::try_state(1));
        SubtensorModule::set_ck_burn(1);
        assert_eq!(
            SubtensorModule::try_state(1),
            Err("CKBurn is nonzero: childkey dividend payouts must conserve alpha before enabling burn"
                .into())
        );
        SubtensorModule::set_ck_burn(0);
        assert_ok!(SubtensorModule::try_state(1));
    });
}

// Issue #3368: hotkey swaps must discard pending hash weight commits tied to the old hotkey so
// a full unrevealable queue cannot block the replacement hotkey from committing and revealing weights.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
#[allow(deprecated)]
fn test_swap_weight_commits_allows_fresh_commit_and_reveal() {
    let subnet = NetUid::from(1);
    let other_subnet = NetUid::from(2);
    for (legacy, scope, keep_stake) in [
        (true, None, false),
        (true, Some(subnet), false),
        (false, None, false),
        (false, Some(subnet), false),
        (false, Some(subnet), true),
    ] {
        new_test_ext(1).execute_with(|| {
            let old_hotkey = U256::from(1);
            let new_hotkey = U256::from(2);
            let coldkey = U256::from(3);
            let dest_hotkey = U256::from(4);
            let dest_coldkey = U256::from(5);
            let uids = vec![1];
            let values = vec![u16::MAX];
            let salt = vec![11, 22, 33];
            let version_key = 0;
            System::set_block_number(HotkeySwapOnSubnetInterval::get() + 1);
            SubtensorModule::set_stake_threshold(0);
            add_balance_to_coldkey_account(&coldkey, 1_000_000_000_000_u64.into());

            for netuid in [subnet, other_subnet] {
                add_network(netuid, 100, 0);
                register_ok_neuron(netuid, old_hotkey, coldkey, 0);
                register_ok_neuron(netuid, dest_hotkey, dest_coldkey, 0);
                MechanismCountCurrent::<Test>::insert(netuid, MechId::from(2));
                SubtensorModule::set_weights_set_rate_limit(netuid, 0);
                SubtensorModule::set_validator_permit_for_uid(netuid, 0, true);
                SubtensorModule::set_commit_reveal_weights_enabled(netuid, true);
                assert_ok!(SubtensorModule::set_reveal_period(netuid, 1));
                for mecid in [MechId::MAIN, MechId::from(1)] {
                    let index = SubtensorModule::get_mechanism_storage_index(netuid, mecid);
                    let hash = SubtensorModule::get_commit_hash(
                        &old_hotkey,
                        index,
                        &uids,
                        &values,
                        &salt,
                        version_key,
                    );
                    // A full queue must not block the new signer until the old commits expire.
                    for _ in 0..10 {
                        assert_ok!(SubtensorModule::commit_mechanism_weights(
                            RuntimeOrigin::signed(old_hotkey),
                            netuid,
                            mecid,
                            hash,
                        ));
                    }
                }
            }
            let untouched: Vec<_> = [MechId::MAIN, MechId::from(1)]
                .into_iter()
                .map(|mecid| {
                    let index = SubtensorModule::get_mechanism_storage_index(other_subnet, mecid);
                    WeightCommits::<Test>::get(index, old_hotkey)
                })
                .collect();

            if legacy {
                assert_ok!(SubtensorModule::swap_hotkey(
                    RuntimeOrigin::signed(coldkey),
                    old_hotkey,
                    new_hotkey,
                    scope,
                ));
            } else {
                assert_ok!(SubtensorModule::swap_hotkey_v2(
                    RuntimeOrigin::signed(coldkey),
                    old_hotkey,
                    new_hotkey,
                    scope,
                    keep_stake,
                ));
            }

            for netuid in [subnet, other_subnet] {
                for (mecid, before) in [MechId::MAIN, MechId::from(1)].into_iter().zip(&untouched) {
                    let index = SubtensorModule::get_mechanism_storage_index(netuid, mecid);
                    assert!(!WeightCommits::<Test>::contains_key(index, new_hotkey));
                    if scope.is_some_and(|selected| selected != netuid) {
                        assert_eq!(&WeightCommits::<Test>::get(index, old_hotkey), before);
                    } else {
                        assert!(!WeightCommits::<Test>::contains_key(index, old_hotkey));
                        assert_noop!(
                            SubtensorModule::reveal_mechanism_weights(
                                RuntimeOrigin::signed(new_hotkey),
                                netuid,
                                mecid,
                                uids.clone(),
                                values.clone(),
                                salt.clone(),
                                version_key,
                            ),
                            Error::<Test>::NoWeightsCommitFound
                        );
                        let hash = SubtensorModule::get_commit_hash(
                            &new_hotkey,
                            index,
                            &uids,
                            &values,
                            &salt,
                            version_key,
                        );
                        assert_ok!(SubtensorModule::commit_mechanism_weights(
                            RuntimeOrigin::signed(new_hotkey),
                            netuid,
                            mecid,
                            hash,
                        ));
                    }
                }
            }

            for netuid in [subnet, other_subnet] {
                // Move the epoch counter to the reveal window without changing validator permits.
                SubnetEpochIndex::<Test>::mutate(netuid, |epoch| *epoch += 1);
                let signer = if scope.is_some_and(|selected| selected != netuid) {
                    old_hotkey
                } else {
                    new_hotkey
                };
                for mecid in [MechId::MAIN, MechId::from(1)] {
                    let index = SubtensorModule::get_mechanism_storage_index(netuid, mecid);
                    assert_ok!(SubtensorModule::reveal_mechanism_weights(
                        RuntimeOrigin::signed(signer),
                        netuid,
                        mecid,
                        uids.clone(),
                        values.clone(),
                        salt.clone(),
                        version_key,
                    ));
                    assert_eq!(Weights::<Test>::get(index, 0), vec![(1, u16::MAX)]);
                    if signer == new_hotkey {
                        assert!(!WeightCommits::<Test>::contains_key(index, new_hotkey));
                    }
                }
            }
        });
    }
}

// Audit finding L1 of lending. A long takes its collateral out of the holder's stake on a
// hotkey and returns it when it ends. If a hotkey swap retired that hotkey and a
// coldkey-swap announcement then reserved its address, the address cannot become a hotkey
// account again. Alpha returned there could not be unstaked or moved
// (`HotKeyAccountNotExists`). The return must go to the owner hotkey of the subnet, where
// the holder can unstake it, and must fail with nothing moved if no hotkey can take it.
// Announcement written to storage after PR #3397 closed `announce_coldkey_swap_v2`:
// approved by Jacob 2026-12-09 19:25 UTC.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn lending_collateral_returned_after_its_hotkey_was_retired_and_reserved_can_be_unstaked() {
    new_test_ext(1).execute_with(|| {
        let owner_coldkey = U256::from(5_301);
        let owner_hotkey = U256::from(5_302);
        let validator_coldkey = U256::from(5_303);
        let validator_hotkey = U256::from(5_304);
        let new_validator_hotkey = U256::from(5_305);
        let hank = U256::from(5_306);
        let announcer = U256::from(5_307);
        let netuid = add_dynamic_network(&owner_hotkey, &owner_coldkey);
        fund_pool(netuid);
        assert_eq!(SubnetOwnerHotkey::<Test>::try_get(netuid), Ok(owner_hotkey));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &validator_coldkey,
            &validator_hotkey
        ));
        let collateral = AlphaBalance::from(1_000_000_000_u64);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &validator_hotkey,
            &hank,
            netuid,
            collateral,
        );
        SubnetAlphaOut::<Test>::mutate(netuid, |total| *total = total.saturating_add(collateral));
        let stake_on = |hotkey: &U256| {
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &hank, netuid)
        };

        // A long takes all of Hank's stake on the hotkey as its collateral.
        assert_ok!(SubtensorModule::lending_take_stake(
            netuid,
            &hank,
            &validator_hotkey,
            collateral
        ));
        assert_eq!(stake_on(&validator_hotkey), AlphaBalance::ZERO);

        // The validator retires the hotkey by a swap, and a coldkey-swap announcement
        // reserves its address: it cannot become Hank's hotkey.
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &validator_hotkey,
            &new_validator_hotkey,
            &validator_coldkey,
            &mut frame_support::weights::Weight::zero(),
            false,
        ));
        assert!(!SubtensorModule::hotkey_account_exists(&validator_hotkey));
        // The announcement was made before PR #3397 closed `announce_coldkey_swap_v2`: its
        // commitment, V2 policy snapshot and destination reservation, as that call stored them.
        let when = System::block_number() + ColdkeySwapAnnouncementDelay::<Test>::get();
        ColdkeySwapAnnouncements::<Test>::insert(
            announcer,
            (
                when,
                SubtensorModule::coldkey_swap_v2_announcement_hash(&validator_hotkey, true),
            ),
        );
        ColdkeySwapV2PolicySnapshots::<Test>::insert(announcer, true);
        ColdkeySwapDestinationReservations::<Test>::insert(validator_hotkey, announcer);
        ColdkeySwapReservedDestination::<Test>::insert(announcer, validator_hotkey);
        assert_noop!(
            SubtensorModule::create_account_if_non_existent(&hank, &validator_hotkey),
            Error::<Test>::ColdkeySwapDestinationReserved
        );

        // The long ends. The collateral goes to the owner hotkey of the subnet, under
        // Hank's coldkey, and nothing lands on the retired address.
        assert_eq!(
            SubtensorModule::lending_return_stake(netuid, &hank, &validator_hotkey, collateral),
            Ok(owner_hotkey)
        );
        assert_eq!(stake_on(&validator_hotkey), AlphaBalance::ZERO);
        assert_eq!(stake_on(&owner_hotkey), collateral);
        assert!(!SubtensorModule::hotkey_account_exists(&validator_hotkey));

        // The user-visible outcome: Hank unstakes the returned alpha and gets TAO.
        let held = SubtensorModule::get_coldkey_balance(&hank);
        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(hank),
            owner_hotkey,
            netuid,
            collateral,
        ));
        assert_eq!(stake_on(&owner_hotkey), AlphaBalance::ZERO);
        assert!(SubtensorModule::get_coldkey_balance(&hank) > held);

        // A subnet that stores no owner hotkey reads a placeholder account. It is not
        // used: the return fails, and nothing moves.
        SubnetOwnerHotkey::<Test>::remove(netuid);
        let placeholder = SubnetOwnerHotkey::<Test>::get(netuid);
        assert_noop!(
            SubtensorModule::lending_return_stake(netuid, &hank, &validator_hotkey, collateral),
            Error::<Test>::HotKeyAccountNotExists
        );
        // An owner hotkey that is no hotkey account is not used either.
        SubnetOwnerHotkey::<Test>::insert(netuid, owner_hotkey);
        crate::Owner::<Test>::remove(owner_hotkey);
        assert_noop!(
            SubtensorModule::lending_return_stake(netuid, &hank, &validator_hotkey, collateral),
            Error::<Test>::HotKeyAccountNotExists
        );
        for address in [validator_hotkey, owner_hotkey, placeholder] {
            assert_eq!(stake_on(&address), AlphaBalance::ZERO);
        }
    });
}

// A coldkey swap must fit a block at the theoretical maximum of subnets.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
#[allow(clippy::expect_used)]
fn coldkey_swap_fits_a_block_at_the_largest_subnet_count() {
    new_test_ext(1).execute_with(|| {
        let source = U256::from(4_301);
        let destination = U256::from(4_302);
        let hotkey = U256::from(4_303);
        let netuid = add_dynamic_network(&hotkey, &source);
        let staked = AlphaBalance::from(2_000_000_u64);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey, &source, netuid, staked,
        );
        TotalNetworks::<Test>::put(GLOBAL_MAX_SUBNET_COUNT);

        let max_extrinsic = BlockWeights::get()
            .get(DispatchClass::Normal)
            .max_extrinsic
            .expect("normal extrinsics have a configured maximum");
        let assert_fits = |call: crate::Call<Test>| {
            let declared = RuntimeCall::SubtensorModule(call)
                .get_dispatch_info()
                .call_weight;
            assert!(
                declared.all_lte(max_extrinsic),
                "declared {declared:?} exceeds max extrinsic {max_extrinsic:?}"
            );
            declared
        };
        assert_fits(crate::Call::announce_coldkey_swap_v2 {
            new_coldkey: destination,
        });
        assert_fits(crate::Call::swap_coldkey {
            destination_coldkey: destination,
        });
        let declared = assert_fits(crate::Call::swap_coldkey_announced {
            new_coldkey: destination,
        });

        add_balance_to_coldkey_account(&source, ExistentialDeposit::get());
        assert_ok!(SubtensorModule::seed_coldkey_swap_v2_announcement(
            &source,
            &destination,
        ));
        let (when, _) = ColdkeySwapAnnouncements::<Test>::get(source).expect("announced");
        System::set_block_number(when);
        let actual =
            SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(source), destination)
                .expect("swap succeeds")
                .actual_weight
                .expect("actual weight reported");
        assert!(actual.all_lte(declared));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &destination,
                netuid
            ),
            staked
        );
    });
}

// PROTECTED_REGRESSION: validator emission without an eligible local recipient must not inflate ALPHA issuance; changes require explicit human approval.
#[test]
fn root_only_epoch_recycles_unassigned_validator_alpha() {
    use crate::{Delegates, PendingRootAlphaDivs, PendingValidatorEmission, Uids};

    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let hotkey = U256::from(2);
        let coldkey = U256::from(3);
        add_network(netuid, 1, 0);
        register_ok_neuron(netuid, hotkey, coldkey, 0);
        Uids::<Test>::insert(NetUid::ROOT, hotkey, 0);
        Delegates::<Test>::insert(hotkey, sp_runtime::PerU16::zero());
        SubtensorModule::set_tao_weight(u64::MAX);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            NetUid::ROOT,
            1_000_000_000_000u64.into(),
        );

        let local_budget = AlphaBalance::from(2_000_000_000u64);
        let root_budget = AlphaBalance::from(1_000_000_000u64);
        let issuance_before = pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid);
        let outstanding_before = SubnetAlphaOut::<Test>::get(netuid);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(
            netuid,
            local_budget.saturating_add(root_budget),
        ));
        PendingValidatorEmission::<Test>::insert(netuid, local_budget);
        PendingRootAlphaDivs::<Test>::insert(netuid, root_budget);

        let epoch_block = SubtensorModule::get_current_block_as_u64().saturating_add(1);
        System::set_block_number(epoch_block);
        let emissions = SubtensorModule::drain_pending(&[netuid], epoch_block);
        assert!(emissions.contains_key(&netuid));
        SubtensorModule::distribute_emissions_to_subnets(&emissions);

        assert_eq!(
            PendingValidatorEmission::<Test>::get(netuid),
            AlphaBalance::ZERO
        );
        assert_eq!(
            PendingBasketDeposits::<Test>::get(hotkey, netuid),
            root_budget
        );
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid),
            outstanding_before.saturating_add(root_budget),
        );
        assert_eq!(
            pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid),
            issuance_before.saturating_add(root_budget),
        );
    });
}

// Spiigot #3: an epoch with no local alpha dividend earner (and no root earner) used to leave
// the whole validator budget in `SubnetAlphaOut` with no owner.
// PROTECTED_REGRESSION: unassigned validator alpha must be recycled, not left ownerless; changes require explicit human approval.
#[test]
fn epoch_without_alpha_recipient_recycles_unassigned_validator_alpha() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let hotkey = U256::from(2);
        let coldkey = U256::from(3);
        add_network(netuid, 1, 0);
        register_ok_neuron(netuid, hotkey, coldkey, 0);

        let local_budget = AlphaBalance::from(2_000_000_000u64);
        let issuance_before = pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid);
        let outstanding_before = SubnetAlphaOut::<Test>::get(netuid);
        let stake_before = SubtensorModule::get_stake_for_hotkey_on_subnet(&hotkey, netuid);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, local_budget));
        PendingValidatorEmission::<Test>::insert(netuid, local_budget);

        let epoch_block = SubtensorModule::get_current_block_as_u64().saturating_add(1);
        System::set_block_number(epoch_block);
        let emissions = SubtensorModule::drain_pending(&[netuid], epoch_block);
        assert!(emissions.contains_key(&netuid));
        SubtensorModule::distribute_emissions_to_subnets(&emissions);

        assert_eq!(
            PendingValidatorEmission::<Test>::get(netuid),
            AlphaBalance::ZERO
        );
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_on_subnet(&hotkey, netuid),
            stake_before
        );
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), outstanding_before);
        assert_eq!(
            pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid),
            issuance_before,
        );
    });
}

// Half of miner incentive on an owner/immune hotkey must withhold once in payout.
// Syncing that withhold into SubnetEmissionWeights would shrink the miner slot and
// leave miners with ~25% of the original miner budget on the next tempo.
// PROTECTED_REGRESSION: miners must not be double-withheld via SubnetEmissionWeights sync; changes require explicit human approval.
#[test]
#[allow(clippy::expect_used)]
fn miner_withhold_half_does_not_double_withhold_via_emission_weights() {
    use crate::{EmissionIndex, MinerBurned, MinerBurnedAutoBurn, Owner};

    new_test_ext(1).execute_with(|| {
        let owner_ck = U256::from(5_201);
        let owner_hk = U256::from(5_202);
        let miner_ck = U256::from(5_203);
        let miner_hk = U256::from(5_204);
        Owner::<Test>::insert(miner_hk, miner_ck);

        let netuid = add_dynamic_network(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        let weights_before = SubtensorModule::get_subnet_emission_weights(netuid);
        let miner_idx = EmissionIndex::Miner.position();
        let miner_share_before = *weights_before
            .get(miner_idx)
            .expect("miner emission slot exists");
        assert!(miner_share_before > 0);
        let miner_stake_before =
            SubtensorModule::get_stake_for_hotkey_on_subnet(&miner_hk, netuid).to_u64();

        let half = AlphaBalance::from(10_000_000u64);
        let mut incentives = BTreeMap::new();
        incentives.insert(miner_hk, half);
        incentives.insert(owner_hk, half);
        SubtensorModule::distribute_dividends_and_incentives(
            netuid,
            AlphaBalance::ZERO,
            incentives,
            BTreeMap::new(),
            BTreeMap::new(),
        );

        let miner_paid = SubtensorModule::get_stake_for_hotkey_on_subnet(&miner_hk, netuid)
            .to_u64()
            - miner_stake_before;
        // ~50% of the miner slot budget, not ~25% from a second withhold via weights.
        assert_eq!(miner_paid, half.to_u64());
        assert!(
            (MinerBurned::<Test>::get(netuid).to_num::<f64>() - 0.5).abs() < 1e-9,
            "MinerBurned must record the half withhold"
        );
        let weights_after = SubtensorModule::get_subnet_emission_weights(netuid);
        assert_eq!(weights_after, weights_before);
        assert_eq!(
            weights_after
                .get(miner_idx)
                .copied()
                .expect("miner emission slot exists"),
            miner_share_before
        );
        assert!(!MinerBurnedAutoBurn::<Test>::contains_key(netuid));
    });
}

// After a full owner withhold the miner slot must stay intact so that when
// withhold drops, miners receive again without a manual emission-weights reset.
// PROTECTED_REGRESSION: miners must not be double-withheld via SubnetEmissionWeights sync; changes require explicit human approval.
#[test]
#[allow(clippy::expect_used)]
fn miner_withhold_full_then_lower_restores_miner_payouts_without_reset() {
    use crate::{EmissionIndex, MinerBurned, MinerBurnedAutoBurn, Owner};

    new_test_ext(1).execute_with(|| {
        let owner_ck = U256::from(5_301);
        let owner_hk = U256::from(5_302);
        let miner_ck = U256::from(5_303);
        let miner_hk = U256::from(5_304);
        Owner::<Test>::insert(miner_hk, miner_ck);

        let netuid = add_dynamic_network(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        let weights_before = SubtensorModule::get_subnet_emission_weights(netuid);
        let miner_idx = EmissionIndex::Miner.position();
        let miner_share_before = *weights_before
            .get(miner_idx)
            .expect("miner emission slot exists");
        assert!(miner_share_before > 0);

        let full = AlphaBalance::from(10_000_000u64);
        let mut full_withhold = BTreeMap::new();
        full_withhold.insert(owner_hk, full);
        SubtensorModule::distribute_dividends_and_incentives(
            netuid,
            AlphaBalance::ZERO,
            full_withhold,
            BTreeMap::new(),
            BTreeMap::new(),
        );
        assert!((MinerBurned::<Test>::get(netuid).to_num::<f64>() - 1.0).abs() < 1e-9);
        let after_full = SubtensorModule::get_subnet_emission_weights(netuid);
        assert_eq!(after_full, weights_before);
        assert_ne!(
            after_full
                .get(miner_idx)
                .copied()
                .expect("miner emission slot exists"),
            0,
            "full withhold must not zero the miner slot via SubnetEmissionWeights sync"
        );
        assert!(!MinerBurnedAutoBurn::<Test>::contains_key(netuid));

        let miner_stake_before =
            SubtensorModule::get_stake_for_hotkey_on_subnet(&miner_hk, netuid).to_u64();
        let mut no_withhold = BTreeMap::new();
        no_withhold.insert(miner_hk, full);
        SubtensorModule::distribute_dividends_and_incentives(
            netuid,
            AlphaBalance::ZERO,
            no_withhold,
            BTreeMap::new(),
            BTreeMap::new(),
        );
        let miner_paid = SubtensorModule::get_stake_for_hotkey_on_subnet(&miner_hk, netuid)
            .to_u64()
            - miner_stake_before;
        assert_eq!(
            miner_paid,
            full.to_u64(),
            "after withhold drops, miners receive again without a manual weights reset"
        );
        assert!(MinerBurned::<Test>::get(netuid) < U96F32::saturating_from_num(1e-9));
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights(netuid),
            weights_before
        );
    });
}

fn assert_subnet_alpha_conserved(netuid: NetUid) {
    let (claims, _) =
        crate::migrations::migrate_reconcile_alpha_accounting::live_claims_per_subnet::<Test>();
    let live_claims = claims.get(&netuid).copied().unwrap_or(0);
    let burned = u128::from(pallet_alpha_assets::AlphaBurned::<Test>::get(netuid).to_u64());
    assert_eq!(
        u128::from(SubnetAlphaOut::<Test>::get(netuid).to_u64()),
        live_claims.saturating_add(burned),
        "SubnetAlphaOut must equal live claims plus AlphaBurned for netuid {netuid}"
    );
}

// A multi-mechanism subnet where one mechanism produces incentive and another has an
// all-zero weight vector used to drop the silent mechanism's share of PendingServerEmission
// while zeroing PendingServerEmission, leaving SubnetAlphaOut permanently overstated.
// PROTECTED_REGRESSION: multi-mechanism partial zero-incentive must conserve all PendingServerEmission; changes require explicit human approval.
#[test]
fn multi_mechanism_partial_zero_incentive_conserves_server_emission() {
    use crate::{
        ChildKeys, LastUpdate, ParentKeys, PendingOwnerCut, PendingRootAlphaDivs,
        PendingServerEmission, PendingValidatorEmission, Weights,
    };
    use subtensor_runtime_common::MechId;

    // Case 1: validator holds local alpha stake -> silent mechanism's mining share flows to
    // local alpha validators (matching the single-mechanism zero-incentive rule) with 0 rao lost.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_100);
        let owner_ck = U256::from(6_101);
        let val_hk = U256::from(6_102);
        let val_ck = U256::from(6_103);

        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        SubtensorModule::set_tempo_unchecked(netuid, 10);
        SubtensorModule::set_weights_set_rate_limit(netuid, 0);
        SubtensorModule::set_burn(netuid, TaoBalance::ZERO);
        SubtensorModule::set_tao_weight(0);
        register_ok_neuron(netuid, val_hk, val_ck, 0);

        // Fund validator stake and mirror it in SubnetAlphaOut so pre-epoch conservation holds.
        let init_stake = AlphaBalance::from(100_000_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, init_stake));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &val_hk, &val_ck, netuid, init_stake,
        );
        SubtensorModule::set_validator_permit_for_uid(netuid, 1, true);

        // Configure 2 mechanisms with a 50/50 split; set weights only on mechanism 0 (to burn UID 0).
        SubtensorModule::set_max_allowed_uids(netuid, 64);
        assert_ok!(SubtensorModule::do_set_max_mechanism_count(MechId::from(2)));
        assert_ok!(SubtensorModule::do_set_mechanism_count(
            netuid,
            MechId::from(2)
        ));
        assert_ok!(SubtensorModule::do_set_emission_split(
            netuid,
            Some(vec![32_768, 32_767]),
        ));
        let netuid_m0 = SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(0));
        let weight_block = SubtensorModule::get_current_block_as_u64().saturating_add(5);
        System::set_block_number(weight_block);
        Weights::<Test>::insert(netuid_m0, 1u16, vec![(0u16, u16::MAX)]);
        LastUpdate::<Test>::insert(netuid_m0, vec![0u64, weight_block]);

        let server_budget = AlphaBalance::from(147_600_821_392u64);
        let val_budget = AlphaBalance::from(31_996_261_274u64);
        let owner_budget = AlphaBalance::from(64_618_356_498u64);
        let minted = server_budget
            .saturating_add(val_budget)
            .saturating_add(owner_budget);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, minted));
        PendingServerEmission::<Test>::insert(netuid, server_budget);
        PendingValidatorEmission::<Test>::insert(netuid, val_budget);
        PendingOwnerCut::<Test>::insert(netuid, owner_budget);
        assert_subnet_alpha_conserved(netuid);

        let epoch_block = weight_block.saturating_add(15);
        System::set_block_number(epoch_block);
        let emissions = SubtensorModule::drain_pending(&[netuid], epoch_block);
        assert!(emissions.contains_key(&netuid));
        SubtensorModule::distribute_emissions_to_subnets(&emissions);

        // Mechanism 0 emitted its half to owner UID 0 (burned); mechanism 1 had zero weights,
        // so its unassigned half went to the local alpha validator.
        let burned = pallet_alpha_assets::AlphaBurned::<Test>::get(netuid);
        assert!(burned > AlphaBalance::ZERO && burned < server_budget);
        let expected_unassigned = server_budget.saturating_sub(burned);
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_on_subnet(&val_hk, netuid),
            init_stake
                .saturating_add(val_budget)
                .saturating_add(expected_unassigned),
        );
        assert_subnet_alpha_conserved(netuid);
    });

    // Case 2: root-only validator (no local alpha stake) -> silent mechanism's mining share
    // and PendingValidatorEmission are both recycled, leaving 0 unowned rao in SubnetAlphaOut.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_200);
        let owner_ck = U256::from(6_201);
        let val_hk = U256::from(6_202);
        let val_ck = U256::from(6_203);

        add_network(NetUid::ROOT, 1, 0);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        SubtensorModule::set_tempo_unchecked(netuid, 10);
        SubtensorModule::set_weights_set_rate_limit(netuid, 0);
        SubtensorModule::set_burn(netuid, TaoBalance::ZERO);
        SubtensorModule::set_tao_weight(u64::MAX / 5);
        root_register_ok(val_hk, val_ck);
        // Clear the auto-childkey link created by root_register so val_hk validates directly.
        ChildKeys::<Test>::remove(val_hk, netuid);
        ParentKeys::<Test>::remove(owner_hk, netuid);
        register_ok_neuron(netuid, val_hk, val_ck, 0);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &val_hk,
            &val_ck,
            NetUid::ROOT,
            10_000_000_000_000u64.into(),
        );
        SubtensorModule::set_validator_permit_for_uid(netuid, 1, true);

        SubtensorModule::set_max_allowed_uids(netuid, 64);
        assert_ok!(SubtensorModule::do_set_max_mechanism_count(MechId::from(2)));
        assert_ok!(SubtensorModule::do_set_mechanism_count(
            netuid,
            MechId::from(2)
        ));
        assert_ok!(SubtensorModule::do_set_emission_split(
            netuid,
            Some(vec![32_768, 32_767]),
        ));
        let netuid_m0 = SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(0));
        let weight_block = SubtensorModule::get_current_block_as_u64().saturating_add(5);
        System::set_block_number(weight_block);
        Weights::<Test>::insert(netuid_m0, 1u16, vec![(0u16, u16::MAX)]);
        LastUpdate::<Test>::insert(netuid_m0, vec![0u64, weight_block]);

        let server_budget = AlphaBalance::from(147_600_821_392u64);
        let val_budget = AlphaBalance::from(31_996_261_274u64);
        let root_budget = AlphaBalance::from(115_194_559_986u64);
        let minted = server_budget
            .saturating_add(val_budget)
            .saturating_add(root_budget);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, minted));
        PendingServerEmission::<Test>::insert(netuid, server_budget);
        PendingValidatorEmission::<Test>::insert(netuid, val_budget);
        PendingRootAlphaDivs::<Test>::insert(netuid, root_budget);
        assert_subnet_alpha_conserved(netuid);

        let recycled_before = pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid);
        let epoch_block = weight_block.saturating_add(15);
        System::set_block_number(epoch_block);
        let emissions = SubtensorModule::drain_pending(&[netuid], epoch_block);
        assert!(emissions.contains_key(&netuid));
        SubtensorModule::distribute_emissions_to_subnets(&emissions);

        let burned = pallet_alpha_assets::AlphaBurned::<Test>::get(netuid);
        assert!(burned > AlphaBalance::ZERO && burned < server_budget);
        let expected_recycled = val_budget.saturating_add(server_budget.saturating_sub(burned));
        assert_eq!(
            pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid).saturating_sub(recycled_before),
            expected_recycled,
        );
        // Root dividend was paid (not recycled), while local + unassigned server alpha were recycled.
        assert!(PendingBasketDeposits::<Test>::get(val_hk, netuid) > AlphaBalance::ZERO);
        assert_subnet_alpha_conserved(netuid);
    });
}

// Per-block emission splits and per-epoch dividend/take payouts must conserve alpha to the
// exact rao instead of leaking fixed-point truncation dust into SubnetAlphaOut every block.
// PROTECTED_REGRESSION: coinbase block emission and epoch payout must conserve alpha to 0 rao; changes require explicit human approval.
#[test]
fn coinbase_blocks_and_epochs_conserve_alpha_to_exact_rao() {
    use crate::{Delegates, LastUpdate, PendingBasketDeposits, SubnetTAO, Weights};

    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_300);
        let owner_ck = U256::from(6_301);
        add_network(NetUid::ROOT, 1, 0);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        SubtensorModule::set_tempo_unchecked(netuid, 10);
        SubtensorModule::set_weights_set_rate_limit(netuid, 0);
        SubtensorModule::set_burn(netuid, TaoBalance::ZERO);
        SubtensorModule::set_tao_weight(u64::MAX / 5);
        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(50_000_000_000_000u64));
        crate::tests::mock::setup_reserves(
            netuid,
            TaoBalance::from(100_000_000_000_000u64),
            AlphaBalance::from(100_000_000_000_000u64),
        );
        assert_ok!(Swap::maybe_initialize_palswap(netuid, None));

        // 3 validators with distinct alpha + root stakes and non-zero delegate takes, plus 2 miners.
        let mut init_alpha = AlphaBalance::ZERO;
        for i in 0u64..3 {
            let hk = U256::from(6_310 + i * 2);
            let ck = U256::from(6_311 + i * 2);
            let nom = U256::from(6_330 + i);
            root_register_ok(hk, ck);
            register_ok_neuron(netuid, hk, ck, 0);
            let stake = AlphaBalance::from((i + 1) * 33_333_333_333u64);
            let nom_stake = AlphaBalance::from((i + 2) * 17_777_777_777u64);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hk, &ck, netuid, stake,
            );
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hk, &nom, netuid, nom_stake,
            );
            init_alpha = init_alpha.saturating_add(stake).saturating_add(nom_stake);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hk,
                &ck,
                NetUid::ROOT,
                ((i + 1) * 11_111_111_111u64).into(),
            );
            Delegates::<Test>::insert(
                hk,
                sp_runtime::PerU16::from_parts((u16::MAX / 9) * (i as u16 + 1)),
            );
            SubtensorModule::set_validator_permit_for_uid(netuid, (i + 1) as u16, true);
        }
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, init_alpha));

        for i in 0u64..2 {
            register_ok_neuron(
                netuid,
                U256::from(6_350 + i * 2),
                U256::from(6_351 + i * 2),
                0,
            );
        }

        // Non-trivial emission weights: burn 7%, recycle 3%, owner 13%, validator 37%, miner 40%.
        let unit = u64::MAX / 100;
        let burn_w = unit * 7;
        let recycle_w = unit * 3;
        let owner_w = unit * 13;
        let val_w = unit * 37;
        let miner_w = u64::MAX - burn_w - recycle_w - owner_w - val_w;
        assert_ok!(SubtensorModule::do_set_subnet_emission_weights(
            netuid,
            vec![0, 1, 2, 3, 4],
            vec![burn_w, recycle_w, owner_w, val_w, miner_w],
        ));

        let weight_block = SubtensorModule::get_current_block_as_u64().saturating_add(2);
        System::set_block_number(weight_block);
        let netuid_idx = SubtensorModule::get_mechanism_storage_index(netuid, 0u8.into());
        for uid in 1u16..=3 {
            Weights::<Test>::insert(netuid_idx, uid, vec![(4u16, 40_000), (5u16, 25_535)]);
        }
        LastUpdate::<Test>::insert(
            netuid_idx,
            vec![0, weight_block, weight_block, weight_block, 0, 0],
        );
        assert_subnet_alpha_conserved(netuid);

        // Emit 10 blocks (mix of root_sell_flag true and false) and run an epoch.
        let subnet_emissions = BTreeMap::from([(netuid, U96F32::from_num(12_345_678u64))]);
        for step in 0u64..10 {
            let block = weight_block.saturating_add(step + 1);
            System::set_block_number(block);
            let credit = SubtensorModule::mint_tao(12_345_678u64.into());
            SubtensorModule::emit_to_subnets(&[netuid], &subnet_emissions, credit, step % 3 != 0);
            assert_subnet_alpha_conserved(netuid);
        }

        let epoch_block = weight_block.saturating_add(15);
        System::set_block_number(epoch_block);
        let emissions = SubtensorModule::drain_pending(&[netuid], epoch_block);
        assert!(emissions.contains_key(&netuid));
        SubtensorModule::distribute_emissions_to_subnets(&emissions);
        assert!(
            PendingBasketDeposits::<Test>::iter()
                .any(|(_, n, amt)| n == netuid && amt > AlphaBalance::ZERO)
        );
        assert_subnet_alpha_conserved(netuid);
    });
}

// PROTECTED_REGRESSION: author-fee partial swap, terminal basket credit rollback, missing owner hotkey, nonzero CKBurn, and capped/zero root share must all conserve alpha to exact 0 rao; changes require explicit human approval.
#[test]
fn edge_paths_conserve_subnet_alpha_to_exact_rao() {
    use crate::{
        BasketShares, PendingBasketDeposits, PendingOwnerCut, PendingRootAlphaDivs,
        PendingValidatorEmission, SubnetOwnerHotkey, SubnetTAO, TotalAlphaStaked,
    };
    use frame_support::traits::Currency;

    // 1. Author-fee partial fill at min_price burns unfilled fee alpha rather than stranding it.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_400);
        let owner_ck = U256::from(6_401);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        // Pool near min_price (1e-6 TAO/alpha) with plenty of reserve: 100 TAO / 99_950_000 ALPHA.
        let pool_tao = TaoBalance::from(100_000_000_000u64);
        let pool_alpha = AlphaBalance::from(99_950_000_000_000_000u64);
        crate::tests::mock::setup_reserves(netuid, pool_tao, pool_alpha);
        assert_ok!(Swap::maybe_initialize_palswap(netuid, None));
        let Some(subnet_account) = SubtensorModule::get_subnet_account_id(netuid) else {
            panic!("subnet account missing");
        };
        Balances::make_free_balance_be(&subnet_account, pool_tao);

        // Mint 100_000 ALPHA into SubnetAlphaOut representing an already-debited swap fee.
        let fee = AlphaBalance::from(100_000_000_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, fee));
        let Ok(paid_out) = SubtensorModule::settle_alpha_fee_to_author(netuid, fee) else {
            panic!("partial fill at min_price should succeed");
        };
        let burned_partial = pallet_alpha_assets::AlphaBurned::<Test>::get(netuid);
        assert!(paid_out > TaoBalance::ZERO);
        assert!(burned_partial > AlphaBalance::ZERO && burned_partial < fee);
        assert_subnet_alpha_conserved(netuid);

        // Zero fill: pool is 1 ULP above min_price so delta_in == 0, delta_out == 0,
        // and the entire fee must be burned rather than stranded.
        let netuid_zero =
            add_dynamic_network_disable_commit_reveal(&U256::from(6_402), &U256::from(6_403));
        remove_owner_registration_stake(netuid_zero);
        crate::tests::mock::setup_reserves(
            netuid_zero,
            TaoBalance::from(1_000u64),
            AlphaBalance::from(999_999_999u64),
        );
        assert_ok!(Swap::maybe_initialize_palswap(netuid_zero, None));
        let zero_fee = AlphaBalance::from(500_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid_zero, zero_fee));
        let Ok(paid_zero) = SubtensorModule::settle_alpha_fee_to_author(netuid_zero, zero_fee)
        else {
            panic!("zero fill at min_price should succeed");
        };
        assert_eq!(paid_zero, TaoBalance::ZERO);
        assert_eq!(
            pallet_alpha_assets::AlphaBurned::<Test>::get(netuid_zero),
            zero_fee
        );
        assert_subnet_alpha_conserved(netuid_zero);
    });

    // 2. Terminal basket credit rollback leaves no 1-rao share-pool dust in TotalAlphaStaked.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_410);
        let owner_ck = U256::from(6_411);
        let val_hk = U256::from(6_412);
        let staker_ck = U256::from(6_413);
        add_network(NetUid::ROOT, 1, 0);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        root_register_ok(val_hk, staker_ck);
        register_ok_neuron(netuid, val_hk, staker_ck, 0);
        // Reserve below minimum liquidity (100 rao) at a valid price (~1.0) so quoting
        // held_after returns TerminalLiquidity -> Ok(None) and triggers rollback + recycle.
        crate::tests::mock::setup_reserves(
            netuid,
            TaoBalance::from(99u64),
            AlphaBalance::from(100u64),
        );
        assert_ok!(Swap::maybe_initialize_palswap(netuid, None));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &val_hk,
            &staker_ck,
            NetUid::ROOT,
            TaoBalance::from(1_000_000_000u64).to_u64().into(),
        );
        BasketShares::<Test>::insert(val_hk, 1_000u64);
        // Seed share pool with V = 3_000_000, D = 2_000_000 (1_000_000 -> 999_999 quoted).
        let init = AlphaBalance::from(2_000_000u64);
        let div = AlphaBalance::from(1_000_000u64);
        let pending = AlphaBalance::from(1_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(
            netuid,
            init.saturating_add(div).saturating_add(pending),
        ));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &val_hk, &staker_ck, netuid, init,
        );
        SubtensorModule::increase_stake_for_hotkey_on_subnet(&val_hk, netuid, div);
        SubtensorModule::enqueue_basket_deposit(&val_hk, netuid, pending);
        let staked_before = TotalAlphaStaked::<Test>::get(netuid);
        assert_subnet_alpha_conserved(netuid);

        let _ = SubtensorModule::settle_basket_deposits_for_test(&val_hk);
        assert_eq!(
            PendingBasketDeposits::<Test>::get(val_hk, netuid),
            AlphaBalance::ZERO
        );
        assert_eq!(
            pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid),
            pending
        );
        assert_eq!(TotalAlphaStaked::<Test>::get(netuid), staked_before);
        assert_subnet_alpha_conserved(netuid);
    });

    // 3. Missing SubnetOwnerHotkey recycles owner_cut instead of stranding it.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_420);
        let owner_ck = U256::from(6_421);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        SubnetOwnerHotkey::<Test>::remove(netuid);

        let owner_cut = AlphaBalance::from(123_456_789u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, owner_cut));
        PendingOwnerCut::<Test>::insert(netuid, owner_cut);
        assert_subnet_alpha_conserved(netuid);

        PendingOwnerCut::<Test>::insert(netuid, AlphaBalance::ZERO);
        SubtensorModule::distribute_emission(
            netuid,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
            owner_cut,
        );
        assert_eq!(
            pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid),
            owner_cut
        );
        assert_subnet_alpha_conserved(netuid);
    });

    // 4. Nonzero CKBurn apportions and recycles exact burn share with 0-rao conservation.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_430);
        let owner_ck = U256::from(6_431);
        let parent_hk = U256::from(6_432);
        let parent_ck = U256::from(6_433);
        let child_hk = U256::from(6_434);
        let child_ck = U256::from(6_435);
        add_network(NetUid::ROOT, 1, 0);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        SubtensorModule::set_tao_weight(0);
        SubtensorModule::set_ck_burn(u64::MAX / 2); // 50% CKBurn
        register_ok_neuron(netuid, parent_hk, parent_ck, 0);
        register_ok_neuron(netuid, child_hk, child_ck, 0);
        let stake = AlphaBalance::from(10_000_000_000u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(
            netuid,
            stake.saturating_add(stake),
        ));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &parent_hk, &parent_ck, netuid, stake,
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &child_hk, &child_ck, netuid, stake,
        );
        mock_set_children_no_epochs(netuid, &parent_hk, &[(u64::MAX, child_hk)]);

        let val_budget = AlphaBalance::from(1_000_000_001u64);
        SubtensorModule::resolve_to_alpha_out(SubtensorModule::mint_alpha(netuid, val_budget));
        PendingValidatorEmission::<Test>::insert(netuid, val_budget);
        assert_subnet_alpha_conserved(netuid);

        PendingValidatorEmission::<Test>::insert(netuid, AlphaBalance::ZERO);
        SubtensorModule::distribute_emission(
            netuid,
            AlphaBalance::ZERO,
            val_budget,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
        );
        assert!(pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid) > AlphaBalance::ZERO);
        assert_subnet_alpha_conserved(netuid);
    });

    // 5. Capped root takes the entire validator slot (0 local), and zero baseline gives 0 to root.
    new_test_ext(1).execute_with(|| {
        let owner_hk = U256::from(6_440);
        let owner_ck = U256::from(6_441);
        add_network(NetUid::ROOT, 1, 0);
        let netuid = add_dynamic_network_disable_commit_reveal(&owner_hk, &owner_ck);
        remove_owner_registration_stake(netuid);
        crate::tests::mock::setup_reserves(
            netuid,
            TaoBalance::from(1_000_000_000_000u64),
            AlphaBalance::from(1_000_000_000_000u64),
        );
        assert_ok!(Swap::maybe_initialize_palswap(netuid, None));

        // Capped case: set 1% validator weight while root TAO is small, then grow root TAO
        // so baseline_root > validator_cut (the real path that caps root at the validator slot).
        SubtensorModule::set_tao_weight(0);
        let val_w = u64::MAX / 100;
        let miner_w = u64::MAX - val_w;
        assert_ok!(SubtensorModule::do_set_subnet_emission_weights(
            netuid,
            vec![0, 1, 2, 3, 4],
            vec![0, 0, 0, val_w, miner_w],
        ));
        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(100_000_000_000_000u64));
        SubtensorModule::set_tao_weight(u64::MAX);
        let emit = BTreeMap::from([(netuid, U96F32::from_num(1_000_000_000u64))]);
        let credit = SubtensorModule::mint_tao(1_000_000_000u64.into());
        SubtensorModule::emit_to_subnets(&[netuid], &emit, credit, true);
        assert_eq!(
            PendingValidatorEmission::<Test>::get(netuid),
            AlphaBalance::ZERO
        );
        assert!(PendingRootAlphaDivs::<Test>::get(netuid) > AlphaBalance::ZERO);
        assert_subnet_alpha_conserved(netuid);

        // Zero-baseline case with tiny validator_w that truncates to 0 in Q32 while winning
        // 1 rao by largest remainder: root must receive 0 and local validators get that 1 rao.
        let root_before = PendingRootAlphaDivs::<Test>::get(netuid);
        let val_before = PendingValidatorEmission::<Test>::get(netuid);
        SubtensorModule::set_tao_weight(0);
        let tiny_val_w = (1u64 << 32) - 1; // < 2^32 so emission_weight_to_fixed == 0
        let w_big = (u64::MAX / 4) + 3_500_000_000;
        let w_last = u64::MAX - tiny_val_w - 3 * w_big;
        crate::SubnetEmissionWeights::<Test>::insert(
            netuid,
            SubtensorModule::emission_weights_to_vec([w_big, w_big, w_big, tiny_val_w, w_last]),
        );
        let credit2 = SubtensorModule::mint_tao(1_000_000_000u64.into());
        SubtensorModule::emit_to_subnets(&[netuid], &emit, credit2, true);
        assert_eq!(PendingRootAlphaDivs::<Test>::get(netuid), root_before);
        assert_eq!(
            PendingValidatorEmission::<Test>::get(netuid),
            val_before + AlphaBalance::from(1u64)
        );
        assert_subnet_alpha_conserved(netuid);
    });
}
