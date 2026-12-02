//! `pallet_lending` in the real runtime: its place in the runtime, the initialisation at
//! genesis and at the upgrade, a short and a long end to end, the coldkey swap, the runtime
//! API, the weight of the block hook at the hard maxima of the work budgets and the weight
//! of the settlement of a dissolved subnet.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use codec::Encode;
use frame_support::{assert_noop, assert_ok, traits::Hooks, weights::Weight};
use node_subtensor_runtime::{
    BuildStorage, Lending, MAXIMUM_BLOCK_WEIGHT, Runtime, RuntimeCall, RuntimeGenesisConfig,
    RuntimeOrigin, SubtensorModule, System,
};
use pallet_lending::{
    IsLongingEnabled, IsShortingEnabled, LendingParamsStore, LongParamsStore, ShortParamsStore,
    WorkBudgetsStore,
    dissolution::Dissolved,
    interest::MAX_DUE_BUCKETS_PER_BLOCK,
    params::{LendingParams, LongParams, ShortParams, WorkBudgets},
    weights::{SubstrateWeight, WeightInfo},
};
use pallet_lending_runtime_api::runtime_decl_for_lending_runtime_api::LendingRuntimeApiV1;
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaIn, SubnetAlphaOut,
    SubnetMechanism, SubnetMovingPrice, SubnetTAO, SubtokenEnabled, TotalStake,
};
use pallet_subtensor_swap::{FeeRate, PalSwapInitialized};
use substrate_fixed::types::I96F32;
use subtensor_runtime_common::{AccountId, AlphaBalance, NetUid, TaoBalance, Token};

type Api = Runtime;
type Weights = SubstrateWeight<Runtime>;

const RAO: u64 = 1_000_000_000;
const POOL_TAO: u64 = 50_000 * RAO;
const POOL_ALPHA: u64 = 500_000 * RAO;
const START: u64 = 100_000 * RAO;
const Q: u64 = 1_000 * RAO;
const COLLATERAL: u64 = 400 * RAO;
/// One long: 100 TAO lifted against 10,000 alpha. The dump cover of the lift on this market
/// is about 6,100 alpha, with the 1,000 alpha the lift takes counted towards it.
const LIFT: u64 = 100 * RAO;
const LONG_COLLATERAL: u64 = 10_000 * RAO;

fn alice() -> AccountId {
    AccountId::new([0xA1; 32])
}

fn bob() -> AccountId {
    AccountId::new([0xB0; 32])
}

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis builds")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn fund(who: &AccountId, tao: u64) {
    let credit = SubtensorModule::mint_tao(tao.into());
    let _ = SubtensorModule::spend_tao(who, credit, tao.into());
}

fn balance(who: &AccountId) -> u64 {
    SubtensorModule::get_coldkey_balance(who).to_u64()
}

fn alpha_issuance(netuid: NetUid) -> u64 {
    SubtensorModule::get_alpha_issuance(netuid).to_u64()
}

/// The hotkey Alice stakes on.
fn hotkey() -> AccountId {
    AccountId::new([0xC7; 32])
}

fn stake(who: &AccountId, netuid: NetUid) -> u64 {
    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey(), who, netuid).to_u64()
}

/// Stakes `alpha` of `who` on the hotkey, counted outside the pool as a stake is.
fn give_stake(who: &AccountId, netuid: NetUid, alpha: u64) {
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        who,
        &hotkey()
    ));
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey(),
        who,
        netuid,
        AlphaBalance::from(alpha),
    );
    SubnetAlphaOut::<Runtime>::mutate(netuid, |total| *total += AlphaBalance::from(alpha));
}

/// A dynamic subnet in the emission set, with a 50,000 TAO / 500,000 alpha constant-product
/// pool backed by the subnet account and its moving price at the pool's spot price.
fn pool_subnet(netuid: u16) -> NetUid {
    let netuid = NetUid::from(netuid);
    SubtensorModule::init_new_network(netuid, 100);
    SubnetMechanism::<Runtime>::insert(netuid, 1u16);
    SubtokenEnabled::<Runtime>::insert(netuid, true);
    FirstEmissionBlockNumber::<Runtime>::insert(netuid, 0);
    NetworkRegistrationAllowed::<Runtime>::insert(netuid, true);
    SubnetTAO::<Runtime>::insert(netuid, TaoBalance::from(POOL_TAO));
    SubnetAlphaIn::<Runtime>::insert(netuid, AlphaBalance::from(POOL_ALPHA));
    SubnetAlphaOut::<Runtime>::insert(netuid, AlphaBalance::from(1_000_000 * RAO));
    let subnet_account = SubtensorModule::get_subnet_account_id(netuid).expect("subnet account");
    fund(&subnet_account, POOL_TAO);
    TotalStake::<Runtime>::mutate(|total| *total += TaoBalance::from(POOL_TAO));
    PalSwapInitialized::<Runtime>::insert(netuid, true);
    FeeRate::<Runtime>::insert(netuid, 33);
    SubnetMovingPrice::<Runtime>::insert(
        netuid,
        I96F32::saturating_from_num(Lending::spot_price(netuid)),
    );
    netuid
}

/// A chain with one deep subnet and shorting switched on by root; Alice holds 100,000 TAO.
fn enabled_market() -> NetUid {
    let netuid = pool_subnet(7);
    assert_ok!(Lending::set_is_shorting_enabled(
        RuntimeOrigin::root(),
        true
    ));
    fund(&alice(), START);
    netuid
}

fn open(who: &AccountId, netuid: NetUid) {
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who.clone()),
        netuid,
        Q,
        COLLATERAL,
        0
    ));
}

/// The launch budgets, as the runtime's hard maxima leave them.
fn launch_budgets() -> WorkBudgets {
    let launch = WorkBudgets::default();
    WorkBudgets {
        max_charges_per_block: launch
            .max_charges_per_block
            .min(<Runtime as pallet_lending::Config>::MaxChargesPerBlockLimit::get()),
        max_expiries_per_block: launch
            .max_expiries_per_block
            .min(<Runtime as pallet_lending::Config>::MaxExpiriesPerBlockLimit::get()),
    }
}

#[test]
fn the_pallet_keeps_its_index_and_its_call_indices() {
    let netuid = NetUid::from(1);
    let calls: [(RuntimeCall, u8); 10] = [
        (
            pallet_lending::Call::open_short {
                netuid,
                q: 1,
                collateral: 1,
                min_tao_out: 1,
            }
            .into(),
            0,
        ),
        (
            pallet_lending::Call::close_short {
                netuid,
                max_tao_in: 1,
            }
            .into(),
            1,
        ),
        (
            pallet_lending::Call::open_long {
                netuid,
                lifted_tao: 1,
                collateral_alpha: 1,
                hotkey: AccountId::from([7u8; 32]),
            }
            .into(),
            2,
        ),
        (pallet_lending::Call::close_long { netuid }.into(), 3),
        (
            pallet_lending::Call::set_is_shorting_enabled { enabled: true }.into(),
            10,
        ),
        (
            pallet_lending::Call::set_short_params {
                params: ShortParams::default(),
            }
            .into(),
            11,
        ),
        (
            pallet_lending::Call::set_lending_params {
                params: LendingParams::default(),
            }
            .into(),
            12,
        ),
        (
            pallet_lending::Call::set_work_budgets {
                budgets: WorkBudgets::default(),
            }
            .into(),
            13,
        ),
        (
            pallet_lending::Call::set_is_longing_enabled { enabled: true }.into(),
            14,
        ),
        (
            pallet_lending::Call::set_long_params {
                params: LongParams::default(),
            }
            .into(),
            15,
        ),
    ];
    for (call, index) in calls {
        assert_eq!(call.encode()[..2], [34, index]);
    }
}

#[test]
fn genesis_starts_with_the_launch_parameters_and_both_switches_off() {
    new_test_ext().execute_with(|| {
        let params = Api::params();
        assert!(!params.is_shorting_enabled);
        let long = Api::long_params();
        assert!(!long.is_longing_enabled);
        assert_eq!(
            long.long,
            LongParams {
                dump_cover_bps: 10_000,
                max_long_share_bps: 100,
                max_long_duration_blocks: 50_400,
            }
        );
        assert_eq!(params.short, ShortParams::default());
        assert_eq!(params.lending, LendingParams::default());
        assert_eq!(params.pending_lending, None);
        assert_eq!(params.budgets, launch_budgets());
        // The launch values of the spec.
        assert_eq!(
            params.short,
            ShortParams {
                cover_bps: 40_000,
                max_short_share_bps: 100,
                max_short_duration_blocks: 50_400,
            }
        );
        assert_eq!(
            params.lending,
            LendingParams {
                min_notional: 10 * RAO,
                apr_bps: 2_000,
                yield_margin_bps: 500,
                rate_cap_bps: 20_000,
                rate_delay_blocks: 21_600,
                charge_interval_blocks: 1_800,
            }
        );
    });
}

#[test]
fn the_upgrade_initialises_a_chain_without_lending_and_never_rewrites_it() {
    new_test_ext().execute_with(|| {
        // The chain as it is before the upgrade that adds the pallet: no lending storage.
        let _ = frame_support::storage::unhashed::clear_prefix(
            &sp_io::hashing::twox_128(b"Lending"),
            None,
            None,
        );
        assert!(!ShortParamsStore::<Runtime>::exists());
        assert!(!LendingParamsStore::<Runtime>::exists());
        assert!(!WorkBudgetsStore::<Runtime>::exists());
        assert!(!IsShortingEnabled::<Runtime>::exists());
        assert!(!IsLongingEnabled::<Runtime>::exists());
        assert!(!LongParamsStore::<Runtime>::exists());

        <Lending as Hooks<u32>>::on_runtime_upgrade();

        // Both switches are stored, and both are off.
        assert!(IsShortingEnabled::<Runtime>::exists());
        assert!(!IsShortingEnabled::<Runtime>::get());
        assert!(IsLongingEnabled::<Runtime>::exists());
        assert!(!IsLongingEnabled::<Runtime>::get());
        assert_eq!(ShortParamsStore::<Runtime>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<Runtime>::get(), LongParams::default());
        assert_eq!(
            LendingParamsStore::<Runtime>::get(),
            LendingParams::default()
        );
        assert_eq!(WorkBudgetsStore::<Runtime>::get(), launch_budgets());

        // A later upgrade keeps what root has set since.
        let short = ShortParams {
            max_short_share_bps: 250,
            ..ShortParams::default()
        };
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            short.clone()
        ));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let long = LongParams {
            max_long_share_bps: 300,
            ..LongParams::default()
        };
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            long.clone()
        ));
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        <Lending as Hooks<u32>>::on_runtime_upgrade();
        assert_eq!(ShortParamsStore::<Runtime>::get(), short);
        assert!(IsShortingEnabled::<Runtime>::get());
        assert_eq!(LongParamsStore::<Runtime>::get(), long);
        assert!(IsLongingEnabled::<Runtime>::get());
    });
}

#[test]
fn each_switch_gates_its_own_side_only() {
    new_test_ext().execute_with(|| {
        let netuid = pool_subnet(7);
        fund(&alice(), START);
        give_stake(&alice(), netuid, LONG_COLLATERAL);
        let open_long = || {
            Lending::open_long(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT,
                LONG_COLLATERAL,
                hotkey(),
            )
        };
        let open_short =
            || Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0);
        // Shorting on, longing off: a short opens and a long does not.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_noop!(
            open_long(),
            pallet_lending::Error::<Runtime>::LongingDisabled
        );
        assert_ok!(open_short());
        // Longing on, shorting off: the other way round.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_ok!(open_long());
        fund(&bob(), START);
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(bob()), netuid, Q, COLLATERAL, 0),
            pallet_lending::Error::<Runtime>::ShortingDisabled
        );
        // With both off, both positions still close.
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn a_long_opens_pays_interest_from_its_collateral_and_closes_in_the_runtime() {
    new_test_ext().execute_with(|| {
        let netuid = pool_subnet(7);
        fund(&alice(), START);
        give_stake(&alice(), netuid, LONG_COLLATERAL);
        // Longing is off at launch.
        assert_noop!(
            Lending::open_long(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT,
                LONG_COLLATERAL,
                hotkey()
            ),
            pallet_lending::Error::<Runtime>::LongingDisabled
        );
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        let issued = alpha_issuance(netuid);
        let quote = Api::quote_open_long(netuid, LIFT, LONG_COLLATERAL).expect("quotable");
        // The cover counts alpha: the collateral and the lifted alpha reach it.
        assert_eq!(quote.lifted_alpha, 1_000 * RAO);
        assert!(quote.required_alpha > 6_000 * RAO);
        assert!(LONG_COLLATERAL + quote.lifted_alpha >= quote.required_alpha);

        assert_ok!(Lending::open_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hotkey()
        ));

        // The holder has the lifted TAO, the collateral left its stake, the pool is thinner
        // on both sides in its own ratio and no alpha was minted.
        let view = Api::long_position(alice(), netuid).expect("the long is open");
        assert_eq!(view.position.lifted_tao, LIFT);
        assert_eq!(view.position.lifted_alpha, quote.lifted_alpha);
        assert_eq!(view.position.collateral, LONG_COLLATERAL);
        assert_eq!(balance(&alice()), START + LIFT);
        assert_eq!(stake(&alice(), netuid), 0);
        assert_eq!(alpha_issuance(netuid), issued);
        let market = Api::market(netuid).expect("the subnet is live");
        assert_eq!(market.long_lift_total, LIFT);
        assert_eq!(market.pool_tao, POOL_TAO - LIFT);
        assert_eq!(Api::longs_of(alice()).len(), 1);

        // The first scheduled charge sells collateral into the pool and burns the TAO the
        // sale paid.
        let interval = LendingParamsStore::<Runtime>::get().charge_interval_blocks;
        let tao_issued = pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        let pool_alpha = SubnetAlphaIn::<Runtime>::get(netuid).to_u64();
        System::set_block_number(1 + interval);
        <Lending as Hooks<u32>>::on_initialize(1 + interval);
        let left = Api::long_position(alice(), netuid)
            .unwrap()
            .position
            .collateral;
        let sold = LONG_COLLATERAL - left;
        assert!(sold > 0);
        // The alpha sold is in the pool, but for the swap's fee: this test block has no
        // author, and the fee of such a sale does not enter the pool.
        let fee = pool_alpha + sold - SubnetAlphaIn::<Runtime>::get(netuid).to_u64();
        assert!(fee > 0 && fee <= sold / 1_000);
        let burned = tao_issued - pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        // 100 TAO at 20% a year for 1,800 blocks.
        let due = (u128::from(LIFT) * 2_000 * u128::from(interval) / (10_000 * 2_628_000)) as u64;
        assert!(burned >= due && burned <= due + 2);
        assert_eq!(alpha_issuance(netuid), issued);

        // The quote of a close is what the close does.
        let quote = Api::quote_close_long(alice(), netuid).expect("the close is quotable");
        let before = balance(&alice());
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_eq!(balance(&alice()), before - LIFT);
        assert_eq!(stake(&alice(), netuid), quote.collateral_returned);
        assert_eq!(quote.collateral_returned, left - quote.alpha_sold);
        assert!(Api::long_position(alice(), netuid).is_none());
        assert_eq!(Api::market(netuid).unwrap().long_lift_total, 0);
        assert_eq!(alpha_issuance(netuid), issued);
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn a_short_opens_pays_interest_and_closes_in_the_runtime() {
    new_test_ext().execute_with(|| {
        let netuid = pool_subnet(7);
        fund(&alice(), START);
        // Shorting is off at launch.
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0),
            pallet_lending::Error::<Runtime>::ShortingDisabled
        );
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let issued = alpha_issuance(netuid);

        open(&alice(), netuid);

        let view = Api::position(alice(), netuid).expect("the short is open");
        assert_eq!(view.position.q, Q);
        assert_eq!(view.position.collateral, COLLATERAL);
        assert_eq!(balance(&view.custody), COLLATERAL + view.position.proceeds);
        assert_eq!(alpha_issuance(netuid), issued + Q);
        assert_eq!(balance(&alice()), START - COLLATERAL);
        let market = Api::market(netuid).expect("the subnet is live");
        assert_eq!(market.synthetic_outstanding, Q);
        assert_eq!(market.short_proceeds_total, view.position.proceeds);
        assert_eq!(Api::positions_of(alice()).len(), 1);

        // The first scheduled charge burns interest from the collateral.
        let interval = LendingParamsStore::<Runtime>::get().charge_interval_blocks;
        let tao_issued = pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        System::set_block_number(1 + interval);
        <Lending as Hooks<u32>>::on_initialize(1 + interval);
        let charged = COLLATERAL - Api::position(alice(), netuid).unwrap().position.collateral;
        assert!(charged > 0);
        assert_eq!(
            pallet_balances::Pallet::<Runtime>::total_issuance().to_u64(),
            tao_issued - charged
        );

        // The quote of a close is what the close does.
        let quote = Api::quote_close_short(alice(), netuid).expect("the close is quotable");
        let before = balance(&alice());
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            quote.cost
        ));
        assert_eq!(balance(&alice()), before + quote.refund);
        assert_eq!(alpha_issuance(netuid), issued);
        assert!(Api::position(alice(), netuid).is_none());
        assert_eq!(Api::market(netuid).unwrap().synthetic_outstanding, 0);
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn the_open_quote_is_what_the_open_needs() {
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        let quote = Api::quote_open_short(netuid, Q).expect("the open is quotable");
        assert!(quote.cover >= 4 * quote.proceeds);
        assert_eq!(quote.min_collateral, quote.cover - quote.proceeds);
        // One rao less than the quoted collateral is refused; the quoted collateral opens.
        assert_noop!(
            Lending::open_short(
                RuntimeOrigin::signed(alice()),
                netuid,
                Q,
                quote.min_collateral - 1,
                0
            ),
            pallet_lending::Error::<Runtime>::CoverageNotMet
        );
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            quote.min_collateral,
            quote.proceeds
        ));
        assert_eq!(
            Api::position(alice(), netuid).unwrap().position.proceeds,
            quote.proceeds
        );
    });
}

#[test]
fn a_coldkey_swap_moves_the_short_to_the_new_coldkey() {
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        open(&alice(), netuid);
        let before = Api::position(alice(), netuid).unwrap();
        let held = balance(&before.custody);

        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &bob()));

        assert!(Api::position(alice(), netuid).is_none());
        let after = Api::position(bob(), netuid).expect("the short moved");
        assert_eq!(after.position, before.position);
        assert_ne!(after.custody, before.custody);
        assert_eq!(balance(&after.custody), held);
        assert_eq!(balance(&before.custody), 0);
        assert_ok!(Lending::do_try_state());

        // The new coldkey closes it.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        assert!(Api::position(bob(), netuid).is_none());
    });
}

#[test]
fn a_coldkey_swap_moves_the_long_to_the_new_coldkey() {
    new_test_ext().execute_with(|| {
        let netuid = pool_subnet(7);
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        fund(&alice(), START);
        give_stake(&alice(), netuid, LONG_COLLATERAL);
        assert_ok!(Lending::open_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hotkey()
        ));
        let before = Api::long_position(alice(), netuid).unwrap();

        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &bob()));

        assert!(Api::long_position(alice(), netuid).is_none());
        let after = Api::long_position(bob(), netuid).expect("the long moved");
        assert_eq!(after.position, before.position);
        assert_ok!(Lending::do_try_state());
        // The new coldkey closes it: the swap moved the old key's TAO to it.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(bob()), netuid));
        assert!(Api::long_position(bob(), netuid).is_none());
        assert_eq!(stake(&bob(), netuid), LONG_COLLATERAL);
    });
}

#[test]
fn a_coldkey_swap_onto_a_holder_of_shorts_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        fund(&bob(), START);
        open(&alice(), netuid);
        open(&bob(), netuid);
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&alice(), &bob()),
            pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationHasLendingPositions
        );
    });
}

/// The heaviest way a budget of `budget` items can be split between shorts and longs: each
/// side is weighed by its own measurement, and a side with no item adds nothing.
fn worst_split(budget: u32, shorts: fn(u32) -> Weight, longs: fn(u32) -> Weight) -> Weight {
    let part = |count: u32, weight: fn(u32) -> Weight| {
        if count == 0 {
            Weight::zero()
        } else {
            weight(count)
        }
    };
    (0..=budget)
        .map(|short_items| part(short_items, shorts) + part(budget - short_items, longs))
        .max_by_key(Weight::ref_time)
        .expect("a budget has a split")
}

// The hard maxima of the work budgets are runtime constants. With every budget at its hard
// maximum, spent on any mix of shorts and longs, and open positions on every subnet the
// chain allows, the block hook stays within a tenth of the block, by the measured weights.
#[test]
fn the_hard_maxima_keep_the_hooks_within_the_block() {
    let charges = <Runtime as pallet_lending::Config>::MaxChargesPerBlockLimit::get();
    let expiries = <Runtime as pallet_lending::Config>::MaxExpiriesPerBlockLimit::get();
    // One debt index per subnet with open positions: at most the subnet limit.
    let subnets = new_test_ext().execute_with(SubtensorModule::get_max_subnets);
    assert_eq!(subnets, 128);
    let worst_expiries = worst_split(
        expiries,
        Weights::expire_shorts,
        Lending::long_expiries_weight,
    );
    let worst_charges = worst_split(charges, Weights::charge_due, Lending::long_charges_weight);
    let worst_on_initialize = Weights::on_initialize_idle()
        + Weights::apply_pending_lending_params()
        + Weights::step_debt_indexes(u32::from(subnets))
        + worst_expiries
        + worst_charges
        + Weights::collect_due_buckets(MAX_DUE_BUCKETS_PER_BLOCK);
    println!(
        "on_initialize at the hard maxima: {worst_on_initialize:?} (expiries \
         {worst_expiries:?}, charges {worst_charges:?})"
    );
    let launch = WorkBudgets::default();
    let launch_on_initialize = Weights::on_initialize_idle()
        + Weights::apply_pending_lending_params()
        + Weights::step_debt_indexes(u32::from(subnets))
        + worst_split(
            launch.max_expiries_per_block,
            Weights::expire_shorts,
            Lending::long_expiries_weight,
        )
        + worst_split(
            launch.max_charges_per_block,
            Weights::charge_due,
            Lending::long_charges_weight,
        )
        + Weights::collect_due_buckets(MAX_DUE_BUCKETS_PER_BLOCK);
    println!("on_initialize at the launch budgets: {launch_on_initialize:?}");
    assert!(launch_on_initialize.ref_time() <= worst_on_initialize.ref_time());
    assert!(
        worst_on_initialize.ref_time() <= MAXIMUM_BLOCK_WEIGHT.ref_time() / 10,
        "on_initialize at the hard maxima: {worst_on_initialize:?}"
    );
    // A long costs no less than a short in each part, so the worst block is all longs.
    assert!(
        Lending::long_charges_weight(charges).ref_time() >= Weights::charge_due(charges).ref_time()
    );
    // The launch budgets are within the hard maxima.
    assert!(launch.max_charges_per_block <= charges);
    assert!(launch.max_expiries_per_block <= expiries);
    assert_ne!(worst_on_initialize, Weight::zero());
}

/// The weight the settlement of a dissolved subnet is charged: `positions` positions, half
/// shorts and half longs, `stake_rows` stake rows of the subnet (each weighed as a staker
/// that is paid), and `other_rows` rows of the stake tables that the staker walk reads and
/// that are no stake of the subnet.
fn settlement_weight(positions: u32, stake_rows: u32, other_rows: u64) -> Weight {
    Lending::dissolution_weight(&Dissolved {
        shorts: positions / 2,
        longs: positions - positions / 2,
        stakers: stake_rows,
        stake_rows: u64::from(stake_rows),
        other_rows,
        ..Dissolved::default()
    })
}

// The settlement of a dissolved subnet runs whole, in the one block the cleanup reaches
// it, and the cleanup charges its measured weight in full. The weight is a line in the
// positions, in the stake rows and in the other rows the staker walk reads. This prints it
// for subnets of mainnet, against the block limit.
#[test]
fn the_settlement_of_a_dissolved_subnet_is_weighed_in_full_and_in_a_line() {
    let block = MAXIMUM_BLOCK_WEIGHT.ref_time();
    // A subnet with no position is not walked: a few reads and writes.
    let nothing = settlement_weight(0, 0, 0);
    assert!(nothing.ref_time() < block / 1_000, "{nothing:?}");
    // A line in each part.
    let line = |weigh: fn(u32) -> Weight| {
        let (one, two, three) = (weigh(1_000), weigh(2_000), weigh(3_000));
        assert_eq!(
            two.ref_time() - one.ref_time(),
            three.ref_time() - two.ref_time()
        );
        assert!(two.ref_time() > one.ref_time());
    };
    line(|n| settlement_weight(n, 1, 0));
    line(|n| settlement_weight(2, n, 0));
    line(|n| settlement_weight(2, 1, u64::from(n)));

    // Mainnet's stake tables at block 9,631,118 (2026-12-02 UTC): 45,141 hotkey totals over
    // all subnets and 338,363 stake rows. The walk reads every hotkey total, and every stake
    // row under a hotkey that has alpha on the subnet. The validators' hotkeys have alpha
    // on every subnet and carry most of the chain's stake rows. So on each of the 128
    // subnets the walk reads 288,000 to 320,000 rows that are no stake of that subnet, as
    // the staker walk of the cleanup itself does.
    for (label, positions, stake_rows, other_rows) in [
        (
            "50 positions and 5,000 stakers on a chain with no other stake",
            50,
            5_000,
            0,
        ),
        (
            "50 positions on mainnet subnet 62 (5,247 stakers, 6,957 stake rows)",
            50,
            6_957,
            316_128,
        ),
        (
            "50 positions on mainnet subnet 64, the most stakers (12,459 stakers, 15,757 stake \
             rows)",
            50,
            15_757,
            312_447,
        ),
        (
            "50 positions on mainnet subnet 78, the fewest stakers (48 stakers, 100 stake rows)",
            50,
            100,
            288_656,
        ),
        ("50 positions, no staker", 50, 0, 0),
    ] {
        let weight = settlement_weight(positions, stake_rows, other_rows);
        println!(
            "settlement of a dissolved subnet, {label}: {} ms of ref time, {:.1}% of the \
             block ({weight:?})",
            weight.ref_time() / 1_000_000_000,
            weight.ref_time() as f64 * 100.0 / block as f64,
        );
    }
    // The positions alone are a small part of a block. The staker walk is what weighs.
    let positions_only = settlement_weight(50, 0, 0);
    assert!(positions_only.ref_time() < block / 10, "{positions_only:?}");
}

// A budget above its hard maximum is stored as the maximum, and zero is refused.
#[test]
fn the_work_budgets_are_clamped_to_the_runtime_maxima() {
    new_test_ext().execute_with(|| {
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            WorkBudgets {
                max_charges_per_block: u32::MAX,
                max_expiries_per_block: u32::MAX,
            }
        ));
        assert_eq!(
            Api::params().budgets,
            WorkBudgets {
                max_charges_per_block:
                    <Runtime as pallet_lending::Config>::MaxChargesPerBlockLimit::get(),
                max_expiries_per_block:
                    <Runtime as pallet_lending::Config>::MaxExpiriesPerBlockLimit::get(),
            }
        );
        assert_noop!(
            Lending::set_work_budgets(
                RuntimeOrigin::root(),
                WorkBudgets {
                    max_charges_per_block: 0,
                    max_expiries_per_block: 1,
                }
            ),
            pallet_lending::Error::<Runtime>::InvalidParams
        );
    });
}
