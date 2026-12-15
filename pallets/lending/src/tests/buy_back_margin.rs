//! The safety margin on a short's buy-back.
//!
//! The close pays the pool formula rounded up, then `ceil(cost / BUY_BACK_MARGIN_DEN)` more,
//! and runs one swap. This search is what sets that fraction. It also tries to make the
//! margined swap return less than `q`. A miss must be `BuyBackUnderfilled`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::storage::{TransactionOutcome, with_transaction};
use pallet_subtensor::{SubnetAlphaIn, SubnetTAO};
use pallet_subtensor_swap::SwapBalancer;
use sp_runtime::{DispatchError, Perquintill};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Error,
    math::{BUY_BACK_MARGIN_DEN, buy_back_with_margin},
    positions::Fee,
};

/// Fractions Jacob allowed, largest first: one millionth up to 0.1%.
const CANDIDATES: [u128; 4] = [1_000_000, 100_000, 10_000, 1_000];

fn ceil_margin(cost: u64, den: u128) -> Option<u64> {
    let numer = u128::from(cost).checked_mul(den.saturating_add(1))?;
    u64::try_from(numer.saturating_add(den.saturating_sub(1)) / den).ok()
}

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn log_uniform(state: &mut u64, lo: u64, hi: u64) -> u64 {
    if lo >= hi {
        return lo;
    }
    let t = (xorshift(state) % 10_000) as f64 / 10_000.0;
    let value = ((lo as f64).ln() + t * ((hi as f64).ln() - (lo as f64).ln())).exp();
    (value as u64).clamp(lo, hi)
}

fn set_pool(netuid: NetUid, tao: u64, alpha: u64, weight_percent: u64) {
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
    let mut balancer = SwapBalancer::<Test>::get(netuid);
    balancer
        .set_quote_weight(Perquintill::from_percent(weight_percent))
        .expect("the weight is inside the pool's range");
    SwapBalancer::<Test>::insert(netuid, balancer);
}

/// Alpha the real swap returns for `tao`, or the error the swap returns. Storage is unchanged.
fn execute_buy(netuid: NetUid, tao: u64, q: u64, fee_free: bool) -> Result<u64, DispatchError> {
    with_transaction(|| {
        let got = SubtensorModule::lending_buy_and_burn(
            netuid,
            &alice(),
            TaoBalance::from(tao),
            AlphaBalance::from(q),
            fee_free,
        );
        TransactionOutcome::Rollback(got.map(|alpha| alpha.to_u64()))
    })
}

struct Miss {
    gap: u64,
    cost: u64,
    q: u64,
    got: u64,
    detail: String,
}

#[test]
fn the_margin_is_one_part_rounded_up() {
    assert_eq!(buy_back_with_margin(0), Some(0));
    let den = u64::try_from(BUY_BACK_MARGIN_DEN).unwrap();
    assert_eq!(buy_back_with_margin(den), Some(den + 1));
    // Any allowed fraction rounds a 1 rao cost up to 2 rao.
    assert_eq!(buy_back_with_margin(1), Some(2));
}

#[test]
fn a_buy_back_margin_covers_the_worst_rounding_and_a_miss_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        // Real buys draw on this balance. The rollback returns it.
        fund(&alice(), 2_000_000 * RAO);
        let spendable = balance(&alice());

        let mut cases: Vec<(u64, u64, u64, u64)> = Vec::new();
        // The 50,000 TAO/alpha pool, both extreme weights, and tiny debts.
        for weight in [1, 50, 99] {
            for q in [1, 1_000, 300_000, RAO / 2] {
                cases.push((50_000 * RAO, RAO, q, weight));
            }
            cases.push((1_000, 1_000_000, 1, weight));
            cases.push((1_000 * RAO, 1_000 * RAO, 1, weight));
            cases.push((1_000 * RAO, 1_000 * RAO, RAO, weight));
            cases.push((10 * RAO, 10_000 * RAO, 100, weight));
        }
        let mut rng = 0x1234_5678_9ABC_DEF0_u64;
        for _ in 0..2_000 {
            let weight = [1, 10, 50, 90, 99][(xorshift(&mut rng) % 5) as usize];
            let tao = log_uniform(&mut rng, 1_000, 1_000_000 * RAO);
            let price = log_uniform(&mut rng, 1, 50_000 * RAO);
            // `price` is rao of TAO per one alpha (1e9 rao). Alpha reserve follows.
            let alpha = (u128::from(tao) * u128::from(RAO) / u128::from(price)).max(2);
            if alpha > u128::from(u64::MAX) {
                continue;
            }
            let alpha = alpha as u64;
            let q = log_uniform(&mut rng, 1, alpha / 2);
            cases.push((tao, alpha, q, weight));
        }

        let mut misses: Vec<Miss> = Vec::new();
        let mut checked = 0u32;
        let mut real_checked = 0u32;
        let mut margined_short = 0u32;

        for (tao, alpha, q, weight) in cases.iter().copied() {
            if q == 0 || alpha <= q {
                continue;
            }
            set_pool(netuid, tao, alpha, weight);
            for fee_free in [true, false] {
                let fee = if fee_free { Fee::None } else { Fee::Normal };
                let Some(cost) = Lending::buy_cost(netuid, q, fee) else {
                    continue;
                };
                if cost == 0 {
                    continue;
                }
                if cost > spendable {
                    continue;
                }
                let Ok(got) = execute_buy(netuid, cost, q, fee_free) else {
                    continue;
                };
                checked += 1;
                real_checked += 1;
                if got < q {
                    misses.push(Miss {
                        gap: q - got,
                        cost,
                        q,
                        got,
                        detail: format!(
                            "tao {tao} alpha {alpha} q {q} weight {weight}% fee_free {fee_free} cost {cost} got {got}"
                        ),
                    });
                }
                let tao_in = buy_back_with_margin(cost).unwrap();
                if tao_in > spendable {
                    continue;
                }
                let margined = execute_buy(netuid, tao_in, q, fee_free).ok();
                if margined.is_some_and(|alpha_out| alpha_out < q) {
                    margined_short += 1;
                    // The close must refuse this pool rather than count the debt paid.
                    assert_eq!(
                        Lending::ensure_buy_back_filled(q, margined.unwrap()),
                        Err(Error::<Test>::BuyBackUnderfilled.into()),
                        "a margined miss was not refused: tao {tao} alpha {alpha} q {q}"
                    );
                }
            }
        }

        let worst = misses.iter().max_by_key(|miss| miss.gap);
        let worst_gap = worst.map(|miss| miss.gap).unwrap_or(0);
        let worst_detail = worst.map(|miss| miss.detail.clone()).unwrap_or_default();
        let worst_rel = worst
            .map(|miss| (u128::from(miss.gap) * 1_000_000) / u128::from(miss.cost.max(1)))
            .unwrap_or(0);
        eprintln!(
            "worst shortfall without margin: {worst_gap} rao, {worst_rel} millionths of the cost, {} misses, {checked} buys ({worst_detail})",
            misses.len()
        );

        // Largest denominator (smallest margin) that pays >= 10x every miss, else 0.1%.
        let chosen = CANDIDATES
            .into_iter()
            .find(|den| {
                misses.iter().all(|miss| {
                    ceil_margin(miss.cost, *den).is_some_and(|tao_in| {
                        tao_in.saturating_sub(miss.cost) >= miss.gap.saturating_mul(10)
                    })
                })
            })
            .unwrap_or(1_000);

        assert!(
            checked > 1_000,
            "the search priced only {checked} buys"
        );
        assert_eq!(
            margined_short, 0,
            "the margin still left {margined_short} buys short of q; worst unmargined miss {worst_gap} ({worst_detail})"
        );
        assert_eq!(
            BUY_BACK_MARGIN_DEN, chosen,
            "worst shortfall without the margin: {worst_gap} rao ({worst_detail}). \
             real swaps checked: {real_checked}. priced buys: {checked}. \
             the smallest allowed fraction with a 10x cover is 1/{chosen}"
        );
        // The refusal itself, on a real shortfall when the search found one, and on a
        // one-rao miss when every formula buy filled.
        let (q, got) = worst
            .map(|miss| (miss.q, miss.got))
            .unwrap_or((10, 9));
        assert_eq!(
            Lending::ensure_buy_back_filled(q, got),
            Err(Error::<Test>::BuyBackUnderfilled.into())
        );
        assert!(Lending::ensure_buy_back_filled(q, q).is_ok());
    });
}
