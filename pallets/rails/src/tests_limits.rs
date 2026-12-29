//! Tests of the limits of a chain, of the path that buys credits in one step, and of what
//! is reserved for lock-and-mint.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{assert_noop, assert_ok};
use sp_core::H160;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{
    GammaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{BridgeRecipient, ChainLimits, Direction, OriginChain},
};

use crate::{
    BridgeEscrow, BridgeLimits, ChainPortals, Destination, Error, Event, LimitsVersion,
    MAX_CHAIN_PORTALS, Message, NativeAsset, NetuidLimits, NextMessage, NextOrder, Order, Outbound,
    Outbox, Outcome, Payer, Receipts, SpokeAsset, SubnetStatus,
    mock::*,
    tests::{
        ALICE, BOB, CHUTES, LIUM, SERVICE, STRANGER, assert_hub_empty, assert_invariants, credits,
        execute, execute_on, flush, keep_vault_alive, netuid, open_market, order, outbox,
        outstanding, payer, refunded, settle, settled, wallet,
    },
};

/// A second portal on Base.
const BASE_TWO: u32 = 8454;

/// Limits in whole dollars.
fn limits(escrow_cap: u64, per_message: u64, chain_hourly: u64, netuid_hourly: u64) -> ChainLimits {
    ChainLimits {
        escrow_cap: (escrow_cap * UNIT).into(),
        per_message: (per_message * UNIT).into(),
        chain_hourly: (chain_hourly * UNIT).into(),
        netuid_hourly: (netuid_hourly * UNIT).into(),
        ..WIDE_LIMITS
    }
}

/// The admin sets the limits of Base, and the portal's copy leaves the queue.
fn set_limits(limits: ChainLimits) {
    assert_ok!(Rails::set_bridge_limits(
        RuntimeOrigin::root(),
        BASE_CHAIN,
        limits
    ));
    flush();
}

/// What the window of Base, or of a subnet on Base, admits now, in rao of a dollar.
fn room(subnet: Option<u16>, direction: Direction) -> u64 {
    Rails::limit_available(BASE_CHAIN, subnet.map(netuid), direction).into()
}

fn to_alice() -> Destination<AccountId> {
    Destination::NativeTusd { to: ALICE }
}

fn to_wallet() -> Destination<AccountId> {
    Destination::Stable {
        to: wallet(),
        coin: 0,
    }
}

fn chutes_token() -> Destination<AccountId> {
    Destination::Alpha {
        netuid: netuid(CHUTES),
        to: wallet(),
    }
}

fn pass_blocks(blocks: u32) {
    System::set_block_number(System::block_number() + u64::from(blocks));
}

/// A subnet with a service that takes credits, and a vault that counts in whole amounts.
fn open_service() {
    add_subnet(LIUM, "lium.io");
    add_service(LIUM, SERVICE);
    keep_vault_alive(LIUM);
}

/// The hub serves one more bridge of `chain`.
fn serve(bridge: u32, chain: OriginChain) -> sp_runtime::DispatchResult {
    open_bridge(bridge, chain);
    Rails::serve(bridge, chain)?;
    Rails::set_max_order_slots(RuntimeOrigin::root(), bridge, 0)
}

// ---------------------------------------------------------------- who sets limits

#[test]
fn only_the_admin_sets_limits() {
    new_test_ext().execute_with(|| {
        let tight = limits(1_000, 100, 500, 200);
        for origin in [
            RuntimeOrigin::signed(ALICE),
            RuntimeOrigin::signed(GUARDIAN),
            RuntimeOrigin::none(),
        ] {
            assert_noop!(
                Rails::set_bridge_limits(origin.clone(), BASE_CHAIN, tight),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::set_bridge_netuid_limit(
                    origin,
                    BASE_CHAIN,
                    netuid(CHUTES),
                    Some(UNIT.into())
                ),
                DispatchError::BadOrigin
            );
        }
        assert_eq!(BridgeLimits::<Test>::get(BASE_CHAIN), WIDE_LIMITS);

        // The chain's limits were set once when the mock started: this is the second
        // change, and the next is the third.
        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            tight
        ));
        assert_eq!(BridgeLimits::<Test>::get(BASE_CHAIN), tight);
        System::assert_has_event(
            Event::BridgeLimitsSet {
                chain: BASE_CHAIN,
                limits: tight,
                version: 2,
            }
            .into(),
        );
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some((300 * UNIT).into())
        ));
        assert_eq!(
            Rails::netuid_limit(BASE_CHAIN, netuid(CHUTES)),
            TusdBalance::from(300 * UNIT)
        );
        assert_eq!(
            Rails::netuid_limit(BASE_CHAIN, netuid(LIUM)),
            TusdBalance::from(200 * UNIT)
        );
        System::assert_has_event(
            Event::BridgeNetuidLimitSet {
                chain: BASE_CHAIN,
                netuid: netuid(CHUTES),
                hourly: Some((300 * UNIT).into()),
                version: 3,
            }
            .into(),
        );
        assert_eq!(Rails::bridge_limits(BASE_CHAIN), (tight, 3));
        // The limits of another chain are its own.
        assert_eq!(Rails::bridge_limits(ETHEREUM_CHAIN), (WIDE_LIMITS, 1));
        assert_invariants();
    });
}

#[test]
fn a_chain_starts_with_the_tight_limits() {
    new_test_ext().execute_with(|| {
        open_service();
        // A chain whose limits the admin has not set.
        BridgeLimits::<Test>::remove(BASE_CHAIN);
        assert_eq!(
            BridgeLimits::<Test>::get(BASE_CHAIN),
            ChainLimits::PHASE_ONE
        );

        // No deposit of less than five dollars.
        assert_eq!(
            refunded(SpokeAsset::Stable, 5 * UNIT - 1, to_alice()),
            Error::<Test>::BelowMinimumDeposit.into()
        );
        // 2,000 dollars a message, and 2,000 an hour for a subnet.
        assert_eq!(
            refunded(SpokeAsset::Stable, 2_000 * UNIT + 1, to_alice()),
            Error::<Test>::AboveMessageLimit.into()
        );
        settled(SpokeAsset::Stable, 2_000 * UNIT, credits(SERVICE));
        assert_eq!(
            refunded(SpokeAsset::Stable, 5 * UNIT, credits(SERVICE)),
            Error::<Test>::RateLimited.into()
        );
        // 5,000 an hour for the chain: 2,000 more, and then 1,000.
        settled(SpokeAsset::Stable, 2_000 * UNIT, to_alice());
        assert_eq!(
            refunded(SpokeAsset::Stable, 1_000 * UNIT + 1, to_alice()),
            Error::<Test>::RateLimited.into()
        );
        settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
        assert_eq!(room(None, Direction::Inbound), 0);
        // 50,000 dollars in escrow. What came in so far is far below that.
        assert_eq!(outstanding(BASE), 5_000 * UNIT);
        assert_eq!(
            Rails::chain_escrow(BASE_CHAIN),
            TusdBalance::from(5_000 * UNIT)
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- one message

#[test]
fn no_message_carries_more_than_the_limit_of_one_message() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 400, 1_000_000, 1_000_000));

        // An order, to the rao.
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT + 1, to_alice()),
            Error::<Test>::AboveMessageLimit.into()
        );
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());

        // A payment from Bittensor: it fails as a whole, and the account keeps its funds.
        fund_tao(ALICE, UNIT);
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            300 * UNIT,
            to_wallet(),
            0
        ));
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                400 * UNIT + 1,
                to_wallet(),
                0
            ),
            Error::<Test>::AboveMessageLimit
        );
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(900 * UNIT));
        assert_invariants();
    });
}

#[test]
fn tao_counts_at_the_higher_of_the_pools_price_over_time_and_the_oracles() {
    new_test_ext().execute_with(|| {
        // Both prices are 400 dollars: one TAO is 400 dollars, and no less.
        set_limits(limits(1_000_000, 400, 1_000_000, 1_000_000));
        fund_tao(ALICE, 100 * UNIT);
        let wrap = |tao: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tao,
                tao,
                Destination::Tao { to: wallet() },
                0,
            )
        };
        assert_noop!(wrap(UNIT + 1), Error::<Test>::AboveMessageLimit);
        assert_ok!(wrap(UNIT));
        assert_eq!(room(None, Direction::Outbound), (1_000_000 - 400) * UNIT);

        // Someone sells TAO into the pool and holds its price a fifth below the oracle's:
        // the oracle's price counts.
        push_price_a_fifth_down(BOB);
        pass_blocks(3 * TWAP_PERIOD);
        assert!(Pool::twap_price().unwrap() < ORACLE_PRICE * 81 / 100);
        assert_noop!(wrap(UNIT + 1), Error::<Test>::AboveMessageLimit);
        assert_ok!(wrap(UNIT));

        // The oracle has no fresh price: the pool's price over time counts, and a TAO is
        // a fifth less.
        OracleStale::put(true);
        assert_ok!(wrap(UNIT * 5 / 4 - UNIT / 50));
        assert_noop!(
            wrap(UNIT * 5 / 4 + UNIT / 50),
            Error::<Test>::AboveMessageLimit
        );

        // Neither price: the hub cannot count TAO, and carries none.
        pallet_liquidity_book::Accumulator::<Test>::mutate(|accumulator| {
            let now = System::block_number() as u32;
            accumulator.updated_at = now;
            accumulator.reference = (now, accumulator.cumulative);
            accumulator.checkpoint = (now, accumulator.cumulative);
        });
        assert_eq!(Pool::twap_price(), None);
        assert_noop!(wrap(1_000_000), Error::<Test>::PriceUnavailable);
        // The stablecoin needs no price.
        settled(SpokeAsset::Stable, 10 * UNIT, to_alice());
        assert_invariants();
    });
}

// ---------------------------------------------------------------- the hourly rates

/// Someone buys TAO in the pool in one block, until a TAO costs a fifth more there than
/// both the pool's price over time and the oracle's.
fn push_price_a_fifth_up(buyer: AccountId) {
    fund_tusd(buyer.clone(), 4_000_000 * UNIT);
    while Pool::spot_price().unwrap() < ORACLE_PRICE * 6 / 5 {
        assert_ok!(Pool::swap_tusd_for_tao(
            RuntimeOrigin::signed(buyer.clone()),
            (40_000 * UNIT).into(),
            0.into()
        ));
    }
    assert!(Pool::twap_price().unwrap() < ORACLE_PRICE * 101 / 100);
}

/// ALICE exits `tao` to the stablecoin.
fn exit_tao(tao: u64) -> sp_runtime::DispatchResult {
    Rails::bridge_out(
        RuntimeOrigin::signed(ALICE),
        BASE,
        NativeAsset::Tao,
        tao,
        to_wallet(),
        0,
    )
}

#[test]
fn a_sale_for_the_stablecoin_counts_no_less_than_it_pays_out() {
    new_test_ext().execute_with(|| {
        // The portal holds the stablecoin that the exits below take out.
        settled(SpokeAsset::Stable, 10_000 * UNIT, to_alice());
        fund_tao(ALICE, 100 * UNIT);
        push_price_a_fifth_up(BOB);
        // Two TAO are 800 dollars at both prices that value them, and sell for more.
        let valued = Rails::dollars_of_tao((2 * UNIT).into()).unwrap();
        let quoted =
            Rails::quote_bridge_out(&ALICE, BASE, NativeAsset::Tao, 2 * UNIT, to_wallet()).unwrap();
        assert!(quoted > valued * 23 / 20, "{quoted} against {valued}");

        // The limit of one message lies between the two: the exit fails, as its quote
        // does, and nothing moves.
        set_limits(limits(1_000_000, 900, 1_000_000, 1_000_000));
        assert_noop!(exit_tao(2 * UNIT), Error::<Test>::AboveMessageLimit);
        assert_eq!(
            Rails::quote_bridge_out(&ALICE, BASE, NativeAsset::Tao, 2 * UNIT, to_wallet()),
            Err(Error::<Test>::AboveMessageLimit.into())
        );

        // The chain's window holds no more than its rate of the stablecoin.
        set_limits(limits(1_000_000, 2_000, 900, 1_000_000));
        assert_noop!(exit_tao(2 * UNIT), Error::<Test>::RateLimited);

        // An exit that fits uses what it pays out, to less than one unit of the
        // stablecoin.
        set_limits(limits(1_000_000, 2_000, 1_000, 1_000_000));
        flush();
        assert_ok!(exit_tao(2 * UNIT));
        let paid = paid_out(flush());
        let used = 1_000 * UNIT - room(None, Direction::Outbound);
        assert!(used >= paid && used < paid + 1_000, "{used} for {paid}");
        assert_hub_empty();
        assert_invariants();
    });
}

#[test]
fn an_order_for_the_stablecoin_counts_its_payout_on_the_way_out_alone() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "chutes.ai");
        let alpha = settled(SpokeAsset::Stable, 1_600 * UNIT, chutes_token());
        let shares = settled(
            SpokeAsset::Stable,
            1_600 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        // The windows give back what the purchases used, at the slowest rate set below.
        pass_blocks(4 * LimitPeriod::get());
        push_price_a_fifth_up(BOB);

        // The sale is worth 800 dollars on the way in and pays out more. The limit of one
        // message, the chain's window and the subnet's each refuse it, and the order is
        // refunded: it uses no window.
        for (limits, error) in [
            (
                limits(1_000_000, 900, 1_000_000, 1_000_000),
                Error::<Test>::AboveMessageLimit,
            ),
            (
                limits(1_000_000, 2_000, 900, 1_000_000),
                Error::<Test>::RateLimited,
            ),
            (
                limits(1_000_000, 2_000, 1_000_000, 900),
                Error::<Test>::RateLimited,
            ),
        ] {
            set_limits(limits);
            let rooms = || {
                [None, Some(CHUTES)].map(|subnet| {
                    [Direction::Inbound, Direction::Outbound].map(|way| room(subnet, way))
                })
            };
            let before = rooms();
            let hourly = [limits.chain_hourly, limits.netuid_hourly].map(u64::from);
            assert_eq!(before, hourly.map(|rate| [rate, rate]));
            assert_eq!(
                refunded(SpokeAsset::Alpha(netuid(CHUTES)), alpha / 2, to_wallet()),
                error.into()
            );
            assert_eq!(rooms(), before);
            flush();
        }

        // On the way in the order counts at its valuation, on the way out at its payout.
        set_limits(limits(1_000_000, 2_000, 2_000, 2_000));
        let paid = settled(SpokeAsset::Alpha(netuid(CHUTES)), alpha / 2, to_wallet());
        for subnet in [None, Some(CHUTES)] {
            let brought = 2_000 * UNIT - room(subnet, Direction::Inbound);
            assert!(brought < 810 * UNIT, "{brought}");
            let used = 2_000 * UNIT - room(subnet, Direction::Outbound);
            assert!(used >= paid && used < paid + 1_000, "{used} for {paid}");
        }
        flush();

        // Canonical TAO sells under the same rule.
        set_limits(limits(1_000_000, 900, 1_000_000, 1_000_000));
        assert_eq!(
            refunded(SpokeAsset::Tao, shares / 2, to_wallet()),
            Error::<Test>::AboveMessageLimit.into()
        );
        // tUSD on Bittensor is no payout on the spoke: it counts on the way in alone.
        flush();
        settled(SpokeAsset::Tao, shares / 2, to_alice());
        assert_hub_empty();
        assert_invariants();
    });
}

#[test]
fn a_window_admits_its_rate_and_gives_it_back_over_an_hour() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        assert_eq!(room(None, Direction::Inbound), 1_000 * UNIT);

        settled(SpokeAsset::Stable, 600 * UNIT, to_alice());
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        assert_eq!(room(None, Direction::Inbound), 0);
        assert_eq!(
            refunded(SpokeAsset::Stable, UNIT, to_alice()),
            Error::<Test>::RateLimited.into()
        );

        // A quarter of an hour gives a quarter back, and no more.
        pass_blocks(LIMIT_PERIOD / 4);
        assert_eq!(room(None, Direction::Inbound), 250 * UNIT);
        assert_eq!(
            refunded(SpokeAsset::Stable, 250 * UNIT + 1, to_alice()),
            Error::<Test>::RateLimited.into()
        );
        settled(SpokeAsset::Stable, 250 * UNIT, to_alice());
        assert_eq!(room(None, Direction::Inbound), 0);

        // After an hour without a message the window is full, and never more than full.
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(room(None, Direction::Inbound), 1_000 * UNIT);
        pass_blocks(10 * LIMIT_PERIOD);
        assert_eq!(room(None, Direction::Inbound), 1_000 * UNIT);
        assert_invariants();
    });
}

#[test]
fn each_direction_has_its_own_window() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        fund_tao(ALICE, UNIT);
        let both = || {
            (
                room(None, Direction::Inbound),
                room(None, Direction::Outbound),
            )
        };
        let exit = |dollars: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                dollars * UNIT,
                to_wallet(),
                0,
            )
        };
        let canonical_tao = Destination::Tao { to: wallet() };

        // An order for an account on Bittensor comes in, and nothing goes out for it.
        settled(SpokeAsset::Stable, 700 * UNIT, to_alice());
        assert_eq!(both(), (300 * UNIT, 1_000 * UNIT));

        // A payment of tUSD from Bittensor to the stablecoin goes out. It is the second
        // leg of a round trip through tUSD: it takes back what came in, and uses the way
        // out only for the rest, here nothing.
        assert_ok!(exit(600));
        assert_eq!(both(), (900 * UNIT, 1_000 * UNIT));

        // An order that the hub pays for on the spoke uses both: the way in for what it
        // brings, and the way out for its payment.
        settled(SpokeAsset::Stable, 300 * UNIT, canonical_tao.clone());
        assert_eq!(both(), (600 * UNIT, 700 * UNIT));

        // An hour later both are full. An exit uses the way out up, and an order that is
        // paid on the spoke is refunded for it, though the way in has room.
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(both(), (1_000 * UNIT, 1_000 * UNIT));
        assert_ok!(exit(100));
        settled(SpokeAsset::Stable, 800 * UNIT, canonical_tao.clone());
        assert_eq!(both(), (200 * UNIT, 100 * UNIT));
        assert_eq!(
            refunded(SpokeAsset::Stable, 200 * UNIT, canonical_tao),
            Error::<Test>::RateLimited.into()
        );
        // A deposit for tUSD takes back what exits of tUSD paid out, the 100, and not what
        // the payment of canonical TAO used: it uses the way in for the rest.
        settled(SpokeAsset::Stable, 200 * UNIT, to_alice());
        assert_eq!(both(), (100 * UNIT, 200 * UNIT));
        // An exit takes back what deposits for tUSD brought in first, and no more.
        assert_ok!(exit(100));
        assert_eq!(both(), (200 * UNIT, 200 * UNIT));

        // With nothing to take back, an exit uses the way out, and an exit of more than
        // the way out admits fails as a whole.
        pass_blocks(LIMIT_PERIOD);
        settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
        pass_blocks(LIMIT_PERIOD);
        assert_ok!(exit(600));
        assert_eq!(both(), (1_000 * UNIT, 400 * UNIT));
        assert_noop!(exit(401), Error::<Test>::RateLimited);
        assert_ok!(exit(200));
        assert_eq!(both(), (1_000 * UNIT, 200 * UNIT));
        assert_invariants();
    });
}

#[test]
fn an_order_that_is_refunded_uses_no_window_and_its_refund_none() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        let room_both = || {
            (
                room(None, Direction::Inbound),
                room(None, Direction::Outbound),
            )
        };
        let full = room_both();

        // An order that asks for more than it can buy: refunded, and counted nowhere.
        let mut dear = order(
            SpokeAsset::Stable,
            900 * UNIT,
            Destination::Tao { to: wallet() },
        );
        dear.min_out = 100 * UNIT;
        assert_ok!(execute(dear));
        assert_eq!(
            Receipts::<Test>::get(BASE, 0).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::SlippageExceeded.into()
            }
        );
        assert_eq!(room_both(), full);

        // An order above the limit of one message: its refund is a message of more than
        // that limit, and it is queued all the same. A refund returns what came.
        assert_eq!(
            refunded(SpokeAsset::Stable, 5_000 * UNIT, to_alice()),
            Error::<Test>::AboveMessageLimit.into()
        );
        assert_eq!(room_both(), full);
        assert_eq!(outstanding(BASE), 0);
        assert_invariants();
    });
}

#[test]
fn a_lower_limit_holds_from_the_block_that_sets_it() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        settled(SpokeAsset::Stable, 800 * UNIT, to_alice());
        assert_eq!(room(None, Direction::Inbound), 200 * UNIT);

        // Half the rate. The window keeps the 800 that it admitted, and gives them back
        // at the lower rate: five dollars a block.
        set_limits(limits(1_000_000, 1_000, 500, 1_000_000));
        assert_eq!(room(None, Direction::Inbound), 0);
        assert_eq!(
            refunded(SpokeAsset::Stable, UNIT, to_alice()),
            Error::<Test>::RateLimited.into()
        );
        pass_blocks(60);
        assert_eq!(room(None, Direction::Inbound), 0);
        pass_blocks(40);
        assert_eq!(room(None, Direction::Inbound), 200 * UNIT);
        settled(SpokeAsset::Stable, 200 * UNIT, to_alice());

        // A lower limit for one message, in the same way.
        set_limits(limits(1_000_000, 50, 500, 1_000_000));
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(
            refunded(SpokeAsset::Stable, 51 * UNIT, to_alice()),
            Error::<Test>::AboveMessageLimit.into()
        );

        // A higher rate holds at once too: the window admits up to it.
        set_limits(limits(1_000_000, 5_000, 5_000, 1_000_000));
        settled(SpokeAsset::Stable, 5_000 * UNIT, to_alice());
        assert_invariants();
    });
}

// ---------------------------------------------------------------- the rates of subnets

#[test]
fn each_subnet_has_its_own_window_on_a_chain() {
    new_test_ext().execute_with(|| {
        open_service();
        open_market(CHUTES, "Chutes");
        // 300 dollars an hour for a subnet, and far more for the chain.
        set_limits(limits(1_000_000, 1_000, 100_000, 300));

        settled(SpokeAsset::Stable, 200 * UNIT, credits(SERVICE));
        assert_eq!(room(Some(LIUM), Direction::Inbound), 100 * UNIT);
        assert_eq!(
            refunded(SpokeAsset::Stable, 150 * UNIT, credits(SERVICE)),
            Error::<Test>::RateLimited.into()
        );
        // Credits send the spoke nothing: the subnet's way out is unused.
        assert_eq!(room(Some(LIUM), Direction::Outbound), 300 * UNIT);

        // Another subnet has its own window. A token on the spoke uses its way out too.
        settled(SpokeAsset::Stable, 300 * UNIT, chutes_token());
        assert_eq!(room(Some(CHUTES), Direction::Inbound), 0);
        assert_eq!(room(Some(CHUTES), Direction::Outbound), 0);
        assert_eq!(
            refunded(SpokeAsset::Stable, UNIT, chutes_token()),
            Error::<Test>::RateLimited.into()
        );
        // An order that names no subnet uses the chain's window only. A deposit for tUSD
        // takes back nothing of what the payment of the token used.
        settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
        assert_eq!(
            room(None, Direction::Inbound),
            (100_000 - 200 - 300 - 1_000) * UNIT
        );
        assert_eq!(room(None, Direction::Outbound), (100_000 - 300) * UNIT);
        assert_invariants();
    });
}

#[test]
fn the_admin_gives_a_subnet_a_rate_of_its_own() {
    new_test_ext().execute_with(|| {
        open_service();
        open_market(CHUTES, "Chutes");
        set_limits(limits(1_000_000, 1_000, 100_000, 300));
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some((500 * UNIT).into())
        ));
        flush();
        assert_eq!(
            NetuidLimits::<Test>::get(BASE_CHAIN, netuid(CHUTES)),
            Some(TusdBalance::from(500 * UNIT))
        );

        settled(SpokeAsset::Stable, 500 * UNIT, chutes_token());
        assert_eq!(
            refunded(SpokeAsset::Stable, UNIT, chutes_token()),
            Error::<Test>::RateLimited.into()
        );
        // The other subnets keep the rate of the chain's limits, and the same subnet has
        // that rate on another chain.
        assert_eq!(room(Some(LIUM), Direction::Inbound), 300 * UNIT);
        assert_eq!(
            Rails::netuid_limit(ETHEREUM_CHAIN, netuid(CHUTES)),
            WIDE_LIMITS.netuid_hourly
        );

        // Without a rate of its own the subnet has the chain's again. Its window keeps
        // the 500 that it admitted.
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            None
        ));
        flush();
        assert_eq!(room(Some(CHUTES), Direction::Inbound), 0);
        // It gives them back at the lower rate, three dollars a block: after an hour 200
        // are still in use, and after two the window is full.
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(room(Some(CHUTES), Direction::Inbound), 100 * UNIT);
        pass_blocks(LIMIT_PERIOD);
        assert_eq!(room(Some(CHUTES), Direction::Inbound), 300 * UNIT);
        assert_invariants();
    });
}

#[test]
fn an_order_counts_for_the_subnet_that_it_sells_and_the_one_that_it_buys() {
    new_test_ext().execute_with(|| {
        open_service();
        add_service(CHUTES, SERVICE);
        open_market(CHUTES, "Chutes");
        set_limits(limits(1_000_000, 10_000, 100_000, 1_000));
        let shares = settled(SpokeAsset::Stable, 800 * UNIT, chutes_token());
        flush();
        pass_blocks(LIMIT_PERIOD);
        let used = |subnet: u16| 1_000 * UNIT - room(Some(subnet), Direction::Inbound);

        // Tokens of one subnet for credits on another: both subnets, once each.
        settled(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares / 4,
            credits(SERVICE),
        );
        let dollars = used(CHUTES);
        assert!(dollars > 190 * UNIT && dollars < 200 * UNIT, "{dollars}");
        assert_eq!(used(LIUM), dollars);

        // Tokens of a subnet for credits on the same subnet: that subnet, once.
        let same = Destination::Credits {
            netuid: netuid(CHUTES),
            service: SERVICE,
            beneficiary: wallet(),
        };
        settled(SpokeAsset::Alpha(netuid(CHUTES)), shares / 4, same);
        let again = used(CHUTES) - dollars;
        assert!(again > 190 * UNIT && again < 200 * UNIT, "{again}");
        assert_eq!(used(LIUM), dollars);
        // The chain counted each order once.
        assert_eq!(
            room(None, Direction::Inbound),
            100_000 * UNIT - dollars - again
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- the escrow cap

#[test]
fn the_portals_of_a_chain_hold_no_more_than_the_escrow_cap() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000, 10_000, 100_000, 100_000));
        fund_tao(ALICE, UNIT);

        settled(SpokeAsset::Stable, 600 * UNIT, to_alice());
        assert_eq!(
            refunded(SpokeAsset::Stable, 400 * UNIT + 1, to_alice()),
            Error::<Test>::EscrowCapExceeded.into()
        );
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        assert_eq!(
            Rails::chain_escrow(BASE_CHAIN),
            TusdBalance::from(1_000 * UNIT)
        );

        // What leaves through the bridge makes room again.
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            300 * UNIT,
            to_wallet(),
            0
        ));
        flush();
        assert_eq!(
            refunded(SpokeAsset::Stable, 300 * UNIT + 1, to_alice()),
            Error::<Test>::EscrowCapExceeded.into()
        );
        settled(SpokeAsset::Stable, 300 * UNIT, to_alice());

        // The escrow of another chain is its own.
        assert_eq!(Rails::chain_escrow(ETHEREUM_CHAIN), TusdBalance::from(0));
        assert_invariants();
    });
}

// ---------------------------------------------------------------- the least of one deposit

#[test]
fn a_deposit_is_no_less_than_the_least_of_one_deposit() {
    new_test_ext().execute_with(|| {
        let mut five_dollars = limits(1_000_000, 10_000, 100_000, 100_000);
        five_dollars.min_deposit = (5 * UNIT).into();
        set_limits(five_dollars);
        fund_tao(ALICE, UNIT);
        let room_in = room(None, Direction::Inbound);

        // To the rao. The portal refuses such a deposit before it takes the funds. The
        // hub sees one only when the portal's copy of the limits is behind, and refunds
        // it: it uses no window and no escrow.
        assert_eq!(
            refunded(SpokeAsset::Stable, 5 * UNIT - 1, to_alice()),
            Error::<Test>::BelowMinimumDeposit.into()
        );
        assert_eq!(room(None, Direction::Inbound), room_in);
        assert_eq!(outstanding(BASE), 0);
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Stable,
                to: payer(),
                amount: 5 * UNIT - 1,
                order: Some(0),
                refund: true,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );
        settled(SpokeAsset::Stable, 5 * UNIT, to_alice());

        // A sale of a canonical token on the spoke locks no stablecoin: the least does
        // not hold for it.
        let tao = settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        assert!(Rails::dollars_of_tao((tao / 400).into()).unwrap() < 5 * UNIT);
        settled(SpokeAsset::Tao, tao / 400, to_alice());
        // A payment from Bittensor carries at least the least as well: dust exits would
        // fill the bridge's queue for next to nothing.
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                5 * UNIT - 1,
                to_wallet(),
                0
            ),
            Error::<Test>::BelowMinimumDeposit
        );
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            5 * UNIT,
            to_wallet(),
            0
        ));
        assert_invariants();
    });
}

#[test]
fn the_portals_of_one_chain_share_its_limits() {
    new_test_ext().execute_with(|| {
        assert_ok!(serve(BASE_TWO, BASE_CHAIN));
        assert_eq!(
            ChainPortals::<Test>::get(BASE_CHAIN).into_inner(),
            vec![BASE, BASE_TWO]
        );
        set_limits(limits(1_000, 10_000, 100_000, 100_000));
        let from_second_portal = |amount: u64| {
            let order = Order {
                nonce: NextOrder::<Test>::get(BASE_TWO),
                payer: payer(),
                source: SpokeAsset::Stable,
                coin: 0,
                amount,
                destination: to_alice(),
                min_out: 0,
                deadline: u64::MAX,
            };
            let nonce = order.nonce;
            assert_ok!(execute_on(BASE_TWO, order));
            Receipts::<Test>::get(BASE_TWO, nonce).unwrap().outcome
        };

        settled(SpokeAsset::Stable, 700 * UNIT, to_alice());
        // The second portal has the room that the first left, in the escrow and in the
        // windows.
        assert_eq!(
            from_second_portal(301 * UNIT),
            Outcome::Refunded {
                error: Error::<Test>::EscrowCapExceeded.into()
            }
        );
        assert_eq!(
            from_second_portal(300 * UNIT),
            Outcome::Settled {
                amount_out: 300 * UNIT
            }
        );
        assert_eq!(
            Rails::chain_escrow(BASE_CHAIN),
            TusdBalance::from(1_000 * UNIT)
        );
        assert_eq!(room(None, Direction::Inbound), 99_000 * UNIT);
        assert_hub_empty();
        Rails::do_try_state().unwrap();
    });
}

#[test]
fn the_hub_serves_a_bounded_number_of_portals_of_one_chain() {
    new_test_ext().execute_with(|| {
        let optimism = OriginChain::Evm(10);
        for bridge in 0..MAX_CHAIN_PORTALS {
            assert_ok!(serve(1_000 + bridge, optimism));
        }
        assert_eq!(
            ChainPortals::<Test>::get(optimism).len(),
            MAX_CHAIN_PORTALS as usize
        );
        let one_more = 1_000 + MAX_CHAIN_PORTALS;
        open_bridge(one_more, optimism);
        assert_noop!(
            Rails::serve(one_more, optimism),
            Error::<Test>::TooManyPortals
        );
        // Slots of a bridge that the hub does not serve yet wait for its start.
        assert_ok!(Rails::set_max_order_slots(
            RuntimeOrigin::root(),
            one_more,
            2
        ));
        assert!(!ChainPortals::<Test>::get(optimism).contains(&one_more));
        Rails::do_try_state().unwrap();
    });
}

// ---------------------------------------------------------------- the portal's copy

#[test]
fn a_change_of_the_limits_goes_to_every_portal_of_the_chain() {
    new_test_ext().execute_with(|| {
        assert_ok!(serve(BASE_TWO, BASE_CHAIN));
        let tight = limits(1_000, 100, 500, 200);

        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            tight
        ));
        let message = Message::Limits {
            version: 2,
            limits: tight,
        };
        assert_eq!(
            Outbox::<Test>::get(BASE, 0).map(|record| record.message),
            Some(message.clone())
        );
        assert_eq!(
            Outbox::<Test>::get(BASE_TWO, 0).map(|record| record.message),
            Some(message)
        );
        // The portal of another chain hears nothing.
        assert_eq!(NextMessage::<Test>::get(ETHEREUM), 0);

        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some((50 * UNIT).into())
        ));
        let message = Message::NetuidLimit {
            version: 3,
            netuid: netuid(CHUTES),
            hourly: Some((50 * UNIT).into()),
        };
        assert_eq!(
            Outbox::<Test>::get(BASE, 1).map(|record| record.message),
            Some(message.clone())
        );
        assert_eq!(
            Outbox::<Test>::get(BASE_TWO, 1).map(|record| record.message),
            Some(message)
        );
        assert_eq!(LimitsVersion::<Test>::get(BASE_CHAIN), 3);
        Rails::do_try_state().unwrap();
    });
}

#[test]
fn the_limits_hold_on_the_hub_when_a_portals_queue_has_no_room() {
    new_test_ext().execute_with(|| {
        // The queue of Base is full of refunds.
        for _ in 0..MAX_OUTBOX {
            settle(SpokeAsset::Stable, UNIT, to_wallet());
        }
        assert_eq!(outbox().len(), MAX_OUTBOX as usize);
        let tight = limits(1_000, 100, 500, 200);

        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            tight
        ));

        // No message for the portal, and the hub says so. The limits hold.
        assert_eq!(outbox().len(), MAX_OUTBOX as usize);
        System::assert_has_event(
            Event::BridgeLimitsNotSent {
                bridge: BASE,
                error: Error::<Test>::OutboxFull.into(),
            }
            .into(),
        );
        assert_eq!(Rails::bridge_limits(BASE_CHAIN), (tight, 2));
        flush();
        assert_eq!(
            refunded(SpokeAsset::Stable, 101 * UNIT, to_alice()),
            Error::<Test>::AboveMessageLimit.into()
        );
        flush();

        // The admin has the hub send the portal its limits.
        assert_ok!(Rails::send_bridge_limits(RuntimeOrigin::root(), BASE, None));
        assert_eq!(
            outbox(),
            vec![Outbound {
                bridge: BASE,
                nonce: NextMessage::<Test>::get(BASE) - 1,
                message: Message::Limits {
                    version: 2,
                    limits: tight
                },
            }]
        );
        assert_invariants();
    });
}

#[test]
fn the_admin_has_the_hub_send_a_portal_its_limits_again() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some((50 * UNIT).into())
        ));
        flush();

        // The rate of a subnet that has its own, and of one that has none. Both say the
        // version of the chain's limits as it is now.
        for (subnet, hourly) in [(CHUTES, Some(TusdBalance::from(50 * UNIT))), (LIUM, None)] {
            assert_ok!(Rails::send_bridge_limits(
                RuntimeOrigin::root(),
                BASE,
                Some(netuid(subnet))
            ));
            assert_eq!(
                flush()[0].message,
                Message::NetuidLimit {
                    version: 2,
                    netuid: netuid(subnet),
                    hourly,
                }
            );
        }
        assert_ok!(Rails::send_bridge_limits(RuntimeOrigin::root(), BASE, None));
        assert_eq!(
            flush()[0].message,
            Message::Limits {
                version: 2,
                limits: WIDE_LIMITS
            }
        );
        // Messages are free, so only the admin asks for one.
        assert_noop!(
            Rails::send_bridge_limits(RuntimeOrigin::signed(BOB), BASE, None),
            DispatchError::BadOrigin
        );
        // A bridge that the hub does not know, or does not serve, has no limits to send.
        assert_noop!(
            Rails::send_bridge_limits(RuntimeOrigin::root(), 7, None),
            Error::<Test>::BridgeDisabled
        );
        assert_noop!(
            Rails::send_bridge_limits(RuntimeOrigin::root(), FAUCET, None),
            Error::<Test>::BridgeDisabled
        );
        // At a paused hub only the admin queues a message: a change of the limits.
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));
        assert_noop!(
            Rails::send_bridge_limits(RuntimeOrigin::root(), BASE, None),
            Error::<Test>::Paused
        );
        let tighter = ChainLimits {
            per_message: (100 * UNIT).into(),
            ..WIDE_LIMITS
        };
        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            tighter
        ));
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        assert_eq!(
            flush()[0].message,
            Message::Limits {
                version: 3,
                limits: tighter
            }
        );
        assert_invariants();
    });
}

#[test]
fn a_quote_says_what_the_limits_refuse() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000, 400, 500, 1_000_000));
        let quote =
            |dollars: u64| Rails::quote_order(BASE, SpokeAsset::Stable, dollars * UNIT, to_alice());
        assert_eq!(quote(400), Ok(400 * UNIT));
        assert_eq!(quote(401), Err(Error::<Test>::AboveMessageLimit.into()));
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        // A quote uses no window.
        assert_eq!(quote(100), Ok(100 * UNIT));
        assert_eq!(quote(100), Ok(100 * UNIT));
        assert_eq!(quote(101), Err(Error::<Test>::RateLimited.into()));
        pass_blocks(LIMIT_PERIOD);
        settled(SpokeAsset::Stable, 400 * UNIT, to_alice());
        assert_eq!(quote(201), Err(Error::<Test>::EscrowCapExceeded.into()));
        assert_invariants();
    });
}

// ---------------------------------------------------------------- credits in one step

/// Everything that a deposit for credits changes on the hub, apart from the refund that
/// a refused one queues.
#[derive(Debug, PartialEq)]
struct Trace {
    locked: u64,
    pool: pallet_liquidity_book::Reserves,
    subnet: TaoBalance,
    credit: u64,
    payments: usize,
    way_in: u64,
    subnet_way_in: u64,
}

fn trace() -> Trace {
    Trace {
        locked: outstanding(BASE),
        pool: Pool::reserves(),
        subnet: Balances::free_balance(SUBNET_POOL),
        credit: Spent::get((netuid(LIUM), SERVICE, on_base(wallet()))),
        payments: Payments::get().len(),
        way_in: room(None, Direction::Inbound),
        subnet_way_in: room(Some(LIUM), Direction::Inbound),
    }
}

/// Delivers `order`, which the hub must refund for `error`, and checks that the hub is
/// as it was before, apart from the message that has the spoke release the stablecoin.
fn refused(order: Order<AccountId>, error: impl Into<DispatchError>) {
    let before = trace();
    let nonce = order.nonce;
    let (payer, amount) = (order.payer, order.amount);
    assert_ok!(execute(order));
    assert_eq!(
        Receipts::<Test>::get(BASE, nonce).unwrap().outcome,
        Outcome::Refunded {
            error: error.into()
        }
    );
    assert_eq!(trace(), before);
    assert_eq!(
        flush(),
        vec![Outbound {
            bridge: BASE,
            nonce: NextMessage::<Test>::get(BASE) - 1,
            message: Message::Credit {
                asset: SpokeAsset::Stable,
                to: payer,
                amount,
                order: Some(nonce),
                refund: true,
                rate: 0,
                order_limit: 0,
                coin: 0,
            },
        }]
    );
    assert_invariants();
}

/// A deposit of a hundred dollars for credits at the service.
fn deposit() -> Order<AccountId> {
    order(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE))
}

#[test]
fn a_deposit_becomes_credit_at_the_service_in_one_step() {
    new_test_ext().execute_with(|| {
        open_service();
        set_limits(limits(1_000_000, 1_000, 10_000, 5_000));
        let before = trace();
        let tao: u64 = Pool::quote_tusd_for_tao((100 * UNIT).into())
            .unwrap()
            .into();

        // One call of the gateway, and no other.
        assert_ok!(execute(deposit()));

        // 1. The bridge minted tUSD one for one against the stablecoin.
        assert_eq!(outstanding(BASE), before.locked + 100 * UNIT);
        // 2. The pool took the tUSD and paid TAO.
        let pool = Pool::reserves();
        assert_eq!(pool.tusd, before.pool.tusd + 100 * UNIT);
        assert_eq!(pool.tao, before.pool.tao - tao);
        // 3. The TAO bought the subnet's alpha, which was burned.
        assert_eq!(
            Balances::free_balance(SUBNET_POOL),
            before.subnet + TaoBalance::from(tao)
        );
        // 4. Its gamma was spent at the service for the address, at once.
        let gamma = Spent::get((netuid(LIUM), SERVICE, on_base(wallet())));
        // Valued at the pool's price over time, the price of its active bin, just below
        // the oracle's 400.
        let twap = Pool::twap_price().unwrap();
        assert!(twap < ORACLE_PRICE);
        assert_eq!(
            gamma,
            (u128::from(tao) * u128::from(twap) / u128::from(UNIT)) as u64
        );
        assert!(gamma > 99 * UNIT && gamma < 100 * UNIT, "{gamma}");
        assert_eq!(Payments::get(), vec![(on_base(wallet()), BASE_CHAIN, 0)]);
        System::assert_has_event(
            Event::CreditsPurchased {
                bridge: BASE,
                nonce: Some(0),
                payer: on_base(wallet()),
                netuid: netuid(LIUM),
                service: SERVICE,
                tao: tao.into(),
                alpha_burned: (tao * ALPHA_PER_TAO).into(),
                gamma: gamma.into(),
            }
            .into(),
        );
        System::assert_has_event(
            Event::OrderSettled {
                bridge: BASE,
                nonce: 0,
                payer: payer(),
                source: SpokeAsset::Stable,
                amount: 100 * UNIT,
                destination: credits(SERVICE),
                amount_out: gamma,
            }
            .into(),
        );
        assert_eq!(
            Receipts::<Test>::get(BASE, 0).unwrap().outcome,
            Outcome::Settled { amount_out: gamma }
        );

        // Nothing rests anywhere on the way: no tUSD and no TAO in the hub's account, no
        // tUSD at the vault, and the vault holds the TAO that keeps its account and no
        // more. Nothing is paid on the spoke, so the hub sends it nothing.
        assert_hub_empty();
        let vault = Rails::alpha_vault();
        assert_eq!(Tusd::balance(&vault), TusdBalance::from(0));
        assert_eq!(
            Balances::free_balance(&vault),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        assert!(outbox().is_empty());
        // The limits counted the hundred dollars on the way in, and nothing on the way out.
        assert_eq!(room(None, Direction::Inbound), before.way_in - 100 * UNIT);
        assert_eq!(
            room(Some(LIUM), Direction::Inbound),
            before.subnet_way_in - 100 * UNIT
        );
        assert_eq!(room(None, Direction::Outbound), 10_000 * UNIT);
        assert_eq!(room(Some(LIUM), Direction::Outbound), 5_000 * UNIT);
        assert_invariants();
    });
}

#[test]
fn a_deposit_that_cannot_become_credit_is_undone_and_refunded() {
    new_test_ext().execute_with(|| {
        open_service();
        let wide = limits(1_000_000, 1_000, 10_000, 5_000);
        set_limits(wide);

        // Less credit than the payer accepts.
        let mut order = deposit();
        order.min_out = 100 * UNIT;
        refused(order, Error::<Test>::SlippageExceeded);

        // The deadline has passed: the clock reads 1,000 seconds.
        let mut order = deposit();
        order.deadline = 999;
        refused(order, Error::<Test>::Expired);

        // More than the limit of one message.
        set_limits(limits(1_000_000, 99, 10_000, 5_000));
        refused(deposit(), Error::<Test>::AboveMessageLimit);

        // More than the chain's hourly rate has room for.
        set_limits(limits(1_000_000, 1_000, 99, 5_000));
        refused(deposit(), Error::<Test>::RateLimited);

        // More than the subnet's hourly rate has room for.
        set_limits(limits(1_000_000, 1_000, 10_000, 99));
        refused(deposit(), Error::<Test>::RateLimited);

        // More than the chain's portals may hold.
        set_limits(limits(99, 1_000, 10_000, 5_000));
        refused(deposit(), Error::<Test>::EscrowCapExceeded);

        // Less than the least of one deposit.
        let mut dear = wide;
        dear.min_deposit = (101 * UNIT).into();
        set_limits(dear);
        refused(deposit(), Error::<Test>::BelowMinimumDeposit);
        set_limits(wide);

        // More than the bridge's own cap.
        let route = pallet_tusd::Bridges::<Test>::get(BASE).unwrap().route;
        let set_cap = |cap: u64| {
            assert_ok!(Tusd::set_bridge(
                RuntimeOrigin::root(),
                BASE,
                route,
                cap.into(),
                (u64::MAX / 4).into(),
                1
            ));
        };
        set_cap(99 * UNIT);
        refused(deposit(), pallet_tusd::Error::<Test>::MintCapExceeded);
        set_cap(u64::MAX / 4);

        // The guardian stopped the pool.
        let accumulator = pallet_liquidity_book::Accumulator::<Test>::get();
        assert_ok!(Pool::set_enabled(RuntimeOrigin::signed(GUARDIAN), false));
        refused(
            deposit(),
            pallet_liquidity_book::Error::<Test>::PoolDisabled,
        );
        // Enabled again, the pool's price over time starts anew: it is not established.
        assert_ok!(Pool::set_enabled(RuntimeOrigin::root(), true));
        refused(deposit(), Error::<Test>::TwapUnavailable);
        pallet_liquidity_book::Accumulator::<Test>::put(accumulator);

        // No such service.
        refused(
            order_for(Destination::Credits {
                netuid: netuid(LIUM),
                service: STRANGER,
                beneficiary: wallet(),
            }),
            NO_SERVICE,
        );

        // Credit for the zero address.
        refused(
            order_for(Destination::Credits {
                netuid: netuid(LIUM),
                service: SERVICE,
                beneficiary: H160::zero(),
            }),
            Error::<Test>::InvalidRoute,
        );

        // The subnet is gone.
        set_subnet_status(LIUM, SubnetStatus::Absent);
        refused(deposit(), NOT_LIVE);
        set_subnet_status(LIUM, SubnetStatus::Live { generation: 1 });

        // After all of them, a deposit still becomes credit: nothing was left behind.
        let gamma = settled(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE));
        assert_eq!(
            Spent::get((netuid(LIUM), SERVICE, on_base(wallet()))),
            gamma
        );
        assert_eq!(outstanding(BASE), 100 * UNIT);
        assert_invariants();
    });
}

fn order_for(destination: Destination<AccountId>) -> Order<AccountId> {
    order(SpokeAsset::Stable, 100 * UNIT, destination)
}

/// The gateway delivers the next order of `bridge`: a deposit of a hundred dollars for
/// credits at the service, for the wallet. Returns what the hub made of it.
fn deposit_through(bridge: u32) -> Outcome {
    let nonce = NextOrder::<Test>::get(bridge);
    assert_ok!(execute_on(bridge, Order { nonce, ..deposit() }));
    Receipts::<Test>::get(bridge, nonce).unwrap().outcome
}

/// The credit is for the address on the chain that the deposit came from. The same
/// address on another chain is another payer: a contract wallet there may be someone
/// else's.
#[test]
fn credit_is_for_an_address_on_the_chain_of_the_deposit() {
    new_test_ext().execute_with(|| {
        open_service();
        let on_ethereum = Payer::Evm {
            chain_id: 1,
            address: wallet(),
        };

        let Outcome::Settled { amount_out: base } = deposit_through(BASE) else {
            panic!("a deposit on Base settles");
        };
        let Outcome::Settled {
            amount_out: ethereum,
        } = deposit_through(ETHEREUM)
        else {
            panic!("a deposit on Ethereum settles");
        };

        assert_eq!(Spent::get((netuid(LIUM), SERVICE, on_base(wallet()))), base);
        assert_eq!(
            Spent::get((netuid(LIUM), SERVICE, on_ethereum.clone())),
            ethereum
        );
        assert_eq!(Spent::iter().count(), 2);
        assert_eq!(
            Payments::get(),
            vec![
                (on_base(wallet()), BASE_CHAIN, 0),
                (on_ethereum, ETHEREUM_CHAIN, 0)
            ]
        );
        assert_invariants();
    });
}

/// An address is a payer only on an EVM chain: a deposit for credits through a bridge
/// of another kind of chain is refunded.
#[test]
fn credit_through_a_chain_without_addresses_is_refunded() {
    new_test_ext().execute_with(|| {
        open_service();
        const SOLANA: u32 = 1_399_811_149;
        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            OriginChain::Svm(SOLANA),
            WIDE_LIMITS
        ));
        assert_ok!(serve(SOLANA, OriginChain::Svm(SOLANA)));

        assert_eq!(
            deposit_through(SOLANA),
            Outcome::Refunded {
                error: Error::<Test>::InvalidRoute.into()
            }
        );
        assert_eq!(Spent::iter().count(), 0);
        assert_eq!(outstanding(SOLANA), 0);
    });
}

#[test]
fn a_paused_hub_takes_no_deposit_and_sends_no_refund() {
    new_test_ext().execute_with(|| {
        open_service();
        // The clock reads 1,000 seconds. The first deposit is good for an hour, the second
        // for a minute.
        let mut patient = deposit();
        patient.deadline = 4_600;
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));
        let before = trace();

        // The hub takes nothing and queues nothing: the deposit stays with the transport,
        // which delivers it again. A pause must stop a refund too.
        assert_eq!(execute(patient.clone()), Err(Error::<Test>::Paused.into()));
        assert_eq!(trace(), before);
        assert!(outbox().is_empty());
        assert_eq!(NextOrder::<Test>::get(BASE), 0);

        // The admin resumes within the deadline: the deposit becomes credit.
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        assert_ok!(execute(patient));
        assert!(matches!(
            Receipts::<Test>::get(BASE, 0).unwrap().outcome,
            Outcome::Settled { .. }
        ));

        // A deposit that waited past its deadline is refunded when the hub resumes.
        let mut hasty = deposit();
        hasty.deadline = 1_060;
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));
        assert_eq!(execute(hasty.clone()), Err(Error::<Test>::Paused.into()));
        Timestamp::set_timestamp(1_061_000);
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        refused(hasty, Error::<Test>::Expired);
    });
}

// ---------------------------------------------------------------- reserved

#[test]
fn lock_and_mint_is_reserved_and_does_nothing() {
    new_test_ext().execute_with(|| {
        fund_tao(ALICE, UNIT);
        let lock = |origin: RuntimeOrigin| {
            Rails::bridge_lock_gamma(
                origin,
                ALICE,
                netuid(LIUM),
                BASE_CHAIN,
                BridgeRecipient::Evm(wallet()),
                GammaBalance::from(UNIT),
            )
        };
        // The call exists, for a signed account as it will, and always fails.
        assert_noop!(
            lock(RuntimeOrigin::signed(ALICE)),
            Error::<Test>::LockAndMintDisabled
        );
        assert_noop!(lock(RuntimeOrigin::root()), DispatchError::BadOrigin);

        // The hub queues no message that mints wrapped gamma.
        assert_noop!(
            Rails::enqueue(
                BASE,
                Message::MintGamma {
                    netuid: netuid(LIUM),
                    to: wallet(),
                    amount: UNIT,
                }
            ),
            Error::<Test>::LockAndMintDisabled
        );
        // And no gamma is in escrow, for any subnet or chain.
        assert_eq!(BridgeEscrow::<Test>::iter().count(), 0);
        assert_eq!(
            BridgeEscrow::<Test>::get(NetUid::from(LIUM), BASE_CHAIN),
            GammaBalance::from(0)
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- a round trip through tUSD

/// What `who` holds of tUSD, in rao of a dollar.
fn tusd_of(who: AccountId) -> u64 {
    pallet_tusd::Pallet::<Test>::balance(&who).into()
}

/// What the exits in `sent` pay on the spoke.
fn paid_out(sent: Vec<Outbound>) -> u64 {
    sent.into_iter()
        .filter_map(|outbound| match outbound.message {
            Message::Credit {
                amount,
                refund: false,
                ..
            } => Some(amount),
            _ => None,
        })
        .sum()
}

/// A deposit for tUSD and an exit of that tUSD to the stablecoin offset each other in the
/// windows of their chain: one payer who goes round and round, at the full hourly rate,
/// as fast as the gross windows admit, shuts out nobody, and only what the chain takes in
/// or pays out net counts.
#[test]
fn a_round_trip_through_tusd_nets_in_the_chain_windows() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        // BOB, an honest user, has tUSD from an earlier hour.
        settled(
            SpokeAsset::Stable,
            300 * UNIT,
            Destination::NativeTusd { to: BOB },
        );
        pass_blocks(LIMIT_PERIOD);

        for _ in 0..3 {
            // ALICE deposits the whole hourly rate to herself on Bittensor: the way in is
            // full...
            settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
            assert_eq!(room(None, Direction::Inbound), 0);
            assert_eq!(room(None, Direction::Outbound), 1_000 * UNIT);
            // ...and exits all of it: the exit takes back what the deposit used, and
            // uses nothing of the way out.
            flush();
            let held = tusd_of(ALICE);
            assert_ok!(Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                held,
                to_wallet(),
                0,
            ));
            assert_eq!(paid_out(flush()), held);
            assert_eq!(room(None, Direction::Inbound), 1_000 * UNIT);
            assert_eq!(room(None, Direction::Outbound), 1_000 * UNIT);
            // The gross windows admit three times the hourly rate in an hour: three round
            // trips of the rate an hour.
            pass_blocks(LIMIT_PERIOD / 3);
        }

        // Every other user's deposit and exit go through.
        assert_eq!(
            settled(
                SpokeAsset::Stable,
                5 * UNIT,
                Destination::NativeTusd { to: BOB }
            ),
            5 * UNIT
        );
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(BOB),
            BASE,
            NativeAsset::Tusd,
            100 * UNIT,
            to_wallet(),
            0,
        ));
        // An exit with nothing to take back uses the way out as before, and the deposit
        // after it takes that back.
        assert_eq!(room(None, Direction::Inbound), 1_000 * UNIT);
        assert_eq!(room(None, Direction::Outbound), 905 * UNIT);
        assert_invariants();
    });
}

#[test]
fn only_the_admin_sets_the_tusd_fee() {
    new_test_ext().execute_with(|| {
        // The mock's chains start without a fee; the runtime's with 10 basis points.
        assert_eq!(crate::TusdFee::<Test>::get(BASE_CHAIN), 0);
        for origin in [
            RuntimeOrigin::signed(ALICE),
            RuntimeOrigin::signed(GUARDIAN),
            RuntimeOrigin::none(),
        ] {
            assert_noop!(
                Rails::set_tusd_fee(origin.clone(), BASE_CHAIN, 10),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Rails::pay_treasury(origin, ALICE, UNIT.into()),
                DispatchError::BadOrigin
            );
        }
        // A fee of more than the whole amount is refused.
        assert_noop!(
            Rails::set_tusd_fee(RuntimeOrigin::root(), BASE_CHAIN, 10_001),
            Error::<Test>::InvalidFee
        );
        assert_ok!(Rails::set_tusd_fee(RuntimeOrigin::root(), BASE_CHAIN, 10));
        assert_eq!(crate::TusdFee::<Test>::get(BASE_CHAIN), 10);
        // Each chain has its own.
        assert_eq!(crate::TusdFee::<Test>::get(ETHEREUM_CHAIN), 0);
        System::assert_has_event(
            Event::TusdFeeSet {
                chain: BASE_CHAIN,
                basis_points: 10,
            }
            .into(),
        );
    });
}

/// Each leg of a round trip through tUSD keeps the fee of its chain for the treasury, in
/// tUSD, and the quotes say what is left. No other route pays it.
#[test]
fn each_leg_of_a_round_trip_pays_the_fee_to_the_treasury() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        assert_ok!(Rails::set_tusd_fee(RuntimeOrigin::root(), BASE_CHAIN, 10));
        let treasury = Rails::treasury_account();

        // The deposit: 10 basis points of 1,000 dollars stay with the treasury.
        assert_eq!(
            Rails::quote_order(BASE, SpokeAsset::Stable, 1_000 * UNIT, to_alice()),
            Ok(999 * UNIT)
        );
        assert_eq!(
            settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice()),
            999 * UNIT
        );
        assert_eq!(tusd_of(ALICE), 999 * UNIT);
        assert_eq!(tusd_of(treasury.clone()), UNIT);
        System::assert_has_event(
            Event::TusdFeeTaken {
                bridge: BASE,
                tusd: UNIT.into(),
            }
            .into(),
        );
        // The windows count what the leg brought.
        assert_eq!(room(None, Direction::Inbound), 0);
        flush();

        // The exit: the fee is rounded up, and the spoke pays the rest. The exit takes
        // back what it brings of the way in.
        let fee = 999 * UNIT / 1_000;
        assert_eq!(
            Rails::quote_bridge_out(&ALICE, BASE, NativeAsset::Tusd, 999 * UNIT, to_wallet()),
            Ok(999 * UNIT - fee)
        );
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            999 * UNIT,
            to_wallet(),
            999 * UNIT - fee,
        ));
        assert_eq!(paid_out(flush()), 999 * UNIT - fee);
        assert_eq!(tusd_of(ALICE), 0);
        assert_eq!(tusd_of(treasury.clone()), UNIT + fee);
        assert_eq!(room(None, Direction::Inbound), 999 * UNIT);
        assert_eq!(room(None, Direction::Outbound), 1_000 * UNIT);
        // The fee is tUSD that the vault still backs.
        assert_eq!(outstanding(BASE), UNIT + fee);

        // A minimum above what is left after the fee fails as a whole.
        settled(SpokeAsset::Stable, 100 * UNIT, to_alice());
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                99_900_000_000,
                to_wallet(),
                99_900_000_000,
            ),
            Error::<Test>::SlippageExceeded
        );
        let mut order = order(SpokeAsset::Stable, 100 * UNIT, to_alice());
        order.min_out = 100 * UNIT;
        let nonce = order.nonce;
        assert_ok!(execute(order));
        assert_eq!(
            Receipts::<Test>::get(BASE, nonce).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::SlippageExceeded.into()
            }
        );

        // Other routes pay no such fee: a deposit for canonical TAO on the spoke.
        let held = tusd_of(treasury.clone());
        settled(
            SpokeAsset::Stable,
            100 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_eq!(tusd_of(treasury.clone()), held);

        // The admin pays out of the treasury.
        assert_ok!(Rails::pay_treasury(RuntimeOrigin::root(), BOB, held.into()));
        assert_eq!(tusd_of(treasury), 0);
        assert_eq!(tusd_of(BOB), held);
        assert_invariants();
    });
}

/// An empty treasury cannot hold less than the least balance of tUSD: a leg whose fee is
/// below it pays none, and goes through.
#[test]
fn an_empty_treasury_takes_no_fee_below_the_least_balance() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_tusd_fee(RuntimeOrigin::root(), BASE_CHAIN, 10));
        let treasury = Rails::treasury_account();
        // 10 basis points of 5 dollars are half a cent.
        assert_eq!(settled(SpokeAsset::Stable, 5 * UNIT, to_alice()), 5 * UNIT);
        assert_eq!(tusd_of(treasury.clone()), 0);
        // Once the treasury holds something, every fee counts.
        settled(SpokeAsset::Stable, 10 * UNIT, to_alice());
        assert_eq!(tusd_of(treasury.clone()), UNIT / 100);
        assert_eq!(
            settled(SpokeAsset::Stable, 5 * UNIT, to_alice()),
            5 * UNIT - UNIT / 200
        );
        assert_eq!(tusd_of(treasury), UNIT / 100 + UNIT / 200);
        assert_invariants();
    });
}

/// What the vault pays out of stablecoin in one window, beyond the stablecoin that came in
/// during that window, stays within the chain's hourly rate. A sale of canonical TAO for
/// TAO on Bittensor brings no stablecoin into the vault, so an exit of tUSD does not take
/// its room on the way in back (audit 2026-12-28 round 2, M-2).
#[test]
fn a_netted_exit_does_not_take_back_what_a_token_sale_brought() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 500, 500, 1_000_000));

        // Earlier hours: canonical TAO for a wallet on the spoke, and 1,000 tUSD for ALICE.
        let shares = settled(
            SpokeAsset::Stable,
            500 * UNIT,
            Destination::Tao { to: wallet() },
        );
        pass_blocks(LIMIT_PERIOD);
        settled(SpokeAsset::Stable, 500 * UNIT, to_alice());
        pass_blocks(LIMIT_PERIOD);
        settled(SpokeAsset::Stable, 500 * UNIT, to_alice());
        pass_blocks(LIMIT_PERIOD);
        flush();
        assert_eq!(room(None, Direction::Inbound), 500 * UNIT);
        assert_eq!(room(None, Direction::Outbound), 500 * UNIT);

        // One window, no stablecoin comes in. Half the canonical TAO is sold for TAO on
        // Bittensor: it fills part of the way in, and brings no stablecoin.
        settled(
            SpokeAsset::Tao,
            shares / 2,
            Destination::NativeTao { to: BOB },
        );
        let sold = 500 * UNIT - room(None, Direction::Inbound);
        assert!(sold > 100 * UNIT, "sale counted {sold}");

        let exit = |tusd: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                tusd,
                to_wallet(),
                0,
            )
        };
        // The first exit finds nothing of a deposit to take back, and uses the way out;
        // the second does not fit what is left of it.
        assert_ok!(exit(sold));
        assert_eq!(room(None, Direction::Inbound), 500 * UNIT - sold);
        assert_noop!(exit(500 * UNIT), Error::<Test>::RateLimited);

        let paid = paid_out(flush());
        assert!(
            paid <= 500 * UNIT,
            "the vault paid {paid} rao of stablecoin in one window with none coming in; \
             the chain's hourly rate is 500 dollars"
        );
        assert_invariants();
    });
}

/// Every leg of a round trip counts in full in the gross window of its direction, three
/// times the chain's hourly rate, which netting never lowers. So round trips that net to
/// nothing, also with deposits that were forged, pay out at most three times the rate of
/// the stablecoin in an hour. An order that is refunded leaves the gross windows and what
/// a leg may take back as they were.
#[test]
fn round_trips_pay_out_at_most_three_times_the_hourly_rate_in_an_hour() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        // BOB has tUSD from an earlier hour.
        settled(
            SpokeAsset::Stable,
            500 * UNIT,
            Destination::NativeTusd { to: BOB },
        );
        pass_blocks(LIMIT_PERIOD);
        flush();
        let exit = |who: AccountId, tusd: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(who),
                BASE,
                NativeAsset::Tusd,
                tusd,
                to_wallet(),
                0,
            )
        };
        let round_trips_left = |direction: Direction| {
            crate::GrossWindows::<Test>::get(BASE_CHAIN, direction)
                .under_new_terms(System::block_number() as u32, 3_000 * UNIT, LIMIT_PERIOD)
                .available_at(System::block_number() as u32)
        };

        let mut paid = 0;
        for round in 1..=3u64 {
            settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
            assert_ok!(exit(ALICE, 1_000 * UNIT));
            paid += paid_out(flush());
            // The chain's windows net to nothing, and the gross ones fill.
            assert_eq!(
                round_trips_left(Direction::Inbound),
                (3 - round) * 1_000 * UNIT
            );
            assert_eq!(
                round_trips_left(Direction::Outbound),
                (3 - round) * 1_000 * UNIT
            );
        }
        assert_eq!(paid, 3_000 * UNIT);
        assert_eq!(room(None, Direction::Inbound), 0);
        assert_eq!(room(None, Direction::Outbound), 0);

        // A fourth round trip does not fit: neither its deposit nor an exit of tUSD that is
        // already on Bittensor.
        assert_eq!(
            refunded(SpokeAsset::Stable, UNIT, to_alice()),
            Error::<Test>::RateLimited.into()
        );
        assert_noop!(exit(BOB, UNIT), Error::<Test>::RateLimited);

        // A third of an hour later, a third of it is free again.
        pass_blocks(LIMIT_PERIOD / 3 + 1);
        let free = round_trips_left(Direction::Outbound);
        assert!((1_000 * UNIT..1_100 * UNIT).contains(&free), "free {free}");

        // A deposit for tUSD that is refunded counts in no window, gross or netted: an
        // exit after it finds nothing to take back.
        let mut order = order(SpokeAsset::Stable, 500 * UNIT, to_alice());
        order.min_out = 501 * UNIT;
        let nonce = order.nonce;
        assert_ok!(execute(order));
        assert!(matches!(
            Receipts::<Test>::get(BASE, nonce).unwrap().outcome,
            Outcome::Refunded { .. }
        ));
        assert_eq!(round_trips_left(Direction::Inbound), free);
        assert_ok!(exit(BOB, 500 * UNIT));
        assert_eq!(room(None, Direction::Outbound), 500 * UNIT);
        assert_eq!(round_trips_left(Direction::Outbound), free - 500 * UNIT);
        assert_invariants();
    });
}

/// What a leg of a round trip may take back gives back what it holds as the chain's window
/// does, also after the admin raised the rate: a deposit for tUSD takes back what exits of
/// tUSD still hold of the way out, and never what a payment of canonical TAO used after
/// the change.
#[test]
fn a_higher_rate_lets_no_leg_take_back_what_other_routes_used() {
    new_test_ext().execute_with(|| {
        set_limits(limits(1_000_000, 1_000, 1_000, 1_000_000));
        settled(SpokeAsset::Stable, 800 * UNIT, to_alice());
        pass_blocks(LIMIT_PERIOD);
        flush();
        // An exit with nothing to take back: 800 on the way out.
        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            800 * UNIT,
            to_wallet(),
            0,
        ));
        set_limits(limits(1_000_000, 1_000, 2_000, 1_000_000));
        // A fifth of an hour at the slower rate gives back 200 of it.
        pass_blocks(LIMIT_PERIOD / 5);
        settled(
            SpokeAsset::Stable,
            300 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_eq!(room(None, Direction::Outbound), (2_000 - 600 - 300) * UNIT);
        // Another fifth at the new rate gives back 400 more, of what the exit left.
        pass_blocks(LIMIT_PERIOD / 5);
        assert_eq!(room(None, Direction::Outbound), (2_000 - 200 - 300) * UNIT);
        // A deposit for tUSD takes back the 200 of the exit, and leaves the 300 of the
        // payment of canonical TAO.
        settled(SpokeAsset::Stable, 1_000 * UNIT, to_alice());
        assert_eq!(room(None, Direction::Outbound), (2_000 - 300) * UNIT);
        assert_invariants();
    });
}
