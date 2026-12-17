use super::*;
use codec::{Decode, Encode};
use scale_info::TypeInfo;
use subtensor_runtime_common::NetUid;

/// Per-subnet intermediates of the composable 3-stage emission pipeline:
/// `maybe_matured(price) × maybe_gated_price(p_eff) × maybe_gated_flow(flow)`.
/// All fixed-point fields are encoded as raw `U64F64` Q64.64 bits (`u128`).
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct EmissionGateInfo {
    pub netuid: NetUid,
    pub raw_price: u128,
    pub unmatured_u: u128,
    pub initial_funding_u: u128,
    pub effective_price: u128,
    pub price_gate_mult: u128,
    pub flow_rank: u16,
    pub flow_gate_mult: u128,
    pub final_weight: u128,
}

/// Single-call snapshot of all credited-flow and emission-gate parameters.
/// All fixed-point fields are encoded as raw `U64F64` Q64.64 bits (`u128`).
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct FlowParams {
    pub start_block: Option<u64>,
    pub price_gate_enabled: bool,
    pub flow_gate_enabled: bool,
    pub price_maturity_lambda: u128,
    pub decay_rate: u64,
    pub maturity_rate: u64,
    pub bar_rank: u16,
    pub bar_quantile: u128,
    pub gate_exponent: u128,
    pub temperature: u128,
    pub stake_bonus_bps: u64,
    pub burn_bonus_bps: u64,
    pub decaying_lock_bonus_bps: u64,
    pub perpetual_lock_bonus_bps: u64,
    pub short_min_hold: u64,
    pub cover_cap_bps: u64,
    pub pending_cover_bps: u64,
}

impl<T: Config> Pallet<T> {
    /// Batch credited-flow view for every active non-root subnet, ranked by
    /// descending signed credited flow `R` (breaking ties by ascending `NetUid`),
    /// using the exact same ordering as `apply_flow_gate`.
    /// Returns `(netuid, N, U_bits, R_bits, flow_rank)` where `flow_rank` is 1-based.
    pub fn get_all_credited_flow() -> Vec<(NetUid, i128, u128, i128, u16)> {
        let now = Self::flow_clocks();
        let mut rows: Vec<(NetUid, i128, u128, i128)> = Self::get_all_subnet_netuids()
            .into_iter()
            .filter(|net| !net.is_root())
            .map(|net| {
                let (n, u, r) = Self::credited_flow_at(net, now);
                (net, n, u.to_bits(), r.to_bits())
            })
            .collect();
        rows.sort_unstable_by_key(|&(net, _, _, r_bits)| (core::cmp::Reverse(r_bits), net));
        rows.into_iter()
            .enumerate()
            .map(|(i, (net, n, u_bits, r_bits))| {
                let rank = u16::try_from(i.saturating_add(1)).unwrap_or(u16::MAX);
                (net, n, u_bits, r_bits, rank)
            })
            .collect()
    }

    /// Pure read-only inspection of all 3 emission-gate stages for every
    /// emission-eligible subnet, sharing the exact computation path of `get_shares`
    /// without mutating `EmissionGateBar` or any other storage.
    pub fn get_all_emission_gate_info() -> Vec<EmissionGateInfo> {
        let all_nets = Self::get_all_subnet_netuids();
        let eligible = Self::get_subnets_to_emit_to(&all_nets);
        Self::evaluate_emission_gate(&eligible, false).2
    }

    /// Pure read-only inspection of all 3 emission-gate stages for one subnet.
    pub fn get_emission_gate_info(netuid: NetUid) -> Option<EmissionGateInfo> {
        Self::get_all_emission_gate_info()
            .into_iter()
            .find(|info| info.netuid == netuid)
    }

    /// Snapshot of all live credited-flow and emission-gate parameters.
    pub fn get_flow_params() -> FlowParams {
        FlowParams {
            start_block: FlowStartBlock::<T>::get(),
            price_gate_enabled: PriceGateEnabled::<T>::get(),
            flow_gate_enabled: FlowGateEnabled::<T>::get(),
            price_maturity_lambda: FlowPriceMaturityLambda::<T>::get().to_bits(),
            decay_rate: FlowDecayRate::<T>::get(),
            maturity_rate: FlowMaturityRate::<T>::get(),
            bar_rank: EmissionBarRank::<T>::get(),
            bar_quantile: EmissionBarQuantile::<T>::get().to_bits(),
            gate_exponent: EmissionGateExponent::<T>::get().to_bits(),
            temperature: FlowGateTemperature::<T>::get().to_bits(),
            stake_bonus_bps: FlowStakeBonusBps::<T>::get(),
            burn_bonus_bps: FlowBurnBonusBps::<T>::get(),
            decaying_lock_bonus_bps: FlowDecayingLockBonusBps::<T>::get(),
            perpetual_lock_bonus_bps: FlowPerpetualLockBonusBps::<T>::get(),
            short_min_hold: FlowShortMinHold::<T>::get(),
            cover_cap_bps: FlowCoverCapBps::<T>::get(),
            pending_cover_bps: FlowPendingCoverBps::<T>::get(),
        }
    }
}
