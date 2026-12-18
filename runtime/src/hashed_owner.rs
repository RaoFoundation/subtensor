//! Coldkey swaps must preserve a protected account's signature scheme. Owning,
//! associating, or recreating a hotkey no longer requires matching strength.
use crate::{AccountId, Runtime, hashed_auth::compatible_authority};
use frame_support::weights::Weight;

pub struct HashedHotkeyOwnerPolicy;

impl pallet_subtensor::HotkeyOwnerPolicy<AccountId> for HashedHotkeyOwnerPolicy {
    fn allows_owner(_coldkey: &AccountId, _hotkey: &AccountId) -> bool {
        // Jacob (2026-12-10): an ordinary coldkey may own a post-quantum hotkey.
        // Coldkey swaps still use [`Self::allows_coldkey_swap`].
        true
    }

    fn allows_coldkey_swap(old: &AccountId, new: &AccountId) -> bool {
        // This preserves all existing owner relationships without enumerating
        // their hotkeys. Registration no longer rejects a classical preexisting
        // owner of an ML-DSA hotkey; coldkey-swap strength is still enforced here.
        compatible_authority(old, new)
    }

    fn weight() -> Weight {
        use codec::MaxEncodedLen;
        // Hashed-record proof sizes for the hotkey and owner/delegate, each covering
        // `Accounts`, `MlDsaAccounts`, and `DerivedAuthorities`.
        let per_account_proof = 112u64
            .saturating_add(pallet_hashed_accounts::AccountRecord::max_encoded_len() as u64)
            .saturating_add(112)
            .saturating_add(pallet_hashed_accounts::MlDsaAccountRecord::max_encoded_len() as u64)
            .saturating_add(112)
            .saturating_add(
                pallet_hashed_accounts::DerivedAuthorityRecord::max_encoded_len() as u64,
            );
        pallet_subtensor::staking::fee_preserving_additional_work(
            <Runtime as frame_system::Config>::DbWeight::get()
                .reads(10)
                .add_proof_size(per_account_proof.saturating_mul(2)),
        )
    }

    fn allows_ethereum_authority(address: &sp_core::H160) -> bool {
        crate::evm_origin::ensure_unfrozen_legacy_ethereum_allowed(address).is_ok()
    }

    fn allows_pq_evm_association(who: &AccountId, hotkey: &AccountId, h160: sp_core::H160) -> bool {
        use pallet_evm::AddressMapping;
        let mapped = crate::evm_origin::HashedAddressMapping::into_account_id(h160);
        let jointly_signed = if &mapped == hotkey {
            who == hotkey
        } else {
            pallet_multisig::has_joint_approval(who, hotkey, &mapped)
        };
        jointly_signed
            && pallet_pq_keys::Pallet::<Runtime>::ensure_bound_h160_origin(
                frame_system::RawOrigin::Signed(mapped).into(),
                h160,
            )
            .is_ok()
    }

    fn pq_evm_association_weight() -> Weight {
        // Three mapping lookups, the H160 key lookup and four commitment/mirror reads.
        // The measured binding check covers two reads and a full-size PQ public-key proof.
        <<Runtime as pallet_pq_keys::Config>::WeightInfo as pallet_pq_keys::weights::WeightInfo>::check_pq_binding()
            .saturating_mul(4)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_pq_evm_account(h160: sp_core::H160) -> Option<AccountId> {
        let mapped = <Runtime as pallet_pq_keys::Config>::h160_binding_account(h160)?;
        let commitment = pallet_pq_keys::KeyCommitment {
            alg: pallet_pq_keys::KeyAlg::MlDsa65,
            hash: [1; 32].into(),
        };
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(&mapped, commitment);
        pallet_pq_keys::PqCommitmentOfH160::<Runtime>::insert(h160, commitment);
        pallet_pq_keys::PqCommitmentH160OfAccount::<Runtime>::insert(&mapped, h160);
        pallet_pq_keys::PqCommitmentAccountOfH160::<Runtime>::insert(h160, &mapped);
        Some(mapped)
    }

    fn ethereum_authority_weight() -> Weight {
        pallet_subtensor::staking::fee_preserving_additional_work(
            <Runtime as frame_system::Config>::DbWeight::get().reads(6),
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pallet_subtensor::HotkeyOwnerPolicy;

    // Migrated H160 holders and their validators must retain working subnet address association.
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    fn migrated_h160_and_registered_hotkey_jointly_associate_on_their_subnet() {
        use crate::{
            Balances, EvmKeyAssociateRateLimit, Multisig, RuntimeCall, RuntimeOrigin,
            SubtensorModule, System,
        };
        use frame_support::{assert_noop, assert_ok, traits::Currency};
        use subtensor_runtime_common::{NetUid, TaoBalance};

        sp_io::TestExternalities::default().execute_with(|| {
            let now: u32 = EvmKeyAssociateRateLimit::get()
                .saturating_add(1)
                .try_into()
                .unwrap();
            System::set_block_number(now);
            let evm_key = sp_core::H160::repeat_byte(7);
            let mapped =
                <Runtime as pallet_pq_keys::Config>::h160_binding_account(evm_key).unwrap();
            let hotkey = AccountId::new([3; 32]);
            let netuid = NetUid::from(1);
            let uid = 1u16;
            let commitment = pallet_pq_keys::KeyCommitment {
                alg: pallet_pq_keys::KeyAlg::MlDsa65,
                hash: [1; 32].into(),
            };
            pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(&mapped, commitment);
            pallet_pq_keys::PqCommitmentOfH160::<Runtime>::insert(evm_key, commitment);
            pallet_pq_keys::PqCommitmentAccountOfH160::<Runtime>::insert(evm_key, &mapped);
            // Incomplete migration records cannot authorize even an identical signer.
            assert!(!HashedHotkeyOwnerPolicy::allows_pq_evm_association(
                &mapped, &mapped, evm_key
            ));
            pallet_pq_keys::PqCommitmentH160OfAccount::<Runtime>::insert(&mapped, evm_key);
            assert!(HashedHotkeyOwnerPolicy::allows_pq_evm_association(
                &mapped, &mapped, evm_key
            ));

            pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);
            pallet_subtensor::Owner::<Runtime>::insert(&hotkey, AccountId::new([8; 32]));
            pallet_subtensor::Uids::<Runtime>::insert(netuid, &hotkey, uid);
            let old = sp_core::H160::repeat_byte(9);
            SubtensorModule::set_associated_evm_address(netuid, uid, old, 0);
            let mut members = [mapped.clone(), hotkey.clone()];
            members.sort();
            let composite = Multisig::safe_multi_account_id(&members, 2).unwrap();
            for signer in [hotkey.clone(), mapped.clone(), composite.clone()] {
                assert_noop!(
                    SubtensorModule::associate_pq_evm_key(
                        RuntimeOrigin::signed(signer),
                        netuid,
                        hotkey.clone(),
                        evm_key
                    ),
                    sp_runtime::DispatchError::BadOrigin
                );
            }

            let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::associate_pq_evm_key {
                netuid,
                hotkey: hotkey.clone(),
                evm_key,
            });
            let _ = Balances::make_free_balance_be(&mapped, TaoBalance::new(1_000_000_000_000));
            assert_ok!(Multisig::as_multi_safe(
                RuntimeOrigin::signed(mapped.clone()),
                2,
                vec![hotkey.clone()],
                None,
                Box::new(call.clone()),
                Weight::MAX,
            ));
            assert_eq!(SubtensorModule::uid_lookup(netuid, old, 1), vec![(uid, 0)]);
            assert_ok!(Multisig::as_multi_safe(
                RuntimeOrigin::signed(hotkey.clone()),
                2,
                vec![mapped.clone()],
                Some(Multisig::timepoint()),
                Box::new(call),
                Weight::MAX,
            ));
            assert_eq!(
                pallet_subtensor::AssociatedEvmAddress::<Runtime>::get(netuid, uid),
                Some((evm_key, u64::from(now)))
            );
            assert_eq!(
                SubtensorModule::uid_lookup(netuid, evm_key, 1),
                vec![(uid, u64::from(now))]
            );
            assert!(SubtensorModule::uid_lookup(netuid, old, 1).is_empty());
            assert!(!pallet_multisig::has_joint_approval(
                &composite, &hotkey, &mapped
            ));
            assert!(SubtensorModule::ensure_evm_key_associate_rate_limit(netuid, uid).is_err());
        });
    }

    #[test]
    fn ownership_swaps_and_proxies_share_the_scheme_compatibility_matrix() {
        use frame_support::traits::Contains;
        use subtensor_hashed::Scheme;
        sp_io::TestExternalities::default().execute_with(|| {
            let accounts = [
                AccountId::new([1; 32]),
                AccountId::new([2; 32]),
                AccountId::new([3; 32]),
            ];
            for (account, (version, scheme)) in accounts[1..]
                .iter()
                .zip([(1, Scheme::Sr25519), (1, Scheme::Ed25519)])
            {
                pallet_hashed_accounts::Accounts::<Runtime>::insert(
                    account,
                    pallet_hashed_accounts::AccountRecord {
                        descriptor: subtensor_hashed::Descriptor {
                            version,
                            scheme,
                            initial_commitment: [7; 32],
                        },
                        generation: 0,
                        commitment: [7; 32],
                    },
                );
            }
            for (real, allowed) in
                accounts
                    .iter()
                    .zip([[true, true, true], [false, true, true], [false, true, true]])
            {
                for (authority, expected) in accounts.iter().zip(allowed) {
                    // Ownership no longer requires matching strength.
                    assert!(HashedHotkeyOwnerPolicy::allows_owner(authority, real));
                    assert_eq!(
                        HashedHotkeyOwnerPolicy::allows_coldkey_swap(real, authority),
                        expected
                    );
                    assert_eq!(
                        crate::hashed_auth::HashedProxyPolicy::contains(&(
                            real.clone(),
                            authority.clone()
                        )),
                        expected
                    );
                }
            }
        });
    }

    // PROTECTED_REGRESSION: ownership matching-strength rule removed by Jacob on
    // 2026-12-10; this test now checks that a historical classical owner CAN swap a
    // proof-migrated hotkey. Changes require explicit human approval.
    #[test]
    fn classical_owner_can_swap_away_a_migrated_hotkey() {
        use crate::{Balances, TaoBalance};
        use frame_support::{assert_ok, traits::Currency};
        sp_io::TestExternalities::default().execute_with(|| {
            let owner = AccountId::new([31; 32]);
            let old = AccountId::new([32; 32]);
            let new = AccountId::new([33; 32]);
            pallet_subtensor::Owner::<Runtime>::insert(&old, &owner);
            pallet_subtensor::OwnedHotkeys::<Runtime>::insert(&owner, vec![old.clone()]);
            pallet_hashed_accounts::Accounts::<Runtime>::insert(
                &old,
                pallet_hashed_accounts::AccountRecord {
                    descriptor: subtensor_hashed::Descriptor {
                        version: 1,
                        scheme: subtensor_hashed::Scheme::Sr25519,
                        initial_commitment: [7; 32],
                    },
                    generation: 0,
                    commitment: [7; 32],
                },
            );
            pallet_pq_keys::MigratedAccounts::<Runtime>::insert(&old, ());
            // Why the swap succeeds: allows_owner is now always true, so the classical
            // owner passes ensure_hotkey_owner_policy for both keys. Remaining checks are
            // ordinary ownership and paying the swap cost.
            let _ = Balances::make_free_balance_be(&owner, TaoBalance::new(1_000_000_000_000));
            assert!(HashedHotkeyOwnerPolicy::allows_owner(&owner, &old));
            assert!(HashedHotkeyOwnerPolicy::allows_owner(&owner, &new));
            assert_ok!(crate::SubtensorModule::swap_hotkey_v2(
                crate::RuntimeOrigin::signed(owner.clone()),
                old.clone(),
                new.clone(),
                None,
                false,
            ));
            assert_eq!(pallet_subtensor::Owner::<Runtime>::get(&new), owner);
            assert!(pallet_subtensor::OwnedHotkeys::<Runtime>::get(&owner).contains(&new));
        });
    }

    #[test]
    fn protected_hotkeys_and_coldkeys_cannot_fall_back_to_classical_control() {
        sp_io::TestExternalities::default().execute_with(|| {
            let classical = AccountId::new([3; 32]);
            let protected = AccountId::new([4; 32]);
            let other_protected = AccountId::new([5; 32]);
            for account in [&protected, &other_protected] {
                pallet_hashed_accounts::Accounts::<Runtime>::insert(
                    account,
                    pallet_hashed_accounts::AccountRecord {
                        descriptor: subtensor_hashed::Descriptor {
                            version: 1,
                            scheme: subtensor_hashed::Scheme::Sr25519,
                            initial_commitment: [7; 32],
                        },
                        generation: 0,
                        commitment: [7; 32],
                    },
                );
            }
            // Ownership may cross schemes; coldkey swaps and proxies may not.
            assert!(HashedHotkeyOwnerPolicy::allows_owner(
                &classical, &protected
            ));
            assert!(HashedHotkeyOwnerPolicy::allows_owner(
                &protected,
                &other_protected
            ));
            assert!(HashedHotkeyOwnerPolicy::allows_owner(
                &classical, &classical
            ));
            assert!(!HashedHotkeyOwnerPolicy::allows_coldkey_swap(
                &protected, &classical
            ));
            assert!(HashedHotkeyOwnerPolicy::allows_coldkey_swap(
                &classical, &protected
            ));
            assert!(HashedHotkeyOwnerPolicy::allows_coldkey_swap(
                &protected,
                &other_protected
            ));
        });
    }

    #[test]
    fn ordinary_coldkey_can_recreate_a_retired_protected_hotkey() {
        use frame_support::assert_ok;
        sp_io::TestExternalities::default().execute_with(|| {
            let classical = AccountId::new([41; 32]);
            let retired = AccountId::new([42; 32]);
            pallet_hashed_accounts::Accounts::<Runtime>::insert(
                &retired,
                pallet_hashed_accounts::AccountRecord {
                    descriptor: subtensor_hashed::Descriptor {
                        version: 1,
                        scheme: subtensor_hashed::Scheme::Sr25519,
                        initial_commitment: [9; 32],
                    },
                    generation: 0,
                    commitment: [9; 32],
                },
            );
            assert!(HashedHotkeyOwnerPolicy::allows_owner(&classical, &retired));
            assert_ok!(crate::SubtensorModule::create_account_if_non_existent(
                &classical, &retired
            ));
            assert_eq!(pallet_subtensor::Owner::<Runtime>::get(&retired), classical);
        });
    }
}
