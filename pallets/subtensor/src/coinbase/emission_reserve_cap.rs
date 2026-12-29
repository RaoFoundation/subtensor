//! Reserve cap on subnet TAO emission.
//!
//! A subnet's emission share follows its moving price, and a price in a shallow pool
//! is cheap to set: whoever holds nearly all of the alpha can buy it up with TAO they
//! later sell back out of the same pool. Discounting the *share* cannot separate that
//! subnet from an honest one with the same price and depth, and it does not bound what
//! a large enough deposit earns.
//!
//! The cap bounds the *rate* instead. Per day, a subnet receives at most `first_bps` of
//! the first `first_tranche` TAO in its pool plus `rest_bps` of the reserve above it
//! ([`EmissionReserveCapParams`]). Emission above the cap goes to the subnets below
//! theirs, in proportion to their own emission. The higher first rate lets a small pool
//! grow from ordinary demand; since it covers a fixed amount of TAO, a larger deposit
//! earns only the lower rate on everything it adds.
//!
//! With both rates `0` (the default) the cap is off and emissions are untouched.

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;
use alloc::collections::BTreeMap;
use safe_math::FixedExt;
use substrate_fixed::types::U96F32;

/// Blocks per day at the 365-day [`BLOCKS_PER_YEAR`].
pub(crate) const BLOCKS_PER_DAY: u128 = BLOCKS_PER_YEAR / 365;

impl<T: Config> Pallet<T> {
    /// Caps each subnet's block emission at its reserve cap and hands the excess to
    /// the subnets below theirs. The total never grows; it shrinks only when every
    /// emitting subnet is capped, and the caller recycles or burns that remainder.
    pub(crate) fn apply_emission_reserve_cap(emissions: &mut BTreeMap<NetUid, U96F32>) {
        let params = EmissionReserveCap::<T>::get();
        if params.is_off() {
            return;
        }
        let caps = emissions
            .keys()
            .map(|&netuid| {
                let reserve = SubnetTAO::<T>::get(netuid).to_u64();
                (netuid, params.block_cap(reserve))
            })
            .collect::<BTreeMap<NetUid, U96F32>>();
        cap_and_redistribute(emissions, &caps);
    }
}

impl EmissionReserveCapParams {
    /// Whether no cap applies.
    pub fn is_off(&self) -> bool {
        self.first_bps == 0 && self.rest_bps == 0
    }

    /// The most a pool holding `reserve` rao may receive in one block: the daily cap spread
    /// over [`BLOCKS_PER_DAY`] blocks.
    pub(crate) fn block_cap(&self, reserve: u64) -> U96F32 {
        let first = reserve.min(self.first_tranche);
        let rest = reserve.saturating_sub(first);
        // `u64 * u16` twice fits `u128` with room to spare.
        let per_day = u128::from(first)
            .saturating_mul(self.first_bps.into())
            .saturating_add(u128::from(rest).saturating_mul(self.rest_bps.into()));
        U96F32::saturating_from_num(per_day).safe_div_or(
            U96F32::saturating_from_num(BLOCKS_PER_DAY.saturating_mul(10_000)),
            U96F32::saturating_from_num(0),
        )
    }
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
