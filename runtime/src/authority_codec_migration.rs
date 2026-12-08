//! Rewrite legacy authority keys using the unambiguous escaped codec.

use crate::Runtime;
use codec::{Compact, Decode, DecodeAll, Encode};
use frame_support::{pallet_prelude::*, storage::unhashed, traits::OnRuntimeUpgrade};
use sp_core::hashing::{twox_64, twox_128};
use sp_std::{vec, vec::Vec};
use subtensor_pq_consensus::PqAuthorityId;

const FLAG: &[u8] = b":authority_codec_escape_v1:";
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

fn author_keys_prefix() -> Option<Vec<u8>> {
    let key = pallet_shield::AuthorKeys::<Runtime>::hashed_key_for(PqAuthorityId::Legacy([0; 32]));
    Some(key.get(..32)?.to_vec())
}

fn author_key_hash(encoded_authority: &[u8]) -> [u8; 8] {
    twox_64(encoded_authority)
}

/// Aura authorities for runtime APIs, valid before `MigrateAuthorityCodec` has run.
///
/// The first block after `set_code` is authored and imported by calling
/// `AuraApi_authorities` on the parent state, where `:code` is already the new
/// runtime but the storage still holds the legacy raw 32-byte keys. Decoding that
/// with the escaped codec misreads keys led by `0x80..=0x84`, yields an empty set
/// and halts the chain before the migration block can be built. Until the
/// migration flag exists, decode by the exact legacy stride instead.
pub fn aura_authorities_before_migration() -> Option<Vec<PqAuthorityId>> {
    if unhashed::exists(FLAG) {
        return None;
    }
    let raw = unhashed::get_raw(&aura_authorities_key())?;
    let escaped = legacy_list(&raw, 32)?;
    Vec::<PqAuthorityId>::decode_all(&mut escaped.as_slice()).ok()
}

/// GRANDPA authorities for runtime APIs, valid before `MigrateAuthorityCodec` has run.
pub fn grandpa_authorities_before_migration() -> Option<Vec<(PqAuthorityId, u64)>> {
    if unhashed::exists(FLAG) {
        return None;
    }
    let raw = unhashed::get_raw(&grandpa_authorities_key())?;
    let escaped = legacy_list(&raw, 40)?;
    Vec::<(PqAuthorityId, u64)>::decode_all(&mut escaped.as_slice()).ok()
}

pub struct MigrateAuthorityCodec;
impl OnRuntimeUpgrade for MigrateAuthorityCodec {
    fn on_runtime_upgrade() -> Weight {
        if unhashed::get_raw(FLAG).is_some() {
            return <Runtime as frame_system::Config>::DbWeight::get().reads(1);
        }
        let mut migrated = 0u32;
        let mut unchanged = 0u32;
        let mut weight = <Runtime as frame_system::Config>::DbWeight::get().reads_writes(3, 1);
        for (key, element_len) in [
            (aura_authorities_key(), 32),
            (grandpa_authorities_key(), 40),
        ] {
            if let Some(raw) = unhashed::get_raw(&key) {
                weight += <Runtime as frame_system::Config>::DbWeight::get().reads(1);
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
        if let Some(raw) = unhashed::get_raw(GRANDPA_WELL_KNOWN) {
            weight += <Runtime as frame_system::Config>::DbWeight::get().reads(1);
            if let Some((version, encoded)) = raw.split_first()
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
        }
        // Shield keys use Twox64Concat(AuraId), so the authority bytes occupy
        // the last 32 or 33 bytes of the key. Rebuild the 8-byte hash too.
        let Some(prefix) = author_keys_prefix() else {
            log::error!(target: "runtime", "authority codec migration: invalid shield key prefix; aborting without setting completion flag");
            return weight;
        };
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
            let Some(suffix) = prefix
                .len()
                .checked_add(8)
                .and_then(|start| key.get(start..))
            else {
                log::warn!(target: "runtime", "authority codec migration: skipping short shield storage key");
                continue;
            };
            let Some((lead, remainder)) = suffix.split_first() else {
                continue;
            };
            if remainder.len() != 31 || !(0x80..=0x84).contains(lead) {
                continue;
            }
            let Ok(authority) = <[u8; 32]>::try_from(suffix) else {
                continue;
            };
            if let Some(value) = sp_io::storage::get(&key) {
                let authority = PqAuthorityId::Legacy(authority);
                let mut new_key = prefix.to_vec();
                new_key.extend(author_key_hash(&authority.encode()));
                new_key.extend(authority.encode());
                sp_io::storage::set(&new_key, &value);
                sp_io::storage::clear(&key);
                migrated += 1;
                weight += <Runtime as frame_system::Config>::DbWeight::get().reads_writes(2, 2);
            }
        }
        unhashed::put_raw(FLAG, &[1]);
        log::info!(target: "runtime", "authority codec migration: {migrated} migrated, {unchanged} already valid");
        weight
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        if unhashed::exists(FLAG) {
            return Ok(Vec::new());
        }
        let aura = unhashed::get_raw(&aura_authorities_key());
        let grandpa = unhashed::get_raw(&grandpa_authorities_key());
        let versioned = unhashed::get_raw(GRANDPA_WELL_KNOWN);
        Ok((aura, grandpa, versioned).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        use frame_support::ensure;
        if state.is_empty() {
            ensure!(
                unhashed::get_raw(FLAG) == Some(vec![1]),
                "migration flag not set"
            );
            return Ok(());
        }
        let (aura, grandpa, versioned): (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>) =
            Decode::decode(&mut &state[..]).map_err(|_| "invalid authority pre-upgrade state")?;
        for (before, key, weighted) in [
            (aura, aura_authorities_key(), false),
            (grandpa, grandpa_authorities_key(), true),
        ] {
            let Some(before) = before else { continue };
            let after = unhashed::get_raw(&key).ok_or("authority storage removed")?;
            let expected = legacy_list(&before, if weighted { 40 } else { 32 });
            ensure!(
                Some(&after) == expected.as_ref(),
                "legacy list not migrated exactly"
            );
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
        }
        if let Some(before) = versioned {
            let (version, encoded) = before
                .split_first()
                .ok_or("invalid versioned GRANDPA storage")?;
            ensure!(!encoded.is_empty(), "invalid versioned GRANDPA storage");
            let after =
                unhashed::get_raw(GRANDPA_WELL_KNOWN).ok_or("versioned GRANDPA storage removed")?;
            let expected = legacy_list(encoded, 40).map(|list| [vec![*version], list].concat());
            ensure!(
                Some(after) == expected,
                "versioned GRANDPA list not migrated exactly"
            );
        }
        ensure!(
            unhashed::get_raw(FLAG) == Some(vec![1]),
            "migration flag not set"
        );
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

/// Only exact fixed-size legacy lists are eligible. A PQ-containing list cannot
/// have this byte length because its smallest tagged element is 33 bytes.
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
    fn runtime_api_reads_unmigrated_colliding_authorities() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            // Colliding keys in non-final positions, as on a v498 chain at set_code.
            let keys = [0x84, 0x42, 0x81, 0x82, 0x10].map(|byte| PqAuthorityId::Legacy([byte; 32]));
            let aura_raw = keys.iter().fold(Compact(5u32).encode(), |mut raw, key| {
                raw.extend(key.legacy_bytes().expect("legacy"));
                raw
            });
            let grandpa_raw = keys.iter().fold(Compact(5u32).encode(), |mut raw, key| {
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
    fn exact_legacy_list_reencodes_only_colliding_keys() {
        let mut raw = Compact(3u32).encode();
        for tag in [0x82, 0x80, 0x42] {
            raw.extend([tag; 32]);
        }
        let encoded = legacy_list(&raw, 32).expect("exact legacy list");
        assert!(encoded.starts_with(&[12, 0x80, 0x82]));
        assert!(encoded.windows(33).any(|key| key == [0x80; 33]));
        assert!(encoded.ends_with(&[0x42; 32]));
    }

    #[test]
    fn weighted_legacy_list_preserves_weights() {
        let mut raw = Compact(2u32).encode();
        raw.extend([0x81; 32]);
        raw.extend(7u64.encode());
        raw.extend([0x01; 32]);
        raw.extend(9u64.encode());
        let encoded = legacy_list(&raw, 40).expect("exact weighted list");
        assert_eq!(encoded[1], 0x80);
        assert_eq!(&encoded[34..42], &7u64.encode());
        assert_eq!(&encoded[encoded.len() - 40..encoded.len() - 8], &[0x01; 32]);
        assert_eq!(&encoded[encoded.len() - 8..], &9u64.encode());
    }

    #[test]
    fn externalities_migrate_colliding_lists_and_are_idempotent() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let keys = [0x42, 0x82, 0x84, 0x80].map(|byte| PqAuthorityId::Legacy([byte; 32]));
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
    fn externalities_leave_noncolliding_raw_bytes_identical() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let raw = [vec![4], [0x42; 32].to_vec()].concat();
            unhashed::put_raw(&aura_authorities_key(), &raw);
            MigrateAuthorityCodec::on_runtime_upgrade();
            assert_eq!(unhashed::get_raw(&aura_authorities_key()), Some(raw));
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

    #[cfg(feature = "try-runtime")]
    #[test]
    fn try_runtime_checks_survive_the_following_grandpa_v5_migration() {
        type GrandpaMigration = pallet_grandpa::migrations::MigrateV4ToV5<Runtime>;

        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let aura_raw = [vec![4], [0x82; 32].to_vec()].concat();
            let grandpa_raw = [vec![4], [0x83; 32].to_vec(), 3u64.encode()].concat();
            unhashed::put_raw(&aura_authorities_key(), &aura_raw);
            unhashed::put_raw(&grandpa_authorities_key(), &grandpa_raw);
            unhashed::put_raw(GRANDPA_WELL_KNOWN, &[vec![1], grandpa_raw].concat());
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

            let pre = GrandpaMigration::pre_upgrade().unwrap();
            GrandpaMigration::on_runtime_upgrade();
            GrandpaMigration::post_upgrade(pre).unwrap();
            assert!(unhashed::get_raw(GRANDPA_WELL_KNOWN).is_none());
        });
    }

    #[test]
    fn migrated_shield_map_key_retains_value() {
        let mut state = sp_io::TestExternalities::new_empty();
        state.execute_with(|| {
            let old = PqAuthorityId::Legacy([0x82; 32]);
            let value: BoundedVec<u8, ConstU32<2048>> = vec![7, 8, 9].try_into().unwrap();
            let new_key = pallet_shield::AuthorKeys::<Runtime>::hashed_key_for(&old);
            let old_key = [
                author_keys_prefix().expect("shield key prefix"),
                author_key_hash(old.legacy_bytes().unwrap()).to_vec(),
                [0x82; 32].to_vec(),
            ]
            .concat();
            sp_io::storage::set(&old_key, &value.encode());
            sp_io::storage::clear(&new_key);
            MigrateAuthorityCodec::on_runtime_upgrade();
            assert_eq!(pallet_shield::AuthorKeys::<Runtime>::get(&old), Some(value));
            assert!(sp_io::storage::get(&old_key).is_none());
            assert_eq!(
                pallet_shield::AuthorKeys::<Runtime>::get(PqAuthorityId::Legacy([0x42; 32])),
                None
            );
        });
    }
}
