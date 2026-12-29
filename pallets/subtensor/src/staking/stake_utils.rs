use super::*;
use crate::migrations::migrate_alpha_v2::retired::{Alpha, TotalHotkeyShares};
use frame_support::dispatch::{
    DispatchErrorWithPostInfo, DispatchResultWithPostInfo, PostDispatchInfo,
};
use frame_support::storage::StorageNMap as _;
use frame_support::weights::Weight;
use safe_math::*;
use share_pool::{SafeFloat, SharePool, SharePoolDataOperations};
use sp_core::Get;
use sp_std::{collections::btree_map::BTreeMap, ops::Neg};
use substrate_fixed::types::{I64F64, I96F32, U64F64, U96F32};
use subtensor_runtime_common::{
    AlphaBalance, AuthorshipInfo, NetUid, TaoBalance, Token,
    rails::{BASKET_MAX_STAKING_HOTKEYS, is_basket_account, is_hub_account},
};
use subtensor_swap_interface::{Order, PreparedSwap, SwapHandler, SwapResult};

#[derive(Clone, Copy)]
enum StakeTransferPurpose {
    User,
    LeaseDividend,
    LeaseHandover,
}

impl<T: Config> Pallet<T> {
    /// Retrieves the total alpha issuance for a given subnet.
    ///
    /// This function calculates the total alpha issuance by summing the alpha
    /// values from `SubnetAlphaIn` and `SubnetAlphaOut` for the specified subnet.
    ///
    /// # Arguments
    /// * `netuid`: The unique identifier of the subnet.
    ///
    /// # Returns
    /// * `u64`: The total alpha issuance for the specified subnet.
    pub fn get_alpha_issuance(netuid: NetUid) -> AlphaBalance {
        SubnetAlphaIn::<T>::get(netuid)
            .saturating_add(SubnetAlphaOut::<T>::get(netuid))
            .saturating_add(T::SwapInterface::protocol_alpha_reservoir(netuid))
    }

    pub fn get_moving_alpha_price(netuid: NetUid) -> U64F64 {
        let one = U64F64::saturating_from_num(1.0);
        if netuid.is_root() {
            // Root.
            one
        } else if SubnetMechanism::<T>::get(netuid) == 0 {
            // Stable
            one
        } else {
            U64F64::saturating_from_num(SubnetMovingPrice::<T>::get(netuid))
        }
    }

    /// The weight of the new price in the next step of the subnet's slow price average.
    /// `None` before the subnet's start call: its slow average does not advance then.
    pub fn moving_price_step(netuid: NetUid) -> Option<U64F64> {
        let first_emission_block = FirstEmissionBlockNumber::<T>::get(netuid)?;
        let current_block = Self::get_current_block_as_u64();
        let moving_alpha = U64F64::saturating_from_num(SubnetMovingAlpha::<T>::get());
        Some(Self::moving_price_step_with(
            netuid,
            first_emission_block,
            current_block,
            moving_alpha,
        ))
    }

    pub fn moving_price_step_with(
        netuid: NetUid,
        first_emission_block: u64,
        current_block: u64,
        moving_alpha: U64F64,
    ) -> U64F64 {
        // start_call records the following block as the first emission block.
        let start_call_block = first_emission_block.saturating_sub(1);
        let blocks_since_start_call =
            U64F64::saturating_from_num(current_block.saturating_sub(start_call_block));

        // Use halving time hyperparameter. The meaning of this parameter can be best explained under
        // the assumption of a constant price and SubnetMovingAlpha == 0.5: It is how many blocks it
        // will take in order for the distance between current EMA of price and current price to shorten
        // by half.
        let halving_time = EMAPriceHalvingBlocks::<T>::get(netuid);
        moving_alpha.saturating_mul(blocks_since_start_call.safe_div(
            blocks_since_start_call.saturating_add(U64F64::saturating_from_num(halving_time)),
        ))
    }

    #[cfg(test)]
    pub fn update_moving_price(netuid: NetUid) {
        let spot = T::SwapInterface::current_alpha_price(netuid.into());
        Self::update_moving_price_with_spot(
            netuid,
            spot,
            Self::fast_moving_price_weight(),
            Self::get_current_block_as_u64(),
            U64F64::saturating_from_num(SubnetMovingAlpha::<T>::get()),
        );
    }

    pub(crate) fn update_moving_price_with_spot(
        netuid: NetUid,
        spot: U64F64,
        fast_alpha: U64F64,
        current_block: u64,
        moving_alpha: U64F64,
    ) {
        let Some(first_emission_block) = FirstEmissionBlockNumber::<T>::get(netuid) else {
            // Basket price protection needs a live fast anchor even before start_call.
            // The slow emission/pruning EMA must not accumulate a pre-start history.
            Self::update_fast_moving_price_with_spot(netuid, spot, fast_alpha);
            return;
        };
        let alpha =
            Self::moving_price_step_with(netuid, first_emission_block, current_block, moving_alpha);
        // Because alpha = b / (b + h), where b and h > 0, alpha < 1, so 1 - alpha > 0.
        // We can use unsigned type here: U96F32
        let one_minus_alpha: U64F64 = U64F64::saturating_from_num(1.0).saturating_sub(alpha);
        let current_price: U64F64 =
            alpha.saturating_mul(spot.min(U64F64::saturating_from_num(1.0)));
        let current_moving: U64F64 = one_minus_alpha.saturating_mul(U64F64::saturating_from_num(
            Self::get_moving_alpha_price(netuid),
        ));
        // Convert batch to signed I96F32 to avoid migration of SubnetMovingPrice for now``
        let new_moving: I96F32 =
            I96F32::saturating_from_num(current_price.saturating_add(current_moving));
        SubnetMovingPrice::<T>::insert(netuid, new_moving);

        Self::update_fast_moving_price_with_spot(netuid, spot, fast_alpha);
    }

    /// Advance the fast spot-price EMA ([`SubnetFastMovingPrice`]) one block:
    /// `fast += (spot - fast) × (1 - 2^(-1/H))` with `H` =
    /// [`crate::BASKET_FAST_EMA_HALF_LIFE_BLOCKS`] (`ln 2 / H` to fixed-point precision).
    /// The first update seeds it at spot. The spot fed here is unclamped: this series
    /// anchors `swap_basket` price bounds and must track the price a pool actually trades
    /// at, above parity included (the slow EMA's 1.0 clamp is an emission concern).
    #[cfg(test)]
    pub fn update_fast_moving_price(netuid: NetUid) {
        let spot: U64F64 = T::SwapInterface::current_alpha_price(netuid.into());
        Self::update_fast_moving_price_with_spot(netuid, spot, Self::fast_moving_price_weight());
    }

    fn update_fast_moving_price_with_spot(netuid: NetUid, spot: U64F64, alpha: U64F64) {
        let current = SubnetFastMovingPrice::<T>::get(netuid);
        let next = match current {
            None => spot,
            Some(fast) => {
                if spot >= fast {
                    fast.saturating_add(spot.saturating_sub(fast).saturating_mul(alpha))
                } else {
                    fast.saturating_sub(fast.saturating_sub(spot).saturating_mul(alpha))
                }
            }
        };
        if current != Some(next) {
            SubnetFastMovingPrice::<T>::insert(netuid, next);
        }
    }

    /// ln 2 / H: the per-block weight that halves the distance to spot every H blocks.
    pub(crate) fn fast_moving_price_weight() -> U64F64 {
        U64F64::saturating_from_num(core::f64::consts::LN_2).safe_div(U64F64::saturating_from_num(
            crate::BASKET_FAST_EMA_HALF_LIFE_BLOCKS.max(1),
        ))
    }

    /// Steps [`SubnetGammaPrice`]: down to spot at once, up toward it by
    /// [`SubnetFastMovingPrice`]'s weight of the gap, at most of itself. An unset price starts
    /// at spot.
    pub(crate) fn update_gamma_price_with_spot(netuid: NetUid, spot: U64F64, alpha: U64F64) {
        let current = SubnetGammaPrice::<T>::get(netuid);
        let next = if current == U64F64::from_num(0) {
            spot
        } else {
            let rise = spot.saturating_sub(current).min(current);
            current.saturating_add(rise.saturating_mul(alpha)).min(spot)
        };
        if next != current {
            SubnetGammaPrice::<T>::insert(netuid, next);
        }
    }

    /// Gets the Median Subnet Alpha Price
    pub fn get_median_subnet_alpha_price() -> U64F64 {
        let default_price = U64F64::saturating_from_num(1_u64);
        let zero_price = U64F64::saturating_from_num(0_u64);
        let two = U64F64::saturating_from_num(2_u64);

        let mut price_counts: BTreeMap<U64F64, usize> = BTreeMap::new();
        let mut total_prices: usize = 0;

        for (netuid, added) in NetworksAdded::<T>::iter() {
            if !added || netuid == NetUid::ROOT {
                continue;
            }

            let price = T::SwapInterface::current_alpha_price(netuid);
            if price <= zero_price {
                continue;
            }

            total_prices = total_prices.saturating_add(1);

            if let Some(count) = price_counts.get_mut(&price) {
                *count = count.saturating_add(1);
            } else {
                price_counts.insert(price, 1usize);
            }
        }

        if total_prices == 0 {
            return default_price;
        }

        let Some(last_index) = total_prices.checked_sub(1) else {
            return default_price;
        };
        let Some(lower_target) = last_index.checked_div(2) else {
            return default_price;
        };
        let Some(upper_target) = total_prices.checked_div(2) else {
            return default_price;
        };

        let mut cumulative: usize = 0;
        let mut lower_price: Option<U64F64> = None;
        let mut upper_price: Option<U64F64> = None;

        for (price, count) in price_counts.into_iter() {
            let next_cumulative = cumulative.saturating_add(count);

            if lower_price.is_none() && lower_target < next_cumulative {
                lower_price = Some(price);
            }

            if upper_price.is_none() && upper_target < next_cumulative {
                upper_price = Some(price);
            }

            if lower_price.is_some() && upper_price.is_some() {
                break;
            }

            cumulative = next_cumulative;
        }

        match (lower_price, upper_price) {
            (Some(_), Some(upper)) if lower_target == upper_target => upper,
            (Some(lower), Some(upper)) => lower.saturating_add(upper).safe_div(two),
            _ => default_price,
        }
    }

    /// Retrieves the TAO weight as a normalized value between 0 and 1.
    ///
    /// This function performs the following steps:
    /// 1. Fetches the TAO weight from storage using the TaoWeight storage item.
    /// 2. Converts the retrieved u64 value to a fixed-point number (U96F32).
    /// 3. Normalizes the weight by dividing it by the maximum possible u64 value.
    /// 4. Returns the normalized weight as an U96F32 fixed-point number.
    ///
    /// The normalization ensures that the returned value is always between 0 and 1,
    /// regardless of the actual stored weight value.
    ///
    /// # Returns
    /// * `U96F32`: The normalized TAO weight as a fixed-point number between 0 and 1.
    ///
    /// # Note
    /// This function uses saturating division to prevent potential overflow errors.
    pub fn get_tao_weight() -> U96F32 {
        normalize_tao_weight(TaoWeight::<T>::get())
    }
    pub fn get_ck_burn() -> U96F32 {
        let stored_weight = CKBurn::<T>::get();
        let weight_fixed = U96F32::saturating_from_num(stored_weight);
        weight_fixed.safe_div(U96F32::saturating_from_num(u64::MAX))
    }

    /// Sets the TAO weight in storage.
    ///
    /// This function performs the following steps:
    /// 1. Takes the provided weight value as a u64.
    /// 2. Updates the TaoWeight storage item with the new value.
    ///
    /// # Arguments
    /// * `weight`: The new TAO weight value to be set, as a u64.
    ///
    /// # Effects
    /// This function modifies the following storage item:
    /// * `TaoWeight`: Updates it with the new weight value.
    ///
    /// # Note
    /// The weight is stored as a raw u64 value. To get the normalized weight between 0 and 1,
    /// use the `get_tao_weight()` function.
    pub fn set_tao_weight(weight: u64) {
        // Update the TaoWeight storage with the new weight value
        TaoWeight::<T>::set(weight);
    }
    // Set the amount burned on non owned CK
    pub fn set_ck_burn(weight: u64) {
        // Update the ck burn value.
        CKBurn::<T>::set(weight);
    }

    /// Calculates the weighted combination of alpha and TAO stake for a single hotkey on a subnet.
    ///
    pub fn get_stake_weights_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> (I64F64, I64F64, I64F64) {
        // Retrieve the global tao weight.
        let tao_weight = I64F64::saturating_from_num(Self::get_tao_weight());
        log::debug!("tao_weight: {tao_weight:?}");

        // Step 1: Get stake of hotkey (neuron)
        let alpha_stake =
            I64F64::saturating_from_num(Self::get_inherited_for_hotkey_on_subnet(hotkey, netuid));
        log::debug!("alpha_stake: {alpha_stake:?}");

        // Step 2: Get the TAO stake for the hotkey
        let tao_stake = I64F64::saturating_from_num(Self::get_tao_inherited_for_hotkey_on_subnet(
            hotkey, netuid,
        ));
        log::debug!("tao_stake: {tao_stake:?}");

        // Step 3: Combine alpha and tao stakes
        let total_stake = alpha_stake.saturating_add(tao_stake.saturating_mul(tao_weight));
        log::debug!("total_stake: {total_stake:?}");

        (total_stake, alpha_stake, tao_stake)
    }

    /// Reporting-only stake weights that hide hotkeys after dissolution settlement pays them.
    pub fn get_reported_stake_weights_for_network(
        netuid: NetUid,
    ) -> (Vec<I64F64>, Vec<I64F64>, Vec<I64F64>) {
        let tao_weight = I64F64::saturating_from_num(Self::get_tao_weight());
        let n = Self::get_subnetwork_n(netuid);

        // Filter source balances before applying inheritance. Settlement pays one hotkey at a
        // time but leaves its physical alpha in storage until the following cleanup phase; using
        // the raw balance here would keep that paid alpha visible through an unpaid child.
        let alpha_stake = (0..n)
            .map(|uid| {
                Keys::<T>::try_get(netuid, uid)
                    .ok()
                    .filter(|hotkey| Self::is_hotkey_stake_reportable(netuid, hotkey))
                    .map(|hotkey| {
                        I64F64::saturating_from_num(
                            Self::get_reported_inherited_for_hotkey_on_subnet(&hotkey, netuid),
                        )
                    })
                    .unwrap_or_else(|| I64F64::from_num(0))
            })
            .collect::<Vec<_>>();
        let tao_stake = (0..n)
            .map(|uid| {
                Keys::<T>::try_get(netuid, uid)
                    .ok()
                    .filter(|hotkey| Self::is_hotkey_stake_reportable(netuid, hotkey))
                    .map(|hotkey| {
                        I64F64::saturating_from_num(Self::get_tao_inherited_for_hotkey_on_subnet(
                            &hotkey, netuid,
                        ))
                    })
                    .unwrap_or_else(|| I64F64::from_num(0))
            })
            .collect::<Vec<_>>();
        let total_stake = alpha_stake
            .iter()
            .zip(&tao_stake)
            .map(|(alpha, tao)| alpha.saturating_add(tao.saturating_mul(tao_weight)))
            .collect();

        (total_stake, alpha_stake, tao_stake)
    }

    /// Reporting-only hotkey stake, zeroed once dissolution settlement has paid the hotkey.
    pub fn get_reported_stake_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        if Self::is_hotkey_stake_reportable(netuid, hotkey) {
            Self::get_stake_for_hotkey_on_subnet(hotkey, netuid)
        } else {
            AlphaBalance::ZERO
        }
    }

    /// Reporting-only coldkey total that follows the dissolution payout cursor.
    pub fn get_reported_total_coldkey_alpha_on_subnet(
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        StakingHotkeys::<T>::get(coldkey)
            .into_iter()
            .filter(|hotkey| Self::is_hotkey_stake_reportable(netuid, hotkey))
            .map(|hotkey| {
                Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, coldkey, netuid)
            })
            .fold(AlphaBalance::ZERO, |total, stake| {
                total.saturating_add(stake)
            })
    }

    /// Calculates the weighted combination of alpha and TAO stake for hotkeys on a subnet,
    /// loading registered balances once and sharing delegation inputs between alpha and root stake.
    pub fn get_stake_weights_for_network(
        netuid: NetUid,
    ) -> (Vec<I64F64>, Vec<I64F64>, Vec<I64F64>) {
        let n = Self::get_subnetwork_n(netuid);
        let tao_weight = I64F64::saturating_from_num(Self::get_tao_weight());
        log::debug!("tao_weight: {tao_weight:?}");
        let hotkeys: Vec<Option<T::AccountId>> = (0..n)
            .map(|uid| Keys::<T>::try_get(netuid, uid).ok())
            .collect();
        let balances: BTreeMap<T::AccountId, (U96F32, U96F32)> = hotkeys
            .iter()
            .flatten()
            .map(|hotkey| {
                (
                    hotkey.clone(),
                    (
                        U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                            hotkey, netuid,
                        )),
                        U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                            hotkey,
                            NetUid::ROOT,
                        )),
                    ),
                )
            })
            .collect();
        let mut alpha_stake = Vec::with_capacity(n as usize);
        let mut tao_stake = Vec::with_capacity(n as usize);
        for maybe_hotkey in &hotkeys {
            let Some(hotkey) = maybe_hotkey else {
                alpha_stake.push(I64F64::saturating_from_num(0));
                tao_stake.push(I64F64::saturating_from_num(0));
                continue;
            };
            let (initial_alpha, initial_tao) = balances.get(hotkey).copied().unwrap_or_default();
            let mut alpha_to_children = U96F32::saturating_from_num(0);
            let mut tao_to_children = U96F32::saturating_from_num(0);
            for (proportion, _) in Self::get_children(hotkey, netuid) {
                let fraction = U96F32::saturating_from_num(proportion)
                    .safe_div(U96F32::saturating_from_num(u64::MAX));
                alpha_to_children =
                    alpha_to_children.saturating_add(initial_alpha.saturating_mul(fraction));
                tao_to_children =
                    tao_to_children.saturating_add(initial_tao.saturating_mul(fraction));
            }
            let mut alpha_from_parents = U96F32::saturating_from_num(0);
            let mut tao_from_parents = U96F32::saturating_from_num(0);
            for (proportion, parent) in Self::get_parents(hotkey, netuid) {
                let (parent_alpha, parent_tao) =
                    balances.get(&parent).copied().unwrap_or_else(|| {
                        (
                            U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                                &parent, netuid,
                            )),
                            U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                                &parent,
                                NetUid::ROOT,
                            )),
                        )
                    });
                let fraction = U96F32::saturating_from_num(proportion)
                    .safe_div(U96F32::saturating_from_num(u64::MAX));
                alpha_from_parents =
                    alpha_from_parents.saturating_add(parent_alpha.saturating_mul(fraction));
                tao_from_parents =
                    tao_from_parents.saturating_add(parent_tao.saturating_mul(fraction));
            }
            // Preserve the original per-asset truncation before combining stake.
            let alpha = if netuid.is_root() {
                initial_alpha
            } else {
                initial_alpha
                    .saturating_sub(alpha_to_children)
                    .saturating_add(alpha_from_parents)
            };
            let tao = initial_tao
                .saturating_sub(tao_to_children)
                .saturating_add(tao_from_parents);
            alpha_stake.push(I64F64::saturating_from_num(
                alpha.saturating_to_num::<u64>(),
            ));
            tao_stake.push(I64F64::saturating_from_num(tao.saturating_to_num::<u64>()));
        }
        let total_stake = alpha_stake
            .iter()
            .zip(&tao_stake)
            .map(|(alpha, tao)| alpha.saturating_add(tao.saturating_mul(tao_weight)))
            .collect();
        log::debug!("alpha_stake: {alpha_stake:?}");
        log::trace!("tao_stake: {tao_stake:?}");
        log::trace!("total_stake: {total_stake:?}");
        (total_stake, alpha_stake, tao_stake)
    }

    /// Calculates the total inherited stake (alpha) held by a hotkey on a network, considering child/parent relationships.
    ///
    /// This function performs the following steps:
    /// 1. Retrieves the initial alpha (stake) for the hotkey on the specified subnet.
    /// 2. Retrieves the list of children and parents for the hotkey on the subnet.
    /// 3. Calculates the alpha allocated to children:
    ///    a. For each child, computes the proportion of alpha to be allocated.
    ///    b. Accumulates the total alpha allocated to all children.
    /// 4. Calculates the alpha received from parents:
    ///    a. For each parent, retrieves the parent's stake on the subnet.
    ///    b. Computes the proportion of the parent's stake to be inherited.
    ///    c. Accumulates the total alpha inherited from all parents.
    /// 5. Computes the final inherited alpha by adjusting the initial alpha:
    ///    a. Subtracts the alpha allocated to children.
    ///    b. Adds the alpha inherited from parents.
    /// 6. Returns the final inherited alpha value.
    ///
    /// # Arguments
    /// * `hotkey`: AccountId of the hotkey whose total inherited stake is to be calculated.
    /// * `netuid`: Network unique identifier specifying the subnet context.
    ///
    /// # Returns
    /// * `u64`: The total inherited alpha for the hotkey on the subnet after considering the
    ///   stakes allocated to children and inherited from parents.
    ///
    /// # Note
    /// This function uses saturating arithmetic to prevent overflows.
    pub fn get_tao_inherited_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> TaoBalance {
        let initial_tao: U96F32 =
            U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(hotkey, NetUid::ROOT));

        // Initialize variables to track alpha allocated to children and inherited from parents.
        let mut tao_to_children: U96F32 = U96F32::saturating_from_num(0);
        let mut tao_from_parents: U96F32 = U96F32::saturating_from_num(0);

        // Step 2: Retrieve the lists of parents and children for the hotkey on the subnet.
        let parents: Vec<(u64, T::AccountId)> = Self::get_parents(hotkey, netuid);
        let children: Vec<(u64, T::AccountId)> = Self::get_children(hotkey, netuid);
        log::trace!("Parents for hotkey {hotkey:?} on subnet {netuid}: {parents:?}");
        log::trace!("Children for hotkey {hotkey:?} on subnet {netuid}: {children:?}");

        // Step 3: Calculate the total tao allocated to children.
        for (proportion, _) in children {
            // Convert the proportion to a normalized value between 0 and 1.
            let normalized_proportion: U96F32 = U96F32::saturating_from_num(proportion)
                .safe_div(U96F32::saturating_from_num(u64::MAX));
            log::trace!("Normalized proportion for child: {normalized_proportion:?}");

            // Calculate the amount of tao to be allocated to this child.
            let tao_proportion_to_child: U96F32 =
                U96F32::saturating_from_num(initial_tao).saturating_mul(normalized_proportion);
            log::trace!("Tao proportion to child: {tao_proportion_to_child:?}");

            // Add this child's allocation to the total tao allocated to children.
            tao_to_children = tao_to_children.saturating_add(tao_proportion_to_child);
        }
        log::trace!("Total tao allocated to children: {tao_to_children:?}");

        // Step 4: Calculate the total tao inherited from parents.
        for (proportion, parent) in parents {
            // Retrieve the parent's total stake on this subnet.
            let parent_tao = U96F32::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                &parent,
                NetUid::ROOT,
            ));
            log::trace!("Parent tao for parent {parent:?} on subnet {netuid}: {parent_tao:?}");

            // Convert the proportion to a normalized value between 0 and 1.
            let normalized_proportion = U96F32::saturating_from_num(proportion)
                .safe_div(U96F32::saturating_from_num(u64::MAX));
            log::trace!("Normalized proportion from parent: {normalized_proportion:?}");

            // Calculate the amount of tao to be inherited from this parent.
            let tao_proportion_from_parent: U96F32 =
                U96F32::saturating_from_num(parent_tao).saturating_mul(normalized_proportion);
            log::trace!("Tao proportion from parent: {tao_proportion_from_parent:?}");

            // Add this parent's contribution to the total tao inherited from parents.
            tao_from_parents = tao_from_parents.saturating_add(tao_proportion_from_parent);
        }
        log::trace!("Total tao inherited from parents: {tao_from_parents:?}");

        // Step 5: Calculate the final inherited tao for the hotkey.
        let finalized_tao: U96F32 = initial_tao
            .saturating_sub(tao_to_children) // Subtract tao allocated to children
            .saturating_add(tao_from_parents); // Add tao inherited from parents
        log::trace!("Finalized tao for hotkey {hotkey:?} on subnet {netuid}: {finalized_tao:?}");

        // Step 6: Return the final inherited tao value.
        finalized_tao.saturating_to_num::<u64>().into()
    }

    pub fn get_inherited_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        Self::get_inherited_for_hotkey_on_subnet_with(hotkey, netuid, |hotkey, netuid| {
            Self::get_stake_for_hotkey_on_subnet(hotkey, netuid)
        })
    }

    fn get_reported_inherited_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        Self::get_inherited_for_hotkey_on_subnet_with(hotkey, netuid, |hotkey, netuid| {
            Self::get_reported_stake_for_hotkey_on_subnet(hotkey, netuid)
        })
    }

    fn get_inherited_for_hotkey_on_subnet_with<F>(
        hotkey: &T::AccountId,
        netuid: NetUid,
        stake_for_hotkey: F,
    ) -> AlphaBalance
    where
        F: Fn(&T::AccountId, NetUid) -> AlphaBalance,
    {
        // Step 1: Retrieve the initial total stake (alpha) for the hotkey on the specified subnet.
        let initial_alpha = U96F32::saturating_from_num(stake_for_hotkey(hotkey, netuid));
        log::debug!("Initial alpha for hotkey {hotkey:?} on subnet {netuid}: {initial_alpha:?}");
        if netuid.is_root() {
            return initial_alpha.saturating_to_num::<u64>().into();
        }

        // Initialize variables to track alpha allocated to children and inherited from parents.
        let mut alpha_to_children: U96F32 = U96F32::saturating_from_num(0);
        let mut alpha_from_parents: U96F32 = U96F32::saturating_from_num(0);

        // Step 2: Retrieve the lists of parents and children for the hotkey on the subnet.
        let parents: Vec<(u64, T::AccountId)> = Self::get_parents(hotkey, netuid);
        let children: Vec<(u64, T::AccountId)> = Self::get_children(hotkey, netuid);
        log::debug!("Parents for hotkey {hotkey:?} on subnet {netuid}: {parents:?}");
        log::debug!("Children for hotkey {hotkey:?} on subnet {netuid}: {children:?}");

        // Step 3: Calculate the total alpha allocated to children.
        for (proportion, _) in children {
            // Convert the proportion to a normalized value between 0 and 1.
            let normalized_proportion: U96F32 = U96F32::saturating_from_num(proportion)
                .safe_div(U96F32::saturating_from_num(u64::MAX));
            log::trace!("Normalized proportion for child: {normalized_proportion:?}");

            // Calculate the amount of alpha to be allocated to this child.
            let alpha_proportion_to_child: U96F32 =
                U96F32::saturating_from_num(initial_alpha).saturating_mul(normalized_proportion);
            log::trace!("Alpha proportion to child: {alpha_proportion_to_child:?}");

            // Add this child's allocation to the total alpha allocated to children.
            alpha_to_children = alpha_to_children.saturating_add(alpha_proportion_to_child);
        }
        log::debug!("Total alpha allocated to children: {alpha_to_children:?}");

        // Step 4: Calculate the total alpha inherited from parents.
        for (proportion, parent) in parents {
            // Retrieve the parent's total stake on this subnet.
            let parent_alpha = U96F32::saturating_from_num(stake_for_hotkey(&parent, netuid));
            log::trace!("Parent alpha for parent {parent:?} on subnet {netuid}: {parent_alpha:?}");

            // Convert the proportion to a normalized value between 0 and 1.
            let normalized_proportion: U96F32 = U96F32::saturating_from_num(proportion)
                .safe_div(U96F32::saturating_from_num(u64::MAX));
            log::trace!("Normalized proportion from parent: {normalized_proportion:?}");

            // Calculate the amount of alpha to be inherited from this parent.
            let alpha_proportion_from_parent: U96F32 =
                U96F32::saturating_from_num(parent_alpha).saturating_mul(normalized_proportion);
            log::trace!("Alpha proportion from parent: {alpha_proportion_from_parent:?}");

            // Add this parent's contribution to the total alpha inherited from parents.
            alpha_from_parents = alpha_from_parents.saturating_add(alpha_proportion_from_parent);
        }
        log::debug!("Total alpha inherited from parents: {alpha_from_parents:?}");

        // Step 5: Calculate the final inherited alpha for the hotkey.
        let finalized_alpha: U96F32 = initial_alpha
            .saturating_sub(alpha_to_children) // Subtract alpha allocated to children
            .saturating_add(alpha_from_parents); // Add alpha inherited from parents
        log::trace!(
            "Finalized alpha for hotkey {hotkey:?} on subnet {netuid}: {finalized_alpha:?}"
        );

        // Step 6: Return the final inherited alpha value.
        finalized_alpha.saturating_to_num::<u64>().into()
    }

    /// Checks if a specific hotkey-coldkey pair has enough stake on a subnet to fulfill a given decrement.
    ///
    /// This function performs the following steps:
    /// 1. Retrieves the current stake for the hotkey-coldkey pair on the specified subnet.
    /// 2. Compares this stake with the requested decrement amount.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `coldkey`: The account ID of the coldkey.
    /// * `netuid`: The unique identifier of the subnet.
    /// * `decrement`: The amount of stake to be potentially decremented.
    ///
    /// # Returns
    /// * `bool`: True if the account has enough stake to fulfill the decrement, false otherwise.
    ///
    /// # Note
    /// This function only checks the stake for the specific hotkey-coldkey pair, not the total stake of the hotkey or coldkey individually.
    pub fn calculate_reduced_stake_on_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        decrement: AlphaBalance,
    ) -> Result<AlphaBalance, Error<T>> {
        // Retrieve the current stake for this hotkey-coldkey pair on the subnet
        let current_stake =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid);

        // Compare the current stake with the requested decrement
        // Return true if the current stake is greater than or equal to the decrement
        if current_stake >= decrement {
            Ok(current_stake.saturating_sub(decrement))
        } else {
            Err(Error::<T>::NotEnoughStakeToWithdraw)
        }
    }

    /// Retrieves the alpha (stake) value for a given hotkey and coldkey pair on a specific subnet.
    ///
    /// This function performs the following steps:
    /// 1. Takes the hotkey, coldkey, and subnet ID as input parameters.
    /// 2. Accesses the Alpha storage map to retrieve the stake value.
    /// 3. Returns the retrieved stake value as a u64.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey (neuron).
    /// * `coldkey`: The account ID of the coldkey (owner).
    /// * `netuid`: The unique identifier of the subnet.
    ///
    /// # Returns
    /// * `u64`: The alpha (stake) value for the specified hotkey-coldkey pair on the given subnet.
    ///
    /// # Note
    /// This function retrieves the stake specific to the hotkey-coldkey pair, not the total stake of the hotkey or coldkey individually.
    pub fn get_stake_for_hotkey_and_coldkey_on_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        let alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        alpha_share_pool.try_get_value(coldkey).unwrap_or(0).into()
    }

    /// Retrieves the total stake (alpha) for a given hotkey on a specific subnet.
    ///
    /// This function performs the following step:
    /// 1. Retrieves and returns the total alpha value associated with the hotkey on the specified subnet.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `netuid`: The unique identifier of the subnet.
    ///
    /// # Returns
    /// * `u64`: The total alpha value for the hotkey on the specified subnet.
    ///
    /// # Note
    /// This function returns the cumulative stake across all coldkeys associated with this hotkey on the subnet.
    pub fn get_stake_for_hotkey_on_subnet(hotkey: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        // Retrieve and return the total alpha this hotkey owns on this subnet.
        // This value represents the sum of stakes from all coldkeys associated with this hotkey.
        TotalHotkeyAlpha::<T>::get(hotkey, netuid)
    }

    /// Increase hotkey stake on a subnet.
    ///
    /// The function updates share totals given current prices.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `netuid`: The unique identifier of the subnet.
    /// * `amount`: The amount of alpha to be added.
    ///
    pub fn increase_stake_for_hotkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) {
        let mut alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        alpha_share_pool.update_value_for_all(amount.to_u64() as i64);
    }

    /// Decrease hotkey stake on a subnet.
    ///
    /// The function updates share totals given current prices.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `netuid`: The unique identifier of the subnet.
    /// * `amount`: The amount of alpha to be added.
    ///
    pub fn decrease_stake_for_hotkey_on_subnet(hotkey: &T::AccountId, netuid: NetUid, amount: u64) {
        let mut alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        alpha_share_pool.update_value_for_all((amount as i64).neg());
    }

    /// True when the hotkey's share pool on `netuid` has a non-zero denominator, i.e. at
    /// least one coldkey holds shares that a pool-wide credit would be distributed to.
    pub fn hotkey_share_pool_has_members(hotkey: &T::AccountId, netuid: NetUid) -> bool {
        Self::get_alpha_share_pool(hotkey.clone(), netuid).has_members()
    }

    /// Buys shares in the hotkey on a given subnet
    ///
    /// The function updates share totals given current prices.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `coldkey`: The account ID of the coldkey (owner).
    /// * `netuid`: The unique identifier of the subnet.
    /// * `amount`: The amount of alpha to be added.
    ///
    pub fn increase_stake_for_hotkey_and_coldkey_on_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) {
        if !amount.is_zero() {
            let mut staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
            if !staking_hotkeys.contains(hotkey) {
                staking_hotkeys.push(hotkey.clone());
                StakingHotkeys::<T>::insert(coldkey, staking_hotkeys.clone());
            }
            // Once a voluntary stake establishes the association, the staking
            // list also discovers any root-swap credit for this fund.
            HotkeySwapBasketCredits::<T>::remove(coldkey, hotkey);
        }

        let mut alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        // We expect to add a positive amount here.
        let amount = amount.to_u64() as i64;
        alpha_share_pool.update_value_for_one(coldkey, amount);
    }

    /// Credit a Null owner reward using an existing sole-owner pool when possible.
    /// Shared pools, first deposits and missing staking associations retain the
    /// general deposit path. Yuma accounting is unchanged.
    pub(crate) fn credit_epoch_owner_emission(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) {
        if amount.is_zero() {
            return;
        }
        if Self::get_epoch_consensus(netuid) == EpochConsensus::Null
            && (!T::LegacyAlphaCompatibility::get()
                || (!TotalHotkeyShares::<T>::contains_key(hotkey, netuid)
                    && !Alpha::<T>::contains_key((hotkey, coldkey, netuid))))
            && StakingHotkeys::<T>::get(coldkey).contains(hotkey)
        {
            let mut pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
            if pool.try_credit_sole_member(coldkey, amount.to_u64()) {
                return;
            }
        }
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, amount);
    }

    pub fn try_increase_stake_for_hotkey_and_coldkey_on_subnet(
        hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) -> bool {
        let mut alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        let amount = amount.to_u64() as i64;
        alpha_share_pool.sim_update_value_for_one(amount)
    }

    /// Sell shares in the hotkey on a given subnet
    ///
    /// The function updates share totals given current prices.
    ///
    /// # Arguments
    /// * `hotkey`: The account ID of the hotkey.
    /// * `coldkey`: The account ID of the coldkey (owner).
    /// * `netuid`: The unique identifier of the subnet.
    /// * `amount`: The amount of alpha to be removed.
    ///
    /// # Returns
    /// The alpha actually removed from the hotkey's pool, measured as the real change in the
    /// pool's shared value. This is zero when the coldkey's quoted position cannot cover
    /// `amount`, and can be below `amount` if the pool holds less than the quote implied.
    /// Callers that credit or settle a destination must use this value, never `amount`,
    /// so that alpha is conserved.
    pub fn decrease_stake_for_hotkey_and_coldkey_on_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) -> AlphaBalance {
        let mut alpha_share_pool = Self::get_alpha_share_pool(hotkey.clone(), netuid);
        let amount = amount.to_u64();

        // We expect a negative value here
        let Ok(value) = alpha_share_pool.try_get_value(coldkey) else {
            return AlphaBalance::ZERO;
        };
        if value < amount {
            return AlphaBalance::ZERO;
        }

        let pool_before = Self::get_stake_for_hotkey_on_subnet(hotkey, netuid);
        alpha_share_pool.update_value_for_one(coldkey, (amount as i64).neg());
        let pool_after = Self::get_stake_for_hotkey_on_subnet(hotkey, netuid);

        pool_before.saturating_sub(pool_after)
    }

    /// Take an entire position for a hotkey rename. A quoted balance is floored;
    /// withdrawing just that integer can leave fractional shares behind, resurrect
    /// the old entry on a later dividend, and turn a rename into unchecked growth.
    /// Burn the complete share, carrying exactly the debited integer value to the
    /// new pool. Sub-rao residue stays with the old pool's remaining holders.
    pub(crate) fn take_stake_position_for_hotkey_swap(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        let amount = Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid);
        let mut ops = HotkeyAlphaSharePoolDataOperations::<T>::new(hotkey.clone(), netuid);
        let share = ops.get_share(coldkey);
        let denominator = ops.get_denominator();
        ops.set_shared_value(ops.get_shared_value().saturating_sub(amount.to_u64()));
        ops.set_share(coldkey, SafeFloat::zero());
        ops.set_denominator(denominator.sub(&share).unwrap_or_default());
        amount
    }

    /// Keep the index until all AlphaV2 keys have been removed across every subnet.
    /// Even a zero-valued share can grow with pool-wide dividends, which do not recreate
    /// the index. Exact-zero rows are removed by storage GC.
    /// Each prefix probe visits at most one key; no relationship-wide scan is needed.
    pub(crate) fn auto_stake_coldkeys_for_hotkey(
        hotkey: &T::AccountId,
    ) -> sp_std::collections::btree_set::BTreeSet<T::AccountId> {
        AutoStakeDestinationColdkeys::<T>::iter_prefix_values(hotkey)
            .flatten()
            .collect()
    }

    pub(crate) fn staking_hotkey_must_remain_with<F>(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        has_auto_stake: F,
    ) -> bool
    where
        F: FnOnce() -> bool,
    {
        (T::LegacyAlphaCompatibility::get() && Alpha::<T>::contains_prefix((hotkey, coldkey)))
            || AlphaV2::<T>::contains_prefix((hotkey, coldkey))
            || BasketClaimed::<T>::get(hotkey, coldkey) != 0
            || DeferredBasketDebts::<T>::contains_key(hotkey, coldkey)
            || DeferredBasketCashClaimed::<T>::get(hotkey, coldkey) != 0
            || has_auto_stake()
            // An open long of the coldkey took its collateral from the stake on this
            // hotkey and returns it there.
            || T::Lending::uses_staking_hotkey(coldkey, hotkey)
    }

    pub(crate) fn staking_hotkey_must_remain(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> bool {
        Self::staking_hotkey_must_remain_with(hotkey, coldkey, || {
            AutoStakeDestination::<T>::iter_prefix(coldkey).any(|(_, target)| target == *hotkey)
        })
    }

    /// Remove a staking-hotkey association once the pair has no alpha keys left anywhere.
    ///
    /// A non-zero basket watermark also keeps the association alive, and so does an open
    /// long whose collateral came from the stake on the hotkey. In particular, an
    /// unstaked root claimant can have a negative watermark representing basket shares that
    /// still need to be claimed or moved during a coldkey swap.
    pub(crate) fn maybe_remove_staking_hotkey_with<F>(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        has_auto_stake: F,
    ) where
        F: FnOnce() -> bool,
    {
        if Self::staking_hotkey_must_remain_with(hotkey, coldkey, has_auto_stake) {
            return;
        }

        StakingHotkeys::<T>::mutate_exists(coldkey, |maybe_hotkeys| {
            if let Some(hotkeys) = maybe_hotkeys {
                hotkeys.retain(|staking_hotkey| staking_hotkey != hotkey);
                if hotkeys.is_empty() {
                    *maybe_hotkeys = None;
                }
            }
        });
    }

    pub(crate) fn maybe_remove_staking_hotkey(hotkey: &T::AccountId, coldkey: &T::AccountId) {
        Self::maybe_remove_staking_hotkey_with(hotkey, coldkey, || {
            AutoStakeDestination::<T>::iter_prefix(coldkey).any(|(_, target)| target == *hotkey)
        });
    }

    /// Swaps TAO for the alpha token on the subnet.
    ///
    /// Updates TaoIn, AlphaIn, and AlphaOut
    pub fn swap_tao_for_alpha(
        netuid: NetUid,
        tao: TaoBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> Result<SwapResult<TaoBalance, AlphaBalance>, DispatchError> {
        Self::swap_tao_for_alpha_with_prepared(netuid, tao, price_limit, drop_fees, None)
    }

    pub(crate) fn swap_tao_for_alpha_with_prepared(
        netuid: NetUid,
        tao: TaoBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        prepared_swap: Option<PreparedSwap<TaoBalance, AlphaBalance>>,
    ) -> Result<SwapResult<TaoBalance, AlphaBalance>, DispatchError> {
        #[cfg(test)]
        crate::tests::mock::inc_basket_swap_ops();
        let swap_result = if let Some(prepared) = prepared_swap
            && {
                let order = GetAlphaForTao::<T>::with_amount(tao);
                T::SwapInterface::can_reuse_prepared_swap(
                    &prepared,
                    netuid.into(),
                    &order,
                    price_limit.into(),
                    drop_fees,
                )
            } {
            #[cfg(test)]
            crate::tests::mock::inc_amm_swap_reused();
            T::SwapInterface::commit_prepared_swap(&prepared);
            prepared.result
        } else {
            // Step 1: Get the mechanism type for the subnet (0 for Stable, 1 for Dynamic)
            let mechanism_id: u16 = SubnetMechanism::<T>::get(netuid);
            if mechanism_id == 1 {
                let order = GetAlphaForTao::<T>::with_amount(tao);
                #[cfg(test)]
                crate::tests::mock::inc_amm_swap_executed();
                T::SwapInterface::swap(netuid.into(), order, price_limit.into(), drop_fees, false)?
            } else {
                // Step 3.b.1: Stable mechanism, just return the value 1:1
                SwapResult {
                    amount_paid_in: tao,
                    amount_paid_out: tao.to_u64().into(),
                    fee_paid: TaoBalance::ZERO,
                    fee_to_block_author: TaoBalance::ZERO,
                }
            }
        };

        let alpha_decrease = swap_result.paid_out_reserve_delta_i64().unsigned_abs();

        // Decrease Alpha reserves.
        Self::decrease_provided_alpha_reserve(netuid.into(), alpha_decrease.into());

        // Increase Alpha outstanding.
        SubnetAlphaOut::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(swap_result.amount_paid_out.into());
        });

        // Increase the protocol TAO reserve and the network-wide total by the same amount:
        // only the TAO that entered the reserve is stake. The swap fee leaves the subnet
        // account for the block author and must not be counted (issue #3156).
        let reserve_delta: TaoBalance = swap_result
            .paid_in_reserve_delta_i64()
            .unsigned_abs()
            .into();
        SubnetTAO::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(reserve_delta);
        });
        TotalStake::<T>::mutate(|total| *total = total.saturating_add(reserve_delta));

        // Increase total subnet TAO volume.
        SubnetVolume::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(tao.to_u64() as u128);
        });

        Ok(swap_result)
    }

    /// Swaps a subnet's Alpha token for TAO.
    ///
    /// Updates TaoIn, AlphaIn, and AlphaOut
    pub fn swap_alpha_for_tao(
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> Result<SwapResult<AlphaBalance, TaoBalance>, DispatchError> {
        Self::swap_alpha_for_tao_with_prepared(netuid, alpha, price_limit, drop_fees, None)
    }

    pub(crate) fn swap_alpha_for_tao_with_prepared(
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        prepared_swap: Option<PreparedSwap<AlphaBalance, TaoBalance>>,
    ) -> Result<SwapResult<AlphaBalance, TaoBalance>, DispatchError> {
        #[cfg(test)]
        crate::tests::mock::inc_basket_swap_ops();
        let swap_result = if let Some(prepared) = prepared_swap
            && {
                let order = GetTaoForAlpha::<T>::with_amount(alpha);
                T::SwapInterface::can_reuse_prepared_swap(
                    &prepared,
                    netuid.into(),
                    &order,
                    price_limit.into(),
                    drop_fees,
                )
            } {
            #[cfg(test)]
            crate::tests::mock::inc_amm_swap_reused();
            T::SwapInterface::commit_prepared_swap(&prepared);
            prepared.result
        } else {
            // Step 1: Get the mechanism type for the subnet (0 for Stable, 1 for Dynamic)
            let mechanism_id: u16 = SubnetMechanism::<T>::get(netuid);
            // Step 2: Swap alpha and attain tao
            if mechanism_id == 1 {
                let order = GetTaoForAlpha::<T>::with_amount(alpha);
                #[cfg(test)]
                crate::tests::mock::inc_amm_swap_executed();
                T::SwapInterface::swap(netuid.into(), order, price_limit.into(), drop_fees, false)?
            } else {
                // Step 3.b.1: Stable mechanism, just return the value 1:1
                SwapResult {
                    amount_paid_in: alpha,
                    amount_paid_out: alpha.to_u64().into(),
                    fee_paid: AlphaBalance::ZERO,
                    fee_to_block_author: AlphaBalance::ZERO,
                }
            }
        };

        // Increase only the protocol Alpha reserve
        let alpha_delta = swap_result.paid_in_reserve_delta_i64().unsigned_abs();
        SubnetAlphaIn::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(alpha_delta.into());
        });

        // Decrease Alpha outstanding.
        SubnetAlphaOut::<T>::mutate(netuid, |total| {
            *total = total.saturating_sub(alpha_delta.into());
        });

        // Decrease tao reserves.
        let tao_delta = swap_result.paid_out_reserve_delta_i64().unsigned_abs();
        Self::decrease_provided_tao_reserve(netuid.into(), tao_delta.into());

        // Reduce total TAO reserves.
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(swap_result.amount_paid_out));

        // Increase total subnet TAO volume.
        SubnetVolume::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(swap_result.amount_paid_out.to_u64() as u128)
        });

        // Return the tao received.
        Ok(swap_result)
    }

    /// Ensure root stake for `(coldkey, hotkey)` has aged past `RootStakeUnlockInterval`.
    /// No-op when the interval is `0` (hold disabled).
    pub fn ensure_root_stake_unlocked(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> Result<(), Error<T>> {
        let interval = RootStakeUnlockInterval::<T>::get();
        // A vault of the hub of the rails stakes on root with every purchase: a hold would
        // keep its holders from redeeming for as long as others buy.
        if interval > 0 && !is_hub_account(coldkey) {
            let last = LastColdkeyHotkeyStakeBlock::<T>::get(coldkey, hotkey).unwrap_or(0);
            let now = Self::get_current_block_as_u64();
            ensure!(
                now.saturating_sub(last) >= interval,
                Error::<T>::RootStakeLocked
            );
        }
        Ok(())
    }

    /// Record that root stake for `(coldkey, hotkey)` changed at the current block.
    pub fn touch_root_stake_age(coldkey: &T::AccountId, hotkey: &T::AccountId) {
        LastColdkeyHotkeyStakeBlock::<T>::insert(coldkey, hotkey, Self::get_current_block_as_u64());
    }

    /// Move root stake age from one (coldkey, hotkey) pair to another, preserving age.
    /// If the destination already has a stamp, keep the newer of the two so the hold
    /// is never shortened by a migration.
    pub fn migrate_root_stake_age(
        from_coldkey: &T::AccountId,
        from_hotkey: &T::AccountId,
        to_coldkey: &T::AccountId,
        to_hotkey: &T::AccountId,
    ) {
        let Some(from_last) = LastColdkeyHotkeyStakeBlock::<T>::take(from_coldkey, from_hotkey)
        else {
            return;
        };
        let to_last = LastColdkeyHotkeyStakeBlock::<T>::get(to_coldkey, to_hotkey).unwrap_or(0);
        LastColdkeyHotkeyStakeBlock::<T>::insert(to_coldkey, to_hotkey, from_last.max(to_last));
    }

    /// Settle the AMM's block-author fee taken in alpha: swap it fee-free for TAO and pay
    /// the block author, or burn the alpha when no author is known. Returns the TAO that left
    /// the pool (zero on the burn path). Single source of truth for every alpha-selling path.
    pub(crate) fn settle_alpha_fee_to_author(
        netuid: NetUid,
        fee: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        if fee.is_zero() {
            return Ok(TaoBalance::ZERO);
        }
        match T::AuthorshipProvider::author() {
            Some(block_author) => {
                let fee_swap = Self::swap_alpha_for_tao(
                    netuid,
                    fee,
                    T::SwapInterface::min_price::<TaoBalance>(),
                    true,
                )?;
                Self::burn_subnet_alpha(netuid, fee.saturating_sub(fee_swap.amount_paid_in));
                if !fee_swap.amount_paid_out.is_zero() {
                    Self::transfer_tao_from_subnet(
                        netuid,
                        &block_author,
                        fee_swap.amount_paid_out.into(),
                    )?;
                    if !netuid.is_root() {
                        Self::flow_out(netuid, fee_swap.amount_paid_out);
                    }
                }
                Ok(fee_swap.amount_paid_out)
            }
            None => {
                Self::burn_subnet_alpha(netuid, fee);
                Ok(TaoBalance::ZERO)
            }
        }
    }

    /// Settle the AMM's block-author fee taken in TAO, which is already sitting on the
    /// subnet's pot: pay the block author, or destroy it under [`crate::TaoRemovalMode`]
    /// when no author is known. Single source of truth for every TAO-buying path.
    pub(crate) fn settle_tao_fee_to_author(netuid: NetUid, fee: TaoBalance) -> DispatchResult {
        match T::AuthorshipProvider::author() {
            Some(block_author) => Self::transfer_tao_from_subnet(netuid, &block_author, fee.into()),
            None => {
                if let Some(subnet_account) = Self::get_subnet_account_id(netuid) {
                    let _ = Self::recycle_or_burn_tao(&subnet_account, fee.into());
                }
                Ok(())
            }
        }
    }

    /// Unstakes alpha from a subnet for a given hotkey and coldkey pair.
    ///
    /// We update the pools associated with a subnet as well as update hotkey alpha shares.
    /// Credits the unstaked TAO to the beneficiary account.
    ///
    /// When `enforce_root_hold` is true and `netuid` is root, rejects if the position is
    /// still inside `RootStakeUnlockInterval`. Protocol-internal callers (dust cleanup,
    /// fee withdrawal) pass `false`.
    pub fn unstake_from_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        beneficiary: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        enforce_root_hold: bool,
    ) -> Result<TaoBalance, DispatchError> {
        Self::unstake_from_subnet_with_prepared(
            hotkey,
            coldkey,
            beneficiary,
            netuid,
            alpha,
            price_limit,
            drop_fees,
            enforce_root_hold,
            None,
        )
    }

    pub(crate) fn unstake_from_subnet_with_prepared(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        beneficiary: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        enforce_root_hold: bool,
        prepared_swap: Option<PreparedSwap<AlphaBalance, TaoBalance>>,
    ) -> Result<TaoBalance, DispatchError> {
        Self::unstake_from_subnet_with_flush_work_and_prepared(
            hotkey,
            coldkey,
            beneficiary,
            netuid,
            alpha,
            price_limit,
            drop_fees,
            enforce_root_hold,
            prepared_swap,
        )
        .map(|(tao, _)| tao)
    }

    /// Internal withdrawal result includes basket work so bounded callers can return
    /// unused flush weight after reserving the same allowance as normal extrinsics.
    pub(crate) fn unstake_from_subnet_with_flush_work(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        beneficiary: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        enforce_root_hold: bool,
    ) -> Result<(TaoBalance, crate::staking::basket_flush::BasketFlushWork), DispatchError> {
        Self::unstake_from_subnet_with_flush_work_and_prepared(
            hotkey,
            coldkey,
            beneficiary,
            netuid,
            alpha,
            price_limit,
            drop_fees,
            enforce_root_hold,
            None,
        )
    }

    pub(crate) fn unstake_from_subnet_with_flush_work_and_prepared(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        beneficiary: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        enforce_root_hold: bool,
        prepared_swap: Option<PreparedSwap<AlphaBalance, TaoBalance>>,
    ) -> Result<(TaoBalance, crate::staking::basket_flush::BasketFlushWork), DispatchError> {
        let mut flush_work = crate::staking::basket_flush::BasketFlushWork::default();
        // Root stake is the claimant base for queued basket deposits: flush the hotkey's
        // pending dividend credits before the stake leaves, so a staker doesn't forfeit
        // flushable dividends earned while they were staked. (Sub-threshold credits
        // deliberately stay queued and accrue to whoever is staked when they flush.)
        if netuid.is_root() {
            if enforce_root_hold {
                Self::ensure_root_stake_unlocked(coldkey, hotkey)?;
            }
            let completed;
            (flush_work, _, completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
            ensure!(completed, Error::<T>::BasketDepositPending);
        }

        // Refuse to strip conviction-locked or collateral-bonded alpha even when
        // callers (e.g. alpha fee withdrawal) skip the remove-stake validators.
        // Reuse the validated pre-debit total for flow attribution.
        let (_, _, available) = Self::stake_availability(coldkey, netuid);
        ensure!(available >= alpha, Error::<T>::StakeUnavailable);
        Self::ensure_hotkey_covers_collateral(coldkey, hotkey, netuid, alpha)?;

        //  Decrease alpha on subnet. Only alpha that really left the position may be sold:
        //  a silent short debit would otherwise still be swapped for TAO in full.
        let alpha_removed =
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, alpha);
        ensure!(alpha_removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);

        // Swap the alpha for TAO. Never reuse across root's basket flush.
        let prepared_swap = prepared_swap.filter(|_| !netuid.is_root());
        let swap_result = Self::swap_alpha_for_tao_with_prepared(
            netuid,
            alpha,
            price_limit,
            drop_fees,
            prepared_swap,
        )?;

        // Refund the unused alpha (in case if limit price is hit)
        let refund = alpha.saturating_sub(
            swap_result
                .amount_paid_in
                .saturating_add(swap_result.fee_paid)
                .into(),
        );
        if !refund.is_zero() {
            Self::increase_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, refund);
        }

        // Transfer unstaked TAO from subnet account to the coldkey.
        Self::transfer_tao_from_subnet(netuid, beneficiary, swap_result.amount_paid_out.into())?;

        // Swap (in a fee-less way) the block builder alpha fee
        let fee_outflow: u64 =
            Self::settle_alpha_fee_to_author(netuid, swap_result.fee_to_block_author)?.into();

        // If this is a root-stake
        if netuid == NetUid::ROOT {
            // Adjust root claimed value for this hotkey and coldkey.
            Self::remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(hotkey, coldkey, alpha)?;

            // If the coldkey no longer holds any root stake, remove it from the
            // auto-claim staking-coldkey index so dead entries do not accumulate.
            if !Self::coldkey_has_root_stake(coldkey) {
                Self::maybe_remove_coldkey_index(coldkey);
            }
        }

        Self::maybe_remove_staking_hotkey(hotkey, coldkey);

        // Record TAO outflow
        if !netuid.is_root() {
            Self::flow_sell(netuid, swap_result.amount_paid_out);
        }
        Self::record_tao_outflow(
            netuid,
            swap_result
                .amount_paid_out
                .saturating_add(fee_outflow.into()),
        );

        // Cleanup locks if needed
        Self::cleanup_lock_if_zero(coldkey, netuid);

        if netuid.is_root() {
            Self::touch_root_stake_age(coldkey, hotkey);
        }

        // Deposit and log the unstaking event.
        Self::deposit_event(Event::StakeRemoved(
            coldkey.clone(),
            hotkey.clone(),
            swap_result.amount_paid_out.into(),
            swap_result.amount_paid_in.into(),
            netuid,
            swap_result.fee_paid.to_u64(),
        ));

        log::debug!(
            "StakeRemoved( coldkey: {:?}, hotkey:{:?}, tao: {:?}, alpha:{:?}, netuid: {:?}, fee {} )",
            coldkey.clone(),
            hotkey.clone(),
            swap_result.amount_paid_out,
            swap_result.amount_paid_in,
            netuid,
            swap_result.fee_paid
        );

        Ok((swap_result.amount_paid_out.into(), flush_work))
    }

    /// Stakes TAO into a subnet for a given hotkey and coldkey pair.
    ///
    /// We update the pools associated with a subnet as well as update hotkey alpha shares.
    pub(crate) fn stake_into_subnet(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        tao: TaoBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        Self::stake_into_subnet_with_prepared(
            hotkey,
            coldkey,
            netuid,
            tao,
            price_limit,
            drop_fees,
            None,
        )
    }

    pub(crate) fn stake_into_subnet_with_prepared(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        tao: TaoBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        prepared_swap: Option<PreparedSwap<TaoBalance, AlphaBalance>>,
    ) -> Result<AlphaBalance, DispatchError> {
        Self::stake_into_subnet_with_paid_and_prepared(
            hotkey,
            coldkey,
            netuid,
            tao,
            price_limit,
            drop_fees,
            prepared_swap,
        )
        .map(|(_, alpha)| alpha)
    }

    /// Inner helper for `stake_into_subnet` returning `(tao_paid_in, alpha_out)`, where
    /// `tao_paid_in` is the exact actual TAO swapped into the pool (matching `flow_buy`).
    pub(crate) fn stake_into_subnet_with_paid_and_prepared(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        tao: TaoBalance,
        price_limit: TaoBalance,
        drop_fees: bool,
        prepared_swap: Option<PreparedSwap<TaoBalance, AlphaBalance>>,
    ) -> Result<(TaoBalance, AlphaBalance), DispatchError> {
        // Root stake is the claimant base for queued basket deposits: flush the hotkey's
        // pending dividend credits before the new stake lands, so it can't capture
        // flushable dividends earned before it arrived.
        if netuid.is_root() {
            let (_, _, completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
            ensure!(completed, Error::<T>::BasketDepositPending);
        }

        // Transfer TAO from coldkey to the subnet account.
        // Actual transfered may be different within ED amount.
        let tao_staked = Self::transfer_tao_to_subnet(netuid, coldkey, tao)?;

        // Gate reuse strictly on `tao_staked == prepared.amount_in` (after ED clamping)
        // and never reuse across root's basket flush.
        let prepared_swap =
            prepared_swap.filter(|p| !netuid.is_root() && p.amount_in == tao_staked);

        // Swap the tao to alpha.
        let swap_result = Self::swap_tao_for_alpha_with_prepared(
            netuid,
            tao_staked,
            price_limit,
            drop_fees,
            prepared_swap,
        )?;

        ensure!(
            !swap_result.amount_paid_out.is_zero(),
            Error::<T>::AmountTooLow
        );

        ensure!(
            Self::try_increase_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey,
                netuid,
                swap_result.amount_paid_out.into(),
            ),
            Error::<T>::InsufficientLiquidity
        );

        // Increase the alpha on the hotkey account.
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            coldkey,
            netuid,
            swap_result.amount_paid_out.into(),
        );

        // Step 4: Update the list of hotkeys staking for this coldkey
        let mut staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
        if !staking_hotkeys.contains(hotkey) {
            staking_hotkeys.push(hotkey.clone());
            StakingHotkeys::<T>::insert(coldkey, staking_hotkeys.clone());
        }

        // TAO was transferred to the subnet account at the start of this fn;
        // `swap_tao_for_alpha` split it into reserve delta + fee_to_block_author.
        Self::settle_tao_fee_to_author(netuid, swap_result.fee_to_block_author)?;

        // Refund the TAO the AMM could not consume (e.g. when the user-supplied
        // price limit is hit before the full `tao_staked` is swapped). Without
        // this, the unswapped remainder is stranded on the subnet PalletId
        // account. Mirrors the alpha refund in `unstake_from_subnet`.
        let consumed_tao = swap_result
            .amount_paid_in
            .saturating_add(swap_result.fee_paid);
        let refund_tao = tao_staked.saturating_sub(consumed_tao);
        if !refund_tao.is_zero() {
            Self::transfer_tao_from_subnet(netuid, coldkey, refund_tao)?;
        }

        // Record TAO inflow
        Self::flow_buy(netuid, swap_result.amount_paid_in);
        Self::record_tao_inflow(netuid, swap_result.amount_paid_in.into());

        // Cleanup locks if needed
        Self::cleanup_lock_if_zero(coldkey, netuid);

        // If this is a root-stake
        if netuid == NetUid::ROOT {
            Self::touch_root_stake_age(coldkey, hotkey);
            // Adjust root claimed for this hotkey and coldkey.
            let alpha = swap_result.amount_paid_out.into();
            Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(hotkey, coldkey, alpha)?;
            Self::maybe_add_coldkey_index(coldkey);
        }

        // A suspended parent may qualify again: queue the metered re-check (one read).
        if ChildkeyThresholdSuspended::<T>::contains_key(hotkey) {
            ChildkeyThresholdChecks::<T>::insert(hotkey, ());
        }

        // Deposit and log the staking event.
        Self::deposit_event(Event::StakeAdded(
            coldkey.clone(),
            hotkey.clone(),
            tao_staked,
            swap_result.amount_paid_out.into(),
            netuid,
            swap_result.fee_paid.to_u64(),
        ));

        log::debug!(
            "StakeAdded( coldkey: {:?}, hotkey:{:?}, tao: {:?}, alpha:{:?}, netuid: {:?}, fee {} )",
            coldkey.clone(),
            hotkey.clone(),
            tao_staked,
            swap_result.amount_paid_out,
            netuid,
            swap_result.fee_paid,
        );

        Ok((
            swap_result.amount_paid_in.into(),
            swap_result.amount_paid_out.into(),
        ))
    }

    /// Transfers stake between coldkeys and/or hotkey within one subnet without running it
    /// through swap.
    ///
    /// Does not incur any swapping nor fees
    pub fn transfer_stake_within_subnet(
        origin_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        Self::transfer_stake_within_subnet_impl(
            origin_coldkey,
            origin_hotkey,
            destination_coldkey,
            destination_hotkey,
            netuid,
            alpha,
            StakeTransferPurpose::User,
        )
    }

    /// Protocol hand-over of a former subnet owner's position. The signed lease beneficiary
    /// consents to receiving its lock.
    pub(crate) fn transfer_former_owner_stake_within_subnet(
        origin_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        Self::transfer_stake_within_subnet_impl(
            origin_coldkey,
            origin_hotkey,
            destination_coldkey,
            destination_hotkey,
            netuid,
            alpha,
            StakeTransferPurpose::LeaseHandover,
        )
    }

    /// Pay an ended lease's contributor entitlement without the user transfer minimum.
    /// Lock preferences and the exact funded debit remain enforced.
    pub(crate) fn transfer_lease_dividend_within_subnet(
        origin_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        Self::transfer_stake_within_subnet_impl(
            origin_coldkey,
            origin_hotkey,
            destination_coldkey,
            destination_hotkey,
            netuid,
            alpha,
            StakeTransferPurpose::LeaseDividend,
        )
    }

    fn transfer_stake_within_subnet_impl(
        origin_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        purpose: StakeTransferPurpose,
    ) -> Result<TaoBalance, DispatchError> {
        ensure!(
            netuid.is_root() || Self::if_subnet_exist(netuid),
            Error::<T>::SubnetNotExists
        );
        // Root stake moves claimant base on both hotkeys: settle queued basket deposits
        // on each side first (see `stake_into_subnet` / `unstake_from_subnet`).
        if netuid.is_root() {
            let (_, _, origin_completed) = Self::flush_basket_deposits_for_hotkey(origin_hotkey);
            ensure!(origin_completed, Error::<T>::BasketDepositPending);
            if destination_hotkey != origin_hotkey {
                let (_, _, destination_completed) =
                    Self::flush_basket_deposits_for_hotkey(destination_hotkey);
                ensure!(destination_completed, Error::<T>::BasketDepositPending);
            }
        }

        // Transfer lock (may fail if destination coldkey has a conflicting lock).
        // The lock must follow the stake to the destination hotkey, otherwise a
        // hotkey-changing transfer would leave the recipient's lock and conviction
        // stranded on the origin hotkey.
        let _ = Self::transfer_lock_with_policy(
            origin_coldkey,
            destination_coldkey,
            destination_hotkey,
            netuid,
            alpha,
            None,
            matches!(purpose, StakeTransferPurpose::LeaseHandover),
        )?;

        // Decrease alpha on origin keys. The destination is credited only with what was
        // really debited; a transfer that cannot debit the full amount is refused so that
        // alpha is conserved across the two positions.
        let alpha_removed = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            origin_hotkey,
            origin_coldkey,
            netuid,
            alpha,
        );
        ensure!(alpha_removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);
        if netuid == NetUid::ROOT {
            Self::remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                origin_hotkey,
                origin_coldkey,
                alpha,
            )?;
        }

        // If the destination coldkey does not own the destination hotkey, make the
        // hotkey a delegate, matching the cross-subnet transfer path.
        if Self::get_owning_coldkey_for_hotkey(destination_hotkey) != *destination_coldkey {
            Self::maybe_become_delegate(destination_hotkey);
        }

        // Increase alpha on destination keys by exactly what the origin lost
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
            destination_hotkey,
            destination_coldkey,
            netuid,
            alpha_removed,
        );
        if netuid == NetUid::ROOT {
            Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                destination_hotkey,
                destination_coldkey,
                u64::from(alpha).into(),
            )?;
        }

        // Calculate TAO equivalent based on current price (it is accurate because
        // there's no slippage in this move)
        let current_price =
            <T as pallet::Config>::SwapInterface::current_alpha_price(netuid.into());
        let tao_equivalent: TaoBalance = current_price
            .saturating_mul(U64F64::saturating_from_num(alpha))
            .saturating_to_num::<u64>()
            .into();

        // Final lease dividends and residual handovers must preserve every positive unit.
        // Ordinary user transfers retain their minimum.
        ensure!(
            !matches!(purpose, StakeTransferPurpose::User)
                || tao_equivalent >= DefaultMinTransfer::<T>::get(),
            Error::<T>::AmountTooLow
        );

        Self::maybe_remove_staking_hotkey(origin_hotkey, origin_coldkey);

        if netuid.is_root() {
            Self::touch_root_stake_age(destination_coldkey, destination_hotkey);
        }

        // Deposit and log the unstaking event.
        Self::deposit_event(Event::StakeRemoved(
            origin_coldkey.clone(),
            origin_hotkey.clone(),
            tao_equivalent,
            alpha,
            netuid,
            0_u64, // 0 fee
        ));
        Self::deposit_event(Event::StakeAdded(
            destination_coldkey.clone(),
            destination_hotkey.clone(),
            tao_equivalent,
            alpha,
            netuid,
            0_u64, // 0 fee
        ));

        Ok(tao_equivalent)
    }

    /// Refuse to add `hotkey` to `coldkey`'s `StakingHotkeys` when the list is already at
    /// its cap ([`Self::max_staking_hotkeys`]). Staking to a hotkey already on the list is
    /// always allowed. Protocol credits (dividends, collateral capture) never call this:
    /// they only touch hotkeys the coldkey already stakes to.
    pub fn ensure_staking_hotkeys_can_grow(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> Result<(), Error<T>> {
        let staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
        ensure!(
            staking_hotkeys.contains(hotkey)
                || staking_hotkeys.len() < Self::max_staking_hotkeys(coldkey) as usize,
            Error::<T>::TooManyStakingHotkeys
        );
        Ok(())
    }

    /// The longest `StakingHotkeys` list that `coldkey` may come to hold:
    /// [`crate::MAX_STAKING_HOTKEYS`], or [`BASKET_MAX_STAKING_HOTKEYS`] for the account
    /// of a validator basket of the rails.
    ///
    /// The two vaults of the rails have no cap. The alpha vault stakes at the index hotkey
    /// of each subnet that has one; the TAO vault at the sTAO hotkey. Both addresses are
    /// public, and a runtime before the rails let anyone swap a coldkey into them: with
    /// its list, and with hotkeys it owns but does not stake at, which emission puts on
    /// the list later with no check. A cap could be full before the vault stakes at its
    /// own hotkey. No other account adds to either list
    /// (`account_rejects_staking_hotkey_growth`), so only the hub grows it.
    pub fn max_staking_hotkeys(coldkey: &T::AccountId) -> u32 {
        if is_basket_account(coldkey) {
            BASKET_MAX_STAKING_HOTKEYS
        } else if subtensor_runtime_common::rails::is_alpha_vault(coldkey)
            || subtensor_runtime_common::rails::is_tao_vault(coldkey)
        {
            u32::MAX
        } else {
            crate::MAX_STAKING_HOTKEYS
        }
    }

    /// Whether `coldkey` refuses a staking hotkey that another account would add to its
    /// list: it set the flag, or it is an account of the hub of the rails.
    ///
    /// An account of the hub has no key, so it cannot set a flag, and it must not need
    /// one: every unstake of a vault reads the stake at each hotkey of its list. If other
    /// accounts could add hotkeys, they could add work to each sale that no weight of the
    /// hub covers. A transfer of stake to a hotkey that the vault stakes at already adds
    /// none, and stays allowed. No coldkey is swapped into an account of the hub
    /// (`check_coldkey_swap_destination`).
    pub fn account_rejects_staking_hotkey_growth(coldkey: &T::AccountId) -> bool {
        is_hub_account(coldkey)
            || AccountFlags::<T>::get(coldkey) & crate::ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH
                != 0
    }

    /// Whether `account` stakes at no hotkey and owns none.
    pub fn is_unused_account(account: &T::AccountId) -> bool {
        StakingHotkeys::<T>::decode_len(account).unwrap_or(0) == 0
            && OwnedHotkeys::<T>::decode_len(account).unwrap_or(0) == 0
    }

    /// An all-subnets swap needs a second `StakingHotkeys` entry when `coldkey` has any
    /// non-moving lending use or any stake / auto-stake destination on a dissolving or
    /// unlisted subnet (which `get_all_subnet_netuids()` does not migrate).
    pub(crate) fn hotkey_swap_all_subnets_needs_split(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
    ) -> bool {
        T::Lending::has_non_moving_hotkey_use(coldkey, old_hotkey, None)
            || Self::alpha_iter_prefix((old_hotkey, coldkey)).any(|(other, shares)| {
                !shares.is_zero()
                    && (Self::lending_is_dissolving(other) || !NetworksAdded::<T>::get(other))
            })
            || AutoStakeDestination::<T>::iter_prefix(coldkey).any(|(other, target)| {
                target == *old_hotkey
                    && (Self::lending_is_dissolving(other) || !NetworksAdded::<T>::get(other))
            })
    }

    pub(crate) fn hotkey_swap_all_subnets_stake_can_follow(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        swapping_coldkey: &T::AccountId,
    ) -> bool {
        let hotkeys = StakingHotkeys::<T>::get(coldkey);
        if hotkeys.contains(new_hotkey)
            || (hotkeys.contains(old_hotkey)
                && !Self::hotkey_swap_all_subnets_needs_split(coldkey, old_hotkey))
        {
            return true;
        }
        if coldkey == swapping_coldkey {
            return hotkeys.len() < crate::MAX_STAKING_HOTKEYS as usize;
        }
        !Self::account_rejects_staking_hotkey_growth(coldkey)
            && hotkeys.len() < crate::MAX_THIRD_PARTY_STAKING_HOTKEYS as usize
    }

    /// A subnet rename needs a second list entry only if another position survives.
    pub(crate) fn hotkey_swap_needs_split(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> bool {
        Self::alpha_iter_prefix((old_hotkey, coldkey))
            .any(|(other, shares)| other != netuid && !shares.is_zero())
            || (!netuid.is_root() && BasketClaimed::<T>::get(old_hotkey, coldkey) != 0)
            || AutoStakeDestination::<T>::iter_prefix(coldkey)
                .any(|(other, target)| other != netuid && target == *old_hotkey)
            || T::Lending::has_non_moving_hotkey_use(coldkey, old_hotkey, Some(netuid))
    }

    pub(crate) fn hotkey_swap_stake_can_follow(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
        swapping_coldkey: &T::AccountId,
    ) -> bool {
        let hotkeys = StakingHotkeys::<T>::get(coldkey);
        if hotkeys.contains(new_hotkey)
            || (hotkeys.contains(old_hotkey)
                && !Self::hotkey_swap_needs_split(coldkey, old_hotkey, netuid))
        {
            return true;
        }
        if coldkey == swapping_coldkey {
            return hotkeys.len() < crate::MAX_STAKING_HOTKEYS as usize;
        }
        !Self::account_rejects_staking_hotkey_growth(coldkey)
            && hotkeys.len() < crate::MAX_THIRD_PARTY_STAKING_HOTKEYS as usize
    }

    /// Third-party deposits obey both the recipient's opt-out and the smaller cap.
    pub fn ensure_third_party_staking_hotkeys_can_grow(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> Result<(), Error<T>> {
        let hotkeys = StakingHotkeys::<T>::get(coldkey);
        if hotkeys.contains(hotkey) {
            return Ok(());
        }
        // An account that set the flag still takes stake at a hotkey that it owns. An
        // account of the hub takes none at a hotkey that is not in its list: the hub
        // stakes at its own hotkeys itself. A hotkey that came to such an account another
        // way, as by a swap of a coldkey before the hub's accounts were protected, must
        // not open the list again.
        ensure!(
            !Self::account_rejects_staking_hotkey_growth(coldkey)
                || (Self::coldkey_owns_hotkey(coldkey, hotkey) && !is_hub_account(coldkey)),
            Error::<T>::AccountRejectsStakingHotkeyGrowth
        );
        ensure!(
            hotkeys.len() < crate::MAX_THIRD_PARTY_STAKING_HOTKEYS as usize,
            Error::<T>::TooManyStakingHotkeys
        );
        Ok(())
    }

    pub(crate) fn unused_root_flow_weight(net: NetUid) -> Weight {
        if net.is_root() {
            crate::weights::flow_exit(T::DbWeight::get())
        } else {
            Weight::zero()
        }
    }

    /// Weight of walking a `StakingHotkeys` list of `entries` on an unstake-side call.
    pub(crate) fn staking_hotkeys_walk_weight(entries: u64) -> Weight {
        T::DbWeight::get().reads(
            entries
                .saturating_mul(crate::STAKING_HOTKEYS_WALK_READS_PER_ENTRY)
                .saturating_add(1),
        )
    }

    /// Pre-dispatch allowance for the `StakingHotkeys` walk every unstake-side call performs
    /// (lock and collateral availability): the longest list the cap admits. Refunded to
    /// [`Self::staking_hotkeys_walk_actual`] post-dispatch.
    pub fn staking_hotkeys_walk_bound() -> Weight {
        Self::staking_hotkeys_walk_weight(u64::from(crate::MAX_STAKING_HOTKEYS))
    }

    /// Post-dispatch weight of the `StakingHotkeys` walk for `coldkey`'s actual list.
    pub fn staking_hotkeys_walk_actual(coldkey: &T::AccountId) -> Weight {
        let entries = StakingHotkeys::<T>::decode_len(coldkey).unwrap_or(0) as u64;
        Self::staking_hotkeys_walk_weight(entries)
    }

    /// Walk allowance for a stake exit signed by `coldkey` that is dispatched immediately,
    /// against the current state, with nothing executing in between.
    ///
    /// Transaction weights must keep [`Self::staking_hotkeys_walk_bound`]: they are fixed
    /// before earlier extrinsics in the block can grow the list. A caller that reads the list
    /// and dispatches synchronously (an EVM precompile or a contract chain extension) can
    /// size the walk to the list as it stands. The call adds at most one hotkey to its
    /// signer's list (a move to a new hotkey), so the walk it performs and the
    /// [`Self::staking_hotkeys_walk_actual`] it reports never exceed the current length plus
    /// one. Never above the declared bound. The caller pays the length read.
    pub fn staking_hotkeys_walk_immediate_bound(coldkey: &T::AccountId) -> Weight {
        let entries =
            (StakingHotkeys::<T>::decode_len(coldkey).unwrap_or(0) as u64).saturating_add(1);
        Self::staking_hotkeys_walk_weight(entries).min(Self::staking_hotkeys_walk_bound())
    }

    /// How many [`Self::staking_hotkeys_walk_bound`] walks `call`'s declared weight
    /// includes; each reports the signer's [`Self::staking_hotkeys_walk_actual`]
    /// post-dispatch. Zero for calls that declare no walk.
    ///
    /// The EVM staking precompile and the contracts chain extension drop the unused part
    /// of every declared walk (see [`Self::staking_hotkeys_walk_unused`]). Keep this in
    /// sync with the weight declarations in `dispatches.rs`: a count above what a call
    /// declares would under-reserve the call's own benchmarked weight instead.
    pub fn declared_staking_hotkeys_walks(call: &Call<T>) -> u64 {
        match call {
            Call::remove_stake { .. }
            | Call::remove_stake_limit { .. }
            | Call::remove_stake_full_limit { .. }
            | Call::move_stake { .. }
            | Call::move_stake_limit { .. }
            | Call::transfer_stake { .. }
            | Call::transfer_stake_and_hotkey { .. }
            | Call::swap_stake { .. }
            | Call::swap_stake_limit { .. }
            | Call::add_collateral { .. }
            | Call::lock_stake { .. }
            | Call::add_stake_and_lock { .. } => 1,
            Call::unstake_all { .. } | Call::unstake_all_alpha { .. } => {
                Self::unstake_all_declared_walks()
            }
            _ => 0,
        }
    }

    /// Declared walk weight a stake exit signed by `coldkey`, dispatched immediately, can
    /// never use: `walks` times the gap between [`Self::staking_hotkeys_walk_bound`] and
    /// [`Self::staking_hotkeys_walk_immediate_bound`]. Zero for a list at the cap.
    pub fn staking_hotkeys_walk_unused(coldkey: &T::AccountId, walks: u64) -> Weight {
        Self::staking_hotkeys_walk_bound()
            .saturating_sub(Self::staking_hotkeys_walk_immediate_bound(coldkey))
            .saturating_mul(walks)
    }

    /// Attach `weight` as the actual weight of `result`, on success and on failure alike.
    /// A failed call is otherwise charged its full declared envelope (a plain
    /// `DispatchError` carries no post-dispatch info), which for the wide stake-exit
    /// declarations is many times the work a failing call did.
    pub fn with_actual_weight(
        result: DispatchResult,
        weight: Weight,
    ) -> DispatchResultWithPostInfo {
        let post_info: PostDispatchInfo = (Some(weight), Pays::Yes).into();
        match result {
            Ok(()) => Ok(post_info),
            Err(error) => Err(DispatchErrorWithPostInfo { post_info, error }),
        }
    }

    /// `error` as a failed dispatch charged `weight` instead of the declared envelope.
    pub fn fail_with_weight(
        error: impl Into<DispatchError>,
        weight: Weight,
    ) -> DispatchErrorWithPostInfo {
        DispatchErrorWithPostInfo {
            post_info: (Some(weight), Pays::Yes).into(),
            error: error.into(),
        }
    }

    pub fn get_alpha_share_pool(
        hotkey: <T as frame_system::Config>::AccountId,
        netuid: NetUid,
    ) -> SharePool<AlphaShareKey<T>, HotkeyAlphaSharePoolDataOperations<T>> {
        let ops = HotkeyAlphaSharePoolDataOperations::new(hotkey, netuid);
        SharePool::<AlphaShareKey<T>, HotkeyAlphaSharePoolDataOperations<T>>::new(ops)
    }

    /// True when a stored share row belongs to a pool epoch that has since been closed.
    /// Such rows are worth nothing and must be skipped by every path that would otherwise
    /// value the raw share directly (for example the dissolution settlement fallback).
    pub fn alpha_share_is_retired(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> bool {
        let pool_epoch = AlphaSharePoolEpoch::<T>::get(hotkey, netuid);
        // A pool that has never been closed has no stamped rows; skip the row read.
        pool_epoch != 0 && AlphaShareEpoch::<T>::get((hotkey, coldkey, netuid)) != pool_epoch
    }

    /// Validate add_stake user input
    pub fn validate_add_stake(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        stake_to_be_added: TaoBalance,
        max_amount: TaoBalance,
        allow_partial: bool,
    ) -> Result<(), Error<T>> {
        Self::validate_add_stake_with_prepared(
            coldkey,
            hotkey,
            netuid,
            stake_to_be_added,
            max_amount,
            allow_partial,
        )
        .map(|_| ())
    }

    pub(crate) fn validate_add_stake_with_prepared(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        mut stake_to_be_added: TaoBalance,
        max_amount: TaoBalance,
        allow_partial: bool,
    ) -> Result<Option<PreparedSwap<TaoBalance, AlphaBalance>>, Error<T>> {
        // Root stake changes during the multi-block basket seed break snapshotted
        // conversion (`Σ owed == BasketShares`); pause until the seed finishes.
        if netuid.is_root() {
            Self::ensure_beta_basket_seed_idle()?;
        }

        // Ensure that the subnet exists.
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);

        // Ensure that the subnet is enabled.
        Self::ensure_subtoken_enabled(netuid)?;

        // Get the minimum balance (and amount) that satisfies the transaction
        let min_stake = DefaultMinStake::<T>::get();
        let min_amount = {
            let order = GetAlphaForTao::<T>::with_amount(min_stake);
            let fee = T::SwapInterface::sim_swap(netuid.into(), order)
                .map(|res| res.fee_paid)
                .unwrap_or(T::SwapInterface::approx_fee_amount(
                    netuid.into(),
                    min_stake.into(),
                ));
            min_stake.saturating_add(fee.into())
        };

        // Ensure that the stake_to_be_added is at least the min_amount
        ensure!(stake_to_be_added >= min_amount, Error::<T>::AmountTooLow);

        // Ensure that if partial execution is not allowed, the amount will not cause
        // slippage over desired
        if !allow_partial {
            ensure!(stake_to_be_added <= max_amount, Error::<T>::SlippageTooHigh);
        } else {
            stake_to_be_added = max_amount.min(stake_to_be_added);
        }

        // Ensure the callers coldkey has enough stake to perform the transaction.
        ensure!(
            Self::can_remove_balance_from_coldkey_account(coldkey, stake_to_be_added.into()),
            Error::<T>::NotEnoughBalanceToStake
        );

        // Ensure that the hotkey account exists this is only possible through registration.
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        // Staking to a new hotkey appends it to the coldkey's `StakingHotkeys`; keep that
        // list within the bound every unstake-side call is weighted for.
        Self::ensure_staking_hotkeys_can_grow(coldkey, hotkey)?;

        let order = GetAlphaForTao::<T>::with_amount(stake_to_be_added);
        let (swap_result, prepared_swap) = if SubnetMechanism::<T>::get(netuid) == 1 {
            #[cfg(test)]
            crate::tests::mock::inc_amm_swap_executed();
            let prepared = T::SwapInterface::prepare_swap(
                netuid.into(),
                order,
                T::SwapInterface::max_price(),
                false,
            )
            .map_err(|_| Error::<T>::InsufficientLiquidity)?;
            let result = prepared.result.clone();
            (result, Some(prepared))
        } else {
            let result = T::SwapInterface::sim_swap(netuid.into(), order)
                .map_err(|_| Error::<T>::InsufficientLiquidity)?;
            (result, None)
        };

        // Check that actual withdrawn TAO amount is not lower than the minimum stake
        ensure!(
            swap_result.amount_paid_in >= min_stake,
            Error::<T>::AmountTooLow
        );

        ensure!(
            !swap_result.amount_paid_out.is_zero(),
            Error::<T>::InsufficientLiquidity
        );

        // Ensure hotkey pool is precise enough
        let try_stake_result = Self::try_increase_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            netuid,
            swap_result.amount_paid_out.into(),
        );
        ensure!(try_stake_result, Error::<T>::InsufficientLiquidity);

        Ok(prepared_swap)
    }

    /// Validate remove_stake user input
    ///
    pub fn validate_remove_stake(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha_unstaked: AlphaBalance,
        max_amount: AlphaBalance,
        allow_partial: bool,
    ) -> Result<(), Error<T>> {
        Self::validate_remove_stake_with_prepared(
            coldkey,
            hotkey,
            netuid,
            alpha_unstaked,
            max_amount,
            allow_partial,
        )
        .map(|_| ())
    }

    pub(crate) fn validate_remove_stake_with_prepared(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha_unstaked: AlphaBalance,
        max_amount: AlphaBalance,
        allow_partial: bool,
    ) -> Result<Option<PreparedSwap<AlphaBalance, TaoBalance>>, Error<T>> {
        if netuid.is_root() {
            Self::ensure_beta_basket_seed_idle()?;
        }

        // Ensure that the subnet exists.
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);

        // Ensure that the subnet is enabled.
        // Self::ensure_subtoken_enabled(netuid)?;

        // Do not allow zero unstake amount
        ensure!(!alpha_unstaked.is_zero(), Error::<T>::AmountTooLow);

        // Ensure that the stake amount to be removed is above the minimum in tao equivalent.
        // Bypass this check if the user unstakes full amount
        let remaining_alpha_stake =
            Self::calculate_reduced_stake_on_subnet(hotkey, coldkey, netuid, alpha_unstaked)?;
        let order = GetTaoForAlpha::<T>::with_amount(alpha_unstaked);
        let (res, prepared_swap) = if SubnetMechanism::<T>::get(netuid) == 1 {
            #[cfg(test)]
            crate::tests::mock::inc_amm_swap_executed();
            let prepared = T::SwapInterface::prepare_swap(
                netuid.into(),
                order,
                T::SwapInterface::min_price(),
                false,
            )
            .map_err(|_| Error::<T>::InsufficientLiquidity)?;
            let result = prepared.result.clone();
            (result, Some(prepared))
        } else {
            let result = T::SwapInterface::sim_swap(netuid.into(), order)
                .map_err(|_| Error::<T>::InsufficientLiquidity)?;
            (result, None)
        };
        if !remaining_alpha_stake.is_zero() {
            ensure!(
                res.amount_paid_out >= DefaultMinStake::<T>::get(),
                Error::<T>::AmountTooLow
            );
        }

        // Ensure that if partial execution is not allowed, the amount will not cause
        // slippage over desired
        if !allow_partial {
            ensure!(alpha_unstaked <= max_amount, Error::<T>::SlippageTooHigh);
        }

        // Ensure that the hotkey account exists this is only possible through registration.
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        // Ensure that unstaked amount is not greater than available to unstake (due to locks)
        Self::ensure_available_to_unstake(coldkey, netuid, alpha_unstaked)?;
        // Collateral is per-hotkey: free stake on a sibling hotkey must not cover
        // stripping the bonded position.
        Self::ensure_hotkey_covers_collateral(coldkey, hotkey, netuid, alpha_unstaked)?;

        // Root (netuid 0) hold window. Root stake is 1:1 TAO with no AMM slippage, so
        // without a hold a "just-in-time" staker could stake right before an epoch
        // boundary, capture a full tempo's root dividend pro-rata to instantaneous stake,
        // then unstake immediately — diluting committed stakers at near-zero cost. Require
        // the stake to have aged `RootStakeUnlockInterval` blocks since its last root
        // add/remove/claim before it can leave root. `0` (default) disables the hold.
        // Protocol-internal callers of `unstake_from_subnet` bypass via `enforce_root_hold`.
        if netuid.is_root() {
            Self::ensure_root_stake_unlocked(coldkey, hotkey)?;
        }

        Ok(prepared_swap)
    }

    /// Validate if unstake_all can be executed
    ///
    pub fn validate_unstake_all(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        only_alpha: bool,
    ) -> Result<(), Error<T>> {
        // `unstake_all` (not only_alpha) withdraws root stake too.
        if !only_alpha {
            Self::ensure_beta_basket_seed_idle()?;
        }

        // Get all netuids (filter out root)
        let subnets = Self::get_all_subnet_netuids();

        // Ensure that the hotkey account exists this is only possible through registration.
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        let mut unstaking_any = false;
        for netuid in subnets.iter() {
            if only_alpha && netuid.is_root() {
                continue;
            }

            // Get user's stake in this subnet
            let alpha = Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, *netuid);

            // Ensure that unstaked amount is not greater than available to unstake (due to locks)
            // for this subnet.
            Self::ensure_available_to_unstake(coldkey, *netuid, alpha)?;

            if Self::validate_remove_stake(coldkey, hotkey, *netuid, alpha, alpha, false).is_ok() {
                unstaking_any = true;
            }
        }

        // If no unstaking happens, return error
        ensure!(unstaking_any, Error::<T>::AmountTooLow);

        Ok(())
    }

    /// Validate stake transition user input
    /// That works for move_stake, transfer_stake, and swap_stake
    ///
    pub fn validate_stake_transition(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        alpha_amount: AlphaBalance,
        max_amount: AlphaBalance,
        maybe_allow_partial: Option<bool>,
        check_transfer_toggle: bool,
    ) -> Result<(), Error<T>> {
        Self::validate_stake_transition_with_prepared(
            origin_coldkey,
            destination_coldkey,
            origin_hotkey,
            destination_hotkey,
            origin_netuid,
            destination_netuid,
            alpha_amount,
            max_amount,
            maybe_allow_partial,
            check_transfer_toggle,
        )
        .map(|_| ())
    }

    pub(crate) fn validate_stake_transition_with_prepared(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        origin_hotkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        alpha_amount: AlphaBalance,
        max_amount: AlphaBalance,
        maybe_allow_partial: Option<bool>,
        check_transfer_toggle: bool,
    ) -> Result<Option<PreparedSwap<AlphaBalance, TaoBalance>>, Error<T>> {
        if origin_netuid.is_root() || destination_netuid.is_root() {
            Self::ensure_beta_basket_seed_idle()?;
        }

        // Protocol/pallet accounts (beta escrow, limit-orders custody, subnet pots, etc.)
        // must never receive unsolicited user stake transitions. An account of the hub of
        // the rails stakes for itself only: a gift would add positions that the hub does not
        // count, and that a swap of the hotkey could leave behind.
        ensure!(
            !Self::is_system_account(destination_coldkey),
            Error::<T>::CannotUseSystemAccount
        );

        // A V2 coldkey-swap announcement reserves the destination so third parties
        // cannot grow its staking associations / locks during the delay and force
        // `ColdkeySwapTooHeavy` or dest opt-out failures at execute. Same-coldkey
        // moves (and the destination acting on itself) are unaffected.
        if origin_coldkey != destination_coldkey {
            Self::ensure_account_not_reserved_as_coldkey_swap_destination(destination_coldkey)?;
        }

        // Ensure stake transition is actually happening
        if origin_coldkey == destination_coldkey && origin_hotkey == destination_hotkey {
            ensure!(origin_netuid != destination_netuid, Error::<T>::SameNetuid);
        }

        // Ensure that both subnets exist.
        ensure!(
            Self::if_subnet_exist(origin_netuid),
            Error::<T>::SubnetNotExists
        );
        if origin_netuid != destination_netuid {
            ensure!(
                Self::if_subnet_exist(destination_netuid),
                Error::<T>::SubnetNotExists
            );
        }

        ensure!(
            SubtokenEnabled::<T>::get(origin_netuid),
            Error::<T>::SubtokenDisabled
        );

        ensure!(
            SubtokenEnabled::<T>::get(destination_netuid),
            Error::<T>::SubtokenDisabled
        );

        // Ensure that the origin hotkey account exists
        ensure!(
            Self::hotkey_account_exists(origin_hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        // Ensure that the destination hotkey account exists
        ensure!(
            Self::hotkey_account_exists(destination_hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        // Ensure there is enough stake in the origin subnet.
        let origin_alpha = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
            origin_hotkey,
            origin_coldkey,
            origin_netuid,
        );
        ensure!(
            alpha_amount <= origin_alpha,
            Error::<T>::NotEnoughStakeToWithdraw
        );

        // If origin and destination netuid are different, do the swap-related checks
        let mut prepared_swap = None;
        if origin_netuid != destination_netuid {
            // Ensure that the stake amount to be removed is above the minimum in tao equivalent.
            // Transfers (check_transfer_toggle == true) have their own minimum, detached from
            // the staking minimum used by moves and swaps.
            let min_amount = if check_transfer_toggle {
                DefaultMinTransfer::<T>::get()
            } else {
                DefaultMinStake::<T>::get()
            };
            let order = GetTaoForAlpha::<T>::with_amount(alpha_amount);
            let tao_equivalent = if SubnetMechanism::<T>::get(origin_netuid) == 1 {
                #[cfg(test)]
                crate::tests::mock::inc_amm_swap_executed();
                let prepared = T::SwapInterface::prepare_swap(
                    origin_netuid.into(),
                    order,
                    T::SwapInterface::min_price(),
                    false,
                )
                .map_err(|_| Error::<T>::InsufficientLiquidity)?;
                let out = prepared.result.amount_paid_out;
                prepared_swap = Some(prepared);
                out
            } else {
                T::SwapInterface::sim_swap(origin_netuid.into(), order)
                    .map(|res| res.amount_paid_out)
                    .map_err(|_| Error::<T>::InsufficientLiquidity)?
            };
            ensure!(tao_equivalent > min_amount, Error::<T>::AmountTooLow);

            // Ensure that if partial execution is not allowed, the amount will not cause
            // slippage over desired
            if let Some(allow_partial) = maybe_allow_partial
                && !allow_partial
            {
                ensure!(alpha_amount <= max_amount, Error::<T>::SlippageTooHigh);
            }
        }

        if check_transfer_toggle {
            // Ensure transfer is toggled.
            ensure!(
                TransferToggle::<T>::get(origin_netuid),
                Error::<T>::TransferDisallowed
            );
            if origin_netuid != destination_netuid {
                ensure!(
                    TransferToggle::<T>::get(destination_netuid),
                    Error::<T>::TransferDisallowed
                );
            }
        }

        // A transfer to another coldkey appends `destination_hotkey` to that coldkey's
        // `StakingHotkeys` without its consent. Every stake exit of the destination walks
        // that list, and the coldkey-wide root claim refuses lists above its admission
        // budget, so third parties may only grow it up to a fixed bound. The coldkey's own
        // moves are bounded by the larger overall cap.
        if origin_coldkey != destination_coldkey {
            Self::ensure_third_party_staking_hotkeys_can_grow(
                destination_coldkey,
                destination_hotkey,
            )?;
        } else {
            Self::ensure_staking_hotkeys_can_grow(destination_coldkey, destination_hotkey)?;
        }

        // Enforce lock invariant: if the is cross-subnet move, the remaining amount must
        // cover the lock.
        if origin_netuid != destination_netuid {
            Self::ensure_available_to_unstake(origin_coldkey, origin_netuid, alpha_amount)?;
        } else if origin_coldkey != destination_coldkey {
            // Same-subnet, ownership-changing transfer. Conviction locks follow the
            // stake to the destination coldkey via `transfer_lock`, but miner
            // registration collateral has no transfer exit and does not follow — its
            // `MinerCollateral(netuid, hotkey, coldkey)` stays on the origin. Without
            // this check, a coldkey could liberate locked collateral by transferring the
            // staked alpha to a second coldkey. Require the origin coldkey to retain
            // enough alpha on the subnet to still cover its collateral.
            Self::ensure_transfer_respects_collateral(origin_coldkey, origin_netuid, alpha_amount)?;
        }
        // Always keep bonded alpha on the origin hotkey itself (same-subnet moves
        // to a sibling hotkey would otherwise leave a ghost metagraph bond).
        Self::ensure_hotkey_covers_collateral(
            origin_coldkey,
            origin_hotkey,
            origin_netuid,
            alpha_amount,
        )?;

        // Root hold: any user transition that removes stake from root must wait out
        // the interval (same as `remove_stake`). Without this, move/swap/transfer
        // off root bypasses the anti-JIT-snipe hold.
        if origin_netuid.is_root() {
            Self::ensure_root_stake_unlocked(origin_coldkey, origin_hotkey)?;
        }

        Ok(prepared_swap)
    }

    pub fn increase_provided_tao_reserve(netuid: NetUid, tao: TaoBalance) {
        if !tao.is_zero() {
            SubnetTAO::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(tao);
            });
        }
    }

    pub fn decrease_provided_tao_reserve(netuid: NetUid, tao: TaoBalance) {
        if !tao.is_zero() {
            SubnetTAO::<T>::mutate(netuid, |total| {
                *total = total.saturating_sub(tao);
            });
        }
    }

    pub fn increase_provided_alpha_reserve(netuid: NetUid, alpha: AlphaBalance) {
        if !alpha.is_zero() {
            SubnetAlphaIn::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(alpha);
            });
        }
    }

    pub fn decrease_provided_alpha_reserve(netuid: NetUid, alpha: AlphaBalance) {
        if !alpha.is_zero() {
            SubnetAlphaIn::<T>::mutate(netuid, |total| {
                *total = total.saturating_sub(alpha);
            });
        }
    }
}

///////////////////////////////////////////
// Alpha share pool chain data layer

#[derive(Debug)]
pub struct HotkeyAlphaSharePoolDataOperations<T: frame_system::Config> {
    netuid: NetUid,
    hotkey: <T as frame_system::Config>::AccountId,
    _marker: sp_std::marker::PhantomData<T>,
}

impl<T: Config> HotkeyAlphaSharePoolDataOperations<T> {
    pub(crate) fn new(hotkey: <T as frame_system::Config>::AccountId, netuid: NetUid) -> Self {
        HotkeyAlphaSharePoolDataOperations {
            netuid,
            hotkey,
            _marker: sp_std::marker::PhantomData,
        }
    }

    /// Raw stored AlphaV2 share for `key`. Does not apply the pool-epoch check.
    fn raw_share(&self, key: &AlphaShareKey<T>) -> Result<SafeFloat, ()> {
        if T::LegacyAlphaCompatibility::get()
            && let Ok(share) = Alpha::<T>::try_get((&self.hotkey, key, self.netuid))
        {
            return Ok(SafeFloat::from(share));
        }
        AlphaV2::<T>::try_get((&(self.hotkey), key, self.netuid))
    }

    /// True when the share row for `key` was written in the pool's current epoch. Rows from
    /// an earlier epoch belong to a pool that has since been closed and read as absent.
    fn share_is_current(&self, key: &AlphaShareKey<T>) -> bool {
        !Pallet::<T>::alpha_share_is_retired(&self.hotkey, key, self.netuid)
    }
}

// Alpha share key is coldkey because the HotkeyAlphaSharePoolDataOperations struct already has hotkey and netuid
type AlphaShareKey<T> = <T as frame_system::Config>::AccountId;

impl<T: Config> SharePoolDataOperations<AlphaShareKey<T>>
    for HotkeyAlphaSharePoolDataOperations<T>
{
    fn get_shared_value(&self) -> u64 {
        u64::from(TotalHotkeyAlpha::<T>::get(&self.hotkey, self.netuid))
    }

    fn get_share(&self, key: &AlphaShareKey<T>) -> SafeFloat {
        self.try_get_share(key)
            .unwrap_or_else(|_| SafeFloat::zero())
    }

    fn try_get_share(&self, key: &AlphaShareKey<T>) -> Result<SafeFloat, ()> {
        let share = self.raw_share(key)?;
        if share.is_zero() || self.share_is_current(key) {
            Ok(share)
        } else {
            // Left over from a closed pool: worth nothing and not a position.
            Err(())
        }
    }

    fn get_denominator(&self) -> SafeFloat {
        if T::LegacyAlphaCompatibility::get()
            && let Ok(denominator) = TotalHotkeyShares::<T>::try_get(&self.hotkey, self.netuid)
        {
            return SafeFloat::from(denominator);
        }
        TotalHotkeySharesV2::<T>::get(&(self.hotkey), self.netuid)
    }

    fn set_shared_value(&mut self, value: u64) {
        let previous = TotalHotkeyAlpha::<T>::get(&self.hotkey, self.netuid);
        let value = AlphaBalance::from(value);
        crate::migrations::migrate_total_alpha_staked::apply_live_delta::<T>(
            &self.hotkey,
            self.netuid,
            previous,
            value,
        );

        if !value.is_zero() {
            TotalHotkeyAlpha::<T>::insert(&(self.hotkey), self.netuid, value);
        } else {
            TotalHotkeyAlpha::<T>::remove(&(self.hotkey), self.netuid);
        }
    }

    fn set_share(&mut self, key: &AlphaShareKey<T>, share: SafeFloat) {
        if T::LegacyAlphaCompatibility::get() {
            Alpha::<T>::remove((&self.hotkey, key, self.netuid));
        }
        let pool_epoch = AlphaSharePoolEpoch::<T>::get(&self.hotkey, self.netuid);
        if !share.is_zero() {
            AlphaV2::<T>::insert((&self.hotkey, key, self.netuid), share);
            // Stamp the row with the pool's epoch so it stays readable until the pool is
            // next closed. Epoch 0 is the default: a never-closed pool has no stamped rows,
            // so nothing needs writing.
            if pool_epoch != 0
                && AlphaShareEpoch::<T>::get((&self.hotkey, key, self.netuid)) != pool_epoch
            {
                AlphaShareEpoch::<T>::insert((&self.hotkey, key, self.netuid), pool_epoch);
            }
        } else {
            AlphaV2::<T>::remove((&self.hotkey, key, self.netuid));
            if pool_epoch != 0 {
                AlphaShareEpoch::<T>::remove((&self.hotkey, key, self.netuid));
            }
        }
    }

    fn set_denominator(&mut self, update: SafeFloat) {
        let previous = self.get_denominator();
        if T::LegacyAlphaCompatibility::get() {
            TotalHotkeyShares::<T>::remove(&self.hotkey, self.netuid);
        }
        // Both denominator transitions start a new epoch, so every share row written
        // before the transition reads as absent. Closing retires the leftovers at once (a
        // dividend can give a closed pool value again before anyone re-opens it); opening
        // also retires rows left by pools that were drained before epochs existed. Rows
        // cannot be enumerated per pool, so they are retired lazily instead of deleted.
        if previous.is_zero() != update.is_zero() {
            AlphaSharePoolEpoch::<T>::mutate(&self.hotkey, self.netuid, |epoch| {
                *epoch = epoch.saturating_add(1);
            });
        }

        if !update.is_zero() {
            TotalHotkeySharesV2::<T>::insert(&self.hotkey, self.netuid, update);
        } else {
            TotalHotkeySharesV2::<T>::remove(&self.hotkey, self.netuid);
        }
    }
}
