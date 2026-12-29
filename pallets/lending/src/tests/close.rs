//! `close_short` (spec section 6; invariants 3, 6 and 7), and the calls the pallet does not
//! have: no position of either side takes a top-up or a withdrawal.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, traits::GetCallName};
use pallet_subtensor::{SubnetAlphaIn, SubnetTAO, TotalStake};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Error, Event, HolderPositions, Positions, TotalPositions,
    math::buy_back_with_margin, positions::Fee,
};

fn close(who: U256, netuid: NetUid, max_tao_in: u64) -> frame_support::dispatch::DispatchResult {
    Lending::close_short(RuntimeOrigin::signed(who), netuid, max_tao_in)
}

/// Makes alpha scarce in the pool of `netuid`: the same TAO against a sixth of the alpha, so
/// the spot price is six times what it was.
fn pump(netuid: NetUid) {
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 6));
}

#[test]
fn a_close_settles_interest_buys_back_burns_and_refunds() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        step_lending(100);
        let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
        let tao_issued = tao_issuance();
        let author_before = balance(&U256::from(BLOCK_AUTHOR));
        let pool_before = pool_tao(netuid);
        let stake_before = TotalStake::<Test>::get().to_u64();
        // 100 blocks of interest at the base rate on the debt at the spot price. The
        // interest is burned as TAO.
        let interest = flat_interest(&opened, netuid, 2_000, 100).owed;
        System::reset_events();

        assert_ok!(close(alice(), netuid, quote.cost));

        assert!(interest > 0);
        assert_eq!(quote.interest, interest);
        let refund = opened.proceeds + opened.collateral - interest - quote.cost;
        assert_eq!(quote.refund, refund);
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author_before;
        assert!(author_fee > 0);
        // Net TAO the buy-back put into SubnetTAO, less what the open removed (`P`).
        let returned = quote.cost.saturating_sub(author_fee);
        let excess = returned.saturating_sub(opened.proceeds);
        let mut expected_events = vec![Event::InterestCharged {
            who: alice(),
            netuid,
            tao: interest,
            rate_bps: 2_000,
        }];
        if excess > 0 {
            expected_events.push(Event::ShortSqueezeBurned {
                who: alice(),
                netuid,
                tao: excess,
            });
        }
        expected_events.push(Event::PositionClosed {
            who: alice(),
            netuid,
            alpha: Q,
            cost: quote.cost,
            refund,
        });
        assert_eq!(lending_events(), expected_events);
        // The buy-back cost a little more than the sale paid: the round trip pays two fees.
        assert!(quote.cost > opened.proceeds);

        // Every record of the position is gone and custody is empty.
        assert!(position(alice(), netuid).is_none());
        assert!(!Lending::charge_is_scheduled(
            Side::Short,
            netuid,
            &alice(),
            opened.charge_by
        ));
        assert!(!Lending::end_is_scheduled(
            Side::Short,
            netuid,
            &alice(),
            opened.opened_at
        ));
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(
            balance(&alice()),
            START_BALANCE - interest - (quote.cost - opened.proceeds)
        );

        // Invariant 6: the alpha bought is burned, all of `q`, and no other alpha.
        assert_eq!(alpha_issuance(netuid), issued);
        // Invariant 7: interest and any squeeze excess left issuance. The holder's
        // buy-back fee went to the author; only min(returned, P) stayed in the pool.
        assert_eq!(tao_issuance(), tao_issued - interest - excess);
        assert_eq!(
            pool_tao(netuid),
            pool_before + returned.min(opened.proceeds)
        );
        assert_eq!(
            TotalStake::<Test>::get().to_u64(),
            stake_before + returned.min(opened.proceeds)
        );
        assert_invariants();
    });
}

#[test]
fn a_close_needs_a_position_and_a_signed_origin() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_noop!(close(alice(), netuid, u64::MAX), Error::<Test>::NoPosition);
        open_standard(alice(), netuid);
        assert_noop!(close(bob(), netuid, u64::MAX), Error::<Test>::NoPosition);
        assert_noop!(
            close(alice(), NetUid::from(77), u64::MAX),
            Error::<Test>::NoPosition
        );
        assert_noop!(
            Lending::close_short(RuntimeOrigin::root(), netuid, u64::MAX),
            DispatchError::BadOrigin
        );
        assert_ok!(close(alice(), netuid, u64::MAX));
        // The whole position closes: there is nothing left to close again.
        assert_noop!(close(alice(), netuid, u64::MAX), Error::<Test>::NoPosition);
    });
}

#[test]
fn a_close_respects_max_tao_in_to_the_rao() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let cost = Lending::quote_close_short(&alice(), netuid).unwrap().cost;
        assert_noop!(
            close(alice(), netuid, cost - 1),
            Error::<Test>::SlippageExceeded
        );
        assert_noop!(close(alice(), netuid, 0), Error::<Test>::SlippageExceeded);
        assert_ok!(close(alice(), netuid, cost));
        assert_invariants();
    });
}

#[test]
fn the_buy_back_cost_is_the_pool_formula_plus_the_margin() {
    for weight in [10, 30, 50, 70, 90] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            for q in [Q, 137 * RAO + 1, 3_333 * RAO] {
                let cost = Lending::buy_cost(netuid, q, Fee::Normal).unwrap();
                let tao_in = buy_back_with_margin(cost).unwrap();
                let bought =
                    SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(tao_in), false)
                        .unwrap()
                        .to_u64();
                assert!(
                    bought >= q,
                    "weight {weight} q {q}: the margined buy returned {bought}"
                );
            }
            assert_eq!(Lending::buy_cost(netuid, 0, Fee::Normal), Some(0));
            // The pool cannot sell all of its alpha, or more.
            assert_eq!(
                Lending::buy_cost(netuid, pool_alpha(netuid), Fee::Normal),
                None
            );
            assert_eq!(Lending::buy_cost(netuid, u64::MAX, Fee::Normal), None);
        });
    }
}

#[test]
fn closes_trade_on_weighted_pools_as_the_swap_does() {
    for weight in [10, 30, 50, 70, 90] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            uncap(netuid);
            let issued = alpha_issuance(netuid);
            let pool = pool_alpha(netuid);
            open_min(alice(), netuid, Q);
            let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
            System::reset_events();
            assert_ok!(close(alice(), netuid, quote.cost));
            // The quote is the close, to the rao, and exactly `q` left the pool again.
            assert_eq!(
                last_event(),
                Event::PositionClosed {
                    who: alice(),
                    netuid,
                    alpha: Q,
                    cost: quote.cost,
                    refund: quote.refund,
                },
                "weight {weight}"
            );
            assert_eq!(alpha_issuance(netuid), issued);
            assert_eq!(pool_alpha(netuid), pool);
            assert_invariants();
        });
    }
}

#[test]
fn a_close_that_holdings_cannot_pay_is_insolvent() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        pump(netuid);
        let cost = Lending::buy_cost(netuid, Q, Fee::Normal).unwrap();
        assert!(cost > pos.proceeds + pos.collateral);
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::CloseInsolvent
        );
        // The caller's own bound is checked first.
        assert_noop!(
            close(alice(), netuid, cost - 1),
            Error::<Test>::SlippageExceeded
        );
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(Error::<Test>::CloseInsolvent.into())
        );
        // The collateral is fixed at the open: nothing makes the close payable but the
        // price. When it comes back, the close works.
        assert_eq!(position(alice(), netuid), Some(pos));
        set_spot(netuid, 0.1);
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_invariants();
    });
}

// A close pays from custody alone: the sale TAO and the collateral. The free balance of the
// holder is never drawn on, and a price above what custody can pay never defaults the
// short. Only collateral that runs out with interest due does.
#[test]
fn a_price_rise_neither_takes_from_the_holder_nor_defaults_the_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        pump(netuid);
        let cost = Lending::buy_cost(netuid, Q, Fee::Normal).unwrap();
        let gap = cost - pos.proceeds - pos.collateral;
        // The holder could pay the gap from the free balance: the close is refused all the
        // same, and takes nothing.
        let free = balance(&alice());
        assert!(free > gap);
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::CloseInsolvent
        );
        assert_eq!(balance(&alice()), free);

        // The check-ups at this price charge interest and nothing else: the short stays
        // open and owes all of `q`.
        System::reset_events();
        run_lending_to(1 + 3 * 1_800);
        let after = position(alice(), netuid).unwrap();
        assert_eq!(after.q, Q);
        assert_eq!(after.proceeds, pos.proceeds);
        assert!(after.collateral > 0 && after.collateral < pos.collateral);
        let events = lending_events();
        assert_eq!(events.len(), 3);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::InterestCharged { .. }))
        );
        assert_eq!(balance(&alice()), free);
        assert_invariants();
    });
}

#[test]
fn a_close_the_pool_cannot_fill_at_any_price_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // Less alpha in the pool than the short owes.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(Q / 2));
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::SlippageExceeded
        );
    });
}

#[test]
fn a_profitable_close_pays_from_the_proceeds_alone() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // The price falls: twice the alpha against the same TAO.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        let cost =
            buy_back_with_margin(Lending::buy_cost(netuid, Q, Fee::Normal).unwrap()).unwrap();
        assert!(cost < pos.proceeds);
        assert_ok!(close(alice(), netuid, u64::MAX));
        // The holder keeps the collateral and the difference: the short's profit.
        // The difference is after the safety margin.
        assert_eq!(balance(&alice()), START_BALANCE + pos.proceeds - cost);
        assert_invariants();
    });
}

#[test]
fn a_close_works_with_shorting_off() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_invariants();
    });
}

#[test]
fn a_close_is_refused_while_the_subnet_dissolves() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::DissolutionInProgress
        );
        // The dissolution check comes before the position: no short, same answer.
        assert_noop!(
            close(bob(), netuid, u64::MAX),
            Error::<Test>::DissolutionInProgress
        );
    });
}

#[test]
fn there_is_no_top_up_and_no_withdrawal_for_either_side() {
    // A position is opened and then ends. The pallet has an open and a close for each
    // product and its root setters, and no other call: none adds to or takes from an open
    // position.
    let mut calls = crate::Call::<Test>::get_call_names().to_vec();
    calls.sort_unstable();
    assert_eq!(
        calls,
        vec![
            "close_buy_long",
            "close_buy_long_v2",
            "close_long",
            "close_short",
            "open_buy_long",
            "open_long",
            "open_short",
            "open_short_with_root_stake",
            "set_is_buy_longing_enabled",
            "set_is_longing_enabled",
            "set_is_shorting_enabled",
            "set_lending_params",
            "set_long_params",
            "set_long_yield_per_root_proportion",
            "set_max_positions_per_holder",
            "set_short_funding",
            "set_short_params",
            "set_short_yield_per_root_proportion",
        ]
    );
    // The top-up calls and the work-budget setter of earlier designs are gone, by name.
    for gone in [
        "add_collateral",
        "add_long_collateral",
        "add_long_interest",
        "set_work_budgets",
    ] {
        assert!(!calls.contains(&gone), "{gone}");
    }
    // The user calls are 0 to 3 and the root calls 10 to 15: no index is left for another.
    let indexed = |call: crate::Call<Test>| codec::Encode::encode(&call)[0];
    assert_eq!(
        [
            indexed(crate::Call::open_short {
                netuid: NetUid::ROOT,
                q: 0,
                collateral: 0,
                min_tao_out: 0
            }),
            indexed(crate::Call::close_short {
                netuid: NetUid::ROOT,
                max_tao_in: 0
            }),
            indexed(crate::Call::open_long {
                netuid: NetUid::ROOT,
                lifted_tao: 0,
                collateral_alpha: 0,
                hotkey: alice()
            }),
            indexed(crate::Call::close_long {
                netuid: NetUid::ROOT
            }),
        ],
        [0, 1, 2, 3]
    );
}

#[test]
fn the_collateral_of_a_short_only_falls_and_only_by_its_interest() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        // Three charges: each takes the interest from the collateral, and nothing adds to
        // it.
        let mut collateral = opened.collateral;
        for charge in 1..=3u64 {
            System::reset_events();
            run_lending_to(1 + charge * 1_800);
            let pos = position(alice(), netuid).unwrap();
            let Event::InterestCharged { tao, .. } = last_event() else {
                panic!("the charge ran");
            };
            assert_eq!(pos.collateral, collateral - tao);
            assert_eq!((pos.q, pos.proceeds), (opened.q, opened.proceeds));
            collateral = pos.collateral;
        }
        assert!(collateral < opened.collateral);
        assert_invariants();
    });
}

/// Lowers the pool's TAO reserve until buying `q` back costs between 1 rao and the
/// existential deposit. Returns that cost.
fn buyback_below_deposit(netuid: NetUid, q: u64, fee: Fee) -> u64 {
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(POOL_ALPHA));
    let mut low = 1u64;
    let mut high = POOL_TAO;
    while low <= high {
        let mid = low + (high - low) / 2;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(mid));
        match Lending::buy_cost(netuid, q, fee) {
            Some(cost) if (1..EXISTENTIAL_DEPOSIT).contains(&cost) => return cost,
            Some(cost) if cost >= EXISTENTIAL_DEPOSIT => high = mid.saturating_sub(1),
            _ => low = mid.saturating_add(1),
        }
        if mid == 0 || mid == POOL_TAO {
            break;
        }
    }
    panic!("no pool makes the buy-back cost 1..{EXISTENTIAL_DEPOSIT} rao");
}

#[test]
fn a_buy_back_cheaper_than_the_existential_deposit_closes_and_expires() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let formula = buyback_below_deposit(netuid, Q, Fee::Normal);
        assert!((1..EXISTENTIAL_DEPOSIT).contains(&formula));
        let cost = buy_back_with_margin(formula).unwrap();
        let before = balance(&alice());
        let custody_account = custody(alice(), netuid);
        assert!(balance(&custody_account) > cost);
        System::reset_events();

        assert_ok!(close(alice(), netuid, cost));

        let Event::PositionClosed {
            alpha,
            cost: paid,
            refund,
            ..
        } = last_event()
        else {
            panic!("the close paid the buy-back and refunded the rest");
        };
        assert_eq!((alpha, paid), (Q, cost));
        assert!(refund > 0);
        assert_eq!(balance(&alice()), before + refund);
        assert_eq!(balance(&custody_account), 0);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });

    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_duration_blocks: 7_200,
                ..crate::ShortParamsStore::<Test>::get()
            }
        ));
        // The block before the expiry. Interest up to here is charged at the
        // open's price; the buy-back then sees a pool where it costs less than
        // the existential deposit, and no further interest is due.
        run_lending_to(7_200);
        let mut pos = position(alice(), netuid).unwrap();
        pos.accrual.seen = DebtIndexes::<Test>::get(netuid).unwrap().sums;
        Positions::<Test>::insert(netuid, alice(), pos);
        let formula = buyback_below_deposit(netuid, Q, Fee::None);
        assert!((1..EXISTENTIAL_DEPOSIT).contains(&formula));
        let cost = buy_back_with_margin(formula).unwrap();
        let before = balance(&alice());
        System::reset_events();

        run_lending_to(7_201);

        let expired: Vec<_> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::ShortExpired {
                    alpha_bought,
                    tao_spent,
                    refund,
                    ..
                } => Some((alpha_bought, tao_spent, refund)),
                _ => None,
            })
            .collect();
        assert_eq!(expired.len(), 1);
        assert_eq!((expired[0].0, expired[0].1), (Q, cost));
        assert!(expired[0].2 > 0);
        assert_eq!(balance(&alice()), before + expired[0].2);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn a_high_price_pool_and_a_pumped_pool_close_within_the_dust_limit() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        // 50,000 TAO against 1 alpha: 50,000 TAO per alpha, above 32,767.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(RAO));
        begin_block_on(netuid);
        assert!(spot(netuid).to_num::<f64>() > 32_767.0);
        let q = 300_000;
        let quote = Lending::quote_open_short(netuid, q).unwrap();
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            q,
            quote.min_collateral,
            0
        ));
        let preview = Lending::quote_close_short(&alice(), netuid).unwrap();
        assert_eq!(
            preview.cost,
            buy_back_with_margin(Lending::buy_cost(netuid, q, Fee::Normal).unwrap()).unwrap()
        );
        System::reset_events();
        let issued = alpha_issuance(netuid);
        assert_ok!(close(alice(), netuid, preview.cost));
        let Event::PositionClosed { alpha, cost, .. } = last_event() else {
            panic!("the close ran");
        };
        assert_eq!(cost, preview.cost);
        assert_eq!(alpha, q);
        let burned = issued - alpha_issuance(netuid);
        assert_eq!(burned, q, "the buy-back burned {burned} of {q}");
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });

    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        // Collateral enough that the buy-back is still payable after the price
        // is driven up. The buy-back is large; the formula, not a search, prices it.
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            2_000 * RAO,
            0
        ));
        pump(netuid);
        let preview = Lending::quote_close_short(&alice(), netuid).unwrap();
        assert_eq!(
            preview.cost,
            buy_back_with_margin(Lending::buy_cost(netuid, Q, Fee::Normal).unwrap()).unwrap()
        );
        System::reset_events();
        let issued = alpha_issuance(netuid);
        assert_ok!(close(alice(), netuid, preview.cost));
        let Event::PositionClosed { alpha, cost, .. } = last_event() else {
            panic!("the close ran");
        };
        assert_eq!(cost, preview.cost);
        assert_eq!(alpha, Q);
        let burned = issued - alpha_issuance(netuid);
        assert_eq!(burned, Q, "the buy-back burned {burned} of {Q}");
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn a_surplus_sent_to_custody_goes_back_to_the_holder_at_the_close() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // Anyone can send TAO to a custody account. The books do not count it.
        fund(&custody(alice(), netuid), 5 * RAO);
        assert_ok!(Lending::do_try_state());
        let cost =
            buy_back_with_margin(Lending::buy_cost(netuid, Q, Fee::Normal).unwrap()).unwrap();
        System::reset_events();
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_eq!(
            last_event(),
            Event::PositionClosed {
                who: alice(),
                netuid,
                alpha: Q,
                cost,
                refund: pos.proceeds + pos.collateral + 5 * RAO - cost,
            }
        );
        assert_invariants();
    });
}

#[test]
fn mint_and_lift_covers_restore_r_without_positive_round_trip_flow() {
    use crate::{ShortFlowOpened, ShortFunding, types::ShortKind};
    use pallet_subtensor::{FlowNet, MONTH_BLOCKS};
    use substrate_fixed::types::{I96F32, U64F64};

    for kind in [ShortKind::Mint, ShortKind::Lift] {
        for delay in [0, MONTH_BLOCKS] {
            new_test_ext().execute_with(|| {
                ShortFunding::<Test>::put(kind);
                let net = lending_subnet();
                SubtensorModule::start_flow();
                open_standard(alice(), net);
                let proceeds = position(alice(), net).unwrap().proceeds;
                let (n, u, r) = SubtensorModule::credited_flow(net);
                // Short open debits both `proceeds` and the block-author alpha-fee swap outflow.
                assert!(n <= -i128::from(proceeds));
                assert_eq!(u, U64F64::default());
                assert_eq!(r, I96F32::from_num(n));
                let now = System::block_number() + delay;
                System::set_block_number(now);
                let debit = SubtensorModule::credited_flow(net).0;
                assert!(debit < 0);
                assert_ok!(close(alice(), net, u64::MAX));
                assert!(!ShortFlowOpened::<Test>::contains_key(net, alice()));
                let (after, reported_u, credit) = SubtensorModule::credited_flow(net);
                // Closing restores R: covers credit N but do not enter reported U.
                assert_eq!(reported_u, U64F64::default());
                assert!(after > debit);
                assert!(after <= 0);
                assert_eq!(credit, I96F32::from_num(after));
                assert_eq!(FlowNet::<Test>::get(net), after);
                // Cover credit is capped at the remaining opening debit, so a round
                // trip cannot leave positive credited flow from the cover alone.
                assert!(credit <= I96F32::default());
                // Pending covers become live for the OI cap on the following block.
                System::set_block_number(now + 1);
                let pending = SubtensorModule::pending_short_covers(net);
                assert!(pending > 0);
                assert!(u128::from(pending) <= (-debit) as u128);
                System::set_block_number(now + MONTH_BLOCKS);
                let (matured, left, _) = SubtensorModule::credited_flow(net);
                let d = (-0.5_f64).exp();
                let aged = SubtensorModule::pending_short_covers(net);
                assert_eq!(left, U64F64::default());
                // Covers keep decaying for the OI cap even though they no longer enter U.
                assert!(aged < pending);
                assert!(aged as f64 > pending as f64 * d * d * d * 0.9);
                assert!((matured as f64 - (after as f64 * d)).abs() < 2.0);
                assert!(matured as f64 > debit as f64 * d);
                for day in 1..=900 {
                    System::set_block_number(now + day * (MONTH_BLOCKS / 30));
                    assert!(SubtensorModule::credited_flow(net).2 <= I96F32::default());
                }
                System::set_block_number(now + 90 * MONTH_BLOCKS);
                assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
                assert_eq!(SubtensorModule::pending_short_covers(net), 0);
            });
        }
    }
}

#[test]
fn default_buy_backs_leave_pending_cover_mass_for_both_funding_modes() {
    use crate::{ShortFlowOpened, ShortFunding, types::ShortKind};
    use substrate_fixed::types::{I96F32, U64F64};

    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            ShortFunding::<Test>::put(kind);
            let net = lending_subnet();
            SubtensorModule::start_flow();
            open_standard(alice(), net);
            let opened = position(alice(), net).unwrap();
            let at = short_charge_block(alice(), net);
            let due = flat_interest(&opened, net, 2_000, at - 1).owed;
            leave_collateral(alice(), net, due / 2);
            run_lending_to(at);
            assert!(position(alice(), net).is_none());
            assert!(!ShortFlowOpened::<Test>::contains_key(net, alice()));
            let (net_flow, reported_u, credit) = SubtensorModule::credited_flow(net);
            assert!(net_flow <= 0);
            // Covers remain for the OI cap but do not enter reported U or R.
            assert_eq!(reported_u, U64F64::default());
            assert_eq!(credit, I96F32::from_num(net_flow));
            step_lending(1);
            assert!(SubtensorModule::pending_short_covers(net) > 0);
        });
    }
}

#[test]
fn minimum_interest_and_pending_covers_limit_consecutive_short_churn() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let net = lending_subnet();
        SubtensorModule::start_flow();
        let open = || {
            Lending::open_short(
                RuntimeOrigin::signed(alice()),
                net,
                1200 * RAO,
                COLLATERAL,
                0,
            )
        };
        for _ in 0..4 {
            assert_ok!(open());
            let quote = Lending::quote_close_short(&alice(), net).unwrap();
            assert!(quote.interest > 0);
            let before = SubtensorModule::credited_flow(net).2;
            assert_ok!(close(alice(), net, u64::MAX));
            // Closing restores credited flow; pending covers still consume OI-cap room.
            assert!(SubtensorModule::credited_flow(net).2 > before);
            step_lending(1);
            assert!(Lending::short_cap_counted(net) > 0);
        }
        assert_noop!(open(), Error::<Test>::ShortInterestCapExceeded);
        pallet_subtensor::FlowPendingCoverBps::<Test>::put(0);
        pallet_subtensor::FlowShortMinHold::<Test>::put(0);
        assert_ok!(open());
        assert_eq!(
            Lending::quote_close_short(&alice(), net).unwrap().interest,
            0
        );
    });
}

#[test]
fn a_short_round_trip_leaves_credited_flow_unchanged() {
    use crate::{ShortFunding, types::ShortKind};

    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            ShortFunding::<Test>::put(kind);
            let net = lending_subnet();
            SubtensorModule::start_flow();
            let credited = || SubtensorModule::credited_flow(net).2.to_num::<i128>();
            let before = credited();

            open_standard(alice(), net);
            let proceeds = i128::from(position(alice(), net).unwrap().proceeds);
            assert!(credited() <= before - proceeds, "an open short lowers R");

            assert_ok!(close(alice(), net, u64::MAX));
            // Only the author's share of the opening swap fee (about 0.05%) really left.
            let lost = before - credited();
            assert!(
                (0..=proceeds / 1_000).contains(&lost),
                "{kind:?}: a round trip of {proceeds} rao moved R by -{lost}"
            );
        });
    }
}

#[test]
fn maciej_1_closed_shorts_pending_covers_count_in_oi_cap_never_in_short_rate_bps() {
    new_test_ext().execute_with(|| {
        let net = lending_subnet();
        SubtensorModule::start_flow();
        let lending = crate::LendingParamsStore::<Test>::get();
        let short = crate::ShortParamsStore::<Test>::get();
        let rate_before = Lending::short_rate_bps(net, &lending, &short);

        open_standard(alice(), net);
        assert_ok!(close(alice(), net, u64::MAX));
        // Advance to next block so pending_short_covers is live and ShortClosedCountedThisBlock is cleared.
        step_lending(1);
        let pending = SubtensorModule::pending_short_covers(net);
        assert!(pending > 0);
        // OI cap counts pending covers, but short_rate_bps utilisation does NOT.
        assert_eq!(Lending::short_cap_counted(net), u128::from(pending));
        assert_eq!(Lending::short_utilisation_counted(net), 0);
        assert_eq!(Lending::short_rate_bps(net, &lending, &short), rate_before);
    });
}

#[test]
fn audit_2_short_open_uses_flow_borrow_out_without_shrinking_unmatured_u() {
    use crate::{ShortFunding, types::ShortKind};
    use substrate_fixed::types::U64F64;
    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            ShortFunding::<Test>::put(kind);
            let net = lending_subnet();
            SubtensorModule::start_flow();
            // Seed pending unmatured stake U > 0 on the subnet.
            assert_ok!(SubtensorModule::add_stake(
                RuntimeOrigin::signed(bob()),
                long_hotkey(),
                net,
                TaoBalance::from(50 * RAO),
            ));
            let (n_before, u_before, r_before) = SubtensorModule::credited_flow(net);
            assert!(u_before > U64F64::default());

            // Opening a short must debit FlowNet immediately (dropping R) and leave U.withheld
            // unchanged (not retired by the short sale).
            open_standard(alice(), net);
            let proceeds = position(alice(), net).unwrap().proceeds;
            let (n_after, u_after, r_after) = SubtensorModule::credited_flow(net);
            assert!(n_after <= n_before - i128::from(proceeds));
            assert!(r_after < r_before);
            // U.withheld must NOT drop by `proceeds` (only the tiny ~0.05% block-author fee swap
            // outflow can retire at most ~0.05% of proceeds).
            let u_drop = (u_before.to_num::<f64>() - u_after.to_num::<f64>()).abs();
            assert!(
                u_drop < (proceeds as f64) * 0.01,
                "short open retired U.withheld: drop={u_drop}, proceeds={proceeds}"
            );
        });
    }
}
