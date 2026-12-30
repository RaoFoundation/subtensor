use super::*;
use alloc::collections::BTreeMap;
use core::cmp::Ordering;
use safe_math::FixedExt;
use sp_core::U256;
use substrate_fixed::transcendental::{exp, ln};
use substrate_fixed::types::{I32F32, I64F64, U64F64, U96F32};

/// Sort signed credited flow / sqrt(SubnetTAO) highest first.
pub(crate) struct FlowRankKey {
    net: NetUid,
    sign: i128,
    squared: U256,
    reserve: u64,
}

impl FlowRankKey {
    pub(crate) fn new(net: NetUid, bits: i128, reserve: u64) -> Self {
        // Even i128::MIN has unsigned magnitude <= 2^127. Its square fits
        // in 254+1 bits and the cross product with a u64 fits in U512.
        let magnitude = U256::from(bits.unsigned_abs());
        Self {
            net,
            sign: bits.signum(),
            squared: magnitude.saturating_mul(magnitude),
            reserve,
        }
    }

    pub(crate) fn compare(&self, other: &Self) -> Ordering {
        other
            .sign
            .cmp(&self.sign)
            .then_with(|| {
                // Cross multiplication also handles zero reserves: nonzero flows
                // become signed infinities, with equal infinities tied. Zero flow
                // always scores zero, including when the reserve is zero.
                let left = self.squared.full_mul(other.reserve.into());
                let right = other.squared.full_mul(self.reserve.into());
                if self.sign < 0 {
                    left.cmp(&right)
                } else {
                    right.cmp(&left)
                }
            })
            .then_with(|| self.net.cmp(&other.net))
    }
}

impl<T: Config> Pallet<T> {
    /// Returns the subnets that are eligible to receive emissions.
    ///
    /// # Arguments
    /// * `subnets`: Candidate subnet IDs to evaluate in order.
    ///
    /// # Returns
    /// A vector containing the candidate subnet IDs that are non-root, have
    /// started emissions, have subtokens enabled, and currently allow network
    /// registration.
    ///
    /// AI-readable: This output is passed to `get_shares_flow`, so changing these
    /// eligibility rules also changes which subnet user TAO flow EMAs and protocol
    /// flow EMAs are advanced during emission sharing.
    pub fn get_subnets_to_emit_to(subnets: &[NetUid]) -> Vec<NetUid> {
        // Filter out root subnet.
        // Filter out subnets with no first emission block number.
        subnets
            .iter()
            .filter(|netuid| !netuid.is_root())
            .filter(|netuid| FirstEmissionBlockNumber::<T>::get(*netuid).is_some())
            .filter(|netuid| SubtokenEnabled::<T>::get(*netuid))
            .filter(|&netuid| Self::get_network_registration_allowed(*netuid))
            .copied()
            .collect()
    }

    #[cfg(test)]
    pub fn get_subnet_block_emissions(
        subnets_to_emit_to: &[NetUid],
        block_emission: U96F32,
    ) -> BTreeMap<NetUid, U96F32> {
        Self::get_subnet_block_emissions_with_total_price(subnets_to_emit_to, block_emission).0
    }

    pub(crate) fn get_subnet_block_emissions_with_total_price(
        subnets_to_emit_to: &[NetUid],
        block_emission: U96F32,
    ) -> (BTreeMap<NetUid, U96F32>, U64F64) {
        // Disabled subnets get zero TAO-side emission, redistributed to enabled subnets.
        // They stay in the map so the normal alpha_out path still runs.
        let (mut shares, total_moving_prices) =
            Self::get_shares_with_total_price(subnets_to_emit_to);
        log::debug!("Subnet emission shares = {shares:?}");

        Self::finalize_enabled_shares(&mut shares);

        let emissions = shares
            .into_iter()
            .map(|(netuid, share)| {
                let emission = U64F64::saturating_from_num(block_emission).saturating_mul(share);
                (netuid, U96F32::saturating_from_num(emission))
            })
            .collect::<BTreeMap<NetUid, U96F32>>();
        (emissions, total_moving_prices)
    }

    /// Zeroes emission-disabled subnets, renormalizes over enabled subnets when any
    /// subnet is disabled, and applies the [`MaxSubnetEmissionShare`] water-filling cap.
    /// When `MaxSubnetEmissionShare >= 10_000` (default), the cap step is a bit-for-bit no-op.
    pub(crate) fn finalize_enabled_shares(shares: &mut BTreeMap<NetUid, U64F64>) {
        let zero = U64F64::saturating_from_num(0);
        let mut enabled_flags = Vec::with_capacity(shares.len());
        let mut has_disabled_subnets = false;
        let mut enabled_share_sum = zero;

        for (&netuid, &share) in shares.iter() {
            let emission_enabled = SubnetEmissionEnabled::<T>::get(netuid);
            if emission_enabled {
                enabled_share_sum = enabled_share_sum.saturating_add(share);
            } else {
                has_disabled_subnets = true;
            }
            enabled_flags.push((netuid, emission_enabled));
        }

        if has_disabled_subnets {
            for (netuid, emission_enabled) in enabled_flags {
                if let Some(share) = shares.get_mut(&netuid) {
                    *share = if emission_enabled && enabled_share_sum > zero {
                        share.safe_div(enabled_share_sum)
                    } else {
                        zero
                    };
                }
            }
        }

        Self::apply_max_subnet_emission_share(shares);
    }

    /// Caps each positive-share subnet at `MaxSubnetEmissionShare / 10_000` of total share
    /// using water-filling redistribution so total emission is preserved.
    ///
    /// - When `MaxSubnetEmissionShare >= 10_000` (default): exact bit-for-bit no-op.
    /// - Subnets with `share == 0` (disabled or zeroed by upstream stages) stay at `0` and
    ///   do not receive redistributed excess.
    /// - Edge case: if `cap_bps * positive_count < 10_000` (impossible to cap every
    ///   positive-share subnet at `cap` while preserving total emission), distributes total
    ///   emission equally among the positive-share subnets without panic or lost emission.
    pub(crate) fn apply_max_subnet_emission_share(shares: &mut BTreeMap<NetUid, U64F64>) {
        let cap_bps = MaxSubnetEmissionShare::<T>::get();
        if cap_bps >= 10_000 {
            return;
        }
        let zero = U64F64::saturating_from_num(0);
        let total = shares
            .values()
            .copied()
            .fold(zero, |acc, s| acc.saturating_add(s));
        if total <= zero {
            return;
        }
        let positive_count = shares.values().filter(|&&s| s > zero).count();
        if positive_count == 0 {
            return;
        }
        if u128::from(cap_bps).saturating_mul(positive_count as u128) < 10_000 {
            let equal = total.safe_div(U64F64::saturating_from_num(positive_count as u64));
            for share in shares.values_mut() {
                if *share > zero {
                    *share = equal;
                }
            }
            return;
        }
        let cap = total
            .saturating_mul(U64F64::saturating_from_num(cap_bps))
            .safe_div(U64F64::saturating_from_num(10_000u64));
        if !shares.values().any(|&s| s > cap) {
            return;
        }

        let mut entries: Vec<(NetUid, U64F64, bool)> = shares
            .iter()
            .filter(|&(_, &s)| s > zero)
            .map(|(&net, &s)| (net, s, false))
            .collect();

        loop {
            let mut newly_capped = false;
            for (_, share, is_capped) in &mut entries {
                if !*is_capped && *share > cap {
                    *share = cap;
                    *is_capped = true;
                    newly_capped = true;
                }
            }
            if !newly_capped {
                break;
            }
            let capped_count = entries.iter().filter(|(_, _, c)| *c).count() as u64;
            let remaining_mass =
                total.saturating_sub(cap.saturating_mul(U64F64::saturating_from_num(capped_count)));
            let uncapped_sum = entries
                .iter()
                .filter(|(_, _, c)| !*c)
                .fold(zero, |acc, (_, s, _)| acc.saturating_add(*s));
            if uncapped_sum <= zero {
                break;
            }
            for (_, share, is_capped) in &mut entries {
                if !*is_capped {
                    *share = share.saturating_mul(remaining_mass).safe_div(uncapped_sum);
                }
            }
        }

        for (net, share, _) in entries {
            shares.insert(net, share);
        }
    }
    pub fn record_tao_inflow(netuid: NetUid, tao: TaoBalance) {
        SubnetTaoFlow::<T>::mutate(netuid, |flow| {
            *flow = flow.saturating_add(u64::from(tao) as i64);
        });
    }

    pub fn record_tao_outflow(netuid: NetUid, tao: TaoBalance) {
        SubnetTaoFlow::<T>::mutate(netuid, |flow| {
            *flow = flow.saturating_sub(u64::from(tao) as i64)
        });
    }

    pub fn reset_tao_outflow(netuid: NetUid) {
        SubnetTaoFlow::<T>::remove(netuid);
    }

    pub fn record_protocol_inflow(netuid: NetUid, tao: TaoBalance) {
        SubnetProtocolFlow::<T>::mutate(netuid, |flow| {
            *flow = flow.saturating_add(u64::from(tao) as i64);
        });
    }

    pub fn record_protocol_outflow(netuid: NetUid, tao: TaoBalance) {
        SubnetProtocolFlow::<T>::mutate(netuid, |flow| {
            *flow = flow.saturating_sub(u64::from(tao) as i64);
        });
    }

    pub fn reset_protocol_flow(netuid: NetUid) {
        SubnetProtocolFlow::<T>::remove(netuid);
    }

    fn update_ema_protocol_flow(netuid: NetUid) -> I64F64 {
        let current_block: u64 = Self::get_current_block_as_u64();

        let block_flow = I64F64::saturating_from_num(SubnetProtocolFlow::<T>::get(netuid));
        let (last_block, last_block_ema) =
            SubnetEmaProtocolFlow::<T>::get(netuid).unwrap_or((0, I64F64::saturating_from_num(0)));

        if last_block != current_block {
            let flow_alpha = I64F64::saturating_from_num(FlowEmaSmoothingFactor::<T>::get())
                .safe_div(I64F64::saturating_from_num(i64::MAX));
            let one = I64F64::saturating_from_num(1);
            let ema_flow = (one.saturating_sub(flow_alpha))
                .saturating_mul(last_block_ema)
                .saturating_add(flow_alpha.saturating_mul(block_flow));
            SubnetEmaProtocolFlow::<T>::insert(netuid, (current_block, ema_flow));

            Self::reset_protocol_flow(netuid);
            ema_flow
        } else {
            last_block_ema
        }
    }

    // Update SubnetEmaTaoFlow if needed and return its value for
    // the current block
    #[allow(dead_code)]
    fn get_ema_flow(netuid: NetUid) -> I64F64 {
        let current_block: u64 = Self::get_current_block_as_u64();

        // Calculate net ema flow for the next block
        let block_flow = I64F64::saturating_from_num(SubnetTaoFlow::<T>::get(netuid));
        let (last_block, last_block_ema) =
            SubnetEmaTaoFlow::<T>::get(netuid).unwrap_or((0, I64F64::saturating_from_num(0)));

        // EMA flow already initialized
        if last_block != current_block {
            let flow_alpha = I64F64::saturating_from_num(FlowEmaSmoothingFactor::<T>::get())
                .safe_div(I64F64::saturating_from_num(i64::MAX));
            let one = I64F64::saturating_from_num(1);
            let ema_flow = (one.saturating_sub(flow_alpha))
                .saturating_mul(last_block_ema)
                .saturating_add(flow_alpha.saturating_mul(block_flow));
            SubnetEmaTaoFlow::<T>::insert(netuid, (current_block, ema_flow));

            // Drop the accumulated flow in the last block
            Self::reset_tao_outflow(netuid);
            ema_flow
        } else {
            last_block_ema
        }
    }

    // Either the minimal EMA flow L = min{Si}, or an artificial
    // cut off at some higher value A (TaoFlowCutoff)
    // L = max {A, min{min{S[i], 0}}}
    #[allow(dead_code)]
    fn get_lower_limit(ema_flows: &BTreeMap<NetUid, I64F64>) -> I64F64 {
        let zero = I64F64::saturating_from_num(0);
        let min_flow = ema_flows
            .values()
            .map(|flow| flow.min(&zero))
            .min()
            .unwrap_or(&zero);
        let flow_cutoff = TaoFlowCutoff::<T>::get();
        flow_cutoff.max(*min_flow)
    }

    // Estimate the upper value of pow with hardcoded p = 2
    fn pow_estimate(val: U64F64) -> U64F64 {
        val.saturating_mul(val)
    }

    fn safe_pow(val: U64F64, p: U64F64) -> U64F64 {
        // If val is too low so that ln(val) doesn't fit I32F32::MIN,
        // return 0 from the function
        let zero = U64F64::saturating_from_num(0);
        let i32f32_max = I32F32::saturating_from_num(i32::MAX);
        if let Ok(val_ln) = ln(I32F32::saturating_from_num(val)) {
            // If exp doesn't fit, do the best we can - max out on I32F32::MAX
            U64F64::saturating_from_num(I32F32::saturating_from_num(
                exp(I32F32::saturating_from_num(p).saturating_mul(val_ln)).unwrap_or(i32f32_max),
            ))
        } else {
            zero
        }
    }

    fn inplace_scale(offset_flows: &mut BTreeMap<NetUid, U64F64>) {
        let zero = U64F64::saturating_from_num(0);
        let flow_max = offset_flows.values().copied().max().unwrap_or(zero);

        // Calculate scale factor so that max becomes 1.0
        let flow_factor = U64F64::saturating_from_num(1).safe_div(flow_max);

        // Upscale/downscale in-place
        for flow in offset_flows.values_mut() {
            *flow = flow_factor.saturating_mul(*flow);
        }
    }

    pub(crate) fn inplace_pow_normalize(offset_flows: &mut BTreeMap<NetUid, U64F64>, p: U64F64) {
        // Scale offset flows so that that are no overflows and underflows when we use safe_pow:
        //  flow_factor * subnet_count * (flow_max ^ p) <= I32F32::MAX
        let zero = U64F64::saturating_from_num(0);
        let subnet_count = offset_flows.len();

        // Pre-scale to max 1.0
        Self::inplace_scale(offset_flows);

        // Scale to maximize precision
        let flow_max = offset_flows.values().copied().max().unwrap_or(zero);
        log::debug!("Offset flow max: {flow_max:?}");
        let flow_max_pow_est = Self::pow_estimate(flow_max);
        log::debug!("flow_max_pow_est: {flow_max_pow_est:?}");

        let max_times_count =
            U64F64::saturating_from_num(subnet_count).saturating_mul(flow_max_pow_est);
        let i32f32_max = U64F64::saturating_from_num(i32::MAX);
        let precision_min = i32f32_max.safe_div(U64F64::saturating_from_num(u64::MAX));

        // If max_times_count < precision_min, all flow values are too low to fit I32F32.
        if max_times_count >= precision_min {
            let epsilon =
                U64F64::saturating_from_num(1).safe_div(U64F64::saturating_from_num(1_000));
            let flow_factor = i32f32_max
                .safe_div(max_times_count)
                .checked_sqrt(epsilon)
                .unwrap_or(zero);

            // Calculate sum
            let sum = offset_flows
                .clone()
                .into_values()
                .map(|flow| flow_factor.saturating_mul(flow))
                .map(|scaled_flow| Self::safe_pow(scaled_flow, p))
                .sum();
            log::debug!("Scaled offset flow sum: {sum:?}");

            // Normalize in-place
            for flow in offset_flows.values_mut() {
                let scaled_flow = flow_factor.saturating_mul(*flow);
                *flow = Self::safe_pow(scaled_flow, p).safe_div(sum);
            }
        }
    }

    // Implementation of shares that uses TAO flow
    #[allow(dead_code)]
    fn get_shares_flow(subnets_to_emit_to: &[NetUid]) -> BTreeMap<NetUid, U64F64> {
        let net_flow_enabled = NetTaoFlowEnabled::<T>::get();
        let zero = I64F64::saturating_from_num(0);

        // Always update both EMAs (keeps protocol EMA warm for when toggled on).
        // Note:
        // User TAO EMAs are updated every time this method runs because get_ema_flow()
        // is called before the NetTaoFlowEnabled branch. Protocol EMAs are different:
        // update_ema_protocol_flow() is only called while NetTaoFlowEnabled is true.
        // If net flow is disabled, protocol flow keeps accumulating in SubnetProtocolFlow
        // and SubnetEmaProtocolFlow is not advanced/reset, so toggling net flow back on
        // applies stale accumulated protocol flow in the next EMA update.
        let subnet_emas: Vec<(NetUid, I64F64, I64F64)> = subnets_to_emit_to
            .iter()
            .map(|netuid| {
                let user_ema = Self::get_ema_flow(*netuid);
                let protocol_ema = Self::update_ema_protocol_flow(*netuid);
                (*netuid, user_ema, protocol_ema)
            })
            .collect();

        // When net flow is enabled, normalize protocol EMA so that its
        // positive total matches the user EMA positive total. This prevents
        // subsidy concentration: as emissions concentrate on fewer subnets,
        // their protocol EMA grows, but the normalization factor shrinks to
        // compensate, keeping the deduction proportional to user demand.
        let norm_factor = if net_flow_enabled {
            let (user_positive_ema_sum, protocol_positive_ema_sum) =
                subnet_emas
                    .iter()
                    .fold((zero, zero), |(su, sp), (_, u, p)| {
                        (
                            su.saturating_add((*u).max(zero)),
                            sp.saturating_add((*p).max(zero)),
                        )
                    });
            let one = I64F64::saturating_from_num(1);
            if protocol_positive_ema_sum > zero {
                user_positive_ema_sum
                    .safe_div(protocol_positive_ema_sum)
                    .min(one)
            } else {
                zero
            }
        } else {
            zero
        };
        log::debug!("Protocol normalization factor: {norm_factor:?}");

        let ema_flows: BTreeMap<NetUid, I64F64> = subnet_emas
            .into_iter()
            .map(|(netuid, user_ema, protocol_ema)| {
                let net = if net_flow_enabled {
                    // Only scale positive protocol cost by norm_factor. Negative
                    // protocol cost (root drain > emissions) is a benefit, kept as-is.
                    let scaled_protocol = if protocol_ema > zero {
                        norm_factor.saturating_mul(protocol_ema)
                    } else {
                        protocol_ema
                    };
                    user_ema.saturating_sub(scaled_protocol)
                } else {
                    user_ema
                };
                (netuid, net)
            })
            .collect();
        log::debug!("EMA flows (net_flow_enabled={net_flow_enabled}): {ema_flows:?}");

        // Clip the EMA flow with lower limit L
        // z[i] = max{S[i] − L, 0}
        let lower_limit = Self::get_lower_limit(&ema_flows);
        log::debug!("Lower flow limit: {lower_limit:?}");
        let mut offset_flows = ema_flows
            .iter()
            .map(|(netuid, flow)| {
                (
                    *netuid,
                    if *flow > lower_limit {
                        U64F64::saturating_from_num(flow.saturating_sub(lower_limit))
                    } else {
                        U64F64::saturating_from_num(0)
                    },
                )
            })
            .collect::<BTreeMap<NetUid, U64F64>>();

        // Normalize the set {z[i]}, using an exponent parameter (p ≥ 1)
        let p = FlowNormExponent::<T>::get();
        Self::inplace_pow_normalize(&mut offset_flows, p);
        offset_flows
    }

    // Price-based emission shares: normalize EMA prices, then pass the result
    // Composable 3-stage multiplicative emission pipeline:
    //   1. `maybe_matured(price)`: when `FlowPriceMaturityLambda > 0` or
    //      `FlowPriceLiquidityK > 0`, discounts EMA price output by the maturity
    //      factor and/or pool-depth ramp `SubnetTAO / (SubnetTAO + K)` (no extra
    //      storage reads when both are 0).
    //   2. `maybe_gated_price(p_eff)`: when `PriceGateEnabled` (default true),
    //      updates `EmissionGateBar` and applies the 508 Hill price gate.
    //   3. `maybe_gated_flow(flow)`: when `FlowGateEnabled` (default false),
    //      excludes emission-disabled subnets from ranking, multiplies Stage-2
    //      weights by `g(r) = 1 / (1 + exp((r - K) / T))` using 1-based
    //      reserve-adjusted flow rank `r`, and renormalizes (restoring Stage-2 weights
    //      on zero denominator).
    // Upgrade default `(lambda=0, liquidity_k=0, PriceGateEnabled=true, FlowGateEnabled=false)`
    // is bit-for-bit identical to release 508.
    /// Compute the Stage-1 effective-price multiplier combining the maturity discount
    /// (`lambda = FlowPriceMaturityLambda`) and the pool-depth ramp (`liquidity_k = FlowPriceLiquidityK`).
    ///
    /// - When `liquidity_k == 0`: exact no-op vs prior maturity-only formula.
    /// - When `liquidity_k > 0` and `reserve == 0`: returns `0`.
    /// - When `liquidity_k > 0` and `reserve > 0`: computes
    ///   `max(0, tau - lambda * min(U, tau)) / (tau + K)` using `u128` for `tau + K`
    ///   so there is no overflow even at `tau = K = u64::MAX`, and flash buys
    ///   (equal increments to `tau` and `U`) cannot grow the numerator when `lambda = 1`.
    fn effective_price_factor(lambda: U64F64, liquidity_k: u64, reserve: u64, u: U64F64) -> U64F64 {
        let zero = U64F64::saturating_from_num(0);
        let one = U64F64::saturating_from_num(1);
        let tau = U64F64::saturating_from_num(reserve);
        if liquidity_k == 0 {
            if lambda == zero {
                return one;
            }
            let ratio = u.min(tau).checked_div(tau).unwrap_or(one);
            return one.saturating_sub(lambda.saturating_mul(ratio));
        }
        if reserve == 0 {
            return zero;
        }
        let num = if lambda == zero {
            tau
        } else {
            tau.saturating_sub(lambda.saturating_mul(u.min(tau)))
        };
        let denom = u128::from(reserve).saturating_add(u128::from(liquidity_k));
        // `num <= tau < denom`, so `num.to_bits() / denom` is exact `floor((num / denom) * 2^64)`.
        U64F64::from_bits(num.to_bits().checked_div(denom).unwrap_or(0))
    }

    #[cfg(test)]
    pub(crate) fn get_shares(subnets_to_emit_to: &[NetUid]) -> BTreeMap<NetUid, U64F64> {
        Self::get_shares_with_total_price(subnets_to_emit_to).0
    }

    fn get_shares_with_total_price(
        subnets_to_emit_to: &[NetUid],
    ) -> (BTreeMap<NetUid, U64F64>, U64F64) {
        let (shares, raw_total_moving_prices, _) =
            Self::evaluate_emission_gate(subnets_to_emit_to, true);
        (shares, raw_total_moving_prices)
    }

    /// Shared implementation of the composable 3-stage emission pipeline used by both
    /// `get_shares_with_total_price` (`mutate_bar = true`) and the read-only runtime API
    /// `get_all_emission_gate_info` (`mutate_bar = false`, zero storage writes).
    ///
    /// Returns `(final_shares, raw_total_moving_prices, per_subnet_info)`.
    /// `raw_total_moving_prices` is always the undiscounted, unfiltered sum of
    /// `get_moving_alpha_price` over `subnets_to_emit_to` (for `root_sell_flag`).
    pub(crate) fn evaluate_emission_gate(
        subnets_to_emit_to: &[NetUid],
        mutate_bar: bool,
    ) -> (
        BTreeMap<NetUid, U64F64>,
        U64F64,
        Vec<crate::rpc_info::flow_info::EmissionGateInfo>,
    ) {
        let zero = U64F64::saturating_from_num(0);
        let one = U64F64::saturating_from_num(1);
        let flow_gate = FlowGateEnabled::<T>::get();
        let price_gate = PriceGateEnabled::<T>::get();
        let lambda = FlowPriceMaturityLambda::<T>::get();
        let liquidity_k = FlowPriceLiquidityK::<T>::get();

        // Always accumulate the raw, undiscounted, unfiltered moving-price sum over
        // `subnets_to_emit_to` for `root_sell_flag` (Spiigot re-audit #1).
        let mut raw_total_moving_prices = zero;
        let mut raw_prices: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        for &netuid in subnets_to_emit_to {
            let p = Self::get_moving_alpha_price(netuid);
            raw_total_moving_prices = raw_total_moving_prices.saturating_add(p);
            raw_prices.insert(netuid, p);
        }

        // Fast path for live emission (`mutate_bar = true`) when `lambda == 0`,
        // `liquidity_k == 0`, and `FlowGateEnabled == false`: zero extra flow/funding/reserve
        // reads (bit-for-bit 508).
        if mutate_bar && lambda == zero && liquidity_k == 0 && !flow_gate {
            let mut shares: BTreeMap<NetUid, U64F64> = subnets_to_emit_to
                .iter()
                .map(|&netuid| {
                    let p = raw_prices.get(&netuid).copied().unwrap_or(zero);
                    (
                        netuid,
                        p.checked_div(raw_total_moving_prices).unwrap_or(zero),
                    )
                })
                .collect();
            if price_gate {
                Self::maybe_update_emission_gate_bar(&shares);
                Self::apply_emission_gate(&mut shares);
            }
            return (shares, raw_total_moving_prices, Vec::new());
        }

        // Stage 1: maybe_matured(price) over ALL subnets_to_emit_to (Audit #4).
        let need_flow_clocks = lambda > zero || flow_gate || !mutate_bar;
        let now = if need_flow_clocks {
            Self::flow_clocks()
        } else {
            (zero, zero)
        };
        let mut unmatured_map: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        let mut funding_map: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        let mut eff_map: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        let mut reserves = BTreeMap::new();
        let mut eff_total = zero;

        for &netuid in subnets_to_emit_to {
            let p = raw_prices.get(&netuid).copied().unwrap_or(zero);
            let p_eff = if lambda == zero && liquidity_k == 0 {
                if !mutate_bar {
                    unmatured_map.insert(netuid, Self::unmatured_liquid_at(netuid, now));
                    funding_map.insert(netuid, Self::pending_initial_funding_at(netuid, now));
                }
                p
            } else {
                let u = if lambda > zero {
                    let u_liq = Self::unmatured_liquid_at(netuid, now);
                    let u_seed = Self::pending_initial_funding_at(netuid, now);
                    if !mutate_bar {
                        unmatured_map.insert(netuid, u_liq);
                        funding_map.insert(netuid, u_seed);
                    }
                    u_liq.saturating_add(u_seed)
                } else {
                    if !mutate_bar {
                        unmatured_map.insert(netuid, Self::unmatured_liquid_at(netuid, now));
                        funding_map.insert(netuid, Self::pending_initial_funding_at(netuid, now));
                    }
                    zero
                };
                let reserve = SubnetTAO::<T>::get(netuid).to_u64();
                if flow_gate || !mutate_bar {
                    reserves.insert(netuid, reserve);
                }
                let factor = Self::effective_price_factor(lambda, liquidity_k, reserve, u);
                p.saturating_mul(factor)
            };
            eff_total = eff_total.saturating_add(p_eff);
            eff_map.insert(netuid, p_eff);
        }

        let mut shares: BTreeMap<NetUid, U64F64> = subnets_to_emit_to
            .iter()
            .map(|&netuid| {
                let p_eff = eff_map.get(&netuid).copied().unwrap_or(zero);
                (netuid, p_eff.checked_div(eff_total).unwrap_or(zero))
            })
            .collect();

        // Stage 2: maybe_gated_price(p_eff) over ALL subnets_to_emit_to (Audit #4 & #5).
        let mut price_mult_map: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        if price_gate {
            let theta = if mutate_bar {
                Self::maybe_update_emission_gate_bar(&shares);
                EmissionGateBar::<T>::get()
            } else {
                Self::effective_emission_gate_bar(&shares)
            };
            if theta > zero {
                let h = EmissionGateExponent::<T>::get();
                for (&netuid, &share) in &shares {
                    let mult = if share > zero {
                        let ratio = theta.checked_div(share).unwrap_or_else(U64F64::max_value);
                        one.safe_div(one.saturating_add(Self::safe_pow(ratio, h)))
                    } else {
                        zero
                    };
                    price_mult_map.insert(netuid, mult);
                }
            }
            Self::apply_emission_gate_with_bar(&mut shares, theta);
        }

        // Stage 3: maybe_gated_flow(flow) — filter !SubnetEmissionEnabled ONLY here (Audit #4).
        let mut flow_rank_map: BTreeMap<NetUid, u16> = BTreeMap::new();
        let mut flow_mult_map: BTreeMap<NetUid, U64F64> = BTreeMap::new();
        let mut ranked = Vec::new();
        if flow_gate || !mutate_bar {
            for (&net, &price) in &shares {
                if price > zero && SubnetEmissionEnabled::<T>::get(net) {
                    let reserve = reserves
                        .get(&net)
                        .copied()
                        .unwrap_or_else(|| SubnetTAO::<T>::get(net).to_u64());
                    let bits = Self::credited_flow_at(net, now).2.to_bits();
                    ranked.push((FlowRankKey::new(net, bits, reserve), price));
                }
            }
            ranked.sort_unstable_by(|(a, _), (b, _)| a.compare(b));
        }
        if flow_gate {
            let k = u64::from(EmissionBarRank::<T>::get());
            let temperature = FlowGateTemperature::<T>::get();
            let mut total = zero;
            for (i, (FlowRankKey { net, .. }, price)) in ranked.iter_mut().enumerate() {
                let rank = (i as u64).saturating_add(1);
                let mult = Self::flow_multiplier(rank, k, temperature);
                if !mutate_bar {
                    flow_rank_map.insert(*net, u16::try_from(rank).unwrap_or(u16::MAX));
                    flow_mult_map.insert(*net, mult);
                }
                *price = price.saturating_mul(mult);
                total = total.saturating_add(*price);
            }
            if total > zero {
                for (FlowRankKey { net, .. }, weighted) in ranked {
                    shares.insert(net, weighted.safe_div(total));
                }
            } else {
                // Fallback path: restore Stage-2 weights (renormalized over enabled subnets)
                // and report flow_gate_mult = 1 in read-only views (Audit #9).
                if !mutate_bar {
                    for mult in flow_mult_map.values_mut() {
                        *mult = one;
                    }
                }
                let enabled_sum = shares
                    .iter()
                    .filter(|&(&net, _)| SubnetEmissionEnabled::<T>::get(net))
                    .fold(zero, |acc, (_, &s)| acc.saturating_add(s));
                if enabled_sum > zero {
                    for (&net, share) in shares.iter_mut() {
                        if SubnetEmissionEnabled::<T>::get(net) {
                            *share = share.safe_div(enabled_sum);
                        }
                    }
                }
            }
            for &net in subnets_to_emit_to {
                if !SubnetEmissionEnabled::<T>::get(net) {
                    shares.insert(net, zero);
                }
            }
        } else if !mutate_bar {
            // Even when FlowGateEnabled is false, report each enabled positive-weight subnet's
            // flow rank for inspection (Audit #6).
            for (i, (FlowRankKey { net, .. }, _)) in ranked.into_iter().enumerate() {
                flow_rank_map.insert(net, u16::try_from(i.saturating_add(1)).unwrap_or(u16::MAX));
            }
        }

        let infos = if mutate_bar {
            Vec::new()
        } else {
            // In the read-only view, mirror `get_subnet_block_emissions` (disabled-subnet
            // zeroing/renormalization + MaxSubnetEmissionShare cap) so `final_weight`
            // matches live emissions across all settings.
            let mut final_shares = shares.clone();
            Self::finalize_enabled_shares(&mut final_shares);
            subnets_to_emit_to
                .iter()
                .map(|&netuid| {
                    let final_weight = final_shares.get(&netuid).copied().unwrap_or(zero);
                    crate::rpc_info::flow_info::EmissionGateInfo {
                        netuid,
                        raw_price: raw_prices.get(&netuid).copied().unwrap_or(zero).to_bits(),
                        unmatured_u: unmatured_map
                            .get(&netuid)
                            .copied()
                            .unwrap_or(zero)
                            .to_bits(),
                        initial_funding_u: funding_map
                            .get(&netuid)
                            .copied()
                            .unwrap_or(zero)
                            .to_bits(),
                        effective_price: eff_map.get(&netuid).copied().unwrap_or(zero).to_bits(),
                        price_gate_mult: price_mult_map
                            .get(&netuid)
                            .copied()
                            .unwrap_or(one)
                            .to_bits(),
                        flow_rank: flow_rank_map.get(&netuid).copied().unwrap_or(0),
                        flow_gate_mult: flow_mult_map
                            .get(&netuid)
                            .copied()
                            .unwrap_or(one)
                            .to_bits(),
                        final_weight: final_weight.to_bits(),
                    }
                })
                .collect()
        };

        (shares, raw_total_moving_prices, infos)
    }

    /// Evaluate only the non-positive exponential and reflect around K.
    /// Outside the safe I64F64 exponential range use the limiting values.
    pub(crate) fn flow_multiplier(rank: u64, k: u64, temperature: U64F64) -> U64F64 {
        let one = U64F64::saturating_from_num(1);
        if rank == k {
            return U64F64::from_bits(1u128 << 63);
        }
        let distance = U64F64::saturating_from_num(rank.abs_diff(k));
        let x = distance
            .checked_div(temperature)
            .unwrap_or_else(U64F64::max_value);
        let tail = if x >= U64F64::saturating_from_num(40) {
            U64F64::default()
        } else {
            let negative = I64F64::default().saturating_sub(I64F64::saturating_from_num(x));
            let e: I64F64 = exp(negative).unwrap_or_default();
            let e = U64F64::saturating_from_num(e).min(one);
            e.safe_div(one.saturating_add(e))
        };
        if rank < k {
            one.saturating_sub(tail)
        } else {
            tail
        }
    }

    /// Blocks between emission gate bar recomputations. Matching the standard
    /// tempo keeps the bar steady between epochs so per-block price wiggles
    /// cannot flap emission at the boundary.
    pub const EMISSION_BAR_UPDATE_INTERVAL: u64 = 360;

    /// Recomputes the emission gate bar (theta) when due.
    ///
    /// Two selection modes, both properties of the demand distribution over
    /// *positive* shares, so registering empty subnets does not move the bar:
    ///
    /// * Rank mode (`EmissionBarRank` N > 0): theta is the Nth-largest demand
    ///   share, so exactly the top N subnets sit at or above the gate midpoint
    ///   regardless of how the distribution shifts. If fewer than N subnets
    ///   have demand, theta is the smallest positive share (everyone passes).
    ///
    /// * q-mass mode (N == 0): sort demand shares descending and accumulate
    ///   until the running total crosses `EmissionBarQuantile` (q); the share
    ///   at the crossing is the bar. Subnets above the bar collectively carry
    ///   q of demand.
    ///
    /// Pure helper: computes the effective `EmissionGateBar` (`theta`) in memory
    /// without mutating storage, matching `maybe_update_emission_gate_bar` when
    /// the stored bar is empty or due for refresh (Audit #5).
    fn effective_emission_gate_bar(shares: &BTreeMap<NetUid, U64F64>) -> U64F64 {
        let zero = U64F64::saturating_from_num(0);
        let current_bar = EmissionGateBar::<T>::get();
        let block = Self::get_current_block_as_u64();
        let update_due = block
            .checked_rem(Self::EMISSION_BAR_UPDATE_INTERVAL)
            .unwrap_or_default()
            == 0;
        if current_bar > zero && !update_due {
            return current_bar;
        }

        let mut sorted: Vec<U64F64> = shares.values().copied().collect();
        sorted.sort_unstable_by(|a, b| b.cmp(a));

        let rank = EmissionBarRank::<T>::get();
        let theta = if rank > 0 {
            sorted
                .iter()
                .filter(|share| **share > zero)
                .nth(usize::from(rank).saturating_sub(1))
                .or_else(|| sorted.iter().filter(|share| **share > zero).next_back())
                .copied()
                .unwrap_or(zero)
        } else {
            let q = EmissionBarQuantile::<T>::get();
            let mut cumulative = zero;
            let mut crossing = zero;
            for share in sorted {
                cumulative = cumulative.saturating_add(share);
                crossing = share;
                if cumulative >= q {
                    break;
                }
            }
            crossing
        };

        if theta > zero { theta } else { current_bar }
    }

    fn maybe_update_emission_gate_bar(shares: &BTreeMap<NetUid, U64F64>) {
        let zero = U64F64::saturating_from_num(0);
        let current_bar = EmissionGateBar::<T>::get();
        let block = Self::get_current_block_as_u64();
        let update_due = block
            .checked_rem(Self::EMISSION_BAR_UPDATE_INTERVAL)
            .unwrap_or_default()
            == 0;
        if current_bar > zero && !update_due {
            return;
        }

        let theta = Self::effective_emission_gate_bar(shares);
        if theta > zero {
            EmissionGateBar::<T>::put(theta);
            let rank = EmissionBarRank::<T>::get();
            log::debug!("Emission gate bar updated: theta = {theta:?} (rank = {rank:?})");
        }
    }

    /// Applies the Hill emission gate in place and renormalizes.
    ///
    /// gate(s) = s^h / (s^h + theta^h), computed as 1 / (1 + (theta/s)^h) so
    /// that `safe_pow` operates on the well-conditioned ratio theta/s instead
    /// of s^h itself, which underflows I32F32 precision for deep-tail shares.
    /// The gate passes exactly 1/2 at the bar, ~1 well above it, and ~0 well
    /// below it. A zero bar (never computed) disables the gate.
    ///
    /// When every gated share underflows to zero (e.g. a stale `theta` far above
    /// all shares with a steep `h`), the ungated shares are restored so the
    /// block's emission cannot be stranded.
    pub(crate) fn apply_emission_gate(shares: &mut BTreeMap<NetUid, U64F64>) {
        Self::apply_emission_gate_with_bar(shares, EmissionGateBar::<T>::get());
    }

    fn apply_emission_gate_with_bar(shares: &mut BTreeMap<NetUid, U64F64>, theta: U64F64) {
        let zero = U64F64::saturating_from_num(0);
        let one = U64F64::saturating_from_num(1);

        if theta <= zero {
            return;
        }
        let h = EmissionGateExponent::<T>::get();

        let ungated = shares.clone();

        for share in shares.values_mut() {
            if *share <= zero {
                continue;
            }
            let ratio = theta.checked_div(*share).unwrap_or_else(U64F64::max_value);
            // For s << theta, safe_pow saturates and the gate goes to ~0;
            // for s >> theta, the ratio underflows ln and safe_pow returns 0,
            // so the gate goes to 1. Both limits are the intended behavior.
            let gate = one.safe_div(one.saturating_add(Self::safe_pow(ratio, h)));
            *share = share.saturating_mul(gate);
        }

        let total = shares
            .values()
            .copied()
            .fold(zero, |acc, s| acc.saturating_add(s));
        if total > zero {
            for share in shares.values_mut() {
                *share = share.safe_div(total);
            }
        } else {
            // Fixed-point underflow can zero every gated product (stale
            // theta ≫ share with large h). Restore the pre-gate distribution
            // rather than emit zero everywhere.
            *shares = ungated;
            log::warn!("Emission gate underflowed to zero total; restoring ungated shares");
        }
    }

    // Implementation of shares that uses subnet EMA prices (SubnetMovingPrice),
    // not the active/spot alpha price. When `FlowPriceMaturityLambda` is nonzero,
    // each subnet's EMA price output is discounted by
    // `max(0, 1 - lambda * min(U_i, tau_i) / tau_i)` where `U_i` is decayed
    // unmatured liquid stake (excluding covers and burns) and `tau_i` is `SubnetTAO`.
    // When `lambda == 0`, returns via the original path with no extra storage reads.
    #[cfg(test)]
    pub(crate) fn get_shares_price_ema(subnets_to_emit_to: &[NetUid]) -> BTreeMap<NetUid, U64F64> {
        Self::get_shares_price_ema_with_total(subnets_to_emit_to).0
    }

    #[cfg(test)]
    fn get_shares_price_ema_with_total(
        subnets_to_emit_to: &[NetUid],
    ) -> (BTreeMap<NetUid, U64F64>, U64F64) {
        let zero = U64F64::saturating_from_num(0);
        let lambda = FlowPriceMaturityLambda::<T>::get();
        let liquidity_k = FlowPriceLiquidityK::<T>::get();
        if lambda == zero && liquidity_k == 0 {
            // Read moving prices once while summing.
            let mut total_moving_prices = zero;
            let prices: Vec<(NetUid, U64F64)> = subnets_to_emit_to
                .iter()
                .map(|&netuid| {
                    let moving_price = Self::get_moving_alpha_price(netuid);
                    total_moving_prices = total_moving_prices.saturating_add(moving_price);
                    (netuid, moving_price)
                })
                .collect();
            log::debug!("total_moving_prices: {total_moving_prices:?}");

            // Calculate shares.
            let shares = prices
                .into_iter()
                .map(|(netuid, moving_price)| {
                    log::debug!("moving_price_i: {moving_price:?}");
                    let share = moving_price
                        .checked_div(total_moving_prices)
                        .unwrap_or(zero);
                    (netuid, share)
                })
                .collect::<BTreeMap<NetUid, U64F64>>();
            return (shares, total_moving_prices);
        }

        let now = if lambda > zero {
            Self::flow_clocks()
        } else {
            (zero, zero)
        };
        let mut effective_prices = Vec::with_capacity(subnets_to_emit_to.len());
        let mut total_moving_prices = zero;
        for &netuid in subnets_to_emit_to {
            let moving_price = Self::get_moving_alpha_price(netuid);
            let u = if lambda > zero {
                Self::unmatured_liquid_at(netuid, now)
                    .saturating_add(Self::pending_initial_funding_at(netuid, now))
            } else {
                zero
            };
            let reserve = SubnetTAO::<T>::get(netuid).to_u64();
            let factor = Self::effective_price_factor(lambda, liquidity_k, reserve, u);
            let p_eff = moving_price.saturating_mul(factor);
            total_moving_prices = total_moving_prices.saturating_add(p_eff);
            effective_prices.push((netuid, p_eff));
        }
        log::debug!("total_moving_prices (maturity-discounted): {total_moving_prices:?}");

        let shares = effective_prices
            .into_iter()
            .map(|(netuid, p_eff)| {
                let share = p_eff.checked_div(total_moving_prices).unwrap_or(zero);
                (netuid, share)
            })
            .collect::<BTreeMap<NetUid, U64F64>>();
        (shares, total_moving_prices)
    }
}
