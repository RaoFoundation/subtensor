//! `pallet_lending` in the real runtime: its place in the runtime, the initialisation at
//! genesis and at the upgrade, a short and a long end to end, the coldkey swap, the runtime
//! API, the weight of the block hook for the work it runs and the weight of the settlement
//! of a dissolved subnet.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use codec::Encode;
use frame_support::{
    assert_err_ignore_postinfo, assert_noop, assert_ok, traits::Hooks, weights::Weight,
};
use node_subtensor_runtime::{
    BuildStorage, Lending, MAXIMUM_BLOCK_WEIGHT, Runtime, RuntimeCall, RuntimeGenesisConfig,
    RuntimeOrigin, SubtensorModule, System,
};
use pallet_lending::{
    IsLongingEnabled, IsShortingEnabled, LendingParamsStore, LongParamsStore, ShortParamsStore,
    dissolution::Dissolved,
    params::{LendingParams, LongParams, ShortParams},
    weights::{SubstrateWeight, WeightInfo},
};
use pallet_lending_runtime_api::runtime_decl_for_lending_runtime_api::LendingRuntimeApiV2;
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaIn, SubnetAlphaOut,
    SubnetMechanism, SubnetMovingPrice, SubnetStakerYieldEma, SubnetTAO, SubtokenEnabled,
    TotalStake,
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

fn carol() -> AccountId {
    AccountId::new([0xC0; 32])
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

/// Runs the lending hook of the current block: with a switch on, it records the pool of
/// every subnet at the start of the block, which the checks of an open read.
fn begin_block() {
    <Lending as Hooks<u32>>::on_initialize(System::block_number());
}

/// A chain with one deep subnet and shorting switched on by root; Alice holds 100,000 TAO.
///
/// Seeds the measured staker-yield EMA at the historical short APR floor (1,800 bps) so
/// short interest in these runtime smoke tests stays at the util-scaled floor rate.
fn enabled_market() -> NetUid {
    let netuid = pool_subnet(7);
    assert_ok!(Lending::set_is_shorting_enabled(
        RuntimeOrigin::root(),
        true
    ));
    SubnetStakerYieldEma::<Runtime>::insert(
        netuid,
        pallet_subtensor::coinbase::staker_yield::bps_to_ema(1_800),
    );
    fund(&alice(), START);
    begin_block();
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

#[test]
fn the_pallet_keeps_its_index_and_its_call_indices() {
    let netuid = NetUid::from(1);
    // Index 13 was `set_work_budgets`, removed with the per-block budgets: it stays unused.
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
        (
            pallet_lending::Call::set_short_funding {
                kind: pallet_lending::types::ShortKind::Mint,
            }
            .into(),
            17,
        ),
    ];
    for (call, index) in calls {
        assert_eq!(call.encode()[..2], [35, index]);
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
                apr_bps: 1_800,
                rate_cap_bps: 20_000,
            }
        );
        assert_eq!(params.short, ShortParams::default());
        assert_eq!(params.lending, LendingParams::default());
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
                apr_bps: 1_800,
                yield_margin_bps: 500,
                rate_cap_bps: 20_000,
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
            .map(|_| ())
            .map_err(|e| e.error)
        };
        let open_short =
            || Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0);
        // Shorting on, longing off: a short opens and a long does not. Positions open from
        // the block after the first switch is turned on.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        begin_block();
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
            )
            .map_err(|e| e.error),
            pallet_lending::Error::<Runtime>::LongingDisabled
        );
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        // Longs open from the block after the first switch is turned on.
        begin_block();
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

        // The first charge sells collateral into the pool, with no swap fee, and burns the
        // TAO the sale paid. It is at a random block of the charge window after the one
        // of the open, and at the last block of that window whatever the block hashes.
        let interval = LendingParamsStore::<Runtime>::get().charge_interval_blocks;
        let charge_by = Lending::next_charge_by(1, interval);
        assert_eq!(view.position.charge_by, charge_by);
        let blocks = charge_by - 1;
        let tao_issued = pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        let pool_alpha = SubnetAlphaIn::<Runtime>::get(netuid).to_u64();
        System::set_block_number(charge_by);
        <Lending as Hooks<u32>>::on_initialize(charge_by);
        let left = Api::long_position(alice(), netuid)
            .unwrap()
            .position
            .collateral;
        let sold = LONG_COLLATERAL - left;
        assert!(sold > 0);
        // All of the alpha sold is in the pool: an internal trade pays no swap fee.
        assert_eq!(
            SubnetAlphaIn::<Runtime>::get(netuid).to_u64(),
            pool_alpha + sold
        );
        let burned = tao_issued - pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        // 100 TAO at the default 18% a year for the blocks since the open.
        let due = (u128::from(LIFT) * 1_800 * u128::from(blocks) / (10_000 * 2_628_000)) as u64;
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
        // In the block of the switch the chain has no record of the pool at its start: no
        // short opens. The next block has one.
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0),
            pallet_lending::Error::<Runtime>::ShortingDisabled
        );
        begin_block();
        // Short base is measured staker yield (no APR floor). Seed the launch APR so
        // the charge below stays at the 1,800 bps floor this smoke test expects.
        SubnetStakerYieldEma::<Runtime>::insert(
            netuid,
            pallet_subtensor::coinbase::staker_yield::bps_to_ema(1_800),
        );
        let issued = alpha_issuance(netuid);
        // Lift the open-interest share so util-scaled short interest stays at the measured
        // base: this test is about open / charge / close, not cap utilisation.
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_share_bps: pallet_lending::params::MAX_SHORT_SHARE_BPS,
                ..ShortParamsStore::<Runtime>::get()
            }
        ));

        open(&alice(), netuid);

        // A short is lift-funded unless root chose minting: it lifts `q` alpha and `L` TAO
        // in the pool's ratio and sells the alpha, so nothing is minted. Custody holds `L`
        // apart from what the holder owns.
        let view = Api::position(alice(), netuid).expect("the short is open");
        assert_eq!(view.position.q, Q);
        assert_eq!(view.position.collateral, COLLATERAL);
        assert_eq!(view.position.kind, pallet_lending::types::ShortKind::Lift);
        let lifted = view.position.lifted_tao;
        assert!(lifted > 0);
        assert_eq!(
            balance(&view.custody),
            COLLATERAL + view.position.proceeds + lifted
        );
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(balance(&alice()), START - COLLATERAL);
        let market = Api::market(netuid).expect("the subnet is live");
        assert_eq!(market.synthetic_outstanding, Q);
        assert_eq!(market.short_proceeds_total, view.position.proceeds);
        assert_eq!(Api::positions_of(alice()).len(), 1);

        // The first charge takes interest from the collateral and burns it as TAO: it
        // leaves total issuance, the pool is not touched, and the short still owes all of
        // `q`. The charge is at a random block of the charge
        // window after the one of the open, and at the last block of that window whatever
        // the block hashes.
        let interval = LendingParamsStore::<Runtime>::get().charge_interval_blocks;
        let charge_by = Lending::next_charge_by(1, interval);
        assert_eq!(view.position.charge_by, charge_by);
        let blocks = charge_by - 1;
        let tao_issued = pallet_balances::Pallet::<Runtime>::total_issuance().to_u64();
        let pool_tao = SubnetTAO::<Runtime>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<Runtime>::get(netuid).to_u64();
        System::set_block_number(charge_by);
        <Lending as Hooks<u32>>::on_initialize(charge_by);
        let after = Api::position(alice(), netuid).unwrap().position;
        let charged = COLLATERAL - after.collateral;
        // Interest accrues on the frozen opening principal `B = max(P, floor(q × slow))`
        // (update 48), not on the sale proceeds alone. Short base is the measured staker
        // yield (1,800 bps here); util-scaling is a no-op under the full share above.
        let on_base = (u128::from(view.position.opening_tao()) * 1_800 * u128::from(blocks)
            / (10_000 * 2_628_000)) as u64;
        assert!(charged > on_base * 95 / 100 && charged <= on_base);
        assert_eq!(after.q, Q);
        assert_eq!(
            pallet_balances::Pallet::<Runtime>::total_issuance().to_u64(),
            tao_issued - charged
        );
        assert_eq!(
            balance(&view.custody),
            COLLATERAL + view.position.proceeds + lifted - charged
        );
        assert_eq!(SubnetTAO::<Runtime>::get(netuid).to_u64(), pool_tao);
        assert_eq!(SubnetAlphaIn::<Runtime>::get(netuid).to_u64(), pool_alpha);
        assert_eq!(alpha_issuance(netuid), issued);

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

        // Root can choose minted shorts for new opens: such a short mints `q`, lifts
        // nothing, and its close burns what it buys back.
        assert_ok!(Lending::set_short_funding(
            RuntimeOrigin::root(),
            pallet_lending::types::ShortKind::Mint
        ));
        open(&alice(), netuid);
        let view = Api::position(alice(), netuid).expect("the short is open");
        assert_eq!(view.position.kind, pallet_lending::types::ShortKind::Mint);
        assert_eq!(view.position.lifted_tao, 0);
        assert_eq!(balance(&view.custody), COLLATERAL + view.position.proceeds);
        assert_eq!(alpha_issuance(netuid), issued + Q);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(alpha_issuance(netuid), issued);
        assert_ok!(Lending::do_try_state());
    });
}

// The runtime's block numbers are 32 bits. Under the longest duration root can set, the
// end window of a short starts after the last block number: the views report that last
// number and no smaller one, nothing wraps, and the chain charges the short and does not
// end it. A duration that puts the end past the last block number does the same.
#[test]
fn the_longest_duration_does_not_wrap_the_block_numbers_of_the_runtime() {
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        open(&alice(), netuid);
        let never = pallet_lending::params::MAX_DURATION_BLOCKS;
        assert_eq!(never, u32::MAX);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: never,
                max_short_share_bps: pallet_lending::params::MAX_SHORT_SHARE_BPS,
                ..ShortParamsStore::<Runtime>::get()
            }
        ));
        let view = Api::position(alice(), netuid).expect("the short is open");
        assert_eq!((view.ends_from, view.ends_by), (u32::MAX, u32::MAX));
        // The sums are in 64 bits and are cut to the last block number: no opening
        // block gives a window that wraps to a small block number.
        for opened in [1u32, u32::MAX - 50_400, u32::MAX - 1, u32::MAX] {
            let from = Lending::ends_from(pallet_lending::types::Side::Short, opened);
            assert!(from >= opened, "{opened}: {from}");
            assert_eq!(from, u32::MAX);
        }
        // The first charge runs, and the short is not ended: here, and at a block a
        // thousand years on, where a wrapped end would be far in the past.
        let charge_by = view.position.charge_by;
        System::set_block_number(charge_by);
        <Lending as Hooks<u32>>::on_initialize(charge_by);
        let after = Api::position(alice(), netuid).expect("the short is open");
        assert!(after.position.collateral < COLLATERAL);
        let interval = LendingParamsStore::<Runtime>::get().charge_interval_blocks;
        for now in [u64::from(charge_by), 4_000_000_000, u64::from(u32::MAX) - 1] {
            assert_eq!(
                Lending::stage(
                    pallet_lending::schedule::Lane::ShortEnd,
                    Lending::end_set(1),
                    now,
                    interval
                ),
                pallet_lending::schedule::Stage::NotYet
            );
        }
        assert!(Api::position(alice(), netuid).is_some());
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
        begin_block();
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
        // Also from a coldkey that holds no position: the destination's positions alone
        // refuse the swap.
        fund(&carol(), START);
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&carol(), &bob()),
            pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationHasLendingPositions
        );
    });
}

// The coldkey-swap paths of the runtime since PR #3397. The signed `swap_coldkey` names the
// destination in clear and swaps at once: a destination that holds an open position is
// refused, and nothing moves or is charged. The announce calls are closed and store nothing.
// An announcement made before PR #3397 is still carried out by `swap_coldkey_announced`: a
// destination that opened a position in between stops the whole swap, and nothing moves.
#[test]
#[allow(deprecated)]
fn a_coldkey_swap_is_refused_at_the_request_and_reverts_when_it_is_carried_out() {
    use sp_runtime::traits::Hash;
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        fund(&bob(), START);
        fund(&carol(), START);
        open(&alice(), netuid);
        open(&bob(), netuid);

        // The signed swap names a destination that holds a short: refused, and nothing is
        // swapped or charged.
        let held = balance(&alice());
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey(RuntimeOrigin::signed(alice()), bob()),
            pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationHasLendingPositions
        );
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert_eq!(balance(&alice()), held);

        // The announce calls are closed: nothing is announced or reserved.
        assert_noop!(
            SubtensorModule::announce_coldkey_swap_v2(RuntimeOrigin::signed(alice()), carol()),
            pallet_subtensor::Error::<Runtime>::Deprecated
        );
        assert_noop!(
            SubtensorModule::announce_coldkey_swap(
                RuntimeOrigin::signed(alice()),
                <Runtime as frame_system::Config>::Hashing::hash_of(&carol()),
            ),
            pallet_subtensor::Error::<Runtime>::Deprecated
        );
        assert!(!pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::contains_key(alice()));

        // An announcement made before the calls closed, to a destination that held nothing.
        let when = System::block_number()
            + pallet_subtensor::ColdkeySwapAnnouncementDelay::<Runtime>::get();
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(
            alice(),
            (
                when,
                <Runtime as frame_system::Config>::Hashing::hash_of(&(
                    b"coldkey-swap-v2-policy",
                    &carol(),
                    false,
                )),
            ),
        );
        pallet_subtensor::ColdkeySwapV2PolicySnapshots::<Runtime>::insert(alice(), false);
        pallet_subtensor::ColdkeySwapDestinationReservations::<Runtime>::insert(carol(), alice());
        pallet_subtensor::ColdkeySwapReservedDestination::<Runtime>::insert(alice(), carol());
        // Bob's short was only needed for the signed-swap refusal above. Close it and wait
        // one block so its L+P leaves the same-block hold. Genesis now initializes credited
        // flow, so disable pending-cover OI accounting here to let Carol open on the next block.
        pallet_subtensor::FlowPendingCoverBps::<Runtime>::put(0);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        System::set_block_number(System::block_number().saturating_add(1));
        begin_block();
        // The destination opens a short before the swap is carried out.
        open(&carol(), netuid);
        System::set_block_number(when.max(System::block_number()));
        let before = (
            Api::position(alice(), netuid),
            Api::position(carol(), netuid),
            balance(&alice()),
            balance(&carol()),
        );
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(alice()), carol()),
            pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationHasLendingPositions
        );
        // The whole swap reverted: no storage changed.
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert_eq!(
            (
                Api::position(alice(), netuid),
                Api::position(carol(), netuid),
                balance(&alice()),
                balance(&carol()),
            ),
            before
        );

        // Once the destination holds no position, the same swap moves the short.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(carol()),
            netuid,
            u64::MAX
        ));
        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(alice()),
            carol()
        ));
        assert!(Api::position(alice(), netuid).is_none());
        assert_eq!(
            Api::position(carol(), netuid).map(|view| view.position),
            before.0.map(|view| view.position)
        );
        assert_ok!(Lending::do_try_state());
    });
}

// The PQ-key paths of PR #3397 bind or replace the key of an account in place: the account
// keeps its id, so no lending position moves and no lending check is passed by. Governance
// recovery leaves every position where it was, and the signed swap of the recovered holder
// onto another holder is still refused.
#[test]
fn a_pq_key_recovery_leaves_lending_positions_in_place() {
    new_test_ext().execute_with(|| {
        let netuid = enabled_market();
        fund(&bob(), START);
        open(&alice(), netuid);
        open(&bob(), netuid);
        let positions = (Api::position(alice(), netuid), Api::position(bob(), netuid));
        let holders = (
            pallet_lending::HolderPositions::<Runtime>::get(alice()).to_vec(),
            pallet_lending::HolderPositions::<Runtime>::get(bob()).to_vec(),
        );

        // Both holders get a PQ key, so their account policies match and the swap between
        // them reaches the lending check.
        for (who, seed) in [(alice(), [0x21; 32]), (bob(), [0x22; 32])] {
            let pq_public: frame_support::BoundedVec<u8, _> =
                pallet_pq_keys::ml_dsa_65_public_from_seed(&seed)
                    .to_vec()
                    .try_into()
                    .unwrap();
            assert_ok!(node_subtensor_runtime::PqKeys::governance_recover(
                RuntimeOrigin::root(),
                pallet_pq_keys::RecoveryTarget::Native(who),
                pallet_pq_keys::PqScheme::MlDsa65,
                pq_public,
            ));
        }
        assert!(node_subtensor_runtime::PqKeys::is_bound(&alice()));
        assert!(node_subtensor_runtime::PqKeys::is_bound(&bob()));

        assert_eq!(
            (Api::position(alice(), netuid), Api::position(bob(), netuid)),
            positions
        );
        assert_eq!(
            (
                pallet_lending::HolderPositions::<Runtime>::get(alice()).to_vec(),
                pallet_lending::HolderPositions::<Runtime>::get(bob()).to_vec(),
            ),
            holders
        );
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey(RuntimeOrigin::signed(alice()), bob()),
            pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationHasLendingPositions
        );
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert_ok!(Lending::do_try_state());
    });
}

// There is no per-block budget (decision of 2026-12-05): the hook runs every position the
// draw picks and declares, after the work, the measured weight of what it ran. Its fixed
// part, with open positions on every subnet the chain allows, is a small part of the
// block; on top of it, each item adds its own measured weight. Nothing bounds the count
// of items in a block: this prints how many of each kind fill a block alone.
#[test]
fn the_hook_weighs_each_item_it_runs_by_its_own_measurement() {
    // One debt index per subnet with open positions: at most the subnet limit.
    let subnets = new_test_ext().execute_with(SubtensorModule::get_max_subnets);
    assert_eq!(subnets, 128);
    let fixed = Weights::on_initialize_idle()
        + Lending::block_start_weight(u32::from(subnets))
        + Weights::step_debt_indexes(u32::from(subnets))
        + Lending::schedule_reads_weight(3);
    let block = MAXIMUM_BLOCK_WEIGHT.ref_time();
    println!("on_initialize with no item: {fixed:?}");
    assert!(fixed.ref_time() <= block / 10, "{fixed:?}");
    // The weight of each further item, with the read of its key in the schedule.
    let item = |weigh: fn(u32) -> Weight| {
        weigh(101).ref_time() - weigh(100).ref_time() + Lending::schedule_reads_weight(1).ref_time()
    };
    for (label, weigh) in [
        (
            "charge of a short",
            Lending::short_charges_weight as fn(u32) -> Weight,
        ),
        ("charge of a long", Lending::long_charges_weight),
        ("end of a short", Lending::short_expiries_weight),
        ("end of a long", Lending::long_expiries_weight),
    ] {
        let one = item(weigh);
        assert!(one > 0, "{label}");
        // The weight is a line in the items: twice the items, twice the part above one.
        assert_eq!(
            weigh(200).ref_time() - weigh(100).ref_time(),
            weigh(300).ref_time() - weigh(200).ref_time(),
            "{label}"
        );
        println!(
            "{label}: {:.2} ms of ref time an item; {} items fill a block alone",
            one as f64 / 1e9,
            (block - fixed.ref_time()) / one
        );
    }
    // A side is weighed at the heaviest way its items can end: no single measurement of a
    // short is above the weight the hook charges for that many shorts.
    for n in [1u32, 16, 64, 1_000] {
        assert!(Lending::short_charges_weight(n).ref_time() >= Weights::charge_due(n).ref_time());
        assert!(
            Lending::short_expiries_weight(n).ref_time()
                >= Weights::expire_shorts(n)
                    .ref_time()
                    .max(Weights::expire_shorts_underwater(n).ref_time())
        );
    }
}

/// The weight the settlement of a dissolved subnet is charged for `shorts` shorts and
/// `longs` longs.
fn settlement_weight(shorts: u32, longs: u32) -> Weight {
    Lending::dissolution_weight(&Dissolved {
        shorts,
        longs,
        ..Dissolved::default()
    })
}

// The settlement of a dissolved subnet is one step, and the cleanup charges its measured
// weight in full. The weight is a line in the shorts and in the longs of the subnet. It
// does not grow with the stakers: the settlement walks none, and the cleanup's own walk
// pays them. At launch settings it is a small part of a block on the largest pool of
// mainnet.
#[test]
fn the_settlement_of_a_dissolved_subnet_is_a_line_in_its_positions_and_fits_a_block() {
    let block = MAXIMUM_BLOCK_WEIGHT.ref_time();
    // A subnet with no position: a few reads and writes.
    let nothing = settlement_weight(0, 0);
    assert!(nothing.ref_time() < block / 1_000, "{nothing:?}");
    // A line in each side.
    let line = |weigh: fn(u32) -> Weight| {
        let (one, two, three) = (weigh(1_000), weigh(2_000), weigh(3_000));
        assert_eq!(
            two.ref_time() - one.ref_time(),
            three.ref_time() - two.ref_time()
        );
        assert!(two.ref_time() > one.ref_time());
    };
    line(|n| settlement_weight(n, 1));
    line(|n| settlement_weight(1, n));

    // The caps bound the positions of a subnet. At launch settings each side holds at most
    // 1% of the pool TAO, in positions of at least 10 TAO. Mainnet subnet 64 has the
    // largest pool: 188,917 TAO at block 9,631,118 (2026-12-02 UTC). That is at most 188
    // shorts and 188 longs.
    let fifty = settlement_weight(25, 25);
    let launch = settlement_weight(188, 188);
    // If root raises both caps to 20% and every position is of the least size, the same
    // pool holds about 3,150 positions on each side.
    let raised = settlement_weight(3_150, 3_150);
    for (label, weight) in [
        ("50 positions", fifty),
        (
            "mainnet subnet 64 full at the launch caps (188 shorts, 188 longs)",
            launch,
        ),
        (
            "mainnet subnet 64 full at caps of 20% (3,150 shorts, 3,150 longs)",
            raised,
        ),
    ] {
        println!(
            "settlement of a dissolved subnet, {label}: {} ms of ref time, {:.1}% of the \
             block ({weight:?})",
            weight.ref_time() / 1_000_000_000,
            weight.ref_time() as f64 * 100.0 / block as f64,
        );
    }
    assert!(fifty.ref_time() < block / 50, "{fifty:?}");
    assert!(launch.ref_time() < block / 10, "{launch:?}");
}
