//! Gamma reads for `GammaRuntimeApi`.

use frame_support::pallet_prelude::{Decode, Encode};
use frame_support::storage::{TransactionOutcome, with_transaction};
use subtensor_runtime_common::{AlphaBalance, GammaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::SwapHandler;

use super::*;

/// A gamma deposit and what its hotkey can spend from it now.
#[freeze_struct("668aa00c4a8f9a0a")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct GammaDepositInfo<AccountId: TypeInfo + Encode + Decode> {
    pub netuid: NetUid,
    pub hotkey: AccountId,
    pub deposit: GammaDeposit<AccountId>,
    /// The most a spend can burn now: the deposit's balance within what its daily spend cap
    /// allows, or 0 when that is below the spend minimum and short of the balance.
    pub spendable: GammaBalance,
}

/// Network-wide gamma revenue summary: lifetime and trailing 365-day totals,
/// each with total USD (gamma units, 10^-9 USD), total TAO (rao), and category breakdown.
#[freeze_struct("9c8c9855f85f5ba3")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct GammaRevenueSummary {
    /// Network-wide lifetime total across all burn categories.
    pub lifetime_total: GammaRevenueTotals,
    /// Network-wide lifetime breakdown by burn category.
    pub lifetime: GammaRevenueBreakdown,
    /// Trailing 365-day total across all burn categories.
    pub trailing_year_total: GammaRevenueTotals,
    /// Trailing 365-day breakdown by burn category.
    pub trailing_year: GammaRevenueBreakdown,
    /// Current day index (`block_number / GAMMA_REVENUE_DAY_BLOCKS`).
    pub current_day: u64,
}

/// Per-subnet lifetime gamma revenue with total and category breakdown.
#[freeze_struct("3a22058b0ef748c0")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct SubnetGammaRevenueInfo {
    /// Subnet identifier.
    pub netuid: NetUid,
    /// Lifetime total for this subnet across all burn categories.
    pub total: GammaRevenueTotals,
    /// Lifetime breakdown for this subnet by burn category.
    pub breakdown: GammaRevenueBreakdown,
}

impl<T: Config> Pallet<T> {
    fn gamma_deposit_info(
        netuid: NetUid,
        hotkey: T::AccountId,
        deposit: GammaDeposit<T::AccountId>,
    ) -> GammaDepositInfo<T::AccountId> {
        let spendable = Self::gamma_allowance(&deposit, Self::get_current_block_as_u64())
            .map_or(deposit.balance, |allowance| allowance.min(deposit.balance));
        // A spend below the minimum must empty the deposit.
        let spendable =
            if spendable.to_u64() < crate::MIN_GAMMA_AMOUNT && spendable != deposit.balance {
                GammaBalance::ZERO
            } else {
                spendable
            };
        GammaDepositInfo {
            netuid,
            hotkey,
            deposit,
            spendable,
        }
    }

    /// The deposit at `hotkey` on `netuid`.
    pub fn get_gamma_deposit(
        netuid: NetUid,
        hotkey: T::AccountId,
    ) -> Option<GammaDepositInfo<T::AccountId>> {
        let deposit = GammaDeposits::<T>::get(netuid, &hotkey)?;
        Some(Self::gamma_deposit_info(netuid, hotkey, deposit))
    }

    /// Every deposit `coldkey` owns, on every subnet.
    pub fn get_gamma_deposits_for_coldkey(
        coldkey: &T::AccountId,
    ) -> Vec<GammaDepositInfo<T::AccountId>> {
        Self::get_all_subnet_netuids()
            .into_iter()
            .flat_map(|netuid| {
                ColdkeyGammaHotkeys::<T>::get(netuid, coldkey)
                    .into_iter()
                    .filter_map(move |hotkey| Self::get_gamma_deposit(netuid, hotkey))
            })
            .collect()
    }

    /// The balance `coldkey` holds on every subnet where it has one.
    pub fn get_gamma_balances(coldkey: &T::AccountId) -> Vec<(NetUid, GammaBalance)> {
        Self::get_all_subnet_netuids()
            .into_iter()
            .filter_map(|netuid| {
                let balance = GammaBalances::<T>::get(netuid, coldkey);
                (!balance.is_zero()).then_some((netuid, balance))
            })
            .collect()
    }

    /// The alpha burned, TAO value and gamma `mint_gamma` would mint for `amount` now, or the
    /// error that stops it.
    pub fn sim_mint_gamma(
        netuid: NetUid,
        amount: TaoBalance,
    ) -> Result<(AlphaBalance, TaoBalance, GammaBalance), DispatchError> {
        with_transaction(|| {
            TransactionOutcome::Rollback((|| {
                Self::ensure_gamma_mintable(netuid)?;
                Self::ensure_add_stake_input_within_swap_limit(netuid, amount)?;
                let mark = Self::gamma_mark(netuid);
                let swap =
                    Self::swap_tao_for_alpha(netuid, amount, T::SwapInterface::max_price(), false)?;
                let alpha = swap.amount_paid_out;
                let (value, gamma) = Self::gamma_for_alpha(alpha, mark)?;
                Ok::<_, DispatchError>((alpha, value, gamma))
            })())
        })
    }

    /// `alpha_amount` and the TAO value and gamma of burning it now, or the error that stops
    /// it; it reads no stake.
    pub fn sim_mint_gamma_with_stake(
        netuid: NetUid,
        alpha_amount: AlphaBalance,
    ) -> Result<(AlphaBalance, TaoBalance, GammaBalance), DispatchError> {
        Self::ensure_gamma_mintable(netuid)?;
        let mark = Self::gamma_mark(netuid);
        let (value, gamma) = Self::gamma_for_alpha(alpha_amount, mark)?;
        Ok((alpha_amount, value, gamma))
    }

    /// Computes the trailing 365-day gamma revenue breakdown across all non-stale daily buckets.
    pub fn get_gamma_revenue_trailing_year() -> GammaRevenueBreakdown {
        let today = Self::get_current_block_as_u64() / crate::GAMMA_REVENUE_DAY_BLOCKS;
        let cutoff = today.saturating_sub(crate::GAMMA_REVENUE_WINDOW_DAYS.saturating_sub(1));
        let mut sum = GammaRevenueBreakdown::default();
        for (_, bucket) in GammaRevenueDailyBuckets::<T>::iter() {
            if bucket.day >= cutoff && bucket.day <= today {
                sum = sum.saturating_add(&bucket.totals);
            }
        }
        sum
    }

    /// Returns the network-wide lifetime and trailing 365-day gamma revenue summary.
    pub fn get_gamma_revenue_summary() -> GammaRevenueSummary {
        let lifetime = GammaRevenueTotal::<T>::get();
        let trailing_year = Self::get_gamma_revenue_trailing_year();
        let current_day = Self::get_current_block_as_u64() / crate::GAMMA_REVENUE_DAY_BLOCKS;
        GammaRevenueSummary {
            lifetime_total: lifetime.total(),
            lifetime,
            trailing_year_total: trailing_year.total(),
            trailing_year,
            current_day,
        }
    }

    /// Returns lifetime gamma revenue for a single subnet.
    pub fn get_subnet_gamma_revenue(netuid: NetUid) -> SubnetGammaRevenueInfo {
        let breakdown = SubnetGammaRevenueTotal::<T>::get(netuid);
        SubnetGammaRevenueInfo {
            netuid,
            total: breakdown.total(),
            breakdown,
        }
    }

    /// Returns lifetime gamma revenue for every subnet with recorded revenue, sorted by netuid.
    pub fn get_all_subnet_gamma_revenues() -> Vec<SubnetGammaRevenueInfo> {
        let mut revenues: Vec<SubnetGammaRevenueInfo> = SubnetGammaRevenueTotal::<T>::iter()
            .filter(|(_, breakdown)| !breakdown.is_zero())
            .map(|(netuid, breakdown)| SubnetGammaRevenueInfo {
                netuid,
                total: breakdown.total(),
                breakdown,
            })
            .collect();
        revenues.sort_by_key(|info| info.netuid);
        revenues
    }
}
