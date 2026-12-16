//! The frozen short interest base and the protected open-interest principal
//! (Jacob, 2026-12-14): a new short freezes `max(P, floor(q * ShortSlowPrice))` at its open.
//! Interest accrues on it and the 1% short cap counts it (plus `L`); the TAO that moves
//! (proceeds, custody, refunds, settlement) is unchanged. There is no rejection rule for a
//! sale far below the slow price.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use codec::Encode;
use frame_support::{
    assert_noop, assert_ok,
    storage::{TransactionOutcome, unhashed, with_transaction},
    traits::{Hooks, StorageVersion},
};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Error, LendingParamsStore, Positions, ShortCapPrincipalTotal, ShortClosedCountedThisBlock,
    ShortLiftTotal, ShortParamsStore, ShortProceedsTotal, ShortSlowPrice,
    math::{BLOCKS_PER_YEAR, DebtSums, Price, accrue, short_interest_base, value_floor},
    types::{Accrual, Position, ShortKind},
};

const YEAR: u64 = BLOCKS_PER_YEAR as u64;
/// Alpha the attacker dumps in the block of the open (Spiigot, 2026-12-14).
const DUMP: u64 = 4_500_000 * RAO;
/// The minted short of the audit: 500,000 alpha on a 50,000 TAO / 500,000 alpha pool.
const MINT_Q: u64 = 500_000 * RAO;
/// The lift-funded short of the audit.
const LIFT_Q: u64 = 250_000 * RAO;

fn slow(netuid: NetUid) -> Price {
    ShortSlowPrice::<Test>::get(netuid).expect("slow cover price is seeded")
}

fn set_kind(kind: ShortKind) {
    crate::ShortFunding::<Test>::put(kind);
}

fn set_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        crate::params::ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

/// A subnet where bob holds `DUMP` alpha of stake, 30 blocks in: the slow price has
/// settled on the spot.
fn sandwich_subnet(kind: ShortKind, uncapped: bool) -> NetUid {
    set_kind(kind);
    let netuid = lending_subnet();
    if uncapped {
        // No practical cap: after a same-block dump the live-after denominator can be far
        // below the protected principal, so even 1,000% refuses the open (update 49).
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_share_bps: u32::MAX,
                ..ShortParamsStore::<Test>::get()
            }
        ));
    }
    set_root_proportion(netuid, 0.0);
    fund(&bob(), 400_000 * RAO);
    give_stake(bob(), long_hotkey(), netuid, DUMP);
    step_lending(30);
    netuid
}

/// Bob dumps his stake into the pool in the current block.
fn dump_now(netuid: NetUid) {
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(bob()),
        long_hotkey(),
        netuid,
        AlphaBalance::from(DUMP)
    ));
}

/// Opens a short of `q` for bob with the collateral its quote asks for, plus one TAO.
fn open_quoted(netuid: NetUid, q: u64) -> frame_support::dispatch::DispatchResult {
    let collateral = Lending::quote_open_short(netuid, q)
        .map(|quote| quote.min_collateral + RAO)
        .unwrap_or(250_000 * RAO);
    Lending::open_short(RuntimeOrigin::signed(bob()), netuid, q, collateral, 0)
}

/// What a short with `debt` accrues over a year at `base_bps` with no stretch.
fn a_year_on(debt: u64, base_bps: u32) -> u64 {
    let mut sums = DebtSums::default();
    sums.step(base_bps, 20_000, YEAR, Price::from_num(0));
    accrue(debt, 1, 1, &sums, 0).owed
}

// ---------------------------------------------------------------------------------------
// The interest base.

/// Floor binds: a dump in the block of the open shrinks the proceeds about 100x, and the
/// base is the alpha valued at the slow price of the start of the block, for both kinds.
/// The open is not refused: there is no 20% (or any) rejection rule.
#[test]
fn a_sandwiched_open_freezes_the_slow_price_value_as_its_base() {
    for (kind, q) in [(ShortKind::Mint, MINT_Q), (ShortKind::Lift, LIFT_Q)] {
        new_test_ext().execute_with(|| {
            let netuid = sandwich_subnet(kind, true);
            let slow_at_open = slow(netuid);
            dump_now(netuid);
            // The dump does not move the slow price inside the block.
            assert_eq!(slow(netuid), slow_at_open);
            assert!(spot(netuid) < slow_at_open / Price::from_num(50));
            // No rejection rule: the sale lands far below the slow value and still opens.
            assert_ok!(open_quoted(netuid, q));
            let pos = position(bob(), netuid).unwrap();
            let floor = value_floor(q, slow_at_open);
            assert!(
                pos.proceeds * 50 < floor,
                "{kind:?}: proceeds were not sandwiched"
            );
            assert_eq!(pos.interest_base, Some(floor));
            assert_eq!(pos.opening_tao(), floor);
            assert_eq!(short_interest_base(q, pos.proceeds, slow_at_open), floor);
            // A year of base-rate interest is charged on the floor, not the proceeds.
            let base_bps = Lending::base_rate_bps(netuid, &LendingParamsStore::<Test>::get());
            let on_base = flat_interest(&pos, netuid, base_bps, YEAR).owed;
            assert!(on_base >= a_year_on(floor, base_bps));
            assert!(on_base > a_year_on(pos.proceeds, base_bps) * 50);
            assert_invariants();
        });
    }
}

/// Floor binds, end to end: the first scheduled charge burns interest on the floor.
#[test]
fn the_first_charge_of_a_sandwiched_short_is_on_its_floor() {
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        let slow_at_open = slow(netuid);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, MINT_Q));
        let opened = position(bob(), netuid).unwrap();
        let base = opened.opening_tao();
        assert_eq!(base, value_floor(MINT_Q, slow_at_open));
        let at = short_charge_block(bob(), netuid);
        let blocks = at - System::block_number();
        let base_bps = Lending::base_rate_bps(netuid, &LendingParamsStore::<Test>::get());
        run_lending_to(at);
        let after = position(bob(), netuid).unwrap();
        let burned = opened.collateral - after.collateral;
        let expected = u128::from(base) * u128::from(base_bps) * u128::from(blocks)
            / (10_000 * u128::from(YEAR));
        assert!(
            u128::from(burned) >= expected.saturating_sub(2),
            "burned {burned}, expected at least {expected}"
        );
        let on_proceeds = u128::from(opened.proceeds) * u128::from(base_bps) * u128::from(blocks)
            / (10_000 * u128::from(YEAR));
        assert!(u128::from(burned) > on_proceeds * 50);
        // The charge leaves the base where it was.
        assert_eq!(after.interest_base, Some(base));
        assert_invariants();
    });
}

/// Floor does not bind: after a pump the slow price lags below spot, the sale of a small
/// short pays more than the slow value, and the base is the proceeds.
#[test]
fn a_sale_above_the_slow_value_keeps_the_proceeds_as_its_base() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        step_lending(2);
        let _ = stake_external(netuid, 1, 20_000 * RAO);
        step_lending(1);
        let slow_at_open = slow(netuid);
        assert!(slow_at_open < spot(netuid));
        assert_ok!(open_quoted(netuid, Q));
        let pos = position(bob(), netuid).unwrap();
        assert!(pos.proceeds > value_floor(Q, slow_at_open));
        assert_eq!(pos.interest_base, Some(pos.proceeds));
        assert_eq!(pos.opening_tao(), pos.proceeds);
        assert_invariants();
    });
}

/// Later price moves, up or down, change neither the frozen base, nor the interest the
/// base accrues, nor what the cap counts.
#[test]
fn later_price_moves_leave_the_frozen_base_and_its_interest_alone() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        set_root_proportion(netuid, 0.0);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let base = opened.interest_base.expect("a new short freezes its base");
        let principal = ShortCapPrincipalTotal::<Test>::get(netuid);
        assert_eq!(principal, base);
        let at = short_charge_block(alice(), netuid);
        let blocks = at - System::block_number();
        let base_bps = Lending::base_rate_bps(netuid, &LendingParamsStore::<Test>::get());
        // Up 5x, then crushed far below the open.
        step_lending(2);
        set_spot(netuid, 0.5);
        step_lending(20);
        assert_eq!(position(alice(), netuid).unwrap().interest_base, Some(base));
        set_spot(netuid, 0.000_1);
        step_lending(20);
        assert_eq!(position(alice(), netuid).unwrap().interest_base, Some(base));
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), principal);
        run_lending_to(at);
        let after = position(alice(), netuid).unwrap();
        assert_eq!(after.interest_base, Some(base));
        let burned = opened.collateral - after.collateral;
        let floor = u128::from(base) * u128::from(base_bps) * u128::from(blocks)
            / (10_000 * u128::from(YEAR));
        // Never below the base rate on the frozen base, however far the price fell.
        assert!(
            u128::from(burned) >= floor.saturating_sub(2),
            "burned {burned}, base-rate floor {floor}"
        );
        assert_invariants();
    });
}

/// The floor moves no TAO: the pool, custody, the proceeds book, the holder's balance, the
/// event and the close refund are what the sale actually paid. A close quoted with the
/// floor and with a base of the proceeds refunds and costs the same.
#[test]
fn the_floor_leaves_every_actual_balance_unchanged() {
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        dump_now(netuid);
        let pool_before = pool_tao(netuid);
        let quote = Lending::quote_open_short(netuid, MINT_Q).unwrap();
        let collateral = quote.min_collateral + RAO;
        let balance_before = balance(&bob());
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            MINT_Q,
            collateral,
            0
        ));
        let pos = position(bob(), netuid).unwrap();
        assert!(pos.opening_tao() > pos.proceeds * 50);
        // The quote and the open saw the same sale.
        assert_eq!(pos.proceeds, quote.proceeds);
        assert_eq!(pos.collateral, collateral);
        assert_eq!(balance_before - balance(&bob()), collateral);
        // The pool pays the sale (its swap fee on top), whatever the base: the base adds
        // nothing to what leaves it.
        let paid_by_pool = pool_before - pool_tao(netuid);
        assert!(paid_by_pool >= pos.proceeds && paid_by_pool < pos.proceeds + pos.proceeds / 100);
        assert_eq!(
            balance(&custody(bob(), netuid)),
            pos.collateral + pos.proceeds + pos.lifted_tao
        );
        assert_eq!(ShortProceedsTotal::<Test>::get(netuid), pos.proceeds);
        assert!(lending_events().iter().any(|event| matches!(
            event,
            crate::Event::PositionOpened { proceeds, .. } if *proceeds == pos.proceeds
        )));
        // In the block of the open no interest has accrued: a close moves only actual TAO,
        // and the same close with the old base gives the same refund and cost.
        let with_floor = Lending::quote_close_short(&bob(), netuid).unwrap();
        Positions::<Test>::mutate(netuid, bob(), |stored| {
            stored.as_mut().unwrap().interest_base = Some(pos.proceeds);
        });
        let with_proceeds = Lending::quote_close_short(&bob(), netuid).unwrap();
        assert_eq!(with_floor.refund, with_proceeds.refund);
        assert_eq!(with_floor.cost, with_proceeds.cost);
        assert_eq!(with_floor.interest, 0);
    });
}

/// Partial repayment: the base falls pro rata with `q`, rounded up, and a repayment in
/// pieces releases exactly what one full repayment does. A short with no frozen base
/// releases nothing here (it follows its proceeds).
#[test]
fn a_partial_repayment_lowers_the_base_pro_rata() {
    let seen = DebtSums::default();
    let mut pos = Position::open(ShortKind::Mint, 1_000, 0, 30, 3_001, 500, 0u64, 10, seen);
    assert_eq!(pos.repay_alpha(250), 750);
    assert_eq!((pos.q, pos.interest_base), (750, Some(2_251)));
    // ceil(2,251 * 333 / 750) = 1,000 (999.44 rounded up).
    assert_eq!(pos.repay_alpha(417), 1_251);
    assert_eq!((pos.q, pos.interest_base), (333, Some(1_000)));
    // More than owed repays what is owed and releases the rest of the base.
    assert_eq!(pos.repay_alpha(5_000), 1_000);
    assert_eq!((pos.q, pos.interest_base), (0, Some(0)));
    // Pieces and one repayment release the same total.
    let mut whole = Position::open(ShortKind::Mint, 1_000, 0, 30, 3_001, 500, 0u64, 10, seen);
    assert_eq!(whole.repay_alpha(1_000), 3_001);
    // Proceeds, collateral and lift are never touched.
    assert_eq!(
        (whole.proceeds, whole.collateral, whole.lifted_tao),
        (30, 500, 0)
    );
    // A legacy short keeps following its proceeds.
    let mut legacy = Position {
        interest_base: None,
        ..Position::open(ShortKind::Mint, 1_000, 0, 30, 3_001, 500, 0u64, 10, seen)
    };
    assert_eq!(legacy.repay_alpha(500), 0);
    assert_eq!(
        (legacy.q, legacy.interest_base, legacy.opening_tao()),
        (500, None, 30)
    );
}

/// A v7 short with `interest_base: None` encodes eight bytes shorter than
/// `PositionV7::max_encoded_len` (the `Option` tag alone). The migration must still drop
/// its overdue field; matching only the max length left those rows undecodable on
/// try-runtime against a live testnet at storage version 7.
#[test]
fn a_v7_short_with_no_frozen_base_loses_its_overdue_flag() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let current = position(alice(), netuid).unwrap();
        let accrual = Accrual {
            seen: current.accrual.seen,
            remainder: 7,
            due: 3,
        };
        let proceeds = 99 * RAO;
        let lifted = 120 * RAO;
        // Raw v7 bytes with `interest_base: None` (length MEL − 8) and overdue set.
        let v7_none = (
            Q,
            proceeds,
            COLLATERAL,
            5u64,
            accrual,
            1_799u64,
            true,
            ShortKind::Lift,
            lifted,
            Option::<u64>::None,
        )
            .encode();
        assert_eq!(
            v7_none.len(),
            crate::migrations::position_v7_none_encoded_len_for_test::<u64>()
        );
        let key = Positions::<Test>::hashed_key_for(netuid, bob());
        unhashed::put_raw(&key, &v7_none);
        ShortProceedsTotal::<Test>::mutate(netuid, |total| *total += proceeds);
        ShortLiftTotal::<Test>::mutate(netuid, |total| *total += lifted);
        crate::SyntheticOutstanding::<Test>::mutate(netuid, |total| *total += Q);
        ShortCapPrincipalTotal::<Test>::remove(netuid);
        StorageVersion::new(7).put::<Lending>();

        #[cfg(feature = "try-runtime")]
        let before = crate::migrations::before::<Test>();
        Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(crate::migrations::ensure_initialized::<Test>(before));

        let migrated = position(bob(), netuid).unwrap();
        assert_eq!(
            migrated,
            Position {
                q: Q,
                proceeds,
                collateral: COLLATERAL,
                opened_at: 5,
                accrual,
                charge_by: 1_799,
                kind: ShortKind::Lift,
                lifted_tao: lifted,
                interest_base: None,
            }
        );
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
        assert_eq!(position(alice(), netuid), Some(current));
    });
}

/// A short stored before the frozen base (the v3-v5 layout) is migrated with no base: it
/// keeps accruing on its proceeds, and the cap counts its proceeds. A second run changes
/// nothing.
#[test]
fn a_short_of_the_old_layout_keeps_its_proceeds_based_interest() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let current = position(alice(), netuid).unwrap();
        let accrual = Accrual {
            seen: current.accrual.seen,
            remainder: 7,
            due: 3,
        };
        let proceeds = 99 * RAO;
        let lifted = 120 * RAO;
        // Raw v5 bytes: the current fields without `interest_base`.
        let v5 = (
            Q,
            proceeds,
            COLLATERAL,
            5u64,
            accrual,
            1_799u64,
            false,
            ShortKind::Lift,
            lifted,
        )
            .encode();
        let key = Positions::<Test>::hashed_key_for(netuid, bob());
        unhashed::put_raw(&key, &v5);
        // The books as a v5 chain had them: the cap principal book did not exist.
        ShortProceedsTotal::<Test>::mutate(netuid, |total| *total += proceeds);
        ShortLiftTotal::<Test>::mutate(netuid, |total| *total += lifted);
        crate::SyntheticOutstanding::<Test>::mutate(netuid, |total| *total += Q);
        ShortCapPrincipalTotal::<Test>::remove(netuid);
        StorageVersion::new(5).put::<Lending>();

        #[cfg(feature = "try-runtime")]
        let before = crate::migrations::before::<Test>();
        Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(crate::migrations::ensure_initialized::<Test>(before));

        let migrated = position(bob(), netuid).unwrap();
        assert_eq!(
            migrated,
            Position {
                q: Q,
                proceeds,
                collateral: COLLATERAL,
                opened_at: 5,
                accrual,
                charge_by: 1_799,
                kind: ShortKind::Lift,
                lifted_tao: lifted,
                interest_base: None,
            }
        );
        assert_eq!(migrated.opening_tao(), proceeds);
        // Interest is exactly the old formula on the proceeds.
        let on_base = flat_interest(&migrated, netuid, 2_000, 1_000);
        let on_proceeds = accrue(
            proceeds,
            migrated.q,
            migrated.holdings(),
            &flat_sums_at(2_000, 1_000, Lending::short_interest_price(netuid)),
            migrated.accrual.remainder,
        );
        assert_eq!(
            (on_base.owed, on_base.remainder),
            (on_proceeds.owed, on_proceeds.remainder)
        );
        assert!(on_base.owed > 0);
        // The new short is untouched, and the cap book is rebuilt from both bases.
        assert_eq!(position(alice(), netuid), Some(current));
        assert_eq!(
            ShortCapPrincipalTotal::<Test>::get(netuid),
            current.opening_tao() + proceeds
        );
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
        let stored = unhashed::get_raw(&key);
        let book = ShortCapPrincipalTotal::<Test>::get(netuid);
        Lending::on_runtime_upgrade();
        assert_eq!(unhashed::get_raw(&key), stored);
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), book);
    });
}

// ---------------------------------------------------------------------------------------
// The 1% short cap.

/// The cap binds at the protected principal: the audit's sandwiched minted short of
/// 500,000 alpha sold for about 454 TAO, under 1% of the pool, and used to pass. It counts
/// about 50,000 TAO now and is refused, by the quote and the open alike.
#[test]
fn the_cap_counts_the_protected_principal_of_a_sandwiched_open() {
    for (kind, q) in [(ShortKind::Mint, MINT_Q), (ShortKind::Lift, LIFT_Q)] {
        new_test_ext().execute_with(|| {
            let netuid = sandwich_subnet(kind, false);
            dump_now(netuid);
            assert_eq!(
                Lending::quote_open_short(netuid, q),
                Err(Error::<Test>::ShortInterestCapExceeded.into())
            );
            assert_noop!(
                Lending::open_short(RuntimeOrigin::signed(bob()), netuid, q, 250_000 * RAO, 0),
                Error::<Test>::ShortInterestCapExceeded
            );
        });
    }
}

/// An open adds exactly its principal to the cap book and its close takes exactly that out
/// again; until the next block the close still counts it (same-block reservation), then
/// the book and the count are back to their prior values.
#[test]
fn cap_totals_return_to_their_prior_value_after_a_close() {
    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            let netuid = sandwich_subnet(kind, true);
            open_standard(alice(), netuid);
            step_lending(1);
            let book_before = ShortCapPrincipalTotal::<Test>::get(netuid);
            let counted_before = Lending::short_cap_counted(netuid);
            dump_now(netuid);
            assert_ok!(open_quoted(netuid, LIFT_Q));
            let pos = position(bob(), netuid).unwrap();
            assert_eq!(
                ShortCapPrincipalTotal::<Test>::get(netuid),
                book_before + pos.opening_tao()
            );
            assert_eq!(
                Lending::short_cap_counted(netuid),
                counted_before + u128::from(pos.opening_tao() + pos.lifted_tao)
            );
            step_lending(1);
            let counted_open = Lending::short_cap_counted(netuid);
            let base = position(bob(), netuid).unwrap().opening_tao();
            assert_eq!(base, pos.opening_tao());
            assert_ok!(Lending::close_short(
                RuntimeOrigin::signed(bob()),
                netuid,
                u64::MAX
            ));
            // Same block: the book drops exactly by the base, the reservation holds it.
            assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), book_before);
            assert_eq!(
                ShortClosedCountedThisBlock::<Test>::get(netuid),
                base + pos.lifted_tao
            );
            assert_eq!(Lending::short_cap_counted(netuid), counted_open);
            // Next block: back to the exact prior count.
            step_lending(1);
            assert_eq!(ShortClosedCountedThisBlock::<Test>::get(netuid), 0);
            assert_eq!(Lending::short_cap_counted(netuid), counted_before);
            assert_invariants();
        });
    }
}

/// A repayment in pieces releases from the cap book exactly what the open added.
#[test]
fn partial_repayments_release_exactly_the_principal_the_open_added() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let mut pos = position(alice(), netuid).unwrap();
        let book = ShortCapPrincipalTotal::<Test>::get(netuid);
        let added = pos.opening_tao();
        let mut released = 0;
        for piece in [Q / 3, Q / 7, Q / 11, Q] {
            let freed = pos.repay_alpha(piece);
            Lending::lower_cap_principal_total(netuid, freed);
            released += freed;
        }
        assert_eq!(released, added);
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), book - added);
    });
}

/// Expiry, default and dissolution each take exactly the short's principal out of the cap
/// book (and clear the reservation by the next block / drop the book on dissolution).
#[test]
fn cap_totals_stay_consistent_across_expiry_default_and_dissolution() {
    // Expiry (chain close at max duration): only bob is open, so the book returns to empty.
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        set_duration(7_200);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, LIFT_Q));
        let pos = position(bob(), netuid).unwrap();
        let principal = pos.opening_tao();
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), principal);
        run_lending_to(Lending::ends_from(crate::types::Side::Short, pos.opened_at));
        assert!(position(bob(), netuid).is_none());
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), 0);
        assert_eq!(
            ShortClosedCountedThisBlock::<Test>::get(netuid),
            principal + pos.lifted_tao
        );
        step_lending(1);
        assert_eq!(Lending::short_cap_counted(netuid), 0);
        assert_invariants();
    });

    // Default (scheduled charge with no collateral left): alice stays; bob's principal leaves.
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        open_standard(alice(), netuid);
        step_lending(1);
        let book_before = ShortCapPrincipalTotal::<Test>::get(netuid);
        let counted_before = Lending::short_cap_counted(netuid);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, LIFT_Q));
        let pos = position(bob(), netuid).unwrap();
        leave_collateral(bob(), netuid, 1);
        run_lending_to(short_charge_block(bob(), netuid));
        // The first charge leaves the short open with due unpaid; the next charge defaults.
        if position(bob(), netuid).is_some() {
            run_lending_to(short_charge_block(bob(), netuid));
        }
        assert!(position(bob(), netuid).is_none());
        assert!(lending_events().iter().any(|event| matches!(
            event,
            crate::Event::ShortDefaulted { who, .. } if *who == bob()
        )));
        assert_eq!(ShortCapPrincipalTotal::<Test>::get(netuid), book_before);
        // Same-block reservation still holds the principal until the next block.
        assert_eq!(
            ShortClosedCountedThisBlock::<Test>::get(netuid),
            pos.opening_tao() + pos.lifted_tao
        );
        step_lending(1);
        assert_eq!(Lending::short_cap_counted(netuid), counted_before);
        assert_invariants();
    });

    // Dissolution: every short settles and the book is dropped with the subnet.
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        open_standard(alice(), netuid);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, LIFT_Q));
        assert!(ShortCapPrincipalTotal::<Test>::get(netuid) > 0);
        let _ = dissolve_to_completion(netuid);
        assert!(!ShortCapPrincipalTotal::<Test>::contains_key(netuid));
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}

/// Force-settle at end after a sandwich removes the short in that block. Interest of the
/// end stretch is on the frozen floor (far above the crushed proceeds), then the default
/// runs and no position remains for later charges.
#[test]
fn force_settle_of_a_sandwiched_short_charges_interest_on_its_floor() {
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, MINT_Q));
        let opened = position(bob(), netuid).unwrap();
        let base = opened.opening_tao();
        assert!(base > opened.proceeds * 50);
        set_duration(7_200);
        set_spot(netuid, 10.0);
        let end = Lending::ends_from(crate::types::Side::Short, opened.opened_at);
        run_lending_to(end.saturating_sub(1));
        let before = position(bob(), netuid).expect("short still open before its end");
        assert_eq!(before.interest_base, Some(base));
        let seen = before.accrual.seen;
        System::reset_events();
        run_lending_to(end);
        assert!(position(bob(), netuid).is_none());
        let interest = lending_events()
            .into_iter()
            .find_map(|event| match event {
                crate::Event::InterestCharged { who, tao, .. } if who == bob() => Some(tao),
                _ => None,
            })
            .expect("force settle charges interest first");
        assert!(
            lending_events()
                .iter()
                .any(|e| matches!(e, crate::Event::ShortDefaulted { who, .. } if *who == bob()))
        );
        // Rebuild the window the end accrued over from the debt index left after the end
        // (the subnet may have dropped it if this was its last short).
        let price = Lending::short_interest_price(netuid);
        let mut sums = seen;
        // At least the end block itself; a lower bound on floor interest for one block.
        sums.step(2_000, 20_000, 1, price);
        let on_floor = accrue(
            base,
            before.q,
            before.holdings(),
            &sums.since(&seen),
            before.accrual.remainder,
        );
        let on_proceeds = accrue(
            opened.proceeds,
            before.q,
            before.holdings(),
            &sums.since(&seen),
            before.accrual.remainder,
        );
        assert!(interest >= on_floor.owed.min(before.collateral).saturating_sub(2));
        assert!(on_floor.owed > on_proceeds.owed.saturating_mul(50));
        assert_invariants();
    });
}

/// Opens `q` with the cap lifted, rolls back, and returns `(counted B+L, live_after)`.
fn measure_open(netuid: NetUid, who: U256, q: u64) -> (u64, u64) {
    with_transaction(|| {
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_share_bps: u32::MAX,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        let collateral = Lending::quote_open_short(netuid, q)
            .map(|quote| quote.min_collateral + RAO)
            .expect("uncapped open is quotable");
        fund(&who, collateral + 10_000 * RAO);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(who),
            netuid,
            q,
            collateral,
            0
        ));
        let pos = position(who, netuid).unwrap();
        let counted = pos.opening_tao().saturating_add(pos.lifted_tao);
        let live_after = pool_tao(netuid);
        TransactionOutcome::Rollback(Ok::<_, DispatchError>((counted, live_after)))
    })
    .unwrap()
}

/// Cap denominator is min(start-of-block unchanged, live after the op).
/// Falling live: a same-block dump makes live_after the smaller balance; an open that
/// would pass on the start snapshot alone is refused — for both kinds.
#[test]
fn a_same_block_dump_binds_the_cap_to_the_live_after_balance() {
    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            set_kind(kind);
            let netuid = long_subnet();
            step_lending(1);
            let start_tao = pool_tao(netuid);
            assert_ok!(SubtensorModule::remove_stake(
                RuntimeOrigin::signed(bob()),
                long_hotkey(),
                netuid,
                AlphaBalance::from(90_000 * RAO)
            ));
            assert!(pool_tao(netuid) < start_tao);
            // Pick a size that fits 1% of start but not 1% of live_after.
            let mut q = 500 * RAO;
            let (counted, live_after) = loop {
                let measured = measure_open(netuid, alice(), q);
                if crate::math::within_share(u128::from(measured.0), start_tao, 100)
                    && !crate::math::within_share(u128::from(measured.0), measured.1, 100)
                {
                    break measured;
                }
                q = q.saturating_add(500 * RAO);
                assert!(
                    q < 20_000 * RAO,
                    "{kind:?}: no size separates start from live_after"
                );
            };
            assert_eq!(start_tao.min(live_after), live_after);
            assert_ok!(Lending::set_short_params(
                RuntimeOrigin::root(),
                crate::params::ShortParams {
                    max_short_share_bps: 100,
                    ..ShortParamsStore::<Test>::get()
                }
            ));
            assert_eq!(
                Lending::quote_open_short(netuid, q),
                Err(Error::<Test>::ShortInterestCapExceeded.into())
            );
            assert_noop!(
                Lending::open_short(RuntimeOrigin::signed(alice()), netuid, q, 250_000 * RAO, 0),
                Error::<Test>::ShortInterestCapExceeded
            );
            let _ = counted;
            assert_invariants();
        });
    }
}

/// Rising live: a same-block stake inflow makes start the smaller balance; an open that
/// fits only because live grew is refused — for both kinds. Start is left unchanged (not
/// `min(start, live-before) - (P+L)` as in PR #3457).
#[test]
fn a_same_block_inflow_binds_the_cap_to_the_start_snapshot() {
    for kind in [ShortKind::Mint, ShortKind::Lift] {
        new_test_ext().execute_with(|| {
            set_kind(kind);
            let netuid = lending_subnet();
            fund(&alice(), 500_000 * RAO);
            step_lending(1);
            let start_tao = pool_tao(netuid);
            let _ = stake_external(netuid, 0, start_tao);
            assert!(pool_tao(netuid) > start_tao);
            // Pick a size that fails 1% of start and passes 1% of live_after.
            let mut q = 500 * RAO;
            let (counted, live_after) = loop {
                let measured = measure_open(netuid, alice(), q);
                if !crate::math::within_share(u128::from(measured.0), start_tao, 100)
                    && crate::math::within_share(u128::from(measured.0), measured.1, 100)
                {
                    break measured;
                }
                q = q.saturating_add(500 * RAO);
                assert!(
                    q < 20_000 * RAO,
                    "{kind:?}: no size separates start from live_after"
                );
            };
            assert!(live_after > start_tao);
            assert_eq!(start_tao.min(live_after), start_tao);
            assert_ok!(Lending::set_short_params(
                RuntimeOrigin::root(),
                crate::params::ShortParams {
                    max_short_share_bps: 100,
                    ..ShortParamsStore::<Test>::get()
                }
            ));
            assert_eq!(
                Lending::quote_open_short(netuid, q),
                Err(Error::<Test>::ShortInterestCapExceeded.into())
            );
            assert_noop!(
                Lending::open_short(RuntimeOrigin::signed(alice()), netuid, q, 250_000 * RAO, 0),
                Error::<Test>::ShortInterestCapExceeded
            );
            // Contrast with #3457: binder is start unchanged, and counted still fits live.
            assert!(!crate::math::within_share(
                u128::from(counted),
                start_tao,
                100
            ));
            assert!(crate::math::within_share(
                u128::from(counted),
                live_after,
                100
            ));
            assert_invariants();
        });
    }
}

/// A lift-funded short above a 100% share still cannot drain the pool: live_after has
/// already removed P+L once, and the cap reads that balance (or start, if smaller).
#[test]
fn a_lift_short_cannot_drain_the_pool_above_100_percent_cap() {
    new_test_ext().execute_with(|| {
        set_kind(ShortKind::Lift);
        let netuid = lending_subnet();
        fund(&alice(), 500_000 * RAO);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_share_bps: 20_000,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        for q in [
            pool_alpha(netuid) * 99 / 100,
            pool_alpha(netuid) * 995 / 1_000,
        ] {
            assert_noop!(
                Lending::open_short(RuntimeOrigin::signed(alice()), netuid, q, 250_000 * RAO, 0),
                Error::<Test>::ShortInterestCapExceeded
            );
        }
        assert_invariants();
    });
}

/// The public market view reads the same count as the open's check: its cap room is the
/// room left under the protected principal, not under the proceeds.
#[test]
fn the_market_view_cap_room_matches_the_internal_count() {
    new_test_ext().execute_with(|| {
        let netuid = sandwich_subnet(ShortKind::Mint, true);
        dump_now(netuid);
        assert_ok!(open_quoted(netuid, LIFT_Q));
        let pos = position(bob(), netuid).unwrap();
        let share = ShortParamsStore::<Test>::get().max_short_share_bps;
        let view = Lending::market_view(netuid).unwrap();
        let counted = Lending::short_cap_counted(netuid);
        assert_eq!(
            counted,
            u128::from(ShortCapPrincipalTotal::<Test>::get(netuid))
                + u128::from(ShortLiftTotal::<Test>::get(netuid))
                + u128::from(ShortClosedCountedThisBlock::<Test>::get(netuid))
        );
        assert_eq!(counted, u128::from(pos.opening_tao()));
        assert_eq!(
            view.cap_room,
            Lending::short_cap_room(
                view.pool_tao,
                u64::try_from(counted).unwrap(),
                share,
                crate::ShortFunding::<Test>::get()
            )
        );
        // The proceeds book still reports the TAO actually held.
        assert_eq!(view.short_proceeds_total, pos.proceeds);
        // And the room is smaller than a proceeds-based count would leave.
        assert!(
            view.cap_room
                < Lending::short_cap_room(
                    view.pool_tao,
                    pos.proceeds,
                    share,
                    crate::ShortFunding::<Test>::get()
                )
        );
    });
}
