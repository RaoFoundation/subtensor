//! Buying longs.
//!
//! The holder locks alpha. The pool lifts TAO the same way a borrow does, and this call
//! spends that TAO at once buying alpha from the same pool. The bought alpha is locked with
//! the holder's alpha. The holder never receives the TAO. The bought alpha comes back only
//! when the position ends.
//!
//! The product has its own switch, off until root turns it on. It shares the borrow's lift
//! cap, interest, duration and dissolution. Fill-ins are marked in `SPEC-longs.md`.

use frame_support::{dispatch::DispatchResult, ensure, storage::with_storage_layer, traits::Get};
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::traits::{AccountIdConversion, Hash};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    Config, Error, Event, HolderPositions, IsBuyLongingEnabled, LendingParamsStore,
    LongCollateralTotal, LongLiftTotal, Pallet,
    longs::{DefaultCause, LongOf},
    types::Side,
};

impl<T: Config> Pallet<T> {
    /// The account that holds the lifted TAO for the instant of the open, until the buy
    /// spends it. Nobody holds a key for it.
    fn buy_pot(who: &T::AccountId, netuid: NetUid, opened_at: BlockNumberFor<T>) -> T::AccountId {
        let seed = T::Hashing::hash_of(&(Side::BuyLong, who, netuid, opened_at));
        <T as Config>::PalletId::get().into_sub_account_truncating(seed)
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
        ensure!(
            IsBuyLongingEnabled::<T>::get(),
            Error::<T>::BuyLongingDisabled
        );
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(
            pallet_subtensor::Pallet::<T>::lending_in_emission_set(netuid),
            Error::<T>::SubnetNotInEmission
        );
        ensure!(
            !crate::BuyLongPositions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < T::MaxPositionsPerHolder::get() as usize,
            Error::<T>::TooManyPositions
        );
        // Cover is judged on the alpha the holder puts up, not on the alpha the buy will add.
        let lift = Self::check_lift(netuid, lifted_tao, collateral)?;
        ensure!(lift.is_covered_by(collateral), Error::<T>::CoverageNotMet);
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
        pallet_subtensor::Pallet::<T>::lending_take_stake(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(collateral),
        )
        .map_err(|_| Error::<T>::InsufficientStake)?;
        let pot = Self::buy_pot(who, netuid, now);
        pallet_subtensor::Pallet::<T>::lending_lift(
            netuid,
            &pot,
            TaoBalance::from(lifted_tao),
            AlphaBalance::from(lift.lifted_alpha),
        )?;
        // The buy pays the normal swap fee, like a holder's own trade.
        let bought = pallet_subtensor::Pallet::<T>::lending_buy_outstanding(
            netuid,
            &pot,
            TaoBalance::from(lifted_tao),
            false,
        )?
        .to_u64();
        ensure!(bought >= min_alpha_out, Error::<T>::SlippageExceeded);
        let locked = collateral.checked_add(bought).ok_or(Error::<T>::Overflow)?;

        let charge_at = Self::grid_block(now, now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).rates;
        let pos = LongOf::<T> {
            lifted_tao,
            lifted_alpha: lift.lifted_alpha,
            collateral: locked,
            hotkey: hotkey.clone(),
            opened_at: now,
            accrual: crate::types::LongAccrual { seen, remainder: 0 },
            charge_at,
        };
        crate::BuyLongPositions::<T>::insert(netuid, who, pos);
        Self::add_position_records(Side::BuyLong, netuid, who, charge_at, now)?;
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
            lifted_alpha: lift.lifted_alpha,
            collateral_locked: locked,
            alpha_bought: bought,
        });
        Ok(())
    }

    pub(crate) fn do_close_buy_long(who: &T::AccountId, netuid: NetUid) -> DispatchResult {
        with_storage_layer(|| Self::close_buy_long_in_layer(who, netuid))
    }

    fn close_buy_long_in_layer(who: &T::AccountId, netuid: NetUid) -> DispatchResult {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos =
            crate::BuyLongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let rates = Self::rate_sums(netuid, now, &lending);
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, &lending);
        let worth = Self::sale_value(netuid, pos.collateral);
        let alpha_sold = Self::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao);
        let (sold, paid) =
            pallet_subtensor::Pallet::<T>::lending_sell(netuid, AlphaBalance::from(alpha_sold))
                .unwrap_or((AlphaBalance::ZERO, TaoBalance::ZERO));
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(alpha_sold.saturating_sub(sold.to_u64())),
        );
        let paid = paid.to_u64();
        // No dust allowance. A sale that does not raise the lifted TAO is refused.
        // The short buy-back's safety margin is not applied to this sale.
        ensure!(paid >= pos.lifted_tao, Error::<T>::CloseInsolvent);
        pallet_subtensor::Pallet::<T>::lending_deposit_tao(netuid, TaoBalance::from(paid));
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(pos.lifted_alpha),
        );
        let left = pos.collateral.saturating_sub(alpha_sold);
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(left),
        );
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
        Ok(())
    }

    pub(crate) fn charge_buy_long_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &crate::params::LendingParams,
    ) -> bool {
        let Some(mut pos) = crate::BuyLongPositions::<T>::get(netuid, who) else {
            return false;
        };
        if Self::is_dissolving(netuid) {
            return false;
        }
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, lending);
        if pos.collateral == 0 {
            Self::default_buy_long(netuid, who, &pos, &interest, DefaultCause::Charge);
            return true;
        }
        pos.charge_at = Self::grid_block(pos.opened_at, now, lending.charge_interval_blocks);
        Self::schedule_charge(Side::BuyLong, netuid, who, pos.charge_at);
        crate::BuyLongPositions::<T>::insert(netuid, who, pos);
        false
    }

    pub(crate) fn expire_buy_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        now: BlockNumberFor<T>,
        lending: &crate::params::LendingParams,
    ) {
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, lending);
        Self::default_buy_long(netuid, who, &pos, &interest, DefaultCause::Expiry);
    }

    fn default_buy_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        interest: &crate::longs::LongInterest,
        cause: DefaultCause,
    ) {
        let worth = Self::sale_value(netuid, pos.collateral);
        let alpha_kept = Self::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao);
        let alpha_refunded = pos.collateral.saturating_sub(alpha_kept);
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(alpha_refunded),
        );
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

    pub(crate) fn retire_buy_long(netuid: NetUid, who: &T::AccountId, pos: &LongOf<T>) {
        crate::BuyLongPositions::<T>::remove(netuid, who);
        Self::drop_position_records(Side::BuyLong, netuid, who, pos.charge_at, pos.opened_at);
        Self::lower_lift_total(netuid, pos.lifted_tao);
        Self::lower_collateral_total(netuid, pos.collateral);
        Self::drop_idle_debt_index(netuid);
    }
}
