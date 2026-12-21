//! Custody accounts and the TAO operations of the pallet.
//!
//! Every short has its own custody account, a sub-account of the pallet id derived from a
//! hash of the side, the holder, the subnet and the opening block. It holds the short's
//! collateral and proceeds, and the TAO a lift-funded short lifted out of the pool, and
//! nothing else moves through it. Nobody holds a key for it. The collateral of a short
//! opened with root stake stays on that stake (`root_collateral`): its custody holds the
//! proceeds and the lifted TAO alone.
//!
//! A long locks no TAO, so it has no custody account. Its alpha (its collateral and its
//! lifted alpha) is not a balance of any account: the chain keeps alpha as stake or as pool
//! reserve, and this alpha is neither. It is the long's own books, counted in the subnet's
//! alpha outside the pool (`pallet_subtensor::staking::lending`).
//!
//! The operations here cannot fail. They take what the source account has, never more, and
//! report the amount that moved, so a caller's books follow the amount read. An amount that
//! cannot be credited (below the existential deposit, into an account that does not exist)
//! is burned, as the chain burns any such dust. The paths that must not fail (the scheduled
//! charge, a default, an expiry, a dissolution settlement and the coldkey-swap re-key) use
//! only these.

use frame_support::traits::{
    Get, Imbalance,
    tokens::{
        Fortitude, Precision, Preservation,
        fungible::{Balanced, Inspect},
    },
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::coinbase::tao::CreditOf;
use sp_runtime::traits::{AccountIdConversion, Hash};
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    Config, Error, Pallet,
    types::{Position, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

impl<T: Config> Pallet<T> {
    /// The custody account of the short `who` opened on `netuid` at `opened_at`. The seed is
    /// hashed first: the sub-account keeps only the leading bytes of its seed, and the hash
    /// puts the side, the holder, the subnet and the block in all of them.
    #[must_use]
    pub fn custody_of(
        who: &T::AccountId,
        netuid: NetUid,
        opened_at: BlockNumberFor<T>,
    ) -> T::AccountId {
        let seed = T::Hashing::hash_of(&(Side::Short, who, netuid, opened_at));
        <T as Config>::PalletId::get().into_sub_account_truncating(seed)
    }

    /// The custody account of the open short of `who` on `netuid`, if there is one.
    #[must_use]
    pub fn custody_account(who: &T::AccountId, netuid: NetUid) -> Option<T::AccountId> {
        crate::Positions::<T>::get(netuid, who)
            .map(|pos| Self::custody_of(who, netuid, pos.opened_at))
    }

    /// All the TAO of `who`, the existential deposit included, in rao.
    #[must_use]
    pub fn balance(who: &T::AccountId) -> u64 {
        CurrencyOf::<T>::reducible_balance(who, Preservation::Expendable, Fortitude::Polite)
            .to_u64()
    }

    /// Takes up to `amount` rao out of `from`. Never fails: an account that holds less gives
    /// what it holds.
    fn take(from: &T::AccountId, amount: u64) -> CreditOf<T> {
        CurrencyOf::<T>::withdraw(
            from,
            TaoBalance::from(amount),
            Precision::BestEffort,
            Preservation::Expendable,
            Fortitude::Force,
        )
        .unwrap_or_else(|_| CreditOf::<T>::zero())
    }

    /// Destroys up to `amount` rao of `from` under Subtensor's global
    /// [`pallet_subtensor::TaoRemovalMode`]: the TAO leaves the account (and, in recycle
    /// mode, Subtensor total issuance); no account or pool is credited. Returns the
    /// amount removed.
    pub(crate) fn burn(from: &T::AccountId, amount: u64) -> u64 {
        if amount == 0 {
            return 0;
        }
        let credit = Self::take(from, amount);
        let burned = credit.peek().to_u64();
        pallet_subtensor::Pallet::<T>::recycle_or_burn_credit(credit);
        burned
    }

    /// Destroys exactly `amount` rao of `from` while preserving the account, failing with
    /// `InsufficientBalance` if `from` does not hold enough reducible balance.
    pub(crate) fn burn_exact(
        from: &T::AccountId,
        amount: u64,
    ) -> frame_support::dispatch::DispatchResult {
        if amount == 0 {
            return Ok(());
        }
        let credit = CurrencyOf::<T>::withdraw(
            from,
            TaoBalance::from(amount),
            Precision::Exact,
            Preservation::Preserve,
            Fortitude::Polite,
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        pallet_subtensor::Pallet::<T>::recycle_or_burn_credit(credit);
        Ok(())
    }

    /// Credits `credit` to `to`. Returns the amount `to` received: all of it, or nothing if
    /// it cannot be credited, in which case it is burned.
    fn give(to: &T::AccountId, credit: CreditOf<T>) -> u64 {
        let amount = credit.peek().to_u64();
        if amount == 0 {
            return 0;
        }
        match CurrencyOf::<T>::resolve(to, credit) {
            Ok(()) => amount,
            Err(credit) => {
                pallet_subtensor::Pallet::<T>::recycle_or_burn_credit(credit);
                0
            }
        }
    }

    /// Moves up to `amount` rao from `from` to `to`. Returns the amount `to` received. What
    /// left `from` and could not be credited to `to` is burned.
    pub(crate) fn pay(from: &T::AccountId, to: &T::AccountId, amount: u64) -> u64 {
        if amount == 0 {
            return 0;
        }
        Self::give(to, Self::take(from, amount))
    }

    /// Moves everything `from` holds to `to`. Returns the amount `to` received.
    pub(crate) fn sweep(from: &T::AccountId, to: &T::AccountId) -> u64 {
        Self::pay(from, to, Self::balance(from))
    }

    /// Empties `from` in one withdrawal: up to `first` rao go to `first_to` and all the rest
    /// to `rest_to`. Returns what each received. With no `first_to`, everything goes to
    /// `rest_to`.
    ///
    /// The two parts leave `from` together, so neither is ever a remainder below the
    /// existential deposit in `from`: what `from` held is what the two parts add up to.
    pub(crate) fn pay_out(
        from: &T::AccountId,
        first_to: Option<&T::AccountId>,
        first: u64,
        rest_to: &T::AccountId,
    ) -> (u64, u64) {
        let all = Self::take(from, Self::balance(from));
        match first_to {
            Some(first_to) => {
                let (first, rest) = all.split(TaoBalance::from(first));
                (Self::give(first_to, first), Self::give(rest_to, rest))
            }
            None => (0, Self::give(rest_to, all)),
        }
    }

    /// Writes the books of `pos` down to what its custody holds: collateral first, then the
    /// proceeds, then the lifted TAO. Custody can
    /// hold less than the books only when a burn left it below the existential deposit and
    /// the chain removed that dust. Returns `(proceeds, lifted_tao)` written off, which the
    /// caller takes out of the subnet's proceeds total and short lift total. The collateral
    /// of a `root_backed` short is locked root stake, not custody, and is not written down
    /// here (`root_collateral`).
    pub(crate) fn follow_custody(
        pos: &mut Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
        root_backed: bool,
    ) -> (u64, u64) {
        let held = Self::balance(custody);
        let mut missing = pos.custody_tao(root_backed).saturating_sub(held);
        let from_collateral = if root_backed {
            0
        } else {
            missing.min(pos.collateral)
        };
        pos.collateral = pos.collateral.saturating_sub(from_collateral);
        missing = missing.saturating_sub(from_collateral);
        let from_proceeds = missing.min(pos.proceeds);
        pos.proceeds = pos.proceeds.saturating_sub(from_proceeds);
        missing = missing.saturating_sub(from_proceeds);
        let from_lift = missing.min(pos.lifted_tao);
        pos.lifted_tao = pos.lifted_tao.saturating_sub(from_lift);
        (from_proceeds, from_lift)
    }
}
