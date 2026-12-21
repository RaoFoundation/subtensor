//! Buying longs (`docs/lending/SPEC-longs.md`, section 20).
//!
//! The holder locks alpha. The pool lifts TAO the same way a borrow does, and this call
//! spends that TAO at once buying alpha from the same pool. The bought alpha is locked with
//! the holder's alpha. The holder never receives the TAO. The bought alpha comes back only
//! when the position ends.
//!
//! The product has its own switch, off until root turns it on. It shares the borrow's lift
//! cap, cover, interest, duration and dissolution. The lift cap and the cover are checked
//! on the pool of the start of the block and on the live pool, as for a borrow
//! ([`Pallet::checked_lift`]). The cover counts the alpha the holder puts up: the alpha the
//! buy adds does not count towards it. Fill-ins are marked in `SPEC-longs.md`.
//!
//! A close sells locked alpha into the pool, with no swap fee, for the lifted TAO, and
//! puts that TAO back into the pool. It takes no TAO from the holder. If all the locked
//! alpha would sell for less than the lifted TAO, or the pool does not take the whole
//! sale, the close is refused and the position stays.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::{
        Get,
        tokens::{Fortitude, Preservation, fungible::Inspect},
    },
};
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::{
    DispatchError,
    traits::{AccountIdConversion, Hash},
};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    BuyLongLockedCollateral, BuyLongPositions, Config, Error, Event, HolderPositions,
    IsBuyLongingEnabled, LendingParamsStore, LongCollateralTotal, LongLiftTotal, LongParamsStore,
    MaxPositionsPerHolderStore, Pallet, ShortSlowPrice,
    longs::{DefaultCause, LongInterest, LongOf},
    math::Price,
    params::LendingParams,
    types::{LongAccrual, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// What a close of a buying long did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BuyLongClosed {
    /// `L`: the TAO the sale of locked alpha put back into the pool.
    pub lifted_tao: u64,
    /// The alpha put back into the pool.
    pub lifted_alpha: u64,
    /// The interest the close settled first.
    pub interest: LongInterest,
    /// The locked alpha sold for `L`.
    pub alpha_sold: u64,
    /// The locked alpha returned to the holder's stake.
    pub collateral_returned: u64,
}

impl<T: Config> Pallet<T> {
    /// The account that holds the lifted TAO for the instant of the open, until the buy
    /// spends it. Nobody holds a key for it.
    fn buy_pot(who: &T::AccountId, netuid: NetUid, opened_at: BlockNumberFor<T>) -> T::AccountId {
        let seed = T::Hashing::hash_of(&(Side::BuyLong, who, netuid, opened_at));
        <T as Config>::PalletId::get().into_sub_account_truncating(seed)
    }

    /// The admission checks of an open of a buying long: buying longs are on and the subnet
    /// is not being dissolved. Root already excludes a subnet with no pool from the records.
    pub(crate) fn ensure_buy_long_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(
            IsBuyLongingEnabled::<T>::get(),
            Error::<T>::BuyLongingDisabled
        );
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(!netuid.is_root(), Error::<T>::SubnetNotInEmission);
        Self::ensure_dynamic_subnet(netuid)?;
        Ok(())
    }

    /// The lift of a buying long and its buy: takes `lifted_tao` and `lifted_alpha` out of
    /// the pool onto `pot`, and spends all of that TAO on alpha from the same pool. The buy
    /// pays the normal swap fee, like a holder's own trade. The bought alpha stays in the
    /// alpha outside the pool, for the caller's books. Returns the alpha bought.
    pub(crate) fn lift_and_buy(
        netuid: NetUid,
        pot: &T::AccountId,
        lifted_tao: u64,
        lifted_alpha: u64,
    ) -> Result<u64, DispatchError> {
        pallet_subtensor::Pallet::<T>::lending_lift(
            netuid,
            pot,
            TaoBalance::from(lifted_tao),
            AlphaBalance::from(lifted_alpha),
        )?;
        Ok(pallet_subtensor::Pallet::<T>::lending_buy_outstanding(
            netuid,
            pot,
            TaoBalance::from(lifted_tao),
            false,
        )?
        .to_u64())
    }

    pub(crate) fn do_open_buy_long(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
        min_alpha_out: u64,
    ) -> DispatchResult {
        with_storage_layer(|| {
            Self::open_buy_long_in_layer(who, netuid, lifted_tao, collateral, hotkey, min_alpha_out)
        })
    }

    fn open_buy_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
        min_alpha_out: u64,
    ) -> DispatchResult {
        Self::ensure_buy_long_open_allowed(netuid)?;
        ensure!(
            !BuyLongPositions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < MaxPositionsPerHolderStore::<T>::get() as usize,
            Error::<T>::TooManyPositions
        );
        // The pool of the start of this block. There is none in the block in which the
        // first switch was turned on: buying longs open from the next block.
        let start = Self::block_start_pool(netuid).ok_or(Error::<T>::BuyLongingDisabled)?;
        // The cap and the cover, on the pool of the start of the block and on the live
        // pool. The cover is judged on the alpha the holder puts up, not on the alpha the
        // buy will add.
        let lifted_alpha = Self::checked_lift(netuid, lifted_tao, collateral, &start)?;
        ensure!(
            pallet_subtensor::Pallet::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey, who, netuid
            )
            .to_u64()
                >= collateral,
            Error::<T>::InsufficientStake
        );

        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        let conviction_collateral = pallet_subtensor::Pallet::<T>::lending_take_buy_long_stake(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(collateral),
        )
        .map_err(|_| Error::<T>::InsufficientStake)?;
        if !conviction_collateral.is_zero()
            && let Some(slow) = ShortSlowPrice::<T>::get(netuid)
            && slow > Price::from_num(0)
        {
            // Prevent 12s pump + passive Day-8 expiry laundering of conviction/perpetual
            // locks: refuse opening a locked-collateral buy-long when the block-start or
            // live spot price is pumped more than 2% above the slow EMA.
            let max_spot = slow.saturating_add(slow.saturating_div(Price::from_num(50)));
            let live_spot = Self::spot_price(netuid);
            ensure!(
                start.spot <= max_spot && live_spot <= max_spot,
                Error::<T>::CoverageNotMet
            );
        }
        let pot = Self::buy_pot(who, netuid, now);
        let bought = Self::lift_and_buy(netuid, &pot, lifted_tao, lifted_alpha)?;
        ensure!(bought >= min_alpha_out, Error::<T>::SlippageExceeded);
        let locked = collateral.checked_add(bought).ok_or(Error::<T>::Overflow)?;

        let charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).rates;
        let pos = LongOf::<T> {
            lifted_tao,
            lifted_alpha,
            collateral: locked,
            hotkey: hotkey.clone(),
            opened_at: now,
            accrual: LongAccrual { seen, remainder: 0 },
            charge_by,
        };
        BuyLongPositions::<T>::insert(netuid, who, pos);
        Self::inc_holder_hotkey_use(who, hotkey);
        if !conviction_collateral.is_zero() {
            BuyLongLockedCollateral::<T>::insert(
                netuid,
                who,
                (hotkey.clone(), conviction_collateral),
            );
        }
        Self::add_position_records(Side::BuyLong, netuid, who, charge_by, now)?;
        LongLiftTotal::<T>::insert(
            netuid,
            LongLiftTotal::<T>::get(netuid)
                .checked_add(lifted_tao)
                .ok_or(Error::<T>::Overflow)?,
        );
        LongCollateralTotal::<T>::insert(
            netuid,
            LongCollateralTotal::<T>::get(netuid)
                .checked_add(locked)
                .ok_or(Error::<T>::Overflow)?,
        );
        Self::deposit_event(Event::BuyLongOpened {
            who: who.clone(),
            netuid,
            lifted_tao,
            lifted_alpha,
            collateral_locked: locked,
            alpha_bought: bought,
        });
        Ok(())
    }

    /// `close_buy_long`: settles the accrued interest from the locked alpha, sells locked
    /// alpha for the lifted TAO and puts that TAO and the lifted alpha back into the pool,
    /// and returns the rest of the locked alpha to the holder's stake. The whole call is
    /// one storage layer: a refused close leaves nothing behind.
    pub(crate) fn do_close_buy_long(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<BuyLongClosed, DispatchError> {
        with_storage_layer(|| Self::close_buy_long_in_layer(who, netuid))
    }

    fn close_buy_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<BuyLongClosed, DispatchError> {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos = BuyLongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        // Snapshot the rolled locked collateral before interest settlement or sale so a
        // voluntary close cannot burn any conviction-locked collateral (via loss or interest).
        let pre_close_locked =
            BuyLongLockedCollateral::<T>::get(netuid, who).map(|(source, lock)| {
                pallet_subtensor::Pallet::<T>::lending_roll_lock(who, netuid, &source, lock)
                    .locked_mass
                    .to_u64()
            });
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let rates = Self::rate_sums(netuid, now, &lending);
        let required_locked = pre_close_locked.unwrap_or(0);
        let (interest, alpha_sold, left) = if required_locked > 0 {
            let interest = Self::settle_buy_long_close_interest(
                netuid,
                who,
                &mut pos,
                &rates,
                &LongParamsStore::<T>::get(),
                required_locked,
            )?;
            let sellable_alpha = pos.collateral.saturating_sub(required_locked);
            let sellable_worth = Self::sale_value(netuid, sellable_alpha);
            let alpha_sold = if sellable_worth >= pos.lifted_tao {
                let alpha_sold =
                    Self::alpha_to_raise(netuid, sellable_alpha, sellable_worth, pos.lifted_tao);
                let (sold, paid) = pallet_subtensor::Pallet::<T>::lending_sell(
                    netuid,
                    AlphaBalance::from(alpha_sold),
                )?;
                ensure!(sold.to_u64() == alpha_sold, Error::<T>::CloseInsolvent);
                pallet_subtensor::Pallet::<T>::lending_deposit_tao(netuid, paid);
                pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
                    netuid,
                    AlphaBalance::from(pos.lifted_alpha),
                );
                alpha_sold
            } else {
                let paid_tao = if sellable_alpha > 0 {
                    let (sold, paid) = pallet_subtensor::Pallet::<T>::lending_sell(
                        netuid,
                        AlphaBalance::from(sellable_alpha),
                    )?;
                    ensure!(sold.to_u64() == sellable_alpha, Error::<T>::CloseInsolvent);
                    pallet_subtensor::Pallet::<T>::lending_deposit_tao(netuid, paid);
                    paid.to_u64()
                } else {
                    0
                };
                let tao_shortfall = pos.lifted_tao.saturating_sub(paid_tao);
                if tao_shortfall > 0 {
                    ensure!(
                        CurrencyOf::<T>::reducible_balance(
                            who,
                            Preservation::Preserve,
                            Fortitude::Polite,
                        )
                        .to_u64()
                            >= tao_shortfall,
                        Error::<T>::CloseInsolvent
                    );
                    pallet_subtensor::Pallet::<T>::lending_return_lift(
                        netuid,
                        who,
                        TaoBalance::from(tao_shortfall),
                        AlphaBalance::from(pos.lifted_alpha),
                    )
                    .map_err(|_| Error::<T>::CloseInsolvent)?;
                } else {
                    pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
                        netuid,
                        AlphaBalance::from(pos.lifted_alpha),
                    );
                }
                sellable_alpha
            };
            let left = pos.collateral.saturating_sub(alpha_sold);
            (interest, alpha_sold, left)
        } else {
            let interest = Self::settle_long_interest(
                netuid,
                who,
                &mut pos,
                &rates,
                &LongParamsStore::<T>::get(),
                true,
            );
            // The close is refused when all the locked alpha would sell for less than the
            // lifted TAO, by the swap's own simulation.
            let worth = Self::sale_value(netuid, pos.collateral);
            ensure!(worth >= pos.lifted_tao, Error::<T>::CloseInsolvent);
            // The alpha the pool formula gives for the lifted TAO, rounded up, in one sale
            // with no margin and no search. The pool must take all of it. What the sale pays
            // can be a few rao under the lifted TAO, by the rounding of the formula: that
            // still counts as paid, the rule of every sale of a long's alpha
            // (`Self::alpha_to_raise`). The short buy-back's safety margin is not applied.
            let alpha_sold = Self::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao);
            let left = pos.collateral.saturating_sub(alpha_sold);
            let (sold, paid) = pallet_subtensor::Pallet::<T>::lending_sell(
                netuid,
                AlphaBalance::from(alpha_sold),
            )?;
            ensure!(sold.to_u64() == alpha_sold, Error::<T>::CloseInsolvent);
            // The TAO the sale paid goes back into the pool: the lifted TAO is back.
            pallet_subtensor::Pallet::<T>::lending_deposit_tao(netuid, paid);
            pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
                netuid,
                AlphaBalance::from(pos.lifted_alpha),
            );
            (interest, alpha_sold, left)
        };
        Self::reduce_buy_long_locked_collateral(netuid, who, left);
        Self::return_collateral(netuid, who, &pos.hotkey, left, true)?;
        Self::lower_collateral_total(netuid, alpha_sold);
        pos.collateral = left;
        Self::retire_buy_long(netuid, who, &pos);
        Self::deposit_event(Event::BuyLongClosed {
            who: who.clone(),
            netuid,
            lifted_tao: pos.lifted_tao,
            alpha_sold,
            collateral_returned: left,
            interest_burned: interest.burned,
        });
        Ok(BuyLongClosed {
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest,
            alpha_sold,
            collateral_returned: left,
        })
    }

    /// Charges one buying long whose charge was just taken, and schedules its next
    /// charge or defaults it, as for a borrow. Returns whether it defaulted.
    pub(crate) fn charge_buy_long_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> bool {
        let Some(mut pos) = BuyLongPositions::<T>::get(netuid, who) else {
            return false;
        };
        if Self::is_dissolving(netuid) {
            // The dissolution settles this buying long.
            return false;
        }
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(
            netuid,
            who,
            &mut pos,
            &rates,
            &LongParamsStore::<T>::get(),
            true,
        );
        // A buying long with no locked alpha left (or past expiry) defaults atomically
        // without rolling back interest.
        if pos.collateral == 0 || Self::expiry_was_refused(Side::BuyLong, netuid, who, &pos, now) {
            let cause = if pos.collateral == 0 {
                DefaultCause::Charge
            } else {
                DefaultCause::Expiry
            };
            Self::default_buy_long(netuid, who, &pos, &interest, cause);
            return true;
        }
        pos.charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        Self::schedule_charge(Side::BuyLong, netuid, who, pos.charge_by);
        BuyLongPositions::<T>::insert(netuid, who, pos);
        false
    }

    /// Ends one expired buying long atomically: settles its accrued interest from its
    /// locked alpha, then defaults it. Expiry is unblockable: if stake return is refused
    /// by both the position hotkey and the owner hotkey, unlocked refund alpha is settled
    /// to TAO and any locked portion stays non-liquid (deposited to the pool reserve) so
    /// expiry can never be DoS'd or launder locked alpha into liquid TAO.
    pub(crate) fn expire_buy_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(
            netuid,
            who,
            &mut pos,
            &rates,
            &LongParamsStore::<T>::get(),
            true,
        );
        Self::default_buy_long(netuid, who, &pos, &interest, DefaultCause::Expiry);
    }

    /// Defaults a buying long whose accrued interest has just been settled: the pool keeps
    /// the locked alpha whose sale would pay the lifted TAO, or all of it, and gets the
    /// lifted alpha back; the rest goes back to the holder's stake. Nothing is taken from
    /// the holder: the holder never received the lifted TAO.
    ///
    /// Infallible: if neither the position hotkey nor the owner hotkey can take returned
    /// stake, any locked portion of `alpha_refunded` is deposited to the pool reserve
    /// (never converted to liquid TAO) and any unlocked portion is sold for TAO and paid
    /// to `who`.
    fn default_buy_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        interest: &LongInterest,
        cause: DefaultCause,
    ) {
        let worth = Self::sale_value(netuid, pos.collateral);
        let alpha_kept = Self::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao);
        let mut alpha_refunded = pos.collateral.saturating_sub(alpha_kept);
        let returned_ok = with_storage_layer(|| -> DispatchResult {
            Self::reduce_buy_long_locked_collateral(netuid, who, alpha_refunded);
            Self::return_collateral(netuid, who, &pos.hotkey, alpha_refunded, true)
        })
        .is_ok();
        if !returned_ok && alpha_refunded > 0 {
            let locked_mass = BuyLongLockedCollateral::<T>::get(netuid, who)
                .map(|(source, lock)| {
                    pallet_subtensor::Pallet::<T>::lending_roll_lock(who, netuid, &source, lock)
                        .locked_mass
                        .to_u64()
                })
                .unwrap_or(0);
            let locked_part = alpha_refunded.min(locked_mass);
            let unlocked_part = alpha_refunded.saturating_sub(locked_part);
            if locked_part > 0 {
                // Locked collateral must never be converted to liquid TAO when stake
                // return is refused.
                Self::reduce_buy_long_locked_collateral(netuid, who, 0);
                pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
                    netuid,
                    AlphaBalance::from(locked_part),
                );
            }
            if unlocked_part > 0 {
                let sale = with_storage_layer(|| {
                    pallet_subtensor::Pallet::<T>::lending_sell(
                        netuid,
                        AlphaBalance::from(unlocked_part),
                    )
                });
                let (sold, paid) =
                    sale.map_or((0, 0), |(sold, paid)| (sold.to_u64(), paid.to_u64()));
                if paid > 0 {
                    pallet_subtensor::Pallet::<T>::flow_out(netuid, paid.into());
                    if let Some(pot) = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
                    {
                        let _ = Self::pay(&pot, who, paid);
                    }
                }
                let unsold = unlocked_part.saturating_sub(sold);
                if unsold > 0 {
                    pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
                        netuid,
                        AlphaBalance::from(unsold),
                    );
                }
            }
            alpha_refunded = 0;
        }
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(pos.lifted_alpha.saturating_add(alpha_kept)),
        );
        Self::retire_buy_long(netuid, who, pos);
        let (lifted_tao, lifted_alpha) = (pos.lifted_tao, pos.lifted_alpha);
        let tao_burned = interest.burned;
        Self::deposit_event(match cause {
            DefaultCause::Charge => Event::BuyLongDefaulted {
                who: who.clone(),
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                tao_burned,
            },
            DefaultCause::Expiry => Event::BuyLongExpired {
                who: who.clone(),
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                tao_burned,
            },
        });
    }

    /// Removes every record of a buying long that ended, and takes its lifted TAO off the
    /// subnet's lift total and the alpha it still held off the collateral total. Moves no
    /// funds and no alpha.
    pub(crate) fn retire_buy_long(netuid: NetUid, who: &T::AccountId, pos: &LongOf<T>) {
        BuyLongPositions::<T>::remove(netuid, who);
        Self::dec_holder_hotkey_use(who, &pos.hotkey);
        if let Some((source, _)) = BuyLongLockedCollateral::<T>::take(netuid, who) {
            Self::reconcile_buy_long_locking_coldkey(netuid, who, &source);
        }
        Self::drop_position_records(Side::BuyLong, netuid, who, pos.charge_by, pos.opened_at);
        // As for a borrow: the hotkey leaves the holder's list of staking hotkeys if no
        // stake and no other open long keep it there.
        pallet_subtensor::Pallet::<T>::lending_release_staking_hotkey(who, &pos.hotkey);
        Self::lower_lift_total(netuid, pos.lifted_tao);
        Self::lower_collateral_total(netuid, pos.collateral);
        // Settle averages stay continuous for the trading subnet; only cleanup clears them.
        Self::drop_idle_debt_index(netuid);
    }

    /// The stand-in holder of a quote of an open: the pallet's own account. A quote names
    /// no caller.
    pub(crate) fn quote_pot(netuid: NetUid) -> T::AccountId {
        let pallet: T::AccountId = <T as Config>::PalletId::get().into_account_truncating();
        Self::buy_pot(&pallet, netuid, frame_system::Pallet::<T>::block_number())
    }
}
