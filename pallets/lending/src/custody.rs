//! Custody accounts and the TAO operations of the pallet.
//!
//! Every position has its own custody account, a sub-account of the pallet id derived from a
//! hash of the side, the holder, the subnet and the opening block. The custody of a short
//! holds its collateral and proceeds; the custody of a long holds its interest balance.
//! Nothing else moves through it. Nobody holds a key for it.
//!
//! The alpha of a long (its collateral and its lifted alpha) is not a balance of any account:
//! the chain keeps alpha as stake or as pool reserve, and this alpha is neither. It is the
//! long's own books, counted in the subnet's alpha outside the pool
//! (`pallet_subtensor::staking::lending`).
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
    Config, Pallet,
    types::{LongPosition, Position, Side},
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
        Self::side_custody_of(Side::Short, who, netuid, opened_at)
    }

    /// The custody account of the long `who` opened on `netuid` at `opened_at`: the same
    /// derivation as [`Self::custody_of`], with the other side in the seed.
    #[must_use]
    pub fn long_custody_of(
        who: &T::AccountId,
        netuid: NetUid,
        opened_at: BlockNumberFor<T>,
    ) -> T::AccountId {
        Self::side_custody_of(Side::Long, who, netuid, opened_at)
    }

    fn side_custody_of(
        side: Side,
        who: &T::AccountId,
        netuid: NetUid,
        opened_at: BlockNumberFor<T>,
    ) -> T::AccountId {
        let seed = T::Hashing::hash_of(&(side, who, netuid, opened_at));
        <T as Config>::PalletId::get().into_sub_account_truncating(seed)
    }

    /// The custody account of the open short of `who` on `netuid`, if there is one.
    #[must_use]
    pub fn custody_account(who: &T::AccountId, netuid: NetUid) -> Option<T::AccountId> {
        crate::Positions::<T>::get(netuid, who)
            .map(|pos| Self::custody_of(who, netuid, pos.opened_at))
    }

    /// The custody account of the open long of `who` on `netuid`, if there is one.
    #[must_use]
    pub fn long_custody_account(who: &T::AccountId, netuid: NetUid) -> Option<T::AccountId> {
        crate::LongPositions::<T>::get(netuid, who)
            .map(|pos| Self::long_custody_of(who, netuid, pos.opened_at))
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

    /// Burns up to `amount` rao of `from`: the TAO leaves the account and total issuance, and
    /// no account or pool is credited. Returns the amount burned.
    pub(crate) fn burn(from: &T::AccountId, amount: u64) -> u64 {
        if amount == 0 {
            return 0;
        }
        let credit = Self::take(from, amount);
        let burned = credit.peek().to_u64();
        pallet_subtensor::Pallet::<T>::recycle_credit(credit);
        burned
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
                pallet_subtensor::Pallet::<T>::recycle_credit(credit);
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

    /// Writes the books of `pos` down to what its custody holds, collateral first. Custody can
    /// hold less than the books only when a burn left it below the existential deposit and
    /// the chain removed that dust. Returns the proceeds written off, which the caller takes
    /// out of the subnet's proceeds total.
    pub(crate) fn follow_custody(
        pos: &mut Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) -> u64 {
        let held = Self::balance(custody);
        let books = pos.collateral.saturating_add(pos.proceeds);
        let mut missing = books.saturating_sub(held);
        let from_collateral = missing.min(pos.collateral);
        pos.collateral = pos.collateral.saturating_sub(from_collateral);
        missing = missing.saturating_sub(from_collateral);
        let from_proceeds = missing.min(pos.proceeds);
        pos.proceeds = pos.proceeds.saturating_sub(from_proceeds);
        from_proceeds
    }

    /// Writes the interest balance of `pos` down to what its custody holds. Custody can hold
    /// less than the books only when a burn left it below the existential deposit and the
    /// chain removed that dust.
    pub(crate) fn follow_long_custody(
        pos: &mut LongPosition<T::AccountId, BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) {
        pos.interest = pos.interest.min(Self::balance(custody));
    }
}
