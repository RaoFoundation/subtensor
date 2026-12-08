//! Subtensor-aware `eth_call` / `eth_estimateGas` state override storage mapping.
//!
//! Frontier's built-in `SystemAccountId20StorageOverride` assumes 20-byte
//! identity account IDs, 128-bit wei balances, and a single `System::Account`
//! nonce field. Subtensor instead uses:
//! - 32-byte `AccountId32` keys (`HashedAccounts::EvmAliases(H160)` for
//!   protected aliases, falling back to `blake2_256(b"evm:" || H160)`),
//! - 64-bit rao `TaoBalance` values scaled by `10^9` from wei, and
//! - `NoncePreservingAccountProvider` reading
//!   `System::Account(backing).nonce.max(EVM::AccountNonces(backing))`,
//!   where `backing` is always the legacy `blake2_256(b"evm:" || H160)` account
//!   even for protected aliases.

use std::marker::PhantomData;

use fp_rpc::OverlayedChanges;
use frame_system::AccountInfo;
use pallet_balances::AccountData;
use sc_client_api::backend::{Backend, StorageProvider};
use sp_core::{H160, Hasher, U256, storage::StorageKey};
use sp_io::hashing::{blake2_128, blake2_256, twox_128};
use sp_runtime::{
    AccountId32, Saturating,
    codec::{Decode, Encode},
    traits::{Block as BlockT, HashingFor, Zero},
};
use subtensor_runtime_common::{Nonce, TaoBalance};

/// Wei per rao (`10^9`), matching `SubtensorEvmBalanceConverter`.
const WEI_PER_RAO: u64 = 1_000_000_000;

type SubtensorAccountInfo = AccountInfo<Nonce, AccountData<TaoBalance>>;

/// Runtime storage override for Subtensor's 32-byte account mapping, rao-scaled
/// balances, protected `HashedAccounts::EvmAliases`, and preserved EVM nonces.
pub struct SubtensorAccountStorageOverride<B, C, BE>(pub PhantomData<(B, C, BE)>);

/// Compute the legacy Frontier `HashedAddressMapping::<BlakeTwo256>` backing
/// account: `blake2_256(b"evm:" || address)`.
pub(crate) fn legacy_backing_account(address: H160) -> AccountId32 {
    let mut data = [0u8; 24];
    data[0..4].copy_from_slice(b"evm:");
    data[4..24].copy_from_slice(&address.0);
    AccountId32::from(blake2_256(&data))
}

fn blake2_128_concat_key(pallet: &[u8], item: &[u8], key: &[u8]) -> Vec<u8> {
    let mut storage_key = Vec::with_capacity(48usize.saturating_add(key.len()));
    storage_key.extend_from_slice(&twox_128(pallet));
    storage_key.extend_from_slice(&twox_128(item));
    storage_key.extend_from_slice(&blake2_128(key));
    storage_key.extend_from_slice(key);
    storage_key
}

pub(crate) fn evm_alias_key(address: H160) -> Vec<u8> {
    blake2_128_concat_key(b"HashedAccounts", b"EvmAliases", &address.0)
}

pub(crate) fn system_account_key(account: &AccountId32) -> Vec<u8> {
    blake2_128_concat_key(b"System", b"Account", account.as_ref())
}

pub(crate) fn evm_account_nonce_key(account: &AccountId32) -> Vec<u8> {
    blake2_128_concat_key(b"EVM", b"AccountNonces", account.as_ref())
}

pub(crate) fn balances_total_issuance_key() -> Vec<u8> {
    let mut storage_key = Vec::with_capacity(32);
    storage_key.extend_from_slice(&twox_128(b"Balances"));
    storage_key.extend_from_slice(&twox_128(b"TotalIssuance"));
    storage_key
}

fn wei_to_rao(wei: U256) -> TaoBalance {
    let rao = wei.checked_div(U256::from(WEI_PER_RAO)).unwrap_or_default();
    let clamped = if rao > U256::from(u64::MAX) {
        u64::MAX
    } else {
        rao.as_u64()
    };
    TaoBalance::from(clamped)
}

fn update_total_issuance<H: Hasher>(
    base_storage: &mut impl FnMut(&[u8]) -> Option<Vec<u8>>,
    overlayed_changes: &mut OverlayedChanges<H>,
    old_free: TaoBalance,
    new_free: TaoBalance,
) {
    if old_free == new_free {
        return;
    }
    let key = balances_total_issuance_key();
    let current = read_storage(base_storage, overlayed_changes, &key).and_then(|bytes| {
        let mut input = bytes.as_slice();
        let value = TaoBalance::decode(&mut input).ok()?;
        input.is_empty().then_some(value)
    });
    let Some(updated) = (if new_free > old_free {
        let delta = new_free.saturating_sub(old_free);
        Some(current.unwrap_or_default().saturating_add(delta))
    } else {
        let delta = old_free.saturating_sub(new_free);
        current.map(|total| total.saturating_sub(delta))
    }) else {
        return;
    };
    overlayed_changes.set_storage(key, Some(updated.encode()));
}

/// Compute the native `free` balance required so that
/// `pallet_balances::reducible_balance(Preservation::Preserve, Fortitude::Polite)`
/// — which is what `pallet_evm::Pallet::account_basic` and
/// `SubtensorEvmFeeHandler::withdraw_fee` read — equals `requested_rao`.
fn target_free_for_evm_balance(
    info: &SubtensorAccountInfo,
    requested_rao: TaoBalance,
    existential_deposit: TaoBalance,
) -> TaoBalance {
    let frozen_floor = info.data.frozen.saturating_sub(info.data.reserved);
    let untouchable = frozen_floor.max(existential_deposit);
    let max_free = TaoBalance::from(u64::MAX).saturating_sub(info.data.reserved);

    if !requested_rao.is_zero() {
        requested_rao.saturating_add(untouchable).min(max_free)
    } else {
        // Preserve `free + reserved >= frozen` and keep the sole Balances
        // provider alive when existing consumers (including non-zero reserved
        // or frozen balances on pre-upgrade accounts before `ensure_upgraded`
        // runs) depend on it (`!can_dec_provider`), while still exposing zero
        // reducible balance to EVM execution.
        let has_consumers =
            info.consumers > 0 || !info.data.reserved.is_zero() || !info.data.frozen.is_zero();
        let must_keep_balances_provider =
            info.data.free >= existential_deposit && has_consumers && info.providers <= 1;
        if !frozen_floor.is_zero() || must_keep_balances_provider {
            untouchable.min(max_free)
        } else {
            TaoBalance::zero()
        }
    }
}

fn read_storage<H: Hasher>(
    base_storage: &mut impl FnMut(&[u8]) -> Option<Vec<u8>>,
    overlayed_changes: &mut OverlayedChanges<H>,
    key: &[u8],
) -> Option<Vec<u8>> {
    match overlayed_changes.storage(key) {
        Some(Some(value)) => Some(value.to_owned()),
        // Respect pending deletions (e.g. an account reaped in the pending block).
        Some(None) => None,
        None => base_storage(key),
    }
}

fn read_account_info<H: Hasher>(
    base_storage: &mut impl FnMut(&[u8]) -> Option<Vec<u8>>,
    overlayed_changes: &mut OverlayedChanges<H>,
    key: &[u8],
) -> SubtensorAccountInfo {
    read_storage(base_storage, overlayed_changes, key)
        .and_then(|bytes| {
            let mut input = bytes.as_slice();
            let info = SubtensorAccountInfo::decode(&mut input).ok()?;
            input.is_empty().then_some(info)
        })
        .unwrap_or_default()
}

fn resolve_balance_account<H: Hasher>(
    base_storage: &mut impl FnMut(&[u8]) -> Option<Vec<u8>>,
    overlayed_changes: &mut OverlayedChanges<H>,
    address: H160,
) -> AccountId32 {
    let alias_key = evm_alias_key(address);
    if let Some(bytes) = read_storage(base_storage, overlayed_changes, &alias_key) {
        let mut input = bytes.as_slice();
        if let Ok(owner) = AccountId32::decode(&mut input)
            && input.is_empty()
        {
            return owner;
        }
    }
    legacy_backing_account(address)
}

fn apply_overlayed_changes<H: Hasher>(
    mut base_storage: impl FnMut(&[u8]) -> Option<Vec<u8>>,
    overlayed_changes: &mut OverlayedChanges<H>,
    address: H160,
    balance: Option<U256>,
    nonce: Option<U256>,
) {
    if let Some(balance) = balance {
        let balance_account =
            resolve_balance_account(&mut base_storage, overlayed_changes, address);
        let account_key = system_account_key(&balance_account);
        let mut info = read_account_info(&mut base_storage, overlayed_changes, &account_key);
        let old_free = info.data.free;
        let requested_rao = wei_to_rao(balance);
        let existential_deposit = node_subtensor_runtime::ExistentialDeposit::get();
        let target_free = target_free_for_evm_balance(&info, requested_rao, existential_deposit);
        // Polkadot SDK's new-logic `pallet_balances::try_mutate_account` tracks
        // Balances provider presence strictly via `free >= ExistentialDeposit`
        // (non-zero `reserved` / `frozen` holds a consumer ref, not a provider).
        let did_provide = old_free >= existential_deposit;
        let does_provide = target_free >= existential_deposit;
        info.data.free = target_free;
        if !did_provide && does_provide {
            info.providers = info.providers.saturating_add(1);
        } else if did_provide && !does_provide {
            info.providers = info.providers.saturating_sub(1);
        }
        overlayed_changes.set_storage(account_key, Some(info.encode()));
        update_total_issuance(&mut base_storage, overlayed_changes, old_free, target_free);
    }

    if let Some(nonce) = nonce {
        // `HashedAddressMapping::nonce_account_id` always retains the legacy
        // backing account for EVM nonces, even when `address` is a protected alias.
        let nonce_account = legacy_backing_account(address);
        let nonce_u32 = if nonce > U256::from(u32::MAX) {
            u32::MAX
        } else {
            nonce.as_u32()
        };

        let account_key = system_account_key(&nonce_account);
        let mut info = read_account_info(&mut base_storage, overlayed_changes, &account_key);
        info.nonce = nonce_u32;
        if nonce_u32 > 0 && info.providers == 0 && info.sufficients == 0 {
            info.sufficients = 1;
        }
        overlayed_changes.set_storage(account_key, Some(info.encode()));

        // `NoncePreservingAccountProvider::account_nonce` takes
        // `System::Account.nonce.max(EVM::AccountNonces)`, so patch both.
        let evm_nonce_key = evm_account_nonce_key(&nonce_account);
        let encoded_nonce = (nonce_u32 > 0).then(|| nonce_u32.encode());
        overlayed_changes.set_storage(evm_nonce_key, encoded_nonce);
    }
}

impl<B, C, BE> fp_rpc::RuntimeStorageOverride<B, C> for SubtensorAccountStorageOverride<B, C, BE>
where
    B: BlockT,
    C: StorageProvider<B, BE> + Send + Sync,
    BE: Backend<B>,
{
    fn is_enabled() -> bool {
        true
    }

    fn set_overlayed_changes(
        client: &C,
        overlayed_changes: &mut OverlayedChanges<HashingFor<B>>,
        block: B::Hash,
        _version: u32,
        address: H160,
        balance: Option<U256>,
        nonce: Option<U256>,
    ) {
        apply_overlayed_changes(
            |key| {
                client
                    .storage(block, &StorageKey(key.to_vec()))
                    .ok()
                    .flatten()
                    .map(|item| item.0)
            },
            overlayed_changes,
            address,
            balance,
            nonce,
        );
    }

    fn into_account_id_bytes(address: H160) -> Vec<u8> {
        AsRef::<[u8; 32]>::as_ref(&legacy_backing_account(address)).to_vec()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use frame_support::traits::{
        Currency, ExistenceRequirement, LockableCurrency, ReservableCurrency, WithdrawReasons,
        tokens::{Fortitude, Preservation, fungible::Inspect},
    };
    use sp_runtime::traits::BlakeTwo256;

    fn decode_account(
        overlay: &mut OverlayedChanges<BlakeTwo256>,
        account: &AccountId32,
    ) -> SubtensorAccountInfo {
        let key = system_account_key(account);
        let bytes = overlay.storage(&key).unwrap().unwrap();
        SubtensorAccountInfo::decode(&mut &bytes[..]).unwrap()
    }

    fn apply_override_into_ext(address: H160, balance: Option<U256>, nonce: Option<U256>) {
        let mut overlay = OverlayedChanges::<BlakeTwo256>::default();
        apply_overlayed_changes(
            |key| sp_io::storage::get(key).map(|bytes| bytes.to_vec()),
            &mut overlay,
            address,
            balance,
            nonce,
        );
        for (key, maybe_val) in overlay.changes_mut() {
            match maybe_val.value() {
                Some(val) => sp_io::storage::set(key, val),
                None => sp_io::storage::clear(key),
            }
        }
    }

    #[test]
    fn ordinary_account_overrides_balance_in_rao_and_nonce_on_backing_account() {
        let ed = node_subtensor_runtime::ExistentialDeposit::get();
        let address = H160::repeat_byte(0xab);
        let backing = legacy_backing_account(address);
        let mut base: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let existing = SubtensorAccountInfo {
            nonce: 9,
            consumers: 1,
            providers: 1,
            sufficients: 0,
            data: AccountData {
                free: TaoBalance::from(5_000_000_000u64),
                reserved: TaoBalance::from(777u64),
                frozen: TaoBalance::from(0u64),
                flags: Default::default(),
            },
        };
        base.insert(system_account_key(&backing), existing.encode());
        base.insert(evm_account_nonce_key(&backing), 12u32.encode());

        let mut overlay = OverlayedChanges::<BlakeTwo256>::default();
        // 42 TAO = 42 * 10^18 wei = 42 * 10^9 rao; lower nonce from 12 -> 3.
        let wei = U256::from(42_000_000_000u64) * U256::from(WEI_PER_RAO);
        apply_overlayed_changes(
            |key| base.get(key).cloned(),
            &mut overlay,
            address,
            Some(wei),
            Some(U256::from(3)),
        );

        let updated = decode_account(&mut overlay, &backing);
        assert_eq!(
            updated.data.free,
            TaoBalance::from(42_000_000_000u64).saturating_add(ed)
        );
        assert_eq!(updated.data.reserved, TaoBalance::from(777u64));
        assert_eq!(updated.consumers, 1);
        assert_eq!(updated.providers, 1);
        assert_eq!(updated.nonce, 3);

        let evm_nonce_bytes = overlay
            .storage(&evm_account_nonce_key(&backing))
            .unwrap()
            .unwrap();
        assert_eq!(u32::decode(&mut &evm_nonce_bytes[..]).unwrap(), 3);
    }

    #[test]
    fn protected_alias_routes_balance_to_owner_and_nonce_to_legacy_backing() {
        let ed = node_subtensor_runtime::ExistentialDeposit::get();
        let owner = AccountId32::from([0x33; 32]);
        let address = H160::from_slice(&[0x33; 20]);
        let backing = legacy_backing_account(address);
        assert_ne!(owner, backing);

        let mut base: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        base.insert(evm_alias_key(address), owner.encode());
        base.insert(
            system_account_key(&owner),
            SubtensorAccountInfo {
                nonce: 5,
                providers: 2,
                data: AccountData {
                    free: TaoBalance::from(1_000),
                    reserved: TaoBalance::from(500),
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode(),
        );
        base.insert(
            system_account_key(&backing),
            SubtensorAccountInfo {
                nonce: 1,
                sufficients: 1,
                ..Default::default()
            }
            .encode(),
        );

        let mut overlay = OverlayedChanges::<BlakeTwo256>::default();
        let wei = U256::from(100_000_000_000u64) * U256::from(WEI_PER_RAO);
        apply_overlayed_changes(
            |key| base.get(key).cloned(),
            &mut overlay,
            address,
            Some(wei),
            Some(U256::from(7)),
        );

        // Balance updates on the protected owner (offset by ED) without touching its native nonce.
        let owner_info = decode_account(&mut overlay, &owner);
        assert_eq!(
            owner_info.data.free,
            TaoBalance::from(100_000_000_000u64).saturating_add(ed)
        );
        assert_eq!(owner_info.data.reserved, TaoBalance::from(500u64));
        assert_eq!(owner_info.providers, 2);
        assert_eq!(owner_info.nonce, 5);

        // Nonce updates on the legacy backing account and EVM::AccountNonces.
        let backing_info = decode_account(&mut overlay, &backing);
        assert_eq!(backing_info.nonce, 7);
        assert_eq!(backing_info.data.free, TaoBalance::from(0));
        let evm_nonce_bytes = overlay
            .storage(&evm_account_nonce_key(&backing))
            .unwrap()
            .unwrap();
        assert_eq!(u32::decode(&mut &evm_nonce_bytes[..]).unwrap(), 7);
    }

    #[test]
    fn pending_overlay_alias_reaped_account_and_absent_overrides_work() {
        let owner = AccountId32::from([0x77; 32]);
        let address = H160::from_slice(&[0x77; 20]);
        let backing = legacy_backing_account(address);
        let mut base: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        // Base storage has stale reserved funds on `owner`, but pending state reaped it.
        base.insert(
            system_account_key(&owner),
            SubtensorAccountInfo {
                nonce: 99,
                providers: 1,
                data: AccountData {
                    free: TaoBalance::from(1),
                    reserved: TaoBalance::from(9_999),
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode(),
        );

        let mut overlay = OverlayedChanges::<BlakeTwo256>::default();
        // Register alias only in the pending overlay and mark `owner` reaped in pending state.
        overlay.set_storage(evm_alias_key(address), Some(owner.encode()));
        overlay.set_storage(system_account_key(&owner), None);

        // Override balance to U256::MAX (must saturate to u64::MAX rao) and nonce to 0.
        apply_overlayed_changes(
            |key| base.get(key).cloned(),
            &mut overlay,
            address,
            Some(U256::MAX),
            Some(U256::zero()),
        );

        // Must NOT resurrect stale reserved/nonce from base storage after pending reap.
        let owner_info = decode_account(&mut overlay, &owner);
        assert_eq!(owner_info.data.free, TaoBalance::from(u64::MAX));
        assert_eq!(owner_info.data.reserved, TaoBalance::from(0));
        assert_eq!(owner_info.nonce, 0);
        assert_eq!(owner_info.providers, 1);

        let backing_info = decode_account(&mut overlay, &backing);
        assert_eq!(backing_info.nonce, 0);
        // Zero nonce clears EVM::AccountNonces so NoncePreservingAccountProvider sees 0.
        assert_eq!(
            overlay.storage(&evm_account_nonce_key(&backing)),
            Some(None)
        );
    }

    #[test]
    fn runtime_evm_visible_balance_matches_override_for_clean_locked_and_aliased_accounts() {
        use node_subtensor_runtime::{Balances, EVM, Runtime};

        sp_io::TestExternalities::default().execute_with(|| {
            let one_tao_rao = 1_000_000_000u64;
            let one_tao_wei = U256::from(one_tao_rao) * U256::from(WEI_PER_RAO);
            let one_rao_wei = U256::from(WEI_PER_RAO);

            // 1. Clean nonexistent account overridden to 1 TAO exposes EXACTLY 1 TAO (not 0.9999995 TAO).
            let clean = H160::repeat_byte(0x11);
            let recipient = legacy_backing_account(H160::repeat_byte(0x22));
            apply_override_into_ext(clean, Some(one_tao_wei), None);
            assert_eq!(EVM::account_basic(&clean).0.balance, one_tao_wei);
            // TotalIssuance was updated, so full 1 TAO transfer succeeds even from empty genesis.
            assert!(
                Balances::transfer(
                    &legacy_backing_account(clean),
                    &recipient,
                    TaoBalance::from(one_tao_rao),
                    ExistenceRequirement::KeepAlive,
                )
                .is_ok()
            );
            assert_eq!(EVM::account_basic(&clean).0.balance, U256::zero());

            // 2. Clean account overridden to 1 rao exposes EXACTLY 1 rao (previously exposed 0).
            let tiny = H160::repeat_byte(0x12);
            apply_override_into_ext(tiny, Some(one_rao_wei), None);
            assert_eq!(EVM::account_basic(&tiny).0.balance, one_rao_wei);
            // Overriding clean account back to 0 exposes 0 and drops its Balances provider.
            apply_override_into_ext(tiny, Some(U256::zero()), None);
            assert_eq!(EVM::account_basic(&tiny).0.balance, U256::zero());
            assert_eq!(
                Balances::reducible_balance(
                    &legacy_backing_account(tiny),
                    Preservation::Expendable,
                    Fortitude::Polite
                ),
                TaoBalance::zero()
            );

            // 3. Locked account (10 TAO lock) overridden to 1 TAO exposes EXACTLY 1 TAO and can spend it.
            let locked_addr = H160::repeat_byte(0x33);
            let locked_acct = legacy_backing_account(locked_addr);
            let _ = Balances::deposit_creating(&locked_acct, TaoBalance::from(50 * one_tao_rao));
            Balances::set_lock(
                *b"testlock",
                &locked_acct,
                TaoBalance::from(10 * one_tao_rao),
                WithdrawReasons::all(),
            );
            apply_override_into_ext(locked_addr, Some(one_tao_wei), None);
            assert_eq!(EVM::account_basic(&locked_addr).0.balance, one_tao_wei);
            assert!(
                Balances::transfer(
                    &locked_acct,
                    &recipient,
                    TaoBalance::from(one_tao_rao + 1),
                    ExistenceRequirement::AllowDeath,
                )
                .is_err()
            );
            assert!(
                Balances::transfer(
                    &locked_acct,
                    &recipient,
                    TaoBalance::from(one_tao_rao),
                    ExistenceRequirement::AllowDeath,
                )
                .is_ok()
            );
            assert_eq!(EVM::account_basic(&locked_addr).0.balance, U256::zero());

            // 4. Locked + reserved account (10 TAO lock, 4 TAO reserved => 6 TAO untouchable).
            let mixed_addr = H160::repeat_byte(0x44);
            let mixed_acct = legacy_backing_account(mixed_addr);
            let _ = Balances::deposit_creating(&mixed_acct, TaoBalance::from(50 * one_tao_rao));
            Balances::reserve(&mixed_acct, TaoBalance::from(4 * one_tao_rao)).unwrap();
            Balances::set_lock(
                *b"testlock",
                &mixed_acct,
                TaoBalance::from(10 * one_tao_rao),
                WithdrawReasons::all(),
            );
            apply_override_into_ext(mixed_addr, Some(one_tao_wei), None);
            assert_eq!(EVM::account_basic(&mixed_addr).0.balance, one_tao_wei);
            // Overriding locked account to 0 exposes 0 while preserving `free + reserved >= frozen`.
            apply_override_into_ext(mixed_addr, Some(U256::zero()), None);
            assert_eq!(EVM::account_basic(&mixed_addr).0.balance, U256::zero());
            assert_eq!(
                Balances::reducible_balance(
                    &mixed_acct,
                    Preservation::Expendable,
                    Fortitude::Polite
                ),
                TaoBalance::zero()
            );
            // Incoming 1 TAO deposit on the zeroed locked account immediately yields 1 TAO EVM balance.
            let _ = Balances::deposit_creating(&mixed_acct, TaoBalance::from(one_tao_rao));
            assert_eq!(EVM::account_basic(&mixed_addr).0.balance, one_tao_wei);

            // 5. Protected HashedAccounts::EvmAliases owner with a lock overridden to 1 TAO.
            let owner = AccountId32::from([0x55; 32]);
            let alias = H160::from_slice(&[0x55; 20]);
            sp_io::storage::set(&evm_alias_key(alias), &owner.encode());
            let _ = Balances::deposit_creating(&owner, TaoBalance::from(20 * one_tao_rao));
            Balances::set_lock(
                *b"testlock",
                &owner,
                TaoBalance::from(8 * one_tao_rao),
                WithdrawReasons::all(),
            );
            apply_override_into_ext(alias, Some(one_tao_wei), Some(U256::from(5)));
            assert_eq!(EVM::account_basic(&alias).0.balance, one_tao_wei);
            assert_eq!(EVM::account_basic(&alias).0.nonce, U256::from(5));
            assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&owner), 0);
        });
    }

    #[test]
    fn reserved_account_provider_accounting_matches_pallet_balances() {
        use node_subtensor_runtime::{Balances, EVM, Runtime};

        sp_io::TestExternalities::default().execute_with(|| {
            let ed = node_subtensor_runtime::ExistentialDeposit::get();
            let one_tao_rao = 1_000_000_000u64;
            let one_tao_wei = U256::from(one_tao_rao) * U256::from(WEI_PER_RAO);
            let recipient = legacy_backing_account(H160::repeat_byte(0x99));

            // 1. Account with `free == 0`, `reserved >= ED`, and an external provider (`providers == 1`,
            //    `consumers == 1`): Balances does not hold a provider yet, so overriding `balance > 0`
            //    must increment `providers` to 2 just like `Balances::deposit_creating`, allowing a later
            //    full `AllowDeath` withdrawal back to `free == 0` and `providers == 1`.
            let ext_addr = H160::repeat_byte(0x61);
            let ext_acct = legacy_backing_account(ext_addr);
            let _ = Balances::deposit_creating(&ext_acct, TaoBalance::from(5 * one_tao_rao));
            Balances::reserve(&ext_acct, TaoBalance::from(4 * one_tao_rao)).unwrap();
            frame_system::Pallet::<Runtime>::inc_providers(&ext_acct);
            Balances::transfer(
                &ext_acct,
                &recipient,
                TaoBalance::from(one_tao_rao),
                ExistenceRequirement::AllowDeath,
            )
            .unwrap();
            assert_eq!(Balances::free_balance(&ext_acct), TaoBalance::zero());
            assert_eq!(
                Balances::reserved_balance(&ext_acct),
                TaoBalance::from(4 * one_tao_rao)
            );
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 1);
            assert_eq!(frame_system::Pallet::<Runtime>::consumers(&ext_acct), 1);

            apply_override_into_ext(ext_addr, Some(one_tao_wei), None);
            assert_eq!(EVM::account_basic(&ext_addr).0.balance, one_tao_wei);
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 2);
            Balances::transfer(
                &ext_acct,
                &recipient,
                TaoBalance::from(one_tao_rao).saturating_add(ed),
                ExistenceRequirement::AllowDeath,
            )
            .unwrap();
            assert_eq!(Balances::free_balance(&ext_acct), TaoBalance::zero());
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 1);

            // 2. Account with `free >= ED`, `reserved >= ED`, `providers == 2` (Balances + external):
            //    overriding `balance = 0` drops Balances' provider (`providers == 1`), and a subsequent
            //    deposit restores `providers == 2` without leaking a phantom provider.
            apply_override_into_ext(ext_addr, Some(one_tao_wei), None);
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 2);
            apply_override_into_ext(ext_addr, Some(U256::zero()), None);
            assert_eq!(EVM::account_basic(&ext_addr).0.balance, U256::zero());
            assert_eq!(Balances::free_balance(&ext_acct), TaoBalance::zero());
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 1);
            let _ = Balances::deposit_creating(&ext_acct, TaoBalance::from(one_tao_rao));
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&ext_acct), 2);

            // 3. Pre-upgrade legacy account with `free >= ED`, `reserved >= ED`, `consumers == 0`,
            //    and `providers == 1`: overriding `balance = 0` must keep the sole Balances provider
            //    alive (`free == ED`, `providers == 1`) while exposing 0 EVM balance.
            let legacy_addr = H160::repeat_byte(0x62);
            let legacy_acct = legacy_backing_account(legacy_addr);
            let legacy_info = SubtensorAccountInfo {
                nonce: 0,
                consumers: 0,
                providers: 1,
                sufficients: 0,
                data: AccountData {
                    free: TaoBalance::from(5 * one_tao_rao),
                    reserved: TaoBalance::from(2 * one_tao_rao),
                    frozen: TaoBalance::zero(),
                    flags: pallet_balances::ExtraFlags::old_logic(),
                },
            };
            sp_io::storage::set(&system_account_key(&legacy_acct), &legacy_info.encode());

            apply_override_into_ext(legacy_addr, Some(U256::zero()), None);
            assert_eq!(EVM::account_basic(&legacy_addr).0.balance, U256::zero());
            assert_eq!(Balances::free_balance(&legacy_acct), ed);
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&legacy_acct), 1);
            let _ = Balances::deposit_creating(&legacy_acct, TaoBalance::from(one_tao_rao));
            assert_eq!(EVM::account_basic(&legacy_addr).0.balance, one_tao_wei);
            assert_eq!(frame_system::Pallet::<Runtime>::providers(&legacy_acct), 1);
        });
    }

    #[test]
    fn storage_keys_match_runtime_storage_map_definitions() {
        let account = AccountId32::from([0x55; 32]);
        assert_eq!(
            system_account_key(&account),
            frame_system::Account::<node_subtensor_runtime::Runtime>::hashed_key_for(&account)
        );
        assert_eq!(
            balances_total_issuance_key(),
            pallet_balances::TotalIssuance::<node_subtensor_runtime::Runtime>::hashed_key()
                .to_vec()
        );
    }
}
