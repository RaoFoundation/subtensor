//! Coldkey swaps must preserve a protected account's signature scheme. Owning,
//! associating, or recreating a hotkey no longer requires matching strength.
use crate::{AccountId, Runtime, hashed_auth::compatible_authority};
use frame_support::{StorageDoubleMap, weights::Weight};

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

    fn is_blank_hashed_registration(account: &AccountId, sponsor: &AccountId) -> bool {
        use sp_runtime::traits::Zero;
        let blank_direct = (pallet_hashed_accounts::Accounts::<Runtime>::get(account)
            .is_some_and(|r| r.generation == 0)
            || pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(account)
                .is_some_and(|r| r.generation == 0))
            && pallet_hashed_accounts::RegistrationSponsor::<Runtime>::get(account).as_ref()
                == Some(sponsor);
        let sponsored_pure = !blank_direct
            && pallet_hashed_accounts::DerivedAuthorities::<Runtime>::get(account).is_some_and(
                |record| {
                    matches!(
                        record.descriptor,
                        pallet_hashed_accounts::DerivedDescriptor::PureProxy { ref spawner, .. }
                            if spawner == sponsor
                    )
                },
            )
            && {
                let proxies = pallet_subtensor_proxy::Proxies::<Runtime>::get(account).0;
                proxies
                    .iter()
                    .any(|p| &p.delegate == sponsor && p.proxy_type == crate::ProxyType::Any)
                    && !proxies
                        .iter()
                        .any(|p| &p.delegate != sponsor && p.proxy_type == crate::ProxyType::Any)
            };
        if !blank_direct && !sponsored_pure {
            return false;
        }
        // `register` and `register_derived_with_sponsor` set `providers = 1` and `nonce = 1`;
        // any subsequent signed transaction (or rotation) increments `nonce` past 1.
        let info = frame_system::Account::<Runtime>::get(account);
        info.providers == 1
            && info.consumers == 0
            && info.sufficients == 0
            && info.nonce == 1
            && info.data.free.is_zero()
            && info.data.reserved.is_zero()
    }

    fn has_external_account_state(account: &AccountId) -> bool {
        use sp_runtime::traits::Zero;
        // tUSD and the shares of the tUSD/TAO pool live outside the accounts of the system
        // pallet, and a coldkey swap merges them (`RuntimeLending::on_coldkey_swap`).
        if !pallet_evm::AccountNonces::<Runtime>::get(account).is_zero()
            || pallet_subtensor_proxy::Announcements::<Runtime>::contains_key(account)
            || pallet_tusd::Balances::<Runtime>::contains_key(account)
            || pallet_liquidity_book::Positions::<Runtime>::contains_prefix(account)
        {
            return true;
        }
        let alias = pallet_hashed_accounts::Pallet::<Runtime>::evm_alias(account);
        pallet_hashed_accounts::EvmAliases::<Runtime>::get(alias).as_ref() == Some(account) && {
            let address = sp_core::H160::from(alias);
            let backing = crate::evm_origin::legacy_backing_account(address);
            // `prepare_hashed_alias` initializes the EVM backing nonce to 1 on registration;
            // `> 1` or any `AccountNonces` entry means an EVM tx actually executed.
            pallet_evm::AccountCodes::<Runtime>::contains_key(address)
                || pallet_evm::AccountStorages::<Runtime>::contains_prefix(address)
                || !pallet_evm::AccountNonces::<Runtime>::get(&backing).is_zero()
                || frame_system::Pallet::<Runtime>::account_nonce(&backing) > 1
        }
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

    #[test]
    fn external_state_verifies_evm_alias_and_protected_pure_swap_and_batch_register_work() {
        sp_io::TestExternalities::default().execute_with(|| {
            crate::System::set_block_number(5);
            // An unrelated account sharing a 20-byte prefix with an EVM contract, or a retired
            // hotkey with a non-zero Substrate nonce, must not trigger `has_external_account_state`.
            let contract_h160 = sp_core::H160::repeat_byte(0xAA);
            pallet_evm::AccountCodes::<Runtime>::insert(contract_h160, vec![0x60, 0x00]);
            let mut prefix_match = [0u8; 32];
            prefix_match[..20].copy_from_slice(contract_h160.as_bytes());
            prefix_match[20] = 7;
            assert!(!HashedHotkeyOwnerPolicy::has_external_account_state(
                &AccountId::new(prefix_match)
            ));
            let retired = AccountId::new([0xBB; 32]);
            frame_system::Pallet::<Runtime>::inc_account_nonce(&retired);
            assert!(!HashedHotkeyOwnerPolicy::has_external_account_state(
                &retired
            ));

            // Sponsor-derived blank pure proxy passes `is_blank_hashed_registration` even in a
            // later block (unblocking `btcli proxy protect` coldkey swap migration).
            let spawner = AccountId::new([0xCC; 32]);
            pallet_hashed_accounts::MlDsaAccounts::<Runtime>::insert(
                &spawner,
                pallet_hashed_accounts::MlDsaAccountRecord {
                    descriptor: subtensor_hashed::mldsa::Descriptor {
                        version: 2,
                        algorithm: 4,
                        initial_commitment: [9; 64],
                    },
                    generation: 0,
                    commitment: [9; 64],
                },
            );
            let descriptor = pallet_hashed_accounts::DerivedDescriptor::PureProxy {
                spawner: spawner.clone(),
                proxy_type: vec![0u8].try_into().unwrap(),
                index: 0,
                height: 5,
                extrinsic_index: 0,
            };
            let pure = descriptor.account_id();
            pallet_hashed_accounts::DerivedAuthorities::<Runtime>::insert(
                &pure,
                pallet_hashed_accounts::DerivedAuthorityRecord {
                    descriptor,
                    pq_dependencies: Default::default(),
                    depth: 1,
                    nodes: 2,
                },
            );
            pallet_hashed_accounts::EvmAliases::<Runtime>::insert(
                pallet_hashed_accounts::Pallet::<Runtime>::evm_alias(&pure),
                &pure,
            );
            let mut proxies = frame_support::BoundedVec::default();
            proxies
                .try_push(pallet_subtensor_proxy::ProxyDefinition {
                    delegate: spawner.clone(),
                    proxy_type: crate::ProxyType::Any,
                    delay: 100,
                })
                .unwrap();
            pallet_subtensor_proxy::Proxies::<Runtime>::insert(
                &pure,
                (proxies, crate::TaoBalance::new(0)),
            );
            frame_system::Pallet::<Runtime>::inc_providers(&pure);
            frame_system::Pallet::<Runtime>::inc_account_nonce(&pure);
            crate::System::set_block_number(10);
            assert!(HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &pure, &spawner
            ));
            assert!(!HashedHotkeyOwnerPolicy::has_external_account_state(&pure));
            // Adding a narrow non-Any proxy keeps blank status when no deposit is reserved;
            // adding a second Any delegate revokes it.
            pallet_subtensor_proxy::Proxies::<Runtime>::mutate(&pure, |(list, _)| {
                list.try_push(pallet_subtensor_proxy::ProxyDefinition {
                    delegate: AccountId::new([0xCE; 32]),
                    proxy_type: crate::ProxyType::Staking,
                    delay: 0,
                })
                .unwrap();
            });
            assert!(HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &pure, &spawner
            ));
            assert_eq!(
                <crate::Proxier as pallet_subtensor::ProxyInterface<AccountId>>::any_proxy_is_immediate(
                    &pure, &spawner
                ),
                Some(false)
            );
            pallet_subtensor_proxy::Proxies::<Runtime>::mutate(&pure, |(list, _)| {
                list.try_push(pallet_subtensor_proxy::ProxyDefinition {
                    delegate: AccountId::new([0xCD; 32]),
                    proxy_type: crate::ProxyType::Any,
                    delay: 0,
                })
                .unwrap();
            });
            assert!(!HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &pure, &spawner
            ));

            // Blank registered classical and ML-DSA accounts pass only for their sponsor until used.
            let reg_a = AccountId::new([0xD1; 32]);
            let reg_b = AccountId::new([0xD2; 32]);
            let outsider = AccountId::new([0xD9; 32]);
            frame_system::Pallet::<Runtime>::inc_providers(&reg_a);
            frame_system::Pallet::<Runtime>::inc_account_nonce(&reg_a);
            pallet_hashed_accounts::Accounts::<Runtime>::insert(
                &reg_a,
                pallet_hashed_accounts::AccountRecord {
                    descriptor: subtensor_hashed::Descriptor {
                        version: 1,
                        scheme: subtensor_hashed::Scheme::Sr25519,
                        initial_commitment: [1; 32],
                    },
                    generation: 0,
                    commitment: [1; 32],
                },
            );
            pallet_hashed_accounts::RegistrationSponsor::<Runtime>::insert(&reg_a, &spawner);
            frame_system::Pallet::<Runtime>::inc_providers(&reg_b);
            frame_system::Pallet::<Runtime>::inc_account_nonce(&reg_b);
            pallet_hashed_accounts::MlDsaAccounts::<Runtime>::insert(
                &reg_b,
                pallet_hashed_accounts::MlDsaAccountRecord {
                    descriptor: subtensor_hashed::mldsa::Descriptor {
                        version: 2,
                        algorithm: 4,
                        initial_commitment: [2; 64],
                    },
                    generation: 0,
                    commitment: [2; 64],
                },
            );
            pallet_hashed_accounts::RegistrationSponsor::<Runtime>::insert(&reg_b, &spawner);
            crate::System::set_block_number(25);
            assert!(HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &reg_a, &spawner
            ));
            assert!(HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &reg_b, &spawner
            ));
            assert!(!HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &reg_a, &outsider
            ));
            assert!(!HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &reg_b, &outsider
            ));
            // Any subsequent tx (nonce > 1) revokes blank status.
            frame_system::Pallet::<Runtime>::inc_account_nonce(&reg_a);
            assert!(!HashedHotkeyOwnerPolicy::is_blank_hashed_registration(
                &reg_a, &spawner
            ));

            // Classical Any proxy on a PQ destination is neutralized by `HashedProxyPolicy`
            // and must not bypass coldkey-swap consent.
            let classical_delegate = AccountId::new([0xC0; 32]);
            let mut pq_proxies = frame_support::BoundedVec::default();
            pq_proxies
                .try_push(pallet_subtensor_proxy::ProxyDefinition {
                    delegate: classical_delegate.clone(),
                    proxy_type: crate::ProxyType::Any,
                    delay: 0,
                })
                .unwrap();
            pallet_subtensor_proxy::Proxies::<Runtime>::insert(
                &reg_b,
                (pq_proxies, crate::TaoBalance::new(0)),
            );
            assert_eq!(
                <crate::Proxier as pallet_subtensor::ProxyInterface<AccountId>>::any_proxy_is_immediate(
                    &reg_b, &classical_delegate
                ),
                None
            );
        });
    }

    #[test]
    fn immediate_any_proxy_does_not_bypass_destination_swap_freeze() {
        use frame_support::{assert_noop, assert_ok};
        sp_io::TestExternalities::default().execute_with(|| {
            crate::System::set_block_number(5);
            let src = AccountId::new([0xD1; 32]);
            let dest = AccountId::new([0xD2; 32]);
            let cost = crate::TaoBalance::new(
                u64::from(pallet_subtensor::Pallet::<Runtime>::get_key_swap_cost())
                    .saturating_add(10_000_000_000),
            );
            <crate::Balances as frame_support::traits::Currency<_>>::make_free_balance_be(
                &src, cost,
            );
            let mut proxies = frame_support::BoundedVec::default();
            proxies
                .try_push(pallet_subtensor_proxy::ProxyDefinition {
                    delegate: src.clone(),
                    proxy_type: crate::ProxyType::Any,
                    delay: 0,
                })
                .unwrap();
            pallet_subtensor_proxy::Proxies::<Runtime>::insert(
                &dest,
                (proxies, crate::TaoBalance::new(0)),
            );

            pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(
                &dest,
                (100u32, sp_core::H256::repeat_byte(1)),
            );
            assert_noop!(
                pallet_subtensor::Pallet::<Runtime>::swap_coldkey(
                    crate::RuntimeOrigin::signed(src.clone()),
                    dest.clone(),
                )
                .map(|_| ())
                .map_err(|e| e.error),
                pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationNotAllowed
            );
            pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::remove(&dest);

            pallet_subtensor::ColdkeySwapDisputes::<Runtime>::insert(&dest, 100u32);
            assert_noop!(
                pallet_subtensor::Pallet::<Runtime>::swap_coldkey(
                    crate::RuntimeOrigin::signed(src.clone()),
                    dest.clone(),
                )
                .map(|_| ())
                .map_err(|e| e.error),
                pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationNotAllowed
            );
            pallet_subtensor::ColdkeySwapDisputes::<Runtime>::remove(&dest);

            assert_ok!(pallet_subtensor::Pallet::<Runtime>::swap_coldkey(
                crate::RuntimeOrigin::signed(src),
                dest,
            ));
        });
    }
}
