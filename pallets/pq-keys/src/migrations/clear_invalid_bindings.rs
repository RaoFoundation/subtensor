//! One-shot migration clearing the six proof-based `PqKeys` bindings created at
//! mainnet blocks 9,832,964–9,833,874 so those accounts regain classical signing access.

use crate::{BindGuard, Config, KeyAlg, KeyCommitment, PqCommitmentOf, PqKeyOf, key_commitment};
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    storage::unhashed,
    traits::{Get, OnRuntimeUpgrade},
    weights::Weight,
};
use hex_literal::hex;
use sp_core::{H256, hashing::twox_128};
use sp_runtime::AccountId32;

#[cfg(feature = "try-runtime")]
use crate::{EcFrozen, Pallet};
#[cfg(feature = "try-runtime")]
use codec::{Decode, Encode};
#[cfg(feature = "try-runtime")]
use sp_runtime::TryRuntimeError;

const TARGET_COMMITMENT: KeyCommitment = KeyCommitment {
    alg: KeyAlg::MlDsa65,
    hash: H256(hex!(
        "6d02bcd2e91844ba383cf7cead4b44d3d5764f2648b1f4a72354711b1cbbfb72"
    )),
};

const TARGET_ACCOUNTS: [[u8; 32]; 6] = [
    // 5G6XXKA1VYNQUYENJYjPvAzpms5p2m1kBZAtz7w5m9M1Wztn (block 9,832,964)
    hex!("b254a3657e827e67e788804d19482373d03a4288461149a6dd53acdf88189f18"),
    // 5FS3tiGfwi2g8YhCHC2cpvJ4YyBWgXX2sjvFRk9e53PYpvaU (block 9,833,544)
    hex!("94fc4c6812fe1fd906b6b5d4230b23907283a49d591ab48b040be553c4ad4400"),
    // 5GYLM5xLj3rDmMLCYeagfbZG8Pa7V3jaxFGcPyzYc6YR7iYC (block 9,833,666)
    hex!("c6036557f2c848e0b048b535bf8cbb343a76d707540aeb44d03f66669dde1a51"),
    // 5GYrTnhReLXCyhj7YZAWFFaDa1tZDUdnX6ZTqghNm4SSVP7K (block 9,833,678)
    hex!("c668c61d45319da9df254d66d87f090480eb6721bdf3bac6daaa17fe7cef3b54"),
    // 5H7Tdwq3yVtv9NqdMuBmw8wQeoHVSP3VGXHKV3xwULqDt73C (block 9,833,777)
    hex!("df47096fb2d052c476cfb018eca62e0e24763334bec5695558e5e40ffea743bb"),
    // 5GUkyA37dHnc1rEijDtvBe5yYNCpaNjaHGqB7DY9Kb2KgSj3 (block 9,833,874)
    hex!("c3494c8951d074c9cb783595490797f343d6aa963a359079deb137fcfcf08cdb"),
];

fn flag_key() -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(&twox_128(b"PqKeys"));
    key.extend_from_slice(&twox_128(b"ClearInvalidBindingsV1"));
    key
}

fn run<T: Config>(target: KeyCommitment) -> Weight {
    let db = T::DbWeight::get();
    let flag = flag_key();
    if unhashed::exists(&flag) {
        return db.reads(1);
    }
    let mut weight = db.reads(1);
    let mut cleared = 0u32;
    for raw in TARGET_ACCOUNTS {
        let account = AccountId32::new(raw);
        let has_commitment = PqCommitmentOf::<T>::get(&account) == Some(target);
        let has_key = PqKeyOf::<T>::get(&account).is_some_and(|bound| {
            key_commitment(KeyAlg::from_pq_scheme(bound.scheme), &bound.public) == target
        });
        weight = weight.saturating_add(db.reads(2));
        if !has_commitment && !has_key {
            log::info!(
                target: "runtime::pq-keys",
                "clear_invalid_bindings: target commitment not matched for {account:?}; skipping",
            );
            continue;
        }
        if has_commitment {
            PqCommitmentOf::<T>::remove(&account);
            weight = weight.saturating_add(db.writes(1));
        }
        if has_key {
            PqKeyOf::<T>::remove(&account);
            weight = weight.saturating_add(db.writes(1));
        }
        weight = weight.saturating_add(db.reads(1));
        let sufficients_decremented = frame_system::Pallet::<T>::sufficients(&account) > 0;
        if sufficients_decremented {
            frame_system::Pallet::<T>::dec_sufficients(&account);
            weight = weight.saturating_add(db.reads_writes(1, 1));
        }
        T::BindGuard::on_authority_changed(&account);
        weight = weight.saturating_add(db.reads_writes(7, 3));
        cleared = cleared.saturating_add(1);
        log::info!(
            target: "runtime::pq-keys",
            "clear_invalid_bindings: cleared {account:?} (commitment={has_commitment}, key={has_key}, sufficients_decremented={sufficients_decremented})",
        );
    }
    unhashed::put_raw(&flag, &[1]);
    log::info!(
        target: "runtime::pq-keys",
        "clear_invalid_bindings: completed ({cleared}/{} accounts cleared)",
        TARGET_ACCOUNTS.len(),
    );
    weight.saturating_add(db.writes(1))
}

pub struct Migration<T>(PhantomData<T>);

impl<T: Config> OnRuntimeUpgrade for Migration<T> {
    fn on_runtime_upgrade() -> Weight {
        run::<T>(TARGET_COMMITMENT)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
        let already_ran = unhashed::exists(&flag_key());
        let snapshot: Vec<([u8; 32], u32, bool)> = TARGET_ACCOUNTS
            .iter()
            .map(|raw| {
                let account = AccountId32::new(*raw);
                let matched = PqCommitmentOf::<T>::get(&account) == Some(TARGET_COMMITMENT)
                    || PqKeyOf::<T>::get(&account).is_some_and(|bound| {
                        key_commitment(KeyAlg::from_pq_scheme(bound.scheme), &bound.public)
                            == TARGET_COMMITMENT
                    });
                (
                    *raw,
                    frame_system::Pallet::<T>::sufficients(&account),
                    matched,
                )
            })
            .collect();
        Ok((already_ran, snapshot).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
        let (already_ran, snapshot) =
            <(bool, Vec<([u8; 32], u32, bool)>)>::decode(&mut state.as_slice())
                .map_err(|_| "invalid clear_invalid_bindings pre_upgrade state")?;
        frame_support::ensure!(
            unhashed::exists(&flag_key()),
            "clear_invalid_bindings migration flag missing"
        );
        if already_ran {
            return Ok(());
        }
        for (raw, sufficients_before, matched) in snapshot {
            let account = AccountId32::new(raw);
            if matched {
                frame_support::ensure!(
                    !Pallet::<T>::is_bound(&account),
                    "target PQ binding still present after migration"
                );
                frame_support::ensure!(
                    EcFrozen::<T>::get() || Pallet::<T>::is_ec_allowed(&account),
                    "classical signing not restored after migration"
                );
            }
            let expected = if matched {
                sufficients_before.saturating_sub(1)
            } else {
                sufficients_before
            };
            frame_support::ensure!(
                frame_system::Pallet::<T>::sufficients(&account) == expected,
                "unexpected sufficients count after clearing PQ binding"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BoundPqKey, ML_DSA_65_PUBLIC_KEY_LEN, PqScheme,
        mock::{PqKeys, Test, new_test_ext},
    };
    use sp_core::crypto::Ss58Codec;

    #[test]
    fn target_account_bytes_match_expected_ss58_addresses() {
        let expected = [
            "5G6XXKA1VYNQUYENJYjPvAzpms5p2m1kBZAtz7w5m9M1Wztn",
            "5FS3tiGfwi2g8YhCHC2cpvJ4YyBWgXX2sjvFRk9e53PYpvaU",
            "5GYLM5xLj3rDmMLCYeagfbZG8Pa7V3jaxFGcPyzYc6YR7iYC",
            "5GYrTnhReLXCyhj7YZAWFFaDa1tZDUdnX6ZTqghNm4SSVP7K",
            "5H7Tdwq3yVtv9NqdMuBmw8wQeoHVSP3VGXHKV3xwULqDt73C",
            "5GUkyA37dHnc1rEijDtvBe5yYNCpaNjaHGqB7DY9Kb2KgSj3",
        ];
        for (raw, ss58) in TARGET_ACCOUNTS.iter().zip(expected) {
            assert_eq!(
                AccountId32::from_ss58check(ss58),
                Ok(AccountId32::new(*raw))
            );
        }
    }

    #[test]
    fn migration_clears_matching_commitment_preserves_others_and_is_idempotent() {
        new_test_ext().execute_with(|| {
            let account = AccountId32::new(TARGET_ACCOUNTS[2]);
            let other_target = AccountId32::new(TARGET_ACCOUNTS[0]);
            let unaffected = AccountId32::new([0x99u8; 32]);
            let other_commitment = KeyCommitment {
                alg: KeyAlg::MlDsa65,
                hash: H256::repeat_byte(0x11),
            };

            for acct in [&account, &other_target, &unaffected] {
                frame_system::Pallet::<Test>::inc_providers(acct);
                frame_system::Pallet::<Test>::inc_sufficients(acct);
            }
            frame_system::Account::<Test>::mutate(&account, |info| info.nonce = 1);
            PqCommitmentOf::<Test>::insert(&account, TARGET_COMMITMENT);
            PqCommitmentOf::<Test>::insert(&other_target, other_commitment);
            PqCommitmentOf::<Test>::insert(&unaffected, TARGET_COMMITMENT);

            assert!(PqKeys::is_bound(&account));
            assert!(!PqKeys::is_ec_allowed(&account));

            Migration::<Test>::on_runtime_upgrade();
            assert!(!PqCommitmentOf::<Test>::contains_key(&account));
            assert!(!PqKeys::is_bound(&account));
            assert!(PqKeys::is_ec_allowed(&account));
            assert_eq!(frame_system::Pallet::<Test>::sufficients(&account), 0);
            assert_eq!(frame_system::Pallet::<Test>::providers(&account), 1);
            assert_eq!(frame_system::Pallet::<Test>::account_nonce(&account), 1);

            assert_eq!(
                PqCommitmentOf::<Test>::get(&other_target),
                Some(other_commitment)
            );
            assert_eq!(frame_system::Pallet::<Test>::sufficients(&other_target), 1);
            assert_eq!(
                PqCommitmentOf::<Test>::get(&unaffected),
                Some(TARGET_COMMITMENT)
            );
            assert_eq!(frame_system::Pallet::<Test>::sufficients(&unaffected), 1);
            assert!(unhashed::exists(&flag_key()));

            PqCommitmentOf::<Test>::insert(&account, TARGET_COMMITMENT);
            let second = Migration::<Test>::on_runtime_upgrade();
            let db: frame_support::weights::RuntimeDbWeight =
                <Test as frame_system::Config>::DbWeight::get();
            assert_eq!(second, db.reads(1));
            assert!(PqCommitmentOf::<Test>::contains_key(&account));
        });
    }

    #[test]
    fn migration_clears_revealed_pq_key_and_restores_classical_access() {
        new_test_ext().execute_with(|| {
            let account = AccountId32::new(TARGET_ACCOUNTS[5]);
            let other = AccountId32::new(TARGET_ACCOUNTS[1]);
            let target_pub = [0x42u8; ML_DSA_65_PUBLIC_KEY_LEN];
            let other_pub = [0x77u8; ML_DSA_65_PUBLIC_KEY_LEN];
            let target = key_commitment(KeyAlg::MlDsa65, &target_pub);

            for acct in [&account, &other] {
                frame_system::Pallet::<Test>::inc_providers(acct);
                frame_system::Pallet::<Test>::inc_sufficients(acct);
            }
            PqKeyOf::<Test>::insert(
                &account,
                BoundPqKey {
                    scheme: PqScheme::MlDsa65,
                    public: frame_support::BoundedVec::truncate_from(target_pub.to_vec()),
                },
            );
            PqKeyOf::<Test>::insert(
                &other,
                BoundPqKey {
                    scheme: PqScheme::MlDsa65,
                    public: frame_support::BoundedVec::truncate_from(other_pub.to_vec()),
                },
            );

            assert!(PqKeys::is_bound(&account));
            assert!(!PqKeys::is_ec_allowed(&account));

            run::<Test>(target);

            assert!(!PqKeyOf::<Test>::contains_key(&account));
            assert!(!PqKeys::is_bound(&account));
            assert!(PqKeys::is_ec_allowed(&account));
            assert_eq!(frame_system::Pallet::<Test>::sufficients(&account), 0);
            assert_eq!(frame_system::Pallet::<Test>::providers(&account), 1);

            assert!(PqKeyOf::<Test>::contains_key(&other));
            assert_eq!(frame_system::Pallet::<Test>::sufficients(&other), 1);
        });
    }
}
