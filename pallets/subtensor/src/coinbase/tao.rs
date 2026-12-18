/// This file contains all critical operations with TAO and Alpha:
///
///   - Minting, burning, recycling, and transferring
///   - Reading colkey TAO balances
///   - Access to subnet TAO reserves
///
use frame_support::traits::{
    Imbalance, LockableCurrency, WithdrawReasons,
    fungible::Mutate,
    tokens::{
        Fortitude, Precision, Preservation,
        fungible::{Balanced, Credit, Inspect},
    },
};
use sp_runtime::traits::AccountIdConversion;
use sp_runtime::{DispatchError, DispatchResult};
use subtensor_runtime_common::{NetUid, TaoBalance};

use super::*;

pub type BalanceOf<T> =
    <<T as Config>::Currency as fungible::Inspect<<T as frame_system::Config>::AccountId>>::Balance;

pub type CreditOf<T> = Credit<<T as frame_system::Config>::AccountId, <T as Config>::Currency>;

pub const MAX_TAO_ISSUANCE: u64 = 21_000_000_000_000_000_u64;

/// Balances lock id for TAO locked during network registration.
const TAO_REGISTRATION_LOCK_PREFIX: [u8; 4] = *b"rglk";

impl<T: Config> Pallet<T> {
    /// Returns Subnet TAO reserve using SubnetTAO map.
    /// Do not use subnet account balance because it may also contain
    /// locked TAO.
    pub fn get_subnet_tao(netuid: NetUid) -> TaoBalance {
        SubnetTAO::<T>::get(netuid)
    }

    /// Internal function that transfers TAO and allows the origin account to be reaped.
    ///
    /// Dust collection is handled by the runtime's Balances `DustRemoval` implementation.
    fn transfer_allow_death_update_ti(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        <T as pallet::Config>::Currency::transfer(
            origin_coldkey,
            destination_coldkey,
            amount,
            Preservation::Expendable,
        )?;

        Ok(())
    }

    /// Transfer TAO from one coldkey account to another.
    ///
    /// This is a plain transfer and may reap the origin account if `amount` reduces
    /// its balance below the existential deposit (ED).    
    pub fn transfer_tao(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        // Get full balance including ED
        let max_transferrable = Self::get_coldkey_balance(origin_coldkey);
        ensure!(
            amount <= max_transferrable,
            Error::<T>::InsufficientTaoBalance
        );

        Self::transfer_allow_death_update_ti(origin_coldkey, destination_coldkey, amount)
    }

    /// Transfer TAO from one coldkey account to another while preserving the
    /// origin account above the existential deposit (keep-alive).
    pub fn transfer_tao_keep_alive(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        let max_transferrable = Self::get_keep_alive_balance(origin_coldkey);
        ensure!(
            amount <= max_transferrable,
            Error::<T>::InsufficientTaoBalance
        );

        <T as pallet::Config>::Currency::transfer(
            origin_coldkey,
            destination_coldkey,
            amount,
            Preservation::Preserve,
        )?;

        Ok(())
    }

    /// Transfer all transferable TAO from `origin_coldkey` to `destination_coldkey`,
    /// allowing the origin account to be reaped.
    ///
    /// # Arguments
    /// * `origin_coldkey`: Source account.
    /// * `destination_coldkey`: Destination account.
    ///
    /// # Returns
    /// DispatchResult of the operation.
    ///
    /// # Errors
    /// * Any error returned by the underlying currency transfer.
    pub fn transfer_all_tao_and_kill(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
    ) -> DispatchResult {
        let amount_to_transfer = <T as pallet::Config>::Currency::reducible_balance(
            origin_coldkey,
            Preservation::Expendable,
            Fortitude::Polite,
        );

        if !amount_to_transfer.is_zero() {
            Self::transfer_allow_death_update_ti(
                origin_coldkey,
                destination_coldkey,
                amount_to_transfer,
            )?;
        }

        Ok(())
    }

    /// Transfer TAO from a coldkey account for staking.
    ///
    /// If transferring the full `amount` would reap the origin account, this
    /// function leaves the existential deposit (ED) in place and transfers less.
    ///
    /// # Arguments
    /// * `netuid`: Subnet identifier.
    /// * `origin_coldkey`: Account to transfer TAO from.
    /// * `destination_coldkey`: Account to transfer TAO to.
    /// * `amount`: Requested amount to transfer.
    ///
    /// # Returns
    /// Returns the actual amount transferred.
    ///
    /// # Errors
    /// Returns [`Error::<T>::InsufficientTaoBalance`] if no positive amount can be
    /// transferred while preserving the origin account.
    ///
    /// Propagates any other transfer error from the underlying currency.
    pub fn transfer_tao_to_subnet(
        netuid: NetUid,
        origin_coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        if amount.is_zero() {
            return Ok(0.into());
        }

        let subnet_account: T::AccountId =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;

        let max_preserving_amount = <T as Config>::Currency::reducible_balance(
            origin_coldkey,
            Preservation::Preserve,
            Fortitude::Polite,
        );

        let amount_to_transfer = amount.min(max_preserving_amount);

        ensure!(
            !amount_to_transfer.is_zero(),
            Error::<T>::InsufficientTaoBalance
        );

        <T as Config>::Currency::transfer(
            origin_coldkey,
            &subnet_account,
            amount_to_transfer,
            Preservation::Preserve,
        )?;

        Ok(amount_to_transfer)
    }

    /// Move unstaked TAO from subnet account to coldkey.
    pub fn transfer_tao_from_subnet(
        netuid: NetUid,
        coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        let subnet_account: T::AccountId =
            Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
        Self::transfer_tao(&subnet_account, coldkey, amount)
    }

    /// Legacy path: move TAO to the `burntnsr` account without changing either
    /// issuance ledger. Kept only for the historical `migrate_alpha_v2` flush —
    /// live removals must use [`Self::recycle_or_burn_tao`].
    pub fn burn_tao(coldkey: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        let burn_address: T::AccountId = T::BurnAccountId::get().into_account_truncating();
        Self::transfer_tao(coldkey, &burn_address, amount)?;
        Ok(())
    }

    /// Destroy `amount` of TAO from `coldkey` under the global [`TaoRemovalMode`].
    ///
    /// Always lowers Balances total issuance (withdraw + drop). Under
    /// [`TaoRemovalMode::Recycle`] also lowers [`TotalIssuance`] so the coins can be
    /// re-minted; under [`TaoRemovalMode::Burn`] leaves [`TotalIssuance`] alone so the
    /// emission schedule keeps counting them as issued. Does not allow the account to
    /// drop below ED. Counts each rao once into the burn/recycle totals.
    pub fn recycle_or_burn_tao(coldkey: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        // Ensure that the coldkey doesn't drop below ED
        let max_preserving_amount = <T as Config>::Currency::reducible_balance(
            coldkey,
            Preservation::Preserve,
            Fortitude::Polite,
        );
        ensure!(
            amount <= max_preserving_amount,
            Error::<T>::InsufficientTaoBalance
        );

        let credit = <T as Config>::Currency::withdraw(
            coldkey,
            amount,
            Precision::Exact,
            Preservation::Expendable,
            Fortitude::Force,
        )
        .map_err(|_| Error::<T>::BalanceWithdrawalError)?;
        Self::recycle_or_burn_credit(credit);
        Ok(())
    }

    /// Legacy alias for [`Self::recycle_or_burn_tao`]. Prefer the new name at call sites.
    pub fn recycle_tao(coldkey: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        Self::recycle_or_burn_tao(coldkey, amount)
    }

    /// Record a TAO removal whose Balances issuance drop is already committed (credit /
    /// imbalance about to be dropped, or already dropped). Under recycle mode also lowers
    /// [`TotalIssuance`]. Counts each rao once — callers that already went through this
    /// helper must not also route the same amount through another removal path.
    pub fn note_tao_removal(amount: TaoBalance) {
        if amount.is_zero() {
            return;
        }
        match RemovalMode::<T>::get() {
            TaoRemovalMode::Recycle => {
                TotalIssuance::<T>::mutate(|total| {
                    *total = total.saturating_sub(amount);
                });
                TotalTaoRecycled::<T>::mutate(|total| {
                    *total = total.saturating_add(amount);
                });
                TaoRecycledThisBlock::<T>::mutate(|total| {
                    *total = total.saturating_add(amount);
                });
            }
            TaoRemovalMode::Burn => {
                // Balances issuance already fell (or falls when the caller drops the
                // credit); Subtensor TI stays put.
                TotalTaoBurned::<T>::mutate(|total| {
                    *total = total.saturating_add(amount);
                });
                TaoBurnedThisBlock::<T>::mutate(|total| {
                    *total = total.saturating_add(amount);
                });
            }
        }
    }

    /// Apply [`TaoRemovalMode`] to an already-withdrawn credit (Balances issuance falls
    /// when the credit is dropped).
    pub fn recycle_or_burn_credit(credit: CreditOf<T>) {
        let amount = credit.peek();
        Self::note_tao_removal(amount);
        drop(credit);
    }

    /// Roll current-block burn/recycle accumulators into the last-block counters and
    /// zero the current-block slots. Called once from `on_initialize`.
    pub(crate) fn roll_tao_removal_block_counters() -> Weight {
        let burned = TaoBurnedThisBlock::<T>::take();
        let recycled = TaoRecycledThisBlock::<T>::take();
        TaoBurnedLastBlock::<T>::put(burned);
        TaoRecycledLastBlock::<T>::put(recycled);
        T::DbWeight::get().reads_writes(2, 4)
    }

    /// Root-only setter for [`RemovalMode`]. Emits [`Event::TaoRemovalModeSet`].
    pub fn set_tao_removal_mode(mode: TaoRemovalMode) -> DispatchResult {
        RemovalMode::<T>::put(mode);
        Self::deposit_event(Event::TaoRemovalModeSet { mode });
        Ok(())
    }

    /// `TotalIssuance == Balances::total_issuance + TotalTaoBurned + IssuanceAccountingGap`.
    pub fn issuance_accounting_holds() -> bool {
        let balances = i128::from(u64::from(<T as Config>::Currency::total_issuance()));
        let burned = i128::from(u64::from(TotalTaoBurned::<T>::get()));
        let gap = IssuanceAccountingGap::<T>::get();
        let expected = balances.saturating_add(burned).saturating_add(gap);
        i128::from(u64::from(TotalIssuance::<T>::get())) == expected
    }

    pub fn can_remove_balance_from_coldkey_account(
        coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> bool {
        amount <= Self::get_coldkey_balance(coldkey)
    }

    /// Returns the full coldkey balance including existential deposit
    pub fn get_coldkey_balance(coldkey: &T::AccountId) -> BalanceOf<T> {
        <T as Config>::Currency::reducible_balance(
            coldkey,
            Preservation::Expendable,
            Fortitude::Polite,
        )
    }

    /// Returns the balance that can be transfered without killing account
    pub fn get_keep_alive_balance(coldkey: &T::AccountId) -> BalanceOf<T> {
        <T as Config>::Currency::reducible_balance(
            coldkey,
            Preservation::Preserve,
            Fortitude::Polite,
        )
    }

    /// Create TAO and return the imbalance.
    ///
    /// The mint workflow is following:
    ///   1. mint_tao in block_emission
    ///   2. spend_tao in run_coinbase (distribute to subnets)
    ///   3. None should be left, so recycle_or_burn the remainder via recycle_or_burn_credit
    pub fn mint_tao(amount: BalanceOf<T>) -> CreditOf<T> {
        // Cap against the higher of Subtensor TotalIssuance and Balances total issuance:
        // burn mode lowers Balances without lowering Subtensor TI (so burns never open
        // mint headroom), while Balances issuance still prevents exceeding the 21M cap
        // if Balances is ever ahead of Subtensor TI.
        let current_issuance =
            TotalIssuance::<T>::get().max(<T as Config>::Currency::total_issuance());

        let remaining_issuance =
            TaoBalance::from(MAX_TAO_ISSUANCE).saturating_sub(current_issuance);
        let amount_to_issue = amount.min(remaining_issuance);

        // Increase subtensor pallet total issuance
        TotalIssuance::<T>::mutate(|total| {
            *total = total.saturating_add(amount_to_issue);
        });

        <T as Config>::Currency::issue(amount_to_issue)
    }

    /// Spend part of the imbalance
    /// The part parameter is the balance itself that will be credited to the coldkey
    /// Return the remaining credit or error
    pub fn spend_tao(
        coldkey: &T::AccountId,
        credit: CreditOf<T>,
        part: BalanceOf<T>,
    ) -> Result<CreditOf<T>, CreditOf<T>> {
        // Reject overspending.
        if credit.peek() < part {
            return Err(credit);
        }

        let (to_spend, remainder) = credit.split(part);

        match <T as Config>::Currency::resolve(coldkey, to_spend) {
            Ok(()) => Ok(remainder),
            Err(unresolved_to_spend) => Err(unresolved_to_spend.merge(remainder)),
        }
    }

    /// Withdraw TAO from an account into a fresh credit.
    ///
    /// This is useful when a previous `spend_tao` resolve must be undone without
    /// changing total issuance.
    pub fn withdraw_tao_as_credit(
        coldkey: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> Result<CreditOf<T>, DispatchError> {
        let credit = <T as Config>::Currency::withdraw(
            coldkey,
            amount,
            Precision::Exact,
            Preservation::Expendable,
            Fortitude::Polite,
        )?;

        Ok(credit)
    }

    /// Finalizes the unused part of the minted TAO under [`TaoRemovalMode`].
    pub fn recycle_credit(credit: CreditOf<T>) {
        let amount = credit.peek();
        if !amount.is_zero() {
            log::debug!(
                "recycle_or_burn_credit received non-zero credit ({amount}); mode={:?}",
                RemovalMode::<T>::get(),
            );
        }
        Self::recycle_or_burn_credit(credit);
    }

    pub fn get_total_issuance() -> TaoBalance {
        TotalIssuance::<T>::get()
    }

    fn get_network_registration_lock_identifier(lock_id: u32) -> [u8; 8] {
        let mut id: frame_support::traits::LockIdentifier = [0; 8];
        id[..4].copy_from_slice(&TAO_REGISTRATION_LOCK_PREFIX);
        id[4..8].copy_from_slice(&lock_id.to_le_bytes());
        id
    }

    /// A distinct, non-signing account per queue entry; unrelated holds/locks on
    /// the registrant cannot spend or collateralize these funds.
    pub fn network_registration_escrow_account(lock_id: u32) -> T::AccountId {
        T::SubtensorPalletId::get().into_sub_account_truncating((*b"rges", lock_id))
    }

    pub fn escrow_network_registration_cost(
        coldkey: &T::AccountId,
        amount: TaoBalance,
        lock_id: u32,
    ) -> DispatchResult {
        ensure!(
            !NetworkRegistrationEscrow::<T>::contains_key(lock_id),
            Error::<T>::BalanceWithdrawalError
        );
        let escrow = Self::network_registration_escrow_account(lock_id);
        ensure!(&escrow != coldkey, Error::<T>::CannotUseSystemAccount);
        let paid =
            <T as Config>::Currency::transfer(coldkey, &escrow, amount, Preservation::Preserve)?;
        ensure!(paid == amount, Error::<T>::CannotAffordLockCost);
        NetworkRegistrationEscrow::<T>::insert(lock_id, (coldkey.clone(), amount));
        Ok(())
    }

    /// Pay exactly the snapshotted price. Legacy locks are released only within
    /// the caller's storage transaction, so a failed payment restores the lock.
    pub fn pay_network_registration_cost(
        coldkey: &T::AccountId,
        netuid: NetUid,
        amount: TaoBalance,
        lock_id: Option<u32>,
    ) -> Result<TaoBalance, DispatchError> {
        if let Some(id) = lock_id {
            if let Some((owner, reserved)) = NetworkRegistrationEscrow::<T>::get(id) {
                ensure!(
                    owner == *coldkey && reserved == amount,
                    Error::<T>::BalanceWithdrawalError
                );
                let destination =
                    Self::get_subnet_account_id(netuid).ok_or(Error::<T>::SubnetNotExists)?;
                let paid = <T as Config>::Currency::transfer(
                    &Self::network_registration_escrow_account(id),
                    &destination,
                    amount,
                    Preservation::Expendable,
                )?;
                ensure!(paid == amount, Error::<T>::CannotAffordLockCost);
                NetworkRegistrationEscrow::<T>::remove(id);
                return Ok(paid);
            }
            Self::unlock_network_registration_cost(coldkey, id)?;
        }
        let paid = Self::transfer_tao_to_subnet(netuid, coldkey, amount)?;
        ensure!(paid == amount, Error::<T>::CannotAffordLockCost);
        Ok(paid)
    }

    #[frame_support::transactional]
    pub fn refund_network_registration_cost(
        coldkey: &T::AccountId,
        lock_id: u32,
    ) -> DispatchResult {
        if let Some((owner, amount)) = NetworkRegistrationEscrow::<T>::get(lock_id) {
            ensure!(owner == *coldkey, Error::<T>::BalanceWithdrawalError);
            let refunded = <T as Config>::Currency::transfer(
                &Self::network_registration_escrow_account(lock_id),
                coldkey,
                amount,
                Preservation::Expendable,
            )?;
            ensure!(refunded == amount, Error::<T>::BalanceWithdrawalError);
            NetworkRegistrationEscrow::<T>::remove(lock_id);
        } else {
            Self::unlock_network_registration_cost(coldkey, lock_id)?;
        }
        Ok(())
    }

    pub fn lock_network_registration_cost(
        coldkey: &T::AccountId,
        amount: BalanceOf<T>,
        lock_id: u32,
    ) -> DispatchResult {
        ensure!(
            Self::can_remove_balance_from_coldkey_account(coldkey, amount),
            Error::<T>::InsufficientTaoBalance
        );

        let identifier = Self::get_network_registration_lock_identifier(lock_id);

        <<T as Config>::Currency as LockableCurrency<<T as frame_system::Config>::AccountId>>::set_lock(
            identifier,
            coldkey,
            amount,
            WithdrawReasons::all(),
        );

        Ok(())
    }

    pub fn unlock_network_registration_cost(
        coldkey: &T::AccountId,
        lock_id: u32,
    ) -> DispatchResult {
        let identifier = Self::get_network_registration_lock_identifier(lock_id);
        <<T as Config>::Currency as LockableCurrency<<T as frame_system::Config>::AccountId>>::remove_lock(
            identifier,
            coldkey,
        );

        Ok(())
    }
}
