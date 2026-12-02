//! A property test of the whole pallet: random sequences of opens, top-ups, closes, price
//! moves, parameter changes and blocks, on several subnets. After every step the state
//! invariants hold, and the step's events account for every change of alpha issuance, of
//! TAO issuance and of the residual book (invariants 1 to 10).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::SubnetAlphaIn;
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Event, LendingParamsStore, ShortParamsStore, WorkBudgetsStore,
    math::{short_cover, within_share},
    params::{ShortParams, WorkBudgets},
};

/// What the model expects of one subnet.
#[derive(Clone, Copy)]
struct Expected {
    alpha_issuance: u64,
    residual: u64,
}

fn run(seed: u64, steps: u32) {
    new_test_ext().execute_with(|| {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let subnets = [lending_subnet(), another_subnet(1), another_subnet(2)];
        let traders: Vec<U256> = (0..8).map(trader).collect();
        let mut expected: Vec<Expected> = subnets
            .iter()
            .map(|netuid| Expected {
                alpha_issuance: alpha_issuance(*netuid),
                residual: 0,
            })
            .collect();
        let mut tao_issued = tao_issuance();

        for step in 0..steps {
            let index = rng.range(0, 2) as usize;
            let netuid = subnets[index];
            let who = traders[rng.range(0, 7) as usize];
            System::reset_events();
            match rng.range(0, 99) {
                // Open, with a collateral around what the cover needs.
                0..=29 => {
                    let q = rng.range(60, 2_500) * RAO;
                    let quote = Lending::quote_open_short(netuid, q);
                    let collateral = match &quote {
                        Ok(quote) => {
                            quote.min_collateral * rng.range(90, 160) / 100 + rng.range(0, 3)
                        }
                        Err(_) => rng.range(0, 500) * RAO,
                    };
                    let had = position(who, netuid).is_some();
                    let opened =
                        Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0);
                    if let Err(error) = opened {
                        if let Err(quote_error) = quote {
                            // The quote's error is the open's, unless an earlier check of
                            // the caller came first.
                            assert!(
                                error == quote_error
                                    || error == crate::Error::<Test>::PositionExists.into()
                                    || error == crate::Error::<Test>::TooManyPositions.into(),
                                "seed {seed}"
                            );
                        }
                    } else {
                        assert!(!had);
                        let short = ShortParamsStore::<Test>::get();
                        let pos = position(who, netuid).unwrap();
                        // Invariant 4.
                        let cover = short_cover(pos.q, pos.proceeds, slow(netuid), short.cover_bps)
                            .unwrap();
                        assert!(pos.collateral + pos.proceeds >= cover, "seed {seed}");
                        // Invariant 5.
                        assert!(
                            within_share(
                                u128::from(books(netuid).2),
                                pool_tao(netuid),
                                short.max_short_share_bps
                            ),
                            "seed {seed} step {step}"
                        );
                    }
                }
                30..=39 => {
                    let _ = Lending::add_collateral(
                        RuntimeOrigin::signed(who),
                        netuid,
                        rng.range(0, 50) * RAO / 10,
                    );
                }
                40..=52 => {
                    let quote = Lending::quote_close_short(&who, netuid);
                    let closed = Lending::close_short(RuntimeOrigin::signed(who), netuid, u64::MAX);
                    assert_eq!(closed.is_ok(), quote.is_ok(), "seed {seed}");
                }
                // The pool's price moves: alpha leaves or enters the reserve.
                53..=62 => {
                    let alpha = pool_alpha(netuid);
                    let moved = alpha / 100 * rng.range(60, 160);
                    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(moved));
                    expected[index].alpha_issuance = expected[index].alpha_issuance - alpha + moved;
                }
                // The slow price moves.
                63..=70 => set_slow(netuid, rng.range(10, 900) as f64 / 1_000.0),
                // Root changes a parameter.
                71..=75 => {
                    assert_ok!(Lending::set_short_params(
                        RuntimeOrigin::root(),
                        ShortParams {
                            cover_bps: rng.range(10_000, 60_000) as u32,
                            max_short_share_bps: rng.range(50, 3_000) as u32,
                            max_short_duration_blocks: rng.range(7_200, 40_000) as u32,
                        }
                    ));
                    assert_ok!(Lending::set_work_budgets(
                        RuntimeOrigin::root(),
                        WorkBudgets {
                            max_charges_per_block: rng.range(1, 8) as u32,
                            max_expiries_per_block: rng.range(1, 4) as u32,
                            ..WorkBudgetsStore::<Test>::get()
                        }
                    ));
                    let mut lending = LendingParamsStore::<Test>::get();
                    lending.charge_interval_blocks = rng.range(1, 3_000) as u32;
                    lending.apr_bps = rng.range(100, 9_000) as u32;
                    lending.rate_cap_bps = lending.rate_cap_bps.max(lending.apr_bps);
                    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), lending));
                }
                // Blocks pass: a few with every hook run, or a jump.
                76..=89 => step_lending(rng.range(1, 30)),
                _ => jump_lending_to(System::block_number() + rng.range(100, 9_000)),
            }

            // The step's events account for every change of issuance and of the books.
            for event in lending_events() {
                let at = |netuid: NetUid| subnets.iter().position(|n| *n == netuid).unwrap();
                match event {
                    Event::PositionOpened { netuid, q, .. } => {
                        expected[at(netuid)].alpha_issuance += q;
                    }
                    Event::PositionClosed { netuid, alpha, .. } => {
                        expected[at(netuid)].alpha_issuance -= alpha;
                    }
                    Event::ShortDefaulted {
                        netuid,
                        alpha_bought,
                        residual_alpha,
                        ..
                    }
                    | Event::ShortExpired {
                        netuid,
                        alpha_bought,
                        residual_alpha,
                        ..
                    } => {
                        expected[at(netuid)].alpha_issuance -= alpha_bought;
                        expected[at(netuid)].residual += residual_alpha;
                    }
                    Event::InterestCharged {
                        burned, rate_bps, ..
                    } => {
                        tao_issued -= burned;
                        // Invariant 9. A rate change that is waiting may be live by now.
                        assert!((100..=1_000_000).contains(&rate_bps));
                    }
                    _ => {}
                }
            }
            for (index, netuid) in subnets.iter().enumerate() {
                // Invariant 6.
                assert_eq!(
                    alpha_issuance(*netuid),
                    expected[index].alpha_issuance,
                    "seed {seed} step {step}"
                );
                assert_eq!(books(*netuid).1, expected[index].residual, "seed {seed}");
            }
            // Invariant 7.
            assert_eq!(tao_issuance(), tao_issued, "seed {seed} step {step}");
            // Invariants 1, 2, 3, 8, 9, 10 and 13.
            assert_invariants();
        }
    });
}

#[test]
fn property_random_sequences_keep_every_invariant() {
    for seed in 1..=16 {
        run(seed, 250);
    }
}

#[test]
fn property_a_long_sequence_keeps_every_invariant() {
    run(0xC0FFEE, 2_500);
}
