//! Idempotent `OnRuntimeUpgrade` migration converting legacy 32-byte `Aura::Authorities`,
//! `Grandpa::Authorities`, and `Grandpa::PendingChange` storage entries into hybrid
//! (classical + ML-DSA-65) authority IDs.
//!
//! Legacy and hybrid representations are mathematically disjoint under `DecodeAll` for every
//! non-empty authority list (`32 * N < 33 * N` for Aura; `40 * N < 41 * N` for GRANDPA), so
//! the migration is strictly idempotent and a read-only no-op after running once or on fresh
//! hybrid genesis states.

use alloc::vec::Vec;
use codec::DecodeAll;
use frame_support::{
    BoundedVec, pallet_prelude::ConstU32, traits::OnRuntimeUpgrade, weights::Weight,
};
use pallet_grandpa::{BoundedAuthorityList, StoredPendingChange};
use sp_runtime::WeakBoundedVec;

use crate::{AuraId, BlockNumber, GrandpaId, Runtime};

type LegacyAuraId = sp_consensus_aura::sr25519::AuthorityId;
type LegacyGrandpaId = sp_consensus_grandpa::AuthorityId;
type MaxAuthorities = ConstU32<32>;

const LOG_TARGET: &str = "runtime::pq_consensus_migration";

/// Read `Aura::Authorities` from storage across the pre-500 -> post-500 runtime-upgrade boundary.
///
/// At the block that installs the new runtime (`System::set_code`), `Aura::Authorities` still holds
/// legacy 32-byte `sr25519::AuthorityId` values until the next block executes `on_runtime_upgrade`.
/// Decoding both representations here guarantees `AuraApi::authorities()` never returns an empty
/// list on the upgrade block, so Aura can author and verify the child block that runs the migration.
pub fn read_aura_authorities_compat() -> Vec<AuraId> {
    let aura_key = pallet_aura::Authorities::<Runtime>::hashed_key();
    let Some(raw) = sp_io::storage::get(&aura_key) else {
        return Vec::new();
    };
    if let Ok(hybrid) = BoundedVec::<AuraId, MaxAuthorities>::decode_all(&mut &raw[..]) {
        return hybrid.into_inner();
    }
    if let Ok(legacy) = BoundedVec::<LegacyAuraId, MaxAuthorities>::decode_all(&mut &raw[..]) {
        return legacy.into_iter().map(AuraId::from).collect();
    }
    Vec::new()
}

/// Read `Grandpa::Authorities` from storage across the pre-500 -> post-500 runtime-upgrade boundary
/// so `GrandpaApi::grandpa_authorities()` remains accurate at the `set_code` block before
/// `on_runtime_upgrade` rewrites storage in place.
pub fn read_grandpa_authorities_compat() -> Vec<(GrandpaId, u64)> {
    let grandpa_key = pallet_grandpa::Authorities::<Runtime>::hashed_key();
    let Some(raw) = sp_io::storage::get(&grandpa_key) else {
        return Vec::new();
    };
    if let Ok(hybrid) = BoundedAuthorityList::<MaxAuthorities, GrandpaId>::decode_all(&mut &raw[..])
    {
        return hybrid.into_inner();
    }
    if let Ok(legacy) =
        BoundedAuthorityList::<MaxAuthorities, LegacyGrandpaId>::decode_all(&mut &raw[..])
    {
        return legacy
            .into_inner()
            .into_iter()
            .map(|(id, weight)| (GrandpaId::from(id), weight))
            .collect();
    }
    Vec::new()
}

/// Migrates pre-500 `Aura::Authorities`, `Grandpa::Authorities`, and `Grandpa::PendingChange`
/// entries in place from bare 32-byte keys to tagged hybrid [`AuraId`] / [`GrandpaId`] values.
pub struct MigrateLegacyConsensusAuthorities;

impl OnRuntimeUpgrade for MigrateLegacyConsensusAuthorities {
    fn on_runtime_upgrade() -> Weight {
        let mut reads: u64 = 0;
        let mut writes: u64 = 0;

        // 1. Migrate `Aura::Authorities` if stored in legacy 32-byte format.
        let aura_key = pallet_aura::Authorities::<Runtime>::hashed_key();
        reads = reads.saturating_add(1);
        if let Some(raw) = sp_io::storage::get(&aura_key) {
            if BoundedVec::<AuraId, MaxAuthorities>::decode_all(&mut &raw[..]).is_ok() {
                log::debug!(target: LOG_TARGET, "Aura::Authorities already in hybrid format");
            } else if let Ok(legacy) =
                BoundedVec::<LegacyAuraId, MaxAuthorities>::decode_all(&mut &raw[..])
            {
                let count = legacy.len();
                let migrated_vec: Vec<AuraId> = legacy.into_iter().map(AuraId::from).collect();
                let migrated = BoundedVec::<AuraId, MaxAuthorities>::truncate_from(migrated_vec);
                pallet_aura::Authorities::<Runtime>::put(migrated);
                writes = writes.saturating_add(1);
                log::info!(
                    target: LOG_TARGET,
                    "Migrated {count} legacy Sr25519 Aura authorities to hybrid AuraId"
                );
            } else {
                log::error!(
                    target: LOG_TARGET,
                    "Failed to decode Aura::Authorities ({} bytes) as hybrid or legacy format",
                    raw.len()
                );
            }
        }

        // 2. Migrate `Grandpa::Authorities` (and `Grandpa::PendingChange` when authorities were legacy).
        let grandpa_key = pallet_grandpa::Authorities::<Runtime>::hashed_key();
        reads = reads.saturating_add(1);
        let mut migrated_grandpa_from_legacy = false;
        if let Some(raw) = sp_io::storage::get(&grandpa_key) {
            if BoundedAuthorityList::<MaxAuthorities, GrandpaId>::decode_all(&mut &raw[..]).is_ok()
            {
                log::debug!(target: LOG_TARGET, "Grandpa::Authorities already in hybrid format");
            } else if let Ok(legacy) =
                BoundedAuthorityList::<MaxAuthorities, LegacyGrandpaId>::decode_all(&mut &raw[..])
            {
                let count = legacy.len();
                let migrated_vec: Vec<(GrandpaId, u64)> = legacy
                    .into_inner()
                    .into_iter()
                    .map(|(id, weight)| (GrandpaId::from(id), weight))
                    .collect();
                let migrated = WeakBoundedVec::<_, MaxAuthorities>::force_from(
                    migrated_vec,
                    Some("Grandpa::Authorities migration"),
                );
                pallet_grandpa::Authorities::<Runtime>::put(migrated);
                writes = writes.saturating_add(1);
                migrated_grandpa_from_legacy = true;
                log::info!(
                    target: LOG_TARGET,
                    "Migrated {count} legacy Ed25519 GRANDPA authorities to hybrid GrandpaId"
                );
            } else {
                log::error!(
                    target: LOG_TARGET,
                    "Failed to decode Grandpa::Authorities ({} bytes) as hybrid or legacy format",
                    raw.len()
                );
            }
        }

        if migrated_grandpa_from_legacy {
            let pending_key = pallet_grandpa::PendingChange::<Runtime>::hashed_key();
            reads = reads.saturating_add(1);
            if let Some(raw) = sp_io::storage::get(&pending_key) {
                if let Ok(legacy_pending) =
                    StoredPendingChange::<BlockNumber, MaxAuthorities, LegacyGrandpaId>::decode_all(
                        &mut &raw[..],
                    )
                {
                    let next_vec: Vec<(GrandpaId, u64)> = legacy_pending
                        .next_authorities
                        .into_inner()
                        .into_iter()
                        .map(|(id, weight)| (GrandpaId::from(id), weight))
                        .collect();
                    let migrated_pending = StoredPendingChange {
                        scheduled_at: legacy_pending.scheduled_at,
                        delay: legacy_pending.delay,
                        next_authorities: WeakBoundedVec::<_, MaxAuthorities>::force_from(
                            next_vec,
                            Some("Grandpa::PendingChange migration"),
                        ),
                        forced: legacy_pending.forced,
                    };
                    pallet_grandpa::PendingChange::<Runtime>::put(migrated_pending);
                    writes = writes.saturating_add(1);
                    log::info!(
                        target: LOG_TARGET,
                        "Migrated legacy Grandpa::PendingChange to hybrid GrandpaId"
                    );
                } else {
                    log::error!(
                        target: LOG_TARGET,
                        "Failed to decode legacy Grandpa::PendingChange ({} bytes)",
                        raw.len()
                    );
                }
            }
        }

        <Runtime as frame_system::Config>::DbWeight::get().reads_writes(reads, writes)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        use codec::Encode;

        let aura_key = pallet_aura::Authorities::<Runtime>::hashed_key();
        let expected_aura: Vec<[u8; 32]> = match sp_io::storage::get(&aura_key) {
            None => Vec::new(),
            Some(raw) => {
                if let Ok(hybrid) = BoundedVec::<AuraId, MaxAuthorities>::decode_all(&mut &raw[..])
                {
                    hybrid.iter().map(AuraId::to_id32).collect()
                } else if let Ok(legacy) =
                    BoundedVec::<LegacyAuraId, MaxAuthorities>::decode_all(&mut &raw[..])
                {
                    legacy
                        .into_iter()
                        .map(|id| AuraId::from(id).to_id32())
                        .collect()
                } else {
                    return Err("pre_upgrade: unreadable Aura::Authorities".into());
                }
            }
        };

        let grandpa_key = pallet_grandpa::Authorities::<Runtime>::hashed_key();
        let (expected_grandpa, was_legacy_grandpa): (Vec<(GrandpaId, u64)>, bool) =
            match sp_io::storage::get(&grandpa_key) {
                None => (Vec::new(), false),
                Some(raw) => {
                    if let Ok(hybrid) =
                        BoundedAuthorityList::<MaxAuthorities, GrandpaId>::decode_all(&mut &raw[..])
                    {
                        (hybrid.into_inner(), false)
                    } else if let Ok(legacy) =
                        BoundedAuthorityList::<MaxAuthorities, LegacyGrandpaId>::decode_all(
                            &mut &raw[..],
                        )
                    {
                        (
                            legacy
                                .into_inner()
                                .into_iter()
                                .map(|(id, w)| (GrandpaId::from(id), w))
                                .collect(),
                            true,
                        )
                    } else {
                        return Err("pre_upgrade: unreadable Grandpa::Authorities".into());
                    }
                }
            };

        let pending_key = pallet_grandpa::PendingChange::<Runtime>::hashed_key();
        let expected_pending: Option<u32> = match sp_io::storage::get(&pending_key) {
            None => None,
            Some(raw) => {
                if was_legacy_grandpa {
                    let legacy = StoredPendingChange::<
                        BlockNumber,
                        MaxAuthorities,
                        LegacyGrandpaId,
                    >::decode_all(&mut &raw[..])
                    .map_err(|_| "pre_upgrade: unreadable legacy Grandpa::PendingChange")?;
                    Some(legacy.next_authorities.len() as u32)
                } else {
                    let hybrid =
                        StoredPendingChange::<BlockNumber, MaxAuthorities, GrandpaId>::decode_all(
                            &mut &raw[..],
                        )
                        .map_err(|_| "pre_upgrade: unreadable hybrid Grandpa::PendingChange")?;
                    Some(hybrid.next_authorities.len() as u32)
                }
            }
        };

        Ok((expected_aura, expected_grandpa, expected_pending).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let (expected_aura, expected_grandpa, expected_pending): (
            Vec<[u8; 32]>,
            Vec<(GrandpaId, u64)>,
            Option<u32>,
        ) = DecodeAll::decode_all(&mut state.as_slice())
            .map_err(|_| "post_upgrade: failed to decode pre_upgrade state")?;

        let actual_aura: Vec<[u8; 32]> = pallet_aura::Authorities::<Runtime>::get()
            .iter()
            .map(AuraId::to_id32)
            .collect();
        if actual_aura != expected_aura {
            return Err("post_upgrade: Aura::Authorities mismatch after migration".into());
        }

        let actual_grandpa = pallet_grandpa::Authorities::<Runtime>::get().into_inner();
        if actual_grandpa != expected_grandpa {
            return Err("post_upgrade: Grandpa::Authorities mismatch after migration".into());
        }

        let actual_pending = pallet_grandpa::PendingChange::<Runtime>::get()
            .map(|p| p.next_authorities.len() as u32);
        if actual_pending != expected_pending {
            return Err("post_upgrade: Grandpa::PendingChange mismatch after migration".into());
        }

        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{
        Aura, BlockAuthorFromAura, FindAuraAuthors, FindAuthorTruncated, RuntimeGenesisConfig,
    };
    use codec::Encode;
    use frame_support::traits::FindAuthor;
    use pallet_shield::FindAuthors;
    use sp_consensus_aura::AURA_ENGINE_ID;
    use sp_core::{H160, ed25519, sr25519};
    use sp_runtime::{AccountId32, BuildStorage, Digest, DigestItem};
    use subtensor_pq_consensus::mldsa65;

    fn new_test_ext() -> sp_io::TestExternalities {
        RuntimeGenesisConfig::default()
            .build_storage()
            .unwrap()
            .into()
    }

    #[test]
    fn migrates_legacy_aura_grandpa_and_pending_change_idempotently() {
        new_test_ext().execute_with(|| {
            let sr1 = sr25519::Public::from_raw([1u8; 32]);
            let sr2 = sr25519::Public::from_raw([2u8; 32]);
            let legacy_aura: BoundedVec<LegacyAuraId, MaxAuthorities> =
                vec![LegacyAuraId::from(sr1), LegacyAuraId::from(sr2)]
                    .try_into()
                    .unwrap();
            sp_io::storage::set(
                &pallet_aura::Authorities::<Runtime>::hashed_key(),
                &legacy_aura.encode(),
            );

            let ed1 = ed25519::Public::from_raw([3u8; 32]);
            let ed2 = ed25519::Public::from_raw([4u8; 32]);
            let legacy_grandpa = WeakBoundedVec::<_, MaxAuthorities>::force_from(
                vec![
                    (LegacyGrandpaId::from(ed1), 10u64),
                    (LegacyGrandpaId::from(ed2), 20u64),
                ],
                None,
            );
            sp_io::storage::set(
                &pallet_grandpa::Authorities::<Runtime>::hashed_key(),
                &legacy_grandpa.encode(),
            );

            let legacy_pending =
                StoredPendingChange::<BlockNumber, MaxAuthorities, LegacyGrandpaId> {
                    scheduled_at: 100,
                    delay: 0,
                    next_authorities: WeakBoundedVec::force_from(
                        vec![(LegacyGrandpaId::from(ed2), 42u64)],
                        None,
                    ),
                    forced: Some(95),
                };
            sp_io::storage::set(
                &pallet_grandpa::PendingChange::<Runtime>::hashed_key(),
                &legacy_pending.encode(),
            );

            MigrateLegacyConsensusAuthorities::on_runtime_upgrade();

            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                vec![AuraId::from_sr25519(sr1), AuraId::from_sr25519(sr2)]
            );
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                vec![
                    (GrandpaId::from_ed25519(ed1), 10),
                    (GrandpaId::from_ed25519(ed2), 20)
                ]
            );
            let pending = pallet_grandpa::PendingChange::<Runtime>::get().expect("pending");
            assert_eq!(pending.scheduled_at, 100);
            assert_eq!(pending.delay, 0);
            assert_eq!(pending.forced, Some(95));
            assert_eq!(
                pending.next_authorities.into_inner(),
                vec![(GrandpaId::from_ed25519(ed2), 42)]
            );

            // Second run must be an exact read-only no-op.
            let w2 = MigrateLegacyConsensusAuthorities::on_runtime_upgrade();
            assert_eq!(
                w2,
                <Runtime as frame_system::Config>::DbWeight::get().reads(2)
            );
            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                vec![AuraId::from_sr25519(sr1), AuraId::from_sr25519(sr2)]
            );
        });
    }

    #[test]
    fn preserves_already_migrated_mldsa65_authorities() {
        new_test_ext().execute_with(|| {
            let pq_aura = AuraId::from_mldsa65(mldsa65::Pair::from_seed([7u8; 32]).public());
            let pq_grandpa = GrandpaId::from_mldsa65(mldsa65::Pair::from_seed([8u8; 32]).public());

            pallet_aura::Authorities::<Runtime>::put(
                BoundedVec::<AuraId, MaxAuthorities>::try_from(vec![pq_aura.clone()]).unwrap(),
            );
            pallet_grandpa::Authorities::<Runtime>::put(
                WeakBoundedVec::<_, MaxAuthorities>::force_from(
                    vec![(pq_grandpa.clone(), 1u64)],
                    None,
                ),
            );

            MigrateLegacyConsensusAuthorities::on_runtime_upgrade();

            assert_eq!(
                pallet_aura::Authorities::<Runtime>::get().into_inner(),
                vec![pq_aura]
            );
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                vec![(pq_grandpa, 1)]
            );
        });
    }

    #[test]
    fn aura_32byte_mappings_preserve_sr25519_and_support_mldsa65() {
        new_test_ext().execute_with(|| {
            let sr = sr25519::Public::from_raw([0xABu8; 32]);
            let pq_pk = mldsa65::Pair::from_seed([0xCDu8; 32]).public();
            let pq_id32 = pq_pk.to_id32();

            Aura::change_authorities(
                vec![AuraId::from_sr25519(sr), AuraId::from_mldsa65(pq_pk)]
                    .try_into()
                    .unwrap(),
            );

            // Slot 0 -> Sr25519 author (exact pre-500 32-byte and H160 mapping)
            let slot0_digest = Digest {
                logs: vec![DigestItem::PreRuntime(AURA_ENGINE_ID, 0u64.encode())],
            };
            frame_system::Pallet::<Runtime>::initialize(&1, &Default::default(), &slot0_digest);
            assert_eq!(
                BlockAuthorFromAura::<Aura>::get_block_author(),
                Some(AccountId32::new(sr.0))
            );
            assert_eq!(
                FindAuthorTruncated::<Aura>::find_author(
                    slot0_digest
                        .logs()
                        .iter()
                        .filter_map(|d| d.as_pre_runtime())
                ),
                Some(H160::from_slice(&sr.0[4..24]))
            );
            assert_eq!(
                FindAuraAuthors::find_current_author(),
                Some(sp_consensus_aura::sr25519::AuthorityId::from(sr))
            );

            // Slot 1 -> ML-DSA-65 author (deterministic blake2_256(pk_1952) mapping)
            let slot1_digest = Digest {
                logs: vec![DigestItem::PreRuntime(AURA_ENGINE_ID, 1u64.encode())],
            };
            frame_system::Pallet::<Runtime>::initialize(&2, &Default::default(), &slot1_digest);
            assert_eq!(
                BlockAuthorFromAura::<Aura>::get_block_author(),
                Some(AccountId32::new(pq_id32))
            );
            assert_eq!(
                FindAuthorTruncated::<Aura>::find_author(
                    slot1_digest
                        .logs()
                        .iter()
                        .filter_map(|d| d.as_pre_runtime())
                ),
                Some(H160::from_slice(&pq_id32[4..24]))
            );
            assert_eq!(
                FindAuraAuthors::find_current_author(),
                Some(sp_consensus_aura::sr25519::AuthorityId::from(
                    sr25519::Public::from_raw(pq_id32)
                ))
            );
        });
    }

    #[test]
    fn set_code_upgrade_boundary_aura_and_grandpa_apis_read_legacy_storage_and_seal_child() {
        use sp_core::Pair as _;
        use subtensor_pq_consensus::AuraAuthorityPair;

        new_test_ext().execute_with(|| {
            // Simulate exact post-`set_code` state before `on_runtime_upgrade` has executed:
            // `Aura::Authorities` and `Grandpa::Authorities` still contain legacy 32-byte keys.
            let alice_sr = sr25519::Pair::from_seed(&[0x11u8; 32]);
            let bob_sr = sr25519::Pair::from_seed(&[0x22u8; 32]);
            let alice_legacy_aura = LegacyAuraId::from(alice_sr.public());
            let bob_legacy_aura = LegacyAuraId::from(bob_sr.public());
            let legacy_aura_vec: BoundedVec<LegacyAuraId, MaxAuthorities> =
                vec![alice_legacy_aura.clone(), bob_legacy_aura.clone()]
                    .try_into()
                    .unwrap();
            sp_io::storage::set(
                &pallet_aura::Authorities::<Runtime>::hashed_key(),
                &legacy_aura_vec.encode(),
            );

            let alice_ed = sp_core::ed25519::Public::from_raw([0x33u8; 32]);
            let legacy_grandpa_vec: BoundedAuthorityList<MaxAuthorities, LegacyGrandpaId> =
                WeakBoundedVec::force_from(vec![(LegacyGrandpaId::from(alice_ed), 1u64)], None);
            sp_io::storage::set(
                &pallet_grandpa::Authorities::<Runtime>::hashed_key(),
                &legacy_grandpa_vec.encode(),
            );

            // 1. Direct pallet getter fails to decode legacy 32-byte keys (returns empty),
            //    proving why `AuraApi::authorities()` MUST use `read_aura_authorities_compat()`.
            assert!(pallet_aura::Authorities::<Runtime>::get().is_empty());
            assert!(pallet_grandpa::Authorities::<Runtime>::get().is_empty());

            // 2. Runtime authority API compat readers return the full upgraded authority sets!
            let api_aura = read_aura_authorities_compat();
            assert_eq!(
                api_aura,
                vec![
                    AuraId::from(alice_legacy_aura.clone()),
                    AuraId::from(bob_legacy_aura.clone()),
                ]
            );
            let api_grandpa = read_grandpa_authorities_compat();
            assert_eq!(api_grandpa, vec![(GrandpaId::from(LegacyGrandpaId::from(alice_ed)), 1)]);

            // 3. Author & verify an Aura child block for slot 0 using the upgraded authority list
            //    returned at the `set_code` block!
            let slot0_author = api_aura.first().expect("slot0 author");
            let child_pre_hash = sp_core::H256::repeat_byte(0x5A);
            let raw_sig = alice_sr.sign(child_pre_hash.as_bytes());
            let aura_sig = subtensor_pq_consensus::AuraAuthoritySignature::from_sr25519(raw_sig);
            assert!(
                AuraAuthorityPair::verify(&aura_sig, child_pre_hash.as_bytes(), slot0_author),
                "Aura child block sealed at set_code boundary must verify against upgraded authority"
            );

            // 4. Child block runs `on_runtime_upgrade()`, migrating storage in place cleanly!
            let _ = MigrateLegacyConsensusAuthorities::on_runtime_upgrade();
            assert_eq!(pallet_aura::Authorities::<Runtime>::get().into_inner(), api_aura);
            assert_eq!(
                pallet_grandpa::Authorities::<Runtime>::get().into_inner(),
                api_grandpa
            );
        });
    }
}
