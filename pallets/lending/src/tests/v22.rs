//! The v2.2 rules: the cover of one short `C + P >= M * max(P, q * S)`, the shorting switch,
//! burned interest and the migration from the v2.1 layout.

use codec::Encode;
use frame_support::{
    BoundedVec, assert_noop, assert_ok,
    storage::{storage_prefix, unhashed},
    traits::{GetStorageVersion, PalletInfoAccess, StorageVersion},
    weights::WeightMeter,
};
use subtensor_runtime_common::NetUid;

use super::mock::*;
use crate::{
    DeregParamsStore, Error, Event, HasMigrationRun, IsShortingEnabled, LendingInterface,
    LendingParamsStore, LendingPoolInterface, PendingDeregParams, PendingLendingParams,
    PendingShortParams, Positions, ShortParamsStore, SyntheticOutstanding,
    migrations::migrate_to_v2,
    params::{DeregParams, LendingParams, RAO, ShortParams},
    types::{Position, Side},
};

const ALICE: AccountId = 1;
const BOB: AccountId = 2;
const CAROL: AccountId = 3;
const SN1: u16 = 1;
/// The launch cover multiple `M`.
const M: u64 = 4;

fn sn1() -> NetUid {
    NetUid::from(SN1)
}

fn tao(n: u64) -> u64 {
    n * RAO
}

fn alpha(n: u64) -> u64 {
    n * RAO
}

fn signed(who: AccountId) -> RuntimeOrigin {
    RuntimeOrigin::signed(who)
}

/// Subnet 1 with a 5,000 TAO / 50,000 alpha pool (spot and slow price 0.1), shorting on and
/// everybody funded with 10,000 TAO.
fn live() -> sp_io::TestExternalities {
    let mut ext = migrated_ext();
    ext.execute_with(|| {
        set_pool(SN1, tao(5_000), alpha(50_000));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        for who in [ALICE, BOB, CAROL] {
            set_balance(who, tao(10_000));
        }
    });
    ext
}

/// [`live`] after the pool rose eight times: it trades at 0.8 while the slow price still
/// reads 0.1.
fn pumped() -> sp_io::TestExternalities {
    let mut ext = live();
    ext.execute_with(|| set_pool(SN1, tao(16_000), alpha(20_000)));
    ext
}

fn short(who: AccountId) -> Position<u64> {
    Positions::<Test>::get((who, sn1(), Side::Short)).expect("the short is open")
}

fn is_open(who: AccountId) -> bool {
    Positions::<Test>::contains_key((who, sn1(), Side::Short))
}

/// `floor(q * S)` at the slow price the pallet reads now.
fn debt(q: u64) -> u64 {
    u64::try_from((u128::from(q) * FakePool::slow_price(sn1()).to_bits()) >> 64).expect("fits")
}

fn open(who: AccountId, q: u64, collateral: u64) -> frame_support::dispatch::DispatchResult {
    Lending::open_short(signed(who), sn1(), q, collateral, 0)
}

fn increase(who: AccountId, q: u64, collateral: u64) -> frame_support::dispatch::DispatchResult {
    Lending::increase_short(signed(who), sn1(), q, collateral, 0)
}

fn close(who: AccountId, q: u64) -> frame_support::dispatch::DispatchResult {
    Lending::close_short(signed(who), sn1(), q, u64::MAX)
}

/// Everything TAO can be in the mock: free balances (holders and custody), the pool and what
/// was recycled or burned.
fn all_tao() -> u128 {
    total_balances()
        + u128::from(FakePool::pool_tao(sn1()))
        + u128::from(FakePool::pool_tao(NetUid::from(2)))
        + u128::from(recycled_tao())
        + u128::from(burned_tao())
}

/// The interest charges of the current block.
fn charged() -> u64 {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged { burned, .. } => Some(burned),
            _ => None,
        })
        .sum()
}

// The cover of one short.

#[test]
fn an_open_is_covered_at_exactly_m_times_its_debt_and_not_one_rao_below() {
    live().execute_with(|| {
        let q = alpha(200);
        let quote = Lending::quote_open_short(sn1(), q).expect("quote");
        // At spot = S the sale pays less than `q * S` (fee and slippage): the debt is the term.
        assert!(quote.proceeds < debt(q));
        assert_eq!(quote.coverage_need, M * debt(q));
        assert_eq!(quote.min_collateral, M * debt(q) - quote.proceeds);

        assert_noop!(
            open(ALICE, q, quote.min_collateral - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(ALICE, q, quote.min_collateral));
        let pos = short(ALICE);
        assert_eq!(pos.collateral + pos.leg.proceeds(), M * debt(q));
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn an_open_above_the_slow_price_is_covered_on_its_proceeds() {
    pumped().execute_with(|| {
        let q = alpha(150);
        let quote = Lending::quote_open_short(sn1(), q).expect("quote");
        // The pool pays about eight times `q * S`: the proceeds are the term.
        assert!(quote.proceeds > 7 * debt(q));
        assert_eq!(quote.coverage_need, M * quote.proceeds);
        assert_eq!(quote.min_collateral, (M - 1) * quote.proceeds);

        assert_noop!(
            open(ALICE, q, quote.min_collateral - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(ALICE, q, quote.min_collateral));
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn an_increase_is_covered_at_exactly_m_times_the_grown_debt() {
    live().execute_with(|| {
        let first = Lending::quote_open_short(sn1(), alpha(200)).expect("quote");
        assert_ok!(open(ALICE, alpha(200), first.min_collateral));
        // The open left the short exactly covered; growing it needs the cover of the whole.
        let quote = Lending::quote_increase_short(&ALICE, sn1(), alpha(100)).expect("quote");
        let proceeds = first.proceeds + quote.proceeds;
        let need = M * debt(alpha(300)).max(proceeds);
        assert_eq!(quote.coverage_need, need);
        assert_eq!(quote.min_collateral, need - first.min_collateral - proceeds);

        assert_noop!(
            increase(ALICE, alpha(100), quote.min_collateral - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(increase(ALICE, alpha(100), quote.min_collateral));
        let pos = short(ALICE);
        assert_eq!(pos.collateral + pos.leg.proceeds(), need);
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn a_partial_close_must_leave_the_short_covered_or_less_stretched() {
    live().execute_with(|| {
        let quote = Lending::quote_open_short(sn1(), alpha(200)).expect("quote");
        assert_ok!(open(ALICE, alpha(200), quote.min_collateral));
        next_block();
        // The pool rises to 0.5 with the slow price: the buy-back of half takes more of the
        // holdings than half, so what is left is neither covered nor less stretched.
        set_pool(SN1, tao(25_000), alpha(50_000));
        set_slow_price(SN1, px(5, 10));
        assert_noop!(close(ALICE, alpha(100)), Error::<Test>::CoverageNotMet);
        // With the cover of what is left on top, the same close passes.
        let left = M * debt(alpha(100));
        assert_ok!(Lending::add_collateral(signed(ALICE), sn1(), left));
        assert_ok!(close(ALICE, alpha(100)));
        let pos = short(ALICE);
        assert!(pos.collateral + pos.leg.proceeds() >= left);
        assert_ok!(Lending::do_try_state());
    });
}

/// The whole-book stress of v2.1 is gone: the book of the other shorts moves neither the
/// cover nor the collateral of an open.
#[test]
fn the_book_of_other_shorts_does_not_move_the_cover() {
    live().execute_with(|| {
        let alone = Lending::quote_open_short(sn1(), alpha(200)).expect("quote");
        SyntheticOutstanding::<Test>::insert(sn1(), alpha(40_000));
        let crowded = Lending::quote_open_short(sn1(), alpha(200)).expect("quote");
        assert_eq!(crowded, alone);
        assert_ok!(open(ALICE, alpha(200), alone.min_collateral));
    });
}

// PROTECTED_REGRESSION: a short's cover values it at max(P, q * S), never at q * S alone
// (owner-approved design R5). With spot above S a short re-minted every block was covered by
// its own sale proceeds under a q * S cover, so the minter posted no collateral and gained
// about 1,144 TAO at an eight-times rise on a 5,000 TAO pool (Igor V6).
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_remint_loop_above_the_slow_price_is_not_covered_by_its_proceeds_and_gains_nothing() {
    pumped().execute_with(|| {
        let start = FakePool::tao_balance(&ALICE);
        let pool = FakePool::pool_tao(sn1());
        let q = alpha(150);

        // Open and close, a new short every block.
        for round in 0..20 {
            let quote = Lending::quote_open_short(sn1(), q).expect("quote");
            // The sale alone pays more than `M * q * S`: a cover on `q * S` asks for nothing.
            assert!(quote.proceeds > M * debt(q), "round {round}");
            assert_noop!(open(ALICE, q, 0), Error::<Test>::CoverageNotMet);
            // Nor does the collateral of a `q * S` cover on top of the proceeds pass.
            assert_noop!(open(ALICE, q, M * debt(q)), Error::<Test>::CoverageNotMet);
            assert_eq!(quote.min_collateral, (M - 1) * quote.proceeds);
            assert_noop!(
                open(ALICE, q, quote.min_collateral - 1),
                Error::<Test>::CoverageNotMet
            );
            assert_ok!(open(ALICE, q, quote.min_collateral));
            next_block();
            assert_ok!(close(ALICE, u64::MAX));
            assert!(!is_open(ALICE));
            assert!(FakePool::tao_balance(&ALICE) < start, "round {round}");
            next_block();
        }

        // One short, re-minted by an increase every block.
        let quote = Lending::quote_open_short(sn1(), q).expect("quote");
        assert_ok!(open(ALICE, q, quote.min_collateral));
        for round in 0..20 {
            next_block();
            let stub = alpha(100);
            let quote = Lending::quote_increase_short(&ALICE, sn1(), stub).expect("quote");
            assert!(quote.proceeds > M * debt(stub), "round {round}");
            assert_noop!(increase(ALICE, stub, 0), Error::<Test>::CoverageNotMet);
            assert_noop!(
                increase(ALICE, stub, quote.min_collateral - 1),
                Error::<Test>::CoverageNotMet
            );
            assert_ok!(increase(ALICE, stub, quote.min_collateral));
            let pos = short(ALICE);
            // Whatever was minted, the short holds `M` times the proceeds of all of it.
            assert!(pos.collateral + pos.leg.proceeds() >= M * pos.leg.proceeds());
        }
        assert_ok!(Lending::do_try_state());
        next_block();
        assert_ok!(close(ALICE, u64::MAX));

        // The minter holds no position and no alpha, and less TAO than it started with: the
        // loop paid fees and interest and gained nothing.
        assert!(!is_open(ALICE));
        assert_eq!(FakePool::held_alpha(&ALICE, sn1()), 0);
        assert_eq!(SyntheticOutstanding::<Test>::get(sn1()), 0);
        assert!(FakePool::tao_balance(&ALICE) < start);
        // Nor did the pool pay for it.
        assert!(FakePool::pool_tao(sn1()) >= pool);
        assert_ok!(Lending::do_try_state());
    });
}

// The shorting switch.

#[test]
fn with_shorting_off_only_opens_and_increases_stop() {
    live().execute_with(|| {
        assert_ok!(open(ALICE, alpha(200), tao(65)));
        assert_ok!(open(BOB, alpha(200), tao(65)));
        next_block();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_eq!(
            lending_events(),
            vec![Event::IsShortingEnabledSet { enabled: false }]
        );
        assert!(!Lending::params_view().is_shorting_enabled);

        // Opens and increases, and their quotes, are refused.
        assert_noop!(
            open(CAROL, alpha(200), tao(65)),
            Error::<Test>::ShortingDisabled
        );
        assert_noop!(
            increase(ALICE, alpha(10), tao(65)),
            Error::<Test>::ShortingDisabled
        );
        assert_eq!(
            Lending::quote_open_short(sn1(), alpha(200)),
            Err(Error::<Test>::ShortingDisabled.into())
        );
        assert_eq!(
            Lending::quote_increase_short(&ALICE, sn1(), alpha(10)),
            Err(Error::<Test>::ShortingDisabled.into())
        );

        // A top-up and a partial close go through.
        assert_ok!(Lending::add_collateral(signed(ALICE), sn1(), tao(5)));
        assert_ok!(close(ALICE, alpha(50)));
        assert_eq!(short(ALICE).leg.alpha(), alpha(150));

        // The scheduled charge is taken from both shorts and burned.
        let recycled = recycled_tao();
        run_to(short(BOB).charge_at);
        assert!(charged() > 0);
        assert_eq!(recycled_tao(), recycled + charged());

        // A short out of collateral defaults at its next charge.
        let bob = short(BOB);
        let custody = Lending::custody_of(Side::Short, &BOB, sn1(), bob.opened_at);
        set_balance(custody, 1 + bob.leg.proceeds() + bob.deposit);
        Positions::<Test>::insert(
            (BOB, sn1(), Side::Short),
            Position {
                collateral: 1,
                ..bob
            },
        );
        run_to(bob.charge_at);
        assert!(lending_events().contains(&Event::ShortDefaulted {
            who: BOB,
            netuid: sn1(),
            residual_alpha: alpha(200),
            proceeds_to_pool: bob.leg.proceeds(),
        }));
        assert!(!is_open(BOB));

        // The full close returns what is left.
        let free = FakePool::tao_balance(&ALICE);
        assert_ok!(close(ALICE, u64::MAX));
        assert!(!is_open(ALICE));
        assert!(FakePool::tao_balance(&ALICE) > free);
        assert_ok!(Lending::do_try_state());

        // Back on, a short opens again.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(open(CAROL, alpha(200), tao(65)));
    });
}

#[test]
fn with_shorting_off_a_dissolution_still_settles_the_shorts() {
    live().execute_with(|| {
        assert_ok!(open(ALICE, alpha(200), tao(65)));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        run_to(50);
        <Lending as LendingInterface<AccountId>>::on_dissolve_flag(sn1());
        assert!(<Lending as LendingInterface<AccountId>>::on_dissolve(
            sn1(),
            &mut WeightMeter::new()
        ));
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::ShortSettledOnDissolution { who: ALICE, paid, .. } if *paid > 0
        )));
        assert!(!is_open(ALICE));
        assert_eq!(SyntheticOutstanding::<Test>::get(sn1()), 0);
        assert_ok!(Lending::do_try_state());
    });
}

// Burned interest.

#[test]
fn every_interest_payment_is_recycled_and_none_reaches_the_pool() {
    live().execute_with(|| {
        let total = all_tao();
        assert_ok!(open(ALICE, alpha(200), tao(65)));
        assert_ok!(open(BOB, alpha(200), tao(65)));
        let pool = FakePool::pool_tao(sn1());
        let mut interest = 0;

        // A touch, then a day of scheduled charges.
        run_to(100);
        assert_ok!(Lending::add_collateral(signed(ALICE), sn1(), tao(1)));
        interest += charged();
        for _ in 0..7_200 {
            next_block();
            interest += charged();
        }
        assert!(interest > 0);
        assert_eq!(recycled_tao(), interest);
        assert_eq!(FakePool::pool_tao(sn1()), pool);
        assert_eq!(all_tao(), total);

        // A default burns the collateral left as interest and the deposit; the pool takes the
        // proceeds alone.
        let bob = short(BOB);
        let custody = Lending::custody_of(Side::Short, &BOB, sn1(), bob.opened_at);
        set_balance(custody, 1_000 + bob.leg.proceeds() + bob.deposit);
        let total = all_tao();
        Positions::<Test>::insert(
            (BOB, sn1(), Side::Short),
            Position {
                collateral: 1_000,
                ..bob
            },
        );
        run_to(bob.charge_at);
        assert!(!is_open(BOB));
        let alice_paid = charged() - 1_000;
        assert_eq!(recycled_tao(), interest + 1_000 + alice_paid);
        assert_eq!(FakePool::pool_tao(sn1()), pool + bob.leg.proceeds());
        assert_eq!(all_tao(), total);
        assert_ok!(Lending::do_try_state());
    });
}

// The migration from the v2.1 layout.

fn guard(name: &[u8]) -> BoundedVec<u8, frame_support::traits::ConstU32<32>> {
    BoundedVec::truncate_from(name.to_vec())
}

/// The storages v2.2 deletes, each a map by subnet but `RankGeneration`.
const DELETED: [&[u8]; 7] = [
    b"TwapRing",
    b"RankRing",
    b"RankPrice",
    b"RankRingGeneration",
    b"PoolTaoEma",
    b"InterestTotals",
    b"RankGeneration",
];

fn keys_under(item: &[u8]) -> bool {
    let prefix = storage_prefix(Lending::name().as_bytes(), item);
    unhashed::exists(&prefix) || unhashed::contains_prefixed_key(&prefix)
}

/// Rewinds the migrated state to the v2.1 layout: the rings and totals of 300 subnets, the
/// parameter groups and their pending twins as v2.1 encoded them, and `Enabled` set.
fn rewind_to_v21(lending: &LendingParams) {
    let pallet = Lending::name().as_bytes();
    for item in DELETED {
        let prefix = storage_prefix(pallet, item);
        if item == b"RankGeneration" {
            unhashed::put(&prefix, &7u32);
            continue;
        }
        for netuid in 0u16..300 {
            let key = [prefix.as_slice(), &netuid.encode()].concat();
            unhashed::put(&key, &[netuid; 24]);
        }
    }
    // The v2.1 fields in their order: no yield margin, and the TWAP window at the end.
    let old_lending = (
        lending.apr_bps,
        lending.rate_k,
        lending.rate_cap_bps,
        lending.rate_delay_blocks,
        lending.charge_interval_blocks,
        lending.min_pool_tao,
        lending.min_notional,
        lending.deposit,
        72u32,
        300u32,
    );
    unhashed::put(&LendingParamsStore::<Test>::hashed_key(), &old_lending);
    unhashed::put(
        &PendingLendingParams::<Test>::hashed_key(),
        &(old_lending, 9u64),
    );
    // `stress_bps`, `open_limit_bps`.
    unhashed::put(&ShortParamsStore::<Test>::hashed_key(), &(35_000u32, 50u32));
    unhashed::put(
        &PendingShortParams::<Test>::hashed_key(),
        &(30_000u32, 60u32),
    );
    // `zone_bps`, `pool_tao_ema_blocks`, `rank_window_days`, `max_long_positions_per_subnet`.
    let old_dereg = |longs: u32| (15_000u32, 7_200u32, 30u32, longs);
    unhashed::put(&DeregParamsStore::<Test>::hashed_key(), &old_dereg(77));
    unhashed::put(&PendingDeregParams::<Test>::hashed_key(), &old_dereg(78));
    IsShortingEnabled::<Test>::kill();
    unhashed::put(&storage_prefix(pallet, b"Enabled"), &true);
    HasMigrationRun::<Test>::remove(guard(b"lending_v2"));
    StorageVersion::new(1).put::<Lending>();
}

#[test]
fn the_v2_migration_deletes_the_rings_and_carries_the_parameters_and_the_switch() {
    migrated_ext().execute_with(|| {
        let lending = LendingParams {
            apr_bps: 1_500,
            ..Default::default()
        };
        rewind_to_v21(&lending);
        assert!(DELETED.iter().all(|item| keys_under(item)));

        migrate_to_v2::<Test>();

        for item in DELETED {
            assert!(!keys_under(item), "{}", String::from_utf8_lossy(item));
        }
        assert!(!keys_under(b"Enabled"));
        assert!(IsShortingEnabled::<Test>::get());
        assert_eq!(LendingParamsStore::<Test>::get(), lending);
        assert_eq!(PendingLendingParams::<Test>::get(), Some((lending, 9)));
        // The stress has no successor: the cover multiple, the floor discount and the spot gap
        // start at their launch values.
        let short = |open_limit_bps| ShortParams {
            open_limit_bps,
            ..ShortParams::default()
        };
        assert_eq!(
            (
                short(0).cover_bps,
                short(0).floor_discount_bps,
                short(0).spot_gap_bps
            ),
            (40_000, 500, 1_500)
        );
        assert_eq!(ShortParamsStore::<Test>::get(), short(50));
        assert_eq!(PendingShortParams::<Test>::get(), Some(short(60)));
        let dereg = |max_long_positions_per_subnet| DeregParams {
            max_long_positions_per_subnet,
        };
        assert_eq!(DeregParamsStore::<Test>::get(), dereg(77));
        assert_eq!(PendingDeregParams::<Test>::get(), Some(dereg(78)));
        assert_eq!(Lending::on_chain_storage_version(), 2);
        assert!(HasMigrationRun::<Test>::get(guard(b"lending_v2")));
        assert_ok!(Lending::do_try_state());

        // A second run reads its guard and changes nothing.
        let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
        migrate_to_v2::<Test>();
        assert_eq!(root, sp_io::storage::root(sp_runtime::StateVersion::V1));
    });
}

#[test]
fn the_v2_migration_gives_open_shorts_no_floor_and_carries_a_dissolution_under_way() {
    use crate::{
        DissolutionSettlements, DissolvingSubnets,
        dissolution::{Dissolving, Settlement, SettlementStage},
        math::fixed::Price,
        types::Leg,
    };

    live().execute_with(|| {
        assert_ok!(open(ALICE, alpha(200), tao(65)));
        let stored = short(ALICE);
        assert!(matches!(stored.leg, Leg::Short { floor, .. } if floor > Price::from_bits(0)));
        // The v2.1 short leg ended at its proceeds: the floor is the last sixteen bytes.
        let key = Positions::<Test>::hashed_key_for((ALICE, sn1(), Side::Short));
        let old = stored.encode();
        unhashed::put_raw(&key, &old[..old.len() - 16]);

        // Two dissolutions under way as v2.1 stored them (`t_flag`, `lending_alpha`,
        // `settled_tao`): subnet 2 still accruing, with no rate read yet, and subnet 3
        // settling at the dereg rate it read.
        let (accruing, settling) = (NetUid::from(2), NetUid::from(CHEAPEST));
        let rate = px(1, 4);
        for netuid in [accruing, settling] {
            unhashed::put(
                &DissolvingSubnets::<Test>::hashed_key_for(netuid),
                &(9u64, 5u64, 3u64),
            );
        }
        unhashed::put(
            &DissolutionSettlements::<Test>::hashed_key_for(accruing),
            &(0u8, 4u64, Price::from_bits(0), Some(BOB)),
        );
        unhashed::put(
            &DissolutionSettlements::<Test>::hashed_key_for(settling),
            &(1u8, 4u64, rate, Some(BOB)),
        );
        rewind_to_v21(&LendingParams::default());

        migrate_to_v2::<Test>();

        // The short is as it was, with a zero floor: it settles at the slow price.
        let mut expected = stored;
        if let Leg::Short { floor, .. } = &mut expected.leg {
            *floor = Price::from_bits(0);
        }
        assert_eq!(short(ALICE), expected);
        let record = Dissolving {
            lending_alpha: 5,
            settled_tao: 3,
        };
        assert_eq!(DissolvingSubnets::<Test>::get(accruing), Some(record));
        assert_eq!(DissolvingSubnets::<Test>::get(settling), Some(record));
        // The accruing settlement starts its walk again at the subnet's slow price; the other
        // finishes at the rate it read, from where it stood.
        assert_eq!(
            DissolutionSettlements::<Test>::get(accruing),
            Some(Settlement {
                stage: SettlementStage::Settling,
                at: 4,
                price: FakePool::slow_price(accruing),
                cursor: None,
            })
        );
        assert_eq!(
            DissolutionSettlements::<Test>::get(settling),
            Some(Settlement {
                stage: SettlementStage::Settling,
                at: 4,
                price: rate,
                cursor: Some(BOB),
            })
        );
    });
}

#[test]
fn the_v2_migration_does_nothing_on_a_chain_initialised_in_the_v22_layout() {
    migrated_ext().execute_with(|| {
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
        migrate_to_v2::<Test>();
        assert_eq!(root, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert!(IsShortingEnabled::<Test>::get());
    });
}

#[cfg(feature = "try-runtime")]
#[test]
fn the_v2_migration_passes_its_own_checks_on_v21_state() {
    use frame_support::traits::OnRuntimeUpgrade;

    use crate::migrations::MigrateToV2;

    migrated_ext().execute_with(|| {
        rewind_to_v21(&LendingParams::default());
        let state = MigrateToV2::<Test>::pre_upgrade().expect("pre");
        MigrateToV2::<Test>::on_runtime_upgrade();
        assert_ok!(MigrateToV2::<Test>::post_upgrade(state));
        // And on the state it leaves.
        let state = MigrateToV2::<Test>::pre_upgrade().expect("pre");
        MigrateToV2::<Test>::on_runtime_upgrade();
        assert_ok!(MigrateToV2::<Test>::post_upgrade(state));
    });
}
