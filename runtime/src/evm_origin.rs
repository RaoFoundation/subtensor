//! Native-to-EVM origin with permanent Hashed ownership for protected aliases.
//!
//! `EnsureAddressTruncated` treats a 32-byte AccountId as the EVM address of
//! its first 20 bytes. A small-order Ed25519 encoding can have a zero prefix
//! and would otherwise be accepted as `address(0)` for `evm.call` / `evm.withdraw`.
//!
//! A registered Hashed binds its truncated alias to the complete 32-byte account.
//! A different legacy key with the same 20-byte prefix must never control it.
//! Ethereum ECDSA authorization is also disabled for every bound alias.
//! During the EC freeze, classical EVM execution keeps fund-neutral work but
//! cannot move native value or dispatch calls outside the native freeze allowlist.

use codec::MaxEncodedLen;
use frame_support::{
    dispatch::DispatchResult,
    ensure,
    traits::{Currency, ExistenceRequirement},
    weights::Weight,
};
use frame_system::RawOrigin;
use pallet_evm::{AddressMapping, EnsureAddressOrigin};
use sp_core::H160;
use sp_runtime::{
    AccountId32, DispatchError,
    traits::{BlakeTwo256, Zero},
    transaction_validity::{InvalidTransaction, TransactionValidityError},
};

/// Preserve legacy withdrawal execution pricing while retaining the additional
/// Balances-transfer proof envelope. Frontier separately meters alias lookups;
/// native withdrawal receives a fee-only compatibility discount for those reads.
pub struct EvmWeights;

impl pallet_evm::weights::WeightInfo for EvmWeights {
    fn withdraw() -> Weight {
        <pallet_evm::weights::SubstrateWeight<crate::Runtime> as pallet_evm::weights::WeightInfo>::withdraw()
            .saturating_add(pallet_subtensor::staking::fee_preserving_additional_work(<<crate::Runtime as pallet_balances::Config>::WeightInfo as pallet_balances::WeightInfo>::transfer_allow_death()
                .max(<<crate::Runtime as pallet_balances::Config>::WeightInfo as pallet_balances::WeightInfo>::transfer_all())))
    }

    fn deposit() -> Weight {
        <<crate::Runtime as pallet_balances::Config>::WeightInfo as pallet_balances::WeightInfo>::transfer_keep_alive()
            .max(<<crate::Runtime as pallet_balances::Config>::WeightInfo as pallet_balances::WeightInfo>::transfer_all())
    }
}

/// The full account is authoritative; the truncated alias is only an EVM address.
pub fn hashed_owner(address: &H160) -> Option<AccountId32> {
    // Bindings are permanent, including when new registrations are disabled.
    // Neither build flags nor HashedEnabled may restore the legacy mapping or
    // classical signing authority over an already registered account.
    pallet_hashed_accounts::EvmAliases::<crate::Runtime>::get(address.0)
}

/// A protected alias shares its Hashed's balance and precompile identity.
/// EVM nonces stay independent of native signing nonces.
/// Existing unprotected EVM addresses retain their historical hashed mapping.
pub struct HashedAddressMapping;

impl AddressMapping<AccountId32> for HashedAddressMapping {
    fn extra_read_weight() -> Weight {
        // Alias lookup plus the worst-case separate nonce account proof. The
        // two System account reads are already charged by account_basic; only
        // their distinct proofs are additional when an alias shares a balance.
        let nonce_proof = 16
            + 32
            + frame_system::AccountInfo::<
                crate::Nonce,
                pallet_balances::AccountData<crate::TaoBalance>,
            >::max_encoded_len() as u64;
        <crate::Runtime as frame_system::Config>::DbWeight::get()
            .reads(1)
            .set_proof_size(16 + 20 + 32 + nonce_proof)
    }

    fn is_ethereum_authority_allowed(address: H160) -> bool {
        ensure_legacy_ethereum_allowed(&address).is_ok()
    }

    fn ensure_ethereum_authority_allowed(address: H160) -> Result<(), TransactionValidityError> {
        ensure_legacy_ethereum_allowed(&address)
    }

    fn is_ethereum_delegation_allowed(address: H160) -> bool {
        ensure_unfrozen_legacy_ethereum_allowed(&address).is_ok()
    }

    fn ensure_ethereum_delegation_allowed(address: H160) -> Result<(), TransactionValidityError> {
        ensure_unfrozen_legacy_ethereum_allowed(&address)
    }

    fn is_value_transfer_allowed() -> bool {
        !classical_value_movement_frozen()
    }

    fn authority_check_weight() -> Weight {
        // EvmAliases + MigratedH160 + MigratedAccounts + PqKeyOfH160 + PqCommitmentOfH160 + PqKeyOf + PqCommitmentOf + EcFrozen
        <crate::Runtime as frame_system::Config>::DbWeight::get().reads(8)
    }

    fn allow_contract_origin(address: H160) -> bool {
        pallet_pq_keys::PqKeyOfH160::<crate::Runtime>::contains_key(address)
    }

    fn into_account_id(address: H160) -> AccountId32 {
        hashed_owner(&address).unwrap_or_else(|| legacy_backing_account(address))
    }

    fn withdraw_source_account_id(address: H160) -> AccountId32 {
        // The full registered account is the only valid native origin. Its
        // EVM address can still receive a delayed payout at the old backing
        // AccountId, so let that owner recover the legacy TAO balance.
        legacy_backing_account(address)
    }

    fn nonce_account_id(address: H160) -> Option<AccountId32> {
        // CheckNonce increments the native signer before native EVM dispatch.
        // Retain the original EVM nonce account for RPC simulation, CREATE and
        // execution so that signing a native extrinsic cannot advance it.
        Some(legacy_backing_account(address))
    }
}

pub(crate) fn legacy_backing_account(address: H160) -> AccountId32 {
    pallet_evm::HashedAddressMapping::<BlakeTwo256>::into_account_id(address)
}

/// Read-only check verifying that `account`'s derived 20-byte EVM alias has no
/// conflicting EVM, staking, hotkey, PQ-binding, or gamma state before claiming it.
pub fn check_hashed_alias_available(account: &AccountId32) -> DispatchResult {
    let address = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(account)[..20]);
    ensure!(
        !address.is_zero(),
        DispatchError::Other("HashedEvmZeroAlias")
    );
    let backing = legacy_backing_account(address);
    ensure!(
        !pallet_pq_keys::MigratedH160::<crate::Runtime>::contains_key(address)
            && !pallet_pq_keys::PqCommitmentOfH160::<crate::Runtime>::contains_key(address)
            && !pallet_pq_keys::PqKeyOfH160::<crate::Runtime>::contains_key(address),
        DispatchError::Other("HashedEvmPqBound")
    );
    let state = frame_system::Account::<crate::Runtime>::get(&backing);
    ensure!(
        state.nonce == 0
            // Balance reaping clears System's nonce. The EVM nonce survives,
            // and prior activity can leave application assets elsewhere.
            && pallet_evm::AccountNonces::<crate::Runtime>::get(&backing).is_zero()
            && state.consumers == 0
            && state.sufficients == 0
            && state.providers == u32::from(!state.data.free.is_zero())
            && state.data.reserved.is_zero()
            && state.data.frozen.is_zero()
            && pallet_balances::Locks::<crate::Runtime>::get(&backing).is_empty()
            && pallet_balances::Reserves::<crate::Runtime>::get(&backing).is_empty()
            && pallet_balances::Holds::<crate::Runtime>::get(&backing).is_empty()
            && pallet_balances::Freezes::<crate::Runtime>::get(&backing).is_empty()
            && !pallet_evm::AccountCodes::<crate::Runtime>::contains_key(address)
            && !pallet_evm::AccountCodesMetadata::<crate::Runtime>::contains_key(address)
            && pallet_evm::AccountStorages::<crate::Runtime>::iter_key_prefix(address)
                .next()
                .is_none(),
        DispatchError::Other("HashedEvmAliasAlreadyUsed")
    );
    // Incoming stake, gamma deposits and ownership transfers can create economic
    // state without touching the backing account's System nonce or references.
    // Remapping that account would remove its EVM authorization route without
    // moving its assets. Check index presence rather than decoding or walking the
    // hotkey vectors; root-swap claim-only credits have their own index and need a
    // separate probe.
    ensure!(
        !pallet_subtensor::StakingHotkeys::<crate::Runtime>::contains_key(&backing)
            && !pallet_subtensor::OwnedHotkeys::<crate::Runtime>::contains_key(&backing)
            && !pallet_subtensor::Owner::<crate::Runtime>::contains_key(&backing)
            && pallet_subtensor::HotkeySwapBasketCredits::<crate::Runtime>::iter_key_prefix(
                &backing,
            )
            .next()
            .is_none(),
        DispatchError::Other("HashedEvmAliasAlreadyUsed")
    );
    for netuid in pallet_subtensor::Pallet::<crate::Runtime>::get_all_subnet_netuids() {
        ensure!(
            !pallet_subtensor::ColdkeyGammaHotkeys::<crate::Runtime>::contains_key(
                netuid, &backing
            ),
            DispatchError::Other("HashedEvmAliasAlreadyUsed")
        );
    }
    Ok(())
}

/// Check freshness before changing an alias's backing account. The caller must
/// run this inside the same storage transaction as the permanent alias binding.
/// Pure TAO and gamma balance donations are swept, so they cannot prevent
/// registration.
/// Previously used addresses must instead use a fresh Hashed key.
pub fn prepare_hashed_alias(account: &AccountId32) -> DispatchResult {
    check_hashed_alias_available(account)?;
    let address = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(account)[..20]);
    let backing = legacy_backing_account(address);
    let state = frame_system::Account::<crate::Runtime>::get(&backing);
    // Gamma deposits are indexed per subnet. Gamma balances are funds like TAO and
    // move with it.
    for netuid in pallet_subtensor::Pallet::<crate::Runtime>::get_all_subnet_netuids() {
        pallet_subtensor::Pallet::<crate::Runtime>::move_gamma_balance(netuid, &backing, account)?;
    }
    if !state.data.free.is_zero() {
        <crate::Balances as Currency<AccountId32>>::transfer(
            &backing,
            account,
            state.data.free,
            ExistenceRequirement::AllowDeath,
        )?;
    }
    // This account now holds only the EVM nonce. Keep it alive even if someone
    // funds and subsequently reaps its obsolete native balance address.
    frame_system::Pallet::<crate::Runtime>::inc_sufficients(&backing);
    // Reserve the alias as an EOA before exposing its protected balance. CREATE
    // collision checks use this independent EVM nonce, not the owner's native
    // nonce. Leaving it at zero would allow contract code to acquire the alias's
    // native authority if a CREATE/CREATE2 destination collided with the alias.
    if state.nonce.is_zero() {
        frame_system::Pallet::<crate::Runtime>::inc_account_nonce(&backing);
    }
    Ok(())
}

/// A protected alias cannot opt back into Ethereum's ECDSA authorization route.
pub fn ensure_legacy_ethereum_allowed(address: &H160) -> Result<(), TransactionValidityError> {
    if hashed_owner(address).is_some() {
        return Err(InvalidTransaction::BadSigner.into());
    }
    // Custom codes are stable client-facing transaction validation errors.
    // 220: this H160 now requires its bound or committed PQ authorization.
    // 221: the EC freeze rejects this ECDSA use (value or EIP-7702 delegation).
    // The freeze itself does not reject a classical signer here: during the
    // freeze it may still run fund-neutral EVM work, and value movement is
    // stopped by `classical_value_movement_frozen`.
    let mapped = legacy_backing_account(*address);
    if pallet_pq_keys::MigratedH160::<crate::Runtime>::contains_key(address)
        || pallet_pq_keys::MigratedAccounts::<crate::Runtime>::contains_key(&mapped)
        || pallet_pq_keys::PqCommitmentOfH160::<crate::Runtime>::contains_key(address)
        || pallet_pq_keys::PqKeyOfH160::<crate::Runtime>::contains_key(address)
        || pallet_pq_keys::PqKeyOf::<crate::Runtime>::contains_key(&mapped)
        || pallet_pq_keys::PqCommitmentOf::<crate::Runtime>::contains_key(&mapped)
    {
        return Err(InvalidTransaction::Custom(220).into());
    }
    Ok(())
}

/// ECDSA uses that grant lasting authority are still rejected during the EC freeze:
/// EIP-7702 code delegation (a delegated EOA could later be drained by a
/// PQ-authorized call) and EVM-key association.
pub fn ensure_unfrozen_legacy_ethereum_allowed(
    address: &H160,
) -> Result<(), TransactionValidityError> {
    ensure_legacy_ethereum_allowed(address)?;
    if pallet_pq_keys::EcFrozen::<crate::Runtime>::get() {
        return Err(InvalidTransaction::Custom(221).into());
    }
    Ok(())
}

/// The current dispatch was authorized by a post-quantum (or hashed rotating) route.
/// Ethereum ECDSA transactions, RPC simulation and anything else run without one.
pub fn pq_authorized_execution() -> bool {
    pallet_pq_keys::is_pq_keys_authorization()
        || pallet_pq_keys::is_hashed_pq_authorization()
        || pallet_pq_keys::is_hashed_rotating_authorization()
}

/// Infer the transaction authorization context for read-only EVM RPC simulation
/// and gas estimation (`eth_call` / `eth_estimateGas`) from `from`.
pub fn rpc_authorization_for(from: H160) -> (pallet_pq_keys::PqAuthorization, Option<AccountId32>) {
    if pallet_pq_keys::PqKeyOfH160::<crate::Runtime>::contains_key(from)
        || pallet_pq_keys::PqCommitmentOfH160::<crate::Runtime>::get(from)
            .is_some_and(|c| c.alg != pallet_pq_keys::KeyAlg::P384Rolling)
    {
        return (
            pallet_pq_keys::PqAuthorization::PqKeys,
            Some(HashedAddressMapping::into_account_id(from)),
        );
    }
    if let Some(owner) = pallet_pq_keys::MigratedH160::<crate::Runtime>::get(from) {
        return (pallet_pq_keys::PqAuthorization::HashedRotating, Some(owner));
    }
    if let Some(owner) = hashed_owner(&from) {
        if pallet_pq_keys::Pallet::<crate::Runtime>::is_non_ecc_pq_bound(&owner) {
            return (pallet_pq_keys::PqAuthorization::PqKeys, Some(owner));
        }
        if pallet_pq_keys::Pallet::<crate::Runtime>::is_migrated(&owner) {
            return (pallet_pq_keys::PqAuthorization::HashedRotating, Some(owner));
        }
        if crate::HashedAccounts::is_registered_mldsa(&owner)
            || crate::HashedAccounts::is_stateless_pq_authority(&owner)
            || pallet_hashed_accounts::VerifiedDerivedPq::<crate::Runtime>::contains_key(&owner)
        {
            return (pallet_pq_keys::PqAuthorization::HashedPq, Some(owner));
        }
        if crate::HashedAccounts::is_registered(&owner) {
            return (pallet_pq_keys::PqAuthorization::HashedRotating, Some(owner));
        }
        if crate::hashed_auth::account_active_during_freeze(&owner) {
            return (pallet_pq_keys::PqAuthorization::HashedPq, Some(owner));
        }
    }
    let mapped = legacy_backing_account(from);
    if pallet_pq_keys::Pallet::<crate::Runtime>::is_non_ecc_pq_bound(&mapped) {
        return (pallet_pq_keys::PqAuthorization::PqKeys, Some(mapped));
    }
    if pallet_pq_keys::Pallet::<crate::Runtime>::is_migrated(&mapped) {
        return (
            pallet_pq_keys::PqAuthorization::HashedRotating,
            Some(mapped),
        );
    }
    if crate::HashedAccounts::is_registered_mldsa(&mapped)
        || crate::HashedAccounts::is_stateless_pq_authority(&mapped)
    {
        return (pallet_pq_keys::PqAuthorization::HashedPq, Some(mapped));
    }
    if crate::HashedAccounts::is_registered(&mapped) {
        return (
            pallet_pq_keys::PqAuthorization::HashedRotating,
            Some(mapped),
        );
    }
    (pallet_pq_keys::PqAuthorization::Classical, None)
}

/// During the EC freeze, execution that is not PQ-authorized must not move or
/// authorize movement of TAO or alpha. This is keyed to the outer transaction's
/// authorization, not `msg.sender`, so contracts cannot launder it.
pub fn classical_value_movement_frozen() -> bool {
    !pq_authorized_execution() && pallet_pq_keys::EcFrozen::<crate::Runtime>::get()
}

/// A classical Ethereum transaction cannot carry native value during the freeze.
/// Execution enforces the same rule at the EVM transfer choke point; this rejects
/// it before admission so the signer is not charged for a doomed transaction.
pub fn ensure_frozen_ethereum_value_allowed(
    transaction: &pallet_ethereum::Transaction,
) -> Result<(), TransactionValidityError> {
    let value = match transaction {
        pallet_ethereum::Transaction::Legacy(t) => t.value,
        pallet_ethereum::Transaction::EIP2930(t) => t.value,
        pallet_ethereum::Transaction::EIP1559(t) => t.value,
        pallet_ethereum::Transaction::EIP7702(t) => t.value,
    };
    if !value.is_zero() && pallet_pq_keys::EcFrozen::<crate::Runtime>::get() {
        return Err(InvalidTransaction::Custom(221).into());
    }
    Ok(())
}

/// `ensure_frozen_ethereum_value_allowed` for a self-contained Ethereum call.
pub fn ensure_frozen_call_value_allowed(
    call: &pallet_ethereum::Call<crate::Runtime>,
) -> Result<(), TransactionValidityError> {
    match call {
        pallet_ethereum::Call::transact { transaction } => {
            ensure_frozen_ethereum_value_allowed(transaction)
        }
        _ => Ok(()),
    }
}

/// Every runtime call a precompile dispatches (the generic Dispatch precompile and
/// the shared subtensor dispatch helper both run inside `with_evm_context`) passes
/// the native `FrozenEcAllowedCalls` allowlist while a classical transaction runs
/// during the freeze, so EVM and native classical authority are identical.
pub struct FrozenClassicalEvmCallFilter;

impl frame_support::traits::Contains<crate::RuntimeCall> for FrozenClassicalEvmCallFilter {
    fn contains(call: &crate::RuntimeCall) -> bool {
        !subtensor_runtime_common::is_in_evm()
            || !classical_value_movement_frozen()
            || <crate::proxy_filters::FrozenEcAllowedCalls as frame_support::traits::Contains<
                crate::RuntimeCall,
            >>::contains(call)
    }
}

/// Legacy addresses use the existing prefix rule. Protected addresses require
/// the exact registered account, and address zero is always rejected.
pub struct EnsureAddressTruncatedNonZero;

impl<OuterOrigin> EnsureAddressOrigin<OuterOrigin> for EnsureAddressTruncatedNonZero
where
    OuterOrigin: Into<Result<RawOrigin<AccountId32>, OuterOrigin>> + From<RawOrigin<AccountId32>>,
{
    type Success = AccountId32;

    fn try_address_origin(address: &H160, origin: OuterOrigin) -> Result<AccountId32, OuterOrigin> {
        if address.is_zero()
            || pallet_pq_keys::MigratedH160::<crate::Runtime>::contains_key(address)
            || pallet_pq_keys::PqCommitmentOfH160::<crate::Runtime>::contains_key(address)
            || pallet_pq_keys::PqKeyOfH160::<crate::Runtime>::contains_key(address)
        {
            return Err(origin);
        }
        let owner = hashed_owner(address);
        let frozen = pallet_pq_keys::EcFrozen::<crate::Runtime>::get();
        origin.into().and_then(|o| match o {
            RawOrigin::Signed(who)
                if match &owner {
                    Some(owner) => &who == owner,
                    None => {
                        AsRef::<[u8; 32]>::as_ref(&who)[0..20] == address[0..20]
                            && (!frozen
                                || pallet_pq_keys::Pallet::<crate::Runtime>::is_non_ecc_pq_bound(
                                    &who,
                                )
                                || pallet_pq_keys::Pallet::<crate::Runtime>::is_migrated(&who)
                                || pallet_pq_keys::is_pq_keys_authorization()
                                || pallet_pq_keys::is_hashed_pq_authorization()
                                || pallet_pq_keys::is_hashed_rotating_authorization())
                    }
                } =>
            {
                Ok(who)
            }
            r => Err(OuterOrigin::from(r)),
        })
    }
}

/// Withdraw origin for `pallet_evm::Call::withdraw`.
///
/// Registered `EvmAliases` owners always retain permission to sweep delayed TAO
/// payouts that land in `legacy_backing_account(address)` even after `PqKeyOfH160`
/// or `MigratedH160` is installed (outer extrinsic authentication already enforces
/// the owner's active PQ or rotating key). Non-alias H160 addresses continue to
/// enforce the full `EnsureAddressTruncatedNonZero` rules.
pub struct EnsureWithdrawAddressTruncatedNonZero;

impl<OuterOrigin> EnsureAddressOrigin<OuterOrigin> for EnsureWithdrawAddressTruncatedNonZero
where
    OuterOrigin: Into<Result<RawOrigin<AccountId32>, OuterOrigin>> + From<RawOrigin<AccountId32>>,
{
    type Success = AccountId32;

    fn try_address_origin(address: &H160, origin: OuterOrigin) -> Result<AccountId32, OuterOrigin> {
        if address.is_zero() {
            return Err(origin);
        }
        if let Some(owner) = hashed_owner(address) {
            return origin.into().and_then(|o| match o {
                RawOrigin::Signed(who) if who == owner => Ok(who),
                r => Err(OuterOrigin::from(r)),
            });
        }
        EnsureAddressTruncatedNonZero::try_address_origin(address, origin)
    }
}

impl crate::transaction_payment_wrapper::GasPaidExecution<crate::RuntimeCall> for crate::Runtime {
    fn gas_paid_execution(call: &crate::RuntimeCall) -> bool {
        matches!(
            call,
            crate::RuntimeCall::EVM(
                pallet_evm::Call::call { .. }
                    | pallet_evm::Call::create { .. }
                    | pallet_evm::Call::create2 { .. }
            ) | crate::RuntimeCall::PqKeys(
                pallet_pq_keys::Call::evm_call { .. }
                    | pallet_pq_keys::Call::evm_create { .. }
                    | pallet_pq_keys::Call::evm_create2 { .. }
            )
        )
    }

    fn retains_authorization_fee() -> bool {
        pallet_pq_keys::is_pq_keys_authorization()
            || pallet_pq_keys::is_p384_rolling_authorization()
    }

    fn classical_freeze_active() -> bool {
        classical_value_movement_frozen()
    }
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Runtime, RuntimeCall, RuntimeOrigin};
    use codec::Encode;
    use fp_self_contained::SelfContainedCall;
    use frame_support::dispatch::GetDispatchInfo;
    use pallet_evm::EnsureAddressOrigin;
    use sp_core::{H256, Pair, U256, ecdsa};
    use subtensor_runtime_common::AccountId;

    fn signed(bytes: [u8; 32]) -> RuntimeOrigin {
        RuntimeOrigin::signed(AccountId::from(bytes))
    }

    #[test]
    fn ordinary_truncated_match_is_accepted() {
        sp_io::TestExternalities::default().execute_with(|| {
            let mut raw = [0u8; 32];
            raw[0] = 0xab;
            raw[19] = 0xcd;
            raw[31] = 0x11;
            let address = H160::from_slice(&raw[0..20]);
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(&address, signed(raw)).is_ok()
            );
            assert!(ensure_legacy_ethereum_allowed(&address).is_ok());
        });
    }

    #[test]
    fn zero_evm_address_is_rejected_even_when_prefix_matches() {
        let mut raw = [0u8; 32];
        raw[31] = 0x80;
        assert!(
            EnsureAddressTruncatedNonZero::try_address_origin(&H160::zero(), signed(raw)).is_err()
        );
    }

    #[test]
    fn mismatched_prefix_is_rejected() {
        sp_io::TestExternalities::default().execute_with(|| {
            let mut raw = [0u8; 32];
            raw[0] = 0xab;
            let other = H160::from_low_u64_be(1);
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(&other, signed(raw)).is_err()
            );
        });
    }

    #[test]
    fn protected_alias_requires_the_entire_registered_account() {
        sp_io::TestExternalities::default().execute_with(|| {
            let owner = [11; 32];
            let address = H160::from_slice(&owner[..20]);
            let mut alternative_key = owner;
            alternative_key[31] ^= 1;
            // The historical prefix rule accepts this distinct account.
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(
                    &address,
                    signed(alternative_key)
                )
                .is_ok()
            );
            pallet_hashed_accounts::EvmAliases::<Runtime>::insert(address.0, AccountId::new(owner));
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(&address, signed(owner)).is_ok()
            );
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(
                    &address,
                    signed(alternative_key)
                )
                .is_err()
            );
            assert!(
                EnsureAddressTruncatedNonZero::try_address_origin(&address, RuntimeOrigin::root())
                    .is_err()
            );
            assert_eq!(
                ensure_legacy_ethereum_allowed(&address),
                Err(InvalidTransaction::BadSigner.into())
            );
        });
    }

    #[test]
    fn registration_sweeps_prefunding_and_unifies_the_protected_balance_account() {
        use frame_support::assert_ok;
        use subtensor_runtime_common::TaoBalance;

        sp_io::TestExternalities::default().execute_with(|| {
            let owner = AccountId::new([17; 32]);
            let alias = H160::repeat_byte(17);
            let old_backing = legacy_backing_account(alias);
            assert_eq!(HashedAddressMapping::into_account_id(alias), old_backing);
            assert_ok!(crate::Balances::force_set_balance(
                RuntimeOrigin::root(),
                old_backing.clone().into(),
                TaoBalance::new(10_000)
            ));
            assert_ok!(crate::Balances::force_set_balance(
                RuntimeOrigin::root(),
                owner.clone().into(),
                TaoBalance::new(1_000)
            ));
            assert_ok!(prepare_hashed_alias(&owner));
            pallet_hashed_accounts::EvmAliases::<Runtime>::insert(alias.0, &owner);
            assert_eq!(HashedAddressMapping::into_account_id(alias), owner);
            assert_eq!(
                crate::Balances::free_balance(&old_backing),
                TaoBalance::new(0)
            );
            assert_eq!(
                crate::Balances::free_balance(&owner),
                TaoBalance::new(11_000)
            );
            // Signing as the old backing account no longer controls the EVM funds.
            assert_ne!(HashedAddressMapping::into_account_id(alias), old_backing);
            let ordinary = H160::repeat_byte(18);
            assert_eq!(
                HashedAddressMapping::into_account_id(ordinary),
                legacy_backing_account(ordinary)
            );
        });
    }

    #[test]
    fn registration_refuses_used_evm_state_without_moving_its_balance() {
        use frame_support::assert_ok;
        use subtensor_runtime_common::TaoBalance;

        sp_io::TestExternalities::default().execute_with(|| {
            let owner = AccountId::new([29; 32]);
            let alias = H160::repeat_byte(29);
            let backing = legacy_backing_account(alias);
            assert_ok!(crate::Balances::force_set_balance(
                RuntimeOrigin::root(),
                backing.clone().into(),
                TaoBalance::new(10_000)
            ));
            let expected = Err(DispatchError::Other("HashedEvmAliasAlreadyUsed"));
            frame_system::Account::<Runtime>::mutate(&backing, |info| info.nonce = 1);
            assert_eq!(prepare_hashed_alias(&owner), expected);
            frame_system::Account::<Runtime>::mutate(&backing, |info| info.nonce = 0);
            pallet_evm::AccountCodes::<Runtime>::insert(alias, alloc::vec![0x60, 0x00]);
            assert_eq!(prepare_hashed_alias(&owner), expected);
            pallet_evm::AccountCodes::<Runtime>::remove(alias);
            pallet_evm::AccountStorages::<Runtime>::insert(
                alias,
                H256::zero(),
                H256::repeat_byte(1),
            );
            assert_eq!(prepare_hashed_alias(&owner), expected);
            pallet_evm::AccountStorages::<Runtime>::remove(alias, H256::zero());
            frame_system::Account::<Runtime>::mutate(&backing, |info| {
                info.data.frozen = TaoBalance::new(1)
            });
            assert_eq!(prepare_hashed_alias(&owner), expected);
            assert_eq!(
                crate::Balances::free_balance(&backing),
                TaoBalance::new(10_000)
            );
            assert_eq!(crate::Balances::free_balance(&owner), TaoBalance::new(0));
            assert!(hashed_owner(&alias).is_none());
        });
    }

    #[test]
    fn registration_moves_gamma_balances_and_refuses_gamma_deposits() {
        use frame_support::assert_ok;
        use subtensor_runtime_common::{GammaBalance, NetUid};

        sp_io::TestExternalities::default().execute_with(|| {
            frame_system::Pallet::<Runtime>::set_block_number(1);
            let netuid = NetUid::from(1);
            let amount = GammaBalance::from(pallet_subtensor::MIN_GAMMA_AMOUNT);
            pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);

            // A third party opens a deposit for the backing account.
            let refused = AccountId::new([31; 32]);
            let sender = AccountId::new([32; 32]);
            pallet_subtensor::GammaBalances::<Runtime>::insert(netuid, &sender, amount);
            assert_ok!(pallet_subtensor::Pallet::<Runtime>::transfer_gamma(
                RuntimeOrigin::signed(sender),
                legacy_backing_account(H160::repeat_byte(31)),
                None,
                Some(AccountId::new([33; 32])),
                netuid,
                amount,
            ));
            assert_eq!(
                prepare_hashed_alias(&refused),
                Err(DispatchError::Other("HashedEvmAliasAlreadyUsed"))
            );

            let owner = AccountId::new([34; 32]);
            let backing = legacy_backing_account(H160::repeat_byte(34));
            pallet_subtensor::GammaBalances::<Runtime>::insert(netuid, &backing, amount);
            assert_ok!(prepare_hashed_alias(&owner));
            assert!(pallet_subtensor::GammaBalances::<Runtime>::get(netuid, &backing).is_zero());
            assert_eq!(
                pallet_subtensor::GammaBalances::<Runtime>::get(netuid, &owner),
                amount
            );
            frame_system::Pallet::<Runtime>::assert_has_event(
                pallet_subtensor::Event::GammaTransferred {
                    netuid,
                    origin_coldkey: backing,
                    destination_coldkey: owner,
                    origin_hotkey: None,
                    destination_hotkey: None,
                    amount,
                }
                .into(),
            );
        });
    }

    fn ethereum_call() -> RuntimeCall {
        let message = ethereum::LegacyTransactionMessage {
            nonce: U256::zero(),
            gas_price: U256::from(1_000_000_000_u64),
            gas_limit: U256::from(21_000),
            action: ethereum::TransactionAction::Call(H160::repeat_byte(2)),
            value: U256::zero(),
            input: Default::default(),
            chain_id: None,
        };
        let pair = ecdsa::Pair::from_seed(&[19; 32]);
        let signature = pair.sign_prehashed(message.hash().as_fixed_bytes());
        let transaction = ethereum::LegacyTransaction {
            nonce: message.nonce,
            gas_price: message.gas_price,
            gas_limit: message.gas_limit,
            action: message.action,
            value: message.value,
            input: message.input,
            signature: ethereum::legacy::TransactionSignature::new(
                u64::from(signature.0[64]) + 27,
                H256::from_slice(&signature.0[..32]),
                H256::from_slice(&signature.0[32..64]),
            )
            .unwrap(),
        };
        RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
            transaction: ethereum::TransactionV3::Legacy(transaction),
        })
    }

    #[test]
    fn ethereum_cannot_bypass_registration_in_any_executive_phase() {
        sp_io::TestExternalities::default().execute_with(|| {
            let call = ethereum_call();
            let signer = call.check_self_contained().unwrap().unwrap();
            let mut owner = [0; 32];
            owner[..20].copy_from_slice(signer.as_bytes());
            // Registration may occur after this transaction was admitted to a pool.
            pallet_hashed_accounts::EvmAliases::<Runtime>::insert(signer.0, AccountId::new(owner));
            let expected = Err(InvalidTransaction::BadSigner.into());
            assert_eq!(call.check_self_contained().unwrap(), expected);
            let info = call.get_dispatch_info();
            let len = call.encoded_size();
            assert_eq!(
                call.validate_self_contained(&signer, &info, len).unwrap(),
                Err(InvalidTransaction::BadSigner.into())
            );
            assert_eq!(
                call.pre_dispatch_self_contained(&signer, &info, len)
                    .unwrap(),
                Err(InvalidTransaction::BadSigner.into())
            );
            assert_eq!(
                call.apply_self_contained(signer)
                    .unwrap()
                    .unwrap_err()
                    .error,
                sp_runtime::DispatchError::BadOrigin
            );
        });
    }

    #[test]
    fn contracts_upload_and_instantiate_are_root_only() {
        sp_io::TestExternalities::default().execute_with(|| {
            let dummy_wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

            assert_eq!(
                crate::Contracts::upload_code(
                    signed([0x22; 32]),
                    dummy_wasm.clone(),
                    None,
                    pallet_contracts::Determinism::Enforced,
                ),
                Err(sp_runtime::DispatchError::BadOrigin)
            );
            assert_eq!(
                crate::Contracts::instantiate_with_code(
                    signed([0x22; 32]),
                    crate::Balance::from(0u64),
                    frame_support::weights::Weight::from_parts(1_000_000, 1_000),
                    None,
                    dummy_wasm.clone(),
                    vec![],
                    vec![],
                )
                .unwrap_err()
                .error,
                sp_runtime::DispatchError::BadOrigin
            );
            use pallet_contracts::runtime_decl_for_contracts_api::ContractsApiV2 as ContractsApi;
            assert_eq!(
                <Runtime as ContractsApi<
                    crate::Block,
                    AccountId,
                    crate::Balance,
                    crate::BlockNumber,
                    crate::Hash,
                    crate::EventRecord,
                >>::upload_code(
                    AccountId::new([0x22; 32]),
                    dummy_wasm.clone(),
                    None,
                    pallet_contracts::Determinism::Enforced,
                ),
                Err(sp_runtime::DispatchError::BadOrigin)
            );
            assert_eq!(
                <Runtime as ContractsApi<
                    crate::Block,
                    AccountId,
                    crate::Balance,
                    crate::BlockNumber,
                    crate::Hash,
                    crate::EventRecord,
                >>::instantiate(
                    AccountId::new([0x22; 32]),
                    crate::Balance::from(0u64),
                    None,
                    None,
                    pallet_contracts::Code::Upload(dummy_wasm),
                    vec![],
                    vec![],
                )
                .result,
                Err(sp_runtime::DispatchError::BadOrigin)
            );
        });
    }
}
