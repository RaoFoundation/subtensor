//! The slow price `S` of a subnet: a per-block moving average of its spot price with the time
//! constant [`SlowPriceTimeConstant`], `S += (spot - S) / tau`.
//!
//! `S` is read by lending alone. Emission and the deregistration ranking keep
//! [`SubnetMovingPrice`]; nothing in this file feeds either of them.

use super::*;
use frame_support::weights::Weight;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::NetUid;
use subtensor_swap_interface::SwapHandler;

impl<T: Config> Pallet<T> {
    /// The slow price `S` of `netuid`. A subnet with no stored value reads its spot price.
    pub fn get_slow_alpha_price(netuid: NetUid) -> U64F64 {
        SubnetSlowPrice::<T>::get(netuid)
            .unwrap_or_else(|| T::SwapInterface::current_alpha_price(netuid.into()))
    }

    /// Starts `S` at the spot price: the seed of a newly registered subnet.
    pub fn seed_slow_price(netuid: NetUid) {
        SubnetSlowPrice::<T>::insert(netuid, T::SwapInterface::current_alpha_price(netuid.into()));
    }

    /// One block of the slow price of `netuid`: `S += (spot - S) / tau`.
    pub fn update_slow_price(netuid: NetUid, tau: u64) {
        let spot: U64F64 = T::SwapInterface::current_alpha_price(netuid.into());
        let slow = SubnetSlowPrice::<T>::get(netuid).unwrap_or(spot);
        SubnetSlowPrice::<T>::insert(netuid, Self::slow_price_step(slow, spot, tau));
    }

    /// `S + (spot - S) / tau` on the 64.64 bits. The gap is divided as an integer and rounded
    /// toward zero, so `S` never passes spot. A `tau` of zero leaves `S` where it is; the setter
    /// refuses such a value.
    pub fn slow_price_step(slow: U64F64, spot: U64F64, tau: u64) -> U64F64 {
        let part = |gap: U64F64| {
            U64F64::from_bits(gap.to_bits().checked_div(u128::from(tau)).unwrap_or(0))
        };
        if spot >= slow {
            slow.saturating_add(part(spot.saturating_sub(slow)))
        } else {
            slow.saturating_sub(part(slow.saturating_sub(spot)))
        }
    }

    /// Steps the slow price of every live non-root subnet. Runs once per block, before any
    /// extrinsic, so a change of the time constant applies from the next block's step.
    ///
    /// Returns the weight of the steps: the time constant, the subnet list, and per subnet the
    /// spot price (mechanism, both reserves and the pool weights), the stored `S` and its write.
    pub fn update_slow_prices() -> Weight {
        let tau = SlowPriceTimeConstant::<T>::get();
        let mut stepped: u64 = 0;
        let mut listed: u64 = 0;
        for netuid in Self::get_all_subnet_netuids() {
            listed = listed.saturating_add(1);
            if netuid.is_root() {
                continue;
            }
            Self::update_slow_price(netuid, tau);
            stepped = stepped.saturating_add(1);
        }
        T::DbWeight::get()
            .reads(listed.saturating_add(1))
            .saturating_add(T::DbWeight::get().reads_writes(stepped.saturating_mul(5), stepped))
    }

    /// Sets the time constant of the slow price. The caller has checked the bounds
    /// ([`MIN_SLOW_PRICE_TIME_CONSTANT`], [`MAX_SLOW_PRICE_TIME_CONSTANT`]).
    pub fn set_slow_price_time_constant(blocks: u64) {
        SlowPriceTimeConstant::<T>::put(blocks);
        Self::deposit_event(Event::SlowPriceTimeConstantSet(blocks));
    }
}
