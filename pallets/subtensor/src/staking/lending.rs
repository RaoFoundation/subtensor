//! What lending needs from this pallet, and what this pallet asks of lending.
//!
//! The first half is the pool adapter of `pallet_lending`: the two swap legs of a short (the
//! mint-and-sell of an open, the buy-and-burn of a close, an expiry or a default), the
//! subnet's staker yield, and the two subnet states an open reads. Both legs go through
//! [`Pallet::swap_alpha_for_tao`] and [`Pallet::swap_tao_for_alpha`], the swaps every stake and
//! unstake runs, and settle the swap fee as those do.
//!
//! The adapter of a long moves reserves and stake: the simulated sale that values its
//! collateral ([`Pallet::lending_sim_sell`]), the lift of TAO and alpha out of the pool and
//! their return ([`Pallet::lending_lift`], [`Pallet::lending_return_lift`]), the
//! deposit of alpha into the pool at a default ([`Pallet::lending_deposit_alpha`]), and the
//! collateral that leaves and re-enters stake ([`Pallet::lending_take_stake`],
//! [`Pallet::lending_return_stake`]). Its one trade is the sale of collateral that pays its
//! interest ([`Pallet::lending_sell`]), through the swap an unstake runs. Alpha a long holds
//! (its collateral and its lifted alpha) is on no stake and in no reserve: it stays in
//! `SubnetAlphaOut`, the alpha outside the pool, so a long never changes alpha issuance.
//!
//! For the settlement of a dissolved subnet the adapter lists the subnet's stakers with the
//! alpha value the dissolution counts for each ([`Pallet::lending_dissolution_stakers`]).
//!
//! The second half is [`LendingInterface`], the hooks `pallet_lending` implements: the re-key
//! of positions at a coldkey swap and the settlement of a dissolved subnet's positions. `()`
//! is the implementation of a runtime without lending.

use alloc::{collections::BTreeMap, vec::Vec};
use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::tokens::{Preservation, fungible::Mutate},
    weights::{Weight, WeightMeter},
};
use sp_runtime::{
    DispatchError, Rounding, helpers_128bit::multiply_by_rational_with_rounding, traits::Zero,
};
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::{Order, SwapHandler};

use crate::{
    Config, Error, GetAlphaForTao, GetTaoForAlpha, NetworkRegisteredAt, NetworksAdded, Pallet,
    SubnetAlphaIn, SubnetAlphaOut, SubnetAlphaOutEmission, SubnetLifecycleState,
    SubnetProtocolAlpha, SubnetState, TaoInRefundDeploymentBlock, TotalHotkeyAlpha, TotalStake,
};

/// The stakers of a subnet as its dissolution counts them
/// ([`Pallet::lending_dissolution_stakers`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DissolutionStakers<AccountId> {
    /// The alpha value of each staking coldkey on the subnet, summed over its hotkeys, in
    /// rao, ordered by coldkey. Only coldkeys with a value above zero are listed.
    pub values: Vec<(AccountId, u128)>,
    /// The sum of `values`.
    pub staked: u128,
    /// The alpha the dissolution counts for the subnet itself: its protocol alpha, and for
    /// a newer subnet the pool's alpha reserve too. The dissolution splits the pot over
    /// `staked + protocol`.
    pub protocol: u128,
    /// The stake rows of this subnet the walk read: one for each hotkey and coldkey with
    /// a stake entry on the subnet, whatever it is worth. Never less than the entries of
    /// `values`.
    pub stake_rows: u64,
    /// The other storage rows the walk read: every hotkey total of the chain, and the
    /// stake rows of other subnets under the hotkeys of this subnet.
    pub other_rows: u64,
}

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

    /// The TAO a sale of `alpha` into the pool would pay now, by the swap's own simulation:
    /// after price impact and the swap fee, rounded down. Zero if the swap would refuse the
    /// sale. A sale the pool would fill only in part (its price limit) is worth what that
    /// part pays, and an amount above the largest input one sale accepts is priced as that
    /// largest input: both are what the pool could really have paid.
    pub fn lending_sim_sell(netuid: NetUid, alpha: AlphaBalance) -> TaoBalance {
        let alpha = alpha.min(T::SwapInterface::max_swap_input::<GetTaoForAlpha<T>>(
            netuid.into(),
        ));
        if alpha.is_zero() {
            return TaoBalance::ZERO;
        }
        let order = GetTaoForAlpha::<T>::with_amount(alpha);
        T::SwapInterface::sim_swap(netuid.into(), order)
            .map_or(TaoBalance::ZERO, |swap| swap.amount_paid_out)
    }

    /// The interest sale of a long: sells `alpha` of the alpha the long holds into the pool
    /// with the swap an unstake runs, fees included, with no price bound of the caller. The
    /// alpha is already in the outstanding alpha; the sale moves it into the reserve, as any
    /// sale does, and the price moves with it.
    ///
    /// The swap's fee alpha is settled as for any sale: sold into the pool for the block
    /// author, or burned when no author is known. If that settlement fails, the fee alpha
    /// goes into the pool's reserve with no TAO out, and the sale stands. This is the case
    /// of a small sale: its fee is a few rao of alpha, which sell for less than one rao of
    /// TAO, and the pool refuses a swap that pays nothing; or the fee in TAO is below the
    /// existential deposit and the author has no account. The pool keeps the dust and the
    /// seller pays what any seller pays.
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
            false,
        )?;
        let fee = swap.fee_to_block_author;
        if !fee.is_zero()
            && with_storage_layer(|| Self::settle_alpha_fee_to_author(netuid, fee)).is_err()
        {
            Self::lending_deposit_alpha(netuid, fee);
        }
        Ok((
            swap.amount_paid_in.saturating_add(swap.fee_paid),
            swap.amount_paid_out,
        ))
    }

    /// Takes `alpha` out of the stake `coldkey` holds on `hotkey` on `netuid`, for the
    /// collateral of a long. Stake that a conviction lock or a miner collateral holds cannot
    /// leave, as for an unstake. The alpha is not sold: it stays in the outstanding alpha
    /// and in issuance, on the caller's books.
    pub fn lending_take_stake(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
    ) -> DispatchResult {
        Self::ensure_available_to_unstake(coldkey, netuid, alpha)?;
        Self::ensure_hotkey_covers_collateral(coldkey, hotkey, netuid, alpha)?;
        let removed =
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, alpha);
        ensure!(removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);
        Self::maybe_remove_staking_hotkey(hotkey, coldkey);
        Self::cleanup_lock_if_zero(coldkey, netuid);
        Ok(())
    }

    /// Puts `alpha` that [`Self::lending_take_stake`] took back on the stake of `coldkey` on
    /// `hotkey`. It cannot fail. If the hotkey no longer exists (a hotkey swap removed it),
    /// it is created for `coldkey` when the chain's hotkey rules allow, so the stake stays
    /// within the holder's reach.
    pub fn lending_return_stake(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: AlphaBalance,
    ) {
        if alpha.is_zero() {
            return;
        }
        if !Self::hotkey_account_exists(hotkey) {
            let _ = Self::create_account_if_non_existent(coldkey, hotkey);
        }
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid, alpha);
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
    /// going back, and at a default the collateral the pool keeps. No TAO moves, so the price
    /// falls. It cannot fail, and alpha issuance is unchanged.
    pub fn lending_deposit_alpha(netuid: NetUid, alpha: AlphaBalance) {
        if alpha.is_zero() {
            return;
        }
        SubnetAlphaOut::<T>::mutate(netuid, |total| *total = total.saturating_sub(alpha));
        Self::increase_provided_alpha_reserve(netuid, alpha);
    }
    /// The stakers of `netuid` and the alpha value the dissolution counts for each: what
    /// `destroy_alpha_in_out_stakes_get_total_alpha_value` sums and what
    /// `destroy_alpha_in_out_stakes_settle_stakes` pays by. It walks the same rows with the
    /// same valuation, all in one call: every hotkey total of the chain, and under each
    /// hotkey with alpha on the subnet every stake row of that hotkey. Reads only.
    ///
    /// A row left behind by a closed pool is worth nothing. A row is worth its value in the
    /// hotkey's share pool, or its raw share if the pool has none.
    pub fn lending_dissolution_stakers(netuid: NetUid) -> DissolutionStakers<T::AccountId> {
        let mut by_coldkey = BTreeMap::<T::AccountId, u128>::new();
        let mut staked = 0u128;
        let (mut stake_rows, mut other_rows) = (0u64, 0u64);
        for (hot, this_netuid, _) in TotalHotkeyAlpha::<T>::iter() {
            other_rows = other_rows.saturating_add(1);
            if this_netuid != netuid {
                continue;
            }
            for (cold, this_netuid, share) in Self::alpha_iter_single_prefix(&hot) {
                if this_netuid != netuid {
                    other_rows = other_rows.saturating_add(1);
                    continue;
                }
                stake_rows = stake_rows.saturating_add(1);
                if Self::alpha_share_is_retired(&hot, &cold, netuid) {
                    continue;
                }
                let pool = Self::get_alpha_share_pool(hot.clone(), netuid);
                let actual = pool.try_get_value(&cold).unwrap_or(0);
                let value = if actual == 0 {
                    u64::from(share)
                } else {
                    actual
                };
                if value > 0 {
                    let value = u128::from(value);
                    staked = staked.saturating_add(value);
                    let total = by_coldkey.entry(cold).or_default();
                    *total = total.saturating_add(value);
                }
            }
        }
        // Legacy subnets ignore the pool's alpha reserve; newer subnets count it.
        let protocol_alpha = SubnetProtocolAlpha::<T>::get(netuid);
        let protocol =
            if NetworkRegisteredAt::<T>::get(netuid) > TaoInRefundDeploymentBlock::<T>::get() {
                SubnetAlphaIn::<T>::get(netuid).saturating_add(protocol_alpha)
            } else {
                protocol_alpha
            };
        DissolutionStakers {
            values: by_coldkey.into_iter().collect(),
            staked,
            protocol: u128::from(protocol.to_u64()),
            stake_rows,
            other_rows,
        }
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
    /// Settles every lending position of a dissolved subnet, called by the cleanup once,
    /// before it counts the subnet's alpha and before any of the subnet's pot is paid.
    ///
    /// The hook does all of it in this one call and leaves no state for a later block: it
    /// settles every short and every long, pays every staker of the subnet its share of
    /// what the positions owed the stakers, and drops the subnet's lending records. The
    /// collateral of a long gets the share of the pot that the same alpha would get as
    /// stake; the hook lowers `SubnetTAO` by those shares, so the caller's own split of
    /// what is left pays every staker the same TAO per alpha, or a little more.
    ///
    /// Returns the weight it used. The work is not split over blocks, so the weight grows
    /// with the positions and the stakers of the subnet and is not bounded by a meter; the
    /// caller charges it in full ([`Pallet::charge_in_full`]). A subnet with no position
    /// costs a few reads.
    fn on_dissolve(netuid: NetUid) -> Weight;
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

    fn on_dissolve(_netuid: NetUid) -> Weight {
        Weight::zero()
    }
}
