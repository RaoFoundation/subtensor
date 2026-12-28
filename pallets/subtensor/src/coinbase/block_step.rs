use super::*;
use alloc::collections::BTreeSet;
use substrate_fixed::types::{U64F64, U96F32};
use subtensor_runtime_common::NetUid;
use subtensor_swap_interface::SwapHandler;

impl<T: Config + pallet_drand::Config> Pallet<T> {
    /// Executes the necessary operations for each block.
    pub fn block_step() -> Result<Weight, &'static str> {
        Self::block_step_for(&Self::get_all_subnet_netuids())
    }

    pub(crate) fn block_step_for(all_netuids: &[NetUid]) -> Result<Weight, &'static str> {
        let block_number: u64 = Self::get_current_block_as_u64();
        let non_root_subnets: Vec<NetUid> = all_netuids
            .iter()
            .copied()
            .filter(|netuid| !netuid.is_root())
            .collect();

        // --- 1. Update registration burn prices.
        Self::update_registration_prices_for(all_netuids);

        // --- 2. Get the current coinbase emission.
        let block_emission = Self::get_block_emission();
        log::debug!("Block emission: {block_emission:?}");

        // --- 3. Reveal matured weights.
        Self::reveal_crv3_commits_for(&non_root_subnets, block_number);
        // --- 4. Run emission through network. A Null epoch reports its own weight,
        // which depends on the subnet's mechanism and UID counts.
        let subnets_to_emit_to = Self::get_subnets_to_emit_to(&non_root_subnets);
        let (null_epoch_weight, epoch_block_eq_current) = Self::run_coinbase_for(
            &non_root_subnets,
            &subnets_to_emit_to,
            block_number,
            block_emission,
        );
        // --- 4b. Flush queued root-dividend basket deposits: one hotkey per block,
        // round-robin. Runs right after coinbase (and before the price EMA update) so a
        // flush lands where the epoch-inline deposits used to happen.
        let basket_flush_weight = Self::flush_pending_basket_deposits_block();
        // --- 4c. The background beta-index sweep advances one bounded page per block from
        // `on_initialize` (not here), so its work is charged into the hook's weight.
        // --- 4d. Pool liquidity tax: burn the same fraction of SubnetTAO and
        // SubnetAlphaIn on every non-root subnet (price unchanged). After emissions so
        // the tax sees the post-injection reserves; before the EMA so moving prices
        // track the post-tax spot (ratio unchanged).
        let liquidity_tax_weight = Self::apply_pool_liquidity_tax();
        // --- 5. Update moving prices AFTER using them for emissions.
        Self::update_moving_prices_for(&non_root_subnets);
        // --- 6. Update roop prop AFTER using them for emissions.
        Self::update_root_prop_for(&subnets_to_emit_to);
        // --- 7. Set pending children on the epoch; but only after the coinbase has been run.
        Self::try_set_pending_children(all_netuids, &epoch_block_eq_current, block_number);
        // --- 8. Beta baskets are redeemed on-demand by stakers via `claim_root`; no auto-swap.
        // --- 9. Populate root coldkey maps.
        // Keep claimant-discovery storage immutable while the seed migration iterates it.
        if !crate::migrations::migrate_seed_beta_basket::seed_beta_basket_v2_in_progress::<T>() {
            Self::populate_root_coldkey_staking_maps_v2();
        }

        // Return the weight that the fixed block-step envelope does not include.
        Ok(basket_flush_weight
            .saturating_add(null_epoch_weight)
            .saturating_add(liquidity_tax_weight)
            .saturating_add(Self::flow_gate_weight()))
    }

    pub(crate) fn flow_gate_weight() -> Weight {
        // Gate flags (`FlowGateEnabled`, `PriceGateEnabled`), count, K, temperature
        // and both clocks, then eligibility and three flow reads for each live subnet.
        // Also charge the maturity price-discount and pool-depth ramp flags and, when
        // active, their clock + per-subnet reads.
        let maturity = FlowPriceMaturityLambda::<T>::get() > U64F64::default();
        let liquidity_ramp = FlowPriceLiquidityK::<T>::get() > 0;
        let reads_reserve_in_stage1 = maturity || liquidity_ramp;
        let gate_reads = if FlowGateEnabled::<T>::get() {
            // Ranking reuses SubnetTAO when Stage 1 already reads it.
            let reads_per_net = if reads_reserve_in_stage1 { 4 } else { 5 };
            12u64.saturating_add(u64::from(TotalNetworks::<T>::get()).saturating_mul(reads_per_net))
        } else {
            4
        };
        let discount_reads = if maturity {
            6u64.saturating_add(u64::from(TotalNetworks::<T>::get()).saturating_mul(5))
        } else if liquidity_ramp {
            2u64.saturating_add(u64::from(TotalNetworks::<T>::get()))
        } else {
            2
        };
        T::DbWeight::get().reads(gate_reads.saturating_add(discount_reads))
    }

    fn try_set_pending_children(
        all_netuids: &[NetUid],
        epoch_block_eq_current: &BTreeSet<NetUid>,
        block_number: u64,
    ) {
        // Called *after* `run_coinbase` has advanced `LastEpochBlock` for every
        // non-root subnet whose epoch slot was consumed this block (including skipped
        // inconsistent slots) and recorded every non-root subnet whose final
        // `LastEpochBlock == block_number` (reusing the read already performed by
        // `should_run_epoch_with_tempo`). `NetUid::ROOT` is excluded from
        // `non_root_subnets`, so check it directly while preserving `all_netuids` order.
        for &netuid in all_netuids {
            let should_set = if netuid.is_root() {
                LastEpochBlock::<T>::get(netuid) == block_number
            } else {
                epoch_block_eq_current.contains(&netuid)
            };
            if should_set {
                Self::do_set_pending_children(netuid);
            }
        }
    }

    #[cfg(test)]
    pub fn update_moving_prices() {
        Self::update_moving_prices_for(&Self::get_all_subnet_netuids());
    }

    fn update_moving_prices_for(netuids: &[NetUid]) {
        let fast_alpha = Self::fast_moving_price_weight();
        let current_block = Self::get_current_block_as_u64();
        let moving_alpha = U64F64::saturating_from_num(SubnetMovingAlpha::<T>::get());
        // Price anchors protect basket valuation and trading even when a subnet is not
        // currently eligible for emission (for example, registration was disabled). Keep
        // every live dynamic subnet's EMA moving so governance cannot freeze its anchor.
        for &netuid in netuids {
            if netuid.is_root() {
                continue;
            }
            let mechanism = SubnetMechanism::<T>::get(netuid);
            let spot =
                T::SwapInterface::current_alpha_price_with_mechanism(netuid.into(), mechanism);
            if mechanism == 1 {
                Self::update_moving_price_with_spot(
                    netuid,
                    spot,
                    mechanism,
                    fast_alpha,
                    current_block,
                    moving_alpha,
                );
            }
            Self::update_gamma_price_with_spot(netuid, spot, fast_alpha);
        }
    }

    #[cfg(test)]
    pub fn update_root_prop() {
        let subnets_to_emit_to: Vec<NetUid> =
            Self::get_subnets_to_emit_to(&Self::get_all_subnet_netuids());
        Self::update_root_prop_for(&subnets_to_emit_to);
    }

    fn update_root_prop_for(subnets_to_emit_to: &[NetUid]) {
        if subnets_to_emit_to.is_empty() {
            return;
        }
        let weighted_root_tao = Self::weighted_root_tao();
        // Only root_prop for subnets that we emit to.
        for &netuid_i in subnets_to_emit_to {
            let root_prop = crate::subnets::emission_weights::root_proportion_from_weighted(
                weighted_root_tao,
                U96F32::from_num(Self::get_alpha_issuance(netuid_i)),
            );

            // When `weighted_root_tao > 0`, `root_prop` changes every block as alpha issuance
            // grows, so only guard against redundant zero-to-zero writes (preserving absent-key
            // materialization; intentional suppression of unchanged overlay writes, matching
            // `SubnetFastMovingPrice` / `SubnetGammaPrice`).
            if root_prop != U96F32::from_num(0)
                || RootProp::<T>::try_get(netuid_i).ok() != Some(root_prop)
            {
                RootProp::<T>::insert(netuid_i, root_prop);
            }
        }
    }

    pub(crate) fn weighted_root_tao() -> U96F32 {
        U96F32::from_num(Self::get_subnet_tao(NetUid::ROOT)).saturating_mul(Self::get_tao_weight())
    }

    /// Root proportion
    /// `root_tao · TaoWeight / (root_tao · TaoWeight + alpha_issuance)` with the
    /// global TAO weight. It drives the alpha-injection cap in
    /// `get_subnet_terms` and the `RootProp` view, and scaled by the default
    /// validator share it is root's baseline share of the subnet's emission
    /// (`baseline_root_emission_share`). Independent of the subnet's emission
    /// weight vector: changing the validator share must not move TAO-in,
    /// alpha-in, the pool cap or root's payout.
    pub fn root_proportion(netuid: NetUid) -> U96F32 {
        crate::subnets::emission_weights::root_proportion_from_weighted(
            Self::weighted_root_tao(),
            U96F32::from_num(Self::get_alpha_issuance(netuid)),
        )
    }

    #[cfg(test)]
    pub fn reveal_crv3_commits() {
        let current_block = Self::get_current_block_as_u64();
        let subnets: Vec<NetUid> = Self::get_all_subnet_netuids()
            .into_iter()
            .filter(|netuid| !netuid.is_root())
            .collect();
        Self::reveal_crv3_commits_for(&subnets, current_block);
    }

    fn reveal_crv3_commits_for(subnets: &[NetUid], current_block: u64) {
        // Subnets whose epoch is due this block but deferred by the per-block cap.
        let deferred = Self::epochs_deferred_this_block(subnets, current_block);

        for &netuid in subnets {
            if deferred.contains(&netuid) {
                continue;
            }
            // Reveal matured weights.
            if let Err(e) = Self::reveal_crv3_commits_for_subnet(netuid) {
                log::warn!("Failed to reveal commits for subnet {netuid} due to error: {e:?}");
            };
        }
    }
}
