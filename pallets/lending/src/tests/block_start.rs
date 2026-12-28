//! The checks of an open read the pool of the start of the block (`pool`), so a trade
//! earlier in the same block does not move them.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, traits::Hooks};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    BlockStartPools, Error, ShortParamsStore, WeightInfo,
    math::{short_cover, value_floor},
    pool::Pool,
};

fn open(
    who: U256,
    netuid: NetUid,
    q: u64,
    collateral: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0)
}

/// The pool the block hook recorded for this block.
fn start(netuid: NetUid) -> Pool {
    Lending::block_start_pool(netuid).expect("the hook recorded the pool")
}

/// A buy of alpha with `tao` by a fresh coldkey, in the current block: the pool TAO and the
/// spot price rise. Returns the buyer and its hotkey.
fn pump(netuid: NetUid, index: u64, tao: u64) -> (U256, U256) {
    let cold = stake_external(netuid, index, tao);
    (cold, U256::from(30_000 + index))
}

/// The buyer of a [`pump`] sells all the alpha it bought, in the current block.
fn unpump(netuid: NetUid, (cold, hot): (U256, U256)) {
    let alpha = stake_on(cold, hot, netuid);
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(cold),
        hot,
        netuid,
        AlphaBalance::from(alpha)
    ));
}

/// A sale of `alpha` of the stake of `who` on the hotkey of the tests' longs, in the
/// current block: the pool TAO and the spot price fall.
fn dump(netuid: NetUid, who: U256, alpha: u64) {
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(who),
        long_hotkey(),
        netuid,
        AlphaBalance::from(alpha)
    ));
}

#[test]
fn the_hook_records_the_pool_of_every_live_subnet_at_the_start_of_the_block() {
    new_test_ext().execute_with(|| {
        let first = lending_subnet();
        let second = another_subnet(1);
        set_spot(second, 0.25);
        step_lending(1);
        let now = System::block_number();
        for netuid in [first, second] {
            let recorded = BlockStartPools::<Test>::get(netuid).unwrap();
            assert_eq!(recorded.at, now);
            assert_eq!(recorded.tao, pool_tao(netuid));
            assert_eq!(recorded.alpha, pool_alpha(netuid));
            assert_eq!(recorded.spot, spot(netuid));
            assert_eq!(
                start(netuid),
                Pool {
                    tao: pool_tao(netuid),
                    alpha: pool_alpha(netuid),
                    spot: spot(netuid),
                }
            );
        }
        // The root subnet has no pool and no record.
        assert!(!BlockStartPools::<Test>::contains_key(NetUid::ROOT));
        assert_eq!(BlockStartPools::<Test>::iter().count(), 2);

        // A trade in the block moves the live pool and not the record.
        let before = start(first);
        pump(first, 1, 5_000 * RAO);
        assert!(pool_tao(first) > before.tao && spot(first) > before.spot);
        assert_eq!(start(first), before);
        // The next block begins with the pool the trade left.
        step_lending(1);
        assert_eq!(start(first).tao, pool_tao(first));
        assert_eq!(start(first).spot, spot(first));
        assert!(start(first).tao > before.tao);

        // A record of an earlier block is not read.
        System::set_block_number(System::block_number() + 1);
        assert_eq!(Lending::block_start_pool(first), None);

        // The settlement of a dissolved subnet drops its record, and a subnet being
        // dissolved gets no new one.
        Lending::on_initialize(System::block_number());
        flag(second);
        step_lending(1);
        assert_eq!(
            BlockStartPools::<Test>::get(second).unwrap().at + 1,
            System::block_number()
        );
        dissolve_rest(second);
        assert!(!BlockStartPools::<Test>::contains_key(second));
        assert_invariants();
    });
}

#[test]
fn the_pool_is_recorded_only_while_a_switch_is_on_and_no_short_opens_before_a_record() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        BlockStartPools::<Test>::remove(netuid);
        // The idle hook, the always-on slow cover price walk (one trading subnet), and
        // the reads that find the schedule empty.
        let idle = <() as WeightInfo>::on_initialize_idle()
            .saturating_add(Lending::short_slow_price_update_weight(1))
            .saturating_add(Lending::schedule_reads_weight(3));
        // Continuous settle averages still step for trading subnets with switches off.
        let settle = Lending::update_short_settle_prices();

        // Every switch is off: the hook reads the three switches and records nothing.
        // ShortSlowPrice still steps for the active trading subnet.
        System::set_block_number(2);
        assert_eq!(
            Lending::on_initialize(2),
            idle.saturating_add(Lending::block_start_weight(0))
                .saturating_add(settle)
        );
        assert_eq!(
            Lending::block_start_weight(0),
            <Test as frame_system::Config>::DbWeight::get().reads(3)
        );
        assert_eq!(BlockStartPools::<Test>::iter().count(), 0);
        assert!(crate::ShortSlowPrice::<Test>::contains_key(netuid));

        // Root turns shorting on in block 2. The block began with no record, so no short
        // opens in it: the open is refused as if shorting were still off.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL),
            Error::<Test>::ShortingDisabled
        );
        // The quote uses the same start-of-block pool the open needs: with no record it
        // refuses as the open does.
        assert_eq!(
            Lending::quote_open_short(netuid, Q),
            Err(Error::<Test>::ShortingDisabled.into())
        );

        // The next block has a record, and the same open goes through.
        System::set_block_number(3);
        let settle = Lending::update_short_settle_prices();
        assert_eq!(
            Lending::on_initialize(3),
            idle.saturating_add(Lending::block_start_weight(1))
                .saturating_add(settle)
        );
        assert_ok!(open(alice(), netuid, Q, COLLATERAL));

        // Any one switch keeps the record going.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        step_lending(1);
        assert_eq!(
            BlockStartPools::<Test>::get(netuid).unwrap().at,
            System::block_number()
        );
        assert_invariants();
    });
}

// The attack: buy alpha, open a short on the pumped pool in the same block, and sell the
// alpha back. The pump raises the live pool TAO, which would raise the room under the
// open-interest cap, and it raises the live spot price, which would let a short below the
// minimum size open. The checks read the pool of the start of the block: the pump moves
// none of them.
#[test]
fn a_same_block_pump_does_not_move_the_checks_of_a_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let calm = start(netuid);
        let cover_bps = ShortParamsStore::<Test>::get().cover_bps;

        // The largest short the cap admits on the calm pool, by the quote, and the
        // smallest short the minimum size admits.
        let largest = |netuid: NetUid| {
            let (mut low, mut high) = (Q, 8_000 * RAO);
            while high - low > 1 {
                let mid = low + (high - low) / 2;
                if Lending::quote_open_short(netuid, mid).is_ok() {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            low
        };
        let calm_largest = largest(netuid);
        let calm_room = Lending::market_view(netuid).unwrap().cap_room;
        let min_notional = crate::LendingParamsStore::<Test>::get().min_notional;
        // One rao of notional under the minimum size at the calm price.
        let too_small = (0..)
            .map(|step| 100 * RAO - step * 1_000)
            .find(|q| value_floor(*q, calm.spot) < min_notional)
            .unwrap();
        assert_noop!(
            open(alice(), netuid, too_small, COLLATERAL),
            Error::<Test>::BelowMinNotional
        );
        assert_noop!(
            open(alice(), netuid, calm_largest + 1, 10_000 * RAO),
            Error::<Test>::ShortInterestCapExceeded
        );

        // The pump, in the same block: 10,000 TAO into a pool of 50,000.
        let pumper = pump(netuid, 1, 10_000 * RAO);
        assert!(pool_tao(netuid) > calm.tao + 9_000 * RAO);
        assert!(spot(netuid).to_num::<f64>() > calm.spot.to_num::<f64>() * 1.3);
        assert_eq!(start(netuid), calm);

        // The live pool would let both through: its spot and its TAO rose. The quote
        // matches the open and still refuses both on the calm start-of-block checks.
        // Lift-funded room divides by `2*BPS + share`, so a +10k TAO pump grows room by
        // ~49.75 RAO at the default 100 bps share — still clearly above the calm room.
        assert!(value_floor(too_small, spot(netuid)) >= min_notional);
        let live_room = Lending::market_view(netuid).unwrap().cap_room;
        assert!(live_room > calm_room + 40 * RAO);
        assert_eq!(
            Lending::quote_open_short(netuid, too_small),
            Err(Error::<Test>::BelowMinNotional.into())
        );
        assert_eq!(
            Lending::quote_open_short(netuid, calm_largest + 1),
            Err(Error::<Test>::ShortInterestCapExceeded.into())
        );
        assert_noop!(
            open(alice(), netuid, too_small, COLLATERAL),
            Error::<Test>::BelowMinNotional
        );
        assert_noop!(
            open(alice(), netuid, calm_largest + 1, 10_000 * RAO),
            Error::<Test>::ShortInterestCapExceeded
        );

        // A short that does open in the pumped block is held to the calm price: its size
        // is `q * spot` at the start of the block, and its cover is on that size or on its
        // proceeds, whichever is larger. The pumped sale pays more than the calm size.
        assert_ok!(open(alice(), netuid, Q, 10_000 * RAO));
        let pos = position(alice(), netuid).unwrap();
        let notional = value_floor(Q, calm.spot);
        assert!(pos.proceeds > notional);
        let cover = short_cover(Q, pos.proceeds, calm.spot, cover_bps).unwrap();
        assert_eq!(
            cover,
            (u128::from(pos.proceeds) * u128::from(cover_bps)).div_ceil(10_000) as u64
        );
        // The cap counted B + L on min(start unchanged, live after the op).
        assert!(crate::math::within_share(
            u128::from(pos.opening_tao().saturating_add(pos.lifted_tao)),
            calm.tao.min(pool_tao(netuid)),
            100
        ));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));

        // The pumper sells the alpha back in the same block: the pump was never the pool
        // of a block's start.
        unpump(netuid, pumper);
        assert_eq!(start(netuid), calm);
        step_lending(1);
        assert_eq!(start(netuid).tao, pool_tao(netuid));
        assert!(start(netuid).tao < calm.tao + 100 * RAO);
        assert_invariants();
    });
}

// A same-block pump raises the live spot and the live pool TAO. The open-short preview
// must still use the start-of-block pool (spot, slow cover price, and the 1% L+P limit),
// or it would disagree with the real open.
#[test]
fn quote_open_short_matches_the_open_after_a_same_block_trade() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let calm = start(netuid);
        let min_notional = crate::LendingParamsStore::<Test>::get().min_notional;
        let too_small = (0..)
            .map(|step| 100 * RAO - step * 1_000)
            .find(|q| value_floor(*q, calm.spot) < min_notional)
            .unwrap();

        pump(netuid, 1, 10_000 * RAO);
        assert!(spot(netuid).to_num::<f64>() > calm.spot.to_num::<f64>() * 1.3);
        // Live pool alone would accept this size; start-of-block checks refuse it.
        assert!(value_floor(too_small, spot(netuid)) >= min_notional);
        assert_eq!(
            Lending::quote_open_short(netuid, too_small),
            Err(Error::<Test>::BelowMinNotional.into())
        );
        assert_noop!(
            open(alice(), netuid, too_small, COLLATERAL),
            Error::<Test>::BelowMinNotional
        );

        // A size that fits the calm pool: preview and open agree on proceeds and cover.
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_eq!(quote.notional, value_floor(Q, calm.spot));
        assert_ok!(open(bob(), netuid, Q, quote.min_collateral));
        let pos = position(bob(), netuid).unwrap();
        assert_eq!(pos.proceeds, quote.proceeds);
        assert_eq!(pos.collateral + pos.proceeds, quote.cover);
        assert_invariants();
    });
}

// A pump that is left in the pool is the pool of the next block: the checks follow the
// pool from block to block, and only a trade of the same block is left out.
#[test]
fn a_pump_counts_from_the_next_block() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let calm = start(netuid);
        pump(netuid, 1, 10_000 * RAO);
        step_lending(1);
        assert_eq!(start(netuid).tao, pool_tao(netuid));
        assert!(start(netuid).spot > calm.spot);
        // The quote of this block (after the pump is the start-of-block pool) is the open.
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_noop!(
            open(alice(), netuid, Q, quote.min_collateral - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(alice(), netuid, Q, quote.min_collateral));
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.proceeds, quote.proceeds);
        assert_invariants();
    });
}

// The other direction: a sale of alpha in the same block lowers the live spot price, so
// the live pool would ask a short for less cover. The cover is on the price of the start
// of the block: the dump does not lower it.
#[test]
fn a_same_block_dump_does_not_lower_the_cover_of_a_short() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        let calm = start(netuid);
        let cover_bps = ShortParamsStore::<Test>::get().cover_bps;
        let calm_quote = Lending::quote_open_short(netuid, Q).unwrap();

        dump(netuid, bob(), 50_000 * RAO);
        assert!(spot(netuid).to_num::<f64>() < calm.spot.to_num::<f64>() * 0.9);
        assert!(pool_tao(netuid) < calm.tao);
        assert_eq!(start(netuid), calm);

        // The live spot fell, but cover still uses max(start-of-block spot, slow price),
        // both still calm in this block. Proceeds from the dumped sale may change the
        // quote's min collateral through max(P, q * p_cover); cover itself does not fall.
        let dumped = Lending::quote_open_short(netuid, Q).unwrap();
        let cover_spot = Lending::cover_spot(netuid, calm.spot);
        assert_eq!(cover_spot, calm.spot);
        let cover = short_cover(Q, dumped.proceeds, cover_spot, cover_bps).unwrap();
        assert_eq!(dumped.cover, cover);
        assert_eq!(
            cover,
            (u128::from(value_floor(Q, calm.spot).max(dumped.proceeds)) * u128::from(cover_bps))
                .div_ceil(10_000) as u64
        );
        let _ = calm_quote;
        assert_noop!(
            open(alice(), netuid, Q, cover - dumped.proceeds - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(alice(), netuid, Q, cover - dumped.proceeds));
        assert_eq!(position(alice(), netuid).unwrap().proceeds, dumped.proceeds);
        assert_invariants();
    });
}

// The attack on a long: buy alpha, open a long on the pumped pool in the same block, and
// sell the alpha back. The pump raises the live pool TAO: the lift is a smaller share of a
// larger pool, so the live pool has more room under the lift cap and asks for less cover.
// The open must pass on the pool of the start of the block too, so the pump stretches
// neither. Both kinds of long run the same checks.
#[test]
fn a_same_block_pump_does_not_stretch_the_cap_or_the_cover_of_a_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        step_lending(1);
        let calm = start(netuid);
        let lift = 400 * RAO;
        let calm_room = Lending::market_view(netuid).unwrap().long_cap_room;
        let calm_least = least_collateral_for(netuid, lift);

        let pumper = pump(netuid, 1, 10_000 * RAO);
        assert_eq!(start(netuid), calm);
        // The live pool: more room and less cover.
        let pumped_room = Lending::market_view(netuid).unwrap().long_cap_room;
        let pumped_least = least_collateral_for(netuid, lift);
        assert!(pumped_room > calm_room + 50 * RAO);
        assert!(pumped_least < calm_least / 10 * 9);

        for open in [open_long, open_buy_long] {
            // A lift the pumped pool has room for, and the calm pool has not.
            assert_noop!(
                open(alice(), netuid, pumped_room, START_STAKE),
                Error::<Test>::LongInterestCapExceeded
            );
            // The collateral the pumped pool asks for, and one rao under what the calm
            // pool asks for.
            assert_noop!(
                open(alice(), netuid, lift, pumped_least),
                Error::<Test>::CoverageNotMet
            );
            assert_noop!(
                open(alice(), netuid, lift, calm_least - 1),
                Error::<Test>::CoverageNotMet
            );
        }
        // The cover of the calm pool opens the long. The lift itself is taken from the
        // live pool, in its own ratio, so the price does not move.
        let (live_tao, live_alpha) = (pool_tao(netuid), pool_alpha(netuid));
        let price = spot(netuid);
        assert_ok!(open_long(alice(), netuid, lift, calm_least));
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(
            u128::from(pos.lifted_alpha),
            u128::from(lift) * u128::from(live_alpha) / u128::from(live_tao)
        );
        let moved = (spot(netuid).to_num::<f64>() / price.to_num::<f64>() - 1.0).abs();
        assert!(moved < 1e-9, "the lift moved the price by {moved}");
        assert_ok!(open_buy_long(bob(), netuid, 50 * RAO, calm_least));

        unpump(netuid, pumper);
        assert_invariants();
    });
}

// The other direction: a sale of alpha in the same block makes the live pool smaller, so
// the lift is a larger share of it. The pool of the start of the block has more room and
// asks for less cover than the live pool. The open must pass on the live pool too.
#[test]
fn a_same_block_dump_does_not_loosen_the_cap_or_the_cover_of_a_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        step_lending(1);
        let calm = start(netuid);
        let lift = 300 * RAO;
        let calm_room = Lending::market_view(netuid).unwrap().long_cap_room;
        let calm_least = least_collateral_for(netuid, lift);

        dump(netuid, bob(), 80_000 * RAO);
        assert_eq!(start(netuid), calm);
        let dumped_room = Lending::market_view(netuid).unwrap().long_cap_room;
        let dumped_least = least_collateral_for(netuid, lift);
        assert!(dumped_room < calm_room - 50 * RAO);
        assert!(dumped_least > calm_least / 10 * 11);

        for open in [open_long, open_buy_long] {
            assert_noop!(
                open(alice(), netuid, calm_room, START_STAKE),
                Error::<Test>::LongInterestCapExceeded
            );
            assert_noop!(
                open(alice(), netuid, lift, calm_least),
                Error::<Test>::CoverageNotMet
            );
            assert_noop!(
                open(alice(), netuid, lift, dumped_least - 1),
                Error::<Test>::CoverageNotMet
            );
        }
        assert_ok!(open_long(alice(), netuid, lift, dumped_least));
        assert_invariants();
    });
}

#[test]
fn no_long_opens_in_the_block_that_turns_the_first_switch_on() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        give_stake(alice(), long_hotkey(), netuid, START_STAKE);
        BlockStartPools::<Test>::remove(netuid);
        step_lending(1);
        assert_eq!(BlockStartPools::<Test>::iter().count(), 0);
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        // The quotes read the pool as it is.
        assert_ok!(Lending::quote_open_long(netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(Lending::quote_open_buy_long(netuid, LIFT, LONG_COLLATERAL));
        step_lending(1);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn single_pass_hook_preserves_pre_step_seed_and_non_trading_gating() {
    new_test_ext().execute_with(|| {
        let trading = lending_subnet();
        let non_trading = lending_subnet();
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(non_trading);

        // Remove settle snapshots so the fused hook seeds ShortSettlePrice from
        // max(pre-step ShortSlowPrice, SubnetMovingPrice) before stepping ShortSlowPrice.
        crate::ShortSettlePrice::<Test>::remove(trading);
        crate::ShortSettleAlpha::<Test>::remove(trading);
        crate::ShortSettlePrice::<Test>::remove(non_trading);
        crate::ShortSettleAlpha::<Test>::remove(non_trading);
        crate::ShortSlowPrice::<Test>::remove(non_trading);

        let pre_step_slow = crate::math::Price::from_num(5);
        crate::ShortSlowPrice::<Test>::insert(trading, pre_step_slow);
        pallet_subtensor::SubnetMovingPrice::<Test>::insert(
            trading,
            substrate_fixed::types::I96F32::from_num(0),
        );

        let live_spot = Lending::spot_price(trading);
        assert!(live_spot < pre_step_slow);

        step_lending(1);

        // Settle seeded from pre-step slow, then slow stepped down toward spot.
        assert_eq!(
            crate::ShortSettlePrice::<Test>::get(trading),
            Some(pre_step_slow)
        );
        assert!(crate::ShortSlowPrice::<Test>::get(trading).unwrap() < pre_step_slow);
        assert_eq!(
            crate::ShortSettleAlpha::<Test>::get(trading),
            Some(pool_alpha(trading))
        );

        // Non-trading subnet skips settle averages but still steps ShortSlowPrice and BlockStartPools.
        assert!(!crate::ShortSettlePrice::<Test>::contains_key(non_trading));
        assert!(!crate::ShortSettleAlpha::<Test>::contains_key(non_trading));
        assert_eq!(
            crate::ShortSlowPrice::<Test>::get(non_trading),
            Some(Lending::spot_price(non_trading))
        );
        assert_eq!(
            BlockStartPools::<Test>::get(non_trading).unwrap().at,
            System::block_number()
        );

        // Negative I96F32 moving price saturates to 0 even when ShortSlowPrice is 0.
        crate::ShortSettlePrice::<Test>::remove(trading);
        crate::ShortSettleAlpha::<Test>::remove(trading);
        crate::ShortSlowPrice::<Test>::insert(trading, crate::math::Price::from_num(0));
        pallet_subtensor::SubnetMovingPrice::<Test>::insert(
            trading,
            substrate_fixed::types::I96F32::from_num(-2),
        );
        step_lending(1);
        assert_eq!(
            crate::ShortSettlePrice::<Test>::get(trading),
            Some(crate::math::Price::from_num(0))
        );

        // Direct integer I96F32 -> U64F64 conversion preserves the 2^-32 LSB above 2^21
        // (which an f64 round-trip would round away).
        crate::ShortSettlePrice::<Test>::remove(trading);
        crate::ShortSettleAlpha::<Test>::remove(trading);
        let exact_i96 = substrate_fixed::types::I96F32::from_bits(((1_i128 << 22) << 32) | 1);
        pallet_subtensor::SubnetMovingPrice::<Test>::insert(trading, exact_i96);
        step_lending(1);
        assert_eq!(
            crate::ShortSettlePrice::<Test>::get(trading),
            Some(crate::math::Price::from_bits(
                ((1_u128 << 22) << 64) | (1_u128 << 32)
            ))
        );
    });
}

#[test]
fn a1_5_reserve_reuse_and_unchanged_ema_write_skipping_preserve_key_presence_and_weight() {
    let mut ext = new_test_ext();
    let mut dyn_net = NetUid::from(0);
    let mut zero_alpha_net = NetUid::from(0);
    let mut stable_net = NetUid::from(0);

    ext.execute_with(|| {
        dyn_net = lending_subnet();
        zero_alpha_net = another_subnet(1);
        stable_net = another_subnet(2);

        // Zero-alpha dynamic subnet: `current_alpha_price_with_reserves` returns (0, None, Some(0)).
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(zero_alpha_net, AlphaBalance::ZERO);
        // Stable subnet (mechanism 0): `current_alpha_price_with_reserves` returns (1, None, None).
        pallet_subtensor::SubnetMechanism::<Test>::insert(stable_net, 0);

        // Remove EMA keys so we verify absent-key materialization even when seeded with 0.
        for net in [dyn_net, zero_alpha_net, stable_net] {
            crate::ShortSlowPrice::<Test>::remove(net);
            crate::ShortSettlePrice::<Test>::remove(net);
            crate::ShortSettleAlpha::<Test>::remove(net);
        }
        // Make `moving_price_step_with` return 0 on the next step for `dyn_net` by setting
        // `FirstEmissionBlockNumber == current_block + 1` after seeding, and test steady state.
        let now = System::block_number() + 1;
        System::set_block_number(now);
        Lending::on_initialize(now);

        // All three subnets must have exact `BlockStartPools` records from reserve reuse / fallback.
        for net in [dyn_net, zero_alpha_net, stable_net] {
            let rec = BlockStartPools::<Test>::get(net).expect("block start recorded");
            assert_eq!(rec.at, now);
            assert_eq!(rec.tao, pool_tao(net));
            assert_eq!(rec.alpha, pool_alpha(net));
            assert_eq!(rec.spot, spot(net));
            assert!(crate::ShortSlowPrice::<Test>::contains_key(net));
            assert!(crate::ShortSettlePrice::<Test>::contains_key(net));
            assert!(crate::ShortSettleAlpha::<Test>::contains_key(net));
        }

        // Absent-key materialization with zero value: `zero_alpha_net` has spot == 0 and alpha == 0.
        assert_eq!(
            crate::ShortSlowPrice::<Test>::get(zero_alpha_net),
            Some(crate::math::Price::from_num(0))
        );
        assert_eq!(
            crate::ShortSettlePrice::<Test>::get(zero_alpha_net),
            Some(crate::math::Price::from_num(0))
        );
        assert_eq!(
            crate::ShortSettleAlpha::<Test>::get(zero_alpha_net),
            Some(0)
        );

        // Set `dyn_net` reserves so spot == 1.0 (exact fixed point for `a*spot + (1-a)*spot`),
        // seed all three EMAs to exact steady-state values, and set `FirstEmissionBlockNumber`
        // so `moving_price_step_with == 0` -> `next == old` for all three EMAs (verifying writes
        // are skipped while returned `on_initialize` Weight is preserved).
        pallet_subtensor::SubnetTAO::<Test>::insert(
            dyn_net,
            subtensor_runtime_common::TaoBalance::from(POOL_TAO),
        );
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(dyn_net, AlphaBalance::from(POOL_TAO));
        let dyn_spot = spot(dyn_net);
        assert_eq!(dyn_spot, crate::math::Price::from_num(1));
        let dyn_alpha = pool_alpha(dyn_net);
        crate::ShortSlowPrice::<Test>::insert(dyn_net, dyn_spot);
        crate::ShortSettlePrice::<Test>::insert(dyn_net, dyn_spot);
        crate::ShortSettleAlpha::<Test>::insert(dyn_net, dyn_alpha);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::insert(dyn_net, now + 2);
        // Turn switches off so `BlockStartPools` isn't written either, isolating EMA writes.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
    });
    ext.commit_all().unwrap();

    let slow_key = crate::ShortSlowPrice::<Test>::hashed_key_for(dyn_net);
    let settle_price_key = crate::ShortSettlePrice::<Test>::hashed_key_for(dyn_net);
    let settle_alpha_key = crate::ShortSettleAlpha::<Test>::hashed_key_for(dyn_net);
    let zero_slow_key = crate::ShortSlowPrice::<Test>::hashed_key_for(zero_alpha_net);
    let zero_settle_price_key = crate::ShortSettlePrice::<Test>::hashed_key_for(zero_alpha_net);
    let zero_settle_alpha_key = crate::ShortSettleAlpha::<Test>::hashed_key_for(zero_alpha_net);

    let mut actual_weight = frame_support::weights::Weight::zero();
    let mut expected_weight = frame_support::weights::Weight::zero();
    ext.execute_with(|| {
        let next_block = System::block_number() + 1;
        System::set_block_number(next_block);
        // Compute expected settle weight (3 trading subnets at steady state, plus 2 reads if ROOT is added).
        let idle = <() as WeightInfo>::on_initialize_idle()
            .saturating_add(Lending::short_slow_price_update_weight(3))
            .saturating_add(Lending::block_start_weight(0))
            .saturating_add(Lending::schedule_reads_weight(3));
        let root_reads = if pallet_subtensor::NetworksAdded::<Test>::get(NetUid::ROOT) {
            2
        } else {
            0
        };
        let expected_settle =
            <Test as frame_system::Config>::DbWeight::get().reads_writes(30 + root_reads, 6);
        expected_weight = idle.saturating_add(expected_settle);
        actual_weight = Lending::on_initialize(next_block);
    });

    assert_eq!(
        actual_weight, expected_weight,
        "A1.5/A1.6 must preserve exact on_initialize Weight"
    );
    let written_keys: alloc::collections::BTreeSet<Vec<u8>> = ext
        .overlayed_changes()
        .changes()
        .map(|(k, _)| k.to_vec())
        .collect();
    assert!(
        !written_keys.contains(&slow_key),
        "unchanged ShortSlowPrice write should be skipped"
    );
    assert!(
        !written_keys.contains(&settle_price_key),
        "unchanged ShortSettlePrice write should be skipped"
    );
    assert!(
        !written_keys.contains(&settle_alpha_key),
        "unchanged ShortSettleAlpha write should be skipped"
    );
    assert!(
        !written_keys.contains(&zero_slow_key),
        "unchanged zero ShortSlowPrice write should be skipped"
    );
    assert!(
        !written_keys.contains(&zero_settle_price_key),
        "unchanged zero ShortSettlePrice write should be skipped"
    );
    assert!(
        !written_keys.contains(&zero_settle_alpha_key),
        "unchanged zero ShortSettleAlpha write should be skipped"
    );
    ext.execute_with(|| {
        assert_invariants();
    });
}

#[test]
fn a1_6_try_state_rejects_dissolving_subnet_in_networks_added() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::do_try_state());

        // Proper dissolution removes from `NetworksAdded` before setting `PendingDissolution`.
        let dissolved = another_subnet(1);
        flag(dissolved);
        assert!(!pallet_subtensor::NetworksAdded::<Test>::get(dissolved));
        assert_ok!(Lending::do_try_state());

        // Corrupted state: live in `NetworksAdded` while marked `PendingDissolution`.
        pallet_subtensor::SubnetState::<Test>::insert(
            netuid,
            pallet_subtensor::SubnetLifecycleState::PendingDissolution,
        );
        assert!(
            Lending::do_try_state().is_err(),
            "try_state must reject a live NetworksAdded subnet marked PendingDissolution"
        );

        // Same when marked `Dissolving`.
        pallet_subtensor::SubnetState::<Test>::insert(
            netuid,
            pallet_subtensor::SubnetLifecycleState::Dissolving,
        );
        assert!(
            Lending::do_try_state().is_err(),
            "try_state must reject a live NetworksAdded subnet marked Dissolving"
        );

        // Restoring valid lifecycle state passes again.
        pallet_subtensor::SubnetState::<Test>::insert(
            netuid,
            pallet_subtensor::SubnetLifecycleState::Started,
        );
        assert_ok!(Lending::do_try_state());
    });
}
