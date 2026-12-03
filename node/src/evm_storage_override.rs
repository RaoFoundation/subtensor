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
    AccountId32,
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

fn wei_to_rao(wei: U256) -> TaoBalance {
    let rao = wei.checked_div(U256::from(WEI_PER_RAO)).unwrap_or_default();
    let clamped = if rao > U256::from(u64::MAX) {
        u64::MAX
    } else {
        rao.as_u64()
    };
    TaoBalance::from(clamped)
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
        let rao = wei_to_rao(balance);
        info.data.free = rao;
        if !rao.is_zero() && info.providers == 0 && info.sufficients == 0 {
            info.providers = 1;
        }
        overlayed_changes.set_storage(account_key, Some(info.encode()));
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

    use sp_runtime::traits::BlakeTwo256;

    fn decode_account(
        overlay: &mut OverlayedChanges<BlakeTwo256>,
        account: &AccountId32,
    ) -> SubtensorAccountInfo {
        let key = system_account_key(account);
        let bytes = overlay.storage(&key).unwrap().unwrap();
        SubtensorAccountInfo::decode(&mut &bytes[..]).unwrap()
    }

    #[test]
    fn ordinary_account_overrides_balance_in_rao_and_nonce_on_backing_account() {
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
        assert_eq!(updated.data.free, TaoBalance::from(42_000_000_000u64));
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

        // Balance updates on the protected owner without touching its native nonce.
        let owner_info = decode_account(&mut overlay, &owner);
        assert_eq!(owner_info.data.free, TaoBalance::from(100_000_000_000u64));
        assert_eq!(owner_info.data.reserved, TaoBalance::from(500u64));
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
    fn storage_keys_match_runtime_storage_map_definitions() {
        let account = AccountId32::from([0x55; 32]);
        assert_eq!(
            system_account_key(&account),
            frame_system::Account::<node_subtensor_runtime::Runtime>::hashed_key_for(&account)
        );
    }
}
