//! Benchmarks of every call and of the work the hooks run, for shorts and for longs: the
//! step of the debt indexes, the scheduled charges, the due bucket scan, the expiries, the
//! dissolution settlement and the coldkey-swap re-key.
//!
//! The pool is a real subnet pool and every trade is the swap the chain runs. The hook
//! benchmarks measure the costliest kind of each unit of work. For a short: a charge that
//! defaults it (interest, buy-back, burn, residual alpha), an expiry that closes in
//! full, a settlement that pays both the pot and the holder. For a long: a charge that
//! sells collateral for its interest, a charge that sells all of it and defaults, an
//! expiry (an interest sale, then a default that sizes the collateral it keeps, refunds
//! the rest to a hotkey it has to create again and deposits into the pool), a settlement
//! that deducts its debt and pays the holder out of the pot. Every charge and every expiry
//! of a block is on a subnet of its own, so each one reads and writes its own pool: the
//! most storage one item can touch. The hook charges each item it ran at the slope of its
//! measurement, so a block with more items than the measured range is charged by the same
//! line.
//!
//! A long sizes the collateral it sells or keeps with the direct pool formula
//! (`Pallet::alpha_to_raise`): one estimate, then one sale. There is no iterative search
//! and no probe-count padding on the measured weights.
//!
//! FILL-IN (benchmarks): `sale_probes` was removed with that padding. `charge_due_longs`,
//! `default_due_longs`, `expire_longs`, and `close_long` were last measured on reference
//! hardware on 2026-12-06 after the formula landed; re-run those on reference hardware
//! when convenient. Do not invent replacement numbers here.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use alloc::vec::Vec;
use frame_benchmarking::v2::*;
use frame_support::{
    BoundedVec,
    traits::{Get, Hooks},
};
use frame_system::{RawOrigin, pallet_prelude::BlockNumberFor};
use pallet_subtensor::{
    DissolveCleanupQueue, FirstEmissionBlockNumber, LendingInterface, NetworkRegistrationAllowed,
    NetworksAdded, SubnetAlphaIn, SubnetAlphaOut, SubnetLifecycleState, SubnetMechanism,
    SubnetMovingPrice, SubnetState, SubnetTAO, SubtokenEnabled, TotalStake,
};
use sp_runtime::traits::Saturating;
use substrate_fixed::types::I96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    BenchmarkHelper, BuyLongPositions, Call, Config, DebtIndexes, HolderPositions,
    IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore, LongLiftTotal,
    LongParamsStore, LongPositions, Pallet, Positions, Schedule, ShortFunding, ShortParamsStore,
    ShortProceedsTotal, SyntheticOutstanding, TotalPositions,
    longs::LongOf,
    math::RAO,
    migrations,
    params::{LendingParams, LongParams, ShortParams},
    types::{LongAccrual, Position, ShortKind, Side},
};

/// The TAO on the root subnet: with a million alpha on each benchmark subnet, a root
/// proportion of about 15% at the launch TAO weight.
const ROOT_TAO: u64 = 1_000_000 * RAO;
/// The benchmark pool: 50,000 TAO against 500,000 alpha. One pool per subnet, and a benchmark
/// with one subnet per short stays far below the TAO supply.
const POOL_TAO: u64 = 50_000 * RAO;
const POOL_ALPHA: u64 = 500_000 * RAO;
/// One benchmark short: 100 alpha, about 10 TAO, with 40 TAO of collateral.
const SHORT_Q: u64 = 100 * RAO;
const SHORT_COLLATERAL: u64 = 40 * RAO;
/// One benchmark long: 10 TAO lifted against 1,000 alpha, which sells for about 100 TAO.
const LONG_LIFT: u64 = 10 * RAO;
const LONG_COLLATERAL: u64 = 1_000 * RAO;
/// The most positions of one side the settlement benchmarks settle. The settlement of a
/// dissolved subnet has no limit; its weight is this measurement, extended in a line.
const MAX_BENCHED_POSITIONS: u32 = 128;
/// The alpha the cleanup counted for the subnet of the settlement benchmarks: its pot is
/// split over this and the collateral of its longs.
const COUNTED_ALPHA: u128 = 1_000_000 * RAO as u128;
/// The most subnets the debt-index benchmark steps: the default subnet limit of the chain.
const MAX_INDEXED_SUBNETS: u32 = 128;
/// The most charges the charge benchmarks run in one block. It is the range of the linear
/// measurement, not a limit of the hook: the hook runs every charge that fires.
const MAX_BENCHED_CHARGES: u32 = 64;
/// The most ends the end benchmarks run in one block: the range of the measurement, as for
/// the charges.
const MAX_BENCHED_EXPIRIES: u32 = 16;

fn fund<T: Config>(who: &T::AccountId, tao: u64) {
    let credit = pallet_subtensor::Pallet::<T>::mint_tao(TaoBalance::from(tao));
    let _ = pallet_subtensor::Pallet::<T>::spend_tao(who, credit, TaoBalance::from(tao));
}

fn holder<T: Config>(index: u32) -> T::AccountId {
    let who: T::AccountId = account("holder", index, 0);
    fund::<T>(&who, 1_000 * RAO);
    who
}

/// The hotkey the benchmark longs take their collateral from. It has no hotkey account, so
/// a default that refunds collateral creates one: the costliest refund.
fn long_hotkey<T: Config>() -> T::AccountId {
    account("hotkey", 0, 0)
}

/// A funded holder with the collateral of a benchmark long staked on `netuid`.
fn long_holder<T: Config>(index: u32, netuid: NetUid) -> T::AccountId {
    let who = holder::<T>(index);
    let alpha = AlphaBalance::from(LONG_COLLATERAL);
    pallet_subtensor::Pallet::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &long_hotkey::<T>(),
        &who,
        netuid,
        alpha,
    );
    SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_add(alpha));
    who
}

/// The chain the benchmarks run on: the parameters stored, a known block author, shorting
/// and longing on, and room under the open-interest caps for every position a benchmark
/// opens.
fn setup_chain<T: Config>() {
    migrations::initialize::<T>();
    let _ = pallet_subtensor::Pallet::<T>::start_flow();
    <T as Config>::BenchmarkHelper::setup_block_author();
    IsShortingEnabled::<T>::put(true);
    IsLongingEnabled::<T>::put(true);
    ShortParamsStore::<T>::put(ShortParams {
        max_short_share_bps: 10_000,
        ..ShortParams::default()
    });
    LongParamsStore::<T>::put(LongParams {
        max_long_share_bps: 10_000,
        ..LongParams::default()
    });
    LendingParamsStore::<T>::put(LendingParams {
        min_notional: RAO,
        ..LendingParams::default()
    });
    // TAO on the root subnet: every subnet has a root proportion above zero, and so a
    // staker yield that puts its base rate above the APR.
    SubnetTAO::<T>::insert(NetUid::ROOT, TaoBalance::from(ROOT_TAO));
}

/// A live subnet in the emission set with the benchmark pool.
fn setup_subnet<T: Config>(netuid: NetUid) {
    pallet_subtensor::Pallet::<T>::init_new_network(netuid, 100);
    SubnetMechanism::<T>::insert(netuid, 1u16);
    SubtokenEnabled::<T>::insert(netuid, true);
    FirstEmissionBlockNumber::<T>::insert(netuid, 0);
    NetworkRegistrationAllowed::<T>::insert(netuid, true);
    SubnetTAO::<T>::insert(netuid, TaoBalance::from(POOL_TAO));
    SubnetAlphaIn::<T>::insert(netuid, AlphaBalance::from(POOL_ALPHA));
    SubnetAlphaOut::<T>::insert(netuid, AlphaBalance::from(POOL_ALPHA));
    if let Some(subnet_account) = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid) {
        fund::<T>(&subnet_account, POOL_TAO);
    }
    TotalStake::<T>::mutate(|total| *total = total.saturating_add(TaoBalance::from(POOL_TAO)));
    pallet_subtensor_swap::PalSwapInitialized::<T>::insert(netuid, true);
    pallet_subtensor_swap::FeeRate::<T>::insert(netuid, 33);
    // Keep SubnetMovingPrice at spot for ranking fixtures; dissolution settlement seeds
    // from the live pool spot on its own.
    SubnetMovingPrice::<T>::insert(
        netuid,
        I96F32::saturating_from_num(Pallet::<T>::spot_price(netuid)),
    );
    // The pool the block began with: the checks of an open read it.
    Pallet::<T>::record_block_start_pool(netuid, frame_system::Pallet::<T>::block_number());
}

/// [`setup_chain`] with one subnet.
fn setup_market<T: Config>(netuid: NetUid) {
    setup_chain::<T>();
    setup_subnet::<T>(netuid);
}

/// The subnet of the benchmark short number `index`.
fn subnet_of(index: u32) -> NetUid {
    NetUid::from(index.saturating_add(1) as u16)
}

/// Opens `count` benchmark shorts in the current block, each by its own holder on a subnet of
/// its own (see [`subnet_of`]).
fn open_shorts_on_own_subnets<T: Config>(count: u32) -> Vec<T::AccountId> {
    setup_chain::<T>();
    (0..count)
        .map(|index| {
            let netuid = subnet_of(index);
            setup_subnet::<T>(netuid);
            let who = holder::<T>(index);
            Pallet::<T>::do_open_short(&who, netuid, SHORT_Q, SHORT_COLLATERAL, 0)
                .expect("the benchmark short opens");
            who
        })
        .collect()
}

/// Opens `count` benchmark shorts on `netuid`, one per holder, in the current block.
fn open_shorts<T: Config>(netuid: NetUid, count: u32) -> Vec<T::AccountId> {
    (0..count)
        .map(|index| {
            let who = holder::<T>(index);
            Pallet::<T>::do_open_short(&who, netuid, SHORT_Q, SHORT_COLLATERAL, 0)
                .expect("the benchmark short opens");
            who
        })
        .collect()
}

/// Opens `count` benchmark longs in the current block, each by its own holder on a subnet of
/// its own (see [`subnet_of`]).
fn open_longs_on_own_subnets<T: Config>(count: u32) -> Vec<T::AccountId> {
    setup_chain::<T>();
    (0..count)
        .map(|index| {
            let netuid = subnet_of(index);
            setup_subnet::<T>(netuid);
            open_long_of::<T>(index, netuid)
        })
        .collect()
}

/// Opens `count` benchmark longs on `netuid`, one per holder, in the current block.
fn open_longs<T: Config>(netuid: NetUid, count: u32) -> Vec<T::AccountId> {
    (0..count)
        .map(|index| open_long_of::<T>(index, netuid))
        .collect()
}

fn open_long_of<T: Config>(index: u32, netuid: NetUid) -> T::AccountId {
    let who = long_holder::<T>(index, netuid);
    Pallet::<T>::do_open_long(
        &who,
        netuid,
        LONG_LIFT,
        LONG_COLLATERAL,
        &long_hotkey::<T>(),
    )
    .expect("the benchmark long opens");
    who
}

/// Opens one benchmark buying long on `netuid` for a fresh holder: the lift and the
/// collateral of a benchmark long, with no bound on the buy.
fn open_buy_long_of<T: Config>(index: u32, netuid: NetUid) -> T::AccountId {
    let who = long_holder::<T>(index, netuid);
    Pallet::<T>::do_open_buy_long(
        &who,
        netuid,
        LONG_LIFT,
        LONG_COLLATERAL,
        &long_hotkey::<T>(),
        0,
    )
    .expect("the benchmark buying long opens");
    who
}

/// Leaves the long of `who` a hundredth of an alpha of collateral: it sells for less than
/// the interest of one charge interval, so the next scheduled charge sells all of it and
/// defaults the long.
fn drain_long_collateral<T: Config>(netuid: NetUid, who: &T::AccountId) {
    LongPositions::<T>::mutate(netuid, who, |pos| {
        if let Some(pos) = pos {
            pos.collateral = RAO / 100;
        }
    });
}

/// Stores a long of `who` on `netuid` with its index entries, without a pool: what the
/// re-key of a coldkey swap moves.
fn insert_long_position<T: Config>(who: &T::AccountId, netuid: NetUid) {
    let now = frame_system::Pallet::<T>::block_number();
    let charge_by =
        Pallet::<T>::next_charge_by(now, LendingParamsStore::<T>::get().charge_interval_blocks);
    let seen = Pallet::<T>::open_debt_index(netuid, now, &LendingParamsStore::<T>::get()).rates;
    let pos = LongOf::<T> {
        lifted_tao: LONG_LIFT,
        lifted_alpha: 10 * LONG_LIFT,
        collateral: LONG_COLLATERAL,
        hotkey: long_hotkey::<T>(),
        opened_at: now,
        accrual: LongAccrual { seen, remainder: 0 },
        charge_by,
    };
    let hotkey = pos.hotkey.clone();
    LongPositions::<T>::insert(netuid, who, pos);
    Pallet::<T>::inc_holder_hotkey_use(who, &hotkey);
    Pallet::<T>::add_position_records(Side::Long, netuid, who, charge_by, now)
        .expect("the holder has room");
    LongLiftTotal::<T>::mutate(netuid, |total| *total = total.saturating_add(LONG_LIFT));
}

/// Flags `netuid` for dissolution, as `do_dissolve_network` does.
fn flag_dissolution<T: Config>(netuid: NetUid) {
    NetworksAdded::<T>::remove(netuid);
    SubnetState::<T>::insert(netuid, SubnetLifecycleState::PendingDissolution);
    DissolveCleanupQueue::<T>::mutate(|queue| queue.push(netuid));
}

/// Leaves the short of `who` one rao of collateral, in its books and in its custody, so its
/// next scheduled charge defaults it.
fn drain_collateral<T: Config>(netuid: NetUid, who: &T::AccountId) {
    let mut pos = Positions::<T>::get(netuid, who).expect("the short is open");
    let custody = Pallet::<T>::custody_of(who, netuid, pos.opened_at);
    Pallet::<T>::burn(&custody, pos.collateral.saturating_sub(1));
    pos.collateral = 1;
    Positions::<T>::insert(netuid, who, pos);
}

/// Raises the pool price of `netuid` six times, so that the holdings of the benchmark short
/// on it cannot buy its alpha back: the chain's full close of it fails.
fn sink_short<T: Config>(netuid: NetUid) {
    SubnetAlphaIn::<T>::insert(
        netuid,
        AlphaBalance::from(POOL_ALPHA.checked_div(6).unwrap_or_default()),
    );
}

/// Stores a short of `who` on `netuid` with its custody funded and its index entries, without
/// a pool: what the re-key of a coldkey swap moves.
fn insert_position<T: Config>(who: &T::AccountId, netuid: NetUid) {
    let now = frame_system::Pallet::<T>::block_number();
    let charge_by =
        Pallet::<T>::next_charge_by(now, LendingParamsStore::<T>::get().charge_interval_blocks);
    let seen = Pallet::<T>::open_debt_index(netuid, now, &LendingParamsStore::<T>::get()).sums;
    let pos = Position::open(
        ShortKind::Mint,
        SHORT_Q,
        0,
        10 * RAO,
        10 * RAO,
        SHORT_COLLATERAL,
        now,
        charge_by,
        seen,
    );
    fund::<T>(
        &Pallet::<T>::custody_of(who, netuid, now),
        pos.proceeds.saturating_add(pos.collateral),
    );
    Positions::<T>::insert(netuid, who, pos);
    Pallet::<T>::add_position_records(Side::Short, netuid, who, charge_by, now)
        .expect("the holder has room");
    SyntheticOutstanding::<T>::mutate(netuid, |total| *total = total.saturating_add(pos.q));
    ShortProceedsTotal::<T>::mutate(netuid, |total| *total = total.saturating_add(pos.proceeds));
    crate::ShortCapPrincipalTotal::<T>::mutate(netuid, |total| {
        *total = total.saturating_add(pos.opening_tao())
    });
}

fn set_block<T: Config>(block: BlockNumberFor<T>) {
    frame_system::Pallet::<T>::set_block_number(block);
}

/// Moves the chain `blocks` blocks on and steps the debt indexes, as the hook of the new
/// block has done before any call or any other hook work reads them. Returns the new block.
fn advance<T: Config>(blocks: u32) -> BlockNumberFor<T> {
    advance_to::<T>(frame_system::Pallet::<T>::block_number().saturating_add(blocks.into()))
}

fn advance_to<T: Config>(now: BlockNumberFor<T>) -> BlockNumberFor<T> {
    set_block::<T>(now);
    Pallet::<T>::step_debt_indexes(now);
    now
}

/// Moves the chain to the last block of the charge window of the positions opened in this
/// block: the block at which every one of them that is still to be charged fires,
/// whatever the hash of the block before.
fn advance_to_charges<T: Config>() -> BlockNumberFor<T> {
    let opened = frame_system::Pallet::<T>::block_number();
    let interval = LendingParamsStore::<T>::get().charge_interval_blocks;
    advance_to::<T>(Pallet::<T>::next_charge_by(opened, interval))
}

/// Moves the chain to the last block of the end window of the positions of `side` opened
/// in this block: the block at which every one of them that is still open ends.
fn advance_to_ends<T: Config>(side: Side) -> BlockNumberFor<T> {
    let opened = frame_system::Pallet::<T>::block_number();
    advance_to::<T>(Pallet::<T>::ends_by(side, opened))
}

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn open_short() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        let caller = holder::<T>(0);
        // The holder's list is one short of full: the longest list an open appends to.
        let held: Vec<(Side, NetUid)> = (2..=T::MaxPositionsPerHolder::get().saturating_sub(1))
            .map(|raw| (Side::Short, NetUid::from(raw as u16)))
            .collect();
        HolderPositions::<T>::insert(&caller, BoundedVec::truncate_from(held));

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            SHORT_Q,
            SHORT_COLLATERAL,
            0,
        );

        assert!(Positions::<T>::contains_key(netuid, &caller));
    }

    /// `open_short` with the collateral locked out of the caller's root stake on a hotkey
    /// the caller owns, on a holder list one short of full.
    #[benchmark]
    fn open_short_with_root_stake() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        let caller = holder::<T>(0);
        let hotkey = long_hotkey::<T>();
        pallet_subtensor::Pallet::<T>::create_account_if_non_existent(&caller, &hotkey)
            .expect("the benchmark hotkey is created");
        pallet_subtensor::Pallet::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &caller,
            NetUid::ROOT,
            AlphaBalance::from(SHORT_COLLATERAL),
        );
        let held: Vec<(Side, NetUid)> = (2..=T::MaxPositionsPerHolder::get().saturating_sub(1))
            .map(|raw| (Side::Short, NetUid::from(raw as u16)))
            .collect();
        HolderPositions::<T>::insert(&caller, BoundedVec::truncate_from(held));

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            SHORT_Q,
            SHORT_COLLATERAL,
            0,
            hotkey,
        );

        assert!(crate::ShortRootCollateral::<T>::contains_key(
            netuid, &caller
        ));
    }

    #[benchmark]
    fn close_short() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        let caller = open_shorts::<T>(netuid, 1).remove(0);
        advance::<T>(1_000);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), netuid, u64::MAX);

        assert!(!Positions::<T>::contains_key(netuid, &caller));
    }

    /// An open on a subnet that already has a long, with its dump cover: the supply of
    /// alpha, the pool's power function for the lift, for the short share and for the
    /// dumped pool, and the interest headroom.
    #[benchmark]
    fn open_long() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        open_long_of::<T>(1, netuid);
        let caller = long_holder::<T>(0, netuid);
        // The holder's list is one short of full: the longest list an open appends to.
        let held: Vec<(Side, NetUid)> = (2..=T::MaxPositionsPerHolder::get().saturating_sub(1))
            .map(|raw| (Side::Long, NetUid::from(raw as u16)))
            .collect();
        HolderPositions::<T>::insert(&caller, BoundedVec::truncate_from(held));

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            LONG_LIFT,
            LONG_COLLATERAL,
            long_hotkey::<T>(),
        );

        assert!(LongPositions::<T>::contains_key(netuid, &caller));
    }

    /// A close that sells collateral for the interest of 1,000 blocks, takes the lifted TAO
    /// and returns the collateral to a hotkey it has to create again.
    #[benchmark]
    fn close_long() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        let caller = open_longs::<T>(netuid, 1).remove(0);
        advance::<T>(1_000);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), netuid);

        assert!(!LongPositions::<T>::contains_key(netuid, &caller));
    }

    #[benchmark]
    fn set_is_longing_enabled() {
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(IsLongingEnabled::<T>::get());
    }

    /// An open of a buying long on a subnet that already has one: the checks of a long on
    /// the pool of the start of the block and on the live pool, the lift, and the buy of
    /// alpha with the lifted TAO, with its swap fee.
    #[benchmark]
    fn open_buy_long() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        IsBuyLongingEnabled::<T>::put(true);
        open_buy_long_of::<T>(1, netuid);
        let caller = long_holder::<T>(0, netuid);
        // The holder's list is one short of full: the longest list an open appends to.
        let held: Vec<(Side, NetUid)> = (2..=T::MaxPositionsPerHolder::get().saturating_sub(1))
            .map(|raw| (Side::BuyLong, NetUid::from(raw as u16)))
            .collect();
        HolderPositions::<T>::insert(&caller, BoundedVec::truncate_from(held));

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            LONG_LIFT,
            LONG_COLLATERAL,
            long_hotkey::<T>(),
            0,
        );

        assert!(BuyLongPositions::<T>::contains_key(netuid, &caller));
    }

    /// A close of a buying long that sells locked alpha for the interest of 1,000 blocks,
    /// sells more for the lifted TAO and returns the rest to a hotkey it has to create
    /// again.
    #[benchmark]
    fn close_buy_long() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        IsBuyLongingEnabled::<T>::put(true);
        let caller = open_buy_long_of::<T>(0, netuid);
        advance::<T>(1_000);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), netuid);

        assert!(!BuyLongPositions::<T>::contains_key(netuid, &caller));
    }

    #[benchmark]
    fn close_buy_long_v2() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        IsBuyLongingEnabled::<T>::put(true);
        let caller = open_buy_long_of::<T>(0, netuid);
        advance::<T>(1_000);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), netuid, u64::MAX);

        assert!(!BuyLongPositions::<T>::contains_key(netuid, &caller));
    }

    #[benchmark]
    fn set_is_buy_longing_enabled() {
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(IsBuyLongingEnabled::<T>::get());
    }

    #[benchmark]
    fn set_long_params() {
        migrations::initialize::<T>();
        let params = LongParams {
            dump_cover_bps: 20_000,
            max_long_share_bps: 200,
            max_long_duration_blocks: 100_000,
            ..LongParams::default()
        };

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(LongParamsStore::<T>::get(), params);
    }

    #[benchmark]
    fn set_is_shorting_enabled() {
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(IsShortingEnabled::<T>::get());
    }

    #[benchmark]
    fn set_short_funding() {
        #[extrinsic_call]
        _(RawOrigin::Root, ShortKind::Mint);

        assert_eq!(ShortFunding::<T>::get(), ShortKind::Mint);
    }

    #[benchmark]
    fn set_short_params() {
        migrations::initialize::<T>();
        let params = ShortParams {
            cover_bps: 50_000,
            max_short_share_bps: 200,
            max_short_duration_blocks: 100_000,
        };

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(ShortParamsStore::<T>::get(), params);
    }

    #[benchmark]
    fn set_lending_params() {
        migrations::initialize::<T>();
        let params = LendingParams {
            apr_bps: 3_000,
            ..LendingParamsStore::<T>::get()
        };

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(LendingParamsStore::<T>::get(), params);
    }

    #[benchmark]
    fn set_short_yield_per_root_proportion() {
        migrations::initialize::<T>();

        #[extrinsic_call]
        _(RawOrigin::Root, 3u32);

        assert_eq!(crate::ShortYieldPerRootProportion::<T>::get(), 3);
    }

    #[benchmark]
    fn set_long_yield_per_root_proportion() {
        migrations::initialize::<T>();

        #[extrinsic_call]
        _(RawOrigin::Root, 4u32);

        assert_eq!(crate::LongYieldPerRootProportion::<T>::get(), 4);
    }

    /// The hook of a block with a short open and nothing else to do: no expiry due and no
    /// charge due. It steps the one debt index.
    #[benchmark]
    fn on_initialize_idle() {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        open_shorts::<T>(netuid, 1);
        let now = frame_system::Pallet::<T>::block_number().saturating_add(1u32.into());
        set_block::<T>(now);

        #[block]
        {
            Pallet::<T>::on_initialize(now);
        }

        assert_eq!(TotalPositions::<T>::get(), 1);
    }

    /// The step of the debt indexes of `n` subnets with open shorts: per subnet the spot
    /// price, the staker yield of the base rate and the write of the sums.
    #[benchmark]
    fn step_debt_indexes(n: Linear<1, MAX_INDEXED_SUBNETS>) {
        open_shorts_on_own_subnets::<T>(n);
        let now = frame_system::Pallet::<T>::block_number().saturating_add(1u32.into());
        set_block::<T>(now);
        let stepped;

        #[block]
        {
            stepped = Pallet::<T>::step_debt_indexes(now);
        }

        assert_eq!(stepped, n);
        assert!(DebtIndexes::<T>::iter().all(|(_, index)| index.at == now));
    }

    /// `n` scheduled charges in one block, each of them the costliest kind: it burns the last
    /// of the collateral and defaults the short, whose proceeds buy back what they can of
    /// its alpha: that alpha is burned and the rest of `q` becomes residual alpha. A
    /// default that buys all of `q` writes no residual alpha and puts its spare TAO into
    /// the pool it has just traded on: it touches no other storage. Each short is on a
    /// subnet of its own.
    #[benchmark]
    fn charge_due(n: Linear<1, MAX_BENCHED_CHARGES>) {
        let holders = open_shorts_on_own_subnets::<T>(n);
        for (index, who) in (0u32..).zip(&holders) {
            drain_collateral::<T>(subnet_of(index), who);
        }
        let now = advance_to_charges::<T>();
        let collected;

        #[block]
        {
            collected = Pallet::<T>::collect_due(now);
        }

        assert_eq!((collected.charges, collected.defaults), (n, n));
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// Kept for the `WeightInfo` surface after the overdue path was removed. Measures the
    /// same work as a non-defaulting [`charge_due`]: a scheduled charge that burns interest
    /// and is scheduled again. Each short is on a subnet of its own.
    #[benchmark]
    fn charge_due_overdue(n: Linear<1, MAX_BENCHED_CHARGES>) {
        open_shorts_on_own_subnets::<T>(n);
        let now = advance_to_charges::<T>();
        let collected;

        #[block]
        {
            collected = Pallet::<T>::collect_due(now);
        }

        assert_eq!((collected.charges, collected.defaults), (n, 0));
        assert_eq!(TotalPositions::<T>::get(), n);
    }

    /// `n` scheduled charges of longs in one block, each of which sells collateral into the
    /// pool for its interest, burns the TAO the sale paid and is scheduled again. Each long
    /// is on a subnet of its own.
    #[benchmark]
    fn charge_due_longs(n: Linear<1, MAX_BENCHED_CHARGES>) {
        open_longs_on_own_subnets::<T>(n);
        let now = advance_to_charges::<T>();
        let collected;

        #[block]
        {
            collected = Pallet::<T>::collect_due(now);
        }

        assert_eq!((collected.long_charges, collected.defaults), (n, 0));
        assert_eq!(TotalPositions::<T>::get(), n);
    }

    /// `n` scheduled charges of longs in one block, each of which sells all of its
    /// collateral, burns the TAO the sale paid and defaults: the lifted alpha goes back
    /// into the pool and the position is removed. Each long is on a subnet of its own.
    #[benchmark]
    fn default_due_longs(n: Linear<1, MAX_BENCHED_CHARGES>) {
        let holders = open_longs_on_own_subnets::<T>(n);
        for (index, who) in (0u32..).zip(&holders) {
            drain_long_collateral::<T>(subnet_of(index), who);
        }
        let now = advance_to_charges::<T>();
        let collected;

        #[block]
        {
            collected = Pallet::<T>::collect_due(now);
        }

        assert_eq!((collected.long_charges, collected.defaults), (n, n));
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// `n` expiries in one block, each a full close: interest burned, all of `q` bought back
    /// and burned, the rest of custody refunded. Each short is on a subnet of its own.
    #[benchmark]
    fn expire_shorts(n: Linear<1, MAX_BENCHED_EXPIRIES>) {
        open_shorts_on_own_subnets::<T>(n);
        let now = advance_to_ends::<T>(Side::Short);
        let taken;

        #[block]
        {
            taken = Pallet::<T>::expire_due(now);
        }

        assert_eq!(taken.shorts, n);
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// `n` expiries in one block, each of a short the chain cannot close in full: the close
    /// is tried and rolled back, interest is burned, and the short is force-settled as a
    /// default in the same block. Each short is on a subnet of its own.
    #[benchmark]
    fn expire_shorts_underwater(n: Linear<1, MAX_BENCHED_EXPIRIES>) {
        open_shorts_on_own_subnets::<T>(n);
        for index in 0..n {
            sink_short::<T>(subnet_of(index));
        }
        let now = advance_to_ends::<T>(Side::Short);
        let taken;

        #[block]
        {
            taken = Pallet::<T>::expire_due(now);
        }

        assert_eq!(taken.shorts, n);
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// `n` expiries of longs in one block. Each sells collateral for the interest of its
    /// whole duration, sizes the collateral the pool keeps for the lifted TAO, refunds the
    /// rest to a hotkey it has to create again and puts the lifted alpha and the kept
    /// collateral into the pool. Each long is on a subnet of its own.
    #[benchmark]
    fn expire_longs(n: Linear<1, MAX_BENCHED_EXPIRIES>) {
        open_longs_on_own_subnets::<T>(n);
        let now = advance_to_ends::<T>(Side::Long);
        let taken;

        #[block]
        {
            taken = Pallet::<T>::expire_due(now);
        }

        assert_eq!(taken.longs, n);
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// The settlement of a dissolved subnet with `n` shorts and no long: each short pays
    /// what it owes into the pot and refunds the rest to its holder. The settlement
    /// charges no interest.
    #[benchmark]
    fn settle_on_dissolution(n: Linear<1, MAX_BENCHED_POSITIONS>) {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        open_shorts::<T>(netuid, n);
        advance::<T>(1_000);
        flag_dissolution::<T>(netuid);
        let pot = SubnetTAO::<T>::get(netuid).to_u64();
        let done;

        #[block]
        {
            done = Pallet::<T>::dissolve_positions(netuid, COUNTED_ALPHA);
        }

        assert_eq!((done.shorts, done.longs), (n, 0));
        assert!(done.paid_into_pot > 0);
        assert_eq!(
            SubnetTAO::<T>::get(netuid).to_u64(),
            pot.saturating_add(done.paid_into_pot)
        );
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// The settlement of a dissolved subnet with `n` longs and no short: each long has its
    /// debt deducted from its share and the rest is paid to its holder. The settlement
    /// charges no interest.
    #[benchmark]
    fn settle_longs_on_dissolution(n: Linear<1, MAX_BENCHED_POSITIONS>) {
        let netuid = NetUid::from(1);
        setup_market::<T>(netuid);
        open_longs::<T>(netuid, n);
        advance::<T>(1_000);
        flag_dissolution::<T>(netuid);
        let done;

        #[block]
        {
            done = Pallet::<T>::dissolve_positions(netuid, COUNTED_ALPHA);
        }

        assert_eq!((done.shorts, done.longs), (0, n));
        assert_eq!(done.debts_deducted, u64::from(n).saturating_mul(LONG_LIFT));
        assert!(done.pot_taken > 0 && done.long_shares > done.debts_deducted);
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// The re-key of a coldkey swap that moves `n` shorts, each with its custody, its
    /// scheduled charge and its expiry entry. The checked-in formula is measured through
    /// 32; the wallet cap may be larger than the single-call swap admission cap.
    #[benchmark]
    fn rekey_positions(n: Linear<1, { T::MaxPositionsPerHolder::get() }>) {
        let old: T::AccountId = account("old", 0, 0);
        let new: T::AccountId = account("new", 0, 0);
        for raw in 1..=n {
            insert_position::<T>(&old, NetUid::from(raw as u16));
        }

        let moved;

        #[block]
        {
            moved = Pallet::<T>::rekey_positions(&old, &new);
        }

        assert!(moved.is_ok());
        assert_eq!(HolderPositions::<T>::get(&new).len(), n as usize);
        assert!(HolderPositions::<T>::get(&old).is_empty());
        assert!(!Schedule::<T>::iter_keys().any(|(_, _, _, (_, _, who))| who == old));
    }

    /// The re-key of a coldkey swap that moves `n` longs, each with its scheduled charge
    /// and its expiry entry. The checked-in formula is measured through 32; the wallet cap
    /// may be larger than the single-call swap admission cap.
    #[benchmark]
    fn rekey_long_positions(n: Linear<1, { T::MaxPositionsPerHolder::get() }>) {
        let old: T::AccountId = account("old", 0, 0);
        let new: T::AccountId = account("new", 0, 0);
        for raw in 1..=n {
            insert_long_position::<T>(&old, NetUid::from(raw as u16));
        }

        let moved;

        #[block]
        {
            moved = Pallet::<T>::rekey_positions(&old, &new);
        }

        assert!(moved.is_ok());
        assert_eq!(HolderPositions::<T>::get(&new).len(), n as usize);
        assert!(HolderPositions::<T>::get(&old).is_empty());
        assert!(!Schedule::<T>::iter_keys().any(|(_, _, _, (_, _, who))| who == old));
    }

    /// The admission check of a coldkey swap, with both holders' lists full.
    #[benchmark]
    fn coldkey_swap_destination_ok() {
        let old: T::AccountId = account("old", 0, 0);
        let new: T::AccountId = account("new", 0, 0);
        for raw in 1..=T::MaxPositionsPerHolder::get() {
            insert_position::<T>(&old, NetUid::from(raw as u16));
            insert_position::<T>(&new, NetUid::from(raw as u16));
        }
        let ok;

        #[block]
        {
            ok = <Pallet<T> as LendingInterface<T::AccountId>>::coldkey_swap_destination_ok(
                &old, &new,
            );
        }

        assert!(!ok);
    }

    impl_benchmark_test_suite!(
        Pallet,
        crate::tests::setup::new_test_ext(),
        crate::tests::mock::Test
    );
}
