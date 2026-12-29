//! What lending needs from this pallet, and what this pallet asks of lending.
//!
//! The first half is the pool adapter of `pallet_lending`: the two swap legs of a short (the
//! mint-and-sell of a minted open or the lift-and-sell of a lift-funded one; the
//! buy-and-burn, or the buy-and-return of a lift-funded short, of a close, of an expiry
//! and of a default),
//! the staker yield the base rate reads, and the two subnet states
//! an open reads. Both legs go through [`Pallet::swap_alpha_for_tao`] and
//! [`Pallet::swap_tao_for_alpha`], the swaps every stake and unstake runs.
//!
//! Fees. A trade a holder asks for (the sale of an open, the buy-back of a close) pays the
//! swap fee, and the fee is settled as for any stake or unstake. A trade the chain makes for
//! lending (the interest sale of a long, a default, an expiry) pays no swap fee: it runs
//! the same swap with its fee dropped. The interest of a short is no trade: lending burns
//! it as TAO.
//!
//! The adapter of a long moves reserves and stake: the simulated sale that values its
//! collateral ([`Pallet::lending_sim_sell`]), the lift of TAO and alpha out of the pool and
//! their return ([`Pallet::lending_lift`], [`Pallet::lending_return_lift`]), the
//! deposit of alpha into the pool ([`Pallet::lending_deposit_alpha`]), and the collateral
//! that leaves and re-enters stake ([`Pallet::lending_take_stake`],
//! [`Pallet::lending_return_stake`]; a return never leaves stake where its holder cannot
//! unstake it). Its one trade is the sale of collateral that pays its
//! interest ([`Pallet::lending_sell`]), with no fee. Alpha a long holds (its collateral and
//! its lifted alpha) is on no stake and in no reserve: it stays in `SubnetAlphaOut`, the
//! alpha outside the pool, so a long never changes alpha issuance.
//!
//! The second half is [`LendingInterface`], the hooks `pallet_lending` implements: the re-key
//! of positions at a coldkey swap and the settlement of a dissolved subnet's positions. `()`
//! is the implementation of a runtime without lending.

use alloc::collections::BTreeMap;
use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::{TransactionOutcome, with_transaction},
    traits::tokens::{Preservation, fungible::Mutate},
    weights::{Weight, WeightMeter},
};
use safe_math::FixedExt;
use sp_runtime::{DispatchError, traits::Zero};
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::{Order, SwapHandler};

use crate::{
    Config, Error, GetAlphaForTao, GetTaoForAlpha, NetworksAdded, Pallet, SubnetAlphaIn,
    SubnetAlphaOut, SubnetLifecycleState, SubnetMechanism, SubnetOwnerHotkey, SubnetState,
    TotalStake,
};

/// Blocks per year at 12 s: 7,200 a day for 365 days.
pub const BLOCKS_PER_YEAR: u128 = 2_628_000;

/// Basis-point denominator.
const BPS: u128 = 10_000;

impl<T: Config> Pallet<T> {
    /// Whether the coinbase emits to `netuid` now: the subnet is live, so the coinbase lists
    /// it, and it passes [`Self::get_subnets_to_emit_to`].
    pub fn lending_in_emission_set(netuid: NetUid) -> bool {
        NetworksAdded::<T>::get(netuid) && !Self::get_subnets_to_emit_to(&[netuid]).is_empty()
    }

    /// Whether `netuid` is being dissolved: flagged by `do_dissolve_network` and not yet
    /// cleaned up.
    pub fn lending_is_dissolving(netuid: NetUid) -> bool {
        matches!(
            SubnetState::<T>::get(netuid),
            Some(SubnetLifecycleState::PendingDissolution | SubnetLifecycleState::Dissolving)
        )
    }

    /// The yearly yield `y` of the subnet's stakers in bps, as lending reads it:
    /// `y = multiplier × r`, with `r` the subnet's root proportion
    /// ([`Self::root_proportion`]) and `multiplier` the side's sudo-settable factor
    /// (default 2, the owner decision of 2026-12-03). It is a simple approximation of
    /// the staker yield and reads nothing else: no emission, no emission set, no
    /// validator share and no staked alpha.
    ///
    /// This function is the one place lending reads `y` from: its base rate and its
    /// market view call it and nothing else. Shorts and longs each pass their own
    /// multiplier.
    pub fn lending_staker_yield_bps(netuid: NetUid, multiplier: u32) -> u32 {
        Self::lending_yield_bps_of(Self::root_proportion(netuid), multiplier)
    }

    /// `multiplier × root_proportion` in bps, rounded to the nearest bps.
    ///
    /// A root proportion is at most one. With the default multiplier of 2 the result is
    /// at most 20,000. The product saturates in `u128` and the bps amount saturates at
    /// `u32::MAX`, so a large multiplier cannot wrap. Lending then caps the base rate
    /// with each side's `rate_cap_bps`.
    pub fn lending_yield_bps_of(root_proportion: U96F32, multiplier: u32) -> u32 {
        // `root_proportion` has 32 fractional bits.
        let scaled = root_proportion
            .to_bits()
            .saturating_mul(u128::from(multiplier).saturating_mul(BPS));
        let half = 1u128 << 31;
        u32::try_from(scaled.saturating_add(half) >> 32).unwrap_or(u32::MAX)
    }

    /// The alpha a buy of `tao` would return now, by the swap's own simulation. With
    /// `fee_free`, the buy of a trade the chain makes for lending, which pays no swap fee;
    /// without, the buy of a holder's close, fee included. `None` if the swap would fail or
    /// would fill only part of `tao`.
    pub fn lending_sim_buy(
        netuid: NetUid,
        tao: TaoBalance,
        fee_free: bool,
    ) -> Option<AlphaBalance> {
        let order = GetAlphaForTao::<T>::with_amount(tao);
        let swap = if fee_free && SubnetMechanism::<T>::get(netuid) == 1 {
            T::SwapInterface::swap(
                netuid.into(),
                order,
                T::SwapInterface::max_price::<TaoBalance>(),
                true,
                true,
            )
        } else {
            // A stable subnet trades one for one and takes no fee.
            T::SwapInterface::sim_swap(netuid.into(), order)
        }
        .ok()?;
        (swap.amount_paid_in.saturating_add(swap.fee_paid) == tao).then_some(swap.amount_paid_out)
    }

    /// The largest TAO input one buy of `netuid` accepts.
    pub fn lending_max_buy_input(netuid: NetUid) -> TaoBalance {
        T::SwapInterface::max_swap_input::<GetAlphaForTao<T>>(netuid.into())
    }

    /// The first leg of a short: mints `alpha` and sells all of it into the pool with the swap
    /// an unstake runs. Returns the TAO the sale paid, which stays on the subnet account for
    /// the caller to move ([`Self::transfer_tao_from_subnet`]).
    ///
    /// The mint is counted once in alpha issuance: it lands in the outstanding alpha and the
    /// sale moves it into the reserve. The swap's fee alpha is settled as for any sale: sold
    /// into the pool for the block author, or burned when no author is known. A sale the pool
    /// fills only in part (its price limit) is refused.
    pub fn lending_mint_and_sell(
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        Self::resolve_to_alpha_out(Self::mint_alpha(netuid, alpha));
        let swap = Self::swap_alpha_for_tao(
            netuid,
            alpha,
            T::SwapInterface::min_price::<TaoBalance>(),
            false,
        )?;
        Self::flow_borrow_out(netuid, swap.amount_paid_out);
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == alpha,
            Error::<T>::LendingSwapNotFilled
        );
        Self::settle_alpha_fee_to_author(netuid, swap.fee_to_block_author)?;
        Ok(swap.amount_paid_out)
    }

    /// The first leg of a lift-funded short: lifts `alpha` and `tao` out of the pool's
    /// reserves (the caller chooses them in the pool's ratio, as for a long, so the lift
    /// does not move the price) and sells the alpha back into the pool with the swap an
    /// unstake runs. Returns the TAO the sale paid. The lifted TAO and the proceeds stay on
    /// the subnet account for the caller to move ([`Self::transfer_tao_from_subnet`]).
    ///
    /// Nothing is minted: the lift moves the alpha from the reserve to the outstanding
    /// alpha and the sale moves it back, so alpha issuance is unchanged. The swap's fee
    /// alpha is settled as for any sale. A sale the pool fills only in part is refused.
    pub fn lending_lift_and_sell(
        netuid: NetUid,
        alpha: AlphaBalance,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        ensure!(
            Self::get_subnet_account_id(netuid).is_some(),
            Error::<T>::SubnetNotExists
        );
        Self::decrease_provided_tao_reserve(netuid, tao);
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(tao));
        Self::decrease_provided_alpha_reserve(netuid, alpha);
        SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_add(alpha));
        let swap = Self::swap_alpha_for_tao(
            netuid,
            alpha,
            T::SwapInterface::min_price::<TaoBalance>(),
            false,
        )?;
        Self::flow_borrow_out(netuid, swap.amount_paid_out);
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == alpha,
            Error::<T>::LendingSwapNotFilled
        );
        Self::settle_alpha_fee_to_author(netuid, swap.fee_to_block_author)?;
        Ok(swap.amount_paid_out)
    }

    /// The buying leg of the end of a lift-funded short: buys alpha with `tao` of `from`
    /// through the swap a stake runs and puts all the alpha it bought back into the pool's
    /// reserve, where the short's lift took it from. Returns the alpha counted against the
    /// short, at most `max_alpha`. Fees as for [`Self::lending_buy_and_burn`].
    ///
    /// Nothing is burned: alpha issuance is unchanged.
    pub fn lending_buy_and_return(
        netuid: NetUid,
        from: &T::AccountId,
        tao: TaoBalance,
        max_alpha: AlphaBalance,
        fee_free: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        if tao.is_zero() {
            return Ok(AlphaBalance::ZERO);
        }
        let subnet_account =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
        Self::transfer_tao(from, &subnet_account, tao)?;
        Self::lending_buy_and_return_deposited(netuid, tao, max_alpha, fee_free)
            .map(|(alpha, _)| alpha)
    }

    /// The swap of [`Self::lending_buy_and_return`] once `tao` is already on the subnet
    /// account.
    /// Returns the alpha settled and the actual TAO fill excluding fees.
    pub fn lending_buy_and_return_deposited(
        netuid: NetUid,
        tao: TaoBalance,
        max_alpha: AlphaBalance,
        fee_free: bool,
    ) -> Result<(AlphaBalance, TaoBalance), DispatchError> {
        if tao.is_zero() {
            return Ok((AlphaBalance::ZERO, TaoBalance::ZERO));
        }
        let swap = Self::swap_tao_for_alpha(
            netuid,
            tao,
            T::SwapInterface::max_price::<TaoBalance>(),
            fee_free,
        )?;
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == tao,
            Error::<T>::LendingSwapNotFilled
        );
        // The bought alpha and any alpha above `max_alpha` go back into the reserve.
        Self::lending_deposit_alpha(netuid, swap.amount_paid_out);
        if !swap.fee_to_block_author.is_zero() {
            Self::settle_tao_fee_to_author(netuid, swap.fee_to_block_author)?;
        }
        Ok((swap.amount_paid_out.min(max_alpha), swap.amount_paid_in))
    }

    /// The buying leg of a short: buys alpha with `tao` of `from` through the swap a stake
    /// runs and burns what it bought, up to `max_alpha`. Alpha bought beyond `max_alpha` goes
    /// back to the reserve. Returns the alpha burned.
    ///
    /// The burn takes the alpha out of the outstanding alpha and out of issuance. Without
    /// `fee_free` (the buy-back of a holder's close) the swap's fee is settled as for any
    /// buy: paid to the block author, or burned when no author is known. With `fee_free`
    /// (a default, the chain's close at an expiry) the swap takes no fee. A buy
    /// the pool fills only in part (its price limit) is refused.
    pub fn lending_buy_and_burn(
        netuid: NetUid,
        from: &T::AccountId,
        tao: TaoBalance,
        max_alpha: AlphaBalance,
        fee_free: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        if tao.is_zero() {
            return Ok(AlphaBalance::ZERO);
        }
        let subnet_account =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
        Self::transfer_tao(from, &subnet_account, tao)?;
        Self::lending_buy_and_burn_deposited(netuid, tao, max_alpha, fee_free)
            .map(|(alpha, _)| alpha)
    }

    /// Buys alpha with `tao` of `from` and leaves the alpha in the subnet's outstanding
    /// alpha. The buying long uses this: the bought alpha is locked collateral, not burned.
    /// The swap pays its normal fee when `fee_free` is false. A buy the pool fills only in
    /// part is refused.
    pub fn lending_buy_outstanding(
        netuid: NetUid,
        from: &T::AccountId,
        tao: TaoBalance,
        fee_free: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        if tao.is_zero() {
            return Ok(AlphaBalance::ZERO);
        }
        let subnet_account =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
        Self::transfer_tao(from, &subnet_account, tao)?;
        let swap = Self::swap_tao_for_alpha(
            netuid,
            tao,
            T::SwapInterface::max_price::<TaoBalance>(),
            fee_free,
        )?;
        // Buy-long principal came from this pool.
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == tao,
            Error::<T>::LendingSwapNotFilled
        );
        if !swap.fee_to_block_author.is_zero() {
            Self::settle_tao_fee_to_author(netuid, swap.fee_to_block_author)?;
        }
        Ok(swap.amount_paid_out)
    }

    /// The swap and burn of [`Self::lending_buy_and_burn`] once `tao` is already on the
    /// subnet account. A close uses it after emptying custody in one withdrawal, so no
    /// remainder below the existential deposit is left in custody for a second transfer.
    /// Returns the alpha settled and the actual TAO fill excluding fees.
    pub fn lending_buy_and_burn_deposited(
        netuid: NetUid,
        tao: TaoBalance,
        max_alpha: AlphaBalance,
        fee_free: bool,
    ) -> Result<(AlphaBalance, TaoBalance), DispatchError> {
        if tao.is_zero() {
            return Ok((AlphaBalance::ZERO, TaoBalance::ZERO));
        }
        let swap = Self::swap_tao_for_alpha(
            netuid,
            tao,
            T::SwapInterface::max_price::<TaoBalance>(),
            fee_free,
        )?;
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == tao,
            Error::<T>::LendingSwapNotFilled
        );
        let burned = swap.amount_paid_out.min(max_alpha);
        let excess = swap.amount_paid_out.saturating_sub(burned);
        if !excess.is_zero() {
            SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_sub(excess));
            Self::increase_provided_alpha_reserve(netuid, excess);
        }
        Self::recycle_subnet_alpha(netuid, burned);
        if !swap.fee_to_block_author.is_zero() {
            Self::settle_tao_fee_to_author(netuid, swap.fee_to_block_author)?;
        }
        Ok((burned, swap.amount_paid_in))
    }

    /// Burns residual minted short alpha from the subnet's alpha reserve (`SubnetAlphaIn`)
    /// with no TAO paid, matching a buy-and-burn's end state for that alpha. Never drops
    /// the reserve below `keep_at_least` (the swap minimum that keeps the pool quoting).
    /// Returns how much was burned; the caller leaves any remainder on its residual book.
    ///
    /// Accounting: take `burned` out of `SubnetAlphaIn`, move it through outstanding alpha,
    /// then recycle so alpha issuance and the subnet's alpha asset total both fall by
    /// `burned` — the same net as [`Self::lending_buy_and_burn`] without a TAO swap.
    pub fn lending_burn_alpha_from_reserve(
        netuid: NetUid,
        amount: AlphaBalance,
        keep_at_least: AlphaBalance,
    ) -> AlphaBalance {
        if amount.is_zero() {
            return AlphaBalance::ZERO;
        }
        let in_reserve = SubnetAlphaIn::<T>::get(netuid);
        let burnable = amount.min(in_reserve.saturating_sub(keep_at_least));
        if burnable.is_zero() {
            return AlphaBalance::ZERO;
        }
        Self::decrease_provided_alpha_reserve(netuid, burnable);
        SubnetAlphaOut::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(burnable);
        });
        Self::recycle_subnet_alpha(netuid, burnable);
        burnable
    }

    /// Counts `tao` that is already on the subnet account as pool reserve, with no alpha
    /// out: TAO a lending trade could not spend, which goes into the pool. The price rises.
    /// It cannot fail.
    pub fn lending_deposit_tao(netuid: NetUid, tao: TaoBalance) {
        Self::increase_provided_tao_reserve(netuid, tao);
        TotalStake::<T>::mutate(|total| *total = total.saturating_add(tao));
    }

    /// Takes up to `tao` out of the pool's TAO reserve with no alpha in: the reverse of
    /// [`Self::lending_deposit_tao`]. The caller has already burned the same TAO from the
    /// subnet account, so the reserve and the account stay in step. The price falls. Returns
    /// the TAO taken, at most the reserve. It cannot fail.
    pub fn lending_withdraw_tao(netuid: NetUid, tao: TaoBalance) -> TaoBalance {
        let taken = tao.min(crate::SubnetTAO::<T>::get(netuid));
        Self::decrease_provided_tao_reserve(netuid, taken);
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(taken));
        taken
    }

    /// The TAO a sale of `alpha` into the pool would pay now with no swap fee, by the
    /// swap's own simulation: after price impact, rounded down. This is `sale(A)` of a
    /// long: the sale that pays its interest is a trade the chain makes for lending, which
    /// pays no fee. Zero if the swap would refuse the sale. A sale the pool would fill only
    /// in part (its price limit) is worth what that part pays, and an amount above the
    /// largest input one sale accepts is priced as that largest input: both are what the
    /// pool could really have paid.
    pub fn lending_sim_sell(netuid: NetUid, alpha: AlphaBalance) -> TaoBalance {
        let alpha = alpha.min(T::SwapInterface::max_swap_input::<GetTaoForAlpha<T>>(
            netuid.into(),
        ));
        if alpha.is_zero() {
            return TaoBalance::ZERO;
        }
        let order = GetTaoForAlpha::<T>::with_amount(alpha);
        if SubnetMechanism::<T>::get(netuid) == 1 {
            T::SwapInterface::swap(
                netuid.into(),
                order,
                T::SwapInterface::min_price::<TaoBalance>(),
                true,
                true,
            )
        } else {
            // A stable subnet trades one for one and takes no fee.
            T::SwapInterface::sim_swap(netuid.into(), order)
        }
        .map_or(TaoBalance::ZERO, |swap| swap.amount_paid_out)
    }

    /// The interest sale of a long: sells `alpha` of the alpha the long holds into the pool
    /// with the swap an unstake runs, with no swap fee and no price bound of the caller.
    /// The alpha is already in the outstanding alpha; the sale moves it into the reserve,
    /// as any sale does, and the price moves with it.
    ///
    /// Returns the alpha the pool took (all of it, or less if the pool's own price limit
    /// stopped the sale) and the TAO the sale paid, which stays on the subnet account for
    /// the caller to burn. A subnet that does not exist sells nothing.
    pub fn lending_sell(
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<(AlphaBalance, TaoBalance), DispatchError> {
        if alpha.is_zero() {
            return Ok((AlphaBalance::ZERO, TaoBalance::ZERO));
        }
        ensure!(
            Self::get_subnet_account_id(netuid).is_some(),
            Error::<T>::SubnetNotExists
        );
        let swap = Self::swap_alpha_for_tao(
            netuid,
            alpha,
            T::SwapInterface::min_price::<TaoBalance>(),
            true,
        )?;
        // Only the interest caller spends this payout outside the pool.
        Ok((
            swap.amount_paid_in.saturating_add(swap.fee_paid),
            swap.amount_paid_out,
        ))
    }

    /// Takes `alpha` out of the stake `coldkey` holds on `hotkey` on `netuid`, for the
    /// collateral of a long. Stake that a conviction lock or a miner collateral holds cannot
    /// leave, as for an unstake. The alpha is not sold: it stays in the outstanding alpha
    /// and in issuance, on the caller's books.
    ///
    /// The hotkey stays on the holder's list of staking hotkeys, also when no stake is
    /// left on it: the long that takes this collateral uses the hotkey, and its
    /// collateral goes back there ([`LendingInterface::uses_staking_hotkey`]). A coldkey
    /// swap then sees the hotkey among those it moves. The caller releases the hotkey when
    /// the long ends ([`Self::lending_release_staking_hotkey`]).
    pub fn lending_take_stake(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
    ) -> DispatchResult {
        let (_, _, available) = Self::stake_availability(coldkey, netuid);
        ensure!(available >= alpha, Error::<T>::StakeUnavailable);
        Self::ensure_hotkey_covers_collateral(coldkey, hotkey, netuid, alpha)?;
        let removed =
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, alpha);
        ensure!(removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);
        Self::cleanup_lock_if_zero(coldkey, netuid);
        Ok(())
    }

    /// Takes collateral for a buying long, including conviction-locked alpha. Its exact
    /// share leaves the individual lock while remaining in the hotkey aggregate. This keeps
    /// ordinary stake transfers from moving collateral that belongs to the open position.
    pub fn lending_take_buy_long_stake(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
    ) -> Result<crate::staking::lock::LockState, DispatchError> {
        // The collateral remains off-stake for the life of the position; charging its
        // conviction against the remaining stake would lock the same alpha twice.
        let total = Self::total_coldkey_alpha_on_subnet(coldkey, netuid);
        let miner_collateral = Self::total_miner_collateral_for_coldkey(coldkey, netuid);
        ensure!(
            total.saturating_sub(miner_collateral) >= Self::get_current_locked(coldkey, netuid),
            Error::<T>::StakeUnavailable
        );
        let source_stake =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid);
        ensure!(source_stake >= alpha, Error::<T>::NotEnoughStakeToWithdraw);
        let now = Self::get_current_block_as_u64();
        if let Some((lock_hotkey, mut other)) = Self::read_conviction_model(coldkey, netuid, now)
            && lock_hotkey != *hotkey
        {
            other.roll_forward(
                now,
                crate::UnlockRate::<T>::get(),
                crate::MaturityRate::<T>::get(),
            );
            let other_locked = other.individual_lock().locked_mass;
            let other_collateral = miner_collateral
                .saturating_sub(Self::get_miner_collateral_locked(netuid, hotkey, coldkey));
            ensure!(
                total
                    .saturating_sub(source_stake)
                    .saturating_sub(other_collateral)
                    >= other_locked
                    && total.saturating_sub(alpha).saturating_sub(miner_collateral) >= other_locked,
                Error::<T>::StakeUnavailable
            );
        }
        Self::ensure_hotkey_covers_collateral(coldkey, hotkey, netuid, alpha)?;
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward(
            now,
            crate::UnlockRate::<T>::get(),
            crate::MaturityRate::<T>::get(),
        );
        let whole = model.individual_lock().locked_mass;
        let locked_mass = whole.min(alpha);
        let lock = if whole > alpha {
            let fraction =
                substrate_fixed::types::U64F64::saturating_from_num(locked_mass.to_u64()).safe_div(
                    substrate_fixed::types::U64F64::saturating_from_num(whole.to_u64()),
                );
            crate::staking::lock::LockState {
                locked_mass,
                conviction: model.individual_lock().conviction.saturating_mul(fraction),
                last_update: now,
            }
        } else {
            model.individual_lock().clone()
        };
        model.set_individual_lock(crate::staking::lock::LockState {
            locked_mass: whole.saturating_sub(lock.locked_mass),
            conviction: model
                .individual_lock()
                .conviction
                .saturating_sub(lock.conviction),
            last_update: now,
        });
        // Keep the side-table contribution in the aggregate while its alpha is off-stake.
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
        if !lock.is_zero() {
            // The buy-long contribution still needs hotkey-swap migration when its whole
            // individual row was separated into the lending side table.
            Self::add_locking_coldkey(hotkey, netuid, coldkey);
        }
        let removed =
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, alpha);
        ensure!(removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);
        Ok(lock)
    }

    /// Move a separated buy-long contribution after Subtensor migrated its individual lock.
    /// The historical interval uses the source policy, not the destination's policy. The
    /// generic migration moved only the individual contribution, so move its aggregate here.
    pub fn lending_lock_after_migration(
        coldkey: &T::AccountId,
        netuid: NetUid,
        source_hotkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        collateral_lock: &crate::staking::lock::LockState,
        source_owner_lock: Option<bool>,
        source_perpetual_lock: Option<bool>,
        destination_perpetual_lock: Option<bool>,
        source_aggregate_perpetual_lock: Option<bool>,
        preserve_conviction: bool,
    ) -> Option<crate::staking::lock::LockState> {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = crate::UnlockRate::<T>::get();
        let maturity_rate = crate::MaturityRate::<T>::get();
        let owner_lock = source_owner_lock
            .unwrap_or_else(|| Self::is_subnet_owner_hotkey(netuid, source_hotkey));
        let perpetual_lock =
            source_perpetual_lock.unwrap_or_else(|| Self::is_perpetual_lock(coldkey, netuid));
        let rolled = match source_owner_lock {
            Some(explicit_owner) => Self::roll_lending_lock(
                collateral_lock.clone(),
                now,
                unlock_rate,
                maturity_rate,
                explicit_owner,
                perpetual_lock,
            ),
            None => {
                Self::roll_forward_lock_for_hotkey(
                    netuid,
                    source_hotkey,
                    collateral_lock.clone(),
                    now,
                    unlock_rate,
                    maturity_rate,
                    owner_lock,
                    perpetual_lock,
                )
                .0
            }
        };
        if rolled.locked_mass.is_zero()
            && rolled.conviction == substrate_fixed::types::U64F64::from_num(0)
        {
            return None;
        }
        let mut moved = rolled.clone();
        if !preserve_conviction {
            moved.conviction = substrate_fixed::types::U64F64::from_num(0);
        }
        let dest_owner_lock = Self::is_subnet_owner_hotkey(netuid, destination_hotkey);
        let dest_perpetual = destination_perpetual_lock.unwrap_or(perpetual_lock);
        let moved = Self::roll_lending_lock(
            moved,
            now,
            unlock_rate,
            maturity_rate,
            dest_owner_lock,
            dest_perpetual,
        );
        // Coldkey migration can change the mode before lending is notified. Reconcile the
        // aggregate explicitly rather than deriving its source bucket from the new flag.
        let mut source = crate::staking::lock::ConvictionModel::new(
            owner_lock,
            source_aggregate_perpetual_lock.unwrap_or(perpetual_lock),
            Self::empty_lock(now),
            crate::HotkeyLock::<T>::get(netuid, source_hotkey)
                .unwrap_or_else(|| Self::empty_lock(now)),
            crate::DecayingHotkeyLock::<T>::get(netuid, source_hotkey)
                .unwrap_or_else(|| Self::empty_lock(now)),
        );
        source.roll_forward_aggregate(now, unlock_rate, maturity_rate);
        if source_hotkey == destination_hotkey
            && source_aggregate_perpetual_lock == destination_perpetual_lock
            && preserve_conviction
        {
            return (!moved.is_zero()).then_some(moved);
        }
        source.reduce_aggregate(rolled.locked_mass, rolled.conviction);
        Self::save_conviction_model(coldkey, netuid, source_hotkey, source);
        if moved.is_zero() {
            return None;
        }
        Self::add_aggregate_lock_with_policy(
            coldkey,
            destination_hotkey,
            netuid,
            moved.clone(),
            destination_perpetual_lock,
        );
        Some(moved)
    }

    /// Atomically migrates any existing individual `Lock(coldkey, netuid, other_hotkey)` rows
    /// (with `other_hotkey != destination_hotkey`) and their aggregate/index bookkeeping onto
    /// `destination_hotkey` so a fallback collateral return can never leave dual `Lock` rows.
    pub fn lending_migrate_existing_locks_to_hotkey(
        coldkey: &T::AccountId,
        netuid: NetUid,
        destination_hotkey: &T::AccountId,
    ) {
        let existing: alloc::vec::Vec<(T::AccountId, crate::staking::lock::LockState)> =
            crate::Lock::<T>::iter_prefix((coldkey, netuid))
                .filter(|(hk, _)| hk != destination_hotkey)
                .collect();
        for (source_hotkey, existing_lock) in existing {
            crate::Lock::<T>::remove((coldkey, netuid, &source_hotkey));
            let preserve_conviction =
                Self::conviction_survives_hotkey_change(&source_hotkey, destination_hotkey);
            if let Some(moved) = Self::lending_lock_after_migration(
                coldkey,
                netuid,
                &source_hotkey,
                destination_hotkey,
                &existing_lock,
                None,
                None,
                None,
                None,
                preserve_conviction,
            ) {
                Self::lending_merge_returned_buy_long_lock(
                    coldkey,
                    netuid,
                    destination_hotkey,
                    moved,
                );
            }
            if T::Lending::buy_long_lock_hotkey(coldkey, netuid).as_ref() != Some(&source_hotkey) {
                Self::maybe_remove_locking_coldkey(&source_hotkey, netuid, coldkey);
            }
        }
    }

    /// Roll only the collateral contribution, independently of other stake locked on this
    /// hotkey. This is an arithmetic helper: it reads the hotkey's decay policy but does
    /// not mutate storage.
    pub fn lending_roll_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        lock: crate::staking::lock::LockState,
    ) -> crate::staking::lock::LockState {
        Self::roll_forward_lock_for_hotkey(
            netuid,
            hotkey,
            lock,
            Self::get_current_block_as_u64(),
            crate::UnlockRate::<T>::get(),
            crate::MaturityRate::<T>::get(),
            Self::is_subnet_owner_hotkey(netuid, hotkey),
            Self::is_perpetual_lock(coldkey, netuid),
        )
        .0
    }

    pub fn lending_roll_lock_with_owner_status(
        coldkey: &T::AccountId,
        netuid: NetUid,
        lock: crate::staking::lock::LockState,
        owner_lock: bool,
    ) -> crate::staking::lock::LockState {
        Self::roll_lending_lock(
            lock,
            Self::get_current_block_as_u64(),
            crate::UnlockRate::<T>::get(),
            crate::MaturityRate::<T>::get(),
            owner_lock,
            Self::is_perpetual_lock(coldkey, netuid),
        )
    }

    /// Reduces the separated lock of an open buying long by its shortfall below the alpha
    /// still held as collateral. Unlocked and levered alpha is spent first. The unrelated
    /// individual lock stays intact; only the side-table contribution and aggregate shrink.
    pub fn lending_reduce_buy_long_lock(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        collateral_lock: crate::staking::lock::LockState,
        remaining_collateral: AlphaBalance,
    ) -> Option<crate::staking::lock::LockState> {
        let now = Self::get_current_block_as_u64();
        let lock = Self::lending_roll_lock(coldkey, netuid, hotkey, collateral_lock);
        let burn = lock.locked_mass.saturating_sub(remaining_collateral);
        let fraction = if remaining_collateral.is_zero() {
            substrate_fixed::types::U64F64::saturating_from_num(1)
        } else {
            substrate_fixed::types::U64F64::saturating_from_num(burn.to_u64()).safe_div(
                substrate_fixed::types::U64F64::saturating_from_num(lock.locked_mass.to_u64()),
            )
        };
        let conviction = lock.conviction.saturating_mul(fraction);
        let remaining = crate::staking::lock::LockState {
            locked_mass: lock.locked_mass.saturating_sub(burn),
            conviction: lock.conviction.saturating_sub(conviction),
            last_update: now,
        };
        let (burn_agg, conviction_agg, remaining) = if remaining.is_zero() {
            (
                lock.locked_mass,
                lock.conviction,
                crate::staking::lock::LockState {
                    locked_mass: AlphaBalance::ZERO,
                    conviction: substrate_fixed::types::U64F64::from_num(0),
                    last_update: now,
                },
            )
        } else {
            (burn, conviction, remaining)
        };
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward_aggregate(
            now,
            crate::UnlockRate::<T>::get(),
            crate::MaturityRate::<T>::get(),
        );
        if !burn_agg.is_zero() || conviction_agg > substrate_fixed::types::U64F64::from_num(0) {
            model.reduce_aggregate(burn_agg, conviction_agg);
            if !burn.is_zero() {
                Self::deposit_event(crate::Event::LendingBuyLongLockReduced {
                    coldkey: coldkey.clone(),
                    hotkey: hotkey.clone(),
                    netuid,
                    amount: burn,
                });
            }
        }
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
        Some(remaining)
    }

    /// Roll and debit a separated buy-long contribution from the old aggregate bucket
    /// before the wallet's decay mode flips. The caller flips `DecayingLock` once and
    /// credits the returned rolled lock into the new aggregate bucket.
    pub fn lending_rebucket_buy_long_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        collateral_lock: crate::staking::lock::LockState,
    ) -> crate::staking::lock::LockState {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = crate::UnlockRate::<T>::get();
        let maturity_rate = crate::MaturityRate::<T>::get();
        let rolled = Self::lending_roll_lock(coldkey, netuid, hotkey, collateral_lock);
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward_aggregate(now, unlock_rate, maturity_rate);
        model.reduce_aggregate(rolled.locked_mass, rolled.conviction);
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
        rolled
    }

    /// Takes `hotkey` off the list of staking hotkeys of `coldkey` if nothing keeps it
    /// there any more: no stake of the pair is left, and no open long of `coldkey` uses
    /// the hotkey. Lending calls it when a long has ended and its record is removed.
    pub fn lending_release_staking_hotkey(coldkey: &T::AccountId, hotkey: &T::AccountId) {
        Self::maybe_remove_staking_hotkey(hotkey, coldkey);
    }

    /// Puts `alpha` that [`Self::lending_take_stake`] took back on a stake of `coldkey`
    /// that the holder can use: one it can unstake or move. Returns the hotkey that took
    /// the stake. A return of nothing moves nothing and returns `hotkey`.
    ///
    /// A hotkey can take the stake if it is a hotkey account and the holder's list of
    /// staking hotkeys admits it ([`Self::lending_can_stake_on`]). The hotkey of the open
    /// is on that list for as long as the long is open, so it is always admitted.
    ///
    /// The stake goes back to `hotkey`, the hotkey it was taken from, if that hotkey can
    /// take it. A hotkey that a hotkey swap retired is first made the holder's hotkey
    /// again, when the chain's hotkey rules allow.
    ///
    /// If they do not allow it, the stake must not land on `hotkey`: stake on an address
    /// that is no hotkey account cannot be unstaked or moved. The address can be reserved
    /// as the destination of a coldkey swap, the holder can be at its limit of staking
    /// hotkeys, or the hotkey owner policy can refuse it. The stake then goes to the
    /// subnet's owner hotkey, for the same coldkey ([`Self::lending_owner_hotkey`]). The
    /// stake does not follow the hotkey swap of the validator.
    ///
    /// If the owner hotkey of the subnet cannot take the stake either, nothing moves and
    /// the call fails with `HotKeyAccountNotExists`: the caller refuses its operation and
    /// the alpha stays on its books. No failure is ignored.
    pub fn lending_return_stake(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
    ) -> Result<T::AccountId, DispatchError> {
        Self::lending_return_stake_for(netuid, coldkey, hotkey, alpha, None)
            .map(|(destination, _)| destination)
    }
    /// Select the custody bucket for a borrow or buy long. For a fallback return of
    /// conviction-collateral, the lock is moved with it and its actual state is returned.
    pub fn lending_return_stake_for(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
        collateral_lock: Option<(T::AccountId, crate::staking::lock::LockState)>,
    ) -> Result<(T::AccountId, Option<crate::staking::lock::LockState>), DispatchError> {
        if alpha.is_zero() {
            return Ok((hotkey.clone(), None));
        }
        // Only a retired/reserved source or full staking-hotkey list needs an owner-hotkey
        // fallback. An existing admitted source keeps both alpha and conviction there; a
        // merely retired source can be restored when the staking-hotkey list admits it.
        let restored = Self::lending_list_admits(coldkey, hotkey)
            && (Self::hotkey_account_exists(hotkey)
                || Self::create_account_if_non_existent(coldkey, hotkey).is_ok());
        let destination = if restored {
            hotkey.clone()
        } else {
            Self::lending_owner_hotkey(netuid)
                .filter(|owner_hotkey| Self::lending_can_stake_on(coldkey, owner_hotkey))
                .ok_or(Error::<T>::HotKeyAccountNotExists)?
        };
        let moved = collateral_lock.map(|(source, lock)| {
            let now = Self::get_current_block_as_u64();
            Self::roll_forward_lock_for_hotkey(
                netuid,
                &source,
                lock,
                now,
                crate::UnlockRate::<T>::get(),
                crate::MaturityRate::<T>::get(),
                Self::is_subnet_owner_hotkey(netuid, &source),
                Self::is_perpetual_lock(coldkey, netuid),
            )
            .0
        });
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(&destination, coldkey, netuid, alpha);
        Ok((destination, moved))
    }

    /// Whether stake of `coldkey` on `hotkey` is a position the holder can use: `hotkey`
    /// is a hotkey account, so the stake can be unstaked and moved, and the holder's list
    /// of staking hotkeys admits it ([`Self::lending_list_admits`]).
    pub fn lending_can_stake_on(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        Self::hotkey_account_exists(hotkey) && Self::lending_list_admits(coldkey, hotkey)
    }

    /// Whether the list of staking hotkeys of `coldkey` has `hotkey`, or may get it from a
    /// return of collateral. A hotkey that is not on the list is one the holder did not
    /// put there, so it is admitted by the rule of a deposit by a third party
    /// ([`Self::ensure_third_party_staking_hotkeys_can_grow`]): never on the list of a
    /// holder that has opted out of new staking hotkeys, and never past that rule's limit.
    pub fn lending_list_admits(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        Self::ensure_third_party_staking_hotkeys_can_grow(coldkey, hotkey).is_ok()
    }

    /// The owner hotkey of `netuid`, if the subnet stores one and it is a hotkey account.
    /// `SubnetOwnerHotkey` has a default value, a placeholder account, for a subnet that
    /// stores none: the entry is read as it is stored, and a missing entry is `None`.
    pub fn lending_owner_hotkey(netuid: NetUid) -> Option<T::AccountId> {
        SubnetOwnerHotkey::<T>::try_get(netuid)
            .ok()
            .filter(Self::hotkey_account_exists)
    }

    /// The lift of a long: takes `tao` and `alpha` out of the pool's reserves and pays the
    /// TAO to `to`. The caller chooses the two in the pool's ratio, so the price does not
    /// move. The alpha leaves the reserve for the outstanding alpha, on the caller's books:
    /// alpha issuance is unchanged.
    pub fn lending_lift(
        netuid: NetUid,
        to: &T::AccountId,
        tao: TaoBalance,
        alpha: AlphaBalance,
    ) -> DispatchResult {
        Self::decrease_provided_tao_reserve(netuid, tao);
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(tao));
        Self::decrease_provided_alpha_reserve(netuid, alpha);
        SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_add(alpha));
        Self::transfer_tao_from_subnet(netuid, to, tao)
    }

    /// The return of a lift at the close of a long: takes `tao` from `from`, which stays
    /// alive, and puts it and `alpha` back into the pool's reserves. The amounts are the ones
    /// lifted, not the pool's ratio now, so the price may move.
    pub fn lending_return_lift(
        netuid: NetUid,
        from: &T::AccountId,
        tao: TaoBalance,
        alpha: AlphaBalance,
    ) -> DispatchResult {
        let subnet_account =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
        <T as Config>::Currency::transfer(from, &subnet_account, tao, Preservation::Preserve)?;
        Self::increase_provided_tao_reserve(netuid, tao);
        TotalStake::<T>::mutate(|total| *total = total.saturating_add(tao));
        Self::lending_deposit_alpha(netuid, alpha);
        Ok(())
    }

    /// Moves `alpha` from the outstanding alpha into the pool's reserve: the lifted alpha
    /// going back, the collateral the pool keeps at a default, and collateral of an
    /// interest sale the pool did not take as a trade. No TAO moves, so the price falls. It
    /// cannot fail, and alpha issuance is unchanged.
    pub fn lending_deposit_alpha(netuid: NetUid, alpha: AlphaBalance) {
        if alpha.is_zero() {
            return;
        }
        SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_sub(alpha));
        Self::increase_provided_alpha_reserve(netuid, alpha);
    }

    /// Checks that `amount` of the root stake `coldkey` holds on `hotkey` can be locked as
    /// the collateral of a short: `hotkey` is a hotkey account, the pair's stake less its
    /// miner collateral and the root stake its shorts already lock covers `amount`, and the
    /// coldkey-wide root availability (conviction lock, miner collateral and every lending
    /// lock taken off) covers it too. Moves nothing.
    pub fn lending_ensure_root_stake_covers(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        amount: AlphaBalance,
    ) -> DispatchResult {
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );
        let stake = Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, NetUid::ROOT);
        let held = Self::get_miner_collateral_locked(NetUid::ROOT, hotkey, coldkey).saturating_add(
            AlphaBalance::from(T::Lending::root_stake_locked(coldkey, hotkey)),
        );
        ensure!(
            stake.saturating_sub(held) >= amount,
            Error::<T>::StakeUnavailable
        );
        Self::ensure_available_to_unstake(coldkey, NetUid::ROOT, amount)?;
        Ok(())
    }

    /// Draws up to `amount` of the locked root stake of `coldkey` on `hotkey` for lending:
    /// takes it off the stake on root, settles it one for one like a root unstake (the root
    /// reserve, the total stake and the root-claim watermarks), and burns the TAO: it leaves
    /// the root subnet account and total issuance. Returns `(drawn, flush_weight)`: the stake
    /// drawn (`amount`, or less if the pair holds less stake) and the weight of the
    /// best-effort basket flush run before the draw.
    ///
    /// The lock is the collateral, so no unstake guard applies: no availability check, no
    /// root hold, no rate limit and no minimum. The root hold of the stake left is not
    /// restarted. Pending basket deposits of the hotkey are flushed first (same path as a
    /// root unstake, bounded by [`super::basket_flush::MAX_BASKET_FLUSH_ROWS`]) so share
    /// minting sees the pre-draw stake; if the flush does not complete, the draw still
    /// proceeds (block hooks must never fail on a pending flush). The caller lowers its
    /// lock by the amount returned. It never fails: a draw that cannot settle rolls back
    /// and returns zero drawn (the flush outside the draw transaction still stands).
    pub fn lending_draw_root_stake_for_burn(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        amount: AlphaBalance,
    ) -> (AlphaBalance, Weight) {
        Self::lending_draw_root_stake(coldkey, hotkey, None, amount)
    }

    /// [`Self::lending_draw_root_stake_for_burn`], except that the TAO goes to `to`: the
    /// collateral of a short moved into its custody before the short pays out.
    pub fn lending_draw_root_stake_to_account(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        to: &T::AccountId,
        amount: AlphaBalance,
    ) -> (AlphaBalance, Weight) {
        Self::lending_draw_root_stake(coldkey, hotkey, Some(to), amount)
    }

    fn lending_draw_root_stake(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        to: Option<&T::AccountId>,
        amount: AlphaBalance,
    ) -> (AlphaBalance, Weight) {
        if amount.is_zero() {
            return (AlphaBalance::ZERO, Weight::zero());
        }
        // Best-effort flush before the draw transaction (Jacob 2026-12-16): same as a
        // normal root unstake, but bounded so large root-validator baskets cannot push
        // mandatory `Lending::on_initialize` past `MAXIMUM_BLOCK_WEIGHT`. Oversized
        // validator baskets continue draining via the normal per-block basket drain.
        use frame_support::traits::Get as _;
        const MAX_HOOK_FLUSH_PENDING: usize = 4;
        const MAX_HOOK_FLUSH_HOLDINGS: usize = 8;
        let pending_count = crate::PendingBasketDeposits::<T>::iter_key_prefix(hotkey)
            .take(MAX_HOOK_FLUSH_PENDING.saturating_add(1))
            .count();
        let flush_weight = if pending_count == 0 {
            T::DbWeight::get().reads(1)
        } else if pending_count <= MAX_HOOK_FLUSH_PENDING {
            let escrow = Self::get_beta_escrow_account_id();
            let holdings_count = Self::alpha_iter_prefix((hotkey, &escrow))
                .filter(|(_, shares)| !shares.is_zero())
                .take(MAX_HOOK_FLUSH_HOLDINGS.saturating_add(1))
                .count();
            if holdings_count <= MAX_HOOK_FLUSH_HOLDINGS {
                let (flush_work, _, _completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
                Self::basket_flush_weight(flush_work)
            } else {
                T::DbWeight::get()
                    .reads((pending_count as u64).saturating_add(holdings_count as u64))
            }
        } else {
            T::DbWeight::get().reads(pending_count as u64)
        };
        let drawn = with_transaction(|| {
            match Self::try_lending_draw_root_stake(coldkey, hotkey, to, amount) {
                Ok(drawn) => TransactionOutcome::Commit(Ok(drawn)),
                Err(error) => TransactionOutcome::Rollback(Err(error)),
            }
        })
        .unwrap_or(AlphaBalance::ZERO);
        (drawn, flush_weight)
    }

    fn try_lending_draw_root_stake(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        to: Option<&T::AccountId>,
        amount: AlphaBalance,
    ) -> Result<AlphaBalance, DispatchError> {
        let stake = Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, NetUid::ROOT);
        let draw = amount.min(stake);
        if draw.is_zero() {
            return Ok(AlphaBalance::ZERO);
        }
        let removed = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            coldkey,
            NetUid::ROOT,
            draw,
        );
        ensure!(removed == draw, Error::<T>::NotEnoughStakeToWithdraw);
        let swap = Self::swap_alpha_for_tao(
            NetUid::ROOT,
            draw,
            T::SwapInterface::min_price::<TaoBalance>(),
            true,
        )?;
        let tao = swap.amount_paid_out;
        Self::remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(hotkey, coldkey, draw)?;
        if !Self::coldkey_has_root_stake(coldkey) {
            Self::maybe_remove_coldkey_index(coldkey);
        }
        Self::maybe_remove_staking_hotkey(hotkey, coldkey);
        Self::record_tao_outflow(NetUid::ROOT, tao);
        Self::cleanup_lock_if_zero(coldkey, NetUid::ROOT);
        let root_account =
            Self::get_subnet_account_id(NetUid::ROOT).ok_or(Error::<T>::SubnetNotExists)?;
        match to {
            Some(to) => Self::transfer_tao(&root_account, to, tao)?,
            None => Self::recycle_or_burn_credit(Self::withdraw_tao_as_credit(&root_account, tao)?),
        }
        Ok(draw)
    }

    /// Charges `weight` to `meter` whether or not the meter has room for it: work that runs
    /// whole in one block is charged in full. If the weight does not fit, the meter comes
    /// out full, with all of the weight counted, so nothing else is taken from it in this
    /// block and its total is the weight the block really used.
    pub fn charge_in_full(meter: &mut WeightMeter, weight: Weight) {
        if meter.can_consume(weight) {
            meter.consume(weight);
            return;
        }
        let consumed = meter.consumed().saturating_add(weight);
        let limit = meter.limit();
        let mut charged = WeightMeter::with_limit(Weight::from_parts(
            limit.ref_time().max(consumed.ref_time()),
            limit.proof_size().max(consumed.proof_size()),
        ));
        charged.consume(consumed);
        *meter = charged;
    }
}

/// Runtime-specific signed-transaction overhead used to size the coldkey-swap declaration.
/// Mocks implement this with `()`; runtime swap execution uses the lending callback below.
pub trait ColdkeySwapWeightBudget<AccountId> {
    fn transaction_extension_weight(announced: bool) -> Weight;
}

impl<AccountId> ColdkeySwapWeightBudget<AccountId> for () {
    fn transaction_extension_weight(_announced: bool) -> Weight {
        Weight::zero()
    }
}

/// Why lending stops a coldkey swap that is being carried out: the new coldkey holds an
/// open lending position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DestinationHoldsLendingPositions;

/// The lending hooks of this pallet.
pub trait LendingInterface<AccountId> {
    /// Whether a coldkey swap from `old` to `new` may be admitted: `false` if `new` holds
    /// any open lending position. A swap of a coldkey to itself moves nothing and is
    /// admitted. Read-only. The swap refuses such a destination when it is requested with
    /// its destination in clear, and again when it is carried out.
    fn coldkey_swap_destination_ok(old: &AccountId, new: &AccountId) -> bool;
    /// The weight of [`Self::coldkey_swap_destination_ok`].
    fn coldkey_swap_admission_weight() -> Weight;
    /// Moves every position of `old` to `new`, each with its interest schedule, its expiry
    /// entry and its custody. The swap calls it inside its transaction. If `new` holds any
    /// open position, it moves nothing and returns `Err`, and the caller stops and reverts
    /// the whole swap. Otherwise it cannot fail. Returns the weight used, at most
    /// [`Self::coldkey_swap_weight`].
    fn on_coldkey_swap(
        old: &AccountId,
        new: &AccountId,
    ) -> Result<Weight, DestinationHoldsLendingPositions>;
    /// Pre-dispatch bound of the admission checks and a re-key within the supplied block
    /// budget. The runtime sizes this to the remaining normal-extrinsic allowance.
    fn coldkey_swap_weight(budget: Weight) -> Weight;
    /// Weight of counting the source holder's lending positions. The destination admission
    /// check does not read the source list.
    fn coldkey_swap_source_weight() -> Weight;
    /// Measured admission checks plus the re-key of `positions` source positions.
    fn coldkey_swap_actual_weight(positions: u32) -> Weight;
    /// Number of source positions whose re-key must fit the pre-dispatch envelope.
    fn coldkey_swap_positions(old: &AccountId, new: &AccountId) -> u32;
    /// Reconcile collateral contributions during the generic coldkey lock migration.
    /// `old` still holds its source decay policy; `source_perpetual` and `dest_perpetual`
    /// select the old and new aggregate buckets for each subnet with a buy-long contribution.
    fn on_coldkey_locks_migrated(
        old: &AccountId,
        new: &AccountId,
        policies: &BTreeMap<NetUid, (bool, bool)>,
    );
    /// Settles every lending position of a dissolved subnet. The cleanup calls it once,
    /// when it has counted the subnet's alpha and before it pays any of the subnet's pot.
    /// `counted_alpha` is that count: the alpha value of the subnet's stakers and of the
    /// protocol, which the cleanup splits the pot over.
    ///
    /// The hook does all of it in this one call and leaves no state for a later block. It
    /// charges no interest. What the shorts owe goes into the pot (`SubnetTAO`), and the
    /// cleanup's own staker walk pays it with the rest of the pot, by its own rules. The
    /// collateral of a long gets the share the same alpha would get as stake, of the pot
    /// with the lifted TAO of the longs counted in it, less the long's debt. The hook pays
    /// that to the holder and lowers `SubnetTAO` by what it paid out.
    ///
    /// Returns the weight it used (a line in the positions of the subnet) and the lifted
    /// alpha to count back into the cleanup's split. The latter is zero on a legacy subnet,
    /// whose count excludes the pool's own alpha. The caller charges the weight in full
    /// ([`Pallet::charge_in_full`]). A subnet with no position costs a few reads and writes.
    fn on_dissolve(netuid: NetUid, counted_alpha: u128) -> (Weight, u128);
    /// Seeds the dissolution settle averages for a subnet that just finished `start_call`
    /// (subtoken trading is now active). Preserves an existing valid snapshot. A runtime
    /// without lending is a no-op.
    fn on_trading_start(netuid: NetUid) -> Weight;
    /// Whether an open position of `coldkey` uses the stake on `hotkey`: a long of either
    /// kind that took its collateral from it (the collateral goes back to that hotkey when
    /// the long ends), or a short whose collateral is root stake locked on it. Such a
    /// hotkey stays on the list of staking hotkeys of `coldkey`, also with no stake left
    /// on it, so that a coldkey swap counts it among the hotkeys it moves. Read-only.
    fn uses_staking_hotkey(coldkey: &AccountId, hotkey: &AccountId) -> bool;
    /// Worst-case weight of [`Self::uses_staking_hotkey`].
    fn uses_staking_hotkey_weight() -> Weight;
    /// True if `coldkey` holds any live lending position referencing `hotkey` that will
    /// NOT move during a hotkey swap on `moving_netuid` (`None` = all-subnet swap).
    /// Implemented O(1) via `HolderHotkeyUseCount` so `hotkey_swap_needs_split` and
    /// `rename_all` never scan `HolderPositions` or `buy_long_lock_netuids` unnecessarily.
    fn has_non_moving_hotkey_use(
        _coldkey: &AccountId,
        _hotkey: &AccountId,
        _moving_netuid: Option<NetUid>,
    ) -> bool {
        false
    }
    /// Alpha currently held outside `TotalAlphaStaked` by open longs (collateral plus
    /// lifted alpha) per subnet, together with the storage reads spent counting it.
    fn alpha_held_per_subnet() -> (alloc::collections::BTreeMap<NetUid, u128>, u64);
    /// The root stake of `coldkey` on `hotkey` that open shorts hold locked as their
    /// collateral, in rao: it stays staked and earns, and cannot leave the position.
    fn root_stake_locked(coldkey: &AccountId, hotkey: &AccountId) -> u64;
    /// The root stake of `coldkey` that open shorts hold locked, on all its hotkeys.
    fn total_root_stake_locked(coldkey: &AccountId) -> u64;
    /// Bound the buy-long bookkeeping for moving one conviction lock. This does not move
    /// short-root collateral, whose stake stays on the old hotkey during a lock move.
    fn lock_move_weight(coldkey: &AccountId, netuid: NetUid) -> Weight;
    /// Worst-case storage-free bound for moving a single conviction lock's buy-long state
    /// (used in pre-auth `#[pallet::weight]` declarations to avoid unbounded scans).
    fn lock_move_weight_bound() -> Weight {
        Weight::zero()
    }
    /// A conviction lock moved between hotkeys on `netuid`; only buy-long state follows.
    fn on_lock_move(
        coldkey: &AccountId,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
        netuid: NetUid,
    );
    /// Move a fully separated contribution after an explicit lock move. Returns whether the
    /// side-table contribution survives, so the caller can maintain `LockingColdkeys`.
    fn move_side_buy_long_lock(
        coldkey: &AccountId,
        netuid: NetUid,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
        preserve_conviction: bool,
    ) -> bool;
    /// Whether the wallet's lending position still references `hotkey`.
    fn buy_long_uses_hotkey(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId) -> bool;
    /// Reconcile a side-table contribution after subnet owner hotkey policies are settled.
    fn on_lock_policy_change(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId);
    /// Roll a side-table contribution under the source hotkey's former owner policy.
    fn on_source_lock_policy_change(
        coldkey: &AccountId,
        netuid: NetUid,
        hotkey: &AccountId,
        source_owner_lock: bool,
    );
    /// Bound re-keying the wallet's short collateral after its root stake moved from
    /// `old_hotkey`. Short-circuits to 1 read when `RootStakeLockedTotal(coldkey, old_hotkey) == 0`.
    fn root_hotkey_swap_weight(coldkey: &AccountId, old_hotkey: &AccountId) -> Weight;
    /// Worst-case storage-free bound for re-keying one wallet's short root collateral on
    /// a root hotkey swap (used in pre-auth `#[pallet::weight]` declarations).
    fn root_hotkey_swap_bound() -> Weight {
        Weight::zero()
    }
    /// Re-key every short's root collateral after moving this wallet's root stake. Called
    /// once per moved wallet, including when the wallet has no conviction lock on root.
    fn on_root_stake_hotkey_swap(
        coldkey: &AccountId,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
    );
    /// The root slot of `old_hotkey` moved to `new_hotkey`. Called once per swap on root,
    /// whatever stake moved with it: also with `keep_stake`, and with no staker at all.
    fn on_root_slot_swap(_old_hotkey: &AccountId, _new_hotkey: &AccountId) {}
    /// Keep buy-long collateral accounting attached to a conviction lock after its
    /// natural expiry or an explicit move to another hotkey.
    fn on_lock_change(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId);
    /// Whether this wallet has separated buy-long collateral on a different hotkey. Such a
    /// contribution is the wallet's lock for the purpose of the one-lock-hotkey invariant.
    fn buy_long_lock_hotkey(coldkey: &AccountId, netuid: NetUid) -> Option<AccountId>;
    /// Netuids on which this coldkey has separated buy-long collateral. These can include
    /// subnets with no main Lock row and no explicit decay-policy row.
    fn buy_long_lock_netuids(coldkey: &AccountId) -> alloc::collections::BTreeSet<NetUid>;
    /// The separated buy-long contribution, rolled to the current block.
    fn rolled_buy_long_lock(
        coldkey: &AccountId,
        netuid: NetUid,
        hotkey: &AccountId,
    ) -> crate::staking::lock::LockState;
    /// Roll and debit the separated contribution from the old aggregate bucket before a
    /// decay-mode transition, returning `(hotkey, rolled)` for the caller to credit to the
    /// new aggregate bucket after flipping `DecayingLock`.
    fn on_perpetual_lock_change(
        coldkey: &AccountId,
        netuid: NetUid,
        old_perpetual: bool,
        new_perpetual: bool,
    ) -> Option<(AccountId, crate::staking::lock::LockState)>;
    /// Signed-transaction overhead reserved by the coldkey-swap lending declaration.
    fn coldkey_swap_transaction_extension_weight(_announced: bool) -> Weight {
        Weight::zero()
    }
    /// Root-tunable coldkey swap cost override, if provided by the runtime.
    fn coldkey_swap_cost() -> Option<TaoBalance> {
        None
    }
    /// Root-tunable per-subnet hotkey swap cost override, if provided by the runtime.
    fn hotkey_swap_cost() -> Option<TaoBalance> {
        None
    }
}

impl<AccountId> LendingInterface<AccountId> for () {
    fn coldkey_swap_destination_ok(_old: &AccountId, _new: &AccountId) -> bool {
        true
    }

    fn coldkey_swap_admission_weight() -> Weight {
        Weight::zero()
    }

    fn on_coldkey_swap(
        _old: &AccountId,
        _new: &AccountId,
    ) -> Result<Weight, DestinationHoldsLendingPositions> {
        Ok(Weight::zero())
    }

    fn coldkey_swap_weight(_budget: Weight) -> Weight {
        Weight::zero()
    }

    fn coldkey_swap_source_weight() -> Weight {
        Weight::zero()
    }

    fn coldkey_swap_actual_weight(_positions: u32) -> Weight {
        Weight::zero()
    }

    fn coldkey_swap_positions(_old: &AccountId, _new: &AccountId) -> u32 {
        0
    }

    fn on_coldkey_locks_migrated(
        _old: &AccountId,
        _new: &AccountId,
        _policies: &BTreeMap<NetUid, (bool, bool)>,
    ) {
    }

    fn on_dissolve(_netuid: NetUid, _counted_alpha: u128) -> (Weight, u128) {
        (Weight::zero(), 0)
    }

    fn on_trading_start(_netuid: NetUid) -> Weight {
        Weight::zero()
    }

    fn uses_staking_hotkey(_coldkey: &AccountId, _hotkey: &AccountId) -> bool {
        false
    }

    fn uses_staking_hotkey_weight() -> Weight {
        Weight::zero()
    }

    fn alpha_held_per_subnet() -> (alloc::collections::BTreeMap<NetUid, u128>, u64) {
        (alloc::collections::BTreeMap::new(), 0)
    }

    fn root_stake_locked(_coldkey: &AccountId, _hotkey: &AccountId) -> u64 {
        0
    }

    fn total_root_stake_locked(_coldkey: &AccountId) -> u64 {
        0
    }

    fn lock_move_weight(_coldkey: &AccountId, _netuid: NetUid) -> Weight {
        Weight::zero()
    }

    fn on_lock_move(
        _coldkey: &AccountId,
        _old_hotkey: &AccountId,
        _new_hotkey: &AccountId,
        _netuid: NetUid,
    ) {
    }

    fn move_side_buy_long_lock(
        _coldkey: &AccountId,
        _netuid: NetUid,
        _old_hotkey: &AccountId,
        _new_hotkey: &AccountId,
        _preserve_conviction: bool,
    ) -> bool {
        false
    }

    fn buy_long_uses_hotkey(_coldkey: &AccountId, _netuid: NetUid, _hotkey: &AccountId) -> bool {
        false
    }

    fn on_lock_policy_change(_coldkey: &AccountId, _netuid: NetUid, _hotkey: &AccountId) {}

    fn on_source_lock_policy_change(
        _coldkey: &AccountId,
        _netuid: NetUid,
        _hotkey: &AccountId,
        _source_owner_lock: bool,
    ) {
    }

    fn root_hotkey_swap_weight(_coldkey: &AccountId, _old_hotkey: &AccountId) -> Weight {
        Weight::zero()
    }

    fn on_root_stake_hotkey_swap(
        _coldkey: &AccountId,
        _old_hotkey: &AccountId,
        _new_hotkey: &AccountId,
    ) {
    }

    fn on_lock_change(_coldkey: &AccountId, _netuid: NetUid, _hotkey: &AccountId) {}

    fn buy_long_lock_hotkey(_coldkey: &AccountId, _netuid: NetUid) -> Option<AccountId> {
        None
    }

    fn buy_long_lock_netuids(_coldkey: &AccountId) -> alloc::collections::BTreeSet<NetUid> {
        alloc::collections::BTreeSet::new()
    }

    fn rolled_buy_long_lock(
        _coldkey: &AccountId,
        _netuid: NetUid,
        _hotkey: &AccountId,
    ) -> crate::staking::lock::LockState {
        crate::staking::lock::LockState {
            locked_mass: AlphaBalance::ZERO,
            conviction: substrate_fixed::types::U64F64::from_num(0),
            last_update: 0,
        }
    }

    fn on_perpetual_lock_change(
        _coldkey: &AccountId,
        _netuid: NetUid,
        _old_perpetual: bool,
        _new_perpetual: bool,
    ) -> Option<(AccountId, crate::staking::lock::LockState)> {
        None
    }
}
