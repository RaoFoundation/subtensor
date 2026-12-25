use super::*;
use crate::coinbase::tao::CreditOf;
use alloc::collections::{BTreeMap, BTreeSet};
use frame_support::traits::{Get, Imbalance};
use safe_math::*;
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

// Distribute dividends to each hotkey
macro_rules! asfloat {
    ($val:expr) => {
        U96F32::saturating_from_num($val)
    };
}

macro_rules! tou64 {
    ($val:expr) => {
        $val.saturating_to_num::<u64>()
    };
}

struct DividendSlice<AccountId> {
    recipient: AccountId,
    alpha: U96F32,
    root: U96F32,
    root_take: U96F32,
    total: U96F32,
}

/// Apportion `budget` across `shares` by largest remainder in `U256`
/// (tie-break: larger share, then index). Zero shares get zero; outputs sum to `budget`
/// whenever `sum(shares) > 0`.
fn apportion_largest_remainder(shares: &[u128], budget: u64) -> Vec<AlphaBalance> {
    let mut payouts = alloc::vec![AlphaBalance::ZERO; shares.len()];
    let total = shares
        .iter()
        .fold(U256::zero(), |sum, &s| sum.saturating_add(U256::from(s)));
    if total.is_zero() || budget == 0 {
        return payouts;
    }
    let budget_u256 = U256::from(budget);
    let mut remainders = Vec::with_capacity(shares.len());
    let mut allocated = 0u64;
    for (idx, &share) in shares.iter().enumerate() {
        if share == 0 {
            continue;
        }
        let (quotient, rem) = U256::from(share).saturating_mul(budget_u256).div_mod(total);
        let q = quotient.low_u64();
        if let Some(cell) = payouts.get_mut(idx) {
            *cell = AlphaBalance::from(q);
        }
        allocated = allocated.saturating_add(q);
        if !rem.is_zero() {
            remainders.push((idx, rem, share));
        }
    }
    let leftover = usize::try_from(budget.saturating_sub(allocated)).unwrap_or(remainders.len());
    if leftover > 0 {
        remainders.sort_unstable_by_key(|&(idx, rem, share)| {
            (core::cmp::Reverse(rem), core::cmp::Reverse(share), idx)
        });
        for (idx, _, _) in remainders.into_iter().take(leftover) {
            if let Some(cell) = payouts.get_mut(idx) {
                *cell = cell.saturating_add(AlphaBalance::from(1u64));
            }
        }
    }
    payouts
}

impl<T: Config> Pallet<T> {
    pub fn run_coinbase(block_emission_credit: CreditOf<T>) {
        let _null_epoch_weight = Self::run_coinbase_weighing_null_epochs(block_emission_credit);
    }

    /// Runs the coinbase. Returns the weight of the Null epochs that ran in this
    /// block: the fixed block-step envelope does not include them.
    pub(crate) fn run_coinbase_weighing_null_epochs(block_emission_credit: CreditOf<T>) -> Weight {
        let current_block: u64 = Self::get_current_block_as_u64();
        let subnets: Vec<NetUid> = Self::get_all_subnet_netuids()
            .into_iter()
            .filter(|netuid| !netuid.is_root())
            .collect();
        let subnets_to_emit_to: Vec<NetUid> = Self::get_subnets_to_emit_to(&subnets);
        Self::run_coinbase_for(
            &subnets,
            &subnets_to_emit_to,
            current_block,
            block_emission_credit,
        )
        .0
    }

    pub(crate) fn run_coinbase_for(
        subnets: &[NetUid],
        subnets_to_emit_to: &[NetUid],
        current_block: u64,
        block_emission_credit: CreditOf<T>,
    ) -> (Weight, BTreeSet<NetUid>) {
        let block_emission = U96F32::saturating_from_num(block_emission_credit.peek());
        log::debug!(
            "Running coinbase for block {current_block:?} with block emission: {block_emission:?}"
        );

        // Reset per-block root sell counters from the previous block.
        // Root sells happen after coinbase, so their accumulated values
        // are consumed here at the start of the next block.
        let _ = SubnetRootSellTao::<T>::clear(u32::MAX, None);

        log::debug!("All subnets: {subnets:?}");
        log::debug!("Subnets to emit to: {subnets_to_emit_to:?}");

        // --- 3. Get emissions for subnets to emit to
        let (subnet_emissions, total_moving_prices) =
            Self::get_subnet_block_emissions_with_total_price(subnets_to_emit_to, block_emission);
        log::debug!("Subnet emissions: {subnet_emissions:?}");
        let root_sell_flag = Self::root_sell_flag_for_total_price(total_moving_prices);
        log::debug!("Root sell flag: {root_sell_flag:?}");

        // --- 4. Emit to subnets for this block.
        Self::emit_to_subnets(
            subnets_to_emit_to,
            &subnet_emissions,
            block_emission_credit,
            root_sell_flag,
        );

        // --- 5. Drain pending emissions.
        let (emissions_to_distribute, owner_change_weight, epoch_block_eq_current) =
            Self::drain_pending_weighing_with_epoch_set(subnets, current_block);

        // --- 6. Distribute the emissions to the subnets.
        Self::distribute_emissions_to_subnets(&emissions_to_distribute);

        // --- 7. Weigh the Null epochs, owner takeovers, and owner-cut auto-locks that ran.
        let auto_lock_weight = emissions_to_distribute.iter().fold(
            Weight::zero(),
            |acc, (&netuid, &(_, _, _, owner_cut))| {
                if !owner_cut.is_zero() && OwnerCutAutoLockEnabled::<T>::get(netuid) {
                    acc.saturating_add(Self::lending_lock_change_weight())
                } else {
                    acc
                }
            },
        );
        let weight = Self::null_epochs_weight(emissions_to_distribute.keys().copied())
            .saturating_add(owner_change_weight)
            .saturating_add(auto_lock_weight);
        (weight, epoch_block_eq_current)
    }

    /// Weight of one Null epoch for each Null subnet in `netuids`, by its
    /// mechanism count and its UID count.
    pub(crate) fn null_epochs_weight(netuids: impl Iterator<Item = NetUid>) -> Weight {
        netuids
            .filter(|netuid| Self::get_epoch_consensus(*netuid) == EpochConsensus::Null)
            .fold(Weight::zero(), |total, netuid| {
                total.saturating_add(
                    <<T as Config>::WeightInfo as crate::weights::WeightInfo>::null_epoch(
                        u32::from(u8::from(Self::get_current_mechanism_count(netuid))),
                        u32::from(Self::get_subnetwork_n(netuid)),
                    ),
                )
            })
    }

    pub fn inject_and_maybe_swap(
        subnets_to_emit_to: &[NetUid],
        tao_in: &BTreeMap<NetUid, U96F32>,
        alpha_in: &BTreeMap<NetUid, U96F32>,
        excess_tao: &BTreeMap<NetUid, U96F32>,
        credit: CreditOf<T>,
    ) {
        let mut remaining_credit = credit;
        let mut total_added_stake = TaoBalance::ZERO;
        for netuid_i in subnets_to_emit_to.iter() {
            let maybe_subnet_account_id = Self::get_subnet_account_id(*netuid_i);
            if let Some(subnet_account_id) = maybe_subnet_account_id {
                let tao_in_i: TaoBalance =
                    tou64!(*tao_in.get(netuid_i).unwrap_or(&asfloat!(0))).into();
                let alpha_in_i: AlphaBalance =
                    tou64!(*alpha_in.get(netuid_i).unwrap_or(&asfloat!(0))).into();
                let tao_to_swap_with: TaoBalance =
                    tou64!(excess_tao.get(netuid_i).unwrap_or(&asfloat!(0))).into();

                let mut actual_excess = TaoBalance::ZERO;

                if tao_to_swap_with > TaoBalance::ZERO {
                    // Turn excess_tao portion of credit into TaoBalance on subnet account
                    match Self::spend_tao(&subnet_account_id, remaining_credit, tao_to_swap_with) {
                        Ok(remainder) => {
                            remaining_credit = remainder;

                            let buy_swap_result = Self::swap_tao_for_alpha(
                                *netuid_i,
                                tao_to_swap_with,
                                T::SwapInterface::max_price(),
                                true,
                            );
                            match buy_swap_result {
                                Ok(buy_swap_result_ok) => {
                                    let bought_alpha: AlphaBalance =
                                        buy_swap_result_ok.amount_paid_out.into();
                                    SubnetProtocolAlpha::<T>::mutate(*netuid_i, |total| {
                                        *total = total.saturating_add(bought_alpha);
                                    });

                                    // Record actual excess TAO that entered pool.
                                    actual_excess = buy_swap_result_ok.amount_paid_in;
                                }
                                Err(error) => {
                                    match Self::withdraw_tao_as_credit(
                                        &subnet_account_id,
                                        tao_to_swap_with,
                                    ) {
                                        Ok(refund_credit) => {
                                            remaining_credit =
                                                remaining_credit.merge(refund_credit);
                                        }
                                        Err(withdraw_error) => {
                                            log::error!(
                                                "Failed to revert excess TAO deposit after swap failure: netuid_i = {netuid_i:?}, tao_to_swap_with = {tao_to_swap_with:?}, swap_error = {error:?}, withdraw_error = {withdraw_error:?}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        Err(remainder) => {
                            remaining_credit = remainder;
                            let remaining_balance = remaining_credit.peek();
                            log::error!(
                                "Failed to spend credit: tao_to_swap_with = {tao_to_swap_with:?}, netuid_i = {netuid_i:?}, remaining_balance = {remaining_balance:?}"
                            );
                        }
                    }
                }

                // Materialize this block's TAO before updating balancer reservoir
                // state. If spending fails, do not let the swap pallet consume
                // reservoir state as if this block's TAO arrived.
                let materialized_tao_delta = if tao_in_i.is_zero() {
                    TaoBalance::ZERO
                } else {
                    match Self::spend_tao(&subnet_account_id, remaining_credit, tao_in_i) {
                        Ok(remainder) => {
                            remaining_credit = remainder;
                            tao_in_i
                        }
                        Err(remainder) => {
                            remaining_credit = remainder;
                            let remaining_balance = remaining_credit.peek();
                            log::error!(
                                "Failed to spend credit: tao_delta = {tao_in_i:?}, netuid_i = {netuid_i:?}, remaining_balance = {remaining_balance:?}"
                            );
                            TaoBalance::ZERO
                        }
                    }
                };

                // Decide which current/reservoir liquidity can become price-active
                // without pushing balancer weights out of range. Only already
                // materialized current TAO is offered to the swap pallet.
                let (price_active_tao, price_active_alpha) =
                    T::SwapInterface::adjust_protocol_liquidity(
                        *netuid_i,
                        materialized_tao_delta,
                        alpha_in_i,
                    );

                // Materialize this block's alpha emission, then add only the
                // price-active portion to the pool reserve. The price-active
                // portion may include alpha that was materialized in an earlier
                // block and held in the reservoir.
                // Skip redundant zero-to-zero writes via `try_get` (preserving absent-key
                // materialization; intentional suppression of unchanged overlay writes,
                // matching `SubnetFastMovingPrice` / `SubnetGammaPrice`).
                let _ = Self::mint_alpha(*netuid_i, alpha_in_i);
                if !price_active_alpha.is_zero()
                    || SubnetAlphaInEmission::<T>::try_get(*netuid_i).ok()
                        != Some(AlphaBalance::ZERO)
                {
                    SubnetAlphaInEmission::<T>::insert(*netuid_i, price_active_alpha);
                }
                Self::increase_provided_alpha_reserve(*netuid_i, price_active_alpha);

                // Add only the price-active TAO to the pool reserve. This may
                // include TAO materialized in an earlier block and held in the
                // reservoir.
                if !actual_excess.is_zero()
                    || SubnetExcessTao::<T>::try_get(*netuid_i).ok() != Some(TaoBalance::ZERO)
                {
                    SubnetExcessTao::<T>::insert(*netuid_i, actual_excess);
                }
                if !price_active_tao.is_zero()
                    || SubnetTaoInEmission::<T>::try_get(*netuid_i).ok() != Some(TaoBalance::ZERO)
                {
                    SubnetTaoInEmission::<T>::insert(*netuid_i, price_active_tao);
                }
                if !price_active_tao.is_zero() {
                    Self::increase_provided_tao_reserve(*netuid_i, price_active_tao);
                    total_added_stake = total_added_stake.saturating_add(price_active_tao);
                }
                let block_inflation_tao = actual_excess.saturating_add(price_active_tao);
                if !block_inflation_tao.is_zero() {
                    Self::record_protocol_inflow(*netuid_i, block_inflation_tao);
                }
                Self::accrue_subnet_cumulative_tao_emission(*netuid_i, block_inflation_tao);
            }
        }
        if !total_added_stake.is_zero() {
            TotalStake::<T>::mutate(|total| {
                *total = total.saturating_add(total_added_stake);
            });
        }

        // Remaining imbalance should be zero at this point. If not, log error and burn.
        let remaining_balance = remaining_credit.peek();
        if !remaining_balance.is_zero() {
            // log::error!("Unspent imbalance remains: remaining_balance = {remaining_balance:?}");
            Self::recycle_or_burn_credit(remaining_credit);
        }
    }

    pub fn get_subnet_terms(
        subnet_emissions: &BTreeMap<NetUid, U96F32>,
    ) -> (
        BTreeMap<NetUid, U96F32>,
        BTreeMap<NetUid, U96F32>,
        BTreeMap<NetUid, U96F32>,
        BTreeMap<NetUid, U96F32>,
    ) {
        // Computation is described in detail in the dtao whitepaper.
        let mut tao_in: BTreeMap<NetUid, U96F32> = BTreeMap::new();
        let mut alpha_in: BTreeMap<NetUid, U96F32> = BTreeMap::new();
        let mut alpha_out: BTreeMap<NetUid, U96F32> = BTreeMap::new();
        let mut excess_tao: BTreeMap<NetUid, U96F32> = BTreeMap::new();

        if subnet_emissions.is_empty() {
            return (tao_in, alpha_in, alpha_out, excess_tao);
        }
        let weighted_root_tao = Self::weighted_root_tao();
        let total_supply = I96F32::saturating_from_num(TotalSupply::<T>::get());
        let default_block_emission = I96F32::saturating_from_num(DefaultBlockEmission::<T>::get());

        // Only calculate for subnets that we are emitting to.
        for (&netuid_i, &tao_emission_i) in subnet_emissions.iter() {
            // Get alpha_emission this block, reusing `SubnetAlphaIn` for spot pricing below.
            let alpha_in_reserve = SubnetAlphaIn::<T>::get(netuid_i);
            let alpha_issuance_i =
                Self::get_alpha_issuance_with_alpha_in(netuid_i, alpha_in_reserve);
            let alpha_emission_i: U96F32 = asfloat!(
                Self::get_block_emission_for_issuance_with(
                    alpha_issuance_i.into(),
                    total_supply,
                    default_block_emission,
                )
                .unwrap_or(0)
            );
            log::debug!("alpha_emission_i: {alpha_emission_i:?}");

            // Get subnet price.
            let price_i: U96F32 = U96F32::saturating_from_num(
                T::SwapInterface::current_alpha_price_with_alpha_reserve(
                    netuid_i.into(),
                    alpha_in_reserve,
                ),
            );
            log::debug!("price_i: {price_i:?}");

            let mut tao_in_i: U96F32 = tao_emission_i;
            let alpha_out_i: U96F32 = alpha_emission_i;
            let mut alpha_in_i: U96F32 = tao_emission_i.safe_div_or(price_i, U96F32::from_num(0.0));

            // Cap alpha injection by the subnet's root proportion of its alpha emission.
            // root_proportion = tao_weight / (tao_weight + alpha_issuance), so as a subnet
            // ages its alpha issuance grows, root_proportion shrinks, and the injection cap
            // falls. The TAO emission that can no longer be injected as liquidity becomes
            // excess TAO and is routed into chain buys instead. This is what transitions
            // older subnets from liquidity injection to chain buys over time.
            let root_proportion_i: U96F32 =
                crate::subnets::emission_weights::root_proportion_from_weighted(
                    weighted_root_tao,
                    U96F32::from_num(alpha_issuance_i),
                );
            let alpha_injection_cap: U96F32 = root_proportion_i.saturating_mul(alpha_emission_i);
            if alpha_in_i > alpha_injection_cap {
                alpha_in_i = alpha_injection_cap;
                tao_in_i = alpha_in_i.saturating_mul(price_i);
            }

            let excess_amount: U96F32 = tao_emission_i.saturating_sub(tao_in_i);
            excess_tao.insert(netuid_i, excess_amount);

            // Insert values into maps
            tao_in.insert(netuid_i, tao_in_i);
            alpha_in.insert(netuid_i, alpha_in_i);
            alpha_out.insert(netuid_i, alpha_out_i);
        }
        (tao_in, alpha_in, alpha_out, excess_tao)
    }

    pub fn emit_to_subnets(
        subnets_to_emit_to: &[NetUid],
        subnet_emissions: &BTreeMap<NetUid, U96F32>,
        credit: CreditOf<T>,
        root_sell_flag: bool,
    ) {
        // --- 1. Get subnet terms (tao_in, alpha_in, and alpha_out)
        // and excess_tao amounts.
        let (tao_in, alpha_in, alpha_out, excess_amount) = Self::get_subnet_terms(subnet_emissions);

        log::debug!("tao_in: {tao_in:?}");
        log::debug!("alpha_in: {alpha_in:?}");
        log::debug!("alpha_out: {alpha_out:?}");
        log::debug!("excess_amount: {excess_amount:?}");

        // --- 2. Inject TAO and ALPHA to pool and swap with excess TAO.
        Self::inject_and_maybe_swap(
            subnets_to_emit_to,
            &tao_in,
            &alpha_in,
            &excess_amount,
            credit,
        );

        // --- 3. Inject ALPHA for participants.
        if subnets_to_emit_to.is_empty() {
            return;
        }
        let default_validator = Self::emission_weight_to_fixed(Self::default_validator_emission());
        let weighted_root_tao = Self::weighted_root_tao();
        for netuid_i in subnets_to_emit_to.iter() {
            // Get alpha_out for this block.
            let alpha_out_i: U96F32 = *alpha_out.get(netuid_i).unwrap_or(&asfloat!(0));

            // Apportion whole rao across `[burn, recycle, owner, validator, miner, gamma]` so
            // minted alpha equals the exact sum of routed shares.
            let [burn_w, recycle_w, owner_w, validator_w, miner_w] =
                Self::get_subnet_emission_weights(*netuid_i);
            let gamma_w = SubnetGammaEmission::<T>::get(*netuid_i)
                .iter()
                .fold(0u64, |total, (_, share)| total.saturating_add(*share));
            let shares =
                [burn_w, recycle_w, owner_w, validator_w, miner_w, gamma_w].map(u128::from);
            let payouts = apportion_largest_remainder(&shares, tou64!(alpha_out_i));
            let alpha_created = payouts
                .iter()
                .fold(AlphaBalance::ZERO, |sum, &x| sum.saturating_add(x));
            let [
                burn_alpha,
                recycle_alpha,
                owner_cut_alpha,
                total_validator_alpha,
                pending_server_alpha,
                gamma_alpha,
            ]: [AlphaBalance; 6] = payouts.try_into().unwrap_or_default();
            // Skip redundant equal-value writes while still materializing absent keys
            // (matches the unchanged-write suppression pattern of `SubnetFastMovingPrice`).
            if SubnetAlphaOutEmission::<T>::try_get(*netuid_i).ok() != Some(alpha_created) {
                SubnetAlphaOutEmission::<T>::insert(*netuid_i, alpha_created);
            }

            Self::resolve_to_alpha_out(Self::mint_alpha(*netuid_i, alpha_created));
            Self::burn_subnet_alpha(*netuid_i, burn_alpha);
            Self::recycle_subnet_alpha(*netuid_i, recycle_alpha);

            // Owner cut: slot 2, zero means disabled.
            log::debug!("owner_cut_alpha: {owner_cut_alpha:?}");
            if !owner_cut_alpha.is_zero() {
                PendingOwnerCut::<T>::mutate(*netuid_i, |total| {
                    *total = total.saturating_add(owner_cut_alpha);
                });
                SubnetOwnerCutAccrued::<T>::mutate(*netuid_i, |total| {
                    *total = total.saturating_add(owner_cut_alpha);
                });
            }

            log::debug!("total_validator_alpha: {total_validator_alpha:?}");
            log::debug!("pending_server_alpha: {pending_server_alpha:?}");

            // Root takes its baseline share off the top of the validator slot, capped at the
            // whole slot; any sub-rao remainder stays with local alpha validators.
            // Keep #3490 exact-rao slots from `apportion_largest_remainder` above; do not
            // recompute validator/miner cuts via U96F32 mul (that would break conservation).
            let baseline_root = Self::baseline_root_emission_share_with(
                default_validator,
                weighted_root_tao,
                Self::get_alpha_issuance(*netuid_i),
            );
            let root_alpha = if validator_w
                <= crate::subnets::emission_weights::emission_share_to_parts(baseline_root)
            {
                total_validator_alpha
            } else {
                AlphaBalance::from(tou64!(alpha_out_i.saturating_mul(baseline_root)))
                    .min(total_validator_alpha)
            };
            log::debug!("root_alpha: {root_alpha:?}");
            let pending_validator_alpha = total_validator_alpha.saturating_sub(root_alpha);
            log::debug!("pending_validator_alpha: {pending_validator_alpha:?}");

            // Accumulate the server alpha emission.
            PendingServerEmission::<T>::mutate(*netuid_i, |total| {
                *total = total.saturating_add(pending_server_alpha);
            });
            // Accumulate the gamma shares together, allotted and converted at the subnet's epoch.
            if !gamma_alpha.is_zero() {
                PendingGammaEmission::<T>::mutate(*netuid_i, |total| {
                    *total = total.saturating_add(gamma_alpha);
                });
            }
            // Accumulate the validator alpha emission.
            PendingValidatorEmission::<T>::mutate(*netuid_i, |total| {
                *total = total.saturating_add(pending_validator_alpha);
            });
            // Peak TotalAlphaStaked over the tempo for the measured-yield denominator.
            Self::track_staker_yield_stake_peak(*netuid_i);

            if root_sell_flag {
                // Only accumulate root alpha divs if root sell is allowed.
                PendingRootAlphaDivs::<T>::mutate(*netuid_i, |total| {
                    *total = total.saturating_add(root_alpha);
                });
            } else {
                // If we are not selling the root alpha, we should recycle it.
                Self::recycle_subnet_alpha(*netuid_i, root_alpha);
            }
        }
    }

    /// Per-block epoch cap (`MaxEpochsPerBlock`) and the order in which due subnets
    /// take its slots.
    /// A large Null epoch settles in the same block, using one scheduler slot
    /// for the block, so the due Null subnet that lowers the cap takes that slot
    /// first. In `subnets` order, an earlier due subnet could take it in every block
    /// while the Null subnet stays due and keeps the cap at 1.
    /// Pure Yuma blocks retain the configured epoch cap and the order of `subnets`.
    fn epoch_schedule_for_block(subnets: &[NetUid], current_block: u64) -> (u32, Vec<NetUid>) {
        let configured = u32::from(Self::get_max_epochs_per_block());
        let due_null = subnets.iter().copied().find(|netuid| {
            !netuid.is_root()
                && Self::get_epoch_consensus(*netuid) == EpochConsensus::Null
                && Self::should_run_epoch(*netuid, current_block)
        });
        match due_null {
            Some(due_null) => {
                let mut order = Vec::with_capacity(subnets.len());
                order.push(due_null);
                order.extend(subnets.iter().copied().filter(|netuid| *netuid != due_null));
                (configured.min(1), order)
            }
            None => (configured, subnets.to_vec()),
        }
    }

    /// Subnets whose epoch slot is due *this* block but is deferred by the per-block
    /// cap. Mirrors `drain_pending`, including its slot order.
    pub fn epochs_deferred_this_block(subnets: &[NetUid], current_block: u64) -> BTreeSet<NetUid> {
        let (cap, slot_order) = Self::epoch_schedule_for_block(subnets, current_block);
        let due: Vec<NetUid> = slot_order
            .into_iter()
            .filter(|netuid| Self::should_run_epoch(*netuid, current_block))
            .collect();
        // When total due subnets fit within the per-block cap, none can be deferred,
        // so skip the expensive `Keys::iter_prefix` consistency scan here (drain_pending checks it).
        if u32::try_from(due.len()).is_ok_and(|n| n <= cap) {
            return BTreeSet::new();
        }
        let mut deferred: BTreeSet<NetUid> = BTreeSet::new();
        let mut epochs_run_this_block: u32 = 0;

        for netuid in due {
            // Per-block cap — due subnets beyond the limit are deferred.
            if epochs_run_this_block >= cap {
                deferred.insert(netuid);
                continue;
            }
            if Self::is_epoch_input_state_consistent(netuid) {
                epochs_run_this_block = epochs_run_this_block.saturating_add(1);
            }
        }
        deferred
    }

    pub fn drain_pending(
        subnets: &[NetUid],
        current_block: u64,
    ) -> BTreeMap<NetUid, (AlphaBalance, AlphaBalance, AlphaBalance, AlphaBalance)> {
        Self::drain_pending_weighing_with_epoch_set(subnets, current_block).0
    }

    #[cfg(test)]
    pub(crate) fn drain_pending_weighing(
        subnets: &[NetUid],
        current_block: u64,
    ) -> (
        BTreeMap<NetUid, (AlphaBalance, AlphaBalance, AlphaBalance, AlphaBalance)>,
        Weight,
        Vec<NetUid>,
    ) {
        let (emissions_to_distribute, owner_change_weight, epoch_block_eq_current) =
            Self::drain_pending_weighing_with_epoch_set(subnets, current_block);
        (
            emissions_to_distribute,
            owner_change_weight,
            epoch_block_eq_current.into_iter().collect(),
        )
    }

    pub(crate) fn drain_pending_weighing_with_epoch_set(
        subnets: &[NetUid],
        current_block: u64,
    ) -> (
        BTreeMap<NetUid, (AlphaBalance, AlphaBalance, AlphaBalance, AlphaBalance)>,
        Weight,
        BTreeSet<NetUid>,
    ) {
        // Map of netuid to (pending_server_alpha, pending_validator_alpha, pending_root_alpha, pending_owner_cut).
        let mut emissions_to_distribute: BTreeMap<
            NetUid,
            (AlphaBalance, AlphaBalance, AlphaBalance, AlphaBalance),
        > = BTreeMap::new();
        let mut owner_change_weight = Weight::zero();
        // Exact set of subnets in `subnets` whose final `LastEpochBlock` equals `current_block`
        // after this loop (consumed/skipped epoch slots plus any pre-seeded `LastEpochBlock ==
        // current_block`, e.g. block 0, `migrate_dynamic_tempo`, or same-block direct calls).
        let mut epoch_block_eq_current: BTreeSet<NetUid> = BTreeSet::new();
        // Per-block cap on number of epochs that may run; the rest are deferred 1 block forward
        // by setting `PendingEpochAt`.
        let (max_epochs_per_block, slot_order) =
            Self::epoch_schedule_for_block(subnets, current_block);
        let mut epochs_run_this_block: u32 = 0;
        for netuid in slot_order {
            // Keep the scheduler age bounded per subnet. `tempo + 1` is enough to
            // record that a due epoch missed its slot while avoiding an unbounded
            // public counter when the epoch is repeatedly deferred or its input
            // state remains inconsistent.
            let tempo = Self::get_tempo(netuid);
            let max_blocks_since_last_step = u64::from(tempo).saturating_add(1);
            let blocks_since_last_step = BlocksSinceLastStep::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(1).min(max_blocks_since_last_step);
                *total
            });

            let (should_run, observed_last_epoch_block) = Self::should_run_epoch_with_tempo(
                netuid,
                current_block,
                tempo,
                Some(blocks_since_last_step),
            );
            if !should_run {
                // Normal non-due `tempo > 0` subnets already read `LastEpochBlock` above
                // (`Some(last)`); only `tempo == 0` falls back to a storage read.
                let last_eq_current = observed_last_epoch_block.map_or_else(
                    || LastEpochBlock::<T>::get(netuid) == current_block,
                    |last| last == current_block,
                );
                if last_eq_current {
                    epoch_block_eq_current.insert(netuid);
                }
                continue;
            }

            // Per-block cap — defer if already at limit.
            if epochs_run_this_block >= max_epochs_per_block {
                let next_block = current_block.saturating_add(1);
                PendingEpochAt::<T>::insert(netuid, next_block);
                Self::deposit_event(Event::EpochDeferred {
                    netuid,
                    from_block: current_block,
                    to_block: next_block,
                });
                let last_eq_current = observed_last_epoch_block.map_or_else(
                    || LastEpochBlock::<T>::get(netuid) == current_block,
                    |last| last == current_block,
                );
                if last_eq_current {
                    epoch_block_eq_current.insert(netuid);
                }
                continue;
            }

            if Self::is_epoch_input_state_consistent(netuid) {
                // Reset blocks-since counter; LastMechansimStepBlock is written
                // post-distribute (see the caller), so bonds masking can read the
                // previous successful run.
                BlocksSinceLastStep::<T>::insert(netuid, 0);
                Self::flush_pending_pool_liquidity_tax(netuid, current_block);

                // Get and drain the subnet pending emission.
                let pending_server_alpha = PendingServerEmission::<T>::get(netuid);
                PendingServerEmission::<T>::insert(netuid, AlphaBalance::ZERO);

                let pending_validator_alpha = PendingValidatorEmission::<T>::get(netuid);
                PendingValidatorEmission::<T>::insert(netuid, AlphaBalance::ZERO);

                // Always drain root dividends into the epoch that earned them. While the basket
                // seed owns the destination maps, the resulting per-hotkey credits are deferred
                // below instead of aggregating this amount for a later validator distribution.
                let pending_root_alpha = PendingRootAlphaDivs::<T>::get(netuid);
                PendingRootAlphaDivs::<T>::insert(netuid, AlphaBalance::ZERO);

                // Get and drain the pending owner cut.
                let owner_cut = PendingOwnerCut::<T>::get(netuid);
                PendingOwnerCut::<T>::insert(netuid, AlphaBalance::ZERO);

                // Save the emissions to distribute.
                emissions_to_distribute.insert(
                    netuid,
                    (
                        pending_server_alpha,
                        pending_validator_alpha,
                        pending_root_alpha,
                        owner_cut,
                    ),
                );
                epochs_run_this_block = epochs_run_this_block.saturating_add(1);

                // Change subnet owner based on conviction.
                owner_change_weight
                    .saturating_accrue(Self::change_subnet_owner_if_needed_weighing(netuid));
            } else {
                // Schedule advances below; execution skipped. Pending emissions accumulate
                // and will be drained by the next successful epoch.
                Self::deposit_event(Event::EpochSkipped {
                    netuid,
                    block: current_block,
                });
            }

            // Advance the schedule unconditionally — the slot is consumed.
            LastEpochBlock::<T>::insert(netuid, current_block);
            PendingEpochAt::<T>::insert(netuid, 0);
            SubnetEpochIndex::<T>::mutate(netuid, |idx| *idx = idx.saturating_add(1));
            epoch_block_eq_current.insert(netuid);
        }
        (
            emissions_to_distribute,
            owner_change_weight,
            epoch_block_eq_current,
        )
    }

    pub fn distribute_emissions_to_subnets(
        emissions_to_distribute: &BTreeMap<
            NetUid,
            (AlphaBalance, AlphaBalance, AlphaBalance, AlphaBalance),
        >,
    ) {
        let current_block = Self::get_current_block_as_u64();
        for (
            &netuid,
            &(pending_server_alpha, pending_validator_alpha, pending_root_alpha, pending_owner_cut),
        ) in emissions_to_distribute.iter()
        {
            // Distribute the emission to the subnet.
            Self::distribute_emission(
                netuid,
                pending_server_alpha,
                pending_validator_alpha,
                pending_root_alpha,
                pending_owner_cut,
            );
            Self::mint_gamma_emission(netuid);
            LastMechansimStepBlock::<T>::insert(netuid, current_block);
            if current_block > 0 && Self::get_epoch_consensus(netuid) == EpochConsensus::Yuma {
                LastYumaStepBlock::<T>::insert(netuid, current_block);
            }
        }
    }

    pub(crate) fn root_sell_flag_for_total_price(total_ema_price: U64F64) -> bool {
        // If the total EMA price is less than or equal to 1
        // then we WILL NOT root sell.
        total_ema_price > U64F64::saturating_from_num(1)
    }

    #[cfg(test)]
    pub fn get_network_root_sell_flag(subnets_to_emit_to: &[NetUid]) -> bool {
        let total_ema_price: U64F64 = subnets_to_emit_to
            .iter()
            .map(|netuid| Self::get_moving_alpha_price(*netuid))
            .sum();

        Self::root_sell_flag_for_total_price(total_ema_price)
    }

    fn get_owner_hotkeys(netuid: NetUid, coldkey: &T::AccountId) -> Vec<T::AccountId> {
        // Gather (block, uid, hotkey) only for hotkeys that have a UID and a registration block.
        let mut triples: Vec<(u64, u16, T::AccountId)> = OwnedHotkeys::<T>::get(coldkey)
            .into_iter()
            .filter_map(|hotkey| {
                // Uids must exist, filter_map ignores hotkeys without UID
                Uids::<T>::get(netuid, &hotkey).map(|uid| {
                    let block = BlockAtRegistration::<T>::get(netuid, uid);
                    (block, uid, hotkey)
                })
            })
            .collect();

        // Sort by BlockAtRegistration (descending), then by uid (ascending)
        // Recent registration is priority so that we can let older keys expire (get non-immune)
        triples.sort_by(|(b1, u1, _), (b2, u2, _)| b2.cmp(b1).then(u1.cmp(u2)));

        // Project to just hotkeys
        let mut owner_hotkeys: Vec<T::AccountId> =
            triples.into_iter().map(|(_, _, hk)| hk).collect();

        // Insert subnet owner hotkey in the beginning of the list if valid and not
        // already present
        if let Ok(owner_hk) = SubnetOwnerHotkey::<T>::try_get(netuid)
            && Uids::<T>::get(netuid, &owner_hk).is_some()
            && !owner_hotkeys.contains(&owner_hk)
        {
            owner_hotkeys.insert(0, owner_hk);
        }

        owner_hotkeys
    }

    pub fn distribute_dividends_and_incentives(
        netuid: NetUid,
        owner_cut: AlphaBalance,
        incentives: BTreeMap<T::AccountId, AlphaBalance>,
        alpha_dividends: BTreeMap<T::AccountId, U96F32>,
        root_alpha_dividends: BTreeMap<T::AccountId, U96F32>,
    ) {
        // Distribute the owner cut.
        if let Ok(owner_coldkey) = SubnetOwner::<T>::try_get(netuid)
            && let Ok(owner_hotkey) = SubnetOwnerHotkey::<T>::try_get(netuid)
        {
            // Increase stake for owner hotkey and coldkey.
            log::debug!(
                "owner_hotkey: {owner_hotkey:?} owner_coldkey: {owner_coldkey:?}, owner_cut: {owner_cut:?}"
            );
            Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &owner_hotkey,
                &owner_coldkey,
                netuid,
                owner_cut,
            );
            // If the subnet is leased, notify the lease logic that owner cut has been
            // distributed, and lock only the part of the cut the lease keeps: the
            // contributors' share is paid out from this position and must stay unlocked.
            let retained_cut = if let Some(lease_id) = SubnetUidToLeaseId::<T>::get(netuid) {
                Self::distribute_leased_network_dividends(lease_id, owner_cut);
                Self::leased_owner_cut_retained(lease_id, owner_cut)
            } else {
                owner_cut
            };

            // Auto-lock owner's cut
            Self::auto_lock_owner_cut(netuid, retained_cut);
        } else {
            Self::recycle_subnet_alpha(netuid, owner_cut);
        }

        // Distribute mining incentives.
        let subnet_owner_coldkey = SubnetOwner::<T>::get(netuid);
        let owner_hotkeys = Self::get_owner_hotkeys(netuid, &subnet_owner_coldkey);
        log::debug!("incentives: owner hotkeys: {owner_hotkeys:?}");
        // Track total miner emission vs the portion withheld from miners this tempo
        // (directed to an owner/immune hotkey) to record the withheld proportion.
        let mut total_incentive: AlphaBalance = AlphaBalance::ZERO;
        let mut withheld_incentive: AlphaBalance = AlphaBalance::ZERO;
        for (hotkey, incentive) in incentives {
            if incentive.is_zero() {
                continue;
            }
            log::debug!("incentives: hotkey: {incentive:?}");
            total_incentive = total_incentive.saturating_add(incentive);

            // Skip/burn miner-emission for immune keys
            if owner_hotkeys.contains(&hotkey) {
                log::debug!(
                    "incentives: hotkey: {hotkey:?} is SN owner hotkey or associated hotkey, skipping {incentive:?}"
                );
                // Miner emission directed to an owner (immune) hotkey is withheld from
                // miners whether it is recycled or burned. Count both toward the withheld
                // proportion so the emission penalty cannot be dodged by choosing Recycle
                // and an unset RecycleOrBurn config is not uniquely penalized.
                withheld_incentive = withheld_incentive.saturating_add(incentive);
                // Check if we should recycle or burn the incentive
                match RecycleOrBurn::<T>::try_get(netuid) {
                    Ok(RecycleOrBurnEnum::Recycle) => {
                        log::debug!("recycling {incentive:?}");
                        Self::recycle_subnet_alpha(netuid, incentive);
                    }
                    Ok(RecycleOrBurnEnum::Burn) | Err(_) => {
                        log::debug!("burning {incentive:?}");
                        Self::burn_subnet_alpha(netuid, incentive);
                    }
                }
                continue;
            }

            let owner: T::AccountId = Owner::<T>::get(&hotkey);

            // Settle collateral first: below a miner-set floor, part of the
            // emission is captured into the lock (staked to the registered
            // hotkey itself, never the auto-stake destination, so it lands on
            // the guarded position); above the floor, earned emission
            // releases locked collateral. Miner incentive is fully
            // capturable. Only the uncaptured remainder is credited below.
            let captured =
                Self::settle_miner_collateral(netuid, &hotkey, &owner, incentive, incentive);
            let liquid = incentive.saturating_sub(captured);
            if liquid.is_zero() {
                continue;
            }

            let maybe_dest = AutoStakeDestination::<T>::get(&owner, netuid);

            // Always stake but only emit event if autostake is set.
            let destination = maybe_dest.clone().unwrap_or(hotkey.clone());

            if let Some(dest) = maybe_dest {
                log::debug!("incentives: auto staking {liquid:?} to {dest:?}");
                Self::deposit_event(Event::<T>::AutoStakeAdded {
                    netuid,
                    destination: dest,
                    hotkey: hotkey.clone(),
                    owner: owner.clone(),
                    incentive: liquid,
                });
            }

            Self::credit_epoch_owner_emission(&destination, &owner, netuid, liquid);
        }

        // Record the proportion of this tempo's miner emission that was withheld from
        // miners (directed to owner/immune hotkeys, whether recycled or burned).
        // MinerBurned is observational only: the payout already withholds once by
        // recycling/burning owner-directed incentive above. Live SubnetEmissionWeights
        // are not mutated from MinerBurned — syncing withheld into the miner→burn
        // weight slots would double-withhold (halve the miner slot on the next tempo).
        let withheld_proportion: U96F32 = U96F32::saturating_from_num(withheld_incentive.to_u64())
            .checked_div(U96F32::saturating_from_num(total_incentive.to_u64()))
            .unwrap_or_else(|| U96F32::saturating_from_num(0));
        MinerBurned::<T>::insert(netuid, withheld_proportion);

        // Split validator take vs delegator/root remainder with `remainder = total - floor(take)`.
        let split_dividend_take = |hotkey: &T::AccountId, owner: &T::AccountId, divs: U96F32| {
            let total: AlphaBalance = tou64!(divs).into();
            let take: AlphaBalance =
                tou64!(Self::get_hotkey_take_float(hotkey).saturating_mul(divs)).into();
            let captured = Self::settle_miner_collateral(netuid, hotkey, owner, total, take);
            (take.saturating_sub(captured), total.saturating_sub(take))
        };

        // Distribute alpha divs. Full dividend drives collateral release; only validator
        // take is capturable.
        let _ = AlphaDividendsPerSubnet::<T>::clear_prefix(netuid, u32::MAX, None);
        // Measured staker yield: sum nominator alpha after take (what staked
        // alpha holders receive). Peak stake over the tempo is the denominator.
        let mut staker_alpha_paid = AlphaBalance::ZERO;
        for (hotkey, alpha_divs) in alpha_dividends {
            let owner: T::AccountId = Owner::<T>::get(&hotkey);
            // #3490: remainder = total − floor(take) so take + nominator == total exactly.
            let (liquid_take, nominator_alpha) = split_dividend_take(&hotkey, &owner, alpha_divs);
            if !liquid_take.is_zero() {
                log::debug!("hotkey: {hotkey:?} alpha_take: {liquid_take:?}");
                Self::credit_epoch_owner_emission(&hotkey, &owner, netuid, liquid_take);
            }
            if !nominator_alpha.is_zero() {
                log::debug!("hotkey: {hotkey:?} alpha_divs: {nominator_alpha:?}");
                staker_alpha_paid = staker_alpha_paid.saturating_add(nominator_alpha);
                if Self::hotkey_share_pool_has_members(&hotkey, netuid) {
                    // The beta escrow can hold shares in this pool: its part of the credit
                    // is live basket alpha and must enter the sell-cap accumulator (#3492).
                    let escrow_before = Self::basket_live_escrow_alpha(&hotkey, netuid);
                    Self::increase_stake_for_hotkey_on_subnet(&hotkey, netuid, nominator_alpha);
                    Self::note_basket_escrow_growth(&hotkey, netuid, escrow_before);
                } else {
                    // Nobody holds shares in this pool, so a pool-wide credit would sit
                    // unowned in `TotalHotkeyAlpha` until the first later depositor is
                    // quoted all of it. Credit the owner instead, which opens the pool.
                    Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                        &hotkey,
                        &owner,
                        netuid,
                        nominator_alpha,
                    );
                }
                AlphaDividendsPerSubnet::<T>::mutate(netuid, &hotkey, |divs| {
                    *divs = divs.saturating_add(nominator_alpha);
                });
            }
            let total_hotkey_alpha = TotalHotkeyAlpha::<T>::get(&hotkey, netuid);
            if total_hotkey_alpha.is_zero() {
                TotalHotkeyAlphaLastEpoch::<T>::remove(hotkey, netuid);
            } else {
                TotalHotkeyAlphaLastEpoch::<T>::insert(hotkey, netuid, total_hotkey_alpha);
            }
        }
        Self::record_staker_yield_sample(netuid, staker_alpha_paid);

        // Distribute root alpha divs.
        let _ = RootAlphaDividendsPerSubnet::<T>::clear_prefix(netuid, u32::MAX, None);
        for (hotkey, root_alpha) in root_alpha_dividends {
            let owner: T::AccountId = Owner::<T>::get(&hotkey);
            // #3490: same exact take/remainder split as alpha dividends above.
            let (liquid_take, root_claimable_alpha) =
                split_dividend_take(&hotkey, &owner, root_alpha);
            if !liquid_take.is_zero() {
                log::debug!("hotkey: {hotkey:?} alpha_take: {liquid_take:?}");
                Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                    &hotkey,
                    &owner,
                    netuid,
                    liquid_take,
                );
            }

            if !root_claimable_alpha.is_zero() {
                // Queue the validator's root dividend for its beta basket. The deposit
                // itself (share mint priced against the fund's full NAV — one AMM quote
                // per holding) is deliberately not done here: epochs enqueue, and the
                // per-block flush deposits each hotkey's credits from all subnets as
                // one batch, so epoch blocks no longer pay
                // validators x holdings quotes.
                Self::enqueue_root_dividend(&hotkey, netuid, root_claimable_alpha);

                RootAlphaDividendsPerSubnet::<T>::insert(netuid, &hotkey, root_claimable_alpha);
            }
        }
    }

    fn calculate_dividend_and_incentive_distribution_inner(
        netuid: NetUid,
        pending_root_alpha: AlphaBalance,
        pending_validator_alpha: AlphaBalance,
        hotkey_emission: Vec<(T::AccountId, AlphaBalance, AlphaBalance)>,
        tao_weight: U96F32,
    ) -> (
        BTreeMap<T::AccountId, AlphaBalance>,
        BTreeMap<T::AccountId, U96F32>,
        BTreeMap<T::AccountId, U96F32>,
        AlphaBalance,
    ) {
        let zero = asfloat!(0.0);
        let skip_zero_dividends = Self::get_epoch_consensus(netuid) == EpochConsensus::Null;
        let mut incentives: BTreeMap<T::AccountId, AlphaBalance> = BTreeMap::new();
        let mut units: BTreeMap<T::AccountId, [U96F32; 3]> = BTreeMap::new();
        let mut ck_burn_alpha = zero;
        let mut ck_burn_root = zero;

        for (hotkey, incentive, dividend) in hotkey_emission {
            incentives
                .entry(hotkey.clone())
                .and_modify(|e| *e = e.saturating_add(incentive))
                .or_insert(incentive);
            if skip_zero_dividends && dividend.is_zero() {
                continue;
            }
            let (slices, burn_alpha, burn_root) =
                Self::split_parent_child_dividends(&hotkey, netuid, dividend, tao_weight);
            ck_burn_alpha = ck_burn_alpha.saturating_add(burn_alpha);
            ck_burn_root = ck_burn_root.saturating_add(burn_root);
            for s in slices {
                let entry = units.entry(s.recipient).or_insert([zero; 3]);
                entry[0] = entry[0].saturating_add(s.alpha);
                entry[1] = entry[1].saturating_add(s.root);
                entry[2] = entry[2].saturating_add(s.root_take);
            }
        }

        let mut alpha_shares: Vec<u128> = Vec::with_capacity(units.len().saturating_add(1));
        for [alpha_u, _, _] in units.values() {
            alpha_shares.push(alpha_u.to_bits());
        }
        alpha_shares.push(ck_burn_alpha.to_bits());
        let alpha_payouts =
            apportion_largest_remainder(&alpha_shares, pending_validator_alpha.to_u64());

        let mut root_shares: Vec<u128> =
            Vec::with_capacity(units.len().saturating_mul(2).saturating_add(1));
        for [_, root_u, take_u] in units.values() {
            root_shares.push(root_u.to_bits());
            root_shares.push(take_u.to_bits());
        }
        root_shares.push(ck_burn_root.to_bits());
        let root_payouts = apportion_largest_remainder(&root_shares, pending_root_alpha.to_u64());

        // Subtract recipient payouts from funded budgets; the residual is the exact
        // amount to recycle (childkey burn plus any budget with no eligible recipient).
        let mut prop_alpha_dividends: BTreeMap<T::AccountId, U96F32> = BTreeMap::new();
        let mut root_alpha_dividends: BTreeMap<T::AccountId, U96F32> = BTreeMap::new();
        let mut unallocated_alpha = pending_validator_alpha;
        let mut unallocated_root = pending_root_alpha;
        for ((hotkey, _), (alpha_rao, root_pair)) in units
            .into_iter()
            .zip(alpha_payouts.into_iter().zip(root_payouts.chunks_exact(2)))
        {
            if let [root_rao, take_rao] = *root_pair {
                unallocated_alpha = unallocated_alpha.saturating_sub(alpha_rao);
                unallocated_root = unallocated_root
                    .saturating_sub(root_rao)
                    .saturating_sub(take_rao);
                prop_alpha_dividends
                    .insert(hotkey.clone(), asfloat!(alpha_rao.saturating_add(take_rao)));
                root_alpha_dividends.insert(hotkey, asfloat!(root_rao));
            }
        }

        (
            incentives,
            prop_alpha_dividends,
            root_alpha_dividends,
            unallocated_alpha.saturating_add(unallocated_root),
        )
    }

    pub fn calculate_dividend_and_incentive_distribution(
        netuid: NetUid,
        pending_root_alpha: AlphaBalance,
        pending_validator_alpha: AlphaBalance,
        hotkey_emission: Vec<(T::AccountId, AlphaBalance, AlphaBalance)>,
        tao_weight: U96F32,
    ) -> (
        BTreeMap<T::AccountId, AlphaBalance>,
        (
            BTreeMap<T::AccountId, U96F32>,
            BTreeMap<T::AccountId, U96F32>,
        ),
    ) {
        let (incentives, alpha_dividends, root_alpha_dividends, _) =
            Self::calculate_dividend_and_incentive_distribution_inner(
                netuid,
                pending_root_alpha,
                pending_validator_alpha,
                hotkey_emission,
                tao_weight,
            );
        (incentives, (alpha_dividends, root_alpha_dividends))
    }

    pub fn distribute_emission(
        netuid: NetUid,
        pending_server_alpha: AlphaBalance,
        pending_validator_alpha: AlphaBalance,
        pending_root_alpha: AlphaBalance,
        pending_owner_cut: AlphaBalance,
    ) {
        log::debug!(
            "Draining pending alpha emission for netuid {netuid:?}, pending_server_alpha: {pending_server_alpha:?}, pending_validator_alpha: {pending_validator_alpha:?}, pending_root_alpha: {pending_root_alpha:?}, pending_owner_cut: {pending_owner_cut:?}"
        );

        let tao_weight = Self::get_tao_weight();
        let hotkey_emission = Self::epoch_with_mechanism_budgets(
            netuid,
            pending_server_alpha,
            pending_validator_alpha,
            pending_root_alpha,
        );
        log::debug!("hotkey_emission: {hotkey_emission:?}");

        let incentive_sum = hotkey_emission
            .iter()
            .fold(AlphaBalance::default(), |acc, (_, incentive, _)| {
                acc.saturating_add(*incentive)
            });
        log::debug!("incentive_sum: {incentive_sum:?}");

        // Any local budget not paid out as miner incentives goes to local alpha validators
        // (or is recycled below if none qualify).
        let validator_alpha = pending_server_alpha
            .saturating_add(pending_validator_alpha)
            .saturating_sub(incentive_sum);

        let (incentives, alpha_dividends, root_alpha_dividends, unallocated) =
            Self::calculate_dividend_and_incentive_distribution_inner(
                netuid,
                pending_root_alpha,
                validator_alpha,
                hotkey_emission,
                tao_weight,
            );
        Self::recycle_subnet_alpha(netuid, unallocated);

        Self::distribute_dividends_and_incentives(
            netuid,
            pending_owner_cut,
            incentives,
            alpha_dividends,
            root_alpha_dividends,
        );
    }

    fn self_stake_components(
        hotkey: &T::AccountId,
        netuid: NetUid,
        tao_weight: U96F32,
    ) -> (U96F32, U96F32, U96F32) {
        let mut remaining_proportion: U96F32 = U96F32::saturating_from_num(1.0);
        for (proportion, _) in Self::get_children(hotkey, netuid) {
            remaining_proportion = remaining_proportion.saturating_sub(
                U96F32::saturating_from_num(proportion)
                    .safe_div(U96F32::saturating_from_num(u64::MAX)),
            );
        }
        let alpha_stake: U96F32 =
            U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(hotkey, netuid));
        let weighted_root: U96F32 =
            U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(hotkey, NetUid::ROOT))
                .saturating_mul(tao_weight);
        (alpha_stake, weighted_root, remaining_proportion)
    }

    /// Split a hotkey's epoch dividend across parents and self while preserving
    /// each source's `(alpha, root)` stake provenance, and return any `(burn_alpha, burn_root)`
    /// childkey-burn shares to be apportioned and recycled from the funded budgets.
    fn split_parent_child_dividends(
        hotkey: &T::AccountId,
        netuid: NetUid,
        dividends: AlphaBalance,
        tao_weight: U96F32,
    ) -> (Vec<DividendSlice<T::AccountId>>, U96F32, U96F32) {
        let zero = U96F32::saturating_from_num(0);
        if dividends.is_zero() {
            let zero_slice = |recipient| DividendSlice {
                recipient,
                alpha: zero,
                root: zero,
                root_take: zero,
                total: zero,
            };
            let mut slices: Vec<DividendSlice<T::AccountId>> = Self::get_parents(hotkey, netuid)
                .into_iter()
                .map(|(_, parent)| zero_slice(parent))
                .collect();
            slices.push(zero_slice(hotkey.clone()));
            // Keep #3490/(HEAD) burn-tuple return; #3458 early-returned Vec only.
            return (slices, zero, zero);
        }
        let validating_emission: U96F32 = U96F32::saturating_from_num(dividends);
        let mut remaining_emission: U96F32 = validating_emission;
        let burn_take_proportion: U96F32 = Self::get_ck_burn();
        let child_take_proportion: U96F32 =
            U96F32::saturating_from_num(Self::get_childkey_take(hotkey, netuid))
                .safe_div(U96F32::saturating_from_num(u16::MAX));
        let childkey_owner = Self::get_owning_coldkey_for_hotkey(hotkey);

        let (self_alpha_stake, self_weighted_root, self_remaining) =
            Self::self_stake_components(hotkey, netuid, tao_weight);
        let self_stake_total = self_alpha_stake.saturating_add(self_weighted_root);
        let self_combined = self_alpha_stake
            .saturating_mul(self_remaining)
            .saturating_add(self_weighted_root.saturating_mul(self_remaining));
        let mut total_contribution = self_combined;
        let mut parent_contributions: Vec<(T::AccountId, U96F32, U96F32)> = Vec::new();

        for (proportion, parent) in Self::get_parents(hotkey, netuid) {
            let parent_proportion: U96F32 = U96F32::saturating_from_num(proportion)
                .safe_div(U96F32::saturating_from_num(u64::MAX));
            let parent_alpha: U96F32 =
                U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(&parent, netuid));
            let parent_weighted_root: U96F32 = U96F32::saturating_from_num(
                Self::get_stake_for_hotkey_on_subnet(&parent, NetUid::ROOT),
            )
            .saturating_mul(tao_weight);
            let parent_stake_total = parent_alpha.saturating_add(parent_weighted_root);
            let alpha_prop = parent_alpha.checked_div(parent_stake_total).unwrap_or(zero);
            let combined_contrib = parent_alpha
                .saturating_mul(parent_proportion)
                .saturating_add(parent_weighted_root.saturating_mul(parent_proportion));
            total_contribution = total_contribution.saturating_add(combined_contrib);
            parent_contributions.push((parent, combined_contrib, alpha_prop));
        }

        let mut slices = Vec::with_capacity(parent_contributions.len().saturating_add(1));
        let mut total_child_take = zero;
        let mut child_take_alpha = zero;
        let mut child_take_root = zero;
        let mut ck_burn_alpha = zero;
        let mut ck_burn_root = zero;

        for (parent, combined_contrib, alpha_prop) in parent_contributions {
            let emission_factor = combined_contrib
                .checked_div(total_contribution)
                .unwrap_or(zero);
            let mut parent_emission = validating_emission.saturating_mul(emission_factor);
            remaining_emission = remaining_emission.saturating_sub(parent_emission);

            let mut child_take = zero;
            let mut burn_take = zero;
            if Self::get_owning_coldkey_for_hotkey(&parent) != childkey_owner {
                burn_take = burn_take_proportion.saturating_mul(parent_emission);
                child_take = child_take_proportion.saturating_mul(parent_emission);
                parent_emission = parent_emission
                    .saturating_sub(burn_take)
                    .saturating_sub(child_take);
                total_child_take = total_child_take.saturating_add(child_take);
            }

            let parent_alpha = parent_emission.saturating_mul(alpha_prop);
            let take_alpha = child_take.saturating_mul(alpha_prop);
            let burn_alpha = burn_take.saturating_mul(alpha_prop);
            let (parent_root, take_root, burn_root) =
                if Uids::<T>::contains_key(NetUid::ROOT, &parent) {
                    (
                        parent_emission.saturating_sub(parent_alpha),
                        child_take.saturating_sub(take_alpha),
                        burn_take.saturating_sub(burn_alpha),
                    )
                } else {
                    (zero, zero, zero)
                };
            child_take_alpha = child_take_alpha.saturating_add(take_alpha);
            child_take_root = child_take_root.saturating_add(take_root);
            ck_burn_alpha = ck_burn_alpha.saturating_add(burn_alpha);
            ck_burn_root = ck_burn_root.saturating_add(burn_root);

            slices.push(DividendSlice {
                recipient: parent,
                alpha: parent_alpha,
                root: parent_root,
                root_take: zero,
                total: parent_emission,
            });
        }

        let (self_alpha_divs, self_root_divs) =
            if total_contribution == zero && self_stake_total == zero {
                (remaining_emission, zero)
            } else if total_contribution > zero && self_combined == zero {
                (zero, zero)
            } else {
                let alpha_prop = self_alpha_stake
                    .checked_div(self_stake_total)
                    .unwrap_or(zero);
                let alpha = remaining_emission.saturating_mul(alpha_prop);
                let root = if Uids::<T>::contains_key(NetUid::ROOT, hotkey) {
                    remaining_emission.saturating_sub(alpha)
                } else {
                    zero
                };
                (alpha, root)
            };

        slices.push(DividendSlice {
            recipient: hotkey.clone(),
            alpha: self_alpha_divs.saturating_add(child_take_alpha),
            root: self_root_divs,
            root_take: child_take_root,
            total: remaining_emission.saturating_add(total_child_take),
        });
        (slices, ck_burn_alpha, ck_burn_root)
    }

    /// Returns a list of tuples for each parent associated with this hotkey including self
    /// Each tuples contains the dividends owed to that hotkey given their parent proportion
    /// The hotkey child take proportion is removed from this and added to the tuples for self.
    /// The hotkey also gets a portion based on its own stake contribution, this is added to the childkey take.
    pub fn get_parent_child_dividends_distribution(
        hotkey: &T::AccountId,
        netuid: NetUid,
        dividends: AlphaBalance,
    ) -> Vec<(T::AccountId, AlphaBalance)> {
        Self::split_parent_child_dividends(hotkey, netuid, dividends, Self::get_tao_weight())
            .0
            .into_iter()
            .map(|s| (s.recipient, s.total.saturating_to_num::<u64>().into()))
            .collect()
    }

    /// Checks if the epoch should run for a given subnet based on the current block.
    ///
    /// # Arguments
    /// * `netuid`: The unique identifier of the subnet.
    ///
    /// # Returns
    /// * `bool`: True if the epoch should run, false otherwise.
    pub fn should_run_epoch(netuid: NetUid, current_block: u64) -> bool {
        let tempo = Self::get_tempo(netuid);
        Self::should_run_epoch_with_tempo(netuid, current_block, tempo, None).0
    }

    /// Same predicate as `should_run_epoch`, using an already-loaded tempo (and optional
    /// post-increment `BlocksSinceLastStep`) so callers do not charge duplicate reads.
    ///
    /// Returns `(should_run, observed_last_epoch_block)`, where `observed_last_epoch_block`
    /// is `Some(last)` whenever `LastEpochBlock` was read, letting `drain_pending_weighing`
    /// track `LastEpochBlock == current_block` without a second read.
    pub(crate) fn should_run_epoch_with_tempo(
        netuid: NetUid,
        current_block: u64,
        tempo: u16,
        blocks_since_last_step: Option<u64>,
    ) -> (bool, Option<u64>) {
        if tempo == 0 {
            return (false, None);
        }
        let pending = PendingEpochAt::<T>::get(netuid);
        if pending > 0 && current_block >= pending {
            return (true, None);
        }
        let blocks_since_step =
            blocks_since_last_step.unwrap_or_else(|| BlocksSinceLastStep::<T>::get(netuid));
        if blocks_since_step > u64::from(tempo) {
            return (true, None);
        }
        let last = LastEpochBlock::<T>::get(netuid);
        let blocks_since = current_block.saturating_sub(last);
        (blocks_since >= tempo as u64, Some(last))
    }

    /// Returns the number of blocks remaining before the next automatic epoch under the
    /// stateful scheduler (period `tempo`, anchored on `LastEpochBlock`). Does NOT account for:
    ///     - `PendingEpochAt` (owner-triggered manual fire — could happen sooner),
    ///     - `BlocksSinceLastStep > tempo` safety-net,
    ///     - per-block-cap defer (could push the actual fire one or more blocks later)
    /// Used by the admin-freeze-window predicate and external tooling. Returns `u64::MAX` when
    /// `tempo == 0` (legacy defensive short-circuit).
    pub fn blocks_until_next_auto_epoch(netuid: NetUid, tempo: u16, block_number: u64) -> u64 {
        if tempo == 0 {
            return u64::MAX;
        }
        let last = LastEpochBlock::<T>::get(netuid);
        // Period is `tempo`: next firing at `last + tempo`.
        let next_auto = last.saturating_add(tempo as u64);
        next_auto.saturating_sub(block_number)
    }

    /// Returns the absolute block number at which the next epoch is expected to fire for the
    /// given subnet, considering both the automatic schedule (`LastEpochBlock + tempo`) and
    /// any owner-triggered `PendingEpochAt`. Returns `None` if `tempo == 0` (subnet does not run).
    /// Does NOT account for the per-block cap deferral or the `BlocksSinceLastStep > tempo`
    /// safety-net (which can fire earlier under extreme drift).
    pub fn get_next_epoch_start_block(netuid: NetUid) -> Option<u64> {
        let tempo = Self::get_tempo(netuid);
        if tempo == 0 {
            return None;
        }
        let last = LastEpochBlock::<T>::get(netuid);
        let auto_next = last.saturating_add(tempo as u64);

        let pending = PendingEpochAt::<T>::get(netuid);
        if pending > 0 {
            Some(auto_next.min(pending))
        } else {
            Some(auto_next)
        }
    }
}
