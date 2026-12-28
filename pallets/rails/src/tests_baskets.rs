//! Tests of the validator baskets.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{
    BoundedVec, assert_noop, assert_ok, dispatch::GetDispatchInfo, weights::Weight,
};
use sp_core::H160;
use sp_runtime::{DispatchError, Permill};
use subtensor_runtime_common::{
    TaoBalance, TusdBalance,
    rails::{ChainLimits, Direction},
};

use crate::{
    BasketRules, BasketRulesOf, BasketStatus, BasketSupply, Baskets, Constituent, Constituents,
    Destination, Error, Event, Message, NativeAsset, Outcome, Receipts, SpokeAsset, TokenInfo,
    TokenName, TokenSymbol, Tokens, WeightInfo,
    baskets::{
        BASKET_STAKE_TOLERANCE, MAX_REBALANCE_LEGS, MAX_REBALANCE_UNSTAKES, REBALANCE_LIST_GROWTH,
        Slot, plan_purchase, plan_rebalance, plan_redemption,
    },
    mock::*,
    router::{RATE_SCALE, alpha_for_shares, rate},
    tests::{
        ALICE, BOB, assert_invariants, execute, flush, netuid, open_market, order, outbox,
        outstanding, payer, refunded, settled, wallet,
    },
    validator_baskets::{BASKET_SYMBOL_LENGTH, UIDS_PER_BLOCK},
};

/// The basket of these tests.
const BETA: u16 = 7;
const TAO: u64 = UNIT;
const V1: AccountId = account(111);
const V2: AccountId = account(112);
const V3: AccountId = account(113);
const V4: AccountId = account(114);
const V5: AccountId = account(115);
const V9: AccountId = account(119);

fn name() -> TokenName {
    BoundedVec::truncate_from(b"Bittensor Validator Basket".to_vec())
}

fn symbol() -> TokenSymbol {
    BoundedVec::truncate_from(b"BETA".to_vec())
}

fn token() -> H160 {
    H160::repeat_byte(0xBE)
}

/// A validator with its weight and its largest share in percent, and the most TAO.
fn constituent(
    validator: AccountId,
    weight: u32,
    max_share: u32,
    max_stake: u64,
) -> Constituent<AccountId> {
    Constituent {
        validator,
        weight: Permill::from_percent(weight),
        max_share: Permill::from_percent(max_share),
        max_stake: (max_stake * TAO).into(),
    }
}

fn list(validators: Vec<Constituent<AccountId>>) -> Constituents<AccountId> {
    BoundedVec::truncate_from(validators)
}

/// Four validators with weights of 40, 30, 20 and 10 percent. Each may hold twenty points
/// more than its weight, and 1,000 TAO.
fn weights() -> Constituents<AccountId> {
    list(vec![
        constituent(V1, 40, 60, 1_000),
        constituent(V2, 30, 50, 1_000),
        constituent(V3, 20, 40, 1_000),
        constituent(V4, 10, 30, 1_000),
    ])
}

/// Opens the basket with `validators` and lists its token on Base.
fn open_with(validators: Constituents<AccountId>) {
    for validator in [V1, V2, V3, V4, V5] {
        add_root_validator(validator);
    }
    open_unlisted(validators);
    assert_ok!(Rails::list_basket(
        RuntimeOrigin::root(),
        BETA,
        BASE,
        token()
    ));
    flush();
    // The basket's account exists, so that the tests count in whole amounts.
    fund_tao(Rails::basket_account(BETA), EXISTENTIAL_DEPOSIT);
}

fn open_beta() {
    open_with(weights());
}

/// The weights of a basket whose fourth validator is on its way out.
fn on_the_way_out() -> Constituents<AccountId> {
    list(vec![
        constituent(V1, 50, 60, 1_000),
        constituent(V2, 30, 50, 1_000),
        constituent(V3, 20, 40, 1_000),
        constituent(V4, 0, 30, 1_000),
    ])
}

/// The code of the basket tokens of the portal on Base.
const BASKET_CODE: H160 = H160::repeat_byte(0xC0);

/// Tells the hub the code of the portal on Base from which it creates basket tokens.
fn open_portal_code() {
    assert_ok!(Rails::set_basket_token_code(
        RuntimeOrigin::root(),
        BASE,
        BASKET_CODE
    ));
}

/// The idle part of a block, with room for a whole walk.
fn walk() {
    Rails::walk_baskets(Weight::MAX);
}

/// The basket that the hub opened for `validator`.
fn opened(validator: AccountId) -> u16 {
    crate::ValidatorBaskets::<Test>::get(validator).expect("the validator has a basket")
}

/// Opens the basket with `validators`, as the hub opens a validator's basket: the basket
/// of its first validator, which takes purchases. The hub opens each with its validator
/// alone; these tests give it more, to test how the stake spreads.
fn open_unlisted(validators: Constituents<AccountId>) {
    let validator = validators[0].validator.clone();
    assert_ok!(Rails::do_open_basket(
        BETA,
        name(),
        symbol(),
        (10_000 * TAO).into(),
        validators
    ));
    crate::ValidatorBaskets::<Test>::insert(validator, BETA);
}

fn to_basket() -> Destination<AccountId> {
    Destination::Basket {
        basket: BETA,
        to: wallet(),
    }
}

fn stake_at(validator: AccountId) -> u64 {
    RootStaked::get((Rails::basket_account(BETA), validator))
}

/// What the basket has staked at its first four validators.
fn stakes() -> [u64; 4] {
    [V1, V2, V3, V4].map(stake_at)
}

fn staked() -> u64 {
    [V1, V2, V3, V4, V5].map(stake_at).iter().sum()
}

fn shares() -> u64 {
    Baskets::<Test>::get(BETA).unwrap().shares
}

/// The TAO in the basket's account that is not staked.
fn idle() -> u64 {
    Rails::basket_idle(BETA).into()
}

fn rate_now() -> u128 {
    Rails::basket_rate(BETA).unwrap()
}

fn pass_blocks(blocks: u32) {
    System::set_block_number(System::block_number() + u64::from(blocks));
}

/// An account on Bittensor pays exactly `tao` for shares of the basket on Base: no pool
/// is on the way. Returns the shares.
fn buy(tao: u64) -> u64 {
    fund_tao(ALICE, tao + UNIT);
    assert_ok!(Rails::bridge_out(
        RuntimeOrigin::signed(ALICE),
        BASE,
        NativeAsset::Tao,
        tao,
        to_basket(),
        0
    ));
    let sent = flush();
    match sent.last().map(|outbound| outbound.message.clone()) {
        Some(Message::Credit {
            asset: SpokeAsset::Basket(BETA),
            amount,
            ..
        }) => amount,
        other => panic!("no shares were minted: {other:?}"),
    }
}

fn harvest(validator: AccountId) {
    assert_ok!(Rails::harvest_basket(
        RuntimeOrigin::signed(BOB),
        BETA,
        validator
    ));
}

/// Sells `amount` shares from Base for `destination`. Returns what the hub delivered.
fn sell(amount: u64, destination: Destination<AccountId>) -> u64 {
    settled(SpokeAsset::Basket(BETA), amount, destination)
}

#[test]
fn only_the_admin_sets_the_terms_of_the_baskets() {
    new_test_ext().execute_with(|| {
        for validator in [V1, V2, V3, V4] {
            add_root_validator(validator);
        }
        let cap = TaoBalance::from(10_000 * TAO);
        let rules = BasketRules {
            automatic: false,
            cap,
            per_block: 1,
        };
        for who in [ALICE, GUARDIAN, BOB] {
            let origin = RuntimeOrigin::signed(who);
            assert_noop!(
                Rails::set_basket_cap(origin.clone(), BETA, cap),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::list_basket(origin.clone(), BETA, BASE, token()),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::set_basket_rules(origin.clone(), rules),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::set_basket_blocked(origin.clone(), V1, true),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::set_basket_token_code(origin, BASE, H160::repeat_byte(0xC0)),
                DispatchError::BadOrigin
            );
        }
        assert_ok!(Rails::set_basket_rules(RuntimeOrigin::root(), rules));
        assert_eq!(BasketRulesOf::<Test>::get(), rules);
        assert_noop!(
            Rails::set_basket_token_code(RuntimeOrigin::root(), 77, H160::repeat_byte(0xC0)),
            Error::<Test>::BridgeDisabled
        );

        let open = |validators: Vec<Constituent<AccountId>>| {
            Rails::do_open_basket(BETA, name(), symbol(), cap, list(validators))
        };
        let invalid = || Error::<Test>::InvalidBasketWeights;
        // No validator.
        assert_noop!(open(vec![]), invalid());
        // Weights that do not add up to one.
        assert_noop!(
            open(vec![
                constituent(V1, 40, 60, 1_000),
                constituent(V2, 30, 50, 1_000)
            ]),
            invalid()
        );
        // A validator twice.
        assert_noop!(
            open(vec![
                constituent(V1, 50, 60, 1_000),
                constituent(V1, 50, 60, 1_000)
            ]),
            invalid()
        );
        // A weight above the validator's own largest share.
        assert_noop!(
            open(vec![
                constituent(V1, 70, 60, 1_000),
                constituent(V2, 30, 50, 1_000)
            ]),
            invalid()
        );
        // A validator that is not on root.
        assert_noop!(
            open(vec![
                constituent(V1, 50, 60, 1_000),
                constituent(V5, 50, 60, 1_000)
            ]),
            Error::<Test>::NotARootValidator
        );
        assert_ok!(open(weights().into_inner()));
        System::assert_last_event(
            Event::BasketOpened {
                basket: BETA,
                validator: V1,
                cap,
            }
            .into(),
        );
        assert_noop!(open(weights().into_inner()), Error::<Test>::BasketExists);

        // No such basket.
        let unknown = || Error::<Test>::BasketUnknown;
        assert_noop!(
            Rails::set_basket_cap(RuntimeOrigin::root(), 8, cap),
            unknown()
        );
        assert_noop!(
            Rails::list_basket(RuntimeOrigin::root(), 8, BASE, token()),
            unknown()
        );
        assert_noop!(
            Rails::rebalance_basket(RuntimeOrigin::signed(BOB), 8),
            unknown()
        );
        assert_eq!(
            Rails::harvest_basket(RuntimeOrigin::signed(BOB), 8, V1)
                .unwrap_err()
                .error,
            unknown().into()
        );

        // The token is listed under the basket's name, and the spoke is told to create it.
        assert_ok!(Rails::list_basket(
            RuntimeOrigin::root(),
            BETA,
            BASE,
            token()
        ));
        assert_eq!(
            Tokens::<Test>::get(BASE, SpokeAsset::Basket(BETA)),
            Some(TokenInfo {
                address: token(),
                name: name(),
                symbol: symbol(),
            })
        );
        // The token's registration, then what it stands for, for explorers.
        let queued = outbox();
        assert_eq!(
            queued[queued.len() - 2].message,
            Message::RegisterBasket {
                basket: BETA,
                token: token(),
                name: name(),
                symbol: symbol(),
            }
        );
        let Message::BasketComposition { basket, validators } = &queued[queued.len() - 1].message
        else {
            panic!("no composition of the basket");
        };
        assert_eq!(*basket, BETA);
        assert_eq!(
            validators
                .iter()
                .map(|(_, weight)| *weight)
                .collect::<Vec<_>>(),
            Baskets::<Test>::get(BETA)
                .unwrap()
                .validators
                .iter()
                .map(|constituent| constituent.weight)
                .collect::<Vec<_>>()
        );
        assert_noop!(
            Rails::list_basket(RuntimeOrigin::root(), BETA, BASE, token()),
            Error::<Test>::BasketExists
        );

        assert_ok!(Rails::set_basket_cap(RuntimeOrigin::root(), BETA, 5.into()));
        assert_eq!(Baskets::<Test>::get(BETA).unwrap().cap, 5.into());
        assert_invariants();
    });
}

// ---------------------------------------------------------------- purchases

#[test]
fn a_purchase_is_staked_by_the_weights_and_mints_shares() {
    new_test_ext().execute_with(|| {
        open_beta();
        let tao: u64 = Pool::quote_tusd_for_tao((400 * UNIT).into())
            .unwrap()
            .into();

        // 400 dollars of the stablecoin: tUSD, then TAO in the pool, then stake on root.
        let minted = settled(SpokeAsset::Stable, 400 * UNIT, to_basket());

        // The first share is one TAO.
        assert_eq!(minted, tao);
        assert_eq!((shares(), staked()), (tao, tao));
        assert_eq!(BasketSupply::<Test>::get(BETA, BASE), tao);
        assert_eq!(outstanding(BASE), 400 * UNIT);
        // 40, 30, 20 and 10 percent: the last takes what rounding left.
        let part = |percent: u32| Permill::from_percent(percent).mul_floor(tao);
        let first = [part(40), part(30), part(20)];
        assert_eq!(
            stakes(),
            [
                first[0],
                first[1],
                first[2],
                tao - first.iter().sum::<u64>()
            ]
        );
        // The spoke mints the shares, and is told what one is worth: one TAO.
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Basket(BETA),
                to: wallet(),
                amount: tao,
                order: Some(0),
                refund: false,
                rate: RATE_SCALE,
                order_limit: 0,
                coin: 0,
            }
        );
        // Nothing rests on the way: the basket's account holds what keeps it alive.
        assert_eq!(
            Balances::free_balance(Rails::basket_account(BETA)),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        assert_invariants();
    });
}

#[test]
fn a_purchase_goes_first_to_the_validator_furthest_below_its_weight() {
    new_test_ext().execute_with(|| {
        open_beta();
        assert_eq!(buy(100 * TAO), 100 * TAO);
        assert_eq!(stakes(), [40 * TAO, 30 * TAO, 20 * TAO, 10 * TAO]);

        // The last validator earns 30 TAO: it is above its weight now.
        accrue_root(BETA, V4, 30 * TAO);
        harvest(V4);
        assert_eq!(stakes(), [40 * TAO, 30 * TAO, 20 * TAO, 40 * TAO]);

        // 20 TAO more make 150. The first validator is 20 below its 40 percent, the
        // second 15 below its 30, the third 10 below its 20.
        buy(20 * TAO);
        assert_eq!(stakes(), [60 * TAO, 30 * TAO, 20 * TAO, 40 * TAO]);

        // 3,000,000 rao cannot be staked in parts: a part is 2,000,000 at least. All of
        // it goes to the validator that is furthest below its weight now, the second.
        buy(3_000_000);
        assert_eq!(
            stakes(),
            [60 * TAO, 30 * TAO + 3_000_000, 20 * TAO, 40 * TAO]
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- yield

#[test]
fn what_the_stake_earns_enters_the_index_over_one_basket_period() {
    new_test_ext().execute_with(|| {
        open_beta();
        assert_eq!(buy(100 * TAO), 100 * TAO);
        assert_eq!(rate_now(), RATE_SCALE);

        // The stake earns at two validators. Nothing changes until someone claims it.
        accrue_root(BETA, V1, 6 * TAO);
        accrue_root(BETA, V2, 4 * TAO);
        assert_eq!((staked(), rate_now()), (100 * TAO, RATE_SCALE));

        // Anyone claims it for the basket. The claim stakes it where it was earned.
        harvest(V1);
        System::assert_last_event(
            Event::BasketHarvested {
                basket: BETA,
                validator: V1,
                tao: (6 * TAO).into(),
            }
            .into(),
        );
        harvest(V2);
        assert_eq!(stakes(), [46 * TAO, 34 * TAO, 20 * TAO, 10 * TAO]);

        // The index has none of the 10 TAO yet. A buyer who comes now pays one TAO a
        // share, as the first did, and gets no part of what the first earned.
        assert_eq!(rate_now(), RATE_SCALE);
        assert_eq!(buy(100 * TAO), 100 * TAO);
        assert_eq!(staked(), 210 * TAO);

        // Half a period later half of it is in the index, and after a period all of it.
        pass_blocks(BASKET_PERIOD / 2);
        assert_eq!(rate_now(), rate(205 * TAO, 200 * TAO));
        // A harvest in between locks what it stakes with what is still locked. The index
        // does not move by a harvest, but for rounding against the holders.
        accrue_root(BETA, V3, 2 * TAO);
        harvest(V3);
        let before = rate(205 * TAO, 200 * TAO);
        assert!(rate_now() <= before && before - rate_now() < before / 100_000_000);
        let basket = Baskets::<Test>::get(BETA).unwrap();
        assert!(Rails::basket_locked(&basket).abs_diff(7 * TAO) <= 1);
        // The merged lock ends after what is left of both, weighted: 5 TAO with half a
        // period left and 2 TAO with a whole one. The old part is not held for longer.
        let left = BASKET_PERIOD - (System::block_number() as u32 - basket.locked_at);
        assert_eq!(
            left,
            (5 * BASKET_PERIOD / 2 + 2 * BASKET_PERIOD).div_ceil(7)
        );
        pass_blocks(BASKET_PERIOD);
        assert_eq!(rate_now(), rate(212 * TAO, 200 * TAO));
        assert!(rate_now() > RATE_SCALE * 105 / 100);

        // A claim of nothing changes nothing: at a validator of the basket, and at one
        // where the basket never staked.
        let before = Baskets::<Test>::get(BETA).unwrap();
        harvest(V4);
        harvest(V5);
        assert_eq!(Baskets::<Test>::get(BETA).unwrap(), before);
        assert_eq!((stake_at(V5), idle()), (0, 0));

        // The number of shares stood still while the stake earned.
        assert_eq!(shares(), 200 * TAO);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- what clients read

#[test]
fn a_client_reads_the_baskets_with_their_validators_names() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = settled(SpokeAsset::Stable, 4_000 * UNIT, to_basket());
        let views = Rails::baskets_of(BASE);
        assert_eq!(views.len(), 1);
        let view = &views[0];
        assert_eq!(view.basket, BETA);
        assert_eq!(view.name, name());
        assert_eq!(view.symbol, symbol());
        assert_eq!(view.token, Some(token()));
        assert_eq!(view.cap, TaoBalance::from(10_000 * TAO));
        assert_eq!(view.held, TaoBalance::from(staked() + idle()));
        assert_eq!(view.rate, Rails::basket_rate(BETA).unwrap());
        assert_eq!(view.status, BasketStatus::Open);
        assert_eq!(
            view.validators
                .iter()
                .map(|validator| (validator.validator.clone(), validator.staked))
                .collect::<Vec<_>>(),
            [V1, V2, V3, V4]
                .map(|validator| (validator.clone(), TaoBalance::from(stake_at(validator))))
                .to_vec()
        );
        assert!(
            view.validators
                .iter()
                .all(|validator| validator.name == b"Validator".to_vec())
        );
        assert_eq!(view.validators[0].weight, Permill::from_percent(40));
        assert!(minted != 0);

        // A bridge without the basket's token sees it, not listed.
        assert_eq!(
            Rails::baskets_of(ETHEREUM)[0].status,
            BasketStatus::NotListed
        );
        assert_eq!(Rails::baskets_of(ETHEREUM)[0].token, None);
    });
}

// ---------------------------------------------------------------- sales

#[test]
fn shares_sell_for_tao_for_tusd_and_for_the_stablecoin() {
    new_test_ext().execute_with(|| {
        open_beta();
        // Bought with the stablecoin, so that the bridge has the stablecoin to pay.
        let minted = settled(SpokeAsset::Stable, 40_000 * UNIT, to_basket());
        flush();
        let part = minted / 4;
        let basket = Rails::basket_account(BETA);

        // What a sale unstakes at each validator: its part of the stake there, and the
        // first validator, which has the most, also what rounding left.
        let unstaked = |before: [u64; 4], tao: u64| {
            let total: u64 = before.iter().sum();
            let mut legs = before
                .map(|stake| (u128::from(tao) * u128::from(stake) / u128::from(total)) as u64);
            legs[0] += tao - legs.iter().sum::<u64>();
            [0, 1, 2, 3].map(|i| before[i] - legs[i])
        };

        // 1. Canonical TAO on the spoke: shares of the TAO vault, which stakes the TAO on
        // root. Its first stake keeps the existential deposit in its account.
        let before = stakes();
        let tao_shares = sell(part, Destination::Tao { to: wallet() });
        assert_eq!(tao_shares, part - EXISTENTIAL_DEPOSIT);
        assert_eq!(stakes(), unstaked(before, part));
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Tao,
                to: wallet(),
                amount: tao_shares,
                order: Some(1),
                refund: false,
                rate: Rails::tao_rate(),
                order_limit: 0,
                coin: 0,
            }
        );

        // 2. TAO at an account on Bittensor.
        let before = (stakes(), Balances::free_balance(BOB));
        assert_eq!(sell(part, Destination::NativeTao { to: BOB }), part);
        assert_eq!(stakes(), unstaked(before.0, part));
        assert_eq!(
            Balances::free_balance(BOB),
            before.1 + TaoBalance::from(part)
        );

        // 3. tUSD at an account on Bittensor: the TAO is sold in the canonical pool.
        let quote: u64 = Pool::quote_tao_for_tusd(part.into()).unwrap().into();
        assert_eq!(sell(part, Destination::NativeTusd { to: BOB }), quote);
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(quote));

        // 4. The stablecoin on the spoke, for the shares that are left.
        let last = minted - 3 * part;
        let quote: u64 = Pool::quote_tao_for_tusd(last.into()).unwrap().into();
        let paid = sell(
            last,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );
        // Whole units of the stablecoin: one is a thousand of the hub's units.
        assert_eq!(paid, quote - quote % 1_000);
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Stable,
                to: wallet(),
                amount: paid,
                order: Some(4),
                refund: false,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );

        // Every share is sold, and every TAO of the basket is unstaked.
        assert_eq!((shares(), staked()), (0, 0));
        assert_eq!(BasketSupply::<Test>::get(BETA, BASE), 0);
        assert_eq!(
            Balances::free_balance(basket),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        // A spoke cannot sell shares that the hub never let it mint.
        assert_ok!(execute(order(
            SpokeAsset::Basket(BETA),
            1,
            Destination::Tao { to: wallet() }
        )));
        assert!(matches!(
            Receipts::<Test>::get(BASE, 5).unwrap().outcome,
            Outcome::Rejected { .. }
        ));
        assert_invariants();
    });
}

#[test]
fn a_sale_pays_what_the_stake_earned() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = buy(100 * TAO);
        accrue_root(BETA, V1, 10 * TAO);
        harvest(V1);
        pass_blocks(BASKET_PERIOD);

        // Half of the shares are worth half of 110 TAO, less what rounding keeps for the
        // basket and the part of the earnings that belongs to the shares nobody holds.
        let paid = sell(minted / 2, Destination::NativeTao { to: BOB });
        assert!(paid > 55 * TAO - 100_000 && paid <= 55 * TAO, "{paid}");
        assert_eq!(staked(), 110 * TAO - paid);
        assert_invariants();
    });
}

/// The sale of a basket's last shares takes all that the basket holds: what the virtual
/// shares divide and what a harvest still locks. The next buyer buys into an empty basket
/// at one TAO a share.
#[test]
fn the_last_sale_of_a_basket_takes_all_it_holds() {
    new_test_ext().execute_with(|| {
        open_beta();
        let first = buy(100 * TAO);
        let second = buy(10 * TAO);
        accrue_root(BETA, V1, 10 * TAO);
        harvest(V1);
        pass_blocks(1);
        let locked = || Rails::basket_locked(&Baskets::<Test>::get(BETA).unwrap());
        assert!(locked() > 0);

        // A sale that leaves shares behind takes no part of what the harvest locks.
        let index = Rails::basket_totals(BETA).unwrap().0;
        let paid = sell(first, Destination::NativeTao { to: BOB });
        assert!(paid <= alpha_for_shares(first, index, first + second).unwrap());
        assert!(locked() > 0);

        // The last sale takes the rest, the locked part with it.
        let all = staked() + idle();
        assert!(all > second + 5 * TAO);
        assert_eq!(sell(second, Destination::NativeTao { to: BOB }), all);
        assert_eq!((staked(), idle(), shares(), locked()), (0, 0, 0, 0));
        assert_eq!(Rails::basket_totals(BETA), Some((0, 0)));
        assert_invariants();

        // The next buyer buys at one TAO a share and finds nothing to share in.
        assert_eq!(buy(10 * TAO), 10 * TAO);
        pass_blocks(BASKET_PERIOD);
        assert_eq!(rate_now(), RATE_SCALE);
        assert_invariants();
    });
}

#[test]
fn a_small_sale_is_unstaked_where_the_most_is_staked() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);

        // 9,000,000 rao in proportion would be 3.6, 2.7, 1.8 and 0.9 million. A part of
        // less than 2 million cannot be unstaked on its own: the first validator, which
        // has the most, gives the last two parts.
        assert_eq!(
            sell(9_000_000, Destination::NativeTao { to: BOB }),
            9_000_000
        );
        assert_eq!(
            stakes(),
            [
                40 * TAO - 6_300_000,
                30 * TAO - 2_700_000,
                20 * TAO,
                10 * TAO
            ]
        );

        // Less than the least stake cannot be unstaked on its own. The first validator
        // unstakes the least stake, the sale is paid what its shares are worth, and the
        // rest stays in the basket's account, where it counts for the basket.
        let half = MIN_ROOT_STAKE / 2;
        let before = (stake_at(V1), rate_now());
        assert_eq!(sell(half, Destination::NativeTao { to: BOB }), half);
        assert_eq!(stake_at(V1), before.0 - MIN_ROOT_STAKE);
        assert_eq!(idle(), half);
        assert_eq!(rate_now(), before.1);
        // The next sale is paid from what is idle first: no validator unstakes for it.
        let before = stakes();
        assert_eq!(sell(half, Destination::NativeTao { to: BOB }), half);
        assert_eq!((stakes(), idle()), (before, 0));
        assert_invariants();
    });
}

/// An unstake that leaves less than the smallest nomination at a validator pays that rest
/// out too. The sale gets what its shares are worth and no more.
#[test]
fn what_an_unstake_frees_beyond_the_sale_stays_with_the_basket() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = buy(100 * TAO);
        let bob = Balances::free_balance(BOB);

        // All but 10,000,000 rao of the shares. In proportion, the validators would keep
        // 4, 3, 2 and 1 million: less than the smallest nomination, so all of it leaves.
        let most = minted - 10_000_000;
        assert_eq!(sell(most, Destination::NativeTao { to: BOB }), most);
        assert_eq!(Balances::free_balance(BOB), bob + TaoBalance::from(most));
        assert_eq!((staked(), idle()), (0, 10_000_000));
        // The shares that are left are worth what they were: the rest is theirs.
        assert_eq!((shares(), rate_now()), (10_000_000, RATE_SCALE));
        assert_eq!(Baskets::<Test>::get(BETA).unwrap().booked, 0.into());

        // A purchase is staked as before, and what is idle waits for a rebalance.
        assert_eq!(buy(100 * TAO), 100 * TAO);
        assert_eq!(stakes(), [40 * TAO, 30 * TAO, 20 * TAO, 10 * TAO]);
        assert_eq!((idle(), rate_now()), (10_000_000, RATE_SCALE));
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        // It is staked as a purchase of that much: 4, 3, 2 and 1 million by the weights,
        // and the last million, too little to stake on its own, with the part before it.
        assert_eq!(
            stakes(),
            [
                40 * TAO + 4_000_000,
                30 * TAO + 3_000_000,
                20 * TAO + 3_000_000,
                10 * TAO
            ]
        );
        assert_eq!((idle(), rate_now()), (0, RATE_SCALE));
        System::assert_last_event(
            Event::BasketRebalanced {
                basket: BETA,
                moved: 10_000_000.into(),
            }
            .into(),
        );
        assert_invariants();
    });
}

/// A gift to the basket's account, of stake or of TAO, is a gift to the holders.
#[test]
fn a_gift_to_the_basket_raises_what_a_share_is_worth() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = buy(100 * TAO);

        give_root_stake(BETA, V1, 5 * TAO);
        assert_eq!(rate_now(), rate(105 * TAO, 100 * TAO));
        fund_tao(Rails::basket_account(BETA), 5 * TAO);
        assert_eq!(rate_now(), rate(110 * TAO, 100 * TAO));
        assert_eq!((shares(), idle()), (minted, 5 * TAO));

        // A buyer pays the higher rate, and a seller is paid it.
        let bought = buy(11 * TAO);
        assert!(bought.abs_diff(10 * TAO) < 10_000, "{bought}");
        let paid = sell(bought, Destination::NativeTao { to: BOB });
        assert!(paid <= 11 * TAO && paid > 11 * TAO - 100, "{paid}");
        assert_invariants();
    });
}

/// The staking pallet keeps the stake at a validator in shares. A position can read a few
/// rao lower after other accounts staked or unstaked there, and an unstake can free a rao
/// less than it was asked for. Neither stops a basket.
#[test]
fn the_rounding_of_the_staking_pallet_does_not_stop_a_basket() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = buy(100 * TAO);
        flush();

        // Three rao less at the first validator: the shares are worth that much less,
        // and the basket trades on.
        round_root_stake_down(BETA, V1, 3);
        assert_eq!(rate_now(), rate(100 * TAO - 3, minted));
        assert!(buy(10 * TAO) >= 10 * TAO);
        flush();
        assert_eq!(Baskets::<Test>::get(BETA).unwrap().booked, staked().into());

        // Each unstake frees one rao less than it was asked for. A sale unstakes at four
        // validators: it is paid four rao less than its shares are worth, and those rao
        // stay staked for the others.
        RootUnstakeRounding::put(1);
        let worth = (u128::from(minted / 2) * rate_now() / RATE_SCALE) as u64;
        let before = staked();
        let paid = sell(minted / 2, Destination::NativeTao { to: BOB });
        assert!(paid < worth && worth - paid <= 5, "{paid} {worth}");
        assert_eq!(staked() + idle(), before - paid);
        RootUnstakeRounding::kill();

        // One part in 10,000 is the most that rounding may take between two steps of the
        // hub. More than that is not rounding: the basket stops.
        let most = BASKET_STAKE_TOLERANCE.mul_ceil(staked());
        round_root_stake_down(BETA, V1, most);
        assert!(buy(10 * TAO) > 0);
        flush();
        round_root_stake_down(BETA, V1, BASKET_STAKE_TOLERANCE.mul_ceil(staked()) + 1);
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, to_basket()),
            Error::<Test>::BasketImpaired.into()
        );
    });
}

/// The swap of a hotkey tells the hub at once: the basket follows its validator in the
/// same swap, without waiting for the walk, and the blocklist follows it too.
#[test]
fn a_basket_follows_a_hotkey_swap_at_once_with_its_blocklist() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        walk();
        let basket = opened(V1);
        assert_eq!(
            Rails::basket_of_account(&Rails::basket_account(basket)),
            Some(basket)
        );
        assert_eq!(Rails::basket_of_account(&V1), None);
        crate::BasketBlocklist::<Test>::insert(V1, ());

        swap_root_hotkey(basket, V1, V9);
        Rails::on_root_hotkey_swap(&Rails::basket_account(basket), &V1, &V9);
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V9), Some(basket));
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V1), None);
        assert_eq!(
            Baskets::<Test>::get(basket).unwrap().validators[0].validator,
            V9
        );
        assert!(crate::BasketBlocklist::<Test>::contains_key(V9));
        assert!(!crate::BasketBlocklist::<Test>::contains_key(V1));
        // An account that is no basket's changes nothing.
        Rails::on_root_hotkey_swap(&BOB, &V9, &V1);
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V9), Some(basket));
    });
}

/// Stake on root does not move by itself. A validator that swaps its hotkey takes the
/// basket's stake to the new hotkey, and the new hotkey takes the validator's uid on root.
/// Until the walk sees it there, the shares would be priced without that stake: the
/// basket takes no order. Then the basket follows its validator.
#[test]
fn a_basket_follows_its_validator_to_a_new_hotkey() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        walk();
        let basket = opened(V1);
        open_portal_code();
        walk();
        flush();
        fund_tao(Rails::basket_account(basket), EXISTENTIAL_DEPOSIT);
        let to_this = || Destination::Basket {
            basket,
            to: wallet(),
        };
        let minted = settled(SpokeAsset::Stable, 400 * UNIT, to_this());
        let staked_at =
            |validator: AccountId| RootStaked::get((Rails::basket_account(basket), validator));
        let held = staked_at(V1);
        assert_eq!(held, minted);

        swap_root_hotkey(basket, V1, V9);
        // The basket's validator is not on root under the old hotkey: no purchase.
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, to_this()),
            Error::<Test>::BasketClosed.into()
        );
        let impaired = || Error::<Test>::BasketImpaired;
        assert_eq!(
            refunded(
                SpokeAsset::Basket(basket),
                minted / 2,
                Destination::NativeTao { to: BOB }
            ),
            impaired().into()
        );
        flush();

        // The walk finds the new hotkey at the uid of the old one, with the basket's stake
        // at it: the basket follows. It opens no other basket, and tells the spokes.
        walk();
        System::assert_has_event(
            Event::BasketFollowedHotkey {
                basket,
                from: V1,
                to: V9,
            }
            .into(),
        );
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V9), Some(basket));
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V1), None);
        assert_eq!(Baskets::<Test>::iter().count(), 1);
        assert_eq!(
            Baskets::<Test>::get(basket).unwrap().validators[0].validator,
            V9
        );
        assert!(flush().iter().any(|sent| matches!(
            &sent.message,
            Message::BasketComposition { basket: of, .. } if *of == basket
        )));

        // The basket trades again, and a share is worth what it was.
        assert_eq!(Rails::basket_rate(basket), Some(RATE_SCALE));
        assert_eq!(
            settled(
                SpokeAsset::Basket(basket),
                minted / 2,
                Destination::NativeTao { to: BOB }
            ),
            minted / 2
        );
        assert_eq!(staked_at(V9), held - minted / 2);
        assert!(settled(SpokeAsset::Stable, 400 * UNIT, to_this()) > 0);
        assert_invariants();
    });
}

/// A new hotkey at a uid is the old validator's only if that validator left root and the
/// basket's stake went with it. A validator that took the uid of one that left is another
/// validator: it gets its own basket, and the old one is left to sales.
#[test]
fn a_new_validator_at_the_uid_of_one_that_left_gets_its_own_basket() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        walk();
        let first = opened(V1);
        register_root_validator_at(0, V2);
        walk();
        let second = opened(V2);
        assert_ne!(first, second);
        assert_eq!(
            Baskets::<Test>::get(first).unwrap().validators[0].validator,
            V1
        );
        let record = Baskets::<Test>::get(first).unwrap();
        assert!(!Rails::basket_takes_purchases(first, &record));
    });
}

// ---------------------------------------------------------------- refunds

#[test]
fn an_order_below_its_minimum_is_undone_and_refunded() {
    new_test_ext().execute_with(|| {
        open_beta();
        let refund_of = |source: SpokeAsset, amount: u64, nonce: u64| Message::Credit {
            asset: source,
            to: payer(),
            amount,
            order: Some(nonce),
            refund: true,
            rate: 0,
            order_limit: 0,
            coin: 0,
        };
        let slipped = Outcome::Refunded {
            error: Error::<Test>::SlippageExceeded.into(),
        };

        // A purchase that asks for more shares than 400 dollars buy.
        let mut dear = order(SpokeAsset::Stable, 400 * UNIT, to_basket());
        dear.min_out = 2 * TAO;
        assert_ok!(execute(dear));
        assert_eq!(Receipts::<Test>::get(BASE, 0).unwrap().outcome, slipped);
        assert_eq!((shares(), staked(), outstanding(BASE)), (0, 0, 0));
        assert_eq!(
            flush()[0].message,
            refund_of(SpokeAsset::Stable, 400 * UNIT, 0)
        );

        // A sale that asks for more of the stablecoin than the shares are worth.
        let minted = settled(SpokeAsset::Stable, 400 * UNIT, to_basket());
        flush();
        let before = (stakes(), shares(), outstanding(BASE));
        let mut dear = order(
            SpokeAsset::Basket(BETA),
            minted,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );
        dear.min_out = 400 * UNIT;
        assert_ok!(execute(dear));
        assert_eq!(Receipts::<Test>::get(BASE, 2).unwrap().outcome, slipped);
        // The stake is where it was, and the spoke mints the shares back.
        assert_eq!((stakes(), shares(), outstanding(BASE)), before);
        assert_eq!(BasketSupply::<Test>::get(BETA, BASE), minted);
        assert_eq!(
            flush()[0].message,
            refund_of(SpokeAsset::Basket(BETA), minted, 2)
        );

        // A sale after its deadline: the clock reads 1,000 seconds.
        let mut late = order(
            SpokeAsset::Basket(BETA),
            minted,
            Destination::Tao { to: wallet() },
        );
        late.deadline = 999;
        assert_ok!(execute(late));
        assert_eq!(
            Receipts::<Test>::get(BASE, 3).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::Expired.into()
            }
        );
        assert_eq!((stakes(), shares()), (before.0, before.1));

        // Shares of a basket are not sold for the same basket, and none are bought for
        // the zero address or before the token is listed on the spoke.
        assert_eq!(
            refunded(SpokeAsset::Basket(BETA), minted, to_basket()),
            Error::<Test>::InvalidRoute.into()
        );
        let nowhere = Destination::Basket {
            basket: BETA,
            to: H160::zero(),
        };
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, nowhere),
            Error::<Test>::InvalidRoute.into()
        );
        let unknown = Destination::Basket {
            basket: 8,
            to: wallet(),
        };
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, unknown),
            Error::<Test>::BasketUnknown.into()
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- caps

#[test]
fn the_caps_of_a_validator_bound_what_is_staked_there() {
    new_test_ext().execute_with(|| {
        // The first validator holds 50 TAO at most, the others 100, 40 and 20.
        open_with(list(vec![
            constituent(V1, 40, 60, 50),
            constituent(V2, 30, 50, 100),
            constituent(V3, 20, 40, 40),
            constituent(V4, 10, 30, 20),
        ]));

        // 200 TAO by the weights would be 80, 60, 40 and 20. The first takes 50, and
        // the second, which has room, the 30 that the first could not take.
        buy(200 * TAO);
        assert_eq!(stakes(), [50 * TAO, 90 * TAO, 40 * TAO, 20 * TAO]);

        // The second has room for 10 more, and the others for none. A purchase of 5
        // goes there, and a purchase of 20 is refused and refunded.
        buy(5 * TAO);
        assert_eq!(stakes(), [50 * TAO, 95 * TAO, 40 * TAO, 20 * TAO]);
        let before = (stakes(), shares());
        assert_eq!(
            refunded(SpokeAsset::Stable, 8_000 * UNIT, to_basket()),
            Error::<Test>::BasketFull.into()
        );
        assert_eq!((stakes(), shares()), before);
        assert_invariants();
    });
}

#[test]
fn the_largest_share_of_a_validator_bounds_what_is_staked_there() {
    new_test_ext().execute_with(|| {
        // Two validators: the first may be 60 percent of the basket at most.
        open_with(list(vec![
            constituent(V1, 50, 60, 1_000),
            constituent(V2, 50, 100, 10),
        ]));

        // 20 TAO: 10 each. Then the second is full, and the first takes what its share
        // allows: 60 percent of the whole after the purchase.
        buy(20 * TAO);
        assert_eq!((stake_at(V1), stake_at(V2)), (10 * TAO, 10 * TAO));
        buy(5 * TAO);
        assert_eq!((stake_at(V1), stake_at(V2)), (15 * TAO, 10 * TAO));
        // 16 of 26 would be more than 60 percent.
        let before = shares();
        fund_tao(ALICE, 2 * TAO);
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tao,
                TAO,
                to_basket(),
                0
            ),
            Error::<Test>::BasketFull
        );
        assert_eq!(shares(), before);
        assert_invariants();
    });
}

#[test]
fn a_basket_holds_no_more_than_its_cap() {
    new_test_ext().execute_with(|| {
        open_beta();
        assert_ok!(Rails::set_basket_cap(
            RuntimeOrigin::root(),
            BETA,
            (150 * TAO).into()
        ));
        System::assert_last_event(
            Event::BasketCapSet {
                basket: BETA,
                cap: (150 * TAO).into(),
            }
            .into(),
        );
        buy(100 * TAO);

        // About 99 TAO more would make 199.
        assert_eq!(
            refunded(SpokeAsset::Stable, 40_000 * UNIT, to_basket()),
            Error::<Test>::BasketCapExceeded.into()
        );
        buy(50 * TAO);
        assert_eq!(staked(), 150 * TAO);
        // The cap bounds purchases. What the stake earns is not refused.
        accrue_root(BETA, V1, 10 * TAO);
        harvest(V1);
        assert_eq!(staked(), 160 * TAO);
        assert_invariants();
    });
}

#[test]
fn the_limits_of_the_chain_bound_each_basket() {
    new_test_ext().execute_with(|| {
        open_beta();
        let set = |basket_hourly: u64, basket_cap: u64| {
            assert_ok!(Rails::set_bridge_limits(
                RuntimeOrigin::root(),
                BASE_CHAIN,
                ChainLimits {
                    basket_hourly: (basket_hourly * UNIT).into(),
                    basket_cap: (basket_cap * UNIT).into(),
                    ..WIDE_LIMITS
                }
            ));
            flush();
        };
        let room =
            |direction| u64::from(Rails::basket_limit_available(BASE_CHAIN, BETA, direction));

        // The chain may have 30,000 dollars of one basket outstanding. A TAO counts for
        // 400 dollars: about 49.7 TAO of shares are within the cap, and twice that not.
        set(1_000_000, 30_000);
        let minted = settled(SpokeAsset::Stable, 20_000 * UNIT, to_basket());
        assert_eq!(
            refunded(SpokeAsset::Stable, 20_000 * UNIT, to_basket()),
            Error::<Test>::BasketCapExceeded.into()
        );
        assert_eq!(shares(), minted);

        // Each basket has an hourly rate on the chain, for each direction. The purchase
        // above used 20,000 dollars of both: it came in, and its shares went out.
        set(25_000, 1_000_000);
        assert_eq!(room(Direction::Inbound), 5_000 * UNIT);
        assert_eq!(room(Direction::Outbound), 5_000 * UNIT);
        assert_eq!(
            refunded(SpokeAsset::Stable, 20_000 * UNIT, to_basket()),
            Error::<Test>::RateLimited.into()
        );
        // A sale counts for the basket too: 5,000 dollars of shares, and no more.
        flush();
        let worth_6000 = 15 * TAO;
        assert_eq!(
            refunded(
                SpokeAsset::Basket(BETA),
                worth_6000,
                Destination::NativeTao { to: BOB }
            ),
            Error::<Test>::RateLimited.into()
        );
        sell(12 * TAO, Destination::NativeTao { to: BOB });
        assert_eq!(room(Direction::Inbound), 200 * UNIT);
        // The window gives back what it admitted over an hour.
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(room(Direction::Inbound), 25_000 * UNIT);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- the rebalance

#[test]
fn anyone_rebalances_a_basket_once_in_a_basket_period() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);
        accrue_root(BETA, V4, 30 * TAO);
        harvest(V4);
        assert_eq!(stakes(), [40 * TAO, 30 * TAO, 20 * TAO, 40 * TAO]);

        // The basket was opened less than a period ago.
        assert_noop!(
            Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA),
            Error::<Test>::RebalanceTooSoon
        );
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));

        // 40, 30, 20 and 10 percent of 130: 27 TAO moved from the last to the others.
        assert_eq!(stakes(), [52 * TAO, 39 * TAO, 26 * TAO, 13 * TAO]);
        System::assert_last_event(
            Event::BasketRebalanced {
                basket: BETA,
                moved: (27 * TAO).into(),
            }
            .into(),
        );
        // No share was minted or burned, and nothing rests in the basket's account.
        assert_eq!(shares(), 100 * TAO);
        assert_eq!(
            Balances::free_balance(Rails::basket_account(BETA)),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );

        assert_noop!(
            Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA),
            Error::<Test>::RebalanceTooSoon
        );
        // A basket at its weights has nothing to move.
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(ALICE), BETA));
        assert_eq!(stakes(), [52 * TAO, 39 * TAO, 26 * TAO, 13 * TAO]);
        assert_invariants();
    });
}

#[test]
fn a_validator_that_leaves_takes_no_stake_with_it() {
    new_test_ext().execute_with(|| {
        // The fourth validator's weight is zero: it is on its way out.
        open_with(on_the_way_out());
        buy(100 * TAO);
        // A little stake is at the fourth validator, taken from the first.
        let basket = Rails::basket_account(BETA);
        let dust = MIN_ROOT_STAKE / 2;
        RootStaked::insert((basket.clone(), V4), dust);
        RootStaked::insert((basket, V1), 50 * TAO - dust);

        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));

        // What was left at the fourth is too little to move to another validator. All
        // that is staked at a validator can always be unstaked: it is idle in the
        // basket's account now, and counts for the basket. The fourth is gone, and no rao
        // with it.
        assert_eq!(stakes(), [50 * TAO - dust, 30 * TAO, 20 * TAO, 0]);
        assert_eq!(Baskets::<Test>::get(BETA).unwrap().validators.len(), 3);
        assert_eq!((staked() + idle(), rate_now()), (100 * TAO, RATE_SCALE));

        // Too little to stake on its own, it waits. When there is enough, a rebalance
        // stakes it at the validator that is furthest below its weight.
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        assert_eq!(idle(), dust);
        fund_tao(Rails::basket_account(BETA), MIN_ROOT_STAKE);
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        assert_eq!(stakes(), [50 * TAO + MIN_ROOT_STAKE, 30 * TAO, 20 * TAO, 0]);
        assert_eq!(idle(), 0);
        assert_invariants();
    });
}

#[test]
fn a_rebalance_that_loses_more_than_the_limit_changes_nothing() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);
        accrue_root(BETA, V4, 30 * TAO);
        harvest(V4);
        pass_blocks(BASKET_PERIOD);

        // Root loses nothing on a stake. If it ever lost one percent, a rebalance
        // would fail as a whole: the limit is half a percent of what moves.
        RootStakeLoss::put(10_000);
        assert_noop!(
            Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA),
            Error::<Test>::RebalanceSlippage
        );
        assert_eq!(stakes(), [40 * TAO, 30 * TAO, 20 * TAO, 40 * TAO]);

        // A loss within the limit goes through.
        RootStakeLoss::put(4_000);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        let lost = 130 * TAO - staked();
        assert_eq!(lost, Permill::from_parts(4_000) * (27 * TAO));
    });
}

/// A validator leaves the list when its stake is gone. What the basket earned there and
/// nobody claimed is still the basket's: a harvest claims it at a validator that is not
/// in the list. The claim stakes it there, where it would not count, so the hub takes it
/// to the basket's account in the same step.
#[test]
fn what_a_basket_earned_at_a_validator_that_left_is_harvested() {
    new_test_ext().execute_with(|| {
        open_with(on_the_way_out());
        buy(100 * TAO);
        accrue_root(BETA, V4, 3 * TAO);
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));

        // The fourth validator left with no stake. Nobody claimed the 3 TAO.
        assert_eq!(stakes(), [50 * TAO, 30 * TAO, 20 * TAO, 0]);
        assert_eq!(Baskets::<Test>::get(BETA).unwrap().validators.len(), 3);
        let earned_there = || RootEarned::get((Rails::basket_account(BETA), V4));
        assert_eq!((earned_there(), rate_now()), (3 * TAO, RATE_SCALE));

        // Anyone harvests there. Nothing stays staked at the validator: the 3 TAO are in
        // the basket's account.
        harvest(V4);
        System::assert_last_event(
            Event::BasketHarvested {
                basket: BETA,
                validator: V4,
                tao: (3 * TAO).into(),
            }
            .into(),
        );
        assert_eq!((earned_there(), stake_at(V4)), (0, 0));
        assert_eq!((staked(), idle()), (100 * TAO, 3 * TAO));

        // They enter the index over one basket period, as after any harvest, and the
        // next rebalance stakes them by the weights.
        assert_eq!(rate_now(), RATE_SCALE);
        pass_blocks(BASKET_PERIOD);
        assert_eq!(rate_now(), rate(103 * TAO, 100 * TAO));
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        assert_eq!((staked(), idle()), (103 * TAO, 0));
        assert_eq!(
            stakes(),
            [
                51 * TAO + TAO / 2,
                30 * TAO + 9 * TAO / 10,
                20 * TAO + 6 * TAO / 10,
                0
            ]
        );

        // A gift of stake at the validator that left is not in the basket's count. A
        // harvest there takes it to the basket's account too.
        give_root_stake(BETA, V4, 2 * TAO);
        assert_eq!((staked() - stake_at(V4), idle()), (103 * TAO, 0));
        harvest(V4);
        assert_eq!((stake_at(V4), idle()), (0, 2 * TAO));
        assert_invariants();
    });
}

/// A claim can fail. The harvest then changes nothing, and its caller pays for what the
/// claim did until it failed.
#[test]
fn a_harvest_whose_claim_fails_changes_nothing() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);
        let vault = Rails::basket_account(BETA);
        // The basket earned at a validator of its list, and is owed at one that is not.
        accrue_root(BETA, V1, 5 * TAO);
        accrue_root(BETA, V5, 2 * TAO);
        let own = <Test as crate::Config>::WeightInfo::harvest_basket();
        let until_it_failed = Weight::from_parts(CLAIM_WEIGHT / 2, 0);

        // At the validator that is not in the list, the hub did not get to its unstake.
        for (validator, earned) in [(V1, 5 * TAO), (V5, 2 * TAO)] {
            let owed = || RootEarned::get((vault.clone(), validator.clone()));
            RootClaimFails::insert(validator.clone(), ());
            let before = (Baskets::<Test>::get(BETA).unwrap(), staked(), idle());
            let failure =
                Rails::harvest_basket(RuntimeOrigin::signed(BOB), BETA, validator.clone())
                    .unwrap_err();
            assert_eq!(failure.error, CLAIM_FAILS);
            assert_eq!(failure.post_info.actual_weight, Some(own + until_it_failed));
            // The mock's claim takes what was earned before it fails. All of it is back.
            assert_eq!(owed(), earned);
            assert_eq!(
                (Baskets::<Test>::get(BETA).unwrap(), staked(), idle()),
                before
            );

            // The claim works again.
            RootClaimFails::remove(validator.clone());
            harvest(validator.clone());
            assert_eq!(owed(), 0);
        }
        // What was earned at the validator of the list is staked there. What was owed at
        // the other is in the basket's account.
        assert_eq!((staked(), stake_at(V5), idle()), (105 * TAO, 0, 2 * TAO));
        assert_invariants();
    });
}

/// A claim of the staking pallet uses up all that a staker earned at a validator, and
/// pays nothing for the parts of it that are too small to sell. A small claim is mostly
/// such parts. Anyone can send a harvest. So a harvest at a validator of the list that
/// uses up what the basket earned there brings at least the least for one, or it changes
/// nothing. What the basket earned at a validator that left the list is claimed at any
/// size: the basket earns no more there.
#[test]
fn a_harvest_brings_at_least_the_least_or_changes_nothing() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);
        let vault = Rails::basket_account(BETA);
        let owed = |validator: AccountId| RootEarned::get((vault.clone(), validator));
        let state = || (Baskets::<Test>::get(BETA).unwrap(), staked(), idle());
        let own = <Test as crate::Config>::WeightInfo::harvest_basket();
        let claim = Weight::from_parts(CLAIM_WEIGHT, 0);

        // One rao less than the least.
        accrue_root(BETA, V1, MIN_HARVEST - 1);
        let before = state();
        let failure = Rails::harvest_basket(RuntimeOrigin::signed(BOB), BETA, V1).unwrap_err();
        assert_eq!(failure.error, Error::<Test>::HarvestTooSmall.into());
        // The claim ran, and its caller pays for it.
        assert_eq!(failure.post_info.actual_weight, Some(own + claim));
        // The claim is undone: the basket is still owed all of it.
        assert_eq!(owed(V1), MIN_HARVEST - 1);
        assert_eq!(state(), before);

        // With one rao more, the harvest brings the least.
        accrue_root(BETA, V1, 1);
        harvest(V1);
        assert_eq!(owed(V1), 0);
        assert_eq!(staked(), 100 * TAO + MIN_HARVEST);

        // A claim that the staking pallet does not carry out uses up nothing. The
        // harvest succeeds and changes nothing.
        let before = state();
        harvest(V2);
        assert_eq!(state(), before);

        // A claim can use up what the basket earned and bring nothing for it: the
        // validator's fund holds only what no pool can buy. That is no harvest either.
        accrue_root(BETA, V3, 5 * TAO);
        RootClaimPaysNothing::insert(V3, ());
        let before = state();
        let failure = Rails::harvest_basket(RuntimeOrigin::signed(BOB), BETA, V3).unwrap_err();
        assert_eq!(failure.error, Error::<Test>::HarvestTooSmall.into());
        assert_eq!(owed(V3), 5 * TAO);
        assert_eq!(state(), before);
        RootClaimPaysNothing::remove(V3);
        harvest(V3);
        assert_eq!((owed(V3), staked()), (0, 105 * TAO + MIN_HARVEST));

        // The basket earns no more at a validator that is not in its list. What it is
        // owed there comes to its account, however little it is.
        accrue_root(BETA, V5, MIN_HARVEST - 1);
        harvest(V5);
        assert_eq!((owed(V5), stake_at(V5), idle()), (0, 0, MIN_HARVEST - 1));
        assert_invariants();
    });
}

// ---------------------------------------------------------------- what the hub refuses

/// A basket is bought with the stablecoin or with TAO, and sold for the stablecoin, TAO
/// or tUSD. No benchmark measures an order that unstakes at eight validators and then
/// stakes or spends again, so the hub takes none.
#[test]
fn a_basket_is_not_traded_for_an_alpha_token_for_credits_or_for_another_basket() {
    new_test_ext().execute_with(|| {
        open_beta();
        open_market(1, "Chutes");
        let minted = buy(100 * TAO);
        flush();
        let no_route: DispatchError = Error::<Test>::InvalidRoute.into();
        let beta = SpokeAsset::Basket(BETA);

        let alpha = Destination::Alpha {
            netuid: netuid(1),
            to: wallet(),
        };
        assert_eq!(refunded(beta, minted / 4, alpha.clone()), no_route);
        let credits = Destination::Credits {
            netuid: netuid(1),
            service: BOB,
            beneficiary: wallet(),
        };
        assert_eq!(refunded(beta, minted / 4, credits), no_route);
        let other = Destination::Basket {
            basket: 8,
            to: wallet(),
        };
        assert_eq!(refunded(beta, minted / 4, other), no_route);

        // Nor does an alpha token buy a basket.
        let bought = settled(SpokeAsset::Stable, 400 * UNIT, alpha);
        flush();
        assert_eq!(
            refunded(SpokeAsset::Alpha(netuid(1)), bought, to_basket()),
            no_route
        );
        // Canonical TAO does.
        let tao = settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        assert_eq!(settled(SpokeAsset::Tao, tao, to_basket()), tao);
        assert_eq!(
            (shares(), staked() + idle()),
            (minted + tao, 100 * TAO + tao)
        );
        assert_invariants();
    });
}

/// A pause is for the case that something is wrong. Nobody moves a basket's stake or
/// sells what it earned while the hub is paused.
#[test]
fn a_paused_hub_harvests_and_rebalances_no_basket() {
    new_test_ext().execute_with(|| {
        open_beta();
        buy(100 * TAO);
        accrue_root(BETA, V1, 5 * TAO);
        pass_blocks(BASKET_PERIOD);
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));

        assert_noop!(
            Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA),
            Error::<Test>::Paused
        );
        assert_eq!(
            Rails::harvest_basket(RuntimeOrigin::signed(BOB), BETA, V1)
                .unwrap_err()
                .error,
            Error::<Test>::Paused.into()
        );
        assert_eq!(staked(), 100 * TAO);

        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        harvest(V1);
        assert_ok!(Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA));
        assert_eq!(staked(), 105 * TAO);
    });
}

/// A sale of a basket unstakes at up to eight validators, and each unstake reads the
/// stake at every hotkey that the basket's account stakes at. So a basket opens only at
/// an account that stakes nowhere: the hub takes another number for it.
#[test]
fn a_basket_opens_only_at_an_account_that_stakes_nowhere() {
    new_test_ext().execute_with(|| {
        for validator in [V1, V2, V3, V4] {
            add_root_validator(validator);
        }
        let open = |basket: u16| {
            Rails::do_open_basket(basket, name(), symbol(), (10_000 * TAO).into(), weights())
        };
        // Someone sent stake to the account of basket 7 before the runtime protected the
        // hub's accounts.
        StakingHotkeys::insert(Rails::basket_account(BETA), 3);
        assert_noop!(open(BETA), Error::<Test>::BasketAccountInUse);
        // Another number is another account.
        assert_ok!(open(8));
    });
}

// ---------------------------------------------------------------- weights

/// Each unstake reads the stake at every hotkey that the vault stakes at. The weight of
/// an order covers that list as it is, and the weight of a rebalance also what the
/// rebalance can add to it.
#[test]
fn the_weight_of_what_unstakes_covers_the_vaults_list_of_hotkeys() {
    new_test_ext().execute_with(|| {
        open_beta();
        // What an order's unstakes read, on top of its benchmark. An attestation that
        // settles an order is weighed for the heaviest route and the longest lists.
        let weight_of = Rails::unstake_walks;
        let walk = |hotkeys: u64| Weight::from_parts(WALK_WEIGHT_PER_HOTKEY * hotkeys, 0);
        let base = weight_of(SpokeAsset::Stable);
        assert_eq!(base, Weight::zero());
        assert_eq!(weight_of(SpokeAsset::Tao), base);
        assert!(
            Rails::attest_weight().all_gte(walk(MOST_STAKING_HOTKEYS) * 16),
            "an attestation covers the longest sale of a basket"
        );

        // A sale of an alpha token unstakes once, at the index hotkey.
        StakingHotkeys::insert(Rails::alpha_vault(), 1);
        assert_eq!(weight_of(SpokeAsset::Alpha(netuid(1))), base + walk(1));
        // The vault of another subnet has its own list: here one with what someone sent
        // to it before the runtime protected the hub's accounts.
        StakingHotkeys::insert(Rails::alpha_vault(), 40);
        assert_eq!(weight_of(SpokeAsset::Alpha(netuid(2))), base + walk(40));

        // A sale of a basket unstakes at up to eight validators. The basket's account is
        // a nominator there: an unstake that leaves too little for a nomination unstakes
        // that rest too, so each can read the list twice.
        StakingHotkeys::insert(Rails::basket_account(BETA), 4);
        assert_eq!(weight_of(SpokeAsset::Basket(BETA)), base + walk(4) * 16);
        // Validators that left can stay in the vault's list: each costs every unstake.
        StakingHotkeys::insert(Rails::basket_account(BETA), 13);
        assert_eq!(weight_of(SpokeAsset::Basket(BETA)), base + walk(13) * 16);

        // A rebalance declares its benchmark, the most stakes and unstakes beyond the
        // moves that the benchmark measures, and the list for each of its unstakes, twice.
        // Before its last unstake the list can be 16 hotkeys longer than when the call
        // was weighed: a purchase in the same batch stakes at the validators of the list
        // in force, and the rebalance itself at those of a new list.
        assert_eq!(
            (
                MAX_REBALANCE_UNSTAKES,
                MAX_REBALANCE_LEGS,
                REBALANCE_LIST_GROWTH
            ),
            (22, 16, 16)
        );
        let benchmark = <Test as crate::Config>::WeightInfo::rebalance_basket();
        let leg = Weight::from_parts(ROOT_LEG_WEIGHT, 0);
        let rebalance = benchmark + leg * 16 + walk(13 + 16) * 44;
        assert_eq!(Rails::rebalance_weight(BETA), rebalance);
        let declared = crate::Call::<Test>::rebalance_basket { basket: BETA }
            .get_dispatch_info()
            .call_weight;
        assert_eq!(declared, rebalance);
        // The staking pallet lets the list of a basket's account grow no further than its
        // cap, so no walk is declared for a longer one.
        StakingHotkeys::insert(Rails::basket_account(BETA), 60);
        assert_eq!(
            Rails::rebalance_weight(BETA),
            benchmark + leg * 16 + walk(MOST_STAKING_HOTKEYS) * 44
        );
        StakingHotkeys::insert(Rails::basket_account(BETA), 13);

        // A harvest declares what the hub does around the claim, the claim, and what
        // follows the claim at a validator that is not in the list: one unstake. Calls
        // before it in a batch can make the list longer, so it declares the longest list
        // that an account can have.
        let bound = leg + walk(MOST_STAKING_HOTKEYS) * 2;
        assert_eq!(Rails::sweep_weight_bound(), bound);
        let declared = crate::Call::<Test>::harvest_basket {
            basket: BETA,
            validator: V1,
        }
        .get_dispatch_info()
        .call_weight;
        let own = <Test as crate::Config>::WeightInfo::harvest_basket();
        let claim = Weight::from_parts(CLAIM_WEIGHT, 0);
        assert_eq!(declared, own + claim + bound);
        // It is charged what it did. At a validator of the list it unstakes nothing. At
        // another it unstakes once, and reads the list as it is.
        let used = |validator: AccountId| {
            Rails::harvest_basket(RuntimeOrigin::signed(BOB), BETA, validator)
                .unwrap()
                .actual_weight
        };
        assert_eq!(used(V1), Some(own + claim));
        assert_eq!(used(V5), Some(own + claim + leg + walk(13) * 2));

        // A rebalance is charged what it did too. One that finds nothing to move is
        // charged its benchmark.
        pass_blocks(BASKET_PERIOD);
        let nothing_moved = Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA).unwrap();
        assert_eq!(nothing_moved.actual_weight, Some(benchmark));
        // One move reads the list once more than the benchmark, and what is idle after
        // a gift is staked at each of the four validators.
        buy(100 * TAO);
        fund_tao(Rails::basket_account(BETA), 10 * TAO);
        // The basket's list says other weights now, as a basket that the admin opened at
        // several validators could have had.
        Baskets::<Test>::mutate(BETA, |record| {
            record.as_mut().unwrap().validators = list(vec![
                constituent(V1, 50, 60, 1_000),
                constituent(V2, 30, 50, 1_000),
                constituent(V3, 10, 40, 1_000),
                constituent(V4, 10, 30, 1_000),
            ])
        });
        pass_blocks(BASKET_PERIOD);
        let one_move = Rails::rebalance_basket(RuntimeOrigin::signed(BOB), BETA).unwrap();
        assert_eq!(stakes(), [55 * TAO, 33 * TAO, 11 * TAO, 11 * TAO]);
        assert_eq!(
            one_move.actual_weight,
            Some(benchmark + walk(13) * 2 + leg * 4)
        );
        assert!(Rails::rebalance_weight(BETA).all_gte(one_move.actual_weight.unwrap()));

        // A purchase of a basket from Bittensor stakes at up to eight validators: it has
        // the weight of the order that does the same and more.
        let exit = |destination: Destination<AccountId>| {
            crate::Call::<Test>::bridge_out {
                bridge: BASE,
                source: NativeAsset::Tao,
                amount: UNIT,
                destination,
                min_out: 0,
            }
            .get_dispatch_info()
            .call_weight
        };
        let heavier = <Test as crate::Config>::WeightInfo::execute_stable_for_basket();
        assert!(exit(to_basket()).all_gte(heavier));
        assert!(exit(to_basket()).all_gte(exit(Destination::Tao { to: wallet() })));
    });
}

// ---------------------------------------------------------------- the validators' baskets

/// The basket of each root validator on Bittensor is a basket of the rails. The hub opens
/// it by itself, under the validator's on-chain name, with all of its stake at that
/// validator.
#[test]
fn the_hub_opens_a_basket_for_each_root_validator() {
    new_test_ext().execute_with(|| {
        IdentityNames::insert(V1, b"Taostats & Co".to_vec());
        IdentityNames::insert(V2, b"Taostats".to_vec());
        IdentityNames::insert(V3, b"\xF0\x9F\x9A\x80".to_vec());
        // An identity with no name.
        IdentityNames::insert(V4, Vec::<u8>::new());
        for validator in [V1, V2, V3, V4, V5] {
            add_root_validator(validator);
        }
        // The walk looks at a few uids in a block.
        walk();
        assert_eq!(Baskets::<Test>::iter().count(), UIDS_PER_BLOCK);
        walk();
        assert_eq!(Baskets::<Test>::iter().count(), 5);
        assert_eq!(
            [V1, V2, V3, V4, V5].map(opened),
            [1, 2, 3, 4, 5],
            "the baskets take numbers in the order of the uids"
        );
        assert_eq!(crate::NextBasketId::<Test>::get(), 6);

        let record = Baskets::<Test>::get(1).unwrap();
        assert_eq!(record.name.to_vec(), b"beta Taostats & Co".to_vec());
        assert_eq!(record.symbol.to_vec(), b"betaTAOSTA".to_vec());
        assert_eq!(record.cap, BasketRules::default().cap);
        assert_eq!(
            record.validators.into_inner(),
            vec![Constituent {
                validator: V1,
                weight: Permill::one(),
                max_share: Permill::one(),
                max_stake: u64::MAX.into(),
            }]
        );
        // A symbol that another basket has takes the basket's number.
        assert_eq!(
            Baskets::<Test>::get(2).unwrap().symbol.to_vec(),
            b"beta2".to_vec()
        );
        // A name with no letter or digit, and no name: the number, and the hotkey.
        assert_eq!(
            Baskets::<Test>::get(3).unwrap().symbol.to_vec(),
            b"beta3".to_vec()
        );
        let unnamed = Baskets::<Test>::get(4).unwrap();
        assert!(unnamed.name.starts_with(b"beta 0x"));
        assert!(unnamed.symbol.starts_with(b"beta"));
        assert!(!unnamed.symbol.starts_with(b"beta0X"));
        assert!(unnamed.symbol.len() <= BASKET_SYMBOL_LENGTH);
        System::assert_has_event(
            Event::BasketOpened {
                basket: 1,
                validator: V1,
                cap: BasketRules::default().cap,
            }
            .into(),
        );

        // Each takes purchases, and sells for TAO what it holds.
        for basket in 1..=5 {
            let record = Baskets::<Test>::get(basket).unwrap();
            assert!(Rails::basket_takes_purchases(basket, &record));
        }
        // The walk goes round and opens nothing twice.
        for _ in 0..4 {
            walk();
        }
        assert_eq!(Baskets::<Test>::iter().count(), 5);
        assert_invariants();
    });
}

/// The hub lists each basket on a started bridge, at the address where the portal creates
/// the token: a minimal proxy of the portal's basket token code, created with the basket's
/// number as salt. Until the admin sets that code, it lists none.
#[test]
fn the_hub_lists_each_basket_where_the_portal_creates_its_token() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        add_root_validator(V2);
        walk();
        assert!(!Tokens::<Test>::contains_key(BASE, SpokeAsset::Basket(1)));
        assert_eq!(Rails::basket_token_address(BASE, 1), None);

        open_portal_code();
        // Computed by `cast create2` for the portal 0x0505…05 of these tests.
        let expected: H160 = "0xa5962513cE1b5dCAE8f78d46Da119079f4E839fC"
            .parse()
            .unwrap();
        assert_eq!(Rails::basket_token_address(BASE, 1), Some(expected));
        flush();
        walk();
        let token = Tokens::<Test>::get(BASE, SpokeAsset::Basket(1)).unwrap();
        assert_eq!(token.address, expected);
        let record = Baskets::<Test>::get(1).unwrap();
        assert_eq!(
            (token.name, token.symbol),
            (record.name.clone(), record.symbol.clone())
        );
        let sent = flush();
        assert!(sent.iter().any(|outbound| outbound.message
            == Message::RegisterBasket {
                basket: 1,
                token: expected,
                name: record.name.clone(),
                symbol: record.symbol.clone(),
            }));
        assert!(Tokens::<Test>::contains_key(BASE, SpokeAsset::Basket(2)));
        // No bridge to Ethereum knows the code.
        assert!(!Tokens::<Test>::contains_key(
            ETHEREUM,
            SpokeAsset::Basket(1)
        ));

        // The basket takes an order from Base.
        fund_tao(Rails::basket_account(1), EXISTENTIAL_DEPOSIT);
        let to_basket_one = Destination::Basket {
            basket: 1,
            to: wallet(),
        };
        assert!(settled(SpokeAsset::Stable, 400 * UNIT, to_basket_one) > 0);
        assert_invariants();
    });
}

/// The rules bound how many messages the walk queues in a block, and can stop it.
#[test]
fn the_rules_bound_the_walk_and_can_stop_it() {
    new_test_ext().execute_with(|| {
        for validator in [V1, V2, V3] {
            add_root_validator(validator);
        }
        open_portal_code();
        assert_ok!(Rails::set_basket_rules(
            RuntimeOrigin::root(),
            BasketRules {
                automatic: true,
                cap: (500 * TAO).into(),
                per_block: 1,
            }
        ));
        // Each listing queues one registration: one in a block.
        walk();
        let listed = || {
            (1..=3)
                .filter(|basket| Tokens::<Test>::contains_key(BASE, SpokeAsset::Basket(*basket)))
                .count()
        };
        assert_eq!(listed(), 1);
        walk();
        assert_eq!(listed(), 2);
        assert_eq!(Baskets::<Test>::get(1).unwrap().cap, (500 * TAO).into());

        // Stopped, the walk opens and lists nothing.
        assert_ok!(Rails::set_basket_rules(
            RuntimeOrigin::root(),
            BasketRules {
                automatic: false,
                ..BasketRules::default()
            }
        ));
        add_root_validator(V4);
        for _ in 0..4 {
            walk();
        }
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V4), None);
        assert_eq!(listed(), 2);
    });
}

/// The admin can keep a validator out: it gets no basket, and a basket that it has takes
/// sales only, until the admin lets it back.
#[test]
fn a_blocked_validator_gets_no_basket_and_its_basket_takes_sales_only() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        add_root_validator(V2);
        open_portal_code();
        assert_ok!(Rails::set_basket_blocked(RuntimeOrigin::root(), V2, true));
        System::assert_last_event(
            Event::BasketBlocklistSet {
                validator: V2,
                blocked: true,
            }
            .into(),
        );
        walk();
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V2), None);
        let basket = opened(V1);
        fund_tao(Rails::basket_account(basket), EXISTENTIAL_DEPOSIT);
        let to_this = || Destination::Basket {
            basket,
            to: wallet(),
        };
        let minted = settled(SpokeAsset::Stable, 400 * UNIT, to_this());

        assert_ok!(Rails::set_basket_blocked(RuntimeOrigin::root(), V1, true));
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, to_this()),
            Error::<Test>::BasketClosed.into()
        );
        let status = |basket: u16| {
            Rails::baskets_of(BASE)
                .into_iter()
                .find(|view| view.basket == basket)
                .unwrap()
                .status
        };
        assert_eq!(status(basket), BasketStatus::SalesOnly);
        // Its holders sell.
        assert_eq!(
            settled(
                SpokeAsset::Basket(basket),
                minted / 2,
                Destination::NativeTao { to: BOB }
            ),
            minted / 2
        );

        assert_ok!(Rails::set_basket_blocked(RuntimeOrigin::root(), V1, false));
        assert!(settled(SpokeAsset::Stable, 400 * UNIT, to_this()) > 0);
        // The other validator gets its basket once it is let back.
        assert_ok!(Rails::set_basket_blocked(RuntimeOrigin::root(), V2, false));
        walk();
        assert!(crate::ValidatorBaskets::<Test>::get(V2).is_some());
        assert_invariants();
    });
}

/// A validator that leaves root leaves its basket to sales: what it holds is still its
/// holders'. If the validator comes back, so do purchases.
#[test]
fn a_validator_that_leaves_root_leaves_its_basket_to_sales() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        open_portal_code();
        walk();
        let basket = opened(V1);
        fund_tao(Rails::basket_account(basket), EXISTENTIAL_DEPOSIT);
        let to_this = || Destination::Basket {
            basket,
            to: wallet(),
        };
        let minted = settled(SpokeAsset::Stable, 400 * UNIT, to_this());

        deregister_root_validator(V1);
        walk();
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT, to_this()),
            Error::<Test>::BasketClosed.into()
        );
        assert_eq!(
            settled(
                SpokeAsset::Basket(basket),
                minted,
                Destination::NativeTao { to: BOB }
            ),
            minted
        );

        add_root_validator(V1);
        walk();
        assert_eq!(opened(V1), basket);
        assert_eq!(Baskets::<Test>::iter().count(), 1);
        assert!(settled(SpokeAsset::Stable, 400 * UNIT, to_this()) > 0);
        assert_invariants();
    });
}

/// A basket that the admin opened at several validators, before the hub opened them by
/// itself, is no validator's: it takes sales only.
#[test]
fn a_basket_of_several_validators_takes_sales_only() {
    new_test_ext().execute_with(|| {
        open_beta();
        let minted = buy(100 * TAO);
        crate::ValidatorBaskets::<Test>::remove(V1);
        fund_tao(ALICE, 100 * TAO);
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tao,
                10 * TAO,
                to_basket(),
                0
            ),
            Error::<Test>::BasketClosed
        );
        assert_eq!(sell(minted, Destination::NativeTao { to: BOB }), minted);
        // The walk opens a basket for its first validator, which is another basket.
        walk();
        assert_ne!(opened(V1), BETA);
    });
}

// ---------------------------------------------------------------- the plans

#[test]
fn the_plans_move_exactly_what_they_are_given_within_the_caps() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below.max(1)
    };
    for _ in 0..3_000 {
        let count = 1 + next(8) as usize;
        // Weights that add up to one: some of them zero.
        let raw: Vec<u64> = (0..count).map(|_| next(5)).collect();
        let sum = raw.iter().sum::<u64>().max(1);
        let mut parts: Vec<u32> = raw.iter().map(|w| (w * 1_000_000 / sum) as u32).collect();
        parts[0] += 1_000_000 - parts.iter().sum::<u32>();
        let slots: Vec<Slot> = parts
            .iter()
            .map(|weight| Slot {
                stake: next(3) * next(1_000 * TAO),
                weight: Permill::from_parts(*weight),
                max_share: Permill::from_parts((*weight + next(600_000) as u32).min(1_000_000)),
                max_stake: next(2_000 * TAO),
            })
            .collect();
        let total: u64 = slots.iter().map(|slot| slot.stake).sum();

        // A purchase: all of it is staked, within every cap, and nothing at a validator
        // of weight zero.
        let tao = next(500 * TAO);
        if let Some(legs) = plan_purchase(&slots, tao, MIN_ROOT_STAKE) {
            assert_eq!(legs.iter().sum::<u64>(), tao);
            for (slot, leg) in slots.iter().zip(&legs) {
                assert!(slot.stake + leg <= slot.ceiling(total + tao).max(slot.stake));
                assert!(!slot.weight.is_zero() || *leg == 0);
                assert!(*leg == 0 || *leg >= MIN_ROOT_STAKE || *leg == tao);
            }
        }

        // A sale: all of it is unstaked, and less than the least stake more. No part is
        // more than is staked at its validator, and none is too little to unstake.
        let stakes: Vec<u64> = slots.iter().map(|slot| slot.stake).collect();
        let tao = next(total + 1);
        if let Some(legs) = plan_redemption(&stakes, tao, MIN_ROOT_STAKE) {
            let unstaked = legs.iter().sum::<u64>();
            assert!(unstaked >= tao && unstaked - tao < MIN_ROOT_STAKE);
            for (leg, stake) in legs.iter().zip(&stakes) {
                assert!(leg <= stake);
                assert!(*leg == 0 || *leg >= MIN_ROOT_STAKE || leg == stake);
            }
        }

        // A rebalance: fewer moves than validators, each of the least stake or more,
        // from a validator that has it to one that has room for it.
        let moves = plan_rebalance(&slots, MIN_ROOT_STAKE);
        assert!(moves.len() < count);
        let mut after = stakes.clone();
        for (from, to, amount) in moves {
            assert!(amount >= MIN_ROOT_STAKE && from != to);
            after[from] = after[from].checked_sub(amount).unwrap();
            after[to] += amount;
            assert!(after[to] <= slots[to].ceiling(total));
        }
        assert_eq!(after.iter().sum::<u64>(), total);
    }
}

#[test]
fn the_plans_at_their_edges() {
    let slot = |stake: u64, weight: u32, max_share: u32, max_stake: u64| Slot {
        stake,
        weight: Permill::from_percent(weight),
        max_share: Permill::from_percent(max_share),
        max_stake,
    };
    // Nothing to buy, nothing to sell: nothing moves.
    let empty = [slot(0, 100, 100, 1_000)];
    assert_eq!(plan_purchase(&empty, 0, 5), Some(vec![0]));
    assert_eq!(plan_redemption(&[0], 0, 5), Some(vec![0]));
    assert_eq!(plan_redemption(&[], 0, 5), None);
    assert!(plan_rebalance(&empty, 5).is_empty());
    // More than is staked cannot be sold.
    assert_eq!(plan_redemption(&[10, 20], 31, 5), None);
    // All of it can, though the parts are small.
    assert_eq!(plan_redemption(&[3, 4], 7, 5), Some(vec![3, 4]));
    // No room at all.
    assert_eq!(plan_purchase(&[slot(0, 100, 100, 9)], 10, 5), None);
    // A rest that only a validator without a leg has room for, and too little for it to
    // stake: the purchase cannot be staked.
    assert_eq!(
        plan_purchase(&[slot(0, 50, 100, 10), slot(0, 50, 100, 3)], 13, 5),
        None
    );
    // A sale of less than the least stake unstakes the least stake where the most is
    // staked, or all that is there.
    assert_eq!(plan_redemption(&[10, 20], 3, 5), Some(vec![0, 5]));
    assert_eq!(plan_redemption(&[2, 4], 3, 5), Some(vec![0, 4]));
    // A validator of weight zero has 103, and the one furthest below its target lacks
    // 100. The 3 that stay are too little to move: a rebalance unstakes them.
    let leaving = [
        slot(103, 0, 100, 1_000),
        slot(0, 50, 100, 1_000),
        slot(97, 50, 100, 1_000),
    ];
    assert_eq!(plan_rebalance(&leaving, 5), vec![(0, 1, 100)]);
    // What is less than the least stake does not move.
    let near = [slot(52, 50, 100, 1_000), slot(48, 50, 100, 1_000)];
    assert!(plan_rebalance(&near, 5).is_empty());
}

/// A hotkey swap onto a validator that the basket already has merges the two places:
/// one stake, so one constituent, with the weights and bounds of both.
#[test]
fn a_hotkey_swap_onto_a_constituent_merges_the_two() {
    new_test_ext().execute_with(|| {
        open_beta();
        Rails::on_root_hotkey_swap(&Rails::basket_account(BETA), &V1, &V2);
        let validators = Baskets::<Test>::get(BETA).unwrap().validators;
        assert_eq!(validators.len(), 3);
        assert!(validators.iter().all(|c| c.validator != V1));
        let merged = validators.iter().find(|c| c.validator == V2).unwrap();
        assert_eq!(merged.weight, Permill::from_percent(70));
        assert_eq!(merged.max_share, Permill::from_percent(100));
        assert_eq!(merged.max_stake, TaoBalance::from(2_000 * TAO));
    });
}

/// A hotkey swap onto a validator that has a basket of its own leaves that basket its
/// validator, and a blocked validator with no basket stays blocked under its new hotkey.
#[test]
fn a_hotkey_swap_keeps_the_basket_of_the_new_hotkey_and_the_blocklist() {
    new_test_ext().execute_with(|| {
        add_root_validator(V1);
        add_root_validator(V2);
        walk();
        let first = opened(V1);
        let second = opened(V2);
        Rails::on_root_hotkey_swap(&Rails::basket_account(first), &V1, &V2);
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V2), Some(second));
        assert_eq!(crate::ValidatorBaskets::<Test>::get(V1), None);

        crate::BasketBlocklist::<Test>::insert(V3, ());
        Rails::on_root_hotkey_swap(&BOB, &V3, &V4);
        assert!(crate::BasketBlocklist::<Test>::contains_key(V4));
        assert!(!crate::BasketBlocklist::<Test>::contains_key(V3));
    });
}
