//! Test helpers: the standard lending subnet, block stepping, balances and the invariant check
//! every scenario ends with.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, traits::Hooks, weights::Weight};
use frame_system::RawOrigin;
use pallet_subtensor::{
    BurnHalfLife, BurnIncreaseMult, CurrentDissolveCleanupStatus, DissolveCleanupQueue,
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaIn, SubnetAlphaOut,
    SubnetMovingPrice, SubnetTAO, SubtokenEnabled, TotalIssuance, TotalStake,
};
use pallet_subtensor_swap::{FeeRate, PalSwapInitialized, SwapBalancer};
use sp_core::U256;
use sp_runtime::{BuildStorage, Perquintill};
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

use super::mock::*;
use crate::{
    DebtIndexes, Event, Positions, ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding,
    math::{Accrued, DebtSums, accrue},
    types::Position,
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
}

/// The moving price of `netuid`: the price the deregistration ranking reads, and the price
/// a dissolution settles its shorts at.
pub fn moving(netuid: NetUid) -> U64F64 {
    SubtensorModule::get_moving_alpha_price(netuid)
}

pub fn set_moving(netuid: NetUid, price: f64) {
    SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(price));
}

/// The debt sums of `netuid` as its index holds them.
pub fn debt_sums(netuid: NetUid) -> DebtSums {
    DebtIndexes::<Test>::get(netuid)
        .expect("the subnet has open shorts")
        .sums
}

/// The debt sums of `blocks` blocks at one spot price, base rate and the launch cap.
pub fn flat_sums(spot: U64F64, base_bps: u32, blocks: u64) -> DebtSums {
    let mut sums = DebtSums::default();
    sums.step(spot, base_bps, 20_000, blocks);
    sums
}

/// What `pos` accrues over `blocks` blocks at the spot price of `netuid` as it is now and
/// the base rate `base_bps`: the model of a window in which neither moves.
pub fn flat_interest(pos: &Position<u64>, netuid: NetUid, base_bps: u32, blocks: u64) -> Accrued {
    accrue(
        pos.q,
        pos.holdings(),
        &flat_sums(spot(netuid), base_bps, blocks),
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
    lending_subnet_weighted(50)
}

/// One more subnet with the standard pool, on a chain that already has a lending subnet.
pub fn another_subnet(index: u64) -> NetUid {
    let netuid = add_dynamic_network(&U256::from(100 + index), &U256::from(200 + index));
    setup_pool(netuid, 50);
    netuid
}

pub fn position(who: U256, netuid: NetUid) -> Option<Position<u64>> {
    Positions::<Test>::get(netuid, who)
}

/// The custody account of the open short of `who` on `netuid`.
pub fn custody(who: U256, netuid: NetUid) -> U256 {
    Lending::custody_account(&who, netuid).expect("the short is open")
}

/// Opens the standard short for `who`.
pub fn open_standard(who: U256, netuid: NetUid) {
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
    let quote = Lending::quote_open_short(netuid, q).expect("the open is quotable");
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        q,
        quote.min_collateral,
        0
    ));
}

/// Lifts the open-interest cap to the whole pool, for tests that are not about it.
pub fn uncap(netuid: NetUid) {
    let _ = netuid;
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        crate::params::ShortParams {
            max_short_share_bps: 10_000,
            ..crate::ShortParamsStore::<Test>::get()
        }
    ));
}

/// Runs the lending hook of every block up to `n`, and nothing else: the pool and the spot
/// price stay as the test left them.
pub fn run_lending_to(n: u64) {
    while System::block_number() < n {
        System::set_block_number(System::block_number() + 1);
        Lending::on_initialize(System::block_number());
    }
}

/// [`run_lending_to`] for `n` more blocks.
pub fn step_lending(n: u64) {
    run_lending_to(System::block_number() + n);
}

/// Moves the clock to block `n` without running any hook, then runs the lending hook of
/// block `n`: what a long backlog looks like to the hook.
pub fn jump_lending_to(n: u64) {
    System::set_block_number(n);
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

/// Asserts the state invariants: the try-state checks, and invariants 1 to 3 with equality.
/// No test sends TAO to a custody account unless it says so, so custody holds exactly
/// `C + P`.
pub fn assert_invariants() {
    assert_ok!(Lending::do_try_state());
    let mut minted = std::collections::BTreeMap::<NetUid, u64>::new();
    let mut proceeds = std::collections::BTreeMap::<NetUid, u64>::new();
    for (netuid, who, pos) in Positions::<Test>::iter() {
        *minted.entry(netuid).or_default() += pos.q;
        *proceeds.entry(netuid).or_default() += pos.proceeds;
        assert_eq!(
            balance(&Lending::custody_of(&who, netuid, pos.opened_at)),
            pos.collateral + pos.proceeds,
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
