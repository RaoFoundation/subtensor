//! Lift-funded shorts, the default kind, and the root switch between them and minted shorts.
//!
//! A lift-funded open lifts `q` alpha and `L = floor(q * T / R)` TAO out of the pool, in its
//! ratio, and sells the `q` alpha back into it. Custody holds `C + P + L`; `L` is the
//! pool's. Every end (a close, an expiry, a default, a dissolution) puts `L` back into the
//! pool, and the alpha a buy-back buys goes back into the pool's reserve. Nothing is minted
//! or burned, so alpha issuance (what the halving reads) does not move.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use codec::Encode;
use frame_support::{
    assert_noop, assert_ok,
    storage::unhashed,
    traits::{Hooks, StorageVersion},
};
use pallet_subtensor::{SubnetAlphaIn, SubnetMovingPrice, SubnetTAO, TotalStake};
use pallet_subtensor_swap::FeeRate;
use sp_core::U256;
use sp_runtime::DispatchError;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Event, Positions, ResidualAlpha, ShortFunding, ShortSettleAlpha, ShortSettlePrice,
    math::{mul_div_floor, value_floor},
    types::{Accrual, Position, ShortKind},
};

/// `L = floor(q * T / R)` on the pool of `netuid` as it is now.
fn lift_for(netuid: NetUid, q: u64) -> u64 {
    (u128::from(q) * u128::from(pool_tao(netuid)) / u128::from(pool_alpha(netuid))) as u64
}

fn set_funding(kind: ShortKind) {
    assert_ok!(Lending::set_short_funding(RuntimeOrigin::root(), kind));
}

fn close(who: U256, netuid: NetUid) {
    assert_ok!(Lending::close_short(
        RuntimeOrigin::signed(who),
        netuid,
        u64::MAX
    ));
}

fn total_stake() -> u64 {
    TotalStake::<Test>::get().to_u64()
}

/// What a dissolution owes for `q`: `floor(floor(q * price) * alpha / (alpha - q))`.
fn settle_owed(q: u64, price: U64F64, alpha: u64) -> u64 {
    mul_div_floor(
        u128::from(value_floor(q, price)),
        u128::from(alpha),
        u128::from(alpha - q),
    )
    .map(|owed| owed.try_into().unwrap())
    .unwrap()
}

fn settled(events: &[Event<Test>]) -> Vec<(U256, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ShortSettledOnDissolution {
                who, paid, refund, ..
            } => Some((*who, *paid, *refund)),
            _ => None,
        })
        .collect()
}

// (a) A lift-funded open and close: the lift is in the pool's ratio, custody holds
// `C + P + L`, nothing is minted, and the close returns both the alpha and `L` to the pool.
#[test]
fn a_lift_funded_short_lifts_sells_and_closes_back_into_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Lift);
        let issued = alpha_issuance(netuid);
        let tao_issued = tao_issuance();
        let (tao_before, alpha_before) = (pool_tao(netuid), pool_alpha(netuid));
        let stake_before = total_stake();
        let lifted = lift_for(netuid, Q);
        assert_eq!(lifted, LIFT);
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        System::reset_events();

        open_standard(alice(), netuid);

        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.kind, ShortKind::Lift);
        assert_eq!(
            (pos.q, pos.lifted_tao, pos.proceeds, pos.collateral),
            (Q, lifted, quote.proceeds, COLLATERAL)
        );
        assert_eq!(
            balance(&custody(alice(), netuid)),
            COLLATERAL + pos.proceeds + lifted
        );
        // `L` is not the holder's: it does not count in what the short holds.
        assert_eq!(pos.holdings(), u128::from(COLLATERAL + pos.proceeds));
        assert_eq!(
            lending_events(),
            vec![
                Event::ShortLifted {
                    who: alice(),
                    netuid,
                    lifted_tao: lifted,
                    lifted_alpha: Q,
                },
                Event::PositionOpened {
                    who: alice(),
                    netuid,
                    q: Q,
                    proceeds: pos.proceeds,
                    collateral: COLLATERAL,
                },
            ]
        );
        // Nothing minted: alpha issuance and TAO issuance are where they were.
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(tao_issuance(), tao_issued);
        // The pool lost `L` and the proceeds, and the sale fee its author was paid.
        assert!(pool_tao(netuid) <= tao_before - lifted - pos.proceeds);
        assert_eq!(
            stake_before - total_stake(),
            tao_before - pool_tao(netuid),
            "the stake total follows the reserve"
        );
        assert_eq!(books(netuid), (Q, 0, pos.proceeds));
        assert_invariants();

        step_lending(10);
        let holder = balance(&alice());
        let custody_held = balance(&custody(alice(), netuid));
        System::reset_events();
        close(alice(), netuid);

        let events = lending_events();
        let Some(Event::PositionClosed { cost, refund, .. }) = events.last().cloned() else {
            panic!("{events:?}");
        };
        assert!(events.contains(&Event::ShortLiftReturned {
            who: alice(),
            netuid,
            lifted_tao: lifted,
            alpha_returned: Q,
        }));
        // The holder gets custody less the buy-back and `L`, and never `L`.
        assert_eq!(balance(&alice()), holder + refund);
        let interest: u64 = events
            .iter()
            .map(|event| match event {
                Event::InterestCharged { tao, .. } => *tao,
                _ => 0,
            })
            .sum();
        assert_eq!(refund + cost + lifted + interest, custody_held);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(ResidualAlpha::<Test>::get(netuid), 0);
        // Still nothing minted or burned, and the pool is back where it started, less the
        // swap fees of the two trades and plus the buy-back's safety margin.
        assert_eq!(alpha_issuance(netuid), issued);
        assert!(pool_tao(netuid).abs_diff(tao_before) < tao_before / 1_000);
        assert!(pool_alpha(netuid).abs_diff(alpha_before) < alpha_before / 1_000);
        assert_eq!(
            i128::from(total_stake()) - i128::from(stake_before),
            i128::from(pool_tao(netuid)) - i128::from(tao_before),
            "the stake total follows the reserve"
        );
        assert_invariants();
    });
}

// (a) With no block author the swap fees are burned, and a lift-funded short still leaves
// alpha issuance unchanged.
#[test]
fn without_a_block_author_a_lift_funded_short_mints_nothing() {
    new_test_ext().execute_with(|| {
        AuthorKnown::set(false);
        let netuid = lending_subnet();
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        step_lending(5);
        close(alice(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        assert_invariants();
    });
}

// (a) With no swap fee the close is the exact inverse of the open: the pool is restored.
#[test]
fn with_no_fee_a_lift_funded_close_restores_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        FeeRate::<Test>::insert(netuid, 0);
        let (tao_before, alpha_before) = (pool_tao(netuid), pool_alpha(netuid));
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // The sale left the pool with all of its alpha and `T - L - P` TAO.
        assert_eq!(pool_alpha(netuid), alpha_before);
        assert_eq!(pool_tao(netuid), tao_before - pos.lifted_tao - pos.proceeds);
        System::reset_events();
        close(alice(), netuid);
        let Some(Event::PositionClosed { cost, .. }) = lending_events().last().cloned() else {
            panic!();
        };
        // The pool gets back the buy-back's cost and `L`, and its alpha: only the buy-back's
        // margin and rounding are left in it.
        assert_eq!(pool_tao(netuid), tao_before - pos.proceeds + cost);
        assert!(pool_tao(netuid) >= tao_before);
        assert!(pool_tao(netuid) - tao_before < tao_before / 10_000);
        assert!(pool_alpha(netuid) >= alpha_before - 1);
        assert!(pool_alpha(netuid).abs_diff(alpha_before) < alpha_before / 10_000);
        assert_invariants();
    });
}

// (b) A minted short, with the switch at Mint: it mints `q`, its custody holds `C + P`, and
// its close burns what it buys back.
#[test]
fn with_the_switch_at_mint_a_short_mints_and_burns() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_funding(ShortKind::Mint);
        let issued = alpha_issuance(netuid);
        System::reset_events();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!((pos.kind, pos.lifted_tao), (ShortKind::Mint, 0));
        assert_eq!(
            balance(&custody(alice(), netuid)),
            COLLATERAL + pos.proceeds
        );
        assert_eq!(alpha_issuance(netuid), issued + Q);
        assert!(
            !lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortLifted { .. }))
        );
        assert_invariants();
        step_lending(10);
        System::reset_events();
        close(alice(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        assert!(
            !lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortLiftReturned { .. }))
        );
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

// (c) The switch changes new opens only: each open short ends by the kind it opened with.
#[test]
fn a_switch_flip_leaves_each_open_short_its_own_kind() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        System::reset_events();
        set_funding(ShortKind::Mint);
        assert_eq!(
            lending_events(),
            vec![Event::ShortFundingSet {
                kind: ShortKind::Mint
            }]
        );
        assert_eq!(position(alice(), netuid).unwrap().kind, ShortKind::Lift);
        step_lending(1);
        open_standard(bob(), netuid);
        assert_eq!(position(bob(), netuid).unwrap().kind, ShortKind::Mint);
        assert_eq!(alpha_issuance(netuid), issued + Q);
        set_funding(ShortKind::Lift);
        step_lending(1);
        open_standard(carol(), netuid);
        let carol_pos = position(carol(), netuid).unwrap();
        assert_eq!(carol_pos.kind, ShortKind::Lift);
        assert!(carol_pos.lifted_tao > 0);
        assert_eq!(position(bob(), netuid).unwrap().lifted_tao, 0);
        assert_eq!(books(netuid).0, 3 * Q);
        assert_invariants();

        // The minted short burns at its close although the switch is at Lift now.
        step_lending(10);
        close(bob(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        // The lift-funded shorts return their lifts although the switch was at Mint
        // in between.
        let alice_pos = position(alice(), netuid).unwrap();
        System::reset_events();
        set_funding(ShortKind::Mint);
        close(alice(), netuid);
        assert!(lending_events().contains(&Event::ShortLiftReturned {
            who: alice(),
            netuid,
            lifted_tao: alice_pos.lifted_tao,
            alpha_returned: Q,
        }));
        close(carol(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

// (d) A dissolution with both kinds open: each owes its buy-back at the settlement average;
// a lift-funded short also pays its `L` into the pot, first. Each pays at most custody.
#[test]
fn a_dissolution_settles_mixed_shorts_and_a_lift_funded_one_pays_its_lift() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        set_funding(ShortKind::Mint);
        step_lending(1);
        open_standard(bob(), netuid);
        let lifted = position(alice(), netuid).unwrap();
        let minted = position(bob(), netuid).unwrap();
        assert_eq!(
            (lifted.kind, minted.kind),
            (ShortKind::Lift, ShortKind::Mint)
        );
        step_lending(1);
        flag(netuid);
        let price = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let owed = settle_owed(Q, price, alpha);
        let pot_before = pool_tao(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        let all = settled(&events);
        assert_eq!(all.len(), 2);
        for (who, paid, refund) in all {
            if who == alice() {
                assert_eq!(paid, owed + lifted.lifted_tao);
                assert_eq!(paid + refund, lifted.custody_books());
            } else {
                assert_eq!(paid, owed);
                assert_eq!(paid + refund, minted.custody_books());
            }
        }
        assert!(events.contains(&Event::ShortLiftReturned {
            who: alice(),
            netuid,
            lifted_tao: lifted.lifted_tao,
            alpha_returned: 0,
        }));
        assert_eq!(done.paid_into_pot, 2 * owed + lifted.lifted_tao);
        assert_eq!(pool_tao(netuid), pot_before + done.paid_into_pot);
        assert!(Positions::<Test>::iter_prefix(netuid).next().is_none());
    });
}

// (d) A lift-funded short whose custody cannot pay `L + owed` pays all of custody, its `L`
// first, and the holder gets nothing.
#[test]
fn a_dissolution_caps_a_lift_funded_payment_at_custody() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        step_lending(1);
        flag(netuid);
        // The settlement average is far above the price: the debt is more than custody.
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(10));
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done.paid_into_pot, pos.custody_books());
        assert_eq!(
            settled(&lending_events()),
            vec![(alice(), pos.custody_books(), 0)]
        );
        assert!(lending_events().contains(&Event::ShortLiftReturned {
            who: alice(),
            netuid,
            lifted_tao: pos.lifted_tao,
            alpha_returned: 0,
        }));
    });
}

// (d) The stakers stay whole: on a pool nothing moved after the open, the settlement of a
// lift-funded short puts the pool's TAO back where it was before the open, with the alpha
// reserve untouched. `owed` at the post-open price is the exact buy-back cost, which is
// the proceeds, and `L + P` is what the open took.
#[test]
fn a_dissolution_of_a_lift_funded_short_on_an_unmoved_pool_leaves_the_stakers_whole() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        FeeRate::<Test>::insert(netuid, 0);
        let (tao_before, alpha_before) = (pool_tao(netuid), pool_alpha(netuid));
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pool_alpha(netuid), alpha_before);
        // The slow average is the price the open left, read at the first block after it.
        SubnetMovingPrice::<Test>::insert(netuid, I96F32::saturating_from_num(spot(netuid)));
        step_lending(1);
        assert_eq!(ShortSettleAlpha::<Test>::get(netuid), Some(alpha_before));
        flag(netuid);
        let done = settle_now(netuid);
        let after = pool_tao(netuid);
        // Rounding of the fixed-point price and of the two floors is the only gap, and it
        // is below a millionth of a TAO.
        assert!(
            after.abs_diff(tao_before) < 1_000,
            "pot {after} before {tao_before} paid {} proceeds {} lifted {}",
            done.paid_into_pot,
            pos.proceeds,
            pos.lifted_tao
        );
        assert_eq!(pool_alpha(netuid), alpha_before);
    });
}

// (e) The halving reads alpha issuance: a lift-funded short does not move it, a minted
// short does, by `q`.
#[test]
fn the_halving_count_sees_minted_shorts_only() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let issued = alpha_issuance(netuid);
        let emission = SubtensorModule::get_block_emission_for_issuance(issued).unwrap();
        open_standard(alice(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(
            SubtensorModule::get_block_emission_for_issuance(alpha_issuance(netuid)).unwrap(),
            emission
        );
        set_funding(ShortKind::Mint);
        step_lending(1);
        open_standard(bob(), netuid);
        assert_eq!(alpha_issuance(netuid), issued + Q);
        step_lending(10);
        close(alice(), netuid);
        assert_eq!(alpha_issuance(netuid), issued + Q);
        close(bob(), netuid);
        assert_eq!(alpha_issuance(netuid), issued);
    });
}

// (f) The default of a lift-funded short: what the proceeds buy back goes into the alpha
// reserve, `L` and every unspent rao go into the pool, nothing is residual and the holder
// gets nothing.
#[test]
fn a_lift_funded_default_returns_its_lift_and_leaves_no_residual() {
    for pump in [false, true] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet();
            open_standard(alice(), netuid);
            if pump {
                // The price rose fourfold: the proceeds buy back only part of `q`.
                SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 2));
                SubnetTAO::<Test>::insert(netuid, TaoBalance::from(pool_tao(netuid) * 2));
            }
            leave_collateral(alice(), netuid, 1);
            let pos = position(alice(), netuid).unwrap();
            let issued = alpha_issuance(netuid);
            let holder = balance(&alice());
            let pool_before = pool_tao(netuid);
            System::reset_events();
            run_lending_to(short_charge_block(alice(), netuid));

            let events = lending_events();
            let defaulted = events
                .iter()
                .find_map(|event| match event {
                    Event::ShortDefaulted {
                        alpha_bought,
                        tao_spent,
                        tao_to_pool,
                        residual_alpha,
                        ..
                    } => Some((*alpha_bought, *tao_spent, *tao_to_pool, *residual_alpha)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{events:?}"));
            let (alpha_bought, tao_spent, tao_to_pool, residual_alpha) = defaulted;
            assert_eq!(residual_alpha, 0);
            if pump {
                assert!(alpha_bought < Q, "{events:?}");
            } else {
                // The sale paid a swap fee, so the proceeds buy back a little less than `q`.
                assert!(
                    alpha_bought <= Q && alpha_bought > Q - Q / 500,
                    "{events:?}"
                );
            }
            assert!(tao_to_pool >= pos.lifted_tao);
            assert_eq!(tao_spent + tao_to_pool, pos.proceeds + pos.lifted_tao);
            assert!(events.contains(&Event::ShortLiftReturned {
                who: alice(),
                netuid,
                lifted_tao: pos.lifted_tao,
                alpha_returned: alpha_bought,
            }));
            assert_eq!(alpha_issuance(netuid), issued);
            assert_eq!(balance(&alice()), holder);
            assert_eq!(ResidualAlpha::<Test>::get(netuid), 0);
            assert_eq!(books(netuid), (0, 0, 0));
            assert!(position(alice(), netuid).is_none());
            assert_eq!(
                pool_tao(netuid),
                pool_before + pos.proceeds + pos.lifted_tao
            );
            assert_invariants();
        });
    }
}

// (g) Only root sets the switch; it starts at Lift.
#[test]
fn only_root_sets_the_short_funding_and_it_defaults_to_lift() {
    new_test_ext().execute_with(|| {
        ShortFunding::<Test>::kill();
        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Lift);
        assert_noop!(
            Lending::set_short_funding(RuntimeOrigin::signed(alice()), ShortKind::Mint),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_short_funding(RuntimeOrigin::none(), ShortKind::Mint),
            DispatchError::BadOrigin
        );
        set_funding(ShortKind::Mint);
        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Mint);
        assert_eq!(
            last_event(),
            Event::ShortFundingSet {
                kind: ShortKind::Mint
            }
        );
    });
}

/// A short as stored before lift-funded shorts.
#[allow(clippy::too_many_arguments)]
fn legacy_bytes(
    q: u64,
    proceeds: u64,
    collateral: u64,
    opened_at: u64,
    accrual: Accrual,
    charge_by: u64,
    overdue: bool,
) -> Vec<u8> {
    (
        q, proceeds, collateral, opened_at, accrual, charge_by, overdue,
    )
        .encode()
}

// (g) The migration: every short of the old layout becomes a minted short with no lift, a
// short of the new layout is untouched, the switch is stored and kept, and a second run
// changes nothing.
#[test]
fn the_migration_marks_every_old_short_minted_and_keeps_the_switch() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let current = position(alice(), netuid).unwrap();
        let accrual = Accrual {
            seen: current.accrual.seen,
            remainder: 7,
            due: 3,
        };
        let key = Positions::<Test>::hashed_key_for(netuid, bob());
        unhashed::put_raw(
            &key,
            &legacy_bytes(Q, 99 * RAO, COLLATERAL, 5, accrual, 1_799, true),
        );
        StorageVersion::new(2).put::<Lending>();
        ShortFunding::<Test>::kill();

        #[cfg(feature = "try-runtime")]
        let before = crate::migrations::before::<Test>();
        Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(crate::migrations::ensure_initialized::<Test>(before));

        assert_eq!(
            position(bob(), netuid),
            Some(Position {
                q: Q,
                proceeds: 99 * RAO,
                collateral: COLLATERAL,
                opened_at: 5,
                accrual,
                charge_by: 1_799,
                overdue: true,
                kind: ShortKind::Mint,
                lifted_tao: 0,
            })
        );
        assert_eq!(position(alice(), netuid), Some(current));
        assert!(ShortFunding::<Test>::exists());
        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Lift);
        assert_eq!(StorageVersion::get::<Lending>(), StorageVersion::new(5));

        // A second run, and a run on a chain where root chose minting, change nothing.
        set_funding(ShortKind::Mint);
        let stored = unhashed::get_raw(&key);
        Lending::on_runtime_upgrade();
        assert_eq!(unhashed::get_raw(&key), stored);
        assert_eq!(position(alice(), netuid), Some(current));
        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Mint);
    });
}

/// The spot price before and after an open of `q` of `kind` on a pool of `tao` TAO and
/// `alpha` alpha, with swap fee `fee` (parts of 65,535).
fn price_impact(kind: ShortKind, tao: u64, alpha: u64, q: u64, fee: u16) -> (f64, f64) {
    let mut out = (0.0, 0.0);
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        set_funding(kind);
        FeeRate::<Test>::insert(netuid, fee);
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao));
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
        begin_block_on(netuid);
        let before = spot(netuid).to_num::<f64>();
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            q,
            1_000 * RAO,
            0
        ));
        let pos = position(alice(), netuid).unwrap();
        // The fee alpha is sold into the same pool for the author: the fee lowers the
        // proceeds, not the price the open leaves.
        println!(
            "(h) {kind:?}, fee {fee}: pool {} TAO / {} alpha, proceeds {}, lifted {}",
            pool_tao(netuid),
            pool_alpha(netuid),
            pos.proceeds,
            pos.lifted_tao
        );
        out = (before, spot(netuid).to_num::<f64>());
    });
    out
}

// (h) Price impact on a pool of 10,000 TAO and 2,000,000 alpha of a short of 20,000 alpha
// (f = q / R = 1%): a lift-funded short moves the price by (1 - f)^2 = 0.9801, a minted one
// by 1 / (1 + f)^2 = 0.98030.
#[test]
fn the_price_impact_of_a_lift_funded_short_is_one_minus_f_squared() {
    let (tao, alpha, q) = (10_000 * RAO, 2_000_000 * RAO, 20_000 * RAO);
    for (fee, label) in [(0u16, "no fee"), (33, "default fee")] {
        let (lift_before, lift_after) = price_impact(ShortKind::Lift, tao, alpha, q, fee);
        let (mint_before, mint_after) = price_impact(ShortKind::Mint, tao, alpha, q, fee);
        let lift = lift_after / lift_before;
        let mint = mint_after / mint_before;
        println!(
            "(h) {label}: spot {lift_before:.9} -> lifted {lift_after:.9} (x{lift:.6}), \
             minted {mint_after:.9} (x{mint:.6})"
        );
        if fee == 0 {
            assert!((lift - 0.9801).abs() < 1e-6, "lifted x{lift}");
            assert!(
                (mint - 1.0 / (1.01f64 * 1.01)).abs() < 1e-6,
                "minted x{mint}"
            );
        } else {
            assert!(lift < 0.9802 && lift > 0.9795, "lifted x{lift}");
            assert!(mint < 0.9804 && mint > 0.9797, "minted x{mint}");
        }
        assert!(lift < mint);
    }
}

#[test]
fn a_lift_short_cannot_drain_the_pool_above_100_percent_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        fund(&alice(), 500_000 * RAO);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_share_bps: 20_000,
                ..crate::ShortParamsStore::<Test>::get()
            }
        ));
        for q in [
            pool_alpha(netuid) * 99 / 100,
            pool_alpha(netuid) * 995 / 1_000,
        ] {
            assert_noop!(
                Lending::open_short(RuntimeOrigin::signed(alice()), netuid, q, 250_000 * RAO, 0),
                crate::Error::<Test>::ShortInterestCapExceeded
            );
        }
        assert_invariants();
    });
}

#[test]
fn a_same_block_dump_does_not_loosen_the_short_cap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(bob()),
            long_hotkey(),
            netuid,
            subtensor_runtime_common::AlphaBalance::from(90_000 * RAO)
        ));
        assert_noop!(
            Lending::open_short(
                RuntimeOrigin::signed(alice()),
                netuid,
                3_000 * RAO,
                2_000 * RAO,
                0
            ),
            crate::Error::<Test>::ShortInterestCapExceeded
        );
        assert_invariants();
    });
}
