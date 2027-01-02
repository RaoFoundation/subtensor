#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use frame_support::traits::ExtendedDispatchable;
use frame_support::weights::Weight;
use frame_support::{BoundedVec, assert_noop, assert_ok};
use sp_core::U256;
use sp_runtime::DispatchResult;
use sp_std::collections::btree_map::BTreeMap;
use substrate_fixed::types::{U64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, GammaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::SwapHandler;

use super::mock::*;
use crate::rpc_info::subnet_info::SubnetEmissionWeightsInfoV2;
use crate::*;

pub(super) const TAO: u64 = 1_000_000_000;
pub(super) const GAMMA: u64 = 1_000_000_000;
/// 400 dollars per TAO.
const PRICE: u64 = 400 * GAMMA;
const ORACLE: u64 = 9_000;
pub(super) const OWNER_HOTKEY: u64 = 1;
pub(super) const OWNER_COLDKEY: u64 = 2;
const COLDKEY: u64 = 3;
const HOTKEY: u64 = 4;
const SERVICE: u64 = 7_000;

/// Gives `netuid` a pool of `tao` TAO and `alpha` alpha, enables gamma network-wide and on
/// it, feeds `PRICE`, steps a block and settles its gamma price at spot.
fn enable_gamma(netuid: NetUid, tao: u64, alpha: u64) {
    for hotkey in [HOTKEY, HOTKEY + 1, HOTKEY + 2, HOTKEY + 2_000] {
        assert_ok!(SubtensorModule::set_hotkey_owner(
            &U256::from(COLDKEY),
            &U256::from(hotkey),
        ));
    }
    setup_reserves(netuid, tao.into(), alpha.into());
    GammaEnabled::<Test>::put(true);
    SubnetGammaEnabled::<Test>::insert(netuid, true);
    TaoUsdPriceOracle::<Test>::put(U256::from(ORACLE));
    assert_ok!(SubtensorModule::feed_tao_usd_price(
        RuntimeOrigin::signed(U256::from(ORACLE)),
        PRICE
    ));
    step_block(1);
    let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
    SubnetGammaPrice::<Test>::insert(netuid, spot);
}

/// A gamma subnet that lists `SERVICE`.
pub(super) fn gamma_subnet() -> NetUid {
    let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
    enable_gamma(netuid, 1_000 * TAO, 1_000 * TAO);
    let url = BoundedVec::truncate_from(b"https://service.example".to_vec());
    Services::<Test>::insert(netuid, U256::from(SERVICE), ServiceInfo { url });
    netuid
}

/// The index lists a hotkey for a coldkey exactly when it holds a deposit of that coldkey.
fn assert_gamma_invariants(netuid: NetUid) {
    let deposits: Vec<_> = GammaDeposits::<Test>::iter_prefix(netuid).collect();
    for (hotkey, deposit) in &deposits {
        assert!(ColdkeyGammaHotkeys::<Test>::get(netuid, deposit.coldkey).contains(hotkey));
    }
    let listed: usize = ColdkeyGammaHotkeys::<Test>::iter_prefix(netuid)
        .map(|(coldkey, hotkeys)| {
            for hotkey in &hotkeys {
                assert_eq!(
                    GammaDeposits::<Test>::get(netuid, hotkey).map(|deposit| deposit.coldkey),
                    Some(coldkey)
                );
            }
            hotkeys.len()
        })
        .sum();
    assert_eq!(listed, deposits.len());
}

pub(super) fn mint(netuid: NetUid, coldkey: u64, hotkey: u64, tao: u64) -> GammaBalance {
    if !Owner::<Test>::contains_key(U256::from(hotkey)) {
        assert_ok!(SubtensorModule::set_hotkey_owner(
            &U256::from(coldkey),
            &U256::from(hotkey),
        ));
    }
    add_balance_to_coldkey_account(&U256::from(coldkey), (tao + TAO).into());
    let before = GammaDeposits::<Test>::get(netuid, U256::from(hotkey))
        .map_or(GammaBalance::ZERO, |deposit| deposit.balance);
    assert_ok!(SubtensorModule::mint_gamma(
        RuntimeOrigin::signed(U256::from(coldkey)),
        U256::from(hotkey),
        netuid,
        tao.into(),
        GammaBalance::ZERO,
        None,
    ));
    GammaDeposits::<Test>::get(netuid, U256::from(hotkey))
        .unwrap()
        .balance
        - before
}

/// `hotkey` spends `amount` of its deposit on `netuid` at `SERVICE`.
pub(super) fn spend(netuid: NetUid, hotkey: u64, amount: u64) -> DispatchResult {
    SubtensorModule::spend_gamma(
        RuntimeOrigin::signed(U256::from(hotkey)),
        U256::from(SERVICE),
        netuid,
        amount.into(),
    )
}

pub(super) fn deposit(netuid: NetUid, hotkey: u64) -> GammaDeposit<U256> {
    GammaDeposits::<Test>::get(netuid, U256::from(hotkey)).unwrap()
}

/// The coldkey's gamma balance on `netuid`.
fn gamma_balance(netuid: NetUid, coldkey: u64) -> GammaBalance {
    GammaBalances::<Test>::get(netuid, U256::from(coldkey))
}

/// `coldkey` withdraws up to `amount` from its deposit at `hotkey` to its balance.
fn withdraw(netuid: NetUid, coldkey: u64, hotkey: u64, amount: u64) -> DispatchResult {
    SubtensorModule::withdraw_gamma(
        RuntimeOrigin::signed(U256::from(coldkey)),
        U256::from(hotkey),
        netuid,
        amount.into(),
    )
}

/// `coldkey` deposits up to `amount` of its balance at `hotkey`.
fn deposit_to(netuid: NetUid, coldkey: u64, hotkey: u64, amount: u64) -> DispatchResult {
    SubtensorModule::deposit_gamma(
        RuntimeOrigin::signed(U256::from(coldkey)),
        U256::from(hotkey),
        netuid,
        amount.into(),
        None,
    )
}

/// `coldkey` sends `amount` to `destination`, from and to a balance or the named deposits.
fn transfer(
    netuid: NetUid,
    coldkey: u64,
    destination: u64,
    amount: u64,
    origin_hotkey: Option<u64>,
    destination_hotkey: Option<u64>,
) -> DispatchResult {
    SubtensorModule::transfer_gamma(
        RuntimeOrigin::signed(U256::from(coldkey)),
        U256::from(destination),
        origin_hotkey.map(U256::from),
        destination_hotkey.map(U256::from),
        netuid,
        amount.into(),
    )
}

fn gamma_events() -> Vec<Event<Test>> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::SubtensorModule(
                event @ (Event::GammaMinted { .. }
                | Event::GammaMoved { .. }
                | Event::GammaDepositClosed { .. }
                | Event::GammaDepositDailySpendCapSet { .. }
                | Event::GammaSpent { .. }
                | Event::GammaDeposited { .. }
                | Event::GammaWithdrawn { .. }
                | Event::GammaTransferred { .. }),
            ) => Some(event),
            _ => None,
        })
        .collect()
}

/// The alpha, value and gamma of the last `GammaMinted` event.
fn minted() -> (AlphaBalance, TaoBalance, GammaBalance) {
    gamma_events()
        .into_iter()
        .rev()
        .find_map(|event| match event {
            Event::GammaMinted {
                alpha,
                value,
                gamma,
                ..
            } => Some((alpha, value, gamma)),
            _ => None,
        })
        .unwrap()
}

// =============================================================================
// TAO/USD price
// =============================================================================

#[test]
fn tao_usd_price_first_feed_is_accepted() {
    new_test_ext(7).execute_with(|| {
        TaoUsdPriceOracle::<Test>::put(U256::from(ORACLE));
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(U256::from(ORACLE)),
            PRICE
        ));
        assert_eq!(
            TaoUsdPrice::<Test>::get(),
            Some(TaoUsdPriceState {
                accepted: PRICE,
                feed: PRICE,
                fed_at: 7,
            })
        );
        System::assert_has_event(Event::TaoUsdPriceFed { price: PRICE }.into());
    });
}

#[test]
fn tao_usd_price_rises_by_the_step_and_falls_to_the_feed() {
    new_test_ext(1).execute_with(|| {
        let at = |accepted: u64, feed: u64, blocks: u64| {
            SubtensorModule::tao_usd_price_at(
                &TaoUsdPriceState {
                    accepted,
                    feed,
                    fed_at: 100,
                },
                100 + blocks,
            )
        };
        let (low, high) = (400 * GAMMA, 500 * GAMMA);
        let step = TAO_USD_PRICE_MAX_STEP.mul_ceil(low);

        assert_eq!(at(low, high, 0), low);
        assert_eq!(at(low, high, 1), low + step);
        assert_eq!(at(low, high, 100), low + 100 * step);
        assert_eq!(at(low, high, 10_000), high);
        assert_eq!(at(low, high, u64::MAX - 100), high);
        assert_eq!(at(high, low, 0), low);
        // Any price rises, however low.
        assert_eq!(at(1, high, 1), 2);
    });
}

#[test]
fn mint_tao_usd_price_requires_a_fresh_feed() {
    new_test_ext(1).execute_with(|| {
        let put = |accepted: u64, feed: u64| {
            TaoUsdPrice::<Test>::put(TaoUsdPriceState {
                accepted,
                feed,
                fed_at: 100,
            });
        };
        let unavailable = Err(Error::<Test>::TaoUsdPriceUnavailable);
        assert_eq!(SubtensorModule::mint_tao_usd_price(100), unavailable);

        put(PRICE, PRICE);
        assert_eq!(SubtensorModule::mint_tao_usd_price(400), Ok(PRICE));
        assert_eq!(SubtensorModule::mint_tao_usd_price(401), unavailable);

        put(300 * GAMMA, 400 * GAMMA);
        assert_eq!(SubtensorModule::mint_tao_usd_price(100), Ok(300 * GAMMA));
    });
}

#[test]
fn feed_is_free_for_the_oracle_once_per_block_and_refused_otherwise() {
    new_test_ext(1).execute_with(|| {
        let oracle = RuntimeOrigin::signed(U256::from(ORACLE));
        assert_noop!(
            SubtensorModule::feed_tao_usd_price(oracle.clone(), PRICE),
            DispatchError::BadOrigin
        );
        TaoUsdPriceOracle::<Test>::put(U256::from(ORACLE));
        assert_noop!(
            SubtensorModule::feed_tao_usd_price(RuntimeOrigin::signed(U256::from(COLDKEY)), PRICE),
            DispatchError::BadOrigin
        );
        assert_noop!(
            SubtensorModule::feed_tao_usd_price(oracle.clone(), 0),
            Error::<Test>::InvalidValue
        );
        assert_eq!(
            SubtensorModule::feed_tao_usd_price(oracle.clone(), PRICE),
            Ok(Pays::No.into())
        );

        // A lower feed is accepted at once; a higher one is risen toward. A second feed in a
        // block is refused, and pays.
        System::set_block_number(2);
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            oracle.clone(),
            PRICE / 2
        ));
        assert_noop!(
            SubtensorModule::feed_tao_usd_price(oracle.clone(), PRICE),
            Error::<Test>::TxRateLimitExceeded
        );
        System::set_block_number(3);
        assert_ok!(SubtensorModule::feed_tao_usd_price(oracle, PRICE));
        assert_eq!(TaoUsdPrice::<Test>::get().unwrap().accepted, PRICE / 2);
        assert_eq!(
            SubtensorModule::mint_tao_usd_price(4),
            Ok(PRICE / 2 + TAO_USD_PRICE_MAX_STEP.mul_ceil(PRICE / 2))
        );
    });
}

// =============================================================================
// Enablement and gamma price
// =============================================================================

#[test]
fn gamma_price_falls_to_spot_and_rises_at_the_fast_rate() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let median = SubtensorModule::get_median_subnet_alpha_price();
        let disabled = add_dynamic_network(&U256::from(10), &U256::from(11));
        let far = add_dynamic_network(&U256::from(12), &U256::from(13));
        let unset = add_dynamic_network(&U256::from(14), &U256::from(15));
        let spot = |netuid| <Test as Config>::SwapInterface::current_alpha_price(netuid);
        let price = SubnetGammaPrice::<Test>::get;
        let alpha = U64F64::from_num(core::f64::consts::LN_2)
            / U64F64::from_num(BASKET_FAST_EMA_HALF_LIFE_BLOCKS);

        // Registration sets it to the median subnet alpha price.
        assert_eq!(price(disabled), median);

        // Down to spot at once, up from below by the fast moving price's weight of the gap, at
        // most of itself, and from unset to spot, gamma or not.
        SubnetGammaPrice::<Test>::insert(netuid, spot(netuid) * U64F64::from_num(2));
        let half = spot(disabled) / U64F64::from_num(2);
        SubnetGammaPrice::<Test>::insert(disabled, half);
        let tenth = spot(far) / U64F64::from_num(10);
        SubnetGammaPrice::<Test>::insert(far, tenth);
        SubnetGammaPrice::<Test>::remove(unset);
        step_block(1);
        assert_eq!(price(netuid), spot(netuid));
        assert_eq!(price(disabled), half + (spot(disabled) - half) * alpha);
        assert_eq!(price(far), tenth + tenth * alpha);
        assert_eq!(price(unset), spot(unset));
    });
}

// =============================================================================
// Minting
// =============================================================================

#[test]
fn opening_a_gamma_deposit_allows_owned_and_unassociated_hotkeys() {
    for api_key in [HOTKEY, 99_999] {
        for opening_path in 0..3 {
            new_test_ext(1).execute_with(|| {
                let netuid = gamma_subnet();
                let funder = if api_key == HOTKEY {
                    COLDKEY
                } else {
                    COLDKEY + 100
                };
                let funding_hotkey = HOTKEY + 100;
                let gamma = mint(netuid, funder, funding_hotkey, TAO);
                let signed = || RuntimeOrigin::signed(U256::from(funder));
                add_balance_to_coldkey_account(&U256::from(funder), (10 * TAO).into());
                assert_ok!(SubtensorModule::add_stake(
                    signed(),
                    U256::from(OWNER_HOTKEY),
                    netuid,
                    (2 * TAO).into()
                ));

                let hotkey = U256::from(api_key);
                let staking_owner = Owner::<Test>::try_get(hotkey).ok();
                assert!(staking_owner.is_none_or(|owner| owner == U256::from(funder)));
                match opening_path {
                    0 => {
                        assert_ok!(SubtensorModule::mint_gamma(
                            signed(),
                            hotkey,
                            netuid,
                            TAO.into(),
                            GammaBalance::ZERO,
                            None,
                        ));
                    }
                    1 => {
                        assert_ok!(SubtensorModule::mint_gamma_with_stake(
                            signed(),
                            U256::from(OWNER_HOTKEY),
                            hotkey,
                            netuid,
                            (TAO / 2).into(),
                            GammaBalance::ZERO,
                            None,
                        ));
                    }
                    _ => {
                        assert_ok!(SubtensorModule::move_gamma(
                            signed(),
                            U256::from(funding_hotkey),
                            hotkey,
                            netuid,
                            gamma,
                        ));
                        assert!(!GammaDeposits::<Test>::contains_key(
                            netuid,
                            U256::from(funding_hotkey)
                        ));
                    }
                }
                let funded = deposit(netuid, api_key);
                assert_eq!(funded.coldkey, U256::from(funder));
                assert!(!funded.balance.is_zero());
                assert_eq!(Owner::<Test>::try_get(hotkey).ok(), staking_owner);

                // Administration belongs to the funding coldkey. Neither creating
                // nor modifying this deposit changes the hotkey association.
                assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
                    signed(),
                    hotkey,
                    netuid,
                    Some(GAMMA.into()),
                ));
                let other = || RuntimeOrigin::signed(U256::from(funder + 100));
                assert_noop!(
                    SubtensorModule::set_gamma_deposit_daily_spend_cap(
                        other(),
                        hotkey,
                        netuid,
                        None,
                    ),
                    Error::<Test>::NonAssociatedColdKey
                );
                assert_noop!(
                    SubtensorModule::move_gamma(
                        other(),
                        hotkey,
                        U256::from(funding_hotkey),
                        netuid,
                        funded.balance,
                    ),
                    Error::<Test>::NonAssociatedColdKey
                );
                assert_noop!(
                    SubtensorModule::close_gamma_deposit(other(), hotkey, netuid),
                    Error::<Test>::NonAssociatedColdKey
                );
                assert_eq!(deposit(netuid, api_key).balance, funded.balance);
                // The funder can revoke the hotkey's access by withdrawing all its credits.
                let balance = gamma_balance(netuid, funder);
                assert_ok!(withdraw(netuid, funder, api_key, funded.balance.to_u64()));
                assert!(!GammaDeposits::<Test>::contains_key(netuid, hotkey));
                assert_eq!(gamma_balance(netuid, funder), balance + funded.balance);
                assert_eq!(Owner::<Test>::try_get(hotkey).ok(), staking_owner);
                assert_gamma_invariants(netuid);
            });
        }
    }
}

#[test]
fn gamma_deposit_opening_respects_existing_hotkey_ownership() {
    for api_key in [HOTKEY, OWNER_HOTKEY, 99_999] {
        for opening_path in 0..3 {
            new_test_ext(1).execute_with(|| {
                let netuid = gamma_subnet();
                let funder = COLDKEY + 100;
                let funding_hotkey = HOTKEY + 100;
                let gamma = mint(netuid, funder, funding_hotkey, TAO);
                let signed = || RuntimeOrigin::signed(U256::from(funder));
                add_balance_to_coldkey_account(&U256::from(funder), (10 * TAO).into());
                assert_ok!(SubtensorModule::add_stake(
                    signed(),
                    U256::from(OWNER_HOTKEY),
                    netuid,
                    (2 * TAO).into()
                ));
                let hotkey = U256::from(api_key);
                let owner = Owner::<Test>::try_get(hotkey).ok();
                let before_balance = SubtensorModule::get_coldkey_balance(&U256::from(funder));
                let open = || match opening_path {
                    0 => SubtensorModule::mint_gamma(
                        signed(),
                        hotkey,
                        netuid,
                        TAO.into(),
                        GammaBalance::ZERO,
                        None,
                    ),
                    1 => SubtensorModule::mint_gamma_with_stake(
                        signed(),
                        U256::from(OWNER_HOTKEY),
                        hotkey,
                        netuid,
                        (TAO / 2).into(),
                        GammaBalance::ZERO,
                        None,
                    ),
                    _ => SubtensorModule::move_gamma(
                        signed(),
                        U256::from(funding_hotkey),
                        hotkey,
                        netuid,
                        gamma,
                    ),
                };
                if let Some(owner) = owner {
                    assert_noop!(open(), Error::<Test>::NonAssociatedColdKey);
                    assert!(!GammaDeposits::<Test>::contains_key(netuid, hotkey));
                    assert_eq!(deposit(netuid, funding_hotkey).balance, gamma);
                    assert_eq!(
                        SubtensorModule::get_coldkey_balance(&U256::from(funder)),
                        before_balance
                    );
                    // Rejection must leave the owner's slot available for legitimate funding.
                    add_balance_to_coldkey_account(&owner, (2 * TAO).into());
                    assert_ok!(SubtensorModule::mint_gamma(
                        RuntimeOrigin::signed(owner),
                        hotkey,
                        netuid,
                        TAO.into(),
                        GammaBalance::ZERO,
                        None,
                    ));
                    assert_eq!(deposit(netuid, api_key).coldkey, owner);
                    assert!(!deposit(netuid, api_key).balance.is_zero());
                } else {
                    assert_ok!(open());
                    assert_eq!(deposit(netuid, api_key).coldkey, U256::from(funder));
                    assert!(!deposit(netuid, api_key).balance.is_zero());
                }
                assert_eq!(Owner::<Test>::try_get(hotkey).ok(), owner);
                assert_gamma_invariants(netuid);
            });
        }
    }
}

#[test]
fn mint_gamma_values_at_the_lower_of_gamma_price_and_spot() {
    // Gamma price below spot, then far above it.
    for multiple in [0.5f64, 100.0] {
        new_test_ext(1).execute_with(|| {
            let netuid = gamma_subnet();
            let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(OWNER_HOTKEY));
            add_balance_to_coldkey_account(&coldkey, (11 * TAO).into());
            assert_ok!(SubtensorModule::add_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                netuid,
                (10 * TAO).into()
            ));
            let price = SubnetGammaPrice::<Test>::get(netuid) * U64F64::from_num(multiple);
            SubnetGammaPrice::<Test>::insert(netuid, price);

            let alpha = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &coldkey, netuid,
            );
            let mark = price.min(<Test as Config>::SwapInterface::current_alpha_price(netuid));
            let value = (mark * U64F64::from_num(alpha.to_u64())).to_num::<u64>();
            let gamma = (u128::from(value) * u128::from(PRICE) / u128::from(TAO)) as u64;

            assert_ok!(SubtensorModule::mint_gamma_with_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                U256::from(HOTKEY),
                netuid,
                alpha,
                GammaBalance::ZERO,
                None,
            ));
            System::assert_has_event(
                Event::GammaMinted {
                    netuid,
                    coldkey,
                    hotkey: U256::from(HOTKEY),
                    daily_spend_cap: None,
                    tao: TaoBalance::ZERO,
                    alpha,
                    value: value.into(),
                    gamma: gamma.into(),
                }
                .into(),
            );
            assert_eq!(deposit(netuid, HOTKEY).balance, gamma.into());
            assert_gamma_invariants(netuid);
        });
    }
}

#[test]
fn mint_gamma_values_alpha_at_the_pre_trade_gamma_price() {
    new_test_ext(1).execute_with(|| {
        let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        enable_gamma(netuid, 10_000 * TAO, 1_000_000 * TAO);
        let price = SubnetGammaPrice::<Test>::get(netuid);
        let coldkey = U256::from(COLDKEY);

        // Stake 10,000 TAO, then mint with 1,000 TAO in the same block.
        add_balance_to_coldkey_account(&coldkey, (11_001 * TAO).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            netuid,
            (10_000 * TAO).into()
        ));
        mint(netuid, COLDKEY, HOTKEY, 1_000 * TAO);

        let (alpha, value, _) = minted();
        assert_eq!(
            value.to_u64(),
            (price * U64F64::from_num(alpha.to_u64())).to_num::<u64>()
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn mints_ignore_a_spot_rise_held_across_a_block() {
    new_test_ext(1).execute_with(|| {
        let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        enable_gamma(netuid, 10_000 * TAO, 1_000_000 * TAO);
        let (coldkey, staker, hotkey) = (
            U256::from(COLDKEY),
            U256::from(COLDKEY + 1),
            U256::from(OWNER_HOTKEY),
        );
        add_balance_to_coldkey_account(&coldkey, (1_001 * TAO).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            (1_000 * TAO).into()
        ));
        step_block(1);
        let stake =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &coldkey, netuid);
        let quote = || {
            SubtensorModule::sim_mint_gamma_with_stake(netuid, stake)
                .unwrap()
                .2
        };
        let before = quote().to_u64();

        // Raise spot and hold it into the next block.
        add_balance_to_coldkey_account(&staker, (10_001 * TAO).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(staker),
            hotkey,
            netuid,
            (10_000 * TAO).into()
        ));
        step_block(1);
        assert!(u128::from(quote().to_u64()) * 100 <= u128::from(before) * 101);

        // Sold back, a mint with TAO values at the spot it buys from.
        let stake =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &staker, netuid);
        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(staker),
            hotkey,
            netuid,
            stake
        ));
        let (_, value, _) = SubtensorModule::sim_mint_gamma(netuid, (1_000 * TAO).into()).unwrap();
        assert!(value.to_u64() < 1_000 * TAO);
    });
}

#[test]
fn mint_gamma_with_stake_ignores_an_in_block_spot_rise() {
    let value = |raised: bool| {
        new_test_ext(1).execute_with(|| {
            let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
            enable_gamma(netuid, 10_000 * TAO, 1_000_000 * TAO);
            let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(OWNER_HOTKEY));
            // A position about as deep as the pool, held until the gamma price settles.
            add_balance_to_coldkey_account(&coldkey, (10_001 * TAO).into());
            assert_ok!(SubtensorModule::add_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                netuid,
                (10_000 * TAO).into()
            ));
            step_block(1);
            SubnetGammaPrice::<Test>::insert(
                netuid,
                <Test as Config>::SwapInterface::current_alpha_price(netuid),
            );
            if raised {
                let staker = U256::from(77);
                add_balance_to_coldkey_account(&staker, (200_001 * TAO).into());
                assert_ok!(SubtensorModule::add_stake(
                    RuntimeOrigin::signed(staker),
                    hotkey,
                    netuid,
                    (200_000 * TAO).into()
                ));
            }
            let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &coldkey, netuid,
            );
            assert_ok!(SubtensorModule::mint_gamma_with_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                U256::from(HOTKEY),
                netuid,
                stake,
                GammaBalance::ZERO,
                None,
            ));
            minted().1.to_u64()
        })
    };
    let unraised = value(false);
    assert!(unraised > 0);
    assert!(value(true) <= unraised);
}

#[test]
fn mint_gamma_matches_add_stake_burn_totals() {
    let run = |mint_gamma: bool| {
        new_test_ext(1).execute_with(|| {
            let netuid = gamma_subnet();
            let coldkey = U256::from(COLDKEY);
            add_balance_to_coldkey_account(&coldkey, (101 * TAO).into());
            let author = U256::from(MOCK_BLOCK_BUILDER);
            let author_before = SubtensorModule::get_coldkey_balance(&author);
            let flow_before = SubnetTaoFlow::<Test>::get(netuid);
            System::reset_events();
            if mint_gamma {
                assert_ok!(SubtensorModule::mint_gamma(
                    RuntimeOrigin::signed(coldkey),
                    U256::from(HOTKEY),
                    netuid,
                    (100 * TAO).into(),
                    GammaBalance::ZERO,
                    None,
                ));
                assert!(StakingHotkeys::<Test>::get(coldkey).is_empty());
                assert_eq!(
                    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                        &U256::from(OWNER_HOTKEY),
                        &coldkey,
                        netuid
                    ),
                    AlphaBalance::ZERO
                );
                assert!(!System::events().iter().any(|record| matches!(
                    record.event,
                    RuntimeEvent::SubtensorModule(Event::StakeAdded(..) | Event::AlphaBurned(..))
                )));
                assert_gamma_invariants(netuid);
            } else {
                assert_ok!(SubtensorModule::add_stake_burn(
                    RuntimeOrigin::signed(coldkey),
                    U256::from(OWNER_HOTKEY),
                    netuid,
                    (100 * TAO).into(),
                    None,
                ));
            }
            (
                SubnetTAO::<Test>::get(netuid),
                SubnetAlphaIn::<Test>::get(netuid),
                SubnetAlphaOut::<Test>::get(netuid),
                TotalStake::<Test>::get(),
                SubnetVolume::<Test>::get(netuid),
                pallet_alpha_assets::AlphaBurned::<Test>::get(netuid),
                SubnetTaoFlow::<Test>::get(netuid) - flow_before,
                SubtensorModule::get_coldkey_balance(&author) - author_before,
                SubtensorModule::get_coldkey_balance(&coldkey),
            )
        })
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn mint_gamma_with_stake_burns_as_burn_alpha() {
    let run = |mint_gamma: bool| {
        new_test_ext(1).execute_with(|| {
            let netuid = gamma_subnet();
            let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(OWNER_HOTKEY));
            add_balance_to_coldkey_account(&coldkey, (11 * TAO).into());
            assert_ok!(SubtensorModule::add_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                netuid,
                (10 * TAO).into()
            ));
            let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey, &coldkey, netuid,
            );
            // Half the stake, then more than what is left, which burns the rest.
            for amount in [stake / 2.into(), AlphaBalance::MAX] {
                let staked = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &hotkey, &coldkey, netuid,
                );
                let burned = amount.min(staked);
                if mint_gamma {
                    assert_ok!(SubtensorModule::mint_gamma_with_stake(
                        RuntimeOrigin::signed(coldkey),
                        hotkey,
                        U256::from(HOTKEY),
                        netuid,
                        amount,
                        GammaBalance::ZERO,
                        None,
                    ));
                } else {
                    assert_ok!(SubtensorModule::burn_alpha(
                        RuntimeOrigin::signed(coldkey),
                        hotkey,
                        amount,
                        netuid,
                    ));
                }
                System::assert_has_event(
                    Event::AlphaBurned(coldkey, hotkey, burned, netuid).into(),
                );
            }
            if mint_gamma {
                assert_eq!(
                    ColdkeyGammaHotkeys::<Test>::get(netuid, coldkey).into_inner(),
                    vec![U256::from(HOTKEY)]
                );
                assert_gamma_invariants(netuid);
            }
            (
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &hotkey, &coldkey, netuid,
                ),
                SubnetTAO::<Test>::get(netuid),
                SubnetAlphaIn::<Test>::get(netuid),
                SubnetAlphaOut::<Test>::get(netuid),
                TotalStake::<Test>::get(),
                pallet_alpha_assets::AlphaBurned::<Test>::get(netuid),
            )
        })
    };
    let burned = run(false);
    assert_eq!(burned.0, AlphaBalance::ZERO);
    assert_eq!(run(true), burned);
}

#[test]
fn mint_gamma_opens_and_tops_up_deposits() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(HOTKEY));
        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO);
        assert_eq!(
            deposit(netuid, HOTKEY),
            GammaDeposit {
                coldkey,
                balance: gamma,
                daily_spend_cap: None,
            }
        );

        // A top-up keeps the deposit's terms.
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            Some(GAMMA.into()),
        ));
        let terms = deposit(netuid, HOTKEY);
        let more = mint(netuid, COLDKEY, HOTKEY, TAO);
        assert_eq!(
            deposit(netuid, HOTKEY),
            GammaDeposit {
                balance: gamma.saturating_add(more),
                ..terms
            }
        );

        // Another coldkey cannot mint to the hotkey.
        add_balance_to_coldkey_account(&U256::from(COLDKEY + 100), (2 * TAO).into());
        assert_noop!(
            SubtensorModule::mint_gamma(
                RuntimeOrigin::signed(U256::from(COLDKEY + 100)),
                hotkey,
                netuid,
                TAO.into(),
                GammaBalance::ZERO,
                None,
            ),
            Error::<Test>::NonAssociatedColdKey
        );

        // A coldkey holds at most `MAX_GAMMA_DEPOSITS` deposits per subnet.
        for index in 1..MAX_GAMMA_DEPOSITS as u64 {
            mint(netuid, COLDKEY, HOTKEY + 1_000 + index, TAO);
        }
        assert_eq!(
            ColdkeyGammaHotkeys::<Test>::get(netuid, coldkey).len(),
            MAX_GAMMA_DEPOSITS as usize
        );
        add_balance_to_coldkey_account(&coldkey, (2 * TAO).into());
        assert_noop!(
            SubtensorModule::mint_gamma(
                RuntimeOrigin::signed(coldkey),
                U256::from(HOTKEY + 2_000),
                netuid,
                TAO.into(),
                GammaBalance::ZERO,
                None,
            ),
            Error::<Test>::TooManyGammaDeposits
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn a_mint_names_a_new_deposits_terms_and_must_match_an_existing_ones() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        add_balance_to_coldkey_account(&coldkey, (10 * TAO).into());
        let mint_naming = |hotkey: u64, daily_spend_cap: Option<u64>| {
            SubtensorModule::mint_gamma(
                RuntimeOrigin::signed(coldkey),
                U256::from(hotkey),
                netuid,
                TAO.into(),
                GammaBalance::ZERO,
                daily_spend_cap.map(GammaBalance::from),
            )
        };
        let cap = |hotkey: u64| deposit(netuid, hotkey).daily_spend_cap;

        // The mint that opens the deposit gives it the named cap, with a full bucket; top-ups
        // naming that cap or none keep it, and one naming another is refused.
        assert_ok!(mint_naming(HOTKEY, Some(GAMMA)));
        let opened = Some(GammaDailySpendCap {
            cap: GAMMA.into(),
            bucket: (GAMMA.into(), System::block_number()),
        });
        assert_eq!(cap(HOTKEY), opened);
        assert_ok!(mint_naming(HOTKEY, Some(GAMMA)));
        assert_ok!(mint_naming(HOTKEY, None));
        assert_noop!(
            mint_naming(HOTKEY, Some(2 * GAMMA)),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        assert_eq!(cap(HOTKEY), opened);

        // A deposit opened without a cap refuses a mint naming one.
        assert_ok!(mint_naming(HOTKEY + 2, None));
        assert_noop!(
            mint_naming(HOTKEY + 2, Some(GAMMA)),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );

        // A mint with stake follows the same rule.
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            netuid,
            (2 * TAO).into()
        ));
        let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &U256::from(OWNER_HOTKEY),
            &coldkey,
            netuid,
        );
        let mint_with_stake = |daily_spend_cap: u64| {
            SubtensorModule::mint_gamma_with_stake(
                RuntimeOrigin::signed(coldkey),
                U256::from(OWNER_HOTKEY),
                U256::from(HOTKEY + 1),
                netuid,
                AlphaBalance::from(stake.to_u64() / 4),
                GammaBalance::ZERO,
                Some(daily_spend_cap.into()),
            )
        };
        assert_ok!(mint_with_stake(GAMMA));
        assert_eq!(cap(HOTKEY + 1), opened);
        assert_noop!(
            mint_with_stake(2 * GAMMA),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn mint_gamma_credits_at_least_the_minimum() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(OWNER_HOTKEY));
        add_balance_to_coldkey_account(&coldkey, (2 * TAO).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            TAO.into()
        ));
        let alpha =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &coldkey, netuid);
        let (value, _) =
            SubtensorModule::gamma_for_alpha(alpha, SubtensorModule::gamma_mark(netuid)).unwrap();
        // The lowest price at which the alpha mints `MIN_GAMMA_AMOUNT`.
        let price = (u128::from(MIN_GAMMA_AMOUNT) * u128::from(TAO))
            .div_ceil(u128::from(value.to_u64())) as u64;
        let fed = |price: u64| {
            TaoUsdPrice::<Test>::put(TaoUsdPriceState {
                accepted: price,
                feed: price,
                fed_at: System::block_number(),
            });
        };
        let mint = || {
            SubtensorModule::mint_gamma_with_stake(
                RuntimeOrigin::signed(coldkey),
                hotkey,
                U256::from(HOTKEY),
                netuid,
                alpha,
                GammaBalance::ZERO,
                None,
            )
        };
        fed(price - 1);
        assert_noop!(mint(), Error::<Test>::AmountTooLow);
        fed(price);
        assert_ok!(mint());
        assert_eq!(deposit(netuid, HOTKEY).balance, MIN_GAMMA_AMOUNT.into());
    });
}

#[test]
fn mint_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        add_balance_to_coldkey_account(&coldkey, (12 * TAO).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            netuid,
            TAO.into()
        ));
        let mint = |netuid: NetUid, amount: u64, min_amount_out: u64| {
            SubtensorModule::mint_gamma(
                RuntimeOrigin::signed(coldkey),
                U256::from(HOTKEY),
                netuid,
                amount.into(),
                min_amount_out.into(),
                None,
            )
        };
        let mint_with_stake = |origin_hotkey: u64, destination_hotkey: u64, min_amount_out: u64| {
            SubtensorModule::mint_gamma_with_stake(
                RuntimeOrigin::signed(coldkey),
                U256::from(origin_hotkey),
                U256::from(destination_hotkey),
                netuid,
                AlphaBalance::MAX,
                min_amount_out.into(),
                None,
            )
        };
        let with_stake = || mint_with_stake(OWNER_HOTKEY, HOTKEY, 0);

        GammaEnabled::<Test>::put(false);
        assert_noop!(mint(netuid, TAO, 0), Error::<Test>::GammaDisabled);
        assert_noop!(with_stake(), Error::<Test>::GammaDisabled);
        GammaEnabled::<Test>::put(true);
        SubnetGammaEnabled::<Test>::insert(netuid, false);
        assert_noop!(mint(netuid, TAO, 0), Error::<Test>::GammaDisabled);
        assert_noop!(with_stake(), Error::<Test>::GammaDisabled);
        SubnetGammaEnabled::<Test>::insert(netuid, true);
        SubtokenEnabled::<Test>::insert(netuid, false);
        assert_noop!(mint(netuid, TAO, 0), Error::<Test>::SubtokenDisabled);
        assert_noop!(with_stake(), Error::<Test>::SubtokenDisabled);
        SubtokenEnabled::<Test>::insert(netuid, true);

        let price = SubnetGammaPrice::<Test>::take(netuid);
        assert_noop!(mint(netuid, TAO, 0), Error::<Test>::AmountTooLow);
        assert_noop!(with_stake(), Error::<Test>::AmountTooLow);
        SubnetGammaPrice::<Test>::insert(netuid, price);

        let price = TaoUsdPrice::<Test>::take();
        assert_noop!(mint(netuid, TAO, 0), Error::<Test>::TaoUsdPriceUnavailable);
        assert_noop!(with_stake(), Error::<Test>::TaoUsdPriceUnavailable);
        TaoUsdPrice::<Test>::set(price);

        assert_noop!(mint(netuid, 100_000, 0), Error::<Test>::AmountTooLow);
        assert_noop!(mint(netuid, TAO, u64::MAX), Error::<Test>::SlippageTooHigh);
        assert_noop!(
            mint_with_stake(OWNER_HOTKEY, HOTKEY, u64::MAX),
            Error::<Test>::SlippageTooHigh
        );
        assert_noop!(
            mint_with_stake(99, HOTKEY, 0),
            Error::<Test>::HotKeyAccountNotExists
        );
        assert_noop!(
            mint(netuid, 100 * TAO, 0),
            Error::<Test>::NotEnoughBalanceToStake
        );
        let over_limit = SubnetTAO::<Test>::get(netuid).to_u64() * 1_000 + 1;
        add_balance_to_coldkey_account(&coldkey, over_limit.into());
        assert_noop!(
            mint(netuid, over_limit, 0),
            Error::<Test>::InsufficientLiquidity
        );
        assert_noop!(
            mint(NetUid::from(99), TAO, 0),
            Error::<Test>::SubnetNotExists
        );

        let foreign = HOTKEY + 100;
        assert_ok!(SubtensorModule::set_hotkey_owner(
            &U256::from(OWNER_COLDKEY),
            &U256::from(foreign),
        ));
        add_balance_to_coldkey_account(&U256::from(OWNER_COLDKEY), (2 * TAO).into());
        assert_ok!(SubtensorModule::mint_gamma(
            RuntimeOrigin::signed(U256::from(OWNER_COLDKEY)),
            U256::from(foreign),
            netuid,
            TAO.into(),
            GammaBalance::ZERO,
            None,
        ));
        assert_noop!(
            SubtensorModule::mint_gamma(
                RuntimeOrigin::signed(coldkey),
                U256::from(foreign),
                netuid,
                TAO.into(),
                GammaBalance::ZERO,
                None,
            ),
            Error::<Test>::NonAssociatedColdKey
        );
        assert_noop!(
            mint_with_stake(OWNER_HOTKEY, foreign, 0),
            Error::<Test>::NonAssociatedColdKey
        );
    });
}

// =============================================================================
// Deposits
// =============================================================================

#[test]
fn move_gamma_moves_up_to_the_amount() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        let signed = || RuntimeOrigin::signed(coldkey);
        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO);
        let cap = Some(GammaBalance::from(GAMMA));
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            signed(),
            U256::from(HOTKEY),
            netuid,
            cap
        ));
        let other = mint(netuid, COLDKEY, HOTKEY + 2, TAO);
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            signed(),
            U256::from(HOTKEY + 2),
            netuid,
            Some(GammaBalance::from(MIN_GAMMA_AMOUNT))
        ));
        System::set_block_number(System::block_number() + 100);
        let now = System::block_number();

        // Part of it opens a deposit with the origin's terms and a full bucket.
        let part = GammaBalance::from(gamma.to_u64() / 4);
        assert_ok!(SubtensorModule::move_gamma(
            signed(),
            U256::from(HOTKEY),
            U256::from(HOTKEY + 1),
            netuid,
            part
        ));
        assert_eq!(
            deposit(netuid, HOTKEY + 1),
            GammaDeposit {
                coldkey,
                balance: part,
                daily_spend_cap: cap.map(|cap| GammaDailySpendCap {
                    cap,
                    bucket: (GAMMA.into(), now),
                }),
            }
        );
        assert_eq!(deposit(netuid, HOTKEY).balance, gamma.saturating_sub(part));
        System::assert_has_event(
            Event::GammaMoved {
                netuid,
                coldkey,
                origin_hotkey: U256::from(HOTKEY),
                destination_hotkey: U256::from(HOTKEY + 1),
                amount: part,
            }
            .into(),
        );

        // Into an existing deposit with a cap no looser, which keeps its own terms.
        let terms = deposit(netuid, HOTKEY + 2);
        assert_ok!(SubtensorModule::move_gamma(
            signed(),
            U256::from(HOTKEY + 1),
            U256::from(HOTKEY + 2),
            netuid,
            GammaBalance::from(MIN_GAMMA_AMOUNT)
        ));
        assert_eq!(
            deposit(netuid, HOTKEY + 2),
            GammaDeposit {
                balance: other.saturating_add(MIN_GAMMA_AMOUNT.into()),
                ..terms
            }
        );

        // More than the balance moves all of it and closes the origin.
        assert_ok!(SubtensorModule::move_gamma(
            signed(),
            U256::from(HOTKEY),
            U256::from(HOTKEY + 2),
            netuid,
            GammaBalance::MAX
        ));
        assert_eq!(GammaDeposits::<Test>::get(netuid, U256::from(HOTKEY)), None);
        assert!(!ColdkeyGammaHotkeys::<Test>::get(netuid, coldkey).contains(&U256::from(HOTKEY)));
        System::assert_has_event(
            Event::GammaMoved {
                netuid,
                coldkey,
                origin_hotkey: U256::from(HOTKEY),
                destination_hotkey: U256::from(HOTKEY + 2),
                amount: gamma.saturating_sub(part),
            }
            .into(),
        );
        System::assert_has_event(
            Event::GammaDepositClosed {
                netuid,
                coldkey,
                hotkey: U256::from(HOTKEY),
            }
            .into(),
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn move_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let signed = |coldkey: u64| RuntimeOrigin::signed(U256::from(coldkey));
        let (stranger, theirs) = (COLDKEY + 100, HOTKEY + 100);
        mint(netuid, COLDKEY, HOTKEY, TAO);
        mint(netuid, stranger, theirs, TAO);
        let move_gamma = |coldkey: u64, from: u64, to: u64, amount: u64| {
            SubtensorModule::move_gamma(
                signed(coldkey),
                U256::from(from),
                U256::from(to),
                netuid,
                amount.into(),
            )
        };

        assert_noop!(
            move_gamma(COLDKEY, HOTKEY, HOTKEY, GAMMA),
            Error::<Test>::InvalidValue
        );
        // A move that does not empty the origin takes and leaves at least the minimum.
        let balance = deposit(netuid, HOTKEY).balance.to_u64();
        for amount in [0, MIN_GAMMA_AMOUNT - 1, balance - MIN_GAMMA_AMOUNT + 1] {
            assert_noop!(
                move_gamma(COLDKEY, HOTKEY, HOTKEY + 1, amount),
                Error::<Test>::AmountTooLow
            );
        }
        assert_noop!(
            move_gamma(COLDKEY, HOTKEY + 1, HOTKEY, GAMMA),
            Error::<Test>::GammaDepositDoesNotExist
        );
        assert_noop!(
            move_gamma(COLDKEY, theirs, HOTKEY, GAMMA),
            Error::<Test>::NonAssociatedColdKey
        );
        assert_noop!(
            move_gamma(COLDKEY, HOTKEY, theirs, GAMMA),
            Error::<Test>::NonAssociatedColdKey
        );
        assert_noop!(
            SubtensorModule::move_gamma(
                signed(COLDKEY),
                U256::from(HOTKEY),
                U256::from(HOTKEY + 1),
                NetUid::from(99),
                GAMMA.into()
            ),
            Error::<Test>::SubnetNotExists
        );

        // The setters refuse the same deposits.
        for hotkey in [HOTKEY + 1, theirs] {
            let error = || {
                if hotkey == theirs {
                    Error::<Test>::NonAssociatedColdKey
                } else {
                    Error::<Test>::GammaDepositDoesNotExist
                }
            };
            assert_noop!(
                SubtensorModule::set_gamma_deposit_daily_spend_cap(
                    signed(COLDKEY),
                    U256::from(hotkey),
                    netuid,
                    None
                ),
                error()
            );
            assert_noop!(
                SubtensorModule::close_gamma_deposit(signed(COLDKEY), U256::from(hotkey), netuid),
                error()
            );
        }

        // A move cannot open a deposit past `MAX_GAMMA_DEPOSITS`.
        for index in 1..MAX_GAMMA_DEPOSITS as u64 {
            mint(netuid, COLDKEY, HOTKEY + 1_000 + index, TAO);
        }
        assert_noop!(
            move_gamma(COLDKEY, HOTKEY, HOTKEY + 1, GAMMA),
            Error::<Test>::TooManyGammaDeposits
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn move_gamma_puts_gamma_under_no_looser_cap() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let stranger = COLDKEY + 100;
        mint(netuid, COLDKEY, HOTKEY, TAO);
        mint(netuid, stranger, HOTKEY + 100, TAO);
        let set_cap = |hotkey: u64, cap: Option<u64>| {
            SubtensorModule::set_gamma_deposit_daily_spend_cap(
                RuntimeOrigin::signed(U256::from(COLDKEY)),
                U256::from(hotkey),
                netuid,
                cap.map(GammaBalance::from),
            )
        };
        let move_gamma = || {
            SubtensorModule::move_gamma(
                RuntimeOrigin::signed(U256::from(COLDKEY)),
                U256::from(HOTKEY),
                U256::from(HOTKEY + 1),
                netuid,
                MIN_GAMMA_AMOUNT.into(),
            )
        };
        let cap = || SubtensorModule::gamma_cap(&deposit(netuid, HOTKEY + 1));
        assert_ok!(set_cap(HOTKEY, Some(GAMMA)));

        // Not into a deposit another coldkey opened, which has no cap,
        assert_ok!(transfer(
            netuid,
            stranger,
            COLDKEY,
            MIN_GAMMA_AMOUNT,
            Some(HOTKEY + 100),
            Some(HOTKEY + 1)
        ));
        assert_eq!(cap(), None);
        assert_noop!(
            move_gamma(),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        // nor into one with a looser cap.
        assert_ok!(set_cap(HOTKEY + 1, Some(2 * GAMMA)));
        assert_noop!(
            move_gamma(),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        // A withdrawal and a deposit take it there.
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, MIN_GAMMA_AMOUNT));
        assert_ok!(deposit_to(netuid, COLDKEY, HOTKEY + 1, MIN_GAMMA_AMOUNT));

        // Into one with the same cap or a tighter one, which stays.
        for tighter in [GAMMA, MIN_GAMMA_AMOUNT, 0] {
            assert_ok!(set_cap(HOTKEY + 1, Some(tighter)));
            assert_ok!(move_gamma());
            assert_eq!(cap(), Some(tighter.into()));
        }

        // A paused deposit's gamma moves into a paused one only.
        assert_ok!(set_cap(HOTKEY, Some(0)));
        assert_ok!(move_gamma());
        assert_ok!(set_cap(HOTKEY + 1, Some(MIN_GAMMA_AMOUNT)));
        assert_noop!(
            move_gamma(),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );

        // Gamma under no cap moves into any.
        assert_ok!(set_cap(HOTKEY, None));
        assert_ok!(move_gamma());
        assert_eq!(cap(), Some(MIN_GAMMA_AMOUNT.into()));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn close_gamma_deposit_releases_the_hotkey() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(HOTKEY));
        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO);
        mint(netuid, COLDKEY, HOTKEY + 1, TAO);
        assert_noop!(
            SubtensorModule::close_gamma_deposit(RuntimeOrigin::signed(coldkey), hotkey, netuid),
            Error::<Test>::GammaDepositNotEmpty
        );

        // Spent to zero, the deposit stays open until closed.
        assert_ok!(spend(netuid, HOTKEY, gamma.to_u64()));
        assert_eq!(deposit(netuid, HOTKEY).balance, GammaBalance::ZERO);
        assert_ok!(SubtensorModule::close_gamma_deposit(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid
        ));
        System::assert_has_event(
            Event::GammaDepositClosed {
                netuid,
                coldkey,
                hotkey,
            }
            .into(),
        );
        assert_eq!(GammaDeposits::<Test>::get(netuid, hotkey), None);
        assert_eq!(
            ColdkeyGammaHotkeys::<Test>::get(netuid, coldkey).into_inner(),
            vec![U256::from(HOTKEY + 1)]
        );

        // Closing releases the deposit slot, but opening it for a different
        // coldkey still requires the hotkey's ownership to change first.
        assert_ok!(SubtensorModule::set_hotkey_owner(
            &U256::from(COLDKEY + 100),
            &hotkey,
        ));
        mint(netuid, COLDKEY + 100, HOTKEY, TAO);
        assert_eq!(deposit(netuid, HOTKEY).coldkey, U256::from(COLDKEY + 100));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn close_gamma_deposit_is_free_only_on_success() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(HOTKEY));
        let call =
            RuntimeCall::SubtensorModule(crate::Call::close_gamma_deposit { hotkey, netuid });
        assert_eq!(
            frame_support::dispatch::GetDispatchInfo::get_dispatch_info(&call).pays_fee,
            Pays::Yes
        );

        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO);
        let err =
            SubtensorModule::close_gamma_deposit(RuntimeOrigin::signed(coldkey), hotkey, netuid)
                .unwrap_err();
        assert_eq!(err.error, Error::<Test>::GammaDepositNotEmpty.into());
        assert_eq!(err.post_info.pays_fee, Pays::Yes);

        assert_ok!(spend(netuid, HOTKEY, gamma.to_u64()));
        assert_eq!(
            SubtensorModule::close_gamma_deposit(RuntimeOrigin::signed(coldkey), hotkey, netuid),
            Ok(Pays::No.into())
        );
        assert_eq!(GammaDeposits::<Test>::get(netuid, hotkey), None);
        assert!(!ColdkeyGammaHotkeys::<Test>::contains_key(netuid, coldkey));
    });
}

#[test]
fn daily_spend_cap_bucket_rules() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        mint(netuid, COLDKEY, HOTKEY, 10 * TAO);
        let cap = |cap: Option<u64>| {
            assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
                RuntimeOrigin::signed(coldkey),
                U256::from(HOTKEY),
                netuid,
                cap.map(GammaBalance::from),
            ));
        };
        let spendable = || {
            SubtensorModule::get_gamma_deposit(netuid, U256::from(HOTKEY))
                .unwrap()
                .spendable
                .to_u64()
        };
        let spend = |amount: u64| {
            assert_ok!(spend(netuid, HOTKEY, amount));
        };
        let wait = |blocks: u64| System::set_block_number(System::block_number() + blocks);
        let day = GAMMA_REFILL_BLOCKS;

        // A new cap starts full, and refills evenly over a day up to the cap.
        assert_eq!(spendable(), deposit(netuid, HOTKEY).balance.to_u64());
        cap(Some(100 * GAMMA));
        System::assert_has_event(
            Event::GammaDepositDailySpendCapSet {
                netuid,
                coldkey,
                hotkey: U256::from(HOTKEY),
                daily_spend_cap: Some((100 * GAMMA).into()),
            }
            .into(),
        );
        assert_eq!(spendable(), 100 * GAMMA);
        spend(100 * GAMMA);
        assert_eq!(spendable(), 0);
        // A refill below the spend minimum is not spendable yet.
        wait(1);
        assert_eq!(spendable(), 0);
        wait(day / 4 - 1);
        assert_eq!(spendable(), 25 * GAMMA);
        wait(day);
        assert_eq!(spendable(), 100 * GAMMA);

        // A full bucket plus a day's refill spends two caps in one day.
        spend(100 * GAMMA);
        wait(day);
        spend(100 * GAMMA);
        assert_eq!(spendable(), 0);

        // A changed cap keeps what is available, up to the new cap, and refills at it.
        wait(day / 2);
        cap(Some(200 * GAMMA));
        assert_eq!(spendable(), 50 * GAMMA);
        wait(day / 4);
        assert_eq!(spendable(), 100 * GAMMA);
        cap(Some(40 * GAMMA));
        assert_eq!(spendable(), 40 * GAMMA);

        // Zero pauses the deposit: a spend is refused. Ending the pause refills from nothing.
        cap(Some(0));
        wait(day);
        assert_noop!(
            self::spend(netuid, HOTKEY, GAMMA),
            Error::<Test>::GammaDepositDailySpendCapExceeded
        );
        cap(Some(100 * GAMMA));
        assert_eq!(spendable(), 0);
        wait(day / 4);
        assert_eq!(spendable(), 25 * GAMMA);

        // `None` removes the cap.
        cap(None);
        assert_eq!(spendable(), deposit(netuid, HOTKEY).balance.to_u64());
        assert_gamma_invariants(netuid);
    });
}

// =============================================================================
// Spending
// =============================================================================

#[test]
fn spend_gamma_burns_the_amount_and_counts_it_at_the_service() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (hotkey, service) = (U256::from(HOTKEY), U256::from(SERVICE));
        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO).to_u64();
        mint(netuid, COLDKEY, HOTKEY + 1, TAO);
        let spent = |hotkey: u64| GammaSpent::<Test>::get((netuid, service, U256::from(hotkey)));

        // The deposit's hotkey spends; the amount adds to what it has spent at the service.
        assert_ok!(spend(netuid, HOTKEY, GAMMA));
        System::assert_last_event(
            Event::GammaSpent {
                netuid,
                hotkey,
                service,
                amount: GAMMA.into(),
            }
            .into(),
        );
        assert_ok!(spend(netuid, HOTKEY, 2 * GAMMA));
        assert_eq!(deposit(netuid, HOTKEY).balance, (gamma - 3 * GAMMA).into());
        assert_eq!(spent(HOTKEY), (3 * GAMMA).into());
        assert_eq!(spent(HOTKEY + 1), GammaBalance::ZERO);

        // The last units spend below the minimum, and the deposit stays open.
        let rest = MIN_GAMMA_AMOUNT - 1;
        assert_ok!(spend(netuid, HOTKEY, gamma - 3 * GAMMA - rest));
        assert_ok!(spend(netuid, HOTKEY, rest));
        assert_eq!(deposit(netuid, HOTKEY).balance, GammaBalance::ZERO);
        assert_eq!(spent(HOTKEY), gamma.into());
        for amount in [0, 1] {
            assert_noop!(spend(netuid, HOTKEY, amount), Error::<Test>::AmountTooLow);
        }
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn spend_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let gamma = mint(netuid, COLDKEY, HOTKEY, TAO).to_u64();
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            RuntimeOrigin::signed(U256::from(COLDKEY)),
            U256::from(HOTKEY),
            netuid,
            Some((2 * GAMMA).into()),
        ));
        let spend_at = |service: u64, netuid: NetUid, amount: u64| {
            SubtensorModule::spend_gamma(
                RuntimeOrigin::signed(U256::from(HOTKEY)),
                U256::from(service),
                netuid,
                amount.into(),
            )
        };

        assert_noop!(
            spend_at(SERVICE, NetUid::from(99), GAMMA),
            Error::<Test>::SubnetNotExists
        );
        assert_noop!(
            spend_at(SERVICE + 1, netuid, GAMMA),
            Error::<Test>::ServiceDoesNotExist
        );
        // Only the hotkey spends its deposit, not the coldkey that owns it.
        assert_noop!(
            SubtensorModule::spend_gamma(
                RuntimeOrigin::signed(U256::from(COLDKEY)),
                U256::from(SERVICE),
                netuid,
                GAMMA.into(),
            ),
            Error::<Test>::GammaDepositDoesNotExist
        );
        for amount in [0, MIN_GAMMA_AMOUNT - 1] {
            assert_noop!(spend(netuid, HOTKEY, amount), Error::<Test>::AmountTooLow);
        }
        assert_noop!(
            spend(netuid, HOTKEY, gamma + 1),
            Error::<Test>::InsufficientGammaBalance
        );
        assert_noop!(
            spend(netuid, HOTKEY, 2 * GAMMA + 1),
            Error::<Test>::GammaDepositDailySpendCapExceeded
        );
        assert_ok!(spend(netuid, HOTKEY, 2 * GAMMA));
    });
}

/// Every deposit, and what each hotkey has spent at each service, follows from the gamma events.
#[test]
fn gamma_events_reconstruct_deposits() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        let signed = || RuntimeOrigin::signed(coldkey);
        System::reset_events();

        mint(netuid, COLDKEY, HOTKEY, 2 * TAO);
        mint(netuid, COLDKEY, HOTKEY + 1, TAO);
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            signed(),
            U256::from(HOTKEY),
            netuid,
            Some((5 * GAMMA).into())
        ));
        assert_ok!(SubtensorModule::move_gamma(
            signed(),
            U256::from(HOTKEY),
            U256::from(HOTKEY + 2),
            netuid,
            (50 * GAMMA).into()
        ));
        assert_ok!(spend(netuid, HOTKEY, 3 * GAMMA));
        assert_ok!(spend(netuid, HOTKEY + 2, GAMMA));
        assert_ok!(spend(
            netuid,
            HOTKEY + 1,
            deposit(netuid, HOTKEY + 1).balance.to_u64()
        ));
        assert_ok!(SubtensorModule::close_gamma_deposit(
            signed(),
            U256::from(HOTKEY + 1),
            netuid
        ));
        assert_ok!(SubtensorModule::move_gamma(
            signed(),
            U256::from(HOTKEY + 2),
            U256::from(HOTKEY),
            netuid,
            GammaBalance::MAX
        ));
        add_balance_to_coldkey_account(&coldkey, (2 * TAO).into());
        assert_ok!(SubtensorModule::mint_gamma(
            signed(),
            U256::from(HOTKEY + 1),
            netuid,
            TAO.into(),
            GammaBalance::ZERO,
            Some(GAMMA.into())
        ));

        // (coldkey, balance, daily spend cap) per hotkey, and spent per (service, hotkey).
        let mut rebuilt = BTreeMap::new();
        let mut spent = BTreeMap::new();
        for event in gamma_events() {
            match event {
                Event::GammaMinted {
                    hotkey,
                    coldkey,
                    daily_spend_cap,
                    gamma,
                    ..
                } => {
                    rebuilt
                        .entry(hotkey)
                        .or_insert((coldkey, GammaBalance::ZERO, daily_spend_cap))
                        .1 += gamma;
                }
                Event::GammaMoved {
                    origin_hotkey,
                    destination_hotkey,
                    amount,
                    ..
                } => {
                    let origin = rebuilt.get_mut(&origin_hotkey).unwrap();
                    origin.1 -= amount;
                    let terms = (origin.0, GammaBalance::ZERO, origin.2);
                    rebuilt.entry(destination_hotkey).or_insert(terms).1 += amount;
                }
                Event::GammaDepositClosed { hotkey, .. } => {
                    rebuilt.remove(&hotkey);
                }
                Event::GammaDepositDailySpendCapSet {
                    hotkey,
                    daily_spend_cap,
                    ..
                } => {
                    rebuilt.get_mut(&hotkey).unwrap().2 = daily_spend_cap;
                }
                Event::GammaSpent {
                    hotkey,
                    service,
                    amount,
                    ..
                } => {
                    rebuilt.get_mut(&hotkey).unwrap().1 -= amount;
                    *spent.entry((service, hotkey)).or_insert(GammaBalance::ZERO) += amount;
                }
                _ => unreachable!(),
            }
        }
        let stored: BTreeMap<_, _> = GammaDeposits::<Test>::iter_prefix(netuid)
            .map(|(hotkey, deposit)| {
                (
                    hotkey,
                    (
                        deposit.coldkey,
                        deposit.balance,
                        SubtensorModule::gamma_cap(&deposit),
                    ),
                )
            })
            .collect();
        assert_eq!(rebuilt, stored);
        assert_eq!(
            spent,
            GammaSpent::<Test>::iter_prefix((netuid,)).collect::<BTreeMap<_, _>>()
        );
        assert_gamma_invariants(netuid);
    });
}

// =============================================================================
// Swaps
// =============================================================================

#[test]
fn announced_coldkey_swap_blocks_its_gamma_calls_but_not_its_hotkeys_spends() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        mint(netuid, COLDKEY, HOTKEY, TAO);
        add_balance_to_coldkey_account(&coldkey, (2 * TAO).into());
        let dispatch = |who: U256, call: SubtensorCall| {
            <CheckColdkeySwap<Test> as ExtendedDispatchable<RuntimeCall>>::dispatch_with_extension(
                RuntimeOrigin::signed(who),
                RuntimeCall::SubtensorModule(call),
            )
            .map_err(|error| error.error)
        };
        let announce = |who: U256| {
            ColdkeySwapAnnouncements::<Test>::insert(
                who,
                (System::block_number(), sp_core::H256::zero()),
            );
        };
        let spend = || SubtensorCall::spend_gamma {
            service: U256::from(SERVICE),
            netuid,
            amount: GAMMA.into(),
        };
        let announced = Err(Error::<Test>::ColdkeySwapAnnounced.into());

        announce(coldkey);
        for call in [
            SubtensorCall::mint_gamma {
                hotkey: U256::from(HOTKEY),
                netuid,
                amount: TAO.into(),
                min_amount_out: GammaBalance::ZERO,
                daily_spend_cap: None,
            },
            SubtensorCall::move_gamma {
                origin_hotkey: U256::from(HOTKEY),
                destination_hotkey: U256::from(HOTKEY + 2),
                netuid,
                amount: GAMMA.into(),
            },
            SubtensorCall::set_gamma_deposit_daily_spend_cap {
                hotkey: U256::from(HOTKEY),
                netuid,
                daily_spend_cap: None,
            },
            SubtensorCall::deposit_gamma {
                hotkey: U256::from(HOTKEY),
                netuid,
                amount: GAMMA.into(),
                daily_spend_cap: None,
            },
            SubtensorCall::withdraw_gamma {
                hotkey: U256::from(HOTKEY),
                netuid,
                amount: GAMMA.into(),
            },
            SubtensorCall::transfer_gamma {
                destination_coldkey: U256::from(COLDKEY + 100),
                origin_hotkey: None,
                destination_hotkey: None,
                netuid,
                amount: GAMMA.into(),
            },
        ] {
            assert_eq!(dispatch(coldkey, call), announced);
        }

        // Its hotkey still spends its deposit.
        let before = deposit(netuid, HOTKEY).balance;
        assert_ok!(dispatch(U256::from(HOTKEY), spend()));
        assert_eq!(
            deposit(netuid, HOTKEY).balance,
            before.saturating_sub(GAMMA.into())
        );

        // A hotkey whose own swap is announced cannot spend.
        announce(U256::from(HOTKEY));
        assert_eq!(dispatch(U256::from(HOTKEY), spend()), announced);
    });
}

#[test]
fn hotkey_swap_moves_gamma_deposits() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (owner_hotkey, new_hotkey) = (U256::from(OWNER_HOTKEY), U256::from(99));
        mint(netuid, OWNER_COLDKEY, OWNER_HOTKEY, TAO);
        assert_ok!(spend(netuid, OWNER_HOTKEY, GAMMA));
        mint(netuid, OWNER_COLDKEY, 99, TAO);
        mint(netuid, COLDKEY, HOTKEY, TAO);
        let total = deposit(netuid, OWNER_HOTKEY).balance + deposit(netuid, 99).balance;
        let spent = |hotkey| GammaSpent::<Test>::get((netuid, U256::from(SERVICE), hotkey));
        add_balance_to_coldkey_account(&U256::from(OWNER_COLDKEY), (10 * TAO).into());
        System::set_block_number(System::block_number() + 1_000);
        System::reset_events();
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(U256::from(OWNER_COLDKEY)),
            owner_hotkey,
            new_hotkey,
            None,
            false
        ));
        // Added to the coldkey's deposit at the new hotkey, as a move of the whole balance.
        assert_eq!(GammaDeposits::<Test>::get(netuid, owner_hotkey), None);
        assert_eq!(deposit(netuid, 99).balance, total);
        assert!(matches!(
            gamma_events()[..],
            [Event::GammaMoved { .. }, Event::GammaDepositClosed { .. }]
        ));
        assert_eq!(spent(owner_hotkey), GAMMA.into());
        assert_eq!(spent(new_hotkey), GammaBalance::ZERO);
        assert_gamma_invariants(netuid);

        // Another coldkey's deposit at the old hotkey stays; the coldkey's own deposit pauses
        // when the new hotkey holds another coldkey's deposit.
        let (coldkey, other) = (U256::from(COLDKEY), U256::from(OWNER_COLDKEY));
        assert_ok!(SubtensorModule::move_gamma(
            RuntimeOrigin::signed(other),
            new_hotkey,
            U256::from(98),
            netuid,
            GAMMA.into()
        ));
        assert_ok!(SubtensorModule::move_gamma(
            RuntimeOrigin::signed(coldkey),
            U256::from(HOTKEY),
            U256::from(97),
            netuid,
            GAMMA.into()
        ));
        assert_eq!(
            SubtensorModule::swap_hotkey_gamma_deposit(
                netuid,
                &U256::from(98),
                &U256::from(96),
                &coldkey
            ),
            Ok(false)
        );
        let held = deposit(netuid, 97);
        assert_eq!(
            SubtensorModule::swap_hotkey_gamma_deposit(
                netuid,
                &U256::from(97),
                &U256::from(98),
                &coldkey
            ),
            Ok(true)
        );
        assert_eq!(deposit(netuid, 98).coldkey, other);
        assert_eq!(deposit(netuid, 97).balance, held.balance);
        assert_eq!(
            SubtensorModule::gamma_cap(&deposit(netuid, 97)),
            Some(GammaBalance::ZERO)
        );
        assert_eq!(
            spend(netuid, 97, GAMMA),
            Err(Error::<Test>::GammaDepositDailySpendCapExceeded.into())
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn hotkey_swap_puts_gamma_under_no_looser_cap() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (coldkey, new_hotkey) = (U256::from(OWNER_COLDKEY), 99);
        let set_cap = |hotkey: u64, cap: u64| {
            SubtensorModule::set_gamma_deposit_daily_spend_cap(
                RuntimeOrigin::signed(coldkey),
                U256::from(hotkey),
                netuid,
                Some(cap.into()),
            )
        };
        let gamma = mint(netuid, OWNER_COLDKEY, OWNER_HOTKEY, TAO);
        assert_ok!(set_cap(OWNER_HOTKEY, GAMMA));
        mint(netuid, COLDKEY, HOTKEY, TAO);
        for hotkey in [98, 97] {
            mint(netuid, OWNER_COLDKEY, hotkey, TAO);
        }

        // A deposit another coldkey opened at the new hotkey, which has no cap, takes the cap
        // of the deposit moved into it.
        assert_ok!(transfer(
            netuid,
            COLDKEY,
            OWNER_COLDKEY,
            MIN_GAMMA_AMOUNT,
            Some(HOTKEY),
            Some(new_hotkey)
        ));
        add_balance_to_coldkey_account(&coldkey, (10 * TAO).into());
        System::set_block_number(System::block_number() + 1_000);
        System::reset_events();
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            U256::from(new_hotkey),
            None,
            false
        ));
        assert_eq!(
            GammaDeposits::<Test>::get(netuid, U256::from(OWNER_HOTKEY)),
            None
        );
        assert_eq!(
            deposit(netuid, new_hotkey),
            GammaDeposit {
                coldkey,
                balance: gamma.saturating_add(MIN_GAMMA_AMOUNT.into()),
                daily_spend_cap: Some(GammaDailySpendCap {
                    cap: GAMMA.into(),
                    bucket: (GAMMA.into(), System::block_number()),
                }),
            }
        );
        assert!(matches!(
            gamma_events()[..],
            [
                Event::GammaDepositDailySpendCapSet { .. },
                Event::GammaMoved { .. },
                Event::GammaDepositClosed { .. }
            ]
        ));
        assert_eq!(
            spend(netuid, new_hotkey, 2 * GAMMA),
            Err(Error::<Test>::GammaDepositDailySpendCapExceeded.into())
        );

        // So does one of the coldkey's with a looser cap; a tighter cap stays.
        let swap = |old: u64, new: u64| {
            SubtensorModule::swap_hotkey_gamma_deposit(
                netuid,
                &U256::from(old),
                &U256::from(new),
                &coldkey,
            )
        };
        let cap = |hotkey: u64| SubtensorModule::gamma_cap(&deposit(netuid, hotkey));
        assert_ok!(set_cap(98, 2 * GAMMA));
        assert_eq!(swap(new_hotkey, 98), Ok(true));
        assert_eq!(cap(98), Some(GAMMA.into()));
        assert_ok!(set_cap(97, MIN_GAMMA_AMOUNT));
        assert_eq!(swap(98, 97), Ok(true));
        assert_eq!(cap(97), Some(MIN_GAMMA_AMOUNT.into()));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn daily_spend_cap_is_zero_or_at_least_the_minimum() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = || RuntimeOrigin::signed(U256::from(COLDKEY));
        add_balance_to_coldkey_account(&U256::from(COLDKEY), (2 * TAO).into());
        assert_noop!(
            SubtensorModule::mint_gamma(
                coldkey(),
                U256::from(HOTKEY),
                netuid,
                TAO.into(),
                GammaBalance::ZERO,
                Some((MIN_GAMMA_AMOUNT - 1).into())
            ),
            Error::<Test>::AmountTooLow
        );
        mint(netuid, COLDKEY, HOTKEY, TAO);
        for cap in [1, MIN_GAMMA_AMOUNT - 1] {
            assert_noop!(
                SubtensorModule::set_gamma_deposit_daily_spend_cap(
                    coldkey(),
                    U256::from(HOTKEY),
                    netuid,
                    Some(cap.into())
                ),
                Error::<Test>::AmountTooLow
            );
        }
        for cap in [0, MIN_GAMMA_AMOUNT] {
            assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
                coldkey(),
                U256::from(HOTKEY),
                netuid,
                Some(cap.into())
            ));
        }
        System::set_block_number(System::block_number() + GAMMA_REFILL_BLOCKS);
        assert_ok!(spend(netuid, HOTKEY, MIN_GAMMA_AMOUNT));
    });
}

#[test]
fn exits_stay_open_with_minting_off() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = RuntimeOrigin::signed(U256::from(COLDKEY));
        mint(netuid, COLDKEY, HOTKEY, TAO);
        SubnetGammaEnabled::<Test>::insert(netuid, false);
        SubtokenEnabled::<Test>::insert(netuid, false);
        TaoUsdPrice::<Test>::kill();

        assert_ok!(SubtensorModule::move_gamma(
            coldkey.clone(),
            U256::from(HOTKEY),
            U256::from(HOTKEY + 1),
            netuid,
            GAMMA.into()
        ));
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            coldkey.clone(),
            U256::from(HOTKEY + 1),
            netuid,
            Some(GAMMA.into())
        ));
        assert_ok!(spend(netuid, HOTKEY + 1, GAMMA));
        assert_ok!(SubtensorModule::close_gamma_deposit(
            coldkey,
            U256::from(HOTKEY + 1),
            netuid
        ));
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, 3 * GAMMA));
        assert_ok!(transfer(netuid, COLDKEY, 66, GAMMA, None, None));
        assert_ok!(deposit_to(netuid, COLDKEY, HOTKEY, GAMMA));
        assert_ok!(SubtensorModule::allow_coldkey_swap_from(
            RuntimeOrigin::signed(U256::from(66)),
            Some(U256::from(COLDKEY)),
        ));
        assert_ok!(SubtensorModule::do_swap_coldkey(
            &U256::from(COLDKEY),
            &U256::from(66)
        ));
        assert_eq!(deposit(netuid, HOTKEY).coldkey, U256::from(66));
        assert_gamma_invariants(netuid);
    });
}

// =============================================================================
// Balances and transfers
// =============================================================================

#[test]
fn withdraw_gamma_moves_up_to_the_deposit_to_the_balance() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let minted = mint(netuid, COLDKEY, HOTKEY, TAO);
        let (coldkey, hotkey) = (U256::from(COLDKEY), U256::from(HOTKEY));

        System::reset_events();
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, GAMMA));
        assert_eq!(gamma_balance(netuid, COLDKEY), GAMMA.into());
        assert_eq!(deposit(netuid, HOTKEY).balance, minted - GAMMA.into());
        assert_eq!(
            gamma_events(),
            vec![Event::GammaWithdrawn {
                netuid,
                coldkey,
                hotkey,
                amount: GAMMA.into()
            }]
        );

        // At most what is there; emptying the deposit closes it.
        System::reset_events();
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, u64::MAX));
        assert_eq!(gamma_balance(netuid, COLDKEY), minted);
        assert_eq!(GammaDeposits::<Test>::get(netuid, hotkey), None);
        assert_eq!(
            gamma_events(),
            vec![
                Event::GammaWithdrawn {
                    netuid,
                    coldkey,
                    hotkey,
                    amount: minted - GAMMA.into()
                },
                Event::GammaDepositClosed {
                    netuid,
                    coldkey,
                    hotkey
                }
            ]
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn withdraw_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let minted = mint(netuid, COLDKEY, HOTKEY, TAO).to_u64();
        assert_noop!(
            withdraw(netuid, COLDKEY + 100, HOTKEY, GAMMA),
            Error::<Test>::NonAssociatedColdKey
        );
        for amount in [0, MIN_GAMMA_AMOUNT - 1, minted - MIN_GAMMA_AMOUNT + 1] {
            assert_noop!(
                withdraw(netuid, COLDKEY, HOTKEY, amount),
                Error::<Test>::AmountTooLow
            );
        }
        assert_noop!(
            withdraw(netuid, COLDKEY, HOTKEY + 1, GAMMA),
            Error::<Test>::GammaDepositDoesNotExist
        );
        assert_noop!(
            withdraw(NetUid::from(99), COLDKEY, HOTKEY, GAMMA),
            Error::<Test>::SubnetNotExists
        );
    });
}

#[test]
fn deposit_gamma_moves_up_to_the_balance_to_a_deposit() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        mint(netuid, COLDKEY, HOTKEY, TAO);
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, 3 * GAMMA));

        // Opens a deposit with no cap.
        System::reset_events();
        assert_ok!(deposit_to(netuid, COLDKEY, HOTKEY + 1, GAMMA));
        assert_eq!(deposit(netuid, HOTKEY + 1).balance, GAMMA.into());
        assert_eq!(deposit(netuid, HOTKEY + 1).daily_spend_cap, None);
        assert_eq!(gamma_balance(netuid, COLDKEY), (2 * GAMMA).into());
        assert_eq!(
            gamma_events(),
            vec![Event::GammaDeposited {
                netuid,
                coldkey: U256::from(COLDKEY),
                hotkey: U256::from(HOTKEY + 1),
                daily_spend_cap: None,
                amount: GAMMA.into()
            }]
        );

        // Tops up a deposit with at most the balance, and removes an emptied balance.
        assert_ok!(deposit_to(netuid, COLDKEY, HOTKEY + 1, u64::MAX));
        assert_eq!(deposit(netuid, HOTKEY + 1).balance, (3 * GAMMA).into());
        assert!(!GammaBalances::<Test>::contains_key(
            netuid,
            U256::from(COLDKEY)
        ));
        assert_ok!(spend(netuid, HOTKEY + 1, GAMMA));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn deposit_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        assert_noop!(
            deposit_to(netuid, COLDKEY, HOTKEY, GAMMA),
            Error::<Test>::AmountTooLow
        );
        assert_noop!(
            deposit_to(NetUid::from(99), COLDKEY, HOTKEY, GAMMA),
            Error::<Test>::SubnetNotExists
        );
        mint(netuid, COLDKEY, HOTKEY, TAO);
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, GAMMA));
        for amount in [0, MIN_GAMMA_AMOUNT - 1, GAMMA - MIN_GAMMA_AMOUNT + 1] {
            assert_noop!(
                deposit_to(netuid, COLDKEY, HOTKEY + 1, amount),
                Error::<Test>::AmountTooLow
            );
        }
    });
}

#[test]
fn a_deposit_names_a_new_deposits_terms_and_must_match_an_existing_ones() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        mint(netuid, COLDKEY, HOTKEY, TAO);
        assert_ok!(withdraw(netuid, COLDKEY, HOTKEY, 3 * GAMMA));
        let deposit_naming = |hotkey: u64, daily_spend_cap: Option<u64>| {
            SubtensorModule::deposit_gamma(
                RuntimeOrigin::signed(U256::from(COLDKEY)),
                U256::from(hotkey),
                netuid,
                (GAMMA / 2).into(),
                daily_spend_cap.map(GammaBalance::from),
            )
        };
        let cap = |hotkey: u64| deposit(netuid, hotkey).daily_spend_cap;

        // The deposit that opens it gives it the named cap, with a full bucket; top-ups naming
        // that cap or none keep it, and one naming another is refused.
        System::reset_events();
        assert_ok!(deposit_naming(HOTKEY + 1, Some(GAMMA)));
        let opened = Some(GammaDailySpendCap {
            cap: GAMMA.into(),
            bucket: (GAMMA.into(), System::block_number()),
        });
        assert_eq!(cap(HOTKEY + 1), opened);
        assert_eq!(
            gamma_events(),
            vec![Event::GammaDeposited {
                netuid,
                coldkey: U256::from(COLDKEY),
                hotkey: U256::from(HOTKEY + 1),
                daily_spend_cap: Some(GAMMA.into()),
                amount: (GAMMA / 2).into()
            }]
        );
        assert_ok!(deposit_naming(HOTKEY + 1, Some(GAMMA)));
        assert_ok!(deposit_naming(HOTKEY + 1, None));
        assert_noop!(
            deposit_naming(HOTKEY + 1, Some(2 * GAMMA)),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        assert_eq!(cap(HOTKEY + 1), opened);

        // A deposit opened without a cap refuses a deposit naming one.
        assert_noop!(
            deposit_naming(HOTKEY, Some(GAMMA)),
            Error::<Test>::GammaDepositDailySpendCapMismatch
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn transfer_gamma_sends_between_balances_and_deposits() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob) = (COLDKEY, COLDKEY + 100);
        let minted = mint(netuid, alice, HOTKEY, TAO);
        mint(netuid, bob, HOTKEY + 100, TAO);
        let bob_deposit = deposit(netuid, HOTKEY + 100).balance;

        // From a deposit to a balance.
        System::reset_events();
        assert_ok!(transfer(netuid, alice, bob, 2 * GAMMA, Some(HOTKEY), None));
        assert_eq!(deposit(netuid, HOTKEY).balance, minted - (2 * GAMMA).into());
        assert_eq!(gamma_balance(netuid, bob), (2 * GAMMA).into());
        assert_eq!(
            gamma_events(),
            vec![Event::GammaTransferred {
                netuid,
                origin_coldkey: U256::from(alice),
                destination_coldkey: U256::from(bob),
                origin_hotkey: Some(U256::from(HOTKEY)),
                destination_hotkey: None,
                amount: (2 * GAMMA).into()
            }]
        );

        // From a balance to a balance, and to a deposit the receiver holds, which keeps its cap.
        assert_ok!(transfer(netuid, bob, alice, GAMMA, None, None));
        assert_eq!(gamma_balance(netuid, alice), GAMMA.into());
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            RuntimeOrigin::signed(U256::from(alice)),
            U256::from(HOTKEY),
            netuid,
            Some(GammaBalance::ZERO)
        ));
        assert_ok!(transfer(netuid, bob, alice, GAMMA, None, Some(HOTKEY)));
        assert_eq!(deposit(netuid, HOTKEY).balance, minted - GAMMA.into());
        assert_eq!(
            SubtensorModule::gamma_cap(&deposit(netuid, HOTKEY)),
            Some(GammaBalance::ZERO)
        );
        assert!(!GammaBalances::<Test>::contains_key(
            netuid,
            U256::from(bob)
        ));

        // From a deposit to a deposit; emptying the source closes it.
        System::reset_events();
        let rest = deposit(netuid, HOTKEY).balance;
        assert_ok!(transfer(
            netuid,
            alice,
            bob,
            rest.to_u64(),
            Some(HOTKEY),
            Some(HOTKEY + 100)
        ));
        assert_eq!(GammaDeposits::<Test>::get(netuid, U256::from(HOTKEY)), None);
        assert_eq!(deposit(netuid, HOTKEY + 100).balance, bob_deposit + rest);
        assert!(matches!(
            gamma_events()[..],
            [
                Event::GammaTransferred { .. },
                Event::GammaDepositClosed { .. }
            ]
        ));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn transfer_gamma_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob) = (COLDKEY, COLDKEY + 100);
        let minted = mint(netuid, alice, HOTKEY, TAO).to_u64();
        mint(netuid, bob, HOTKEY + 100, TAO);
        assert_ok!(withdraw(netuid, alice, HOTKEY, GAMMA));

        assert_noop!(
            transfer(netuid, alice, bob, GAMMA + 1, None, None),
            Error::<Test>::InsufficientGammaBalance
        );
        assert_noop!(
            transfer(netuid, alice, bob, minted, Some(HOTKEY), None),
            Error::<Test>::InsufficientGammaBalance
        );
        for amount in [0, MIN_GAMMA_AMOUNT - 1, GAMMA - MIN_GAMMA_AMOUNT + 1] {
            assert_noop!(
                transfer(netuid, alice, bob, amount, None, None),
                Error::<Test>::AmountTooLow
            );
        }
        // The source deposit must be the signer's.
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, Some(HOTKEY + 100), None),
            Error::<Test>::NonAssociatedColdKey
        );
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, Some(HOTKEY + 1), None),
            Error::<Test>::GammaDepositDoesNotExist
        );
        // The destination deposit must be the destination's, and only a hotkey's owner opens one
        // there.
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, None, Some(HOTKEY)),
            Error::<Test>::NonAssociatedColdKey
        );
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, None, Some(HOTKEY + 1)),
            Error::<Test>::NonAssociatedColdKey
        );
        // Also when it is the source and the transfer empties it.
        assert_ok!(deposit_to(netuid, alice, 5_000, GAMMA));
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, Some(5_000), Some(5_000)),
            Error::<Test>::NonAssociatedColdKey
        );
        // To the signer's own coldkey.
        assert_noop!(
            transfer(netuid, alice, alice, GAMMA, None, None),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            transfer(netuid, alice, alice, GAMMA, Some(HOTKEY), Some(HOTKEY + 1)),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            transfer(NetUid::from(99), alice, bob, GAMMA, None, None),
            Error::<Test>::SubnetNotExists
        );
        // A transfer credits at least the minimum, even when it empties its source.
        GammaBalances::<Test>::insert(netuid, U256::from(bob), GammaBalance::from(1u64));
        assert_noop!(
            transfer(netuid, bob, alice, 1, None, None),
            Error::<Test>::AmountTooLow
        );
    });
}

#[test]
fn transfer_gamma_opens_the_destination_deposit() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob) = (COLDKEY, COLDKEY + 100);
        mint(netuid, alice, HOTKEY, TAO);
        assert_ok!(withdraw(netuid, alice, HOTKEY, GAMMA));

        // With no daily spend cap.
        System::reset_events();
        assert_ok!(transfer(
            netuid,
            alice,
            bob,
            GAMMA,
            None,
            Some(HOTKEY + 101)
        ));
        let opened = deposit(netuid, HOTKEY + 101);
        assert_eq!(opened.coldkey, U256::from(bob));
        assert_eq!(opened.balance, GAMMA.into());
        assert_eq!(SubtensorModule::gamma_cap(&opened), None);
        assert_eq!(
            gamma_events(),
            vec![Event::GammaTransferred {
                netuid,
                origin_coldkey: U256::from(alice),
                destination_coldkey: U256::from(bob),
                origin_hotkey: None,
                destination_hotkey: Some(U256::from(HOTKEY + 101)),
                amount: GAMMA.into()
            }]
        );
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn transfer_gamma_opens_at_most_half_of_a_coldkeys_deposits_for_it() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob) = (COLDKEY, COLDKEY + 100);
        mint(netuid, alice, HOTKEY, 10 * TAO);
        mint(netuid, bob, HOTKEY + 100, TAO);
        let third_party = MAX_THIRD_PARTY_GAMMA_DEPOSITS as u64;
        assert_ok!(withdraw(netuid, alice, HOTKEY, (third_party + 2) * GAMMA));
        for hotkey in HOTKEY + 101..HOTKEY + 100 + third_party {
            assert_ok!(transfer(netuid, alice, bob, GAMMA, None, Some(hotkey)));
        }
        let listed = || ColdkeyGammaHotkeys::<Test>::get(netuid, U256::from(bob)).len();
        assert_eq!(listed(), MAX_THIRD_PARTY_GAMMA_DEPOSITS as usize);

        // Another coldkey opens no more, but still tops up what is open.
        let next = HOTKEY + 100 + third_party;
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, None, Some(next)),
            Error::<Test>::TooManyGammaDeposits
        );
        assert_ok!(transfer(
            netuid,
            alice,
            bob,
            GAMMA,
            None,
            Some(HOTKEY + 101)
        ));

        // The coldkey itself still opens its own, and others again once it closes some.
        assert_ok!(withdraw(netuid, bob, HOTKEY + 100, GAMMA));
        assert_ok!(deposit_to(netuid, bob, next, GAMMA));
        assert_eq!(listed(), MAX_THIRD_PARTY_GAMMA_DEPOSITS as usize + 1);
        for hotkey in [HOTKEY + 102, HOTKEY + 103] {
            assert_ok!(withdraw(netuid, bob, hotkey, GAMMA));
        }
        assert_ok!(transfer(netuid, alice, bob, GAMMA, None, Some(next + 1)));
        assert_gamma_invariants(netuid);
    });
}

#[test]
fn transfer_gamma_opens_no_deposit_for_a_coldkey_in_a_swap() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob, carol) = (COLDKEY, COLDKEY + 100, COLDKEY + 200);
        mint(netuid, alice, HOTKEY, TAO);
        mint(netuid, bob, HOTKEY + 100, TAO);
        assert_ok!(withdraw(netuid, alice, HOTKEY, 2 * GAMMA));
        add_balance_to_coldkey_account(&U256::from(bob), ExistentialDeposit::get());
        assert_ok!(SubtensorModule::seed_coldkey_swap_v2_announcement(
            &U256::from(bob),
            &U256::from(carol),
        ));

        // Neither the announcer nor its revealed destination gets a new deposit.
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, None, Some(HOTKEY + 101)),
            Error::<Test>::ColdkeySwapAnnounced
        );
        assert_noop!(
            transfer(netuid, alice, carol, GAMMA, None, Some(HOTKEY + 201)),
            Error::<Test>::ColdkeySwapDestinationReserved
        );
        // What is already open, and a balance, still receive.
        assert_ok!(transfer(
            netuid,
            alice,
            bob,
            GAMMA,
            None,
            Some(HOTKEY + 100)
        ));
        assert_ok!(transfer(netuid, alice, bob, GAMMA, None, None));

        ColdkeySwapDisputes::<Test>::insert(U256::from(bob), System::block_number());
        assert_noop!(
            transfer(netuid, alice, bob, GAMMA, None, Some(HOTKEY + 101)),
            Error::<Test>::ColdkeySwapDisputed
        );
    });
}

// Other coldkeys open at most `MAX_THIRD_PARTY_GAMMA_DEPOSITS` deposits for a coldkey, counted
// across subnets, and a coldkey holding that many swaps, even when its swap is announced by a
// hash that reserves no destination.
#[test]
fn a_coldkey_holding_the_most_deposits_others_can_open_still_swaps() {
    new_test_ext(1).execute_with(|| {
        let (alice, bob, carol) = (COLDKEY, COLDKEY + 100, COLDKEY + 200);
        let [first, second, third] = [0u64, 1, 2].map(|index| {
            let netuid =
                add_dynamic_network(&U256::from(50_000 + index), &U256::from(60_000 + index));
            enable_gamma(netuid, 1_000 * TAO, 1_000 * TAO);
            mint(netuid, alice, HOTKEY + 1_000 + index, TAO);
            assert_ok!(withdraw(netuid, alice, HOTKEY + 1_000 + index, 4 * GAMMA));
            netuid
        });
        let half = u64::from(MAX_THIRD_PARTY_GAMMA_DEPOSITS) / 2;
        for hotkey in 0..half {
            assert_ok!(transfer(
                first,
                alice,
                bob,
                GAMMA / 10,
                None,
                Some(200_000 + hotkey)
            ));
            assert_ok!(transfer(
                second,
                alice,
                bob,
                GAMMA / 10,
                None,
                Some(201_000 + hotkey)
            ));
        }
        assert_noop!(
            transfer(third, alice, bob, GAMMA / 10, None, Some(300_000)),
            Error::<Test>::TooManyGammaDeposits
        );

        let (bob, carol) = (U256::from(bob), U256::from(carol));
        add_balance_to_coldkey_account(&bob, ExistentialDeposit::get());
        use sp_runtime::traits::Hash as _;
        let hash = <Test as frame_system::Config>::Hashing::hash_of(&carol);
        ColdkeySwapAnnouncements::<Test>::insert(
            bob,
            (
                System::block_number() + crate::ColdkeySwapAnnouncementDelay::<Test>::get(),
                hash,
            ),
        );
        let (when, _) = ColdkeySwapAnnouncements::<Test>::get(bob).unwrap();
        System::set_block_number(when);
        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(bob),
            carol
        ));
        assert_eq!(
            SubtensorModule::coldkey_gamma_deposit_count(&carol),
            MAX_THIRD_PARTY_GAMMA_DEPOSITS
        );
    });
}

/// What `bob`'s swap to its reserved destination `carol` takes along: its auto-stake route,
/// flags and lineage, and whether its lock stays perpetual. With `gamma_sent`, another coldkey
/// sends `carol` gamma during the delay.
fn reserved_swap_outcome(gamma_sent: bool) -> (bool, bool, bool, Option<bool>) {
    let mut outcome = (false, false, false, None);
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (alice, bob, carol) = (COLDKEY, COLDKEY + 100, COLDKEY + 200);
        mint(netuid, alice, HOTKEY, TAO);
        assert_ok!(withdraw(netuid, alice, HOTKEY, 2 * GAMMA));
        let (bob, carol) = (U256::from(bob), U256::from(carol));
        let auto_stake_hotkey = U256::from(9_999);
        AutoStakeDestination::<Test>::insert(bob, netuid, auto_stake_hotkey);
        AutoStakeDestinationColdkeys::<Test>::insert(auto_stake_hotkey, netuid, vec![bob]);
        AccountFlags::<Test>::insert(bob, ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH);
        let lock_hotkey = U256::from(OWNER_HOTKEY);
        let lock = crate::staking::lock::LockState {
            locked_mass: 1_000_000_000u64.into(),
            conviction: U64F64::from_num(1_000_000_000u64),
            last_update: SubtensorModule::get_current_block_as_u64(),
        };
        Lock::<Test>::insert((bob, netuid, lock_hotkey), lock.clone());
        HotkeyLock::<Test>::insert(netuid, lock_hotkey, lock);
        DecayingLock::<Test>::insert(bob, netuid, false);
        add_balance_to_coldkey_account(&bob, ExistentialDeposit::get());
        assert_ok!(SubtensorModule::seed_coldkey_swap_v2_announcement(
            &bob, &carol
        ));
        if gamma_sent {
            assert_ok!(transfer(
                netuid,
                alice,
                COLDKEY + 200,
                GAMMA / 10,
                None,
                None
            ));
        }
        let (when, _) = ColdkeySwapAnnouncements::<Test>::get(bob).unwrap();
        System::set_block_number(when);
        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(bob),
            carol
        ));
        outcome = (
            AutoStakeDestination::<Test>::get(carol, netuid).is_some(),
            AccountFlags::<Test>::contains_key(carol),
            SubtensorModule::same_coldkey_lineage(&bob, &carol),
            DecayingLock::<Test>::get(carol, netuid),
        );
    });
    outcome
}

// A gamma balance is funds, like TAO: sending one to a reserved destination changes nothing
// about the swap.
#[test]
fn gamma_sent_to_a_reserved_destination_leaves_the_swap_unchanged() {
    assert_eq!(
        reserved_swap_outcome(false),
        (true, true, true, Some(false))
    );
    assert_eq!(reserved_swap_outcome(true), reserved_swap_outcome(false));
}

// =============================================================================
// Runtime API
// =============================================================================

#[test]
fn gamma_runtime_api_reads_deposits() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let other = add_dynamic_network(&U256::from(10), &U256::from(11));
        enable_gamma(other, 1_000 * TAO, 1_000 * TAO);
        let coldkey = U256::from(COLDKEY);
        mint(netuid, COLDKEY, HOTKEY, TAO);
        mint(other, COLDKEY, HOTKEY + 1, TAO);
        mint(other, COLDKEY + 100, HOTKEY + 100, TAO);
        assert_ok!(SubtensorModule::set_gamma_deposit_daily_spend_cap(
            RuntimeOrigin::signed(coldkey),
            U256::from(HOTKEY),
            netuid,
            Some(GAMMA.into()),
        ));

        let info = SubtensorModule::get_gamma_deposit(netuid, U256::from(HOTKEY)).unwrap();
        assert_eq!(info.netuid, netuid);
        assert_eq!(info.hotkey, U256::from(HOTKEY));
        assert_eq!(info.deposit, deposit(netuid, HOTKEY));
        assert_eq!(info.spendable, GAMMA.into());
        assert_eq!(
            SubtensorModule::get_gamma_deposit(netuid, U256::from(HOTKEY + 1)),
            None
        );

        let all = SubtensorModule::get_gamma_deposits_for_coldkey(&coldkey);
        assert_eq!(
            all.iter()
                .map(|info| (info.netuid, info.hotkey))
                .collect::<Vec<_>>(),
            vec![
                (netuid, U256::from(HOTKEY)),
                (other, U256::from(HOTKEY + 1))
            ]
        );
        assert!(SubtensorModule::get_gamma_deposits_for_coldkey(&U256::from(5)).is_empty());

        assert!(SubtensorModule::get_gamma_balances(&coldkey).is_empty());
        assert_ok!(withdraw(other, COLDKEY, HOTKEY + 1, GAMMA));
        assert_eq!(
            SubtensorModule::get_gamma_balances(&coldkey),
            vec![(other, GAMMA.into())]
        );
    });
}

#[test]
fn sim_mint_gamma_equals_mint_gamma() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(COLDKEY);
        add_balance_to_coldkey_account(&coldkey, (12 * TAO).into());

        let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
        let simulated = SubtensorModule::sim_mint_gamma(netuid, (10 * TAO).into()).unwrap();
        assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), root);
        assert_ok!(SubtensorModule::mint_gamma(
            RuntimeOrigin::signed(coldkey),
            U256::from(HOTKEY),
            netuid,
            (10 * TAO).into(),
            GammaBalance::ZERO,
            None,
        ));
        let (alpha, value, gamma) = simulated;
        System::assert_has_event(
            Event::GammaMinted {
                netuid,
                coldkey,
                hotkey: U256::from(HOTKEY),
                daily_spend_cap: None,
                tao: (10 * TAO).into(),
                alpha,
                value,
                gamma,
            }
            .into(),
        );

        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            netuid,
            TAO.into()
        ));
        let stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &U256::from(OWNER_HOTKEY),
            &coldkey,
            netuid,
        );
        let simulated = SubtensorModule::sim_mint_gamma_with_stake(netuid, stake).unwrap();
        assert_ok!(SubtensorModule::mint_gamma_with_stake(
            RuntimeOrigin::signed(coldkey),
            U256::from(OWNER_HOTKEY),
            U256::from(HOTKEY),
            netuid,
            stake,
            GammaBalance::ZERO,
            None,
        ));
        let (alpha, value, gamma) = simulated;
        System::assert_has_event(
            Event::GammaMinted {
                netuid,
                coldkey,
                hotkey: U256::from(HOTKEY),
                daily_spend_cap: None,
                tao: TaoBalance::ZERO,
                alpha,
                value,
                gamma,
            }
            .into(),
        );

        SubnetGammaEnabled::<Test>::insert(netuid, false);
        let disabled = Err(Error::<Test>::GammaDisabled.into());
        assert_eq!(
            SubtensorModule::sim_mint_gamma(netuid, TAO.into()),
            disabled
        );
        assert_eq!(
            SubtensorModule::sim_mint_gamma_with_stake(netuid, stake),
            disabled
        );
    });
}

// ---------------------------------------------------------------------------
// Gamma emission
// ---------------------------------------------------------------------------

const SOURCE_OWNER_HOTKEY: u64 = 20;
const SOURCE_OWNER_COLDKEY: u64 = 21;

/// A gamma subnet whitelisted for gamma emission and a source subnet, both with pools whose
/// fast moving price is at spot. Returns `(source, target)`.
fn gamma_emission_subnets() -> (NetUid, NetUid) {
    let target = gamma_subnet();
    let source = add_dynamic_network(
        &U256::from(SOURCE_OWNER_HOTKEY),
        &U256::from(SOURCE_OWNER_COLDKEY),
    );
    setup_reserves(source, (1_000 * TAO).into(), (1_000 * TAO).into());
    for netuid in [source, target] {
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
        SubnetFastMovingPrice::<Test>::insert(netuid, spot);
    }
    SubnetGammaEmissionWhitelisted::<Test>::insert(target, true);
    (source, target)
}

/// Owner 18%, validator 31%, `share` to `target` and the rest to miners.
fn split_with_gamma(target: NetUid, share: u64) -> Vec<(EmissionSlot, u64)> {
    let owner = emission_fraction(18, 100);
    let validator = emission_fraction(31, 100);
    vec![
        (EmissionSlot::Owner, owner),
        (EmissionSlot::Validator, validator),
        (
            EmissionSlot::Miner,
            EMISSION_WEIGHT_ONE - owner - validator - share,
        ),
        (EmissionSlot::Gamma { netuid: target }, share),
    ]
}

fn set_split(netuid: NetUid, split: Vec<(EmissionSlot, u64)>) -> DispatchResult {
    SubtensorModule::do_set_subnet_emission_weights_v2(netuid, EmissionSplit::truncate_from(split))
}

fn gamma_emission_minted() -> Option<(AlphaBalance, GammaBalance)> {
    System::events()
        .into_iter()
        .find_map(|record| match record.event {
            RuntimeEvent::SubtensorModule(Event::GammaEmissionMinted {
                alpha_sold, gamma, ..
            }) => Some((alpha_sold, gamma)),
            _ => None,
        })
}

#[test]
fn emission_split_v2_sets_gamma_shares_and_refuses_bad_splits() {
    new_test_ext(1).execute_with(|| {
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights_info_v2(NetUid::from(42)),
            None
        );
        let (source, target) = gamma_emission_subnets();
        assert!(
            SubtensorModule::get_subnet_emission_weights_info_v2(source)
                .unwrap()
                .gamma_shares
                .is_empty()
        );
        let share = MAX_GAMMA_EMISSION;
        assert_ok!(set_split(source, split_with_gamma(target, share)));
        assert_eq!(
            SubnetGammaEmission::<Test>::get(source).into_inner(),
            vec![(target, share)]
        );
        let info = SubtensorModule::get_subnet_emission_weights_info(source).unwrap();
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights_info_v2(source),
            Some(SubnetEmissionWeightsInfoV2 {
                netuid: info.netuid,
                weights: info.weights,
                burn: info.burn,
                recycle: info.recycle,
                owner: info.owner,
                validator: info.validator,
                miner: info.miner,
                root_baseline_share: info.root_baseline_share,
                root_share: info.root_share,
                created_via_lease: info.created_via_lease,
                gamma_shares: vec![(target.into(), share.into())],
            })
        );
        let miner = SubtensorModule::get_subnet_miner_emission_cut(source);
        assert_eq!(
            miner,
            EMISSION_WEIGHT_ONE - emission_fraction(18, 100) - emission_fraction(31, 100) - share
        );

        let mut reversed = split_with_gamma(target, share);
        reversed.reverse();
        assert_noop!(
            set_split(source, reversed),
            Error::<Test>::EmissionSlotsNotAscending
        );
        assert_noop!(
            set_split(source, split_with_gamma(target, share + 1)),
            Error::<Test>::GammaEmissionAboveMaximum
        );
        let other = add_dynamic_network(&U256::from(30), &U256::from(31));
        assert_noop!(
            set_split(source, split_with_gamma(other, share)),
            Error::<Test>::GammaEmissionTargetNotWhitelisted
        );
        SubnetGammaEmissionWhitelisted::<Test>::insert(other, true);
        assert_noop!(
            set_split(source, split_with_gamma(other, share)),
            Error::<Test>::GammaDisabled
        );
        SubnetGammaEmissionWhitelisted::<Test>::insert(source, true);
        SubnetGammaEnabled::<Test>::insert(source, true);
        assert_noop!(
            set_split(source, split_with_gamma(source, share)),
            Error::<Test>::InvalidValue
        );
        // The miner slot may fall below the former 33% floor when a gamma share
        // (or burn) takes the room; that is allowed.
        let tenth = emission_fraction(10, 100);
        let low_miner = split_with_gamma(target, share)
            .into_iter()
            .map(|(slot, value)| match slot {
                EmissionSlot::Validator => (slot, value + tenth),
                EmissionSlot::Miner => (slot, value - tenth),
                _ => (slot, value),
            })
            .collect();
        assert_ok!(set_split(source, low_miner));
        // A split has at most `MAX_GAMMA_SHARES` gamma shares.
        let mut too_many = vec![
            (EmissionSlot::Owner, emission_fraction(18, 100)),
            (EmissionSlot::Validator, emission_fraction(31, 100)),
            (
                EmissionSlot::Miner,
                EMISSION_WEIGHT_ONE
                    - emission_fraction(18, 100)
                    - emission_fraction(31, 100)
                    - (MAX_GAMMA_SHARES as u64 + 1),
            ),
        ];
        for index in 0..=MAX_GAMMA_SHARES {
            let netuid = NetUid::from(100 + index as u16);
            SubnetGammaEmissionWhitelisted::<Test>::insert(netuid, true);
            SubnetGammaEnabled::<Test>::insert(netuid, true);
            too_many.push((EmissionSlot::Gamma { netuid }, 1));
        }
        assert_noop!(
            set_split(source, too_many),
            Error::<Test>::TooManyGammaShares
        );
        // A subnet under a lease has no owner key to receive the gamma.
        SubnetUidToLeaseId::<Test>::insert(source, 0);
        assert_noop!(
            set_split(source, split_with_gamma(target, share)),
            Error::<Test>::GammaEmissionNotSettableOnLeasedSubnet
        );
        SubnetUidToLeaseId::<Test>::remove(source);
        // The fixed-slot setter counts the gamma shares in its sum.
        assert_noop!(
            SubtensorModule::do_set_subnet_emission_weights(
                source,
                vec![EmissionIndex::Miner as u16],
                vec![miner + share]
            ),
            Error::<Test>::EmissionWeightsDoNotSumToOne
        );

        // A gamma share of zero is no share.
        assert_ok!(set_split(source, split_with_gamma(target, 0)));
        assert!(SubnetGammaEmission::<Test>::get(source).is_empty());
    });
}

#[test]
fn gamma_emission_accrues_each_block_and_mints_at_the_epoch() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_subnets();
        assert_ok!(set_split(
            source,
            split_with_gamma(target, MAX_GAMMA_EMISSION)
        ));

        let credit = SubtensorModule::mint_tao(12_345_678.into());
        SubtensorModule::emit_to_subnets(
            &[source],
            &BTreeMap::from([(source, U96F32::from_num(12_345_678))]),
            credit,
            true,
        );
        let alpha_out = SubnetAlphaOutEmission::<Test>::get(source).to_u64();
        let pending = PendingGammaEmission::<Test>::get(source).to_u64();
        assert!(alpha_out > 0);
        assert!(pending.abs_diff(alpha_out / 10) <= 2);

        PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(TAO));
        System::reset_events();
        SubtensorModule::mint_gamma_emission(source);

        let (alpha_sold, gamma) = gamma_emission_minted().unwrap();
        assert_eq!(alpha_sold, AlphaBalance::from(TAO));
        assert!(PendingGammaEmission::<Test>::get(source).is_zero());
        assert!(UnconvertedGammaEmission::<Test>::get(source, target).is_zero());
        let deposit = deposit(target, SOURCE_OWNER_HOTKEY);
        assert_eq!(deposit.coldkey, U256::from(SOURCE_OWNER_COLDKEY));
        assert_eq!(deposit.balance, gamma);
        assert_eq!(SubtensorModule::gamma_cap(&deposit), None);
        // About one alpha at a price of one TAO and 400 dollars per TAO, less slippage and fees.
        assert!(gamma.to_u64() > 390 * GAMMA && gamma.to_u64() < 400 * GAMMA);
        assert_gamma_invariants(target);
    });
}

/// A source that gives `target` the largest gamma share, with both fast moving prices at spot.
fn gamma_emission_source() -> (NetUid, NetUid) {
    let (source, target) = gamma_emission_subnets();
    assert_ok!(set_split(
        source,
        split_with_gamma(target, MAX_GAMMA_EMISSION)
    ));
    (source, target)
}

/// Converts `alpha` of pending gamma emission of `source` and returns the gamma it minted.
fn convert_gamma_emission(source: NetUid, alpha: u64) -> GammaBalance {
    for netuid in [source, gamma_emission_target(source)] {
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
        SubnetFastMovingPrice::<Test>::insert(netuid, spot);
    }
    PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(alpha));
    System::reset_events();
    SubtensorModule::mint_gamma_emission(source);
    let (alpha_sold, gamma) = gamma_emission_minted().unwrap();
    assert_eq!(alpha_sold, AlphaBalance::from(alpha));
    gamma
}

/// The one target of the gamma shares of `source`.
fn gamma_emission_target(source: NetUid) -> NetUid {
    let shares = SubnetGammaEmission::<Test>::get(source);
    let &[(target, _)] = shares.as_slice() else {
        panic!("one gamma share");
    };
    target
}

/// What the hotkey of the source owner can spend on `target` now.
fn owner_spendable(target: NetUid) -> u64 {
    SubtensorModule::get_gamma_deposit(target, U256::from(SOURCE_OWNER_HOTKEY))
        .unwrap()
        .spendable
        .to_u64()
}

fn set_owner_cap(target: NetUid, cap: Option<u64>) -> DispatchResult {
    SubtensorModule::set_gamma_deposit_daily_spend_cap(
        RuntimeOrigin::signed(U256::from(SOURCE_OWNER_COLDKEY)),
        U256::from(SOURCE_OWNER_HOTKEY),
        target,
        cap.map(GammaBalance::from),
    )
}

#[test]
fn gamma_emission_opens_a_deposit_that_its_hotkey_spends_at_once() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_source();
        let hotkey = U256::from(SOURCE_OWNER_HOTKEY);
        assert!(GammaDeposits::<Test>::get(target, hotkey).is_none());

        let gamma = convert_gamma_emission(source, TAO);

        // The new deposit has no daily spend cap, and the mint reports none.
        assert_eq!(
            deposit(target, SOURCE_OWNER_HOTKEY),
            GammaDeposit {
                coldkey: U256::from(SOURCE_OWNER_COLDKEY),
                balance: gamma,
                daily_spend_cap: None,
            }
        );
        assert!(gamma_events().is_empty());
        assert_eq!(owner_spendable(target), gamma.to_u64());

        // The owner hotkey spends in the same block, without a call from the owner coldkey:
        // a part first, and then all of the rest.
        assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, GAMMA));
        assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, gamma.to_u64() - GAMMA));
        assert_eq!(
            deposit(target, SOURCE_OWNER_HOTKEY).balance,
            GammaBalance::ZERO
        );
        assert_eq!(
            GammaSpent::<Test>::get((target, U256::from(SERVICE), hotkey)),
            gamma
        );
        assert_gamma_invariants(target);
    });
}

#[test]
fn gamma_emission_keeps_the_cap_of_an_existing_deposit() {
    // The cap that the owner coldkey set before the mint: a pause, a cap and no cap.
    for cap in [Some(0), Some(5 * GAMMA), None] {
        new_test_ext(1).execute_with(|| {
            let (source, target) = gamma_emission_source();
            // The owner's deposit at the owner hotkey exists before the mint. A capped
            // deposit has spent a part of what its cap allows.
            mint(target, SOURCE_OWNER_COLDKEY, SOURCE_OWNER_HOTKEY, TAO);
            assert_ok!(set_owner_cap(target, cap));
            if cap.is_some_and(|cap| cap > 0) {
                assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, 2 * GAMMA));
            }
            let before = deposit(target, SOURCE_OWNER_HOTKEY);
            let spendable = owner_spendable(target);

            let gamma = convert_gamma_emission(source, TAO);

            // The mint adds to the balance. The cap and what it allows now stay as they were.
            let after = deposit(target, SOURCE_OWNER_HOTKEY);
            assert_eq!(after.coldkey, before.coldkey);
            assert_eq!(after.balance, before.balance + gamma);
            assert_eq!(after.daily_spend_cap, before.daily_spend_cap);
            assert!(gamma_events().is_empty());
            match cap {
                // A paused deposit stays paused.
                Some(0) => {
                    assert_eq!(owner_spendable(target), 0);
                    assert_noop!(
                        spend(target, SOURCE_OWNER_HOTKEY, GAMMA),
                        Error::<Test>::GammaDepositDailySpendCapExceeded
                    );
                }
                // A capped deposit allows what was left of its cap, and no more.
                Some(cap) => {
                    assert_eq!(spendable, cap - 2 * GAMMA);
                    assert_eq!(owner_spendable(target), spendable);
                    assert_noop!(
                        spend(target, SOURCE_OWNER_HOTKEY, spendable + 1),
                        Error::<Test>::GammaDepositDailySpendCapExceeded
                    );
                    assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, spendable));
                }
                // An uncapped deposit spends its whole balance.
                None => {
                    assert_eq!(owner_spendable(target), after.balance.to_u64());
                    assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, after.balance.to_u64()));
                }
            }
            assert_gamma_invariants(target);
        });
    }
}

#[test]
fn the_owner_coldkey_caps_or_pauses_an_emission_deposit_later() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_source();
        let (coldkey, hotkey) = (
            U256::from(SOURCE_OWNER_COLDKEY),
            U256::from(SOURCE_OWNER_HOTKEY),
        );
        let gamma = convert_gamma_emission(source, TAO).to_u64();
        assert_eq!(owner_spendable(target), gamma);

        // The hotkey that spends the deposit cannot set its cap.
        assert_noop!(
            SubtensorModule::set_gamma_deposit_daily_spend_cap(
                RuntimeOrigin::signed(hotkey),
                hotkey,
                target,
                Some((2 * GAMMA).into()),
            ),
            Error::<Test>::NonAssociatedColdKey
        );

        // A cap that the owner coldkey sets later limits the hotkey from then on.
        assert_ok!(set_owner_cap(target, Some(2 * GAMMA)));
        System::assert_last_event(
            Event::GammaDepositDailySpendCapSet {
                netuid: target,
                coldkey,
                hotkey,
                daily_spend_cap: Some((2 * GAMMA).into()),
            }
            .into(),
        );
        assert_eq!(owner_spendable(target), 2 * GAMMA);
        assert_noop!(
            spend(target, SOURCE_OWNER_HOTKEY, 2 * GAMMA + 1),
            Error::<Test>::GammaDepositDailySpendCapExceeded
        );
        assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, 2 * GAMMA));

        // A cap of zero pauses the deposit, and the next mint keeps the pause.
        assert_ok!(set_owner_cap(target, Some(0)));
        let balance = gamma - 2 * GAMMA + convert_gamma_emission(source, TAO).to_u64();
        let paused = deposit(target, SOURCE_OWNER_HOTKEY);
        assert_eq!(paused.balance.to_u64(), balance);
        assert_eq!(
            SubtensorModule::gamma_cap(&paused),
            Some(GammaBalance::ZERO)
        );
        assert_eq!(owner_spendable(target), 0);
        assert_noop!(
            spend(target, SOURCE_OWNER_HOTKEY, GAMMA),
            Error::<Test>::GammaDepositDailySpendCapExceeded
        );

        // Without a cap again, the hotkey spends the whole balance.
        assert_ok!(set_owner_cap(target, None));
        assert_eq!(owner_spendable(target), balance);
        assert_ok!(spend(target, SOURCE_OWNER_HOTKEY, balance));
        assert_gamma_invariants(target);
    });
}

#[test]
fn gamma_emission_is_allotted_by_share_size() {
    new_test_ext(1).execute_with(|| {
        let (source, target, other) = (NetUid::from(1), NetUid::from(2), NetUid::from(3));
        PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(10));
        SubtensorModule::allot_gamma_emission(source, &[(target, 1), (other, 2)]);
        assert_eq!(
            UnconvertedGammaEmission::<Test>::get(source, target),
            AlphaBalance::from(3)
        );
        assert_eq!(
            UnconvertedGammaEmission::<Test>::get(source, other),
            AlphaBalance::from(6)
        );
        // The rounding remainder stays pending.
        assert_eq!(
            PendingGammaEmission::<Test>::get(source),
            AlphaBalance::from(1)
        );
    });
}

#[test]
fn gamma_emission_waits_while_a_price_is_past_its_bound_or_stale() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_subnets();
        assert_ok!(set_split(
            source,
            split_with_gamma(target, MAX_GAMMA_EMISSION)
        ));
        PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(TAO));
        let waits = || {
            SubtensorModule::mint_gamma_emission(source);
            assert_eq!(
                UnconvertedGammaEmission::<Test>::get(source, target),
                AlphaBalance::from(TAO)
            );
            assert!(GammaDeposits::<Test>::get(target, U256::from(SOURCE_OWNER_HOTKEY)).is_none());
        };
        let fast = |netuid: NetUid| SubnetFastMovingPrice::<Test>::get(netuid).unwrap();
        let (source_fast, target_fast) = (fast(source), fast(target));

        // The target's spot is more than 2% above its fast moving price.
        SubnetFastMovingPrice::<Test>::insert(target, target_fast * U64F64::from_num(0.97));
        waits();
        SubnetFastMovingPrice::<Test>::insert(target, target_fast);
        // The source's spot is more than 2% below its fast moving price.
        SubnetFastMovingPrice::<Test>::insert(source, source_fast * U64F64::from_num(1.03));
        waits();
        SubnetFastMovingPrice::<Test>::insert(source, source_fast);
        // The subnet owner coldkey does not own the owner hotkey.
        SubnetOwner::<Test>::insert(source, U256::from(99));
        waits();
        SubnetOwner::<Test>::insert(source, U256::from(SOURCE_OWNER_COLDKEY));
        // Gamma is disabled on the target.
        SubnetGammaEnabled::<Test>::insert(target, false);
        waits();
        SubnetGammaEnabled::<Test>::insert(target, true);
        // The TAO/USD price is stale.
        System::set_block_number(System::block_number() + TAO_USD_PRICE_MAX_AGE + 1);
        waits();

        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(U256::from(ORACLE)),
            PRICE
        ));
        SubtensorModule::mint_gamma_emission(source);
        assert!(UnconvertedGammaEmission::<Test>::get(source, target).is_zero());
    });
}

#[test]
fn gamma_emission_sells_within_the_swap_input_limit() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_subnets();
        assert_ok!(set_split(
            source,
            split_with_gamma(target, MAX_GAMMA_EMISSION)
        ));
        // The target's pool takes far more than the source's pool takes in one swap.
        setup_reserves(target, (1_000_000 * TAO).into(), (1_000_000 * TAO).into());
        setup_reserves(source, TAO.into(), TAO.into());
        let unconverted = AlphaBalance::from(2_000 * TAO);
        UnconvertedGammaEmission::<Test>::insert(source, target, unconverted);
        SubtensorModule::mint_gamma_emission(source);

        let (alpha_sold, gamma) = gamma_emission_minted().unwrap();
        assert!(!alpha_sold.is_zero());
        assert_eq!(
            UnconvertedGammaEmission::<Test>::get(source, target),
            unconverted - alpha_sold
        );
        assert_eq!(deposit(target, SOURCE_OWNER_HOTKEY).balance, gamma);
    });
}

#[test]
fn gamma_shares_leaving_the_split_return_to_miners() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_subnets();
        let pending = AlphaBalance::from(5 * TAO);
        let set_with_pending = || {
            assert_ok!(set_split(
                source,
                split_with_gamma(target, MAX_GAMMA_EMISSION)
            ));
            PendingGammaEmission::<Test>::insert(source, pending);
            (
                SubtensorModule::get_subnet_miner_emission_cut(source),
                PendingServerEmission::<Test>::get(source),
            )
        };
        let returned = |(miner, server): (u64, AlphaBalance)| {
            assert!(SubnetGammaEmission::<Test>::get(source).is_empty());
            assert!(PendingGammaEmission::<Test>::get(source).is_zero());
            assert!(UnconvertedGammaEmission::<Test>::get(source, target).is_zero());
            assert_eq!(PendingServerEmission::<Test>::get(source), server + pending);
            assert_eq!(
                SubtensorModule::get_subnet_miner_emission_cut(source),
                miner + MAX_GAMMA_EMISSION
            );
        };

        // The owner drops the share.
        let before = set_with_pending();
        assert_ok!(set_split(source, split_with_gamma(target, 0)));
        returned(before);

        // Root removes the target from the whitelist.
        let before = set_with_pending();
        SubtensorModule::remove_gamma_emission_target(target);
        assert!(!SubnetGammaEmissionWhitelisted::<Test>::get(target));
        returned(before);

        // The target is dissolved.
        SubnetGammaEmissionWhitelisted::<Test>::insert(target, true);
        let before = set_with_pending();
        assert_ok!(SubtensorModule::do_dissolve_network(target));
        for _ in 0..100 {
            if DissolveCleanupQueue::<Test>::get().is_empty() {
                break;
            }
            SubtensorModule::remove_data_for_dissolved_networks(Weight::MAX);
        }
        assert!(DissolveCleanupQueue::<Test>::get().is_empty());
        returned(before);
    });
}

#[test]
fn removing_a_gamma_target_leaves_the_other_shares() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = gamma_emission_subnets();
        let other = add_dynamic_network(&U256::from(40), &U256::from(41));
        enable_gamma(other, 1_000 * TAO, 1_000 * TAO);
        SubnetGammaEmissionWhitelisted::<Test>::insert(other, true);
        assert!(target < other);
        let share = emission_fraction(2, 100);
        let mut split = split_with_gamma(target, 4 * share);
        split.pop();
        split.extend([
            (EmissionSlot::Gamma { netuid: target }, share),
            (EmissionSlot::Gamma { netuid: other }, 3 * share),
        ]);
        assert_ok!(set_split(source, split));
        PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(4 * TAO));
        UnconvertedGammaEmission::<Test>::insert(source, target, AlphaBalance::from(TAO));
        let server = PendingServerEmission::<Test>::get(source);

        SubtensorModule::remove_gamma_emission_target(target);

        // The removed share returns its unconverted alpha and its quarter of the pending emission.
        assert_eq!(
            SubnetGammaEmission::<Test>::get(source).into_inner(),
            vec![(other, 3 * share)]
        );
        assert_eq!(
            PendingServerEmission::<Test>::get(source),
            server + AlphaBalance::from(2 * TAO)
        );
        assert!(UnconvertedGammaEmission::<Test>::get(source, other).is_zero());

        // The other share is allotted what the old split gave it.
        SubtensorModule::allot_gamma_emission(source, &SubnetGammaEmission::<Test>::get(source));
        assert_eq!(
            UnconvertedGammaEmission::<Test>::get(source, other),
            AlphaBalance::from(3 * TAO)
        );
        assert!(PendingGammaEmission::<Test>::get(source).is_zero());
    });
}

/// Every `GammaEmissionMinted` as `(alpha_sold, tao, gamma)`.
fn gamma_emission_mints() -> Vec<(AlphaBalance, TaoBalance, GammaBalance)> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::SubtensorModule(Event::GammaEmissionMinted {
                alpha_sold,
                tao,
                gamma,
                ..
            }) => Some((alpha_sold, tao, gamma)),
            _ => None,
        })
        .collect()
}

fn subnet_account(netuid: NetUid) -> U256 {
    SubtensorModule::get_subnet_account_id(netuid).unwrap()
}

fn balance(who: U256) -> u64 {
    SubtensorModule::get_coldkey_balance(&who).to_u64()
}

fn spot_rao(netuid: NetUid) -> u64 {
    (<Test as Config>::SwapInterface::current_alpha_price(netuid)
        * U64F64::from_num(1_000_000_000u64))
    .to_num()
}

/// The TAO held by the two subnet accounts and the block author, which a conversion only moves
/// between them.
fn conversion_tao(source: NetUid, target: NetUid) -> u64 {
    balance(subnet_account(source))
        + balance(subnet_account(target))
        + balance(U256::from(MOCK_BLOCK_BUILDER))
}

/// Everything a conversion from `source` to `target` changes.
fn conversion_state(source: NetUid, target: NetUid) -> impl PartialEq + core::fmt::Debug {
    (
        [source, target].map(|netuid| {
            (
                SubnetTAO::<Test>::get(netuid),
                SubnetAlphaIn::<Test>::get(netuid),
                SubnetAlphaOut::<Test>::get(netuid),
                balance(subnet_account(netuid)),
            )
        }),
        balance(U256::from(MOCK_BLOCK_BUILDER)),
        (TotalIssuance::<Test>::get(), TotalStake::<Test>::get()),
        GammaDeposits::<Test>::get(target, U256::from(SOURCE_OWNER_HOTKEY)),
        (
            PendingGammaEmission::<Test>::get(source),
            UnconvertedGammaEmission::<Test>::get(source, target),
        ),
        System::events().len(),
    )
}

/// A source with `alpha` allotted to its share of `target` and nothing converted yet.
fn allotted_gamma_emission(alpha: u64) -> (NetUid, NetUid) {
    let (source, target) = gamma_emission_subnets();
    assert_ok!(set_split(
        source,
        split_with_gamma(target, MAX_GAMMA_EMISSION)
    ));
    PendingGammaEmission::<Test>::insert(source, AlphaBalance::from(alpha));
    SubtensorModule::allot_gamma_emission(source, &SubnetGammaEmission::<Test>::get(source));
    assert_eq!(
        UnconvertedGammaEmission::<Test>::get(source, target),
        AlphaBalance::from(alpha)
    );
    (source, target)
}

fn convert(source: NetUid, target: NetUid) -> DispatchResult {
    frame_support::storage::with_storage_layer(|| {
        SubtensorModule::mint_gamma_emission_share(source, target)
    })
}

/// The TAO the conversion's sale returns and its fee to the block author out of the source's
/// account, read from a conversion that is rolled back.
fn sale_of_conversion(source: NetUid, target: NetUid) -> (u64, u64) {
    let author = U256::from(MOCK_BLOCK_BUILDER);
    let before = (balance(subnet_account(source)), balance(author));
    let mut sale = (0, 0);
    let _ = frame_support::storage::with_storage_layer(|| -> DispatchResult {
        SubtensorModule::mint_gamma_emission_share(source, target)?;
        let (_, tao, _) = gamma_emission_mints().pop().unwrap();
        let paid = before.0 - balance(subnet_account(source));
        sale = (tao.to_u64(), paid - tao.to_u64());
        Err(DispatchError::Other("rolled back"))
    });
    assert!(sale.0 > 0);
    sale
}

fn set_balance(who: U256, amount: u64) {
    assert_ok!(Balances::force_set_balance(
        RuntimeOrigin::root(),
        who,
        amount.into()
    ));
}

fn existential_deposit() -> u64 {
    <Balances as frame_support::traits::fungible::Inspect<U256>>::minimum_balance().to_u64()
}

#[test]
fn gamma_emission_purchase_ceiling_boundary() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = allotted_gamma_emission(TAO);
        let spot = spot_rao(target);
        let ceiling = |fast: U64F64| {
            SubnetFastMovingPrice::<Test>::insert(target, fast);
            SubtensorModule::gamma_emission_price_limits(target)
                .unwrap()
                .1
                .to_u64()
        };
        // The fast moving price whose ceiling, 2% above it, is exactly `rao`.
        let fast_for = |rao: u64| {
            let mut fast = U64F64::from_num(rao) / U64F64::from_num(1_020_000_000u64);
            while ceiling(fast) < rao {
                fast += U64F64::from_num(0.000_000_000_01);
            }
            assert_eq!(ceiling(fast), rao);
            fast
        };
        // A ceiling at or below spot leaves the target's pool no room, one rao above it room
        // for less than the smallest mint, and from there the conversion stays under it.
        let refused: DispatchError =
            pallet_subtensor_swap::Error::<Test>::PriceLimitExceeded.into();
        let too_low: DispatchError = Error::<Test>::AmountTooLow.into();
        for (offset, expected) in [
            (-1i64, Err(refused)),
            (0, Err(refused)),
            (1, Err(too_low)),
            (1_000, Ok(())),
            (1_000_000, Ok(())),
        ] {
            let rao = spot.saturating_add_signed(offset);
            SubnetFastMovingPrice::<Test>::insert(target, fast_for(rao));
            let before = conversion_state(source, target);
            let tao = conversion_tao(source, target);
            assert_eq!(convert(source, target), expected);
            if expected.is_err() {
                assert_eq!(conversion_state(source, target), before);
            } else {
                assert!(spot_rao(target) <= rao);
            }
            assert_eq!(conversion_tao(source, target), tao);
        }
    });
}

#[test]
fn gamma_emission_converts_only_what_keeps_the_target_under_its_ceiling() {
    new_test_ext(1).execute_with(|| {
        let allotted = 500 * TAO;
        let (source, target) = allotted_gamma_emission(allotted);
        let ceiling = SubtensorModule::gamma_emission_price_limits(target)
            .unwrap()
            .1
            .to_u64();
        let floor = SubtensorModule::gamma_emission_price_limits(source)
            .unwrap()
            .0
            .to_u64();
        let tao = conversion_tao(source, target);
        SubtensorModule::mint_gamma_emission(source);

        let mints = gamma_emission_mints();
        let &[(alpha_sold, _, gamma)] = mints.as_slice() else {
            panic!("one conversion");
        };
        assert!(!alpha_sold.is_zero() && alpha_sold.to_u64() < allotted);
        assert_eq!(
            UnconvertedGammaEmission::<Test>::get(source, target),
            AlphaBalance::from(allotted) - alpha_sold
        );
        assert!(spot_rao(target) <= ceiling);
        assert!(spot_rao(source) >= floor);
        assert_eq!(deposit(target, SOURCE_OWNER_HOTKEY).balance, gamma);
        assert_eq!(conversion_tao(source, target), tao);
    });
}

#[test]
fn gamma_emission_rolls_back_when_the_purchase_fails_after_the_sale() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = allotted_gamma_emission(TAO);
        // The sale pays its fee and leaves the subnet's account nothing to buy with.
        let (_, fee) = sale_of_conversion(source, target);
        set_balance(subnet_account(source), existential_deposit() + fee);
        let before = conversion_state(source, target);

        assert_noop!(
            convert(source, target),
            Error::<Test>::InsufficientTaoBalance
        );
        SubtensorModule::mint_gamma_emission(source);
        assert_eq!(conversion_state(source, target), before);
        assert!(gamma_emission_mints().is_empty());
    });
}

#[test]
fn gamma_emission_rolls_back_when_the_purchase_takes_less_than_the_sale_returned() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = allotted_gamma_emission(TAO);
        // The subnet's account holds half of what the sale returns, so the purchase spends
        // half. The conversion succeeds on this state with the account funded.
        let (sale, fee) = sale_of_conversion(source, target);
        set_balance(
            subnet_account(source),
            existential_deposit() + fee + sale / 2,
        );
        let before = conversion_state(source, target);

        assert_noop!(convert(source, target), Error::<Test>::SlippageTooHigh);
        SubtensorModule::mint_gamma_emission(source);
        assert_eq!(conversion_state(source, target), before);
        assert!(gamma_emission_mints().is_empty());
    });
}

#[test]
fn gamma_emission_converts_once_after_a_failed_conversion() {
    new_test_ext(1).execute_with(|| {
        let (source, target) = allotted_gamma_emission(TAO);
        let funded = balance(subnet_account(source));
        let (sale, fee) = sale_of_conversion(source, target);
        set_balance(subnet_account(source), existential_deposit() + fee);
        let before = conversion_state(source, target);
        SubtensorModule::mint_gamma_emission(source);
        assert_eq!(conversion_state(source, target), before);

        set_balance(subnet_account(source), funded);
        let tao = conversion_tao(source, target);
        let author = balance(U256::from(MOCK_BLOCK_BUILDER));
        SubtensorModule::mint_gamma_emission(source);
        let converted = conversion_state(source, target);
        let mints = gamma_emission_mints();
        let &[(alpha_sold, bought, gamma)] = mints.as_slice() else {
            panic!("one conversion");
        };
        assert_eq!(alpha_sold, AlphaBalance::from(TAO));
        assert_eq!(bought, TaoBalance::from(sale));
        assert!(UnconvertedGammaEmission::<Test>::get(source, target).is_zero());
        assert_eq!(deposit(target, SOURCE_OWNER_HOTKEY).balance, gamma);
        // The source's account paid the sale and its fee, and all of it is in the target's
        // account or with the block author.
        assert_eq!(balance(subnet_account(source)), funded - sale - fee);
        assert_eq!(conversion_tao(source, target), tao);
        assert!(balance(U256::from(MOCK_BLOCK_BUILDER)) - author >= fee);

        // Nothing is left to convert again.
        SubtensorModule::mint_gamma_emission(source);
        assert_eq!(conversion_state(source, target), converted);
    });
}

#[test]
fn mining_gamma_service_account_is_deterministic_system_account() {
    new_test_ext(1).execute_with(|| {
        let service = SubtensorModule::get_mining_gamma_service_account_id();
        assert_eq!(
            service,
            SubtensorModule::get_mining_gamma_service_account_id()
        );
        assert!(SubtensorModule::is_system_account(&service));
        assert_eq!(SubtensorModule::is_subnet_account_id(&service), None);
    });
}

#[test]
fn registration_burn_burns_alpha_via_alpha_assets_and_records_mining_gamma() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(501);
        let hotkey = U256::from(502);
        let burn_tao = TaoBalance::from(2 * TAO);
        Burn::<Test>::insert(netuid, burn_tao);
        MinBurn::<Test>::insert(netuid, burn_tao);
        MaxBurn::<Test>::insert(netuid, burn_tao);
        add_balance_to_coldkey_account(&coldkey, (10 * TAO).into());

        SubtensorModule::start_flow();
        let alpha_out_before = SubnetAlphaOut::<Test>::get(netuid);
        let alpha_burned_before = AlphaAssets::alpha_burned(netuid);
        let mark = SubtensorModule::gamma_mark(netuid);
        let service = SubtensorModule::get_mining_gamma_service_account_id();
        let flow_before = SubtensorModule::credited_flow_at(netuid, SubtensorModule::flow_clocks());

        System::reset_events();
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(coldkey),
            netuid,
            hotkey
        ));

        let alpha_burned_delta =
            AlphaAssets::alpha_burned(netuid).saturating_sub(alpha_burned_before);
        assert!(alpha_burned_delta > AlphaBalance::ZERO);
        // Swap moves bought alpha into SubnetAlphaOut; burn_subnet_alpha records it in
        // AlphaBurned and does NOT decrement SubnetAlphaOut (matching buy_and_burn_alpha).
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid),
            alpha_out_before.saturating_add(alpha_burned_delta)
        );

        // Expected gamma matches mark * alpha_burned_delta * tao_usd_price / 1e9.
        let value_u64 = mark
            .saturating_mul(U64F64::saturating_from_num(alpha_burned_delta.to_u64()))
            .saturating_to_num::<u64>();
        let expected_gamma = GammaBalance::from(SubtensorModule::mul_div_u64(
            value_u64,
            PRICE,
            1_000_000_000,
        ));
        assert!(expected_gamma > GammaBalance::ZERO);
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hotkey)),
            expected_gamma
        );

        // GammaMinted + GammaSpent emitted alongside NeuronRegistered + RAORecycledForRegistration.
        let events = System::events();
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaMinted {
                netuid: n,
                coldkey: c,
                hotkey: h,
                daily_spend_cap: None,
                tao,
                alpha,
                value,
                gamma,
            }) if *n == netuid
                && *c == coldkey
                && *h == hotkey
                && *tao == burn_tao
                && *alpha == alpha_burned_delta
                && *value == TaoBalance::from(value_u64)
                && *gamma == expected_gamma
        )));
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaSpent {
                netuid: n,
                hotkey: h,
                service: s,
                amount,
            }) if *n == netuid && *h == hotkey && *s == service && *amount == expected_gamma
        )));
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::NeuronRegistered(n, _, h))
                if *n == netuid && *h == hotkey
        )));

        // Flow credit is credited once (flow_registration only, no double counting).
        let flow_after = SubtensorModule::credited_flow_at(netuid, SubtensorModule::flow_clocks());
        let flow_delta = flow_after.0.saturating_sub(flow_before.0);
        // `flow_registration` credits `amount_paid_in` (<= burn_tao because of swap fee), never 2x.
        assert!(flow_delta > 0);
        assert!(flow_delta <= i128::from(u64::from(burn_tao)));
        // Unmatured U did not increase (registration/gamma is immediate credited flow).
        assert_eq!(flow_after.1, flow_before.1);
    });
}

#[test]
fn registration_with_collateral_keeps_collateral_outside_gamma_path() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(511);
        let hotkey = U256::from(512);
        let total_price = TaoBalance::from(2 * TAO);
        Burn::<Test>::insert(netuid, total_price);
        MinBurn::<Test>::insert(netuid, total_price);
        MaxBurn::<Test>::insert(netuid, total_price);
        // 50% collateral lock share, 50% burned share.
        CollateralLockShare::<Test>::insert(netuid, u16::MAX / 2);
        add_balance_to_coldkey_account(&coldkey, (10 * TAO).into());

        SubtensorModule::start_flow();
        let alpha_out_before = SubnetAlphaOut::<Test>::get(netuid);
        let alpha_burned_before = AlphaAssets::alpha_burned(netuid);
        let service = SubtensorModule::get_mining_gamma_service_account_id();

        System::reset_events();
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(coldkey),
            netuid,
            hotkey
        ));

        let burned_alpha = AlphaAssets::alpha_burned(netuid).saturating_sub(alpha_burned_before);
        let locked_alpha = MinerCollateral::<Test>::get((netuid, hotkey, coldkey))
            .unwrap()
            .locked;
        assert!(burned_alpha > AlphaBalance::ZERO);
        assert!(locked_alpha > AlphaBalance::ZERO);
        // SubnetAlphaOut increased by total bought alpha (burned_alpha + locked_alpha) from the
        // swap, and was NOT decremented by burned_alpha.
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid),
            alpha_out_before
                .saturating_add(burned_alpha)
                .saturating_add(locked_alpha)
        );
        // GammaMinted reflects ONLY the burned share, not the locked collateral.
        let events = System::events();
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaMinted {
                netuid: n,
                alpha,
                ..
            }) if *n == netuid && *alpha == burned_alpha
        )));
        assert!(GammaSpent::<Test>::get((netuid, service, hotkey)) > GammaBalance::ZERO);
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::CollateralLocked {
                netuid: n,
                hotkey: h,
                locked,
                ..
            }) if *n == netuid && *h == hotkey && *locked == locked_alpha
        )));
        // Collateral share entered unmatured U via flow_buy.
        let flow_after = SubtensorModule::credited_flow_at(netuid, SubtensorModule::flow_clocks());
        assert!(flow_after.1 > U64F64::from_num(0));
    });
}

#[test]
fn commitment_burn_burns_alpha_and_records_mining_gamma() {
    use pallet_commitments::CommitBurnInterface;

    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let coldkey = U256::from(521);
        let hotkey = U256::from(522);
        let amount = TaoBalance::from(TAO);
        add_balance_to_coldkey_account(&coldkey, (10 * TAO).into());

        let alpha_out_before = SubnetAlphaOut::<Test>::get(netuid);
        let alpha_burned_before = AlphaAssets::alpha_burned(netuid);
        let mark = SubtensorModule::gamma_mark(netuid);
        let service = SubtensorModule::get_mining_gamma_service_account_id();

        System::reset_events();
        let burned =
            <SubtensorModule as CommitBurnInterface<U256>>::pay(netuid, &coldkey, &hotkey, amount)
                .unwrap();

        assert!(burned > AlphaBalance::ZERO);
        assert_eq!(
            AlphaAssets::alpha_burned(netuid).saturating_sub(alpha_burned_before),
            burned
        );
        // Swap adds `burned` to SubnetAlphaOut; burn_subnet_alpha does NOT decrement it.
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid),
            alpha_out_before.saturating_add(burned)
        );

        let value_u64 = mark
            .saturating_mul(U64F64::saturating_from_num(burned.to_u64()))
            .saturating_to_num::<u64>();
        let expected_gamma = GammaBalance::from(SubtensorModule::mul_div_u64(
            value_u64,
            PRICE,
            1_000_000_000,
        ));
        assert!(expected_gamma > GammaBalance::ZERO);
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hotkey)),
            expected_gamma
        );
        assert!(System::events().iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaSpent {
                netuid: n,
                hotkey: h,
                service: s,
                amount,
            }) if *n == netuid && *h == hotkey && *s == service && *amount == expected_gamma
        )));
    });
}

#[test]
fn mining_gamma_never_blocks_registration_or_commitment_when_oracle_or_gamma_unavailable_or_dust() {
    use pallet_commitments::CommitBurnInterface;

    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let service = SubtensorModule::get_mining_gamma_service_account_id();

        // 1. Missing TAO/USD oracle: registration and commitment burns both succeed and burn alpha.
        TaoUsdPrice::<Test>::kill();
        let ck1 = U256::from(531);
        let hk1 = U256::from(532);
        add_balance_to_coldkey_account(&ck1, (10 * TAO).into());
        Burn::<Test>::insert(netuid, TaoBalance::from(TAO));
        MinBurn::<Test>::insert(netuid, TaoBalance::from(TAO));
        MaxBurn::<Test>::insert(netuid, TaoBalance::from(TAO));

        let burned_before = AlphaAssets::alpha_burned(netuid);
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(ck1),
            netuid,
            hk1
        ));
        assert!(AlphaAssets::alpha_burned(netuid) > burned_before);
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hk1)),
            GammaBalance::ZERO
        );

        let burned_before = AlphaAssets::alpha_burned(netuid);
        let paid = <SubtensorModule as CommitBurnInterface<U256>>::pay(
            netuid,
            &ck1,
            &hk1,
            TaoBalance::from(TAO),
        )
        .unwrap();
        assert!(paid > AlphaBalance::ZERO);
        assert_eq!(
            AlphaAssets::alpha_burned(netuid).saturating_sub(burned_before),
            paid
        );
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hk1)),
            GammaBalance::ZERO
        );

        // 2. Stale TAO/USD oracle: still succeeds and burns alpha without recording gamma.
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(U256::from(ORACLE)),
            PRICE
        ));
        step_block(crate::TAO_USD_PRICE_MAX_AGE as u16 + 1);
        let ck2 = U256::from(533);
        let hk2 = U256::from(534);
        add_balance_to_coldkey_account(&ck2, (10 * TAO).into());
        let burned_before = AlphaAssets::alpha_burned(netuid);
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(ck2),
            netuid,
            hk2
        ));
        assert!(AlphaAssets::alpha_burned(netuid) > burned_before);
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hk2)),
            GammaBalance::ZERO
        );

        // 3. GammaEnabled=false and SubnetGammaEnabled=false with fresh oracle:
        //    still succeeds, burns alpha, and still records mining gamma.
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(U256::from(ORACLE)),
            PRICE
        ));
        GammaEnabled::<Test>::put(false);
        SubnetGammaEnabled::<Test>::insert(netuid, false);
        let ck3 = U256::from(535);
        let hk3 = U256::from(536);
        add_balance_to_coldkey_account(&ck3, (10 * TAO).into());
        let burned_before = AlphaAssets::alpha_burned(netuid);
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(ck3),
            netuid,
            hk3
        ));
        assert!(AlphaAssets::alpha_burned(netuid) > burned_before);
        assert!(GammaSpent::<Test>::get((netuid, service, hk3)) > GammaBalance::ZERO);

        // 4. Sub-MIN_GAMMA_AMOUNT burn: still succeeds, burns alpha, and records positive gamma
        //    even though it is below MIN_GAMMA_AMOUNT.
        let ck4 = U256::from(537);
        let hk4 = U256::from(538);
        add_balance_to_coldkey_account(&ck4, (10 * TAO).into());
        // 10_000 rao TAO at PRICE=$400 => ~4_000_000 gamma units (< MIN_GAMMA_AMOUNT = 10_000_000).
        let tiny_tao = TaoBalance::from(10_000u64);
        let burned_before = AlphaAssets::alpha_burned(netuid);
        let paid =
            <SubtensorModule as CommitBurnInterface<U256>>::pay(netuid, &ck4, &hk4, tiny_tao)
                .unwrap();
        assert!(paid > AlphaBalance::ZERO);
        assert_eq!(
            AlphaAssets::alpha_burned(netuid).saturating_sub(burned_before),
            paid
        );
        let recorded = GammaSpent::<Test>::get((netuid, service, hk4));
        assert!(recorded > GammaBalance::ZERO);
        assert!(recorded.to_u64() < crate::MIN_GAMMA_AMOUNT);
    });
}

#[test]
fn subnet_creation_burns_matching_alpha_into_gamma_without_flow_credit() {
    new_test_ext(1).execute_with(|| {
        // Seed oracle price ($300/TAO via PRICE constant).
        TaoUsdPriceOracle::<Test>::put(U256::from(ORACLE));
        TaoUsdPrice::<Test>::put(TaoUsdPriceState {
            accepted: PRICE,
            feed: PRICE,
            fed_at: System::block_number(),
        });

        let coldkey = U256::from(601);
        let hotkey = U256::from(602);
        let lock_cost = SubtensorModule::get_network_lock_cost();
        assert!(lock_cost > TaoBalance::ZERO);
        add_balance_to_coldkey_account(
            &coldkey,
            u64::from(lock_cost).saturating_add(10 * TAO).into(),
        );

        SubtensorModule::start_flow();
        System::reset_events();

        let registered =
            SubtensorModule::do_register_network(RuntimeOrigin::signed(coldkey), &hotkey, 1, None)
                .unwrap();
        assert!(
            registered.is_some(),
            "immediate registration must return netuid"
        );
        let netuid = registered.unwrap();

        // Pool reserves are unchanged: all registration TAO in SubnetTAO, matching alpha in SubnetAlphaIn.
        let pool_tao = SubnetTAO::<Test>::get(netuid);
        let pool_alpha = SubnetAlphaIn::<Test>::get(netuid);
        assert_eq!(pool_tao, lock_cost);
        assert!(pool_alpha > AlphaBalance::ZERO);

        // Net SubnetAlphaOut stays zero, and AlphaBurned is not increased: burned alpha
        // must stay counted in SubnetAlphaOut.
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), AlphaBalance::ZERO);
        assert_eq!(AlphaAssets::alpha_burned(netuid), AlphaBalance::ZERO);

        // Gamma is valued at total_pool_tao * PRICE / 1e9 and credited to the new subnet.
        let expected_gamma = GammaBalance::from(SubtensorModule::mul_div_u64(
            pool_tao.to_u64(),
            PRICE,
            1_000_000_000,
        ));
        assert!(expected_gamma > GammaBalance::ZERO);

        let service = SubtensorModule::get_subnet_creation_gamma_service_account_id();
        assert!(SubtensorModule::is_system_account(&service));
        assert_ne!(
            service,
            SubtensorModule::get_mining_gamma_service_account_id()
        );
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hotkey)),
            expected_gamma
        );

        // GammaMinted + GammaSpent events emitted for the new subnet.
        let events = System::events();
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaMinted {
                netuid: n,
                coldkey: c,
                hotkey: h,
                daily_spend_cap: None,
                tao,
                alpha,
                value,
                gamma,
            }) if *n == netuid
                && *c == coldkey
                && *h == hotkey
                && *tao == pool_tao
                && *alpha == pool_alpha
                && *value == pool_tao
                && *gamma == expected_gamma
        )));
        assert!(events.iter().any(|r| matches!(
            &r.event,
            RuntimeEvent::SubtensorModule(Event::GammaSpent {
                netuid: n,
                hotkey: h,
                service: s,
                amount,
            }) if *n == netuid && *h == hotkey && *s == service && *amount == expected_gamma
        )));

        // Excluded from credited flow (flow_gamma / flow_registration) so creating a subnet
        // does not buy emissions.
        let flow = SubtensorModule::credited_flow_at(netuid, SubtensorModule::flow_clocks());
        assert_eq!(flow.0, 0);
        assert_eq!(flow.1, U64F64::from_num(0));

        // Recorded in global, per-subnet, and trailing-year revenue accumulators under subnet_creation.
        let expected_totals = GammaRevenueTotals {
            usd: expected_gamma.to_u64() as u128,
            tao: pool_tao.to_u64() as u128,
        };
        let summary = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(summary.lifetime.subnet_creation, expected_totals);
        assert_eq!(summary.lifetime_total, expected_totals);
        assert_eq!(summary.trailing_year.subnet_creation, expected_totals);
        assert_eq!(summary.trailing_year_total, expected_totals);

        let sn_rev = SubtensorModule::get_subnet_gamma_revenue(netuid);
        assert_eq!(sn_rev.netuid, netuid);
        assert_eq!(sn_rev.total, expected_totals);
        assert_eq!(sn_rev.breakdown.subnet_creation, expected_totals);
    });
}

#[test]
fn queued_subnet_creation_records_gamma_burn_on_activation() {
    new_test_ext(1).execute_with(|| {
        TaoUsdPriceOracle::<Test>::put(U256::from(ORACLE));
        TaoUsdPrice::<Test>::put(TaoUsdPriceState {
            accepted: PRICE,
            feed: PRICE,
            fed_at: System::block_number(),
        });

        let coldkey = U256::from(611);
        let hotkey = U256::from(612);
        let lock_amount = TaoBalance::from(5 * TAO);
        let lock_id = 42u32;
        add_balance_to_coldkey_account(&coldkey, (20 * TAO).into());
        assert_ok!(SubtensorModule::escrow_network_registration_cost(
            &coldkey,
            lock_amount,
            lock_id
        ));

        SubtensorModule::start_flow();
        let (_, netuid) = SubtensorModule::set_new_network_state(
            &coldkey,
            &hotkey,
            1,
            None,
            lock_amount,
            U64F64::from_num(1),
            Some(lock_id),
        )
        .unwrap();

        assert_eq!(SubnetTAO::<Test>::get(netuid), lock_amount);
        assert_eq!(
            SubnetAlphaIn::<Test>::get(netuid),
            AlphaBalance::from(5 * TAO)
        );
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), AlphaBalance::ZERO);
        assert_eq!(AlphaAssets::alpha_burned(netuid), AlphaBalance::ZERO);

        let expected_gamma = GammaBalance::from(SubtensorModule::mul_div_u64(
            lock_amount.to_u64(),
            PRICE,
            1_000_000_000,
        ));
        let expected = GammaRevenueTotals {
            usd: expected_gamma.to_u64() as u128,
            tao: lock_amount.to_u64() as u128,
        };
        assert_eq!(
            SubtensorModule::get_subnet_gamma_revenue(netuid)
                .breakdown
                .subnet_creation,
            expected
        );
        // Excluded from credited flow.
        let flow = SubtensorModule::credited_flow_at(netuid, SubtensorModule::flow_clocks());
        assert_eq!(flow.0, 0);
    });
}

#[test]
fn gamma_revenue_accumulators_track_all_four_types_and_exclude_spend_and_circular_emission() {
    use pallet_commitments::CommitBurnInterface;

    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        // Reset revenue totals from any setup helper calls.
        GammaRevenueTotal::<Test>::kill();
        SubnetGammaRevenueTotal::<Test>::remove(netuid);
        let _ = GammaRevenueDailyBuckets::<Test>::clear(u32::MAX, None);

        let coldkey = U256::from(621);
        let hotkey = U256::from(622);
        let service_hotkey = U256::from(623);
        add_balance_to_coldkey_account(&coldkey, (50 * TAO).into());
        // Register service hotkey as a service on netuid so we can test spend_gamma too.
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &coldkey,
            &service_hotkey
        ));
        Services::<Test>::insert(
            netuid,
            service_hotkey,
            ServiceInfo {
                url: BoundedVec::try_from(b"https://svc.example".to_vec()).unwrap(),
            },
        );

        // 1. Normal service gamma via mint_gamma.
        assert_ok!(SubtensorModule::mint_gamma(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            TaoBalance::from(2 * TAO),
            GammaBalance::ZERO,
            None,
        ));
        let after_mint = SubtensorModule::get_gamma_revenue_summary();
        assert!(after_mint.lifetime.service.usd > 0);
        assert_eq!(after_mint.lifetime.service.tao, (2 * TAO) as u128);
        assert_eq!(
            after_mint.lifetime.neuron_registration,
            GammaRevenueTotals::default()
        );
        assert_eq!(
            after_mint.lifetime.commitment,
            GammaRevenueTotals::default()
        );
        assert_eq!(
            after_mint.lifetime.subnet_creation,
            GammaRevenueTotals::default()
        );

        // Spending that gamma must NOT double-count revenue.
        let deposit_bal = GammaDeposits::<Test>::get(netuid, hotkey).unwrap().balance;
        assert_ok!(SubtensorModule::spend_gamma(
            RuntimeOrigin::signed(hotkey),
            service_hotkey,
            netuid,
            deposit_bal,
        ));
        assert_eq!(SubtensorModule::get_gamma_revenue_summary(), after_mint);

        // 2. Neuron registration burn.
        let reg_hotkey = U256::from(624);
        let reg_burn = TaoBalance::from(TAO);
        Burn::<Test>::insert(netuid, reg_burn);
        MinBurn::<Test>::insert(netuid, reg_burn);
        MaxBurn::<Test>::insert(netuid, reg_burn);
        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(coldkey),
            netuid,
            reg_hotkey
        ));
        let after_reg = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(after_reg.lifetime.service, after_mint.lifetime.service);
        assert!(after_reg.lifetime.neuron_registration.usd > 0);
        assert_eq!(after_reg.lifetime.neuron_registration.tao, TAO as u128);

        // 3. Commitment burn.
        let commit_hotkey = U256::from(625);
        assert_ok!(<SubtensorModule as CommitBurnInterface<U256>>::pay(
            netuid,
            &coldkey,
            &commit_hotkey,
            TaoBalance::from(TAO),
        ));
        let after_commit = SubtensorModule::get_gamma_revenue_summary();
        assert!(after_commit.lifetime.commitment.usd > 0);
        assert_eq!(after_commit.lifetime.commitment.tao, TAO as u128);

        // 4. Subnet creation burn (creates a second subnet).
        let creator_hotkey = U256::from(626);
        let lock_cost = SubtensorModule::get_network_lock_cost();
        add_balance_to_coldkey_account(
            &coldkey,
            u64::from(lock_cost).saturating_add(10 * TAO).into(),
        );
        let new_netuid = SubtensorModule::do_register_network(
            RuntimeOrigin::signed(coldkey),
            &creator_hotkey,
            1,
            None,
        )
        .unwrap()
        .unwrap();
        let after_create = SubtensorModule::get_gamma_revenue_summary();
        assert!(after_create.lifetime.subnet_creation.usd > 0);
        assert_eq!(
            after_create.lifetime.subnet_creation.tao,
            lock_cost.to_u64() as u128
        );

        // Combined lifetime_total equals the sum of all 4 categories.
        assert_eq!(
            after_create.lifetime_total.usd,
            after_create.lifetime.service.usd
                + after_create.lifetime.neuron_registration.usd
                + after_create.lifetime.commitment.usd
                + after_create.lifetime.subnet_creation.usd
        );
        assert_eq!(
            after_create.lifetime_total.tao,
            after_create.lifetime.service.tao
                + after_create.lifetime.neuron_registration.tao
                + after_create.lifetime.commitment.tao
                + after_create.lifetime.subnet_creation.tao
        );

        // Per-subnet revenues cover both subnets and sum to network-wide lifetime.
        let all_subnets = SubtensorModule::get_all_subnet_gamma_revenues();
        assert_eq!(all_subnets.len(), 2);
        let first = all_subnets.first().unwrap();
        let second = all_subnets.get(1).unwrap();
        assert_eq!(first.netuid, netuid);
        assert_eq!(second.netuid, new_netuid);
        assert_eq!(
            first.total.usd + second.total.usd,
            after_create.lifetime_total.usd
        );

        // 5. Circular cross-subnet gamma emission (mint_gamma_emission_share) must NOT inflate revenue.
        let before_emission = SubtensorModule::get_gamma_revenue_summary();
        SubnetGammaEnabled::<Test>::insert(new_netuid, true);
        SubtokenEnabled::<Test>::insert(new_netuid, true);
        UnconvertedGammaEmission::<Test>::insert(netuid, new_netuid, AlphaBalance::from(TAO));
        // Even if emission conversion succeeds, revenue totals stay identical.
        let _ = SubtensorModule::mint_gamma_emission_share(netuid, new_netuid);
        assert_eq!(
            SubtensorModule::get_gamma_revenue_summary(),
            before_emission
        );
    });
}

#[test]
fn gamma_revenue_daily_buckets_roll_over_and_ignore_stale_buckets_after_long_gap() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let day_blocks = GAMMA_REVENUE_DAY_BLOCKS;

        // Day 0: record 100 gamma / 1 TAO of service revenue.
        System::set_block_number(10);
        SubtensorModule::record_gamma_revenue(
            netuid,
            GammaBurnKind::Service,
            GammaBalance::from(100),
            TaoBalance::from(10),
        );
        // Same day: aggregates into the same bucket.
        System::set_block_number(day_blocks - 1);
        SubtensorModule::record_gamma_revenue(
            netuid,
            GammaBurnKind::Service,
            GammaBalance::from(50),
            TaoBalance::from(5),
        );
        let s0 = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(s0.current_day, 0);
        assert_eq!(
            s0.trailing_year_total,
            GammaRevenueTotals { usd: 150, tao: 15 }
        );
        assert_eq!(s0.lifetime_total, GammaRevenueTotals { usd: 150, tao: 15 });

        // Day 100: record 200 gamma / 20 TAO of neuron registration.
        System::set_block_number(100 * day_blocks + 5);
        SubtensorModule::record_gamma_revenue(
            netuid,
            GammaBurnKind::NeuronRegistration,
            GammaBalance::from(200),
            TaoBalance::from(20),
        );
        let s100 = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(s100.current_day, 100);
        assert_eq!(
            s100.trailing_year_total,
            GammaRevenueTotals { usd: 350, tao: 35 }
        );

        // Day 364: day 0 is STILL inside the 365-day window [0, 364].
        System::set_block_number(364 * day_blocks);
        let s364 = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(
            s364.trailing_year_total,
            GammaRevenueTotals { usd: 350, tao: 35 }
        );

        // Day 365 (before any write on day 365): day 0 is now stale (window is [1, 365])
        // and must be ignored by the reader even though slot 0 still holds day 0's bucket.
        System::set_block_number(365 * day_blocks);
        let s365_before = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(s365_before.current_day, 365);
        assert_eq!(
            s365_before.trailing_year_total,
            GammaRevenueTotals { usd: 200, tao: 20 }
        );
        assert_eq!(
            s365_before.lifetime_total,
            GammaRevenueTotals { usd: 350, tao: 35 }
        );

        // Write on day 365 lazily overwrites slot 0 (365 % 365 == 0).
        SubtensorModule::record_gamma_revenue(
            netuid,
            GammaBurnKind::SubnetCreation,
            GammaBalance::from(400),
            TaoBalance::from(40),
        );
        assert_eq!(GammaRevenueDailyBuckets::<Test>::get(0).unwrap().day, 365);
        let s365_after = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(
            s365_after.trailing_year_total,
            GammaRevenueTotals { usd: 600, tao: 60 }
        );
        assert_eq!(
            s365_after.lifetime_total,
            GammaRevenueTotals { usd: 750, tao: 75 }
        );

        // Long gap: jump to day 1000 (> 365 days after day 365).
        // Trailing year must be 0, while lifetime keeps all 750 / 75.
        System::set_block_number(1000 * day_blocks);
        let s1000 = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(s1000.trailing_year_total, GammaRevenueTotals::default());
        assert_eq!(
            s1000.lifetime_total,
            GammaRevenueTotals { usd: 750, tao: 75 }
        );

        // Writing on day 1000 records only day 1000 in trailing year and adds to lifetime.
        SubtensorModule::record_gamma_revenue(
            netuid,
            GammaBurnKind::Commitment,
            GammaBalance::from(70),
            TaoBalance::from(7),
        );
        let s1000_after = SubtensorModule::get_gamma_revenue_summary();
        assert_eq!(
            s1000_after.trailing_year_total,
            GammaRevenueTotals { usd: 70, tao: 7 }
        );
        assert_eq!(
            s1000_after.lifetime_total,
            GammaRevenueTotals { usd: 820, tao: 82 }
        );
    });
}

#[test]
fn gamma_revenue_falls_back_to_last_known_price_when_oracle_is_stale_and_handles_missing_oracle() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        GammaRevenueTotal::<Test>::kill();
        SubnetGammaRevenueTotal::<Test>::remove(netuid);
        let _ = GammaRevenueDailyBuckets::<Test>::clear(u32::MAX, None);

        // Make the oracle stale (> TAO_USD_PRICE_MAX_AGE blocks old).
        let stale_block = System::block_number() + TAO_USD_PRICE_MAX_AGE + 10;
        System::set_block_number(stale_block);
        assert!(SubtensorModule::mint_tao_usd_price(stale_block).is_err());
        assert_eq!(
            SubtensorModule::revenue_tao_usd_price(stale_block),
            Some(PRICE)
        );

        // 1. Neuron registration while oracle is stale:
        //    - GammaSpent on mining service is skipped (preserving 605 behavior)
        //    - Revenue totals STILL record both USD (using last known PRICE) and TAO!
        let coldkey = U256::from(631);
        let hotkey = U256::from(632);
        let burn_tao = TaoBalance::from(TAO);
        Burn::<Test>::insert(netuid, burn_tao);
        MinBurn::<Test>::insert(netuid, burn_tao);
        MaxBurn::<Test>::insert(netuid, burn_tao);
        add_balance_to_coldkey_account(&coldkey, (20 * TAO).into());
        let service = SubtensorModule::get_mining_gamma_service_account_id();

        assert_ok!(SubtensorModule::burned_register(
            RuntimeOrigin::signed(coldkey),
            netuid,
            hotkey
        ));
        assert_eq!(
            GammaSpent::<Test>::get((netuid, service, hotkey)),
            GammaBalance::ZERO
        );
        let after_stale_reg = SubtensorModule::get_gamma_revenue_summary();
        assert!(after_stale_reg.lifetime.neuron_registration.usd > 0);
        assert_eq!(
            after_stale_reg.lifetime.neuron_registration.tao,
            TAO as u128
        );

        // 2. Subnet creation while oracle is stale: falls back to last known PRICE.
        let creator_hotkey = U256::from(633);
        let lock_cost = SubtensorModule::get_network_lock_cost();
        add_balance_to_coldkey_account(
            &coldkey,
            u64::from(lock_cost).saturating_add(10 * TAO).into(),
        );
        let new_netuid = SubtensorModule::do_register_network(
            RuntimeOrigin::signed(coldkey),
            &creator_hotkey,
            1,
            None,
        )
        .unwrap()
        .unwrap();
        let expected_sn_usd =
            SubtensorModule::mul_div_u64(lock_cost.to_u64(), PRICE, 1_000_000_000) as u128;
        assert_eq!(
            SubtensorModule::get_subnet_gamma_revenue(new_netuid)
                .breakdown
                .subnet_creation,
            GammaRevenueTotals {
                usd: expected_sn_usd,
                tao: lock_cost.to_u64() as u128,
            }
        );

        // 3. Oracle never fed (killed): registration & subnet creation still succeed,
        //    TAO is recorded in revenue totals with 0 USD.
        TaoUsdPrice::<Test>::kill();
        let coldkey2 = U256::from(634);
        let hotkey2 = U256::from(635);
        let lock_cost2 = SubtensorModule::get_network_lock_cost();
        add_balance_to_coldkey_account(
            &coldkey2,
            u64::from(lock_cost2).saturating_add(10 * TAO).into(),
        );
        let new_netuid2 = SubtensorModule::do_register_network(
            RuntimeOrigin::signed(coldkey2),
            &hotkey2,
            1,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            SubtensorModule::get_subnet_gamma_revenue(new_netuid2)
                .breakdown
                .subnet_creation,
            GammaRevenueTotals {
                usd: 0,
                tao: lock_cost2.to_u64() as u128,
            }
        );
    });
}
