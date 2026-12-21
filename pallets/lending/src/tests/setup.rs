//! Test helpers: the standard lending subnet, block stepping, balances and the invariant check
//! every scenario ends with.
//!
//! The block hashes. The chain charges and ends a position at a block that the hash of
//! the parent block decides (`schedule`). A test must know that block to read the state
//! before it. So unless a test sets `OrdinaryHashes`, [`begin_block`] gives each block the
//! parent hash that makes every position fire at a block the test can name: a charge at
//! `opened_at + n * interval`, an end at `opened_at + duration`. That is one of the
//! histories the rule allows. The tests of the rule itself, in `schedule`, and half of the
//! random sequences of `fuzz`, run on ordinary hashes.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use codec::Encode;
use frame_support::{
    assert_ok,
    storage::{TransactionOutcome, with_transaction},
    traits::Hooks,
    weights::Weight,
};
use frame_system::RawOrigin;
use pallet_subtensor::{
    BurnHalfLife, BurnIncreaseMult, CurrentDissolveCleanupStatus, DissolveCleanupQueue,
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaIn, SubnetAlphaOut,
    SubnetMovingPrice, SubnetStakerYieldEma, SubnetTAO, SubtokenEnabled, TotalIssuance, TotalStake,
    subnets::dissolution::DissolveCleanupStatus,
};
use pallet_subtensor_swap::{FeeRate, PalSwapInitialized, SwapBalancer};
use sp_core::{H256, U256};
use sp_runtime::{BuildStorage, DispatchError, Perquintill};
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

use super::mock::*;
pub use crate::schedule::{END_SET_BLOCKS, Lane};
pub use crate::types::Side;
use crate::{
    BuyLongPositions, DebtIndexes, Event, LendingParamsStore, LongCollateralTotal, LongLiftTotal,
    LongParamsStore, LongPositions, Positions, ResidualAlpha, Schedule, ShortLiftTotal,
    ShortProceedsTotal, SyntheticOutstanding,
    dissolution::Dissolved,
    math::{Accrued, DebtSums, RateSums, accrue, accrue_long},
    positions::{CloseBy, Closed},
    schedule::{Stage, arc, on_arc, window_end},
    types::{LongPosition, Position},
};

pub const RAO: u64 = 1_000_000_000;
/// The standard pool: 50,000 TAO against 500,000 alpha, a spot price of 0.1.
pub const POOL_TAO: u64 = 50_000 * RAO;
pub const POOL_ALPHA: u64 = 500_000 * RAO;
/// What each test account starts with.
pub const START_BALANCE: u64 = 100_000 * RAO;
/// The standard short of the tests: 1,000 alpha, about 100 TAO at the standard pool.
pub const Q: u64 = 1_000 * RAO;
/// Collateral that covers the standard short four times over with room to spare.
pub const COLLATERAL: u64 = 400 * RAO;
/// The standard long of the tests: 100 TAO lifted out of the standard pool.
pub const LIFT: u64 = 100 * RAO;
/// Alpha collateral whose sale into the standard pool pays about 495 TAO: it covers the
/// standard long four times over with room to spare.
pub const LONG_COLLATERAL: u64 = 10_000 * RAO;
/// What each test account has staked on the hotkey of the tests' longs.
pub const START_STAKE: u64 = 100_000 * RAO;

pub fn alice() -> U256 {
    U256::from(1_001)
}

pub fn bob() -> U256 {
    U256::from(1_002)
}

pub fn carol() -> U256 {
    U256::from(1_003)
}

pub fn dave() -> U256 {
    U256::from(1_004)
}

/// A fresh chain at block 1 with lending initialised by its genesis build: the launch
/// parameters stored and shorting off.
pub fn new_test_ext() -> sp_io::TestExternalities {
    sp_tracing::try_init_simple();
    AuthorKnown::set(true);
    OrdinaryHashes::set(false);
    HashSalt::set(0);
    let storage = RuntimeGenesisConfig::default().build_storage().unwrap();
    let mut ext = sp_io::TestExternalities::new(storage);
    ext.execute_with(|| {
        System::set_block_number(1);
        SubtensorModule::set_admin_freeze_window(1);
    });
    ext
}

/// Mints `tao` rao to `who`.
pub fn fund(who: &U256, tao: u64) {
    let tao = TaoBalance::from(tao);
    let credit = SubtensorModule::mint_tao(tao);
    let _ = SubtensorModule::spend_tao(who, credit, tao).unwrap();
}

/// All the TAO of `who`, in rao.
pub fn balance(who: &U256) -> u64 {
    SubtensorModule::get_coldkey_balance(who).to_u64()
}

/// The TAO issuance the Balances pallet counts, in rao.
pub fn tao_issuance() -> u64 {
    Balances::total_issuance().to_u64()
}

/// The alpha issuance of `netuid`, in rao.
pub fn alpha_issuance(netuid: NetUid) -> u64 {
    SubtensorModule::get_alpha_issuance(netuid).to_u64()
}

pub fn pool_tao(netuid: NetUid) -> u64 {
    SubnetTAO::<Test>::get(netuid).to_u64()
}

pub fn pool_alpha(netuid: NetUid) -> u64 {
    SubnetAlphaIn::<Test>::get(netuid).to_u64()
}

pub fn spot(netuid: NetUid) -> U64F64 {
    <Test as pallet_subtensor::Config>::SwapInterface::current_alpha_price(netuid)
}

/// Moves the spot price of `netuid` to about `price`, by the pool's alpha reserve. Read
/// [`spot`] for the exact price it left.
pub fn set_spot(netuid: NetUid, price: f64) {
    let alpha = pool_alpha(netuid) as f64 * spot(netuid).to_num::<f64>() / price;
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha as u64));
    begin_block_on(netuid);
}

/// Makes the pool of `netuid` as it is now the pool of the start of this block: what the
/// block hook records, and what the checks of an open read. A test that writes a pool
/// calls it, so the pool it wrote is the pool the block began with. A test of a trade
/// inside a block does not: the trade then comes after the record.
pub fn begin_block_on(netuid: NetUid) {
    Lending::record_block_start_pool(netuid, System::block_number());
}

/// The moving price of `netuid`: the deregistration ranking reads it. Dissolution
/// settlement seeds from `max(ShortSlowPrice, moving)` when the slow cover EMA exists,
/// else live spot.
pub fn moving(netuid: NetUid) -> U64F64 {
    SubtensorModule::get_moving_alpha_price(netuid)
}

pub fn set_moving(netuid: NetUid, price: f64) {
    SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(price));
}

/// Puts TAO on the root subnet so that the root proportion of `netuid` is about `r`: the
/// staker yield lending reads is twice that.
pub fn set_root_proportion(netuid: NetUid, r: f64) {
    let weight = SubtensorModule::get_tao_weight().to_num::<f64>();
    let issuance = alpha_issuance(netuid) as f64;
    let root_tao = issuance * r / (1.0 - r) / weight;
    SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(root_tao as u64));
}

/// What the chain's full close of the short of `who` on `netuid` would do now, with no swap
/// fee, without doing it.
pub fn chain_close_quote(who: U256, netuid: NetUid) -> Result<Closed, DispatchError> {
    with_transaction(|| {
        TransactionOutcome::Rollback(Lending::do_close_short(
            &who,
            netuid,
            u64::MAX,
            CloseBy::Chain,
        ))
    })
}

/// What the chain's full close of the short of `who` on `netuid` would do in the hook of
/// the next block: the interest of the blocks up to it, the cost of the buy-back with no
/// swap fee, and the refund.
pub fn chain_close_next_block(who: U256, netuid: NetUid) -> Result<Closed, DispatchError> {
    let now = System::block_number();
    System::set_block_number(now + 1);
    let closed = chain_close_quote(who, netuid);
    System::set_block_number(now);
    closed
}

/// The alpha a buy of `tao` from the pool of `netuid` returns now with no swap fee: what
/// a buy-back of the chain gets.
pub fn fee_free_buy(netuid: NetUid, tao: u64) -> u64 {
    SubtensorModule::lending_sim_buy(netuid, tao.into(), true)
        .expect("the pool takes the buy")
        .to_u64()
}

/// The debt sums of `netuid` as its index holds them.
pub fn debt_sums(netuid: NetUid) -> DebtSums {
    DebtIndexes::<Test>::get(netuid)
        .expect("the subnet has open shorts")
        .sums
}

/// The debt sums of `blocks` blocks at one base rate, the launch cap, and `price`.
pub fn flat_sums_at(base_bps: u32, blocks: u64, price: crate::math::Price) -> DebtSums {
    let mut sums = DebtSums::default();
    sums.step(base_bps, 20_000, blocks, price);
    sums
}

/// The debt sums of `blocks` blocks at one base rate, the launch cap, and unit price.
pub fn flat_sums(base_bps: u32, blocks: u64) -> DebtSums {
    flat_sums_at(base_bps, blocks, crate::math::Price::from_num(1))
}

/// What `pos` accrues over `blocks` blocks at the base rate `base_bps` on its opening TAO
/// value (`opening_tao()`, the frozen interest base), stretched with the subnet's current
/// short-interest price.
pub fn flat_interest(pos: &Position<u64>, netuid: NetUid, base_bps: u32, blocks: u64) -> Accrued {
    let price = Lending::short_interest_price(netuid);
    accrue(
        pos.opening_tao(),
        pos.q,
        pos.holdings(),
        &flat_sums_at(base_bps, blocks, price),
        pos.accrual.remainder,
    )
}

/// Sets the collateral of the short of `who` on `netuid` to `amount`, in its books and in
/// its custody: the state a short reaches after its charges have taken the rest.
pub fn leave_collateral(who: U256, netuid: NetUid, amount: u64) {
    let mut pos = position(who, netuid).expect("the short is open");
    let custody = custody(who, netuid);
    if pos.collateral > amount {
        Lending::burn(&custody, pos.collateral - amount);
    } else {
        fund(&custody, amount - pos.collateral);
    }
    pos.collateral = amount;
    Positions::<Test>::insert(netuid, who, pos);
}

/// Registers a dynamic subnet owned by `coldkey` that is in the emission set.
pub fn add_dynamic_network(hotkey: &U256, coldkey: &U256) -> NetUid {
    let netuid = SubtensorModule::get_next_netuid();
    let lock_cost = SubtensorModule::get_network_lock_cost();
    fund(coldkey, lock_cost.to_u64() + EXISTENTIAL_DEPOSIT);
    assert_ok!(SubtensorModule::register_network(
        RawOrigin::Signed(*coldkey).into(),
        *hotkey
    ));
    NetworkRegistrationAllowed::<Test>::insert(netuid, true);
    FirstEmissionBlockNumber::<Test>::insert(netuid, 0);
    SubtokenEnabled::<Test>::insert(netuid, true);
    pallet_subtensor::SubnetMechanism::<Test>::insert(netuid, 1);
    BurnHalfLife::<Test>::insert(netuid, 1);
    BurnIncreaseMult::<Test>::insert(netuid, U64F64::from_num(1));
    netuid
}

/// Gives `netuid` the standard pool at quote weight `weight`% and the default swap fee, with
/// its TAO reserve backed by the subnet account, 1,000,000 alpha outside the pool and the
/// moving price at spot.
pub fn setup_pool(netuid: NetUid, weight: u64) {
    let subnet_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
    let before = SubnetTAO::<Test>::get(netuid);
    let held = SubtensorModule::get_coldkey_balance(&subnet_account);
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(POOL_TAO));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(POOL_ALPHA));
    // The subnet account backs exactly the reserve, as it does on a live chain.
    fund(&subnet_account, POOL_TAO - held.to_u64());
    TotalStake::<Test>::mutate(|total| *total = *total - before + TaoBalance::from(POOL_TAO));
    let mut balancer = SwapBalancer::<Test>::get(netuid);
    balancer
        .set_quote_weight(Perquintill::from_percent(weight))
        .expect("the weight is within the pool's range");
    SwapBalancer::<Test>::insert(netuid, balancer);
    PalSwapInitialized::<Test>::insert(netuid, true);
    FeeRate::<Test>::insert(netuid, 33);
    SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000 * RAO));
    SubnetMovingPrice::<Test>::insert(netuid, I96F32::saturating_from_num(spot(netuid)));
    begin_block_on(netuid);
    // Mirror production `start_call` / migration: trading-active test subnets hold settle
    // averages from the first block, independent of open loans.
    if Lending::trading_is_active(netuid) {
        Lending::seed_settle_averages(netuid);
    }
}

/// A subnet with the standard pool at quote weight `weight`%, shorting on, and Alice, Bob,
/// Carol and Dave funded. The block author can receive fees.
pub fn lending_subnet_weighted(weight: u64) -> NetUid {
    let netuid = add_dynamic_network(&U256::from(1), &U256::from(2));
    setup_pool(netuid, weight);
    assert_ok!(Lending::set_is_shorting_enabled(
        RuntimeOrigin::root(),
        true
    ));
    // Short base is measured yield (no APR floor). Seed a non-zero EMA so util-scaled
    // rates stay in the ranges property tests and interest smokes expect.
    set_measured_yield(netuid, 2_000);
    for who in [alice(), bob(), carol(), dave()] {
        if balance(&who) == 0 {
            fund(&who, START_BALANCE);
        }
    }
    if balance(&U256::from(BLOCK_AUTHOR)) == 0 {
        fund(&U256::from(BLOCK_AUTHOR), RAO);
    }
    netuid
}

/// [`lending_subnet_weighted`] on a constant-product pool.
pub fn lending_subnet() -> NetUid {
    let netuid = lending_subnet_weighted(50);
    // Tests that spell out the old 20% short APR keep that scenario explicitly; the launch
    // default itself is now 18%. Short base is measured yield (no APR floor), so seed the
    // EMA at 2_000 bps so interest scenarios that assumed the old floor keep working.
    LendingParamsStore::<Test>::mutate(|params| params.apr_bps = 2_000);
    set_measured_yield(netuid, 2_000);
    netuid
}

/// Seeds the measured short-side staker yield EMA of `netuid` (bps/year).
pub fn set_measured_yield(netuid: NetUid, bps: u32) {
    SubnetStakerYieldEma::<Test>::insert(
        netuid,
        pallet_subtensor::coinbase::staker_yield::bps_to_ema(bps),
    );
}

/// One more subnet with the standard pool, on a chain that already has a lending subnet.
pub fn another_subnet(index: u64) -> NetUid {
    let netuid = add_dynamic_network(&U256::from(100 + index), &U256::from(200 + index));
    setup_pool(netuid, 50);
    set_measured_yield(netuid, 2_000);
    netuid
}

pub fn position(who: U256, netuid: NetUid) -> Option<Position<u64>> {
    Positions::<Test>::get(netuid, who)
}

/// The hotkey the tests' longs take their collateral from: the hotkey the first subnet was
/// registered with, so it exists.
pub fn long_hotkey() -> U256 {
    U256::from(1)
}

/// The alpha `who` has staked on `hotkey` on `netuid`, in rao.
pub fn stake_on(who: U256, hotkey: U256, netuid: NetUid) -> u64 {
    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &who, netuid).to_u64()
}

/// The alpha `who` has staked on the hotkey of the tests' longs.
pub fn stake(who: U256, netuid: NetUid) -> u64 {
    stake_on(who, long_hotkey(), netuid)
}

/// Stakes `alpha` of `who` on `hotkey` on `netuid`, and counts it in the alpha outside the
/// pool, as a stake does.
pub fn give_stake(who: U256, hotkey: U256, netuid: NetUid, alpha: u64) {
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey,
        &who,
        netuid,
        AlphaBalance::from(alpha),
    );
    SubnetAlphaOut::<Test>::mutate(netuid, |total| *total += AlphaBalance::from(alpha));
}

/// The alpha outside the pool of `netuid` (`SubnetAlphaOut`), in rao.
pub fn alpha_out(netuid: NetUid) -> u64 {
    SubnetAlphaOut::<Test>::get(netuid).to_u64()
}

/// `sale(alpha)`: what the pool of `netuid` would pay for `alpha` now.
pub fn sale(netuid: NetUid, alpha: u64) -> u64 {
    Lending::sale_value(netuid, alpha)
}

/// [`lending_subnet_weighted`] with longing on as well, and Alice, Bob, Carol and Dave each
/// with `START_STAKE` on the hotkey of the tests' longs.
pub fn long_subnet_weighted(weight: u64) -> NetUid {
    let netuid = lending_subnet_weighted(weight);
    assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
    for who in [alice(), bob(), carol(), dave()] {
        give_stake(who, long_hotkey(), netuid, START_STAKE);
    }
    netuid
}

/// [`long_subnet_weighted`] on a constant-product pool.
pub fn long_subnet() -> NetUid {
    let netuid = long_subnet_weighted(50);
    // Most long-interest scenarios specify the old shared 20% APR and 200% cap explicitly.
    // Keep those inputs intact while making them independent of the short-side settings.
    LongParamsStore::<Test>::put(crate::params::LongParams {
        apr_bps: 2_000,
        rate_cap_bps: 20_000,
        ..LongParamsStore::<Test>::get()
    });
    netuid
}

pub fn long(who: U256, netuid: NetUid) -> Option<LongPosition<U256, u64>> {
    LongPositions::<Test>::get(netuid, who)
}

/// Records the pool of `netuid` as the pool of the start of this block, if the block has
/// no record yet: a test that moved the clock without running the block hook.
pub fn ensure_block_began(netuid: NetUid) {
    if Lending::block_start_pool(netuid).is_none() {
        begin_block_on(netuid);
    }
}

/// `open_long` by `who` from the hotkey of the tests' longs.
pub fn open_long(
    who: U256,
    netuid: NetUid,
    lifted_tao: u64,
    collateral: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::open_long(
        RuntimeOrigin::signed(who),
        netuid,
        lifted_tao,
        collateral,
        long_hotkey(),
    )
    .map(|_| ())
    .map_err(|e| e.error)
}

/// The buying long of `who` on `netuid`, if it is open.
pub fn buy_long(who: U256, netuid: NetUid) -> Option<LongPosition<U256, u64>> {
    BuyLongPositions::<Test>::get(netuid, who)
}

/// `open_buy_long` by `who` from the hotkey of the tests' longs, with no bound on the buy.
pub fn open_buy_long(
    who: U256,
    netuid: NetUid,
    lifted_tao: u64,
    collateral: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::open_buy_long(
        RuntimeOrigin::signed(who),
        netuid,
        lifted_tao,
        collateral,
        long_hotkey(),
        0,
    )
    .map(|_| ())
    .map_err(|e| e.error)
}

/// [`long_subnet`] with buying longs on as well.
pub fn buy_long_subnet() -> NetUid {
    let netuid = long_subnet();
    assert_ok!(Lending::set_is_buy_longing_enabled(
        RuntimeOrigin::root(),
        true
    ));
    netuid
}

/// Opens the standard long for `who`.
pub fn open_standard_long(who: U256, netuid: NetUid) {
    ensure_block_began(netuid);
    assert_ok!(open_long(who, netuid, LIFT, LONG_COLLATERAL));
}

/// Runs `read` on the pool of `netuid` with `tao` and `alpha` taken out of its reserves,
/// and puts them back: the pool as a lift leaves it, or as it was before a deposit.
pub fn with_reserves_lowered<R>(
    netuid: NetUid,
    tao: u64,
    alpha: u64,
    read: impl FnOnce() -> R,
) -> R {
    let (pool_tao, pool_alpha) = (pool_tao(netuid), pool_alpha(netuid));
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(pool_tao - tao));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha - alpha));
    let result = read();
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(pool_tao));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha));
    result
}

/// The least amount of alpha, up to `most`, whose sale into the pool of `netuid` now pays
/// at least `tao`, or `most` if no part of it does: what an interest charge sells and what
/// a default keeps, by a search of the tests' own.
pub fn least_alpha_for(netuid: NetUid, most: u64, tao: u64) -> u64 {
    if tao == 0 {
        return 0;
    }
    if sale(netuid, most) < tao {
        return most;
    }
    let (mut low, mut high) = (0u64, most);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if sale(netuid, mid) >= tao {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

/// The alpha the collateral and the lifted alpha of an open of `lifted_tao` with
/// `collateral` must reach together, by the open's own quote: the dump cover and its
/// interest headroom.
pub fn required_alpha(netuid: NetUid, lifted_tao: u64, collateral: u64) -> u64 {
    Lending::quote_open_long(netuid, lifted_tao, collateral)
        .expect("the open is quotable")
        .required_alpha
}

/// Whether the dump cover lets `collateral` lift `lifted_tao` on `netuid` now.
pub fn is_covered(netuid: NetUid, lifted_tao: u64, collateral: u64) -> bool {
    Lending::quote_open_long(netuid, lifted_tao, collateral)
        .is_ok_and(|quote| collateral.saturating_add(quote.lifted_alpha) >= quote.required_alpha)
}

/// The least collateral the dump cover lets lift `lifted_tao` on `netuid` now. More
/// collateral always covers: the headroom falls as the collateral grows.
pub fn least_collateral_for(netuid: NetUid, lifted_tao: u64) -> u64 {
    let (mut low, mut high) = (0u64, 1_000_000_000 * RAO);
    assert!(is_covered(netuid, lifted_tao, high));
    if is_covered(netuid, lifted_tao, low) {
        return low;
    }
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if is_covered(netuid, lifted_tao, mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

/// The dump cover of `SPEC-longs.md` section 4 in floating point, for a long that lifts
/// `lift` with `collateral` on `netuid`, whose pool has the alpha weight `alpha_weight`: the
/// model the chain's fixed-point amount is held against.
///
/// `X * (1 - (1 - l)^(1 / w_alpha)) * dump_cover_bps / 10,000 + h`, with `X` the alpha
/// issuance of the subnet now and `h` the alpha whose sale, with no fee, raises the interest
/// at the rate cap for the longest life on the pool that holds `X - (A + lifted alpha)`.
pub fn model_required_alpha(netuid: NetUid, lift: u64, collateral: u64, alpha_weight: f64) -> f64 {
    let long = crate::LongParamsStore::<Test>::get();
    let tao_weight = 1.0 - alpha_weight;
    let (pool_tao, pool_alpha) = (pool_tao(netuid) as f64, pool_alpha(netuid) as f64);
    let duration = f64::from(long.max_long_duration_blocks);
    let supply = alpha_issuance(netuid) as f64;
    let (lift, collateral) = (lift as f64, collateral as f64);
    let dump = supply
        * (1.0 - (1.0 - lift / pool_tao).powf(1.0 / alpha_weight))
        * f64::from(long.dump_cover_bps)
        / 10_000.0;
    // The pool after the lift, and after a dump of all the alpha but this long's.
    let lifted_alpha = lift * pool_alpha / pool_tao;
    let (tao_left, alpha_left) = (pool_tao - lift, pool_alpha - lifted_alpha);
    let dumped_alpha = (supply - collateral - lifted_alpha).max(alpha_left);
    let dumped_tao = tao_left * (alpha_left / dumped_alpha).powf(alpha_weight / tao_weight);
    let interest = lift * f64::from(long.rate_cap_bps) * duration / (10_000.0 * 2_628_000.0);
    let net = dumped_alpha
        * ((dumped_tao / (dumped_tao - interest)).powf(tao_weight / alpha_weight) - 1.0);
    dump + net
}

/// Turns the cover check of the longs off, for tests of longs the check would refuse.
pub fn uncover_longs() {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        crate::params::LongParams {
            dump_cover_bps: 0,
            ..crate::LongParamsStore::<Test>::get()
        }
    ));
}

/// The least collateral whose sale pays `lifted_tao` once on the pool of `netuid` as the
/// lift leaves it: a long with it is on the edge of its default. It opens only with the
/// cover check off.
pub fn thin_collateral_for(netuid: NetUid, lifted_tao: u64) -> u64 {
    let lifted_alpha = (u128::from(lifted_tao) * u128::from(pool_alpha(netuid))
        / u128::from(pool_tao(netuid))) as u64;
    with_reserves_lowered(netuid, lifted_tao, lifted_alpha, || {
        least_alpha_for(netuid, 450_000 * RAO, lifted_tao)
    })
}

/// The interest of `lifted` TAO over `blocks` blocks at `bps` a year, rounded down.
pub fn interest_at(lifted: u64, bps: u32, blocks: u64) -> u64 {
    (u128::from(lifted) * u128::from(bps) * u128::from(blocks) / crate::math::RATE_DEN) as u64
}

/// The `LongInterestCharged` events since the last reset: holder, TAO burned, alpha sold
/// and rate.
pub fn long_charges() -> Vec<(U256, u64, u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::LongInterestCharged {
                who,
                burned,
                alpha_sold,
                rate_bps,
                ..
            } => Some((who, burned, alpha_sold, rate_bps)),
            _ => None,
        })
        .collect()
}

/// Lifts the lift cap to the whole pool, for tests that are not about it.
pub fn uncap_longs() {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        crate::params::LongParams {
            max_long_share_bps: 10_000,
            ..crate::LongParamsStore::<Test>::get()
        }
    ));
}

/// The rate sums of `blocks` blocks at one base rate and the launch cap.
pub fn flat_rates(base_bps: u32, blocks: u64) -> RateSums {
    let mut rates = RateSums::default();
    rates.step(base_bps, 20_000, blocks);
    rates
}

/// The interest, in TAO, `pos` accrues over `blocks` blocks at the base rate `base_bps`,
/// with the sale value of its collateral as it is now: the model of a window in which the
/// base rate does not move.
pub fn flat_long_interest(
    pos: &LongPosition<U256, u64>,
    netuid: NetUid,
    base_bps: u32,
    blocks: u64,
) -> Accrued {
    accrue_long(
        pos.lifted_tao,
        sale(netuid, pos.collateral),
        &flat_rates(base_bps, blocks),
        pos.accrual.remainder,
    )
}

/// The lift total of `netuid`.
pub fn lift_total(netuid: NetUid) -> u64 {
    LongLiftTotal::<Test>::get(netuid)
}

/// The collateral total of `netuid`: the alpha locked in its open longs.
pub fn collateral_total(netuid: NetUid) -> u64 {
    LongCollateralTotal::<Test>::get(netuid)
}

/// The sum of the collateral of the open longs and buying longs of `netuid`, from the
/// positions themselves.
pub fn locked_collateral(netuid: NetUid) -> u64 {
    LongPositions::<Test>::iter_prefix(netuid)
        .chain(BuyLongPositions::<Test>::iter_prefix(netuid))
        .map(|(_, pos)| pos.collateral)
        .sum()
}

/// Sets the collateral of the long of `who` in its books and in the subnet's total: the
/// state a long run of interest sales leaves. Nothing but interest lowers the alpha of a
/// long, so the tests that need such a state write the books.
pub fn set_long_collateral(netuid: NetUid, who: U256, collateral: u64) {
    LongPositions::<Test>::mutate(netuid, who, |pos| {
        let pos = pos.as_mut().expect("the long is open");
        LongCollateralTotal::<Test>::mutate(netuid, |total| {
            *total = *total - pos.collateral + collateral;
        });
        pos.collateral = collateral;
    });
}

/// The largest lift the cover allows `collateral` on `netuid` now, by the open's own quote.
/// Zero if not even the smallest lift is covered. The lift cap must not bind.
pub fn largest_covered_lift(netuid: NetUid, collateral: u64) -> u64 {
    let covered = |lift: u64| is_covered(netuid, lift, collateral);
    let mut low = crate::LendingParamsStore::<Test>::get().min_notional;
    if !covered(low) {
        return 0;
    }
    let mut high = pool_tao(netuid) / 2;
    assert!(!covered(high));
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if covered(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

/// The custody account of the open short of `who` on `netuid`.
pub fn custody(who: U256, netuid: NetUid) -> U256 {
    Lending::custody_account(&who, netuid).expect("the short is open")
}

/// Opens the standard short for `who`.
pub fn open_standard(who: U256, netuid: NetUid) {
    ensure_block_began(netuid);
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        Q,
        COLLATERAL,
        0
    ));
}

/// Opens a short of `q` for `who` with exactly the collateral its cover needs.
pub fn open_min(who: U256, netuid: NetUid, q: u64) {
    // The open is the first trade of its block: the pool the quote reads is the pool the
    // open's checks read.
    begin_block_on(netuid);
    let quote = Lending::quote_open_short(netuid, q).expect("the open is quotable");
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        q,
        quote.min_collateral,
        0
    ));
}

/// Lifts the open-interest cap off the books, for tests that are not about it.
///
/// `max_short_share_bps = u32::MAX` so the open check never binds and utilisation-scaled
/// short interest stays at the floor base (the util addon floors to zero for ordinary
/// test sizes).
pub fn uncap(netuid: NetUid) {
    let _ = netuid;
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        crate::params::ShortParams {
            max_short_share_bps: u32::MAX,
            ..crate::ShortParamsStore::<Test>::get()
        }
    ));
}

/// The hash of an ordinary chain for the parent of block `block`: a fixed pseudo-random
/// hash of its number, so every block points at its own place on the circle of the
/// schedule and a test run is the same every time.
pub fn parent_hash_of(block: u64) -> H256 {
    H256::from(sp_io::hashing::blake2_256(
        &(b"lending/test/parent", HashSalt::get(), block).encode(),
    ))
}

/// The place the parent hash of block `block` must point at for every position to fire
/// at the block the tests name, with the schedule as it is before the hook of the block:
///
/// * a charge fires at the block `opened_at + n * interval` of its window;
/// * an end fires at `opened_at + duration`, the first block of its window;
/// * nothing fires at any other block before the last block of its window.
///
/// The rule lets a position fire at any block of its window, so this is one of the
/// histories the chain can have: the one in which each hash happens to point there. If
/// two positions are to fire at one block and no place is on the arcs of both, one fires
/// and the other fires at the next block. `None` if no entry is in play.
fn scripted_draw(block: u64) -> Option<u64> {
    let interval = LendingParamsStore::<Test>::get().charge_interval_blocks;
    let step = u64::from(interval.max(1));
    // The entries in play whose coin is not certain: the place, the arc and whether the
    // tests want the entry to fire now.
    let mut pending: Vec<(u64, u64, bool)> = Vec::new();
    for (lane, window, place, (side, netuid, who)) in Schedule::<Test>::iter_keys() {
        let Stage::Left(blocks_left) =
            Lending::stage(lane, u64::from_be_bytes(window), block, interval)
        else {
            continue;
        };
        let Some(places) = arc(blocks_left) else {
            continue;
        };
        let Some((_, opened_at)) = schedule_of(side, who, netuid) else {
            continue;
        };
        let due = match lane {
            Lane::Charge => {
                // The first block of the charge window of this block that is on the
                // grid of the position.
                let start = window_end(block, interval) + 1 - step;
                let grid = start + (opened_at % step + step - start % step) % step;
                block >= grid
            }
            Lane::ShortEnd | Lane::LongEnd => block >= Lending::ends_from(side, opened_at),
        };
        pending.push((u64::from_be_bytes(place), places, due));
    }
    // The ends first: the hook runs them first.
    pending.reverse();
    let fired = |draw: u64, wanted: bool| {
        pending
            .iter()
            .filter(|(place, places, due)| *due == wanted && on_arc(*place, draw, Some(*places)))
            .count()
    };
    let due: Vec<u64> = pending
        .iter()
        .filter(|(_, _, due)| *due)
        .flat_map(|(place, places, _)| [*place, place.wrapping_sub(places - 1)])
        .collect();
    if due.is_empty() {
        // No entry is to fire: a place that is on no arc, just after a ticket.
        return pending
            .iter()
            .map(|(place, _, _)| place.wrapping_add(1))
            .min_by_key(|draw| fired(*draw, false));
    }
    // The place that fires none of the others and the most of the due.
    due.into_iter()
        .min_by_key(|draw| (fired(*draw, false), usize::MAX - fired(*draw, true)))
}

/// Starts block `n`: its number and the hash of its parent, as the chain sets them
/// before the hooks of a block. The hash is the one that makes every position fire at
/// the block the tests name ([`scripted_draw`]), or with `OrdinaryHashes` the hash of an
/// ordinary chain ([`parent_hash_of`]).
pub fn begin_block(n: u64) {
    System::set_block_number(n);
    let mut hash = parent_hash_of(n);
    if !OrdinaryHashes::get()
        && let Some(draw) = scripted_draw(n)
    {
        hash.as_mut()[..8].copy_from_slice(&draw.to_be_bytes());
    }
    System::set_parent_hash(hash);
}

/// Runs the lending hook of every block up to `n`, and nothing else: the pool and the spot
/// price stay as the test left them.
pub fn run_lending_to(n: u64) {
    while System::block_number() < n {
        begin_block(System::block_number() + 1);
        Lending::on_initialize(System::block_number());
    }
}

/// Runs `read` and undoes everything it wrote: a look at what the chain would do.
fn peek<R>(read: impl FnOnce() -> R) -> R {
    with_transaction(|| TransactionOutcome::Rollback(Ok::<R, DispatchError>(read())))
        .unwrap_or_else(|_| unreachable!("the closure returns `Ok`"))
}

/// The last block of the charge window of the next charge of an open position, and its
/// opening block.
fn schedule_of(side: Side, who: U256, netuid: NetUid) -> Option<(u64, u64)> {
    match side {
        Side::Short => position(who, netuid).map(|pos| (pos.charge_by, pos.opened_at)),
        Side::Long => long(who, netuid).map(|pos| (pos.charge_by, pos.opened_at)),
        Side::BuyLong => buy_long(who, netuid).map(|pos| (pos.charge_by, pos.opened_at)),
    }
}

/// The block at which the hook runs the next charge of an open position, if the test runs
/// the hook of every block from here on and does nothing else: found by running those
/// blocks and undoing them.
pub fn charge_block(side: Side, who: U256, netuid: NetUid) -> u64 {
    let (charge_by, _) = schedule_of(side, who, netuid).expect("the position is open");
    peek(|| {
        while Lending::charge_is_scheduled(side, netuid, &who, charge_by) {
            run_lending_to(System::block_number() + 1);
        }
        System::block_number()
    })
}

/// Whether the hook of this block, which the test has started and not yet run, charges
/// the position: found by running the hook and undoing it.
pub fn charged_in_this_block(side: Side, who: U256, netuid: NetUid) -> bool {
    let Some((charge_by, _)) = schedule_of(side, who, netuid) else {
        return false;
    };
    peek(|| {
        Lending::on_initialize(System::block_number());
        !Lending::charge_is_scheduled(side, netuid, &who, charge_by)
    })
}

/// [`charge_block`] of a short.
pub fn short_charge_block(who: U256, netuid: NetUid) -> u64 {
    charge_block(Side::Short, who, netuid)
}

/// The block at which the hook ends an open position, or tries to, if the test runs the
/// hook of every block from here on and does nothing else: found by running those blocks
/// and undoing them.
pub fn end_block(side: Side, who: U256, netuid: NetUid) -> u64 {
    let (_, opened_at) = schedule_of(side, who, netuid).expect("the position is open");
    peek(|| {
        while Lending::end_is_scheduled(side, netuid, &who, opened_at) {
            run_lending_to(System::block_number() + 1);
        }
        System::block_number()
    })
}

/// The last block of the charge window that holds `block`, under the interval in force.
pub fn charge_window_end(block: u64) -> u64 {
    window_end(
        block,
        LendingParamsStore::<Test>::get().charge_interval_blocks,
    )
}

/// The entries of one window of one lane of the schedule.
pub fn scheduled_in(lane: Lane, window: u64) -> usize {
    Schedule::<Test>::iter_key_prefix((lane, window.to_be_bytes())).count()
}

/// The entries of one lane of the schedule.
pub fn scheduled(lane: Lane) -> usize {
    Schedule::<Test>::iter_key_prefix((lane,)).count()
}

/// The charges that are scheduled: one for each open position of a live subnet.
pub fn scheduled_charges() -> usize {
    scheduled(Lane::Charge)
}

/// The ends that are scheduled, of both sides.
pub fn scheduled_ends() -> usize {
    scheduled(Lane::ShortEnd) + scheduled(Lane::LongEnd)
}

/// [`run_lending_to`] for `n` more blocks.
pub fn step_lending(n: u64) {
    run_lending_to(System::block_number() + n);
}

/// Moves the clock to block `n` without running any hook, then runs the lending hook of
/// block `n`: what a long backlog looks like to the hook.
pub fn jump_lending_to(n: u64) {
    begin_block(n);
    Lending::on_initialize(n);
}

/// One idle step of the subtensor pallet with all the weight it wants: one step of the
/// dissolution cleanup.
pub fn run_block_idle() {
    SubtensorModule::on_idle(
        System::block_number(),
        Weight::from_parts(u64::MAX, u64::MAX),
    );
}

/// Whether the cleanup of `netuid` is still queued or running.
pub fn cleanup_pending(netuid: NetUid) -> bool {
    DissolveCleanupQueue::<Test>::get().contains(&netuid)
        || CurrentDissolveCleanupStatus::<Test>::get().is_some_and(|status| status.netuid == netuid)
}

/// Flags `netuid` for dissolution and runs its cleanup to the end, one idle step per block.
/// Returns the lending events of the cleanup.
pub fn dissolve_to_completion(netuid: NetUid) -> Vec<Event<Test>> {
    assert_ok!(SubtensorModule::do_dissolve_network(netuid));
    dissolve_rest(netuid)
}

/// Runs the cleanup of an already flagged subnet to its end. Returns its lending events.
pub fn dissolve_rest(netuid: NetUid) -> Vec<Event<Test>> {
    let mut seen = Vec::new();
    for _ in 0..512 {
        if !cleanup_pending(netuid) {
            return seen;
        }
        System::reset_events();
        run_block_idle();
        seen.extend(lending_events());
        System::set_block_number(System::block_number() + 1);
    }
    panic!("the dissolution cleanup stalled");
}

/// Flags `netuid` for dissolution, as the deregistration does.
pub fn flag(netuid: NetUid) {
    assert_ok!(SubtensorModule::do_dissolve_network(netuid));
}

/// The settlement of the positions of a flagged subnet, as the cleanup calls it: all of it,
/// in this one call, with the alpha the cleanup has counted for the subnet. Returns what it
/// did.
pub fn settle_now(netuid: NetUid) -> Dissolved {
    Lending::dissolve_positions(netuid, counted_alpha(netuid))
}

/// The alpha value the cleanup counts for `netuid` and splits the pot over: its stakers and
/// the protocol's own alpha, without the collateral of the longs. The cleanup passes it to
/// the settlement.
pub fn counted_alpha(netuid: NetUid) -> u128 {
    let mut status = DissolveCleanupStatus::new(netuid);
    let (counted, _) = SubtensorModule::destroy_alpha_in_out_stakes_get_total_alpha_value(
        netuid,
        &mut frame_support::weights::WeightMeter::new(),
        None,
        &mut status,
    );
    assert!(counted);
    status.subnet_total_alpha_value.unwrap()
}

/// Whether lending holds any record of `netuid`: a position, a book or a debt index.
pub fn has_lending_records(netuid: NetUid) -> bool {
    Positions::<Test>::iter_prefix(netuid).next().is_some()
        || LongPositions::<Test>::iter_prefix(netuid).next().is_some()
        || BuyLongPositions::<Test>::iter_prefix(netuid)
            .next()
            .is_some()
        || DebtIndexes::<Test>::contains_key(netuid)
        || SyntheticOutstanding::<Test>::contains_key(netuid)
        || crate::ShortSettlePrice::<Test>::contains_key(netuid)
        || crate::ShortSettleAlpha::<Test>::contains_key(netuid)
        || crate::ShortSlowPrice::<Test>::contains_key(netuid)
        || ResidualAlpha::<Test>::contains_key(netuid)
        || ShortProceedsTotal::<Test>::contains_key(netuid)
        || crate::ShortCapPrincipalTotal::<Test>::contains_key(netuid)
        || ShortLiftTotal::<Test>::contains_key(netuid)
        || crate::ShortClosedCountedThisBlock::<Test>::contains_key(netuid)
        || LongLiftTotal::<Test>::contains_key(netuid)
        || LongCollateralTotal::<Test>::contains_key(netuid)
        || crate::BlockStartPools::<Test>::contains_key(netuid)
}

/// Stakes `amount` rao from a fresh coldkey on `netuid`; returns the coldkey.
pub fn stake_external(netuid: NetUid, index: u64, amount: u64) -> U256 {
    let hot = U256::from(30_000 + index);
    let cold = U256::from(40_000 + index);
    assert_ok!(SubtensorModule::create_account_if_non_existent(&cold, &hot));
    fund(&cold, amount + EXISTENTIAL_DEPOSIT);
    assert_ok!(SubtensorModule::add_stake(
        RuntimeOrigin::signed(cold),
        hot,
        netuid,
        TaoBalance::from(amount)
    ));
    cold
}

/// The lending events deposited since the events were last reset.
pub fn lending_events() -> Vec<Event<Test>> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::Lending(event) => Some(event),
            _ => None,
        })
        .collect()
}

/// The last lending event.
pub fn last_event() -> Event<Test> {
    lending_events()
        .pop()
        .expect("a lending event was deposited")
}

/// The TAO issuance `pallet_subtensor` counts, in rao.
pub fn subtensor_issuance() -> u64 {
    TotalIssuance::<Test>::get().to_u64()
}

/// Asserts the state invariants: the try-state checks, invariants 1 to 3 of the shorts and
/// invariant 1 of the longs with equality. No test sends TAO to a custody account unless it
/// says so, so the custody of a short holds exactly `C + P + L` (`L` is zero for a minted
/// short; `C` is locked root stake, not custody, for a short opened with root stake).
pub fn assert_invariants() {
    assert_ok!(Lending::do_try_state());
    let mut lifted = std::collections::BTreeMap::<NetUid, u64>::new();
    for (netuid, _, pos) in LongPositions::<Test>::iter().chain(BuyLongPositions::<Test>::iter()) {
        *lifted.entry(netuid).or_default() += pos.lifted_tao;
    }
    for (netuid, total) in LongLiftTotal::<Test>::iter() {
        assert_eq!(
            total,
            lifted.get(&netuid).copied().unwrap_or(0),
            "invariant 1 of the longs on {netuid:?}"
        );
    }
    let mut minted = std::collections::BTreeMap::<NetUid, u64>::new();
    let mut proceeds = std::collections::BTreeMap::<NetUid, u64>::new();
    let mut short_lifted = std::collections::BTreeMap::<NetUid, u64>::new();
    for (netuid, who, pos) in Positions::<Test>::iter() {
        *minted.entry(netuid).or_default() += pos.q;
        *proceeds.entry(netuid).or_default() += pos.proceeds;
        *short_lifted.entry(netuid).or_default() += pos.lifted_tao;
        assert_eq!(
            balance(&Lending::custody_of(&who, netuid, pos.opened_at)),
            pos.custody_tao(Lending::is_root_backed(netuid, &who)),
            "invariant 3: custody of {who:?} on {netuid:?}"
        );
    }
    for (netuid, total) in SyntheticOutstanding::<Test>::iter() {
        assert_eq!(
            total,
            minted.get(&netuid).copied().unwrap_or(0),
            "invariant 1 on {netuid:?}"
        );
    }
    for (netuid, total) in ShortProceedsTotal::<Test>::iter() {
        assert_eq!(
            total,
            proceeds.get(&netuid).copied().unwrap_or(0),
            "invariant 2 on {netuid:?}"
        );
    }
    for (netuid, total) in ShortLiftTotal::<Test>::iter() {
        assert_eq!(
            total,
            short_lifted.get(&netuid).copied().unwrap_or(0),
            "invariant 2b on {netuid:?}"
        );
    }
}

/// `SyntheticOutstanding`, `ResidualAlpha` and `ShortProceedsTotal` of `netuid`.
pub fn books(netuid: NetUid) -> (u64, u64, u64) {
    (
        SyntheticOutstanding::<Test>::get(netuid),
        ResidualAlpha::<Test>::get(netuid),
        ShortProceedsTotal::<Test>::get(netuid),
    )
}

/// A small deterministic generator for the property tests: the same seed gives the same
/// scenario on every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value in `low..=high`.
    pub fn range(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.range(1, 100) <= percent
    }
}

/// A funded account for the property tests.
pub fn trader(index: u64) -> U256 {
    let who = U256::from(5_000 + index);
    if balance(&who) == 0 {
        fund(&who, START_BALANCE);
    }
    who
}

/// Sets the cover multiple to its lowest, one: a short then opens with the collateral that
/// pays for the slippage and the fee of its own sale, and no more.
pub fn thin_cover() {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        crate::params::ShortParams {
            cover_bps: 10_000,
            ..crate::ShortParamsStore::<Test>::get()
        }
    ));
}

/// Opens a short of `Q` for `who` under the lowest cover and leaves it `collateral`: a short
/// whose collateral is about to run out.
pub fn open_thin(who: U256, netuid: NetUid, collateral: u64) {
    thin_cover();
    open_min(who, netuid, Q);
    leave_collateral(who, netuid, collateral);
}

/// Makes the shorts opened from now on minted: the tests written for minted shorts (their
/// issuance, their burns and their books) run on the kind they describe. Lift-funded
/// shorts are the default.
pub fn minted_shorts() {
    crate::ShortFunding::<Test>::put(crate::types::ShortKind::Mint);
}

/// An open V2 coldkey-swap announcement from `source` to `destination`, as the closed
/// `announce_coldkey_swap_v2` call stored it before PR #3397: the commitment, its policy
/// snapshot (a blank destination imports the source policies) and the destination
/// reservation. No new announcement can be made after #3397, but one made before it can
/// still be carried out by `swap_coldkey_announced`. Returns the first block it may be.
pub fn restore_v2_coldkey_swap_announcement(source: U256, destination: U256) -> u64 {
    use pallet_subtensor::{
        ColdkeySwapAnnouncementDelay, ColdkeySwapAnnouncements, ColdkeySwapDestinationReservations,
        ColdkeySwapReservedDestination, ColdkeySwapV2PolicySnapshots,
    };
    use sp_runtime::traits::Hash;
    let when = System::block_number() + ColdkeySwapAnnouncementDelay::<Test>::get();
    let hash = <Test as frame_system::Config>::Hashing::hash_of(&(
        b"coldkey-swap-v2-policy",
        &destination,
        true,
    ));
    ColdkeySwapAnnouncements::<Test>::insert(source, (when, hash));
    ColdkeySwapV2PolicySnapshots::<Test>::insert(source, true);
    ColdkeySwapDestinationReservations::<Test>::insert(destination, source);
    ColdkeySwapReservedDestination::<Test>::insert(source, destination);
    when
}
