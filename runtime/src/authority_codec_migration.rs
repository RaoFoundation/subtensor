//! Rewrite raw 32-byte legacy authority keys using standard derived enum SCALE.

use crate::Runtime;
use codec::{Compact, Decode, DecodeAll, Encode};
use frame_support::{
    StoragePrefixedMap, pallet_prelude::*, storage::unhashed, traits::OnRuntimeUpgrade,
};
use sp_core::hashing::{twox_64, twox_128};
use sp_std::{vec, vec::Vec};
use subtensor_pq_consensus::PqAuthorityId;

const FLAG: &[u8] = b":authority_codec_v2:";
const GRANDPA_WELL_KNOWN: &[u8] = b":grandpa_authorities";

fn storage_key(pallet: &[u8], item: &[u8]) -> Vec<u8> {
    [twox_128(pallet), twox_128(item)].concat()
}

fn aura_authorities_key() -> Vec<u8> {
    storage_key(b"Aura", b"Authorities")
}

fn grandpa_authorities_key() -> Vec<u8> {
    storage_key(b"Grandpa", b"Authorities")
}

#[cfg(any(test, feature = "try-runtime"))]
fn author_key_hash(encoded_authority: &[u8]) -> [u8; 8] {
    twox_64(encoded_authority)
}

#[cfg(feature = "try-runtime")]
fn snapshot_shield_entries() -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = pallet_shield::AuthorKeys::<Runtime>::final_prefix();
    let mut entries = Vec::new();
    let mut next = sp_io::storage::next_key(&prefix);
    while let Some(key) = next {
        if !key.starts_with(&prefix) {
            break;
        }
        if let Some(value) = sp_io::storage::get(&key) {
            entries.push((key.clone(), value.to_vec()));
        }
        next = sp_io::storage::next_key(&key);
    }
    entries
}

/// Aura authorities for runtime APIs, valid before `MigrateAuthorityCodec` has run.
///
/// The first block after `set_code` is authored and imported by calling
/// `AuraApi_authorities` on the parent state, where `:code` is already the new
/// runtime but storage still holds raw 32-byte legacy keys. Decoding that with
/// the derived enum `PqAuthorityId` codec fails and yields an empty set, halting
/// the chain before the migration block can be built. Until the migration flag
/// exists, decode by the exact legacy stride instead.
pub fn aura_authorities_before_migration() -> Option<Vec<PqAuthorityId>> {
    if unhashed::exists(FLAG) {
        return None;
    }
    let raw = unhashed::get_raw(&aura_authorities_key())?;
    let canonical = legacy_list(&raw, 32)?;
    Vec::<PqAuthorityId>::decode_all(&mut canonical.as_slice()).ok()
}

/// Current Aura authorities in canonical `PqAuthorityId` form, valid both before
/// and after `MigrateAuthorityCodec` runs.
pub fn current_aura_authorities() -> Vec<PqAuthorityId> {
    aura_authorities_before_migration()
        .unwrap_or_else(|| pallet_aura::Authorities::<Runtime>::get().into_inner())
}

/// Raw 32-byte legacy Aura authorities for `AuraApi::authorities()`.
///
/// Keeps the runtime-first rollout wire-compatible with v498 nodes (which decode
/// `AuraApi_authorities` as `Vec<sp_consensus_aura::sr25519::AuthorityId>`) prior
/// to PQ activation. Once any PQ authority is active, returns an empty list so
/// un-upgraded v498 nodes fail closed instead of misdecoding tagged PQ keys.
pub fn legacy_aura_authorities_for_v498() -> Vec<sp_consensus_aura::sr25519::AuthorityId> {
    current_aura_authorities()
        .into_iter()
        .map(|id| {
            id.legacy_bytes()
                .copied()
                .map(sp_core::sr25519::Public::from_raw)
                .map(Into::into)
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// GRANDPA authorities for runtime APIs, valid before `MigrateAuthorityCodec` has run.
pub fn grandpa_authorities_before_migration() -> Option<Vec<(PqAuthorityId, u64)>> {
    if unhashed::exists(FLAG) {
        return None;
    }
    let raw = unhashed::get_raw(&grandpa_authorities_key())?;
    let canonical = legacy_list(&raw, 40)?;
    Vec::<(PqAuthorityId, u64)>::decode_all(&mut canonical.as_slice()).ok()
}

/// Current GRANDPA authorities in canonical `(PqAuthorityId, u64)` form, valid both
/// before and after `MigrateAuthorityCodec` runs.
pub fn current_grandpa_authorities() -> Vec<(PqAuthorityId, u64)> {
    grandpa_authorities_before_migration()
        .unwrap_or_else(pallet_grandpa::Pallet::<Runtime>::grandpa_authorities)
}

/// Raw 32-byte legacy GRANDPA authorities for `GrandpaApi::grandpa_authorities()`.
///
/// Keeps the runtime-first rollout wire-compatible with v498 nodes (which decode
/// `GrandpaApi_grandpa_authorities` as `Vec<(sp_consensus_grandpa::AuthorityId, u64)>`
/// with raw 32-byte Ed25519 keys) prior to PQ activation. Once any PQ authority is
/// active, returns an empty list so un-upgraded v498 nodes fail closed instead of
/// misdecoding tagged PQ keys.
pub fn legacy_grandpa_authorities_for_v498() -> sp_consensus_grandpa::LegacyAuthorityList {
    sp_consensus_grandpa::legacy_authority_list(&current_grandpa_authorities())
}

pub struct MigrateAuthorityCodec;
impl OnRuntimeUpgrade for MigrateAuthorityCodec {
    fn on_runtime_upgrade() -> Weight {
        if unhashed::get_raw(FLAG).is_some() {
            return <Runtime as frame_system::Config>::DbWeight::get().reads(1);
        }
        let mut migrated = 0u32;
        let mut unchanged = 0u32;
        let mut weight = <Runtime as frame_system::Config>::DbWeight::get().reads_writes(1, 1);
        for (key, element_len) in [
            (aura_authorities_key(), 32),
            (grandpa_authorities_key(), 40),
        ] {
            weight += <Runtime as frame_system::Config>::DbWeight::get().reads(1);
            if let Some(raw) = unhashed::get_raw(&key) {
                if let Some(new) = legacy_list(&raw, element_len) {
                    if new != raw {
                        unhashed::put_raw(&key, &new);
                        migrated += 1;
                        weight += <Runtime as frame_system::Config>::DbWeight::get().writes(1);
                    } else {
                        unchanged += 1;
                    }
                } else {
                    unchanged += 1;
                }
            }
        }
        weight += <Runtime as frame_system::Config>::DbWeight::get().reads(1);
        if let Some(raw) = unhashed::get_raw(GRANDPA_WELL_KNOWN)
            && let Some((version, encoded)) = raw.split_first()
            && let Some(list) = legacy_list(encoded, 40)
        {
            if list != encoded {
                let mut new = vec![*version];
                new.extend(list);
                unhashed::put_raw(GRANDPA_WELL_KNOWN, &new);
                migrated += 1;
                weight += <Runtime as frame_system::Config>::DbWeight::get().writes(1);
            } else {
                unchanged += 1;
            }
        }
        // Shield keys use Twox64Concat(AuraId). Every pre-500 legacy key has an exact
        // 32-byte raw suffix with `key[32..40] == twox_64(suffix)`, whereas every
        // canonical `PqAuthorityId` encodes to at least 33 bytes (`0x00 || 32B` or `0x01 || ...`).
        let prefix = pallet_shield::AuthorKeys::<Runtime>::final_prefix();
        let mut old_keys = Vec::new();
        let mut next = sp_io::storage::next_key(&prefix);
        while let Some(key) = next {
            weight += <Runtime as frame_system::Config>::DbWeight::get().reads(1);
            if !key.starts_with(&prefix) {
                break;
            }
            old_keys.push(key.clone());
            next = sp_io::storage::next_key(&key);
        }
        for key in old_keys {
            let Some(hash) = key.get(32..40) else {
                log::warn!(target: "runtime", "authority codec migration: skipping short shield storage key");
                continue;
            };
            let Some(suffix) = key.get(40..) else {
                continue;
            };
            let Ok(raw_authority) = <[u8; 32]>::try_from(suffix) else {
                unchanged += 1;
                continue;
            };
            if hash != twox_64(suffix).as_slice() {
                log::warn!(target: "runtime", "authority codec migration: skipping shield storage key with mismatched twox_64 hash");
                continue;
            }
            if let Some(value) = sp_io::storage::get(&key) {
                let authority = PqAuthorityId::Legacy(raw_authority);
                let new_key = pallet_shield::AuthorKeys::<Runtime>::hashed_key_for(authority);
                weight += <Runtime as frame_system::Config>::DbWeight::get().reads(2);
                if !sp_io::storage::exists(&new_key) {
                    sp_io::storage::set(&new_key, &value);
                    weight += <Runtime as frame_system::Config>::DbWeight::get().writes(1);
                }
                sp_io::storage::clear(&key);
                migrated += 1;
                weight += <Runtime as frame_system::Config>::DbWeight::get().writes(1);
            }
        }
        unhashed::put_raw(FLAG, &[1]);
        log::info!(target: "runtime", "authority codec migration: {migrated} migrated, {unchanged} already valid");
        weight
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        let already_migrated = unhashed::get_raw(FLAG).is_some();
        let aura = unhashed::get_raw(&aura_authorities_key());
        let grandpa = unhashed::get_raw(&grandpa_authorities_key());
        let versioned = unhashed::get_raw(GRANDPA_WELL_KNOWN);
        let shield_entries = snapshot_shield_entries();
        Ok((already_migrated, aura, grandpa, versioned, shield_entries).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        use frame_support::ensure;
        type PreState = (
            bool,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            Vec<(Vec<u8>, Vec<u8>)>,
        );
        let (already_migrated, aura, grandpa, versioned, shield_entries): PreState =
            Decode::decode(&mut &state[..]).map_err(|_| "invalid authority pre-upgrade state")?;

        ensure!(
            unhashed::get_raw(FLAG) == Some(vec![1]),
            "migration flag not set"
        );

        if already_migrated {
            ensure!(
                unhashed::get_raw(&aura_authorities_key()) == aura,
                "Aura authorities changed on already-migrated runtime"
            );
            ensure!(
                unhashed::get_raw(&grandpa_authorities_key()) == grandpa,
                "GRANDPA authorities changed on already-migrated runtime"
            );
            ensure!(
                unhashed::get_raw(GRANDPA_WELL_KNOWN) == versioned,
                "versioned GRANDPA authorities changed on already-migrated runtime"
            );
            ensure!(
                snapshot_shield_entries() == shield_entries,
                "Shield AuthorKeys changed on already-migrated runtime"
            );
            if let Some(after) = unhashed::get_raw(&aura_authorities_key()) {
                Vec::<PqAuthorityId>::decode_all(&mut &after[..])
                    .map_err(|_| "already-migrated Aura authorities fail to decode")?;
            }
            if let Some(after) = unhashed::get_raw(&grandpa_authorities_key()) {
                Vec::<(PqAuthorityId, u64)>::decode_all(&mut &after[..])
                    .map_err(|_| "already-migrated GRANDPA authorities fail to decode")?;
            }
            return Ok(());
        }

        for (before, key, weighted) in [
            (aura, aura_authorities_key(), false),
            (grandpa, grandpa_authorities_key(), true),
        ] {
            let Some(before) = before else { continue };
            let after = unhashed::get_raw(&key).ok_or("authority storage removed")?;
            if let Some(expected) = legacy_list(&before, if weighted { 40 } else { 32 }) {
                ensure!(after == expected, "legacy list not migrated exactly");
                let before_keys =
                    raw_legacy_keys(&before, weighted).ok_or("invalid old authorities")?;
                let after_keys = if weighted {
                    Vec::<(PqAuthorityId, u64)>::decode_all(&mut &after[..])
                        .map_err(|_| "invalid migrated weighted authorities")?
                        .into_iter()
                        .map(|(key, weight)| (key.legacy_bytes().copied(), weight))
                        .collect::<Vec<_>>()
                } else {
                    Vec::<PqAuthorityId>::decode_all(&mut &after[..])
                        .map_err(|_| "invalid migrated authorities")?
                        .iter()
                        .map(|key| (key.legacy_bytes().copied(), 1))
                        .collect()
                };
                ensure!(
                    before_keys == after_keys,
                    "authority values or weights changed"
                );
            } else {
                ensure!(
                    after == before,
                    "non-legacy authority list was unexpectedly mutated"
                );
                if weighted {
                    Vec::<(PqAuthorityId, u64)>::decode_all(&mut &after[..])
                        .map_err(|_| "invalid canonical weighted authorities")?;
                } else {
                    Vec::<PqAuthorityId>::decode_all(&mut &after[..])
                        .map_err(|_| "invalid canonical authorities")?;
                }
            }
        }
        if let Some(before) = versioned {
            let (version, encoded) = before
                .split_first()
                .ok_or("invalid versioned GRANDPA storage")?;
            ensure!(!encoded.is_empty(), "invalid versioned GRANDPA storage");
            let after =
                unhashed::get_raw(GRANDPA_WELL_KNOWN).ok_or("versioned GRANDPA storage removed")?;
            if let Some(list) = legacy_list(encoded, 40) {
                let expected = [vec![*version], list].concat();
                ensure!(
                    after == expected,
                    "versioned GRANDPA list not migrated exactly"
                );
            } else {
                ensure!(
                    after == before,
                    "non-legacy versioned GRANDPA list was unexpectedly mutated"
                );
            }
        }
        for (old_key, old_value) in &shield_entries {
            if let (Some(hash), Some(suffix)) = (old_key.get(32..40), old_key.get(40..))
                && let Ok(raw_authority) = <[u8; 32]>::try_from(suffix)
                && hash == author_key_hash(suffix).as_slice()
            {
                ensure!(
                    sp_io::storage::get(old_key).is_none(),
                    "legacy Shield AuthorKeys entry was not cleared"
                );
                let new_key = pallet_shield::AuthorKeys::<Runtime>::hashed_key_for(
                    PqAuthorityId::Legacy(raw_authority),
                );
                let expected_value = shield_entries
                    .iter()
                    .find(|(k, _)| k == &new_key)
                    .map(|(_, v)| v.as_slice())
                    .unwrap_or(old_value.as_slice());
                ensure!(
                    sp_io::storage::get(&new_key).as_deref() == Some(expected_value),
                    "migrated Shield AuthorKeys value mismatch"
                );
            } else {
                ensure!(
                    sp_io::storage::get(old_key).as_deref() == Some(old_value.as_slice()),
                    "non-legacy Shield AuthorKeys entry changed"
                );
            }
        }
        Ok(())
    }
}

#[cfg(feature = "try-runtime")]
fn raw_legacy_keys(raw: &[u8], weighted: bool) -> Option<Vec<(Option<[u8; 32]>, u64)>> {
    let element_len = if weighted { 40 } else { 32 };
    let mut input = raw;
    let count = Compact::<u32>::decode(&mut input).ok()?.0 as usize;
    if input.len() != count.checked_mul(element_len)? {
        return None;
    }
    input
        .chunks_exact(element_len)
        .map(|element| {
            let key = element.get(..32)?.try_into().ok()?;
            let weight = if weighted {
                u64::from_le_bytes(element.get(32..)?.try_into().ok()?)
            } else {
                1
            };
            Some((Some(key), weight))
        })
        .collect()
}

/// Only exact fixed-size legacy lists are eligible. Any non-empty canonical
/// `PqAuthorityId` list has element length `>= 33` (or `>= 41` weighted) and
/// can never match the raw `count * 32` / `count * 40` byte length.
fn legacy_list(raw: &[u8], element_len: usize) -> Option<Vec<u8>> {
    let mut input = raw;
    let count = Compact::<u32>::decode(&mut input).ok()?.0 as usize;
    if input.len() != count.checked_mul(element_len)? {
        return None;
    }
    let mut output = Compact(count as u32).encode();
    for element in input.chunks_exact(element_len) {
        let key = PqAuthorityId::Legacy(element.get(..32)?.try_into().ok()?);
        output.extend(key.encode());
        output.extend(element.get(32..)?);
    }
    Some(output)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use subtensor_pq_consensus::ConsensusSchemeId;

    fn legacy_shield_key(raw: &[u8; 32]) -> Vec<u8> {
        [
            pallet_shield::AuthorKeys::<Runtime>::final_prefix().to_vec(),
            author_key_hash(raw).to_vec(),
            raw.to_vec(),
        ]
        .concat()
    }

    #[test]
    fn runtime_api_fallback_preserves_current_and_malformed_lists() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let keys = [
                PqAuthorityId::Legacy([0x84; 32]),
                PqAuthorityId::Legacy([0x42; 32]),
            ];
            unhashed::put_raw(&aura_authorities_key(), &keys.encode());
            assert!(aura_authorities_before_migration().is_none());

            unhashed::put_raw(FLAG, &[1]);
            unhashed::put_raw(&aura_authorities_key(), &[8, 0x84]);
            unhashed::put_raw(&grandpa_authorities_key(), &[4, 0x84]);
            assert!(aura_authorities_before_migration().is_none());
            assert!(grandpa_authorities_before_migration().is_none());
            assert_eq!(
                <crate::FindAuraAuthors as pallet_shield::FindAuthors<Runtime>>::find_current_author(),
                None
            );
        });
    }

    #[test]
    fn runtime_api_reads_unmigrated_legacy_authorities() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let keys =
                [0x84, 0x42, 0x00, 0x01, 0x81, 0x10].map(|byte| PqAuthorityId::Legacy([byte; 32]));
            let aura_raw = keys.iter().fold(Compact(6u32).encode(), |mut raw, key| {
                raw.extend(key.legacy_bytes().expect("legacy"));
                raw
            });
            let grandpa_raw = keys.iter().fold(Compact(6u32).encode(), |mut raw, key| {
                raw.extend(key.legacy_bytes().expect("legacy"));
                raw.extend(1u64.encode());
                raw
            });
            unhashed::put_raw(&aura_authorities_key(), &aura_raw);
            unhashed::put_raw(&grandpa_authorities_key(), &grandpa_raw);
            assert!(pallet_aura::Authorities::<Runtime>::get().len() != keys.len());
            assert_eq!(aura_authorities_before_migration(), Some(keys.to_vec()));
            assert_eq!(
                grandpa_authorities_before_migration(),
                Some(keys.iter().cloned().map(|key| (key, 1)).collect::<Vec<_>>())
            );
            MigrateAuthorityCodec::on_runtime_upgrade();
            assert_eq!(aura_authorities_before_migration(), None);
            assert_eq!(grandpa_authorities_before_migration(), None);
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                keys.to_vec()
            );
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                keys.iter().cloned().map(|key| (key, 1)).collect::<Vec<_>>()
            );
        });
    }

    #[test]
    fn exact_legacy_list_reencodes_every_legacy_key_with_enum_discriminant() {
        let mut raw = Compact(3u32).encode();
        for tag in [0x82, 0x00, 0x42] {
            raw.extend([tag; 32]);
        }
        let encoded = legacy_list(&raw, 32).expect("exact legacy list");
        let expected = vec![
            PqAuthorityId::Legacy([0x82; 32]),
            PqAuthorityId::Legacy([0x00; 32]),
            PqAuthorityId::Legacy([0x42; 32]),
        ]
        .encode();
        assert_eq!(encoded, expected);
    }

    #[test]
    fn weighted_legacy_list_preserves_weights() {
        let mut raw = Compact(2u32).encode();
        raw.extend([0x81; 32]);
        raw.extend(7u64.encode());
        raw.extend([0x42; 32]);
        raw.extend(9u64.encode());
        let encoded = legacy_list(&raw, 40).expect("exact weighted list");
        let expected = vec![
            (PqAuthorityId::Legacy([0x81; 32]), 7u64),
            (PqAuthorityId::Legacy([0x42; 32]), 9u64),
        ]
        .encode();
        assert_eq!(encoded, expected);
    }

    #[test]
    fn externalities_migrate_all_legacy_lists_and_are_idempotent() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let keys = [0x42, 0x82, 0x00, 0x01].map(|byte| PqAuthorityId::Legacy([byte; 32]));
            let aura_raw = keys.iter().fold(Compact(4u32).encode(), |mut raw, key| {
                raw.extend(key.legacy_bytes().expect("legacy"));
                raw
            });
            let grandpa_raw = keys.iter().fold(
                Compact(4u32).encode(),
                |mut raw: Vec<u8>, key: &PqAuthorityId| {
                    raw.extend((key.legacy_bytes().expect("legacy"), 1u64).encode());
                    raw
                },
            );
            unhashed::put_raw(&aura_authorities_key(), &aura_raw);
            unhashed::put_raw(&grandpa_authorities_key(), &grandpa_raw);
            unhashed::put_raw(GRANDPA_WELL_KNOWN, &[vec![1], grandpa_raw.clone()].concat());
            let weight = MigrateAuthorityCodec::on_runtime_upgrade();
            assert!(weight.ref_time() > 0);
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                keys
            );
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                keys.iter().map(|key| (key.clone(), 1)).collect::<Vec<_>>()
            );
            assert_eq!(
                unhashed::get_raw(&aura_authorities_key()).expect("Aura"),
                keys.to_vec().encode()
            );
            let after = unhashed::get_raw(&grandpa_authorities_key()).expect("GRANDPA");
            assert_eq!(
                unhashed::get_raw(GRANDPA_WELL_KNOWN).expect("versioned GRANDPA"),
                [vec![1], after.clone()].concat()
            );
            MigrateAuthorityCodec::on_runtime_upgrade();
            assert_eq!(unhashed::get_raw(&grandpa_authorities_key()), Some(after));
        });
    }

    #[test]
    fn externalities_migrate_noncolliding_legacy_raw_bytes_to_enum_scale() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let raw = [vec![4], [0x42; 32].to_vec()].concat();
            unhashed::put_raw(&aura_authorities_key(), &raw);
            MigrateAuthorityCodec::on_runtime_upgrade();
            assert_eq!(
                unhashed::get_raw(&aura_authorities_key()),
                Some(vec![PqAuthorityId::Legacy([0x42; 32])].encode())
            );
        });
    }

    #[test]
    fn rejects_pq_and_malformed_lists() {
        let mut raw = Compact(1u32).encode();
        raw.extend(
            PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![1; 1312])
                .expect("valid key")
                .encode(),
        );
        assert!(legacy_list(&raw, 32).is_none());
        assert!(legacy_list(&[4, 1, 2], 32).is_none());
    }

    #[test]
    fn migrated_shield_map_keys_migrate_all_legacy_entries_without_overwriting_existing() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let key_a = PqAuthorityId::Legacy([0x82; 32]);
            let key_b = PqAuthorityId::Legacy([0x42; 32]);
            let key_c = PqAuthorityId::Legacy([0x00; 32]);
            let val_a: BoundedVec<u8, ConstU32<2048>> = vec![7, 8, 9].try_into().unwrap();
            let val_b: BoundedVec<u8, ConstU32<2048>> = vec![1, 2, 3].try_into().unwrap();
            let val_c_stale: BoundedVec<u8, ConstU32<2048>> = vec![4, 5, 6].try_into().unwrap();
            let val_c_fresh: BoundedVec<u8, ConstU32<2048>> = vec![9, 9, 9].try_into().unwrap();

            let old_key_a = legacy_shield_key(&[0x82; 32]);
            let old_key_b = legacy_shield_key(&[0x42; 32]);
            let old_key_c = legacy_shield_key(&[0x00; 32]);
            sp_io::storage::set(&old_key_a, &val_a.encode());
            sp_io::storage::set(&old_key_b, &val_b.encode());
            sp_io::storage::set(&old_key_c, &val_c_stale.encode());
            // Pre-existing canonical entry for key_c must not be overwritten by stale legacy key.
            pallet_shield::AuthorKeys::<Runtime>::insert(&key_c, &val_c_fresh);

            MigrateAuthorityCodec::on_runtime_upgrade();

            assert_eq!(
                pallet_shield::AuthorKeys::<Runtime>::get(&key_a),
                Some(val_a)
            );
            assert_eq!(
                pallet_shield::AuthorKeys::<Runtime>::get(&key_b),
                Some(val_b)
            );
            assert_eq!(
                pallet_shield::AuthorKeys::<Runtime>::get(&key_c),
                Some(val_c_fresh)
            );
            assert!(sp_io::storage::get(&old_key_a).is_none());
            assert!(sp_io::storage::get(&old_key_b).is_none());
            assert!(sp_io::storage::get(&old_key_c).is_none());
        });
    }

    #[cfg(feature = "try-runtime")]
    #[test]
    fn try_runtime_checks_survive_the_following_grandpa_v5_migration() {
        type GrandpaMigration = pallet_grandpa::migrations::MigrateV4ToV5<Runtime>;

        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let aura_raw = [vec![4], [0x82; 32].to_vec()].concat();
            let grandpa_raw = [vec![4], [0x83; 32].to_vec(), 3u64.encode()].concat();
            let shield_old_key = legacy_shield_key(&[0x42; 32]);
            let shield_val: BoundedVec<u8, ConstU32<2048>> = vec![11, 22, 33].try_into().unwrap();
            unhashed::put_raw(&aura_authorities_key(), &aura_raw);
            unhashed::put_raw(&grandpa_authorities_key(), &grandpa_raw);
            unhashed::put_raw(GRANDPA_WELL_KNOWN, &[vec![1], grandpa_raw].concat());
            sp_io::storage::set(&shield_old_key, &shield_val.encode());
            frame_support::traits::StorageVersion::new(4).put::<pallet_grandpa::Pallet<Runtime>>();

            let pre = MigrateAuthorityCodec::pre_upgrade().unwrap();
            MigrateAuthorityCodec::on_runtime_upgrade();
            MigrateAuthorityCodec::post_upgrade(pre).unwrap();
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                vec![PqAuthorityId::Legacy([0x82; 32])]
            );
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                vec![(PqAuthorityId::Legacy([0x83; 32]), 3)]
            );
            assert_eq!(
                pallet_shield::AuthorKeys::<Runtime>::get(PqAuthorityId::Legacy([0x42; 32])),
                Some(shield_val)
            );
            assert!(sp_io::storage::get(&shield_old_key).is_none());

            let pre = GrandpaMigration::pre_upgrade().unwrap();
            GrandpaMigration::on_runtime_upgrade();
            GrandpaMigration::post_upgrade(pre).unwrap();
            assert!(unhashed::get_raw(GRANDPA_WELL_KNOWN).is_none());
        });
    }

    #[cfg(feature = "try-runtime")]
    #[test]
    fn try_runtime_is_idempotent_on_repeated_upgrades_with_legacy_pq_and_shield_keys() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            // First upgrade: migrate raw legacy keys + Shield AuthorKeys.
            let aura_raw = [vec![8], [0x82; 32].to_vec(), [0x42; 32].to_vec()].concat();
            let grandpa_raw = [
                vec![8],
                [0x83; 32].to_vec(),
                1u64.encode(),
                [0x00; 32].to_vec(),
                2u64.encode(),
            ]
            .concat();
            let shield_old_a = legacy_shield_key(&[0x82; 32]);
            let shield_old_b = legacy_shield_key(&[0x42; 32]);
            let val_a: BoundedVec<u8, ConstU32<2048>> = vec![1, 2].try_into().unwrap();
            let val_b: BoundedVec<u8, ConstU32<2048>> = vec![3, 4].try_into().unwrap();
            unhashed::put_raw(&aura_authorities_key(), &aura_raw);
            unhashed::put_raw(&grandpa_authorities_key(), &grandpa_raw);
            sp_io::storage::set(&shield_old_a, &val_a.encode());
            sp_io::storage::set(&shield_old_b, &val_b.encode());

            let pre1 = MigrateAuthorityCodec::pre_upgrade().unwrap();
            MigrateAuthorityCodec::on_runtime_upgrade();
            MigrateAuthorityCodec::post_upgrade(pre1).unwrap();

            // Second upgrade: repeated run over already-migrated legacy keys.
            let pre2 = MigrateAuthorityCodec::pre_upgrade().unwrap();
            MigrateAuthorityCodec::on_runtime_upgrade();
            MigrateAuthorityCodec::post_upgrade(pre2).unwrap();

            // Third upgrade: after PQ keys (SLH + ML-DSA) have been installed into Aura, GRANDPA, and Shield.
            let pq_slh =
                PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, vec![5; 32]).unwrap();
            let pq_ml = PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![6; 1312]).unwrap();
            pallet_aura::Authorities::<Runtime>::put(
                BoundedVec::try_from(vec![pq_slh.clone(), pq_ml.clone()]).unwrap(),
            );
            pallet_grandpa::Authorities::<Runtime>::put(frame_support::WeakBoundedVec::force_from(
                vec![(pq_slh.clone(), 1), (pq_ml.clone(), 1)],
                None,
            ));
            pallet_shield::AuthorKeys::<Runtime>::insert(&pq_slh, &val_a);
            pallet_shield::AuthorKeys::<Runtime>::insert(&pq_ml, &val_b);

            let pre3 = MigrateAuthorityCodec::pre_upgrade().unwrap();
            MigrateAuthorityCodec::on_runtime_upgrade();
            MigrateAuthorityCodec::post_upgrade(pre3).unwrap();
        });
    }

    // Runtime-first rollout must preserve exact 32-byte untagged AuraApi::authorities()
    // wire compatibility for v498 nodes before PQ activation, fail closed once PQ activates,
    // and expose canonical tagged authorities on PqConsensusApi::aura_authorities() throughout.
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    fn aura_api_authorities_stays_v498_compatible_pre_pq_and_fails_closed_post_pq() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let key_a = [0x82u8; 32];
            let key_b = [0x42u8; 32];
            let legacy_wire = [vec![8u8], key_a.to_vec(), key_b.to_vec()].concat();
            unhashed::put_raw(&aura_authorities_key(), &legacy_wire);

            // Before MigrateAuthorityCodec runs: v498 AuraApi decodes exact 32-byte keys.
            let pre_v498 = legacy_aura_authorities_for_v498();
            assert_eq!(pre_v498.encode(), legacy_wire);
            assert_eq!(
                Vec::<sp_consensus_aura::sr25519::AuthorityId>::decode_all(
                    &mut pre_v498.encode().as_slice()
                )
                .unwrap(),
                vec![
                    sp_core::sr25519::Public::from_raw(key_a).into(),
                    sp_core::sr25519::Public::from_raw(key_b).into(),
                ]
            );
            assert_eq!(
                current_aura_authorities(),
                vec![PqAuthorityId::Legacy(key_a), PqAuthorityId::Legacy(key_b)]
            );

            // After MigrateAuthorityCodec runs: storage uses tagged PqAuthorityId, while
            // AuraApi::authorities() STILL returns exact 32-byte v498 wire format!
            MigrateAuthorityCodec::on_runtime_upgrade();
            let post_v498 = legacy_aura_authorities_for_v498();
            assert_eq!(post_v498.encode(), legacy_wire);
            assert_eq!(
                current_aura_authorities(),
                vec![PqAuthorityId::Legacy(key_a), PqAuthorityId::Legacy(key_b)]
            );

            // Once PQ authorities activate: AuraApi::authorities() fails closed (empty),
            // while PqConsensusApi::aura_authorities() returns the canonical tagged PQ set.
            let pq_ml = PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![6; 1312]).unwrap();
            pallet_aura::Authorities::<Runtime>::put(
                BoundedVec::try_from(vec![pq_ml.clone()]).unwrap(),
            );
            assert!(legacy_aura_authorities_for_v498().is_empty());
            assert_eq!(current_aura_authorities(), vec![pq_ml]);
        });
    }

    // Runtime-first rollout must preserve exact 32-byte untagged GrandpaApi::grandpa_authorities()
    // wire compatibility for v498 nodes before PQ activation, fail closed once PQ activates,
    // and expose canonical tagged authorities on PqGrandpaConsensusApi::pq_grandpa_authorities().
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    fn grandpa_api_authorities_stays_v498_compatible_pre_pq_and_fails_closed_post_pq() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let key_a = [0x82u8; 32];
            let key_b = [0x42u8; 32];
            let legacy_wire = [
                vec![8u8],
                key_a.to_vec(),
                1u64.to_le_bytes().to_vec(),
                key_b.to_vec(),
                2u64.to_le_bytes().to_vec(),
            ]
            .concat();
            unhashed::put_raw(&grandpa_authorities_key(), &legacy_wire);

            // Before MigrateAuthorityCodec runs: v498 GrandpaApi decodes exact 32-byte keys.
            let pre_v498 = legacy_grandpa_authorities_for_v498();
            assert_eq!(pre_v498.encode(), legacy_wire);
            assert_eq!(
                Vec::<(sp_consensus_grandpa::SessionAuthorityId, u64)>::decode_all(
                    &mut pre_v498.encode().as_slice()
                )
                .unwrap(),
                vec![
                    (sp_core::ed25519::Public::from_raw(key_a).into(), 1u64),
                    (sp_core::ed25519::Public::from_raw(key_b).into(), 2u64),
                ]
            );
            assert_eq!(
                current_grandpa_authorities(),
                vec![
                    (PqAuthorityId::Legacy(key_a), 1),
                    (PqAuthorityId::Legacy(key_b), 2),
                ]
            );

            // After MigrateAuthorityCodec runs: storage uses tagged PqAuthorityId, while
            // GrandpaApi::grandpa_authorities() STILL returns exact 32-byte v498 wire format!
            MigrateAuthorityCodec::on_runtime_upgrade();
            let post_v498 = legacy_grandpa_authorities_for_v498();
            assert_eq!(post_v498.encode(), legacy_wire);
            assert_eq!(
                current_grandpa_authorities(),
                vec![
                    (PqAuthorityId::Legacy(key_a), 1),
                    (PqAuthorityId::Legacy(key_b), 2),
                ]
            );

            // Once PQ authorities activate: GrandpaApi::grandpa_authorities() fails closed (empty),
            // while PqGrandpaConsensusApi::pq_grandpa_authorities() returns the canonical PQ set.
            let pq_ml = PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![6; 1312]).unwrap();
            pallet_grandpa::Authorities::<Runtime>::put(frame_support::WeakBoundedVec::force_from(
                vec![(pq_ml.clone(), 1)],
                None,
            ));
            assert!(legacy_grandpa_authorities_for_v498().is_empty());
            assert_eq!(current_grandpa_authorities(), vec![(pq_ml, 1)]);
        });
    }
}
