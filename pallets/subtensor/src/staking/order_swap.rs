use super::*;
use frame_support::transactional;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::{Order, OrderSwapInterface, SwapHandler};

impl<T: Config> OrderSwapInterface<T::AccountId> for Pallet<T> {
    #[transactional]
    fn buy_alpha(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        tao_amount: TaoBalance,
        limit_price: TaoBalance,
        validate: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        Self::ensure_subtoken_enabled(netuid)?;
        if validate {
            ensure!(
                Self::hotkey_account_exists(hotkey),
                Error::<T>::HotKeyAccountNotExists
            );
            ensure!(
                tao_amount >= DefaultMinStake::<T>::get(),
                Error::<T>::AmountTooLow
            );
            ensure!(
                tao_amount <= Self::get_keep_alive_balance(coldkey),
                Error::<T>::NotEnoughBalanceToStake
            );
        }
        // `limit_price` is already in ×10⁹ scale (same as the `current_alpha_price` RPC
        // endpoint), which is also the scale the AMM uses for its price_limit argument.
        // Pass it directly without any scaling.  u64::MAX means "no ceiling".
        let amm_limit = limit_price;
        // Stable subnets (mechanism_id != 1) are always 1:1 and never stop early.
        let prepared_swap = if SubnetMechanism::<T>::get(netuid) == 1 {
            let sim_order = GetAlphaForTao::<T>::with_amount(tao_amount);
            #[cfg(test)]
            crate::tests::mock::inc_amm_swap_executed();
            let prepared =
                T::SwapInterface::prepare_swap(netuid.into(), sim_order, amm_limit, false)?;
            ensure!(
                prepared
                    .result
                    .amount_paid_in
                    .saturating_add(prepared.result.fee_paid)
                    >= tao_amount,
                Error::<T>::SlippageTooHigh
            );
            (!netuid.is_root()).then_some(prepared)
        } else {
            None
        };
        let alpha_out = Self::stake_into_subnet_with_prepared(
            hotkey,
            coldkey,
            netuid,
            tao_amount,
            amm_limit,
            false,
            prepared_swap,
        )?;
        Ok(alpha_out)
    }

    #[transactional]
    fn sell_alpha(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha_amount: AlphaBalance,
        limit_price: TaoBalance,
        validate: bool,
    ) -> Result<TaoBalance, DispatchError> {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        Self::ensure_subtoken_enabled(netuid)?;
        let validated_prepared = if validate {
            Some(Self::validate_remove_stake_with_prepared(
                coldkey,
                hotkey,
                netuid,
                alpha_amount,
                alpha_amount,
                false,
            )?)
        } else {
            None
        };
        // `limit_price` is already in ×10⁹ scale (same as the `current_alpha_price` RPC
        // endpoint), which is also the scale the AMM uses for its price_limit argument.
        // Pass it directly without any scaling.  0 means "no floor".
        let amm_limit = limit_price;
        // Stable subnets (mechanism_id != 1) are always 1:1 and never stop early.
        let prepared_swap = match validated_prepared {
            Some(None) => None,
            Some(Some(prepared)) => {
                let sim_order = GetTaoForAlpha::<T>::with_amount(alpha_amount);
                let prepared = if T::SwapInterface::can_reuse_prepared_swap(
                    &prepared,
                    netuid.into(),
                    &sim_order,
                    amm_limit,
                    false,
                ) {
                    #[cfg(test)]
                    crate::tests::mock::inc_amm_swap_reused();
                    prepared
                } else {
                    #[cfg(test)]
                    crate::tests::mock::inc_amm_swap_executed();
                    T::SwapInterface::prepare_swap(netuid.into(), sim_order, amm_limit, false)?
                };
                ensure!(
                    prepared
                        .result
                        .amount_paid_in
                        .saturating_add(prepared.result.fee_paid)
                        >= alpha_amount,
                    Error::<T>::SlippageTooHigh
                );
                Some(prepared)
            }
            None => {
                if SubnetMechanism::<T>::get(netuid) == 1 {
                    let sim_order = GetTaoForAlpha::<T>::with_amount(alpha_amount);
                    #[cfg(test)]
                    crate::tests::mock::inc_amm_swap_executed();
                    let prepared =
                        T::SwapInterface::prepare_swap(netuid.into(), sim_order, amm_limit, false)?;
                    ensure!(
                        prepared
                            .result
                            .amount_paid_in
                            .saturating_add(prepared.result.fee_paid)
                            >= alpha_amount,
                        Error::<T>::SlippageTooHigh
                    );
                    Some(prepared)
                } else {
                    None
                }
            }
        };
        let tao_out = Self::unstake_from_subnet_with_prepared(
            hotkey,
            coldkey,
            coldkey,
            netuid,
            alpha_amount,
            amm_limit,
            false,
            true,
            prepared_swap,
        )?;
        Ok(tao_out)
    }

    fn current_alpha_price(netuid: NetUid) -> U64F64 {
        T::SwapInterface::current_alpha_price(netuid)
    }

    fn transfer_tao(from: &T::AccountId, to: &T::AccountId, amount: TaoBalance) -> DispatchResult {
        Pallet::<T>::transfer_tao(from, to, amount)
    }

    fn transfer_tao_keep_alive(
        from: &T::AccountId,
        to: &T::AccountId,
        amount: TaoBalance,
    ) -> DispatchResult {
        Pallet::<T>::transfer_tao_keep_alive(from, to, amount)
    }

    fn expendable_tao_balance(who: &T::AccountId) -> TaoBalance {
        Pallet::<T>::get_coldkey_balance(who)
    }

    fn keep_alive_tao_balance(who: &T::AccountId) -> TaoBalance {
        Pallet::<T>::get_keep_alive_balance(who)
    }

    #[transactional]
    fn transfer_staked_alpha(
        from_coldkey: &T::AccountId,
        from_hotkey: &T::AccountId,
        to_coldkey: &T::AccountId,
        to_hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
        validate_sender: bool,
        validate_receiver: bool,
    ) -> DispatchResult {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        Self::ensure_subtoken_enabled(netuid)?;
        if validate_sender {
            ensure!(
                Self::hotkey_account_exists(from_hotkey),
                Error::<T>::HotKeyAccountNotExists
            );
            ensure!(!amount.is_zero(), Error::<T>::AmountTooLow);
            let tao_equiv = T::SwapInterface::current_alpha_price(netuid)
                .saturating_mul(U64F64::saturating_from_num(amount.to_u64()))
                .saturating_to_num::<u64>();
            ensure!(
                TaoBalance::from(tao_equiv) >= DefaultMinStake::<T>::get(),
                Error::<T>::AmountTooLow
            );
            Self::ensure_available_to_unstake(from_coldkey, netuid, amount)?;
            Self::ensure_hotkey_covers_collateral(from_coldkey, from_hotkey, netuid, amount)?;
        }

        if validate_receiver {
            ensure!(
                Self::hotkey_account_exists(to_hotkey),
                Error::<T>::HotKeyAccountNotExists
            );
        }

        let available =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(from_hotkey, from_coldkey, netuid);
        ensure!(available >= amount, Error::<T>::NotEnoughStakeToWithdraw);
        let removed = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            from_hotkey,
            from_coldkey,
            netuid,
            amount,
        );
        ensure!(removed == amount, Error::<T>::NotEnoughStakeToWithdraw);
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
            to_hotkey, to_coldkey, netuid, removed,
        );
        if netuid.is_root() {
            Self::touch_root_stake_age(to_coldkey, to_hotkey);
        }
        Ok(())
    }

    fn register_pallet_hotkey(coldkey: &T::AccountId, hotkey: &T::AccountId) -> DispatchResult {
        Self::create_account_if_non_existent(coldkey, hotkey)
    }

    fn pallet_hotkey_registered(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        Self::coldkey_owns_hotkey(coldkey, hotkey)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn set_up_netuid_for_benchmark(netuid: NetUid) {
        if !Self::if_subnet_exist(netuid) {
            Self::init_new_network(netuid, 100);
        }
        SubtokenEnabled::<T>::insert(netuid, true);
        // Seed pool reserves so the AMM price is well-defined and swaps return non-zero.
        SubnetTAO::<T>::insert(netuid, TaoBalance::from(1_000_000_000_000_u64));
        SubnetAlphaIn::<T>::insert(netuid, AlphaBalance::from(1_000_000_000_000_u64));
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn set_up_acc_for_benchmark(hotkey: &T::AccountId, coldkey: &T::AccountId) {
        let _ = Self::create_account_if_non_existent(coldkey, hotkey);
        let credit = Self::mint_tao(TaoBalance::from(1_000_000_000_000_u64));
        let _ = Self::spend_tao(coldkey, credit, TaoBalance::from(1_000_000_000_000_u64));
    }
}
