//! Reserve cap on subnet TAO emission.
//!
//! A subnet's emission share follows its moving price, and a price in a shallow pool
//! is cheap to set: whoever holds nearly all of the alpha can buy it up with TAO they
//! later sell back out of the same pool. Discounting the *share* cannot separate that
//! subnet from an honest one with the same price and depth, and it does not bound what
//! a large enough deposit earns.
//!
//! The cap bounds the *rate* instead. Per day, a subnet receives at most
//! [`EmissionReserveCapBps`] basis points of its matured pool reserve
//! `SubnetTAO - min(U, SubnetTAO)`, where `U` is the same unmatured liquid stake and
//! initial funding Stage 1 discounts. Emission above the cap goes to the subnets below
//! theirs, in proportion to their own emission. A pool therefore needs at least
//! `10_000 / bps` days to receive its own matured reserve in emission, whatever its price.
//!
//! `0` (the default) disables the cap and leaves emissions untouched.

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;
use alloc::collections::BTreeMap;
use safe_math::FixedExt;
use substrate_fixed::types::{U64F64, U96F32};

/// Blocks per day at the 365-day [`BLOCKS_PER_YEAR`].
pub(crate) const BLOCKS_PER_DAY: u128 = BLOCKS_PER_YEAR / 365;

impl<T: Config> Pallet<T> {
    /// Caps each subnet's block emission at its reserve cap and hands the excess to
    /// the subnets below theirs. The total never grows; it shrinks only when every
    /// emitting subnet is capped, and the caller recycles or burns that remainder.
    pub(crate) fn apply_emission_reserve_cap(emissions: &mut BTreeMap<NetUid, U96F32>) {
        let bps = EmissionReserveCapBps::<T>::get();
        if bps == 0 {
            return;
        }
        let now = Self::flow_clocks();
        let caps = emissions
            .keys()
            .map(|&netuid| {
                let reserve = U64F64::saturating_from_num(SubnetTAO::<T>::get(netuid).to_u64());
                let unmatured = Self::unmatured_liquid_at(netuid, now)
                    .saturating_add(Self::pending_initial_funding_at(netuid, now));
                (netuid, block_cap(reserve.saturating_sub(unmatured), bps))
            })
            .collect::<BTreeMap<NetUid, U96F32>>();
        cap_and_redistribute(emissions, &caps);
    }
}

/// `matured_reserve * bps / 10_000` per day, spread over [`BLOCKS_PER_DAY`] blocks.
fn block_cap(matured_reserve: U64F64, bps: u16) -> U96F32 {
    let per_day = U96F32::saturating_from_num(matured_reserve)
        .saturating_mul(U96F32::saturating_from_num(bps));
    let zero = U96F32::saturating_from_num(0);
    per_day.safe_div_or(
        U96F32::saturating_from_num(BLOCKS_PER_DAY.saturating_mul(10_000)),
        zero,
    )
}

/// Water-fills `emissions` under `caps`: a subnet over its cap gets exactly the cap, and
/// the others share what is left in proportion to their original emission.
///
/// Scaling the others up can push one of them over its own cap, so subnets are visited
/// from the lowest `cap / emission` ratio up. Once one fits under its cap, all later ones
/// do too, which makes a single pass exact. Every division rounds down.
pub(crate) fn cap_and_redistribute(
    emissions: &mut BTreeMap<NetUid, U96F32>,
    caps: &BTreeMap<NetUid, U96F32>,
) {
    let zero = U96F32::saturating_from_num(0);
    let mut rows = emissions
        .iter()
        .filter(|&(_, &emission)| emission > zero)
        .map(|(&netuid, &emission)| {
            let cap = caps.get(&netuid).copied().unwrap_or(zero);
            (cap.safe_div_or(emission, zero), netuid, emission, cap)
        })
        .collect::<Vec<_>>();
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut left = rows.iter().fold(zero, |sum, &(_, _, emission, _)| {
        sum.saturating_add(emission)
    });
    let mut weight = left;
    for (_, netuid, emission, cap) in rows {
        let share = if left == weight {
            emission // nothing capped yet: keep the original amount bit for bit
        } else {
            emission.saturating_mul(left).safe_div_or(weight, zero)
        };
        if share > cap {
            left = left.saturating_sub(cap);
            weight = weight.saturating_sub(emission);
            emissions.insert(netuid, cap);
        } else {
            emissions.insert(netuid, share);
        }
    }
}
