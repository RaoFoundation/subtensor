//! Bind an existing account to an ML-DSA-65 key without moving account state.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub use crypto::*;
pub use extension::*;
pub use pallet::*;
pub use proof::*;
pub use weights::WeightInfo;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod seed_tests;
#[cfg(test)]
mod tests;

mod crypto;
mod extension;
mod proof;
#[cfg(feature = "risc0-verifier")]
pub mod risc0;
pub mod weights;

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// An explicitly versioned key scheme. Index 1 is reserved for SLH-DSA-SHA2-128s.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum PqScheme {
    #[default]
    #[codec(index = 0)]
    MlDsa65,
}

/// Fixed scheme metadata and public key; account state remains in its original maps.
#[derive(
    Clone, Debug, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
#[scale_info(skip_type_params(MaxPublicKeyLen))]
pub struct BoundPqKey<MaxPublicKeyLen: frame_support::traits::Get<u32>> {
    pub scheme: PqScheme,
    pub public: sp_runtime::BoundedVec<u8, MaxPublicKeyLen>,
}

#[frame_support::pallet]
#[allow(clippy::expect_used)] // FRAME-generated storage and metadata code.
pub mod pallet {
    use super::*;
    use frame_support::pallet_prelude::*;
    use frame_system::pallet_prelude::*;
    use sp_runtime::transaction_validity::{
        InvalidTransaction, TransactionLongevity, TransactionPriority, TransactionSource,
        TransactionValidity, ValidTransaction,
    };

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    #[pallet::config]
    pub trait Config: frame_system::Config<AccountId = sp_runtime::AccountId32> {
        /// A verifier must prove ownership of the account's mini secret, never a static byte string.
        type MigrationProofVerifier: MigrationProofVerifier;
        type FreezeOrigin: EnsureOrigin<Self::RuntimeOrigin>;
        /// ML-DSA-65 uses exactly 1,952 bytes; the limit permits later key formats.
        #[pallet::constant]
        type MaxPqPublicKeyLen: Get<u32>;
        /// Maximum encoded migration proof. A production bound must follow the selected prover.
        #[pallet::constant]
        type MaxMigrationProofLen: Get<u32>;
        /// Unsigned migrations pay no fee; this cap is their per-block spam control.
        #[pallet::constant]
        type MaxMigrationsPerBlock: Get<u32>;
        #[pallet::constant]
        type MigrationLongevity: Get<TransactionLongevity>;
        #[pallet::constant]
        type MigrationPriority: Get<TransactionPriority>;
        type WeightInfo: WeightInfo;
    }

    #[pallet::storage]
    pub type PqKeyOf<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        T::AccountId,
        BoundPqKey<T::MaxPqPublicKeyLen>,
        OptionQuery,
    >;

    /// A PQ key bound to an EVM address, independent of AccountId32 mappings.
    #[pallet::storage]
    pub type PqKeyOfH160<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        sp_core::H160,
        BoundPqKey<T::MaxPqPublicKeyLen>,
        OptionQuery,
    >;

    /// Freezes all sr25519, ed25519 and ECDSA account authentication.
    #[pallet::storage]
    pub type EcFrozen<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// Number of successful fee-free unsigned migrations in this block.
    #[pallet::storage]
    pub type MigrationsThisBlock<T: Config> = StorageValue<_, u32, ValueQuery>;

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_initialize(_: BlockNumberFor<T>) -> Weight {
            MigrationsThisBlock::<T>::kill();
            T::DbWeight::get().writes(1)
        }
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        PqKeyBound {
            account: T::AccountId,
            scheme: PqScheme,
        },
        PqKeyBoundH160 {
            address: sp_core::H160,
            scheme: PqScheme,
        },
        EcFreezeChanged {
            frozen: bool,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        AlreadyBound,
        MigrationLimitReached,
        InvalidMigrationProof,
        InvalidPublicKey,
        InvalidPqSignature,
        EcFrozen,
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Self-authorizing mini-secret ownership proof; intentionally available during a freeze.
        /// The mini secret may come from a mnemonic or be a raw 32-byte seed.
        /// This unsigned call pays no fee; `MaxMigrationsPerBlock` limits spam.
        #[pallet::call_index(0)]
        #[pallet::weight(T::WeightInfo::migrate_with_proof())]
        pub fn migrate_with_proof(
            origin: OriginFor<T>,
            address: T::AccountId,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            ensure!(
                MigrationsThisBlock::<T>::get() < T::MaxMigrationsPerBlock::get(),
                Error::<T>::MigrationLimitReached
            );
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_proof(
                    address.as_ref(),
                    scheme,
                    &pq_public,
                    genesis.as_ref(),
                    &proof
                ),
                Error::<T>::InvalidMigrationProof
            );
            Self::bind(address, scheme, pq_public)?;
            MigrationsThisBlock::<T>::mutate(|count| *count = count.saturating_add(1));
            Ok(())
        }

        /// Legacy recovery path for custody and derived keys; unavailable after a freeze.
        #[pallet::call_index(1)]
        #[pallet::weight(T::WeightInfo::bind_with_ec_signature())]
        pub fn bind_with_ec_signature(
            origin: OriginFor<T>,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            pq_signature: BoundedVec<u8, ConstU32<ML_DSA_65_SIGNATURE_LEN>>,
        ) -> DispatchResult {
            let account = ensure_signed(origin)?;
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            let payload = (genesis, &account, b"bittensor/pq-bind").encode();
            ensure!(
                verify_pq_signature(scheme, &pq_public, &pq_signature, &payload),
                Error::<T>::InvalidPqSignature
            );
            Self::bind(account, scheme, pq_public)
        }

        /// Self-authorizing Ledger seed proof; intentionally available during either freeze state.
        #[pallet::call_index(3)]
        #[pallet::weight(T::WeightInfo::migrate_with_seed_proof())]
        pub fn migrate_with_seed_proof(
            origin: OriginFor<T>,
            address: T::AccountId,
            statement: SeedStatement,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_migration_capacity()?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_seed_proof(
                    address.as_ref(),
                    statement,
                    scheme,
                    &pq_public,
                    genesis.as_ref(),
                    &proof
                ),
                Error::<T>::InvalidMigrationProof
            );
            Self::bind(address, scheme, pq_public)?;
            Self::note_migration();
            Ok(())
        }

        /// Self-authorizing EVM seed proof; intentionally available during either freeze state.
        #[pallet::call_index(4)]
        #[pallet::weight(T::WeightInfo::migrate_h160_with_proof())]
        pub fn migrate_h160_with_proof(
            origin: OriginFor<T>,
            address: sp_core::H160,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_migration_capacity()?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_evm_proof(address, scheme, &pq_public, genesis.as_ref(), &proof),
                Error::<T>::InvalidMigrationProof
            );
            Self::bind_h160(address, scheme, pq_public)?;
            Self::note_migration();
            Ok(())
        }

        #[pallet::call_index(2)]
        #[pallet::weight(T::WeightInfo::set_ec_frozen())]
        pub fn set_ec_frozen(origin: OriginFor<T>, frozen: bool) -> DispatchResult {
            T::FreezeOrigin::ensure_origin(origin)?;
            EcFrozen::<T>::put(frozen);
            Self::deposit_event(Event::EcFreezeChanged { frozen });
            Ok(())
        }
    }

    impl<T: Config> Pallet<T> {
        pub fn is_ec_allowed(account: &T::AccountId) -> bool {
            !EcFrozen::<T>::get() && !PqKeyOf::<T>::contains_key(account)
        }

        pub fn verify_account_signature(
            account: &T::AccountId,
            scheme: PqScheme,
            signature: &[u8],
            payload: &[u8],
        ) -> bool {
            let Some(bound) = PqKeyOf::<T>::get(account) else {
                return false;
            };
            bound.scheme == scheme && verify_pq_signature(scheme, &bound.public, signature, payload)
        }

        fn valid_proof(
            address: &[u8],
            scheme: PqScheme,
            public: &[u8],
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !valid_public_key(scheme, public) {
                return false;
            }
            let Ok(address) = <[u8; 32]>::try_from(address) else {
                return false;
            };
            let Ok(genesis) = <[u8; 32]>::try_from(genesis) else {
                return false;
            };
            T::MigrationProofVerifier::verify(
                &MigrationProofJournal::new(address, scheme, public, genesis).to_bytes(),
                proof,
            )
        }

        fn valid_seed_proof(
            address: &[u8],
            statement: SeedStatement,
            scheme: PqScheme,
            public: &[u8],
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !valid_public_key(scheme, public) {
                return false;
            }
            let (Ok(address), Ok(genesis)) =
                (<[u8; 32]>::try_from(address), <[u8; 32]>::try_from(genesis))
            else {
                return false;
            };
            T::MigrationProofVerifier::verify_statement(
                MigrationProofStatement::Seed(statement),
                &MigrationProofJournal::for_seed(address, statement, scheme, public, genesis)
                    .to_bytes(),
                proof,
            )
        }

        fn valid_evm_proof(
            address: sp_core::H160,
            scheme: PqScheme,
            public: &[u8],
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !valid_public_key(scheme, public) {
                return false;
            }
            let Ok(genesis) = <[u8; 32]>::try_from(genesis) else {
                return false;
            };
            T::MigrationProofVerifier::verify_statement(
                MigrationProofStatement::Evm,
                &EvmMigrationProofJournal::new(address, scheme, public, genesis).to_bytes(),
                proof,
            )
        }

        fn ensure_migration_capacity() -> Result<(), Error<T>> {
            ensure!(
                MigrationsThisBlock::<T>::get() < T::MaxMigrationsPerBlock::get(),
                Error::<T>::MigrationLimitReached
            );
            Ok(())
        }

        fn note_migration() {
            MigrationsThisBlock::<T>::mutate(|count| *count = count.saturating_add(1));
        }

        fn bind(
            account: T::AccountId,
            scheme: PqScheme,
            public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
        ) -> DispatchResult {
            ensure!(
                valid_public_key(scheme, &public),
                Error::<T>::InvalidPublicKey
            );
            ensure!(
                !PqKeyOf::<T>::contains_key(&account),
                Error::<T>::AlreadyBound
            );
            PqKeyOf::<T>::insert(&account, BoundPqKey { scheme, public });
            Self::deposit_event(Event::PqKeyBound { account, scheme });
            Ok(())
        }

        fn bind_h160(
            address: sp_core::H160,
            scheme: PqScheme,
            public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
        ) -> DispatchResult {
            ensure!(
                valid_public_key(scheme, &public),
                Error::<T>::InvalidPublicKey
            );
            ensure!(
                !PqKeyOfH160::<T>::contains_key(address),
                Error::<T>::AlreadyBound
            );
            PqKeyOfH160::<T>::insert(address, BoundPqKey { scheme, public });
            // TODO(pq-evm): replace this write with the enforcement worker's
            // Pallet::do_bind_h160; reject ECDSA authorization and require PQ-signed evm.call.
            Self::deposit_event(Event::PqKeyBoundH160 { address, scheme });
            Ok(())
        }
    }

    #[pallet::validate_unsigned]
    impl<T: Config> ValidateUnsigned for Pallet<T> {
        type Call = Call<T>;

        fn validate_unsigned(_source: TransactionSource, call: &Self::Call) -> TransactionValidity {
            let (provides, valid) = match call {
                Call::migrate_with_proof {
                    address,
                    scheme,
                    pq_public,
                    proof,
                } => {
                    ensure!(
                        !PqKeyOf::<T>::contains_key(address),
                        InvalidTransaction::Stale
                    );
                    ensure!(
                        MigrationsThisBlock::<T>::get() < T::MaxMigrationsPerBlock::get(),
                        InvalidTransaction::ExhaustsResources
                    );
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        Self::valid_proof(
                            address.as_ref(),
                            *scheme,
                            pq_public,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_with_seed_proof {
                    address,
                    statement,
                    scheme,
                    pq_public,
                    proof,
                } => {
                    ensure!(
                        !PqKeyOf::<T>::contains_key(address),
                        InvalidTransaction::Stale
                    );
                    ensure!(
                        MigrationsThisBlock::<T>::get() < T::MaxMigrationsPerBlock::get(),
                        InvalidTransaction::ExhaustsResources
                    );
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        Self::valid_seed_proof(
                            address.as_ref(),
                            *statement,
                            *scheme,
                            pq_public,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_h160_with_proof {
                    address,
                    scheme,
                    pq_public,
                    proof,
                } => {
                    ensure!(
                        !PqKeyOfH160::<T>::contains_key(address),
                        InvalidTransaction::Stale
                    );
                    ensure!(
                        MigrationsThisBlock::<T>::get() < T::MaxMigrationsPerBlock::get(),
                        InvalidTransaction::ExhaustsResources
                    );
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"h160".encode(), address).encode(),
                        Self::valid_evm_proof(
                            *address,
                            *scheme,
                            pq_public,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                _ => return InvalidTransaction::Call.into(),
            };
            ensure!(valid, InvalidTransaction::BadProof);
            // Each ready migration has a unique tag: a full block must not leave distinct
            // addresses in the future queue. After the reset, previously capped clients
            // resubmit; a non-zero cap alone cannot guarantee liveness under sustained spam.
            ValidTransaction::with_tag_prefix("PqKeyMigration")
                .priority(T::MigrationPriority::get())
                .longevity(T::MigrationLongevity::get())
                .and_provides(provides)
                .propagate(true)
                .build()
        }

        fn pre_dispatch(call: &Self::Call) -> Result<(), TransactionValidityError> {
            Self::validate_unsigned(TransactionSource::InBlock, call).map(|_| ())
        }
    }
}
