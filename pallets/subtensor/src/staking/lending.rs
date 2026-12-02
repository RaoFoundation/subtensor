//! What lending needs from this pallet, and what this pallet asks of lending.
//!
//! The first half is the pool adapter of `pallet_lending`: the two swap legs of a short (the
//! mint-and-sell of an open, the buy-and-burn of a close, an expiry or a default), the
//! subnet's staker yield, and the two subnet states an open reads. Both legs go through
//! [`Pallet::swap_alpha_for_tao`] and [`Pallet::swap_tao_for_alpha`], the swaps every stake and
//! unstake runs, and settle the swap fee as those do.
//!
//! The second half is [`LendingInterface`], the hooks `pallet_lending` implements: the re-key
//! of positions at a coldkey swap and the settlement of a dissolved subnet's shorts. `()` is
//! the implementation of a runtime without lending.

use frame_support::{
    ensure,
    weights::{Weight, WeightMeter},
};
use sp_runtime::{
    DispatchError, Rounding, helpers_128bit::multiply_by_rational_with_rounding, traits::Zero,
};
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::{Order, SwapHandler};

use crate::{
    Config, Error, GetAlphaForTao, NetworksAdded, Pallet, SubnetAlphaOut, SubnetAlphaOutEmission,
    SubnetLifecycleState, SubnetState,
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

    /// The yearly yield of the subnet's stakers in bps, from the last block's emission:
    /// `floor(v * 2,628,000 * 10,000 / A)` with `v = floor(E * V - min(E * R, E * V))`, where
    /// `E` is `SubnetAlphaOutEmission`, `V` the validator emission share, `R` root's share and
    /// `A` is `SubnetAlphaOut`.
    ///
    /// Zero when no alpha is outside the pool or the subnet is outside the emission set:
    /// `SubnetAlphaOutEmission` keeps its last value after a subnet leaves the set. Saturates
    /// at `u32::MAX`.
    pub fn lending_staker_yield_bps(netuid: NetUid) -> u32 {
        let outside = SubnetAlphaOut::<T>::get(netuid).to_u64();
        if outside == 0 || !Self::lending_in_emission_set(netuid) {
            return 0;
        }
        let emitted =
            U96F32::saturating_from_num(SubnetAlphaOutEmission::<T>::get(netuid).to_u64());
        let validators =
            emitted.saturating_mul(Self::get_float_subnet_validator_emission_cut(netuid));
        let root = emitted
            .saturating_mul(Self::get_root_emission_share(netuid))
            .min(validators);
        let earned = validators.saturating_sub(root).saturating_to_num::<u64>();
        multiply_by_rational_with_rounding(
            u128::from(earned),
            BLOCKS_PER_YEAR.saturating_mul(BPS),
            u128::from(outside),
            Rounding::Down,
        )
        .map_or(u32::MAX, |bps| u32::try_from(bps).unwrap_or(u32::MAX))
    }

    /// The alpha a buy of `tao` would return now, by the swap's own simulation. `None` if the
    /// swap would fail or would fill only part of `tao`.
    pub fn lending_sim_buy(netuid: NetUid, tao: TaoBalance) -> Option<AlphaBalance> {
        let order = GetAlphaForTao::<T>::with_amount(tao);
        let swap = T::SwapInterface::sim_swap(netuid.into(), order).ok()?;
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
        ensure!(
            swap.amount_paid_in.saturating_add(swap.fee_paid) == alpha,
            Error::<T>::LendingSwapNotFilled
        );
        Self::settle_alpha_fee_to_author(netuid, swap.fee_to_block_author)?;
        Ok(swap.amount_paid_out)
    }

    /// The closing leg of a short: buys alpha with `tao` of `from` through the swap a stake
    /// runs and burns what it bought, up to `max_alpha`. Alpha bought beyond `max_alpha` goes
    /// back to the reserve. Returns the alpha burned.
    ///
    /// The burn takes the alpha out of the outstanding alpha and out of issuance. The swap's
    /// fee is settled as for any buy: paid to the block author, or burned when no author is
    /// known. A buy the pool fills only in part (its price limit) is refused.
    pub fn lending_buy_and_burn(
        netuid: NetUid,
        from: &T::AccountId,
        tao: TaoBalance,
        max_alpha: AlphaBalance,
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
            false,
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
        Self::settle_tao_fee_to_author(netuid, swap.fee_to_block_author)?;
        Ok(burned)
    }
}

/// The lending hooks of this pallet.
pub trait LendingInterface<AccountId> {
    /// Whether a coldkey swap from `old` to `new` may be admitted: `false` if `old` holds
    /// positions and `new` holds any. Read-only. The swap refuses such a destination when it
    /// is announced and when it executes, so [`Self::on_coldkey_swap`] always moves every
    /// position of `old`.
    fn coldkey_swap_destination_ok(old: &AccountId, new: &AccountId) -> bool;
    /// The weight of [`Self::coldkey_swap_destination_ok`].
    fn coldkey_swap_admission_weight() -> Weight;
    /// Moves every position of `old` to `new`, each with its interest schedule, its expiry
    /// entry and its custody. It cannot fail, so it never leaves a coldkey swap part-done.
    /// The caller has checked [`Self::coldkey_swap_destination_ok`] in the same dispatch.
    /// Returns the weight used, at most [`Self::coldkey_swap_weight`].
    fn on_coldkey_swap(old: &AccountId, new: &AccountId) -> Weight;
    /// Upper bound of the weight of [`Self::coldkey_swap_destination_ok`] and
    /// [`Self::on_coldkey_swap`] together.
    fn coldkey_swap_weight() -> Weight;
    /// One step of the settlement of a dissolved subnet's shorts, called by the cleanup before
    /// any of the subnet's pot is distributed, once per cleanup step until it returns `true`.
    /// A step settles as many shorts as `meter` and the per-step batch allow. It returns
    /// `true` once every short of the subnet is settled; the caller must not distribute the
    /// pot before that. The hook takes the weight it uses from `meter` itself.
    fn on_dissolve(netuid: NetUid, meter: &mut WeightMeter) -> bool;
    /// The TAO the shorts paid onto the subnet account at [`Self::on_dissolve`]; final once
    /// that has returned `true`. It is not part of `SubnetTAO`. The caller pays it to the
    /// subnet's stakers.
    fn dissolution_settled_tao(netuid: NetUid) -> TaoBalance;
    /// The weight of [`Self::dissolution_settled_tao`]. The caller takes it from its meter
    /// before it asks.
    fn dissolution_settled_tao_weight() -> Weight;
    /// Called once the owner refund of a dissolved subnet is done: drops the subnet's lending
    /// records.
    fn on_dissolve_done(netuid: NetUid);
}

impl<AccountId> LendingInterface<AccountId> for () {
    fn coldkey_swap_destination_ok(_old: &AccountId, _new: &AccountId) -> bool {
        true
    }

    fn coldkey_swap_admission_weight() -> Weight {
        Weight::zero()
    }

    fn on_coldkey_swap(_old: &AccountId, _new: &AccountId) -> Weight {
        Weight::zero()
    }

    fn coldkey_swap_weight() -> Weight {
        Weight::zero()
    }

    fn on_dissolve(_netuid: NetUid, _meter: &mut WeightMeter) -> bool {
        true
    }

    fn dissolution_settled_tao(_netuid: NetUid) -> TaoBalance {
        TaoBalance::ZERO
    }

    fn dissolution_settled_tao_weight() -> Weight {
        Weight::zero()
    }

    fn on_dissolve_done(_netuid: NetUid) {}
}
