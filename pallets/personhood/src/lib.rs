//! Open proof-of-personhood attestation pallet.
//!
//! Stores `(attester, coldkey) -> Attestation` records backed by a refundable
//! per-row hold on `attester`. Consumers choose which attester accounts to trust.
#![cfg_attr(not(feature = "std"), no_std)]

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
    pallet_prelude::*,
    traits::{
        Get,
        fungible::{Inspect, Mutate, MutateHold},
        tokens::Precision,
    },
};
use frame_system::pallet_prelude::*;
use scale_info::TypeInfo;
use sp_runtime::{RuntimeDebug, SaturatedConversion};
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::TaoBalance;

pub use pallet::*;
pub use weights::WeightInfo;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
pub mod weights;

/// Opaque, attester-scoped identifier for one unique human (non-zero 32 bytes).
pub type PersonId = [u8; 32];

/// Stored attestation binding `coldkey` to `person_id` under one `attester`.
#[freeze_struct("3d5b75694b68882d")]
#[derive(
    Encode,
    Decode,
    DecodeWithMemTracking,
    Clone,
    Copy,
    PartialEq,
    Eq,
    RuntimeDebug,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct Attestation {
    /// Non-zero attester-scoped human identifier.
    pub person_id: PersonId,
    /// Inclusive expiry block (`now <= expires_at`). `None` means no expiry.
    pub expires_at: Option<u64>,
    /// Refundable hold placed on `attester` when this row was created.
    pub deposit: TaoBalance,
}

const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

#[frame_support::pallet]
#[allow(clippy::expect_used)]
pub mod pallet {
    use super::*;

    #[pallet::pallet]
    #[pallet::storage_version(STORAGE_VERSION)]
    pub struct Pallet<T>(_);

    /// Reason used for refundable attestation holds on the attester account.
    #[pallet::composite_enum]
    pub enum HoldReason {
        /// Refundable storage hold backing an active attestation row.
        Attestation,
    }

    #[pallet::config]
    pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
        /// Overarching runtime hold reason.
        type RuntimeHoldReason: From<HoldReason>;

        /// Native currency used for refundable attestation holds.
        type Currency: Inspect<Self::AccountId, Balance = TaoBalance>
            + Mutate<Self::AccountId>
            + MutateHold<Self::AccountId, Reason = Self::RuntimeHoldReason>;

        /// Refundable hold placed on `attester` for each newly created attestation row.
        #[pallet::constant]
        type AttestationDeposit: Get<TaoBalance>;

        /// Weight information for pallet extrinsics.
        type WeightInfo: WeightInfo;
    }

    /// Canonical `(attester, coldkey) -> Attestation` table.
    #[pallet::storage]
    pub type Attestations<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        T::AccountId,
        Blake2_128Concat,
        T::AccountId,
        Attestation,
        OptionQuery,
    >;

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// An attester created or updated an attestation for `coldkey`.
        Attested {
            /// Attester account issuing the attestation.
            attester: T::AccountId,
            /// Subject coldkey being attested.
            coldkey: T::AccountId,
            /// Non-zero attester-scoped human identifier.
            person_id: PersonId,
            /// Optional inclusive expiry block.
            expires_at: Option<u64>,
        },
        /// An attester revoked its attestation for `coldkey`.
        Revoked {
            /// Attester account that revoked the attestation.
            attester: T::AccountId,
            /// Subject coldkey whose attestation was revoked.
            coldkey: T::AccountId,
            /// Previously recorded `person_id`.
            person_id: PersonId,
        },
        /// A coldkey removed an attester's attestation for itself.
        Unlinked {
            /// Attester account whose attestation was removed.
            attester: T::AccountId,
            /// Subject coldkey that unlinked the attestation.
            coldkey: T::AccountId,
            /// Previously recorded `person_id`.
            person_id: PersonId,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// `person_id` must not be all zeros.
        InvalidPersonId,
        /// `expires_at` must be strictly greater than the current block number.
        InvalidExpiry,
        /// No attestation exists for `(attester, coldkey)`.
        AttestationNotFound,
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        #![deny(clippy::expect_used)]

        /// Create or update an attestation binding `coldkey` to `person_id` under the signer.
        #[pallet::call_index(0)]
        #[pallet::weight(T::WeightInfo::attest())]
        pub fn attest(
            origin: OriginFor<T>,
            coldkey: T::AccountId,
            person_id: PersonId,
            expires_at: Option<u64>,
        ) -> DispatchResult {
            let attester = ensure_signed(origin)?;
            Self::do_attest(&attester, &coldkey, person_id, expires_at)
        }

        /// Revoke an attestation issued by the signer for `coldkey`, releasing the hold.
        #[pallet::call_index(1)]
        #[pallet::weight(T::WeightInfo::revoke())]
        pub fn revoke(origin: OriginFor<T>, coldkey: T::AccountId) -> DispatchResult {
            let attester = ensure_signed(origin)?;
            Self::do_remove(&attester, &coldkey, false)
        }

        /// Remove an attestation for the signing coldkey under `attester`, returning the hold to `attester`.
        #[pallet::call_index(2)]
        #[pallet::weight(T::WeightInfo::unlink())]
        pub fn unlink(origin: OriginFor<T>, attester: T::AccountId) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            Self::do_remove(&attester, &coldkey, true)
        }
    }

    impl<T: Config> Pallet<T> {
        /// Returns `(valid, person_id, expires_at)` if a row exists for `(attester, coldkey)`.
        pub fn get_attestation_status(
            attester: &T::AccountId,
            coldkey: &T::AccountId,
        ) -> Option<(bool, PersonId, Option<u64>)> {
            let row = Attestations::<T>::get(attester, coldkey)?;
            let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
            let valid = row.expires_at.is_none_or(|exp| now <= exp);
            Some((valid, row.person_id, row.expires_at))
        }

        pub(crate) fn do_attest(
            attester: &T::AccountId,
            coldkey: &T::AccountId,
            person_id: PersonId,
            expires_at: Option<u64>,
        ) -> DispatchResult {
            ensure!(person_id != [0u8; 32], Error::<T>::InvalidPersonId);
            let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
            if let Some(exp) = expires_at {
                ensure!(exp > now, Error::<T>::InvalidExpiry);
            }

            let deposit = match Attestations::<T>::get(attester, coldkey) {
                Some(existing) => existing.deposit,
                None => {
                    let deposit = T::AttestationDeposit::get();
                    if !deposit.is_zero() {
                        T::Currency::hold(&HoldReason::Attestation.into(), attester, deposit)?;
                    }
                    deposit
                }
            };

            Attestations::<T>::insert(
                attester,
                coldkey,
                Attestation {
                    person_id,
                    expires_at,
                    deposit,
                },
            );

            Self::deposit_event(Event::Attested {
                attester: attester.clone(),
                coldkey: coldkey.clone(),
                person_id,
                expires_at,
            });
            Ok(())
        }

        pub(crate) fn do_remove(
            attester: &T::AccountId,
            coldkey: &T::AccountId,
            by_coldkey: bool,
        ) -> DispatchResult {
            let existing =
                Attestations::<T>::get(attester, coldkey).ok_or(Error::<T>::AttestationNotFound)?;

            if !existing.deposit.is_zero() {
                T::Currency::release(
                    &HoldReason::Attestation.into(),
                    attester,
                    existing.deposit,
                    Precision::Exact,
                )?;
            }

            Attestations::<T>::remove(attester, coldkey);

            if by_coldkey {
                Self::deposit_event(Event::Unlinked {
                    attester: attester.clone(),
                    coldkey: coldkey.clone(),
                    person_id: existing.person_id,
                });
            } else {
                Self::deposit_event(Event::Revoked {
                    attester: attester.clone(),
                    coldkey: coldkey.clone(),
                    person_id: existing.person_id,
                });
            }
            Ok(())
        }
    }
}
