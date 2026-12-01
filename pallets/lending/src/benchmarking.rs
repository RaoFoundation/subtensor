//! Benchmarks of `pallet_lending`: the short calls, the root setters, the parts of
//! `on_initialize`, the coldkey-swap re-key, the dissolution hooks and the v1 migration.
//!
//! Every benchmark of a live position that accrues interest runs the rate curve at its worst
//! case: the exponent `k` at its upper bound, the cap at its upper bound, and the position
//! underwater at the slow price (`u > 1`), so the curve takes all `k` steps (`strain`). A
//! settlement at a dissolution runs its three transfers instead (`floored`), which a short
//! that is underwater cannot.
//!
//! The pools come from `Config::BenchmarkHelper`. In the runtime that is the real subnet pool,
//! so the short calls are measured through the adapter's swap legs with the fee settled to a
//! block author; in the pallet's mock it is `FakePool`, which reads and writes the same storage
//! of this pallet.
//!
//! The long calls are not benchmarked. HOLD(longs): their weights are the placeholders of
//! `long_weights`.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use alloc::vec::Vec;

use frame_benchmarking::{account, v2::*};
use frame_support::traits::{Get, Hooks};
use frame_system::{RawOrigin, pallet_prelude::BlockNumberFor};
use subtensor_runtime_common::NetUid;

use crate::{
    BenchmarkHelper, Call, Config, Custody, DeregParamsStore, DissolutionSettlements,
    DissolvingSubnets, Due, HasMigrationRun, HolderPositions, InterestRetry, IsShortingEnabled,
    LendingInterface, LendingParamsStore, LendingPoolInterface, LongParamsStore, LongsEnabled,
    NextDue, Pallet, PendingDeregParams, PendingLendingParams, PendingLongParams,
    PendingShortParams, PositionCount, Positions, PositionsByNetuid, ResidualAlpha,
    SettlementRetry, ShortParamsStore, SwappedOutAt, SyntheticOutstanding, TotalPositions,
    dissolution::{MAX_SETTLEMENTS_PER_BLOCK, Settlement, SettlementStage},
    hooks::MAX_POSITIONS_PER_HOLDER,
    interest::MAX_DUE_BUCKETS_PER_BLOCK,
    math::fixed::{BPS, Price},
    migrations,
    params::{DeregParams, LendingParams, LongParams, MAX_RATE_CAP_BPS, RAO, ShortParams},
    types::{Leg, PositionId, Side},
};

/// Most subnets a per-subnet benchmark builds: the default registration `SubnetLimit`. The
/// weights are linear in the subnet count, so a higher limit extrapolates.
const MAX_SUBNETS: u32 = 128;

/// Reserves of every benchmark pool: spot 0.1 TAO per alpha, well above `min_pool_tao`.
const POOL_TAO: u64 = 50_000 * RAO;
const POOL_ALPHA: u64 = 500_000 * RAO;

/// Alpha one benchmark short mints: 20 TAO of notional, twice `min_notional`. Small against
/// the pool, so that many of them fit under `open_limit_bps` in one block.
const SHORT_Q: u64 = 200 * RAO;
/// Collateral of one benchmark short, far above its cover, also once the slow price doubled.
const COLLATERAL: u64 = 1_000 * RAO;
/// Collateral left in a strained benchmark short. With its proceeds of about 20 TAO it holds
/// about 25 TAO against 40 TAO of debt at the doubled slow price: `u` is about 1.6, the rate is
/// far above the base APR and under the cap, and the short can still buy its alpha back at spot.
const STRAINED_COLLATERAL: u64 = 5 * RAO;
/// Free TAO of one benchmark holder: collateral and deposits for a full list of positions.
const HOLDER_TAO: u64 = 100_000 * RAO;

/// Blocks a position ages before a measured touch, so that the touch pays interest.
const AGE_BLOCKS: u32 = 100;

/// The highest exponent of the rate curve `LendingParams::validate` accepts.
const MAX_RATE_K: u8 = 8;

/// Free TAO of one holder of the dissolution benchmark: one short's collateral and deposit.
/// Small, so that all of them fit under the TAO supply the runtime mints.
const SETTLED_HOLDER_TAO: u64 = 2 * COLLATERAL;

fn netuid_of(index: u32) -> NetUid {
    NetUid::from(u16::try_from(index).expect("benchmark netuids fit u16"))
}

/// Leaves exactly `subnets` live subnets, `1..=subnets`, each with a pool and no lending state.
/// Each is on the legacy dissolution rule with as much alpha outside its pool as twice the
/// pool's, and the coinbase emits to it: a mint there runs all four gates and the rate floor
/// reads the staker yield.
fn pools<T: Config>(subnets: u32) -> Vec<NetUid> {
    // The benchmark runner starts a run at block 0 and moves to block 1 only after the setup.
    // Starting the setup at block 1 keeps "opened in this block" true in the measured code.
    if now::<T>() == 0u32.into() {
        frame_system::Pallet::<T>::set_block_number(1u32.into());
    }
    T::BenchmarkHelper::clear_subnets();
    (1..=subnets)
        .map(|index| {
            let netuid = netuid_of(index);
            T::BenchmarkHelper::setup_pool(netuid, POOL_TAO, POOL_ALPHA);
            T::BenchmarkHelper::set_legacy(netuid, 2 * POOL_ALPHA);
            netuid
        })
        .collect()
}

/// [`pools`] with shorts enabled, a block author for the swap fees and the costliest
/// rate curve the setter accepts: the most steps, and a cap that stops none of them early.
fn market<T: Config>(subnets: u32) -> Vec<NetUid> {
    let netuids = pools::<T>(subnets);
    IsShortingEnabled::<T>::put(true);
    LendingParamsStore::<T>::mutate(|params| {
        params.rate_k = MAX_RATE_K;
        params.rate_cap_bps = MAX_RATE_CAP_BPS;
    });
    T::BenchmarkHelper::set_block_author();
    netuids
}

fn funded<T: Config>(who: T::AccountId) -> T::AccountId {
    T::BenchmarkHelper::fund(&who, HOLDER_TAO);
    who
}

fn holder<T: Config>(index: u32) -> T::AccountId {
    funded::<T>(account("holder", index, 0))
}

/// Opens a short of `who` on `netuid` and gives it the records that only some positions have,
/// so that every later touch reads and clears them: a custody record (kept by a coldkey swap)
/// and a retry count (left by a failed charge).
fn open<T: Config>(who: &T::AccountId, netuid: NetUid) -> PositionId<T::AccountId> {
    Pallet::<T>::open_short(
        RawOrigin::Signed(who.clone()).into(),
        netuid,
        SHORT_Q,
        COLLATERAL,
        0,
    )
    .expect("benchmark short opens");
    let id = (who.clone(), netuid, Side::Short);
    let custody = Pallet::<T>::custody_account(who, netuid, Side::Short).expect("position exists");
    Custody::<T>::insert(&id, custody);
    InterestRetry::<T>::insert(&id, 1);
    id
}

/// A market of `positions` subnets in which `who` holds a short on each.
fn holding<T: Config>(who: &T::AccountId, positions: u32) -> Vec<NetUid> {
    let netuids = market::<T>(positions);
    for netuid in netuids.iter().copied() {
        open::<T>(who, netuid);
    }
    netuids
}

fn now<T: Config>() -> BlockNumberFor<T> {
    frame_system::Pallet::<T>::block_number()
}

/// Moves the chain `blocks` ahead without running any hook.
fn age<T: Config>(blocks: u32) {
    frame_system::Pallet::<T>::set_block_number(now::<T>() + blocks.into());
}

fn minted<T: Config>(who: &T::AccountId, netuid: NetUid) -> u64 {
    match Positions::<T>::get((who.clone(), netuid, Side::Short)).map(|pos| pos.leg) {
        Some(Leg::Short { minted, .. }) => minted,
        _ => 0,
    }
}

fn collateral<T: Config>(who: &T::AccountId, netuid: NetUid) -> u64 {
    Positions::<T>::get((who.clone(), netuid, Side::Short)).map_or(0, |pos| pos.collateral)
}

/// Leaves `keep` rao of collateral in a short and its custody, as after a long bleed.
fn leave<T: Config>(id: &PositionId<T::AccountId>, keep: u64) {
    let (who, netuid, side) = id;
    let custody = Pallet::<T>::custody_account(who, *netuid, *side).expect("position exists");
    Positions::<T>::mutate(id, |pos| {
        let pos = pos.as_mut().expect("position exists");
        let taken = pos.collateral.saturating_sub(keep);
        T::Pool::transfer_tao(&custody, who, taken).expect("custody holds the collateral");
        pos.collateral = keep;
    });
}

/// Doubles the slow price of `netuid` and leaves the spot where it is, as after a fall of the
/// spot from a long plateau: every short of the subnet owes twice its proceeds at the slow
/// price. The spot gap is opened to its bound, so that a short can still be minted there.
fn stress<T: Config>(netuid: NetUid) {
    ShortParamsStore::<T>::mutate(|params| params.spot_gap_bps = BPS as u32);
    let slow = T::Pool::slow_price(netuid);
    T::BenchmarkHelper::set_slow_price(netuid, slow.saturating_add(slow));
}

/// The short accrues on the stretched part of the curve, short of the cap: the rate takes all
/// `k` steps.
fn assert_strained<T: Config>(id: &PositionId<T::AccountId>) {
    let pos = Positions::<T>::get(id).expect("position exists");
    let curve = Pallet::<T>::rate_curve(id.1, &LendingParamsStore::<T>::get());
    assert_eq!(curve.k, MAX_RATE_K);
    let rate = pos.rate_bps(T::Pool::slow_price(id.1), &curve);
    assert!(rate > curve.apr_bps && rate < curve.cap_bps);
}

/// Leaves `keep` rao of collateral in a short whose subnet is under [`stress`], so that its
/// next accrual runs the whole curve.
fn strain<T: Config>(id: &PositionId<T::AccountId>, keep: u64) {
    leave::<T>(id, keep);
    assert_strained::<T>(id);
}

/// Sets up the costliest settlement of the shorts `ids` of `netuid` and returns the price it
/// reads: each short gets a floor of the slow price and the settlement half that price, so a
/// short pays half of what it owes into the pot, recycles the other half and takes the rest of
/// its custody back. All three transfers run.
fn floored<T: Config>(netuid: NetUid, ids: &[PositionId<T::AccountId>]) -> Price {
    let slow = T::Pool::slow_price(netuid);
    for id in ids {
        Positions::<T>::mutate(id, |pos| {
            if let Some(Leg::Short { floor, .. }) = pos.as_mut().map(|pos| &mut pos.leg) {
                *floor = slow;
            }
        });
    }
    Price::from_bits(slow.to_bits() / 2)
}

#[benchmarks]
mod benchmarks {
    use super::*;

    /// A holder one position short of the cap opens the last one, in a block after a coldkey
    /// swap marked the key (the marker is read and cleared). The emission-set gate, the
    /// mint floor and the prune candidate each pass over the `s` live subnets.
    #[benchmark]
    fn open_short(s: Linear<MAX_POSITIONS_PER_HOLDER, MAX_SUBNETS>) {
        let caller: T::AccountId = funded::<T>(whitelisted_caller());
        let netuids = market::<T>(s);
        let (last, rest) = netuids.split_last().unwrap();
        for netuid in rest
            .iter()
            .copied()
            .take(MAX_POSITIONS_PER_HOLDER as usize - 1)
        {
            open::<T>(&caller, netuid);
        }
        SwappedOutAt::<T>::insert(&caller, now::<T>());
        age::<T>(1);

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            *last,
            SHORT_Q,
            COLLATERAL,
            0,
        );

        assert_eq!(minted::<T>(&caller, *last), SHORT_Q);
        assert_eq!(
            HolderPositions::<T>::get(&caller).len(),
            MAX_POSITIONS_PER_HOLDER as usize
        );
        assert!(!SwappedOutAt::<T>::contains_key(&caller));
    }

    /// An aged, strained short grows: the increase pays the interest accrued so far at the
    /// stretched rate, and the emission-set gate, the mint floor and the prune candidate each pass
    /// over the `s` live subnets.
    #[benchmark]
    fn increase_short(s: Linear<1, MAX_SUBNETS>) {
        let caller: T::AccountId = funded::<T>(whitelisted_caller());
        let netuid = market::<T>(s)[0];
        let id = open::<T>(&caller, netuid);
        stress::<T>(netuid);
        strain::<T>(&id, STRAINED_COLLATERAL);
        age::<T>(AGE_BLOCKS);

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            SHORT_Q,
            COLLATERAL,
            0,
        );

        assert_eq!(minted::<T>(&caller, netuid), 2 * SHORT_Q);
        // The interest of `AGE_BLOCKS` left the collateral.
        assert!(collateral::<T>(&caller, netuid) < STRAINED_COLLATERAL + COLLATERAL);
    }

    /// A full close of a strained short by a holder with a full list of positions: the
    /// buy-back, the interest at the stretched rate, the refund, and every record of the
    /// position removed.
    #[benchmark]
    fn close_short() {
        let caller: T::AccountId = funded::<T>(whitelisted_caller());
        let netuids = holding::<T>(&caller, MAX_POSITIONS_PER_HOLDER);
        let netuid = netuids[0];
        let id = (caller.clone(), netuid, Side::Short);
        stress::<T>(netuid);
        strain::<T>(&id, STRAINED_COLLATERAL);
        age::<T>(AGE_BLOCKS);

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller.clone()),
            netuid,
            u64::MAX,
            u64::MAX,
        );

        assert!(!Positions::<T>::contains_key(&id));
        assert!(!Custody::<T>::contains_key(&id));
        assert_eq!(InterestRetry::<T>::get(&id), 0);
        assert_eq!(
            HolderPositions::<T>::get(&caller).len(),
            MAX_POSITIONS_PER_HOLDER as usize - 1
        );
    }

    /// A partial close on the de-risk branch (SPEC 1.4): the short is underwater at the slow
    /// price before and after, so what is left fails the coverage check and the close passes
    /// only because it lowers `u`. The buy-back, the interest at the stretched rate, the
    /// coverage need and the de-risk comparison. `close_short` is charged the larger of this
    /// and the full close.
    #[benchmark]
    fn close_short_partial() {
        let caller: T::AccountId = funded::<T>(whitelisted_caller());
        let netuid = holding::<T>(&caller, 1)[0];
        let id = (caller.clone(), netuid, Side::Short);
        stress::<T>(netuid);
        strain::<T>(&id, STRAINED_COLLATERAL);
        age::<T>(AGE_BLOCKS);

        #[block]
        {
            Pallet::<T>::close_short(
                RawOrigin::Signed(caller.clone()).into(),
                netuid,
                SHORT_Q / 2,
                u64::MAX,
            )
            .expect("partial close");
        }

        assert_eq!(minted::<T>(&caller, netuid), SHORT_Q / 2);
        // Still underwater at the slow price, which the coverage need is never below: the
        // coverage check failed and the de-risk comparison let the close through.
        assert_strained::<T>(&id);
    }

    /// A top-up of an aged, strained short: it pays the interest accrued at the stretched rate.
    #[benchmark]
    fn add_collateral() {
        let caller: T::AccountId = funded::<T>(whitelisted_caller());
        let netuid = holding::<T>(&caller, 1)[0];
        stress::<T>(netuid);
        strain::<T>(&(caller.clone(), netuid, Side::Short), STRAINED_COLLATERAL);
        age::<T>(AGE_BLOCKS);
        let before = collateral::<T>(&caller, netuid);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), netuid, COLLATERAL);

        // The interest of `AGE_BLOCKS` left the collateral, and is far below one TAO.
        let after = collateral::<T>(&caller, netuid);
        assert!(after > before + COLLATERAL - RAO && after < before + COLLATERAL);
    }

    #[benchmark]
    fn set_is_shorting_enabled() {
        assert!(!IsShortingEnabled::<T>::get());

        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(IsShortingEnabled::<T>::get());
    }

    #[benchmark]
    fn set_longs_enabled() {
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(LongsEnabled::<T>::get());
    }

    #[benchmark]
    fn set_lending_params() {
        // The heaviest path: the call tightens the live group (a higher base APR), so it replaces
        // a pending group and is scheduled for the delay in force, with `LendingParamsScheduled`.
        // The call runs at block 1 (see `pools`).
        frame_system::Pallet::<T>::set_block_number(1u32.into());
        let now = frame_system::Pallet::<T>::block_number();
        let live = LendingParams::default();
        let earlier = LendingParams {
            rate_cap_bps: live.rate_cap_bps.saturating_mul(2),
            ..live.clone()
        };
        PendingLendingParams::<T>::put((earlier, now));
        let params = LendingParams {
            apr_bps: live.apr_bps.saturating_add(1),
            deposit: live.deposit.saturating_add(1),
            ..live.clone()
        };
        let apply_at = now + BlockNumberFor::<T>::from(live.rate_delay_blocks);

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(PendingLendingParams::<T>::get(), Some((params, apply_at)));
    }

    #[benchmark]
    fn set_short_params() {
        let params = ShortParams::default();

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(PendingShortParams::<T>::get(), Some(params));
    }

    #[benchmark]
    fn set_long_params() {
        let params = LongParams::default();

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(PendingLongParams::<T>::get(), Some(params));
    }

    #[benchmark]
    fn set_dereg_params() {
        let params = DeregParams::default();

        #[extrinsic_call]
        _(RawOrigin::Root, params.clone());

        assert_eq!(PendingDeregParams::<T>::get(), Some(params));
    }

    /// The whole hook in a block with nothing to do: no group is pending and no charge is
    /// scheduled. It reads no subnet.
    #[benchmark]
    fn on_initialize() {
        let block = now::<T>();

        #[block]
        {
            Pallet::<T>::on_initialize(block);
        }

        assert!(NextDue::<T>::get().is_none());
    }

    /// All four groups pending and due.
    #[benchmark]
    fn apply_pending_params() {
        LendingParamsStore::<T>::mutate(|params| params.rate_k = MAX_RATE_K);
        let now = frame_system::Pallet::<T>::block_number();
        PendingLendingParams::<T>::put((LendingParams::default(), now));
        PendingShortParams::<T>::put(ShortParams::default());
        PendingLongParams::<T>::put(LongParams::default());
        PendingDeregParams::<T>::put(DeregParams::default());
        let applied;

        #[block]
        {
            let lending = Pallet::<T>::apply_pending_lending_params(now);
            let others = Pallet::<T>::apply_pending_params();
            applied = lending && others;
        }

        assert!(applied);
        assert_eq!(LendingParamsStore::<T>::get(), LendingParams::default());
        assert_eq!(ShortParamsStore::<T>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<T>::get(), LongParams::default());
        assert_eq!(DeregParamsStore::<T>::get(), DeregParams::default());
        assert!(PendingDeregParams::<T>::get().is_none());
    }

    /// `c` scheduled charges in the bucket of the current block, each of another holder and,
    /// up to the subnet count, on another subnet. Every charge is the worst case: the short has
    /// one rao of collateral left and accrues at the stretched rate, so the charge burns the
    /// rao as interest and then defaults the short (SPEC section 1 item 4): its
    /// proceeds go to the pool, its deposit is burned, its alpha moves to `ResidualAlpha` and
    /// the position is removed with its custody record, retry count, holder entry, counts and
    /// `Due` entry. The measured charge includes its default; nothing is added for one.
    #[benchmark]
    fn collect_due(c: Linear<0, { T::MaxChargesPerBlock::get() }>) {
        let netuids = market::<T>(c.clamp(1, MAX_SUBNETS));
        // Every short opens before any subnet is stressed: a doubled slow price of another
        // subnet would put the floor of a mint above its spot.
        let ids: Vec<_> = (0..c)
            .map(|index| open::<T>(&holder::<T>(index), netuids[index as usize % netuids.len()]))
            .collect();
        if c > 0 {
            netuids.iter().copied().for_each(stress::<T>);
        }
        ids.iter().for_each(|id| strain::<T>(id, 1));
        let interval = LendingParamsStore::<T>::get().charge_interval_blocks;
        age::<T>(interval);
        let block = now::<T>();
        for id in &ids {
            assert!(Due::<T>::contains_key(block, id));
        }
        let residual: u64 = netuids.iter().map(ResidualAlpha::<T>::get).sum();
        assert_eq!(residual, 0);
        let ran;

        #[block]
        {
            ran = Pallet::<T>::collect_due(block);
        }

        assert_eq!((ran.charges, ran.defaults), (c, c));
        for id in &ids {
            assert!(!Positions::<T>::contains_key(id));
            assert!(!Custody::<T>::contains_key(id));
            assert_eq!(InterestRetry::<T>::get(id), 0);
        }
        let residual: u64 = netuids.iter().map(ResidualAlpha::<T>::get).sum();
        assert_eq!(residual, u64::from(c) * SHORT_Q);
        assert_eq!(TotalPositions::<T>::get(), 0);
    }

    /// `b` empty `Due` buckets read while the cursor catches up with the current block.
    #[benchmark]
    fn collect_due_buckets(b: Linear<1, MAX_DUE_BUCKETS_PER_BLOCK>) {
        let start: BlockNumberFor<T> = 10u32.into();
        let block: BlockNumberFor<T> = (10 + b - 1).into();
        frame_system::Pallet::<T>::set_block_number(block);
        NextDue::<T>::put(start);
        // An open position somewhere keeps the cursor instead of clearing it.
        TotalPositions::<T>::put(1);
        let ran;

        #[block]
        {
            ran = Pallet::<T>::collect_due(block);
        }

        assert_eq!((ran.charges, ran.buckets, ran.defaults), (0, b, 0));
        assert_eq!(NextDue::<T>::get(), Some(block + 1u32.into()));
    }

    /// The re-key of a coldkey swap for a holder of `p` positions opened in this block, each
    /// with a `Due` entry, a retry count and a custody record to move.
    #[benchmark]
    fn rekey_positions(p: Linear<1, MAX_POSITIONS_PER_HOLDER>) {
        let old: T::AccountId = holder::<T>(0);
        let new: T::AccountId = account("new", 0, 0);
        let netuids = holding::<T>(&old, p);

        #[block]
        {
            let _ = Pallet::<T>::rekey_positions(&old, &new);
        }

        assert!(HolderPositions::<T>::get(&old).is_empty());
        assert_eq!(HolderPositions::<T>::get(&new).len(), p as usize);
        assert_eq!(SwappedOutAt::<T>::get(&old), Some(now::<T>()));
        for netuid in netuids {
            let id = (new.clone(), netuid, Side::Short);
            let pos = Positions::<T>::get(&id).expect("moved");
            assert!(Due::<T>::contains_key(pos.charge_at, &id));
            assert!(Custody::<T>::contains_key(&id));
            assert_eq!(InterestRetry::<T>::get(&id), 1);
        }
    }

    /// The admission check of a coldkey swap away from a holder with a full list of positions.
    #[benchmark]
    fn coldkey_swap_destination_ok() {
        let old: T::AccountId = holder::<T>(0);
        let new: T::AccountId = account("new", 0, 0);
        holding::<T>(&old, MAX_POSITIONS_PER_HOLDER);
        let admitted;

        #[block]
        {
            admitted = <Pallet<T> as LendingInterface<T::AccountId>>::coldkey_swap_destination_ok(
                &old, &new,
            );
        }

        assert!(admitted);
    }

    /// The flag of a subnet's dissolution (`on_dissolve_flag`) on a subnet with lending: the
    /// books are read and the record of the flag is written.
    #[benchmark]
    fn on_dissolve_flag() {
        let netuid = holding::<T>(&holder::<T>(0), 1)[0];
        ResidualAlpha::<T>::insert(netuid, SHORT_Q);

        #[block]
        {
            <Pallet<T> as LendingInterface<T::AccountId>>::on_dissolve_flag(netuid);
        }

        let record = DissolvingSubnets::<T>::get(netuid).expect("recorded");
        assert_eq!(record.lending_alpha, 2 * SHORT_Q);
    }

    /// One step of the settlement of a dissolved subnet's shorts (`on_dissolve`) that makes `c`
    /// visits, up to the most a step makes ([`MAX_SETTLEMENTS_PER_BLOCK`]). Every visit is the
    /// costliest kind ([`floored`]): the walk reaches a short that is not accrued yet, so the
    /// visit accrues it and burns the interest, pays its market part into the pot, recycles its
    /// excess and gives the rest of its custody back, and the position is removed with its
    /// index key, custody record, retry count, holder entry, counts and `Due` entry. A retry
    /// visit does a part of that work. The step reads and rewrites the subnet's record and
    /// progress, and with fewer shorts than the bound it also ends the walk and clears the
    /// `ResidualAlpha`.
    #[benchmark]
    fn on_dissolve(c: Linear<1, MAX_SETTLEMENTS_PER_BLOCK>) {
        let netuid = market::<T>(1)[0];
        let ids: Vec<_> = (0..c)
            .map(|index| {
                // One open a block: the per-block mint limit of a subnet does not bind.
                age::<T>(1);
                let who: T::AccountId = account("holder", index, 0);
                T::BenchmarkHelper::fund(&who, SETTLED_HOLDER_TAO);
                open::<T>(&who, netuid)
            })
            .collect();
        ResidualAlpha::<T>::insert(netuid, SHORT_Q);
        Pallet::<T>::record_dissolve_flag(netuid);
        age::<T>(AGE_BLOCKS);
        DissolutionSettlements::<T>::insert(
            netuid,
            Settlement {
                stage: SettlementStage::Settling,
                at: now::<T>(),
                price: floored::<T>(netuid, &ids),
                cursor: None,
            },
        );
        let mut meter = frame_support::weights::WeightMeter::new();

        #[block]
        {
            <Pallet<T> as LendingInterface<T::AccountId>>::on_dissolve(netuid, &mut meter);
        }

        for id in &ids {
            assert!(!Positions::<T>::contains_key(id));
            assert!(!Custody::<T>::contains_key(id));
        }
        assert_eq!(SyntheticOutstanding::<T>::get(netuid), 0);
        assert_eq!(PositionCount::<T>::get(netuid), 0);
        assert_eq!(TotalPositions::<T>::get(), 0);
        assert!(
            PositionsByNetuid::<T>::iter_key_prefix((netuid, Side::Short))
                .next()
                .is_none()
        );
        assert!(DissolvingSubnets::<T>::get(netuid).is_some_and(|record| record.settled_tao > 0));
    }

    /// `force_settle_short` on a short that is queued to be tried again and can settle: the
    /// costliest settlement, as in `on_dissolve`. The short is not accrued yet, so the call
    /// accrues it and burns the interest, pays its market part into the pot, recycles its
    /// excess, gives the rest of its custody back and removes the position with its index key,
    /// custody record, retry entry, holder entry, counts and `Due` entry, then adds the payment
    /// to the subnet's record. A write-off repeats at most the three transfers and the removal
    /// after an attempt that is rolled back; the call is charged twice this measurement to
    /// cover it.
    #[benchmark]
    fn force_settle_short() {
        let netuid = market::<T>(1)[0];
        age::<T>(1);
        let who: T::AccountId = account("holder", 0, 0);
        T::BenchmarkHelper::fund(&who, SETTLED_HOLDER_TAO);
        let id = open::<T>(&who, netuid);
        ResidualAlpha::<T>::insert(netuid, SHORT_Q);
        Pallet::<T>::record_dissolve_flag(netuid);
        age::<T>(AGE_BLOCKS);
        DissolutionSettlements::<T>::insert(
            netuid,
            Settlement {
                stage: SettlementStage::Retrying,
                at: now::<T>(),
                price: floored::<T>(netuid, core::slice::from_ref(&id)),
                cursor: None,
            },
        );
        SettlementRetry::<T>::insert(netuid, &who, 1);

        #[extrinsic_call]
        _(RawOrigin::Root, netuid, who.clone(), true);

        assert!(!Positions::<T>::contains_key(&id));
        assert!(!Custody::<T>::contains_key(&id));
        assert!(!SettlementRetry::<T>::contains_key(netuid, &who));
        assert_eq!(SyntheticOutstanding::<T>::get(netuid), 0);
        assert!(DissolvingSubnets::<T>::get(netuid).is_some_and(|record| record.settled_tao > 0));
    }

    /// The v1 initialisation: the parameter groups, the switches and the markers.
    #[benchmark]
    fn migrate_to_v1() {
        let _ = HasMigrationRun::<T>::clear(u32::MAX, None);
        assert!(!migrations::has_run::<T>());

        #[block]
        {
            let _ = migrations::migrate_to_v1::<T>();
        }

        assert!(migrations::has_run::<T>());
    }

    impl_benchmark_test_suite!(
        Pallet,
        crate::tests::mock::new_test_ext(),
        crate::tests::mock::Test
    );
}
