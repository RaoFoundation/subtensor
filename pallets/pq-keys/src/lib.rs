//! Bind an existing account to an ML-DSA-65 or SLH-DSA-SHAKE-128s key without moving account state.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub use crypto::*;
pub use extension::*;
pub use pallet::*;
pub use proof::*;
pub use weights::WeightInfo;

#[cfg(all(test, feature = "runtime-benchmarks", feature = "risc0-verifier"))]
mod benchmark_mock;
#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod h160_tests;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod receipt_tests;
#[cfg(test)]
mod rolling_tests;
#[cfg(test)]
mod seed_tests;
#[cfg(test)]
mod tests;

mod crypto;
mod extension;
mod migrations;
mod proof;
#[cfg(feature = "risc0-verifier")]
pub mod risc0;
pub mod weights;

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// An explicitly versioned key scheme. Index 1 selects SLH-DSA-SHAKE-128s; index 2 selects ML-DSA-44.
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
    #[codec(index = 1)]
    SlhDsaShake128s,
    #[codec(index = 2)]
    MlDsa44,
}

/// Cursor and completion marker for the one-time H160 binding index backfill.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum H160IndexProgress {
    Revealed(Option<sp_core::H160>),
    Rotating(Option<sp_core::H160>),
    Complete,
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

/// Target account for root-only governance PQ key recovery.
#[derive(
    Clone, Debug, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub enum RecoveryTarget {
    /// A native `AccountId32` (lost-seed ordinary account, custody/derived/multisig/proxy key,
    /// lost PQ key/commitment, or `HashedAccounts` account).
    #[codec(index = 0)]
    Native(sp_runtime::AccountId32),
    /// An Ethereum H160 address (lost-seed EOA, Safe / smart contract wallet, or `EvmAliases`
    /// address). Resolves via `EvmAddressMapping::into_account_id` and binds both `PqKeyOfH160`
    /// and the mapped native `PqKeyOf` atomically.
    #[codec(index = 1)]
    H160(sp_core::H160),
}

/// A versioned, algorithm-tagged commitment. Explicit indices make later schemes additive.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum KeyAlg {
    #[codec(index = 0)]
    P384Rolling,
    #[codec(index = 1)]
    MlDsa65,
    #[codec(index = 2)]
    SlhDsaShake128s,
    #[codec(index = 3)]
    MlDsa44,
}

#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct KeyCommitment {
    pub alg: KeyAlg,
    pub hash: sp_core::H256,
}

impl KeyAlg {
    /// Non-colliding protocol tag shared by commitments, transitions, and ZK proof journals.
    ///
    /// Rotating V1 keys reserve bytes 3 (`Sr25519`) and 4 (`Ed25519`); `MlDsa44` maps to
    /// `PQ_SCHEME_ML_DSA_44` (5) rather than its SCALE discriminant.
    pub const fn protocol_byte(self) -> u8 {
        match self {
            Self::P384Rolling => 0,
            Self::MlDsa65 => 1,
            Self::SlhDsaShake128s => 2,
            Self::MlDsa44 => crate::PQ_SCHEME_ML_DSA_44,
        }
    }

    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::P384Rolling),
            1 => Some(Self::MlDsa65),
            2 => Some(Self::SlhDsaShake128s),
            crate::PQ_SCHEME_ML_DSA_44 => Some(Self::MlDsa44),
            _ => None,
        }
    }

    pub fn pq_scheme(self) -> Option<PqScheme> {
        match self {
            Self::MlDsa65 => Some(PqScheme::MlDsa65),
            Self::SlhDsaShake128s => Some(PqScheme::SlhDsaShake128s),
            Self::MlDsa44 => Some(PqScheme::MlDsa44),
            _ => None,
        }
    }

    pub fn from_pq_scheme(scheme: PqScheme) -> Self {
        match scheme {
            PqScheme::MlDsa65 => Self::MlDsa65,
            PqScheme::SlhDsaShake128s => Self::SlhDsaShake128s,
            PqScheme::MlDsa44 => Self::MlDsa44,
        }
    }
}

/// Account policy applied before installing a new key binding.
pub trait BindGuard {
    fn ensure_can_bind(
        account: &sp_runtime::AccountId32,
    ) -> frame_support::dispatch::DispatchResult;
    /// Additional checks for authorization through an existing classical key.
    fn ensure_ec_bind(
        account: &sp_runtime::AccountId32,
    ) -> frame_support::dispatch::DispatchResult {
        Self::ensure_can_bind(account)
    }
    /// H160 authorization proves control of the existing backing account; a
    /// distinct native EVM alias is not being prepared by this operation.
    fn ensure_h160_ec_bind(
        _address: sp_core::H160,
        account: &sp_runtime::AccountId32,
    ) -> frame_support::dispatch::DispatchResult {
        Self::ensure_ec_bind(account)
    }
    /// Install the runtime's maximum supported governance recovery graph outside
    /// the measured freeze call. Runtimes without a governance guard need no setup.
    #[cfg(feature = "runtime-benchmarks")]
    fn setup_freeze_benchmark() -> frame_support::dispatch::DispatchResult {
        Ok(())
    }
    /// Guard checked before enabling the emergency EC freeze (`set_ec_frozen(true)`),
    /// ensuring governance/Sudo cannot lock itself out.
    fn ensure_can_freeze() -> frame_support::dispatch::DispatchResult {
        Ok(())
    }
    /// Return the active Sudo account, if any, for root-only Sudo PQ binding.
    fn sudo_account() -> Option<sp_runtime::AccountId32> {
        None
    }
    /// Invoked whenever an account's authorization changes via binding, emergency
    /// proof migration, or governance recovery so pre-existing approvals (such as
    /// live limit orders) cannot survive the authority change.
    fn on_authority_changed(_account: &sp_runtime::AccountId32) {}
    /// Additional runtime revocation work not covered by the pallet weights.
    fn authority_change_weight() -> frame_support::weights::Weight {
        frame_support::weights::Weight::zero()
    }
}
impl BindGuard for () {
    fn ensure_can_bind(_: &sp_runtime::AccountId32) -> frame_support::dispatch::DispatchResult {
        Ok(())
    }
}

/// Installs a `pallet-hashed-accounts` V1 rotating Sr25519/Ed25519 wallet in place
/// on an existing permanent `AccountId` during post-freeze emergency ZK migration.
pub trait RotatingAccountBinder {
    fn is_rotating_bound(account: &sp_runtime::AccountId32) -> bool;
    fn bind_rotating_in_place(
        account: &sp_runtime::AccountId32,
        descriptor: subtensor_hashed::Descriptor,
    ) -> frame_support::dispatch::DispatchResult;
}
impl RotatingAccountBinder for () {
    fn is_rotating_bound(_: &sp_runtime::AccountId32) -> bool {
        false
    }
    fn bind_rotating_in_place(
        _: &sp_runtime::AccountId32,
        descriptor: subtensor_hashed::Descriptor,
    ) -> frame_support::dispatch::DispatchResult {
        frame_support::ensure!(
            descriptor.is_supported(),
            sp_runtime::DispatchError::Other("InvalidRotatingDescriptor")
        );
        Ok(())
    }
}

/// Proof migrations are limited to accounts with an existing on-chain role.
pub trait MigrationAccountState {
    fn has_state(account: &sp_runtime::AccountId32) -> bool;
}
impl MigrationAccountState for () {
    fn has_state(_: &sp_runtime::AccountId32) -> bool {
        true
    }
}

/// Shared value type for native-account and H160 bindings.
pub type PqPublicKey<T> = BoundPqKey<<T as pallet::Config>::MaxPqPublicKeyLen>;

#[frame_support::pallet]
#[allow(clippy::expect_used, clippy::too_many_arguments)] // FRAME-generated storage and call code.
pub mod pallet {
    use super::*;
    use alloc::vec::Vec;
    use frame_support::{
        dispatch::{DispatchErrorWithPostInfo, PostDispatchInfo},
        pallet_prelude::*,
    };
    use frame_system::pallet_prelude::*;
    use pallet_evm::AddressMapping;
    use pallet_evm::GasWeightMapping;
    use sp_runtime::transaction_validity::{
        InvalidTransaction, TransactionLongevity, TransactionPriority, TransactionSource,
        TransactionValidity, ValidTransaction,
    };

    use crate::migrations::STORAGE_VERSION;

    #[pallet::pallet]
    #[pallet::storage_version(STORAGE_VERSION)]
    pub struct Pallet<T>(_);

    #[pallet::config]
    pub trait Config:
        frame_system::Config<AccountId = sp_runtime::AccountId32> + pallet_evm::Config
    {
        /// Resolve an H160 to the exact account that holds its native balance.
        type EvmAddressMapping: AddressMapping<Self::AccountId>;
        /// Custom mappings must be stable before a permanent H160 binding.
        fn h160_binding_account(address: sp_core::H160) -> Option<Self::AccountId> {
            Some(Self::EvmAddressMapping::into_account_id(address))
        }
        /// Runtime policy for permanent account bindings.
        type BindGuard: BindGuard;
        /// Installs V1 rotating Sr25519/Ed25519 descriptors in place during post-freeze migration.
        type RotatingAccountBinder: RotatingAccountBinder;
        /// Existing account state required by proof-based migrations.
        type MigrationAccountState: MigrationAccountState;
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
        /// Calls a classical (ECC) signature may still dispatch while `EcFrozen` is set.
        /// The freeze only stops value movement: weight setting, subnet hyperparameters
        /// and other non-value calls keep working with classical keys.
        type FrozenEcAllowedCalls: frame_support::traits::Contains<<Self as frame_system::Config>::RuntimeCall>;
        type WeightInfo: WeightInfo;
    }

    #[pallet::storage]
    pub type PqKeyOf<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, PqPublicKey<T>, OptionQuery>;

    /// The immutable Ethereum address binding. The seed-proof migration must
    /// call `do_bind_h160` too, keeping this storage layout and all invariants.
    #[pallet::storage]
    pub type PqKeyOfH160<T: Config> =
        StorageMap<_, Blake2_128Concat, sp_core::H160, PqPublicKey<T>, OptionQuery>;

    /// Sibling maps preserve the encoding of existing revealed ML-DSA bindings.
    #[pallet::storage]
    pub type PqCommitmentOf<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, KeyCommitment, OptionQuery>;

    #[pallet::storage]
    pub type PqCommitmentOfH160<T: Config> =
        StorageMap<_, Blake2_128Concat, sp_core::H160, KeyCommitment, OptionQuery>;

    #[pallet::storage]
    pub type PqCommitmentAccountOfH160<T: Config> =
        StorageMap<_, Blake2_128Concat, sp_core::H160, T::AccountId, OptionQuery>;

    /// Both directions are explicit: rotation and reveal never scan the H160 keyspace.
    #[pallet::storage]
    pub type PqCommitmentH160OfAccount<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, sp_core::H160, OptionQuery>;

    /// Present while indexing pre-v1 H160 commitments. The stored address is
    /// the last processed key, or None before the first page.
    #[pallet::storage]
    pub type CommitmentIndexRepair<T> = StorageValue<_, Option<sp_core::H160>, OptionQuery>;

    /// Reverse lookup for bound H160 backing accounts whose addresses cannot be derived.
    #[pallet::storage]
    pub type BindingH160OfAccount<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, sp_core::H160, OptionQuery>;

    /// Backfill progress for historical revealed and rotating H160 bindings.
    #[pallet::storage]
    pub type BindingIndexProgress<T> = StorageValue<_, H160IndexProgress, OptionQuery>;

    /// Freezes all sr25519, ed25519 and ECDSA account authentication.
    #[pallet::storage]
    pub type EcFrozen<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// Number of successful fee-free unsigned migrations in this block.
    #[pallet::storage]
    pub type MigrationsThisBlock<T: Config> = StorageValue<_, u32, ValueQuery>;

    /// Block number paired with the migration count.
    #[pallet::storage]
    pub type MigrationsBlockNumber<T: Config> = StorageValue<_, BlockNumberFor<T>, ValueQuery>;

    /// Accounts migrated in place to `HashedAccounts` V1 rotating wallets via ZK seed proof.
    #[pallet::storage]
    pub type MigratedAccounts<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, (), OptionQuery>;

    /// Ethereum H160 addresses migrated in place to `HashedAccounts` V1 rotating wallets.
    #[pallet::storage]
    pub type MigratedH160<T: Config> =
        StorageMap<_, Blake2_128Concat, sp_core::H160, T::AccountId, OptionQuery>;

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_runtime_upgrade() -> Weight {
            crate::migrations::install::<T>()
        }

        fn on_initialize(_: BlockNumberFor<T>) -> Weight {
            MigrationsThisBlock::<T>::kill();
            T::DbWeight::get()
                .writes(1)
                .saturating_add(crate::migrations::repair_next_page::<T>())
        }

        #[cfg(feature = "try-runtime")]
        fn try_state(_: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
            crate::migrations::check_indices::<T>()
        }
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// An immutable PQ key was bound to a native account.
        PqKeyBound {
            /// The account whose authorization policy changed.
            account: T::AccountId,
            /// The installed key algorithm.
            scheme: PqScheme,
        },
        /// An Ethereum address and its mapped native account received a PQ binding.
        PqH160Bound {
            /// The bound Ethereum address.
            address: sp_core::H160,
            /// The mapped native account.
            account: T::AccountId,
            /// The installed key algorithm.
            scheme: PqScheme,
        },
        /// The classical-authorization freeze setting changed.
        EcFreezeChanged {
            /// Whether classical account authentication is now frozen.
            frozen: bool,
        },
        /// An algorithm-tagged commitment was bound to a native account.
        PqCommitmentBound {
            /// The account whose authorization policy changed.
            account: T::AccountId,
            /// The installed key commitment.
            commitment: KeyCommitment,
        },
        /// An Ethereum address and its mapped native account received a commitment binding.
        PqH160CommitmentBound {
            /// The bound Ethereum address.
            address: sp_core::H160,
            /// The mapped native account.
            account: T::AccountId,
            /// The installed key commitment.
            commitment: KeyCommitment,
        },
        /// A committed PQ public key was revealed and installed on a native account.
        PqKeyRevealed {
            /// The account whose committed key was revealed.
            account: T::AccountId,
            /// The revealed key algorithm.
            scheme: PqScheme,
        },
        /// A committed PQ public key was revealed and mirrored for an Ethereum address.
        PqH160KeyRevealed {
            /// The bound Ethereum address.
            address: sp_core::H160,
            /// The mapped native account.
            account: T::AccountId,
            /// The revealed key algorithm.
            scheme: PqScheme,
        },
        /// Root governance bound or replaced a native account's PQ key without an owner proof.
        PqKeyRecovered {
            /// The account whose authorization policy changed.
            account: T::AccountId,
            /// The installed key algorithm.
            scheme: PqScheme,
        },
        /// Root governance bound or replaced an Ethereum H160's PQ key without an owner proof.
        PqH160Recovered {
            /// The bound Ethereum address.
            address: sp_core::H160,
            /// The mapped native account.
            account: T::AccountId,
            /// The installed key algorithm.
            scheme: PqScheme,
        },
        /// An existing account migrated in place to a V1 rotating Sr25519/Ed25519 wallet.
        AccountMigrated {
            /// The permanent account ID whose authorization was migrated in place.
            account: T::AccountId,
            /// The V1 rotating signing scheme (`Sr25519` or `Ed25519`).
            scheme: subtensor_hashed::Scheme,
            /// Initial generation-0 key commitment installed in `HashedAccounts`.
            initial_commitment: [u8; 32],
        },
        /// An existing Ethereum H160 and its mapped account migrated in place to a V1 rotating wallet.
        H160Migrated {
            /// The migrated Ethereum address.
            address: sp_core::H160,
            /// The mapped native account.
            account: T::AccountId,
            /// The V1 rotating signing scheme (`Sr25519` or `Ed25519`).
            scheme: subtensor_hashed::Scheme,
            /// Initial generation-0 key commitment installed in `HashedAccounts`.
            initial_commitment: [u8; 32],
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// The account already has an immutable key or commitment binding.
        AlreadyBound,
        /// The per-block unsigned migration capacity is exhausted.
        MigrationLimitReached,
        /// The ownership proof does not match the expected statement or receipt format.
        InvalidMigrationProof,
        /// The public key length or encoding is invalid for the selected scheme.
        InvalidPublicKey,
        /// The PQ signature does not authorize the requested operation.
        InvalidPqSignature,
        /// Classical-key authorization is disabled for this operation.
        EcFrozen,
        /// The Ethereum signature is malformed or does not recover to the target address.
        InvalidEthereumSignature,
        /// The Ethereum address has no compatible native account mapping.
        IncompatibleEvmMapping,
        /// No immutable PQ binding exists for the Ethereum address.
        UnboundH160,
        /// The requested key algorithm is not supported.
        UnsupportedKeyAlgorithm,
        /// The key commitment is malformed or uses the wrong algorithm.
        InvalidKeyCommitment,
        /// The supplied public key does not match the stored commitment.
        CommitmentMismatch,
        /// A rolling key cannot reuse its current commitment.
        RepeatedRollingCommitment,
        /// A rolling signature must be validated before its state transition.
        RollingSignatureNotPrepared,
        /// A commitment can be revealed only while it remains unbound.
        RevealAlreadyBound,
        /// The account does not meet the runtime's binding policy.
        BindingNotAllowed,
        /// A proof migration requires existing on-chain account state.
        AccountStateRequired,
        /// The active Sudo key must be protected by a non-ECC PQ key before enabling EC freeze.
        SudoNotPqProtected,
        /// Emergency ZK seed-proof migration is inactive until Sudo enables `EcFrozen`.
        MigrationNotActive,
        /// The supplied V1 rotating descriptor is malformed or uses a zero initial commitment.
        InvalidRotatingDescriptor,
        /// No active Sudo key is configured on chain.
        SudoKeyUnset,
        /// The H160 reverse index is still being rebuilt. Retry native recovery after completion.
        BindingIndexRepairPending,
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Self-authorizing mini-secret / SURI ownership proof; active only during `EcFrozen`.
        /// Migrates the existing permanent `AccountId` in place to a `HashedAccounts` V1 rotating
        /// Sr25519 or Ed25519 wallet. Pays no fee; `MaxMigrationsPerBlock` limits spam.
        #[pallet::call_index(0)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_with_proof()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        #[frame_support::transactional]
        pub fn migrate_with_proof(
            origin: OriginFor<T>,
            address: T::AccountId,
            descriptor: subtensor_hashed::Descriptor,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            ensure!(EcFrozen::<T>::get(), Error::<T>::MigrationNotActive);
            ensure!(
                descriptor.is_supported(),
                Error::<T>::InvalidRotatingDescriptor
            );
            let rebinding_p384 = Self::can_rebind_frozen_p384(&address);
            ensure!(
                (!Self::is_bound(&address) || rebinding_p384) && !Self::is_migrated(&address),
                Error::<T>::AlreadyBound
            );
            Self::ensure_migration_capacity()?;
            Self::ensure_account_state(&address)?;
            T::BindGuard::ensure_can_bind(&address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_rotating_proof(address.as_ref(), &descriptor, genesis.as_ref(), &proof),
                Error::<T>::InvalidMigrationProof
            );
            Self::do_migrate_to_rotating(address, descriptor, rebinding_p384)?;
            Self::note_migration();
            Ok(())
        }

        /// Pre-freeze opt-in PQ key binding for custody and derived keys; unavailable after a freeze.
        #[pallet::call_index(1)]
        #[pallet::weight(match scheme {
            PqScheme::MlDsa65 => <T as Config>::WeightInfo::bind_with_ec_signature(),
            PqScheme::SlhDsaShake128s => <T as Config>::WeightInfo::bind_with_slh_ec_signature(),
            PqScheme::MlDsa44 => <T as Config>::WeightInfo::bind_with_ml_dsa_44_ec_signature(),
        }.saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn bind_with_ec_signature(
            origin: OriginFor<T>,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            pq_signature: BoundedVec<u8, ConstU32<SLH_DSA_SHAKE_128S_SIGNATURE_LEN>>,
        ) -> DispatchResult {
            let account = ensure_signed(origin)?;
            ensure!(
                !subtensor_runtime_common::is_in_evm(),
                Error::<T>::BindingNotAllowed
            );
            T::BindGuard::ensure_ec_bind(&account)?;
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            if let Some(existing) = PqKeyOf::<T>::get(&account) {
                ensure!(
                    existing.scheme == scheme
                        && existing.public.as_slice() == pq_public.as_slice()
                        && !PqCommitmentOf::<T>::contains_key(&account),
                    Error::<T>::AlreadyBound
                );
                return Self::bind(account, scheme, pq_public);
            }
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            // Preserve the legacy fixed-array SCALE encoding: coercing the domain to a
            // dynamic slice would add a compact length prefix and invalidate existing bindings.
            let payload = match scheme {
                PqScheme::MlDsa65 => (genesis, &account, b"bittensor/pq-bind").encode(),
                PqScheme::SlhDsaShake128s => (genesis, &account, SLH_BINDING_DOMAIN).encode(),
                PqScheme::MlDsa44 => (genesis, &account, ML_DSA_44_BINDING_DOMAIN).encode(),
            };
            ensure!(
                verify_pq_signature(scheme, &pq_public, &pq_signature, &payload),
                Error::<T>::InvalidPqSignature
            );
            Self::bind(account, scheme, pq_public)
        }

        /// Self-authorizing Ledger seed proof; active only during `EcFrozen`.
        /// Migrates the existing permanent `AccountId` in place to a `HashedAccounts` V1 rotating
        /// Sr25519 or Ed25519 wallet.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_with_seed_proof()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        #[frame_support::transactional]
        pub fn migrate_with_seed_proof(
            origin: OriginFor<T>,
            address: T::AccountId,
            statement: SeedStatement,
            descriptor: subtensor_hashed::Descriptor,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            ensure!(EcFrozen::<T>::get(), Error::<T>::MigrationNotActive);
            ensure!(
                descriptor.is_supported(),
                Error::<T>::InvalidRotatingDescriptor
            );
            let rebinding_p384 = Self::can_rebind_frozen_p384(&address);
            ensure!(
                (!Self::is_bound(&address) || rebinding_p384) && !Self::is_migrated(&address),
                Error::<T>::AlreadyBound
            );
            Self::ensure_migration_capacity()?;
            Self::ensure_account_state(&address)?;
            T::BindGuard::ensure_can_bind(&address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_seed_rotating_proof(
                    address.as_ref(),
                    statement,
                    &descriptor,
                    genesis.as_ref(),
                    &proof
                ),
                Error::<T>::InvalidMigrationProof
            );
            Self::do_migrate_to_rotating(address, descriptor, rebinding_p384)?;
            Self::note_migration();
            Ok(())
        }

        /// Self-authorizing EVM seed proof; active only during `EcFrozen`.
        /// Migrates the existing Ethereum H160 and its mapped account in place to a
        /// `HashedAccounts` V1 rotating Sr25519 or Ed25519 wallet.
        #[pallet::call_index(4)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_h160_with_proof()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        #[frame_support::transactional]
        pub fn migrate_h160_with_proof(
            origin: OriginFor<T>,
            address: sp_core::H160,
            descriptor: subtensor_hashed::Descriptor,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            ensure!(EcFrozen::<T>::get(), Error::<T>::MigrationNotActive);
            ensure!(
                descriptor.is_supported(),
                Error::<T>::InvalidRotatingDescriptor
            );
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            Self::ensure_can_migrate_h160_to_rotating(address, &account)?;
            Self::ensure_migration_capacity()?;
            Self::ensure_account_state(&account)?;
            T::BindGuard::ensure_can_bind(&account)?;
            Self::ensure_h160_eoa_or_delegation(address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_evm_rotating_proof(address, &descriptor, genesis.as_ref(), &proof),
                Error::<T>::InvalidMigrationProof
            );
            Self::do_migrate_h160_to_rotating(address, account, descriptor)?;
            Self::note_migration();
            Ok(())
        }

        /// Commit to any supported target through the mini-secret proof. Legacy calls are retained.
        #[pallet::call_index(7)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_with_commitment()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn migrate_with_commitment(
            origin: OriginFor<T>,
            address: T::AccountId,
            commitment: KeyCommitment,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_commitment_supported(commitment)?;
            ensure!(
                !(EcFrozen::<T>::get() && commitment.alg == KeyAlg::P384Rolling),
                Error::<T>::EcFrozen
            );
            let rebinding_p384 = Self::can_rebind_frozen_p384(&address);
            ensure!(
                (!Self::is_bound(&address) || rebinding_p384) && !Self::is_migrated(&address),
                Error::<T>::AlreadyBound
            );
            Self::ensure_migration_capacity()?;
            Self::ensure_account_state(&address)?;
            T::BindGuard::ensure_can_bind(&address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_commitment_proof(
                    address.as_ref(),
                    commitment,
                    genesis.as_ref(),
                    &proof
                ),
                Error::<T>::InvalidMigrationProof
            );
            if rebinding_p384 {
                Self::rebind_frozen_p384_to_commitment(address, commitment)?;
            } else {
                Self::bind_commitment(address, commitment)?;
            }
            Self::note_migration();
            Ok(())
        }

        /// Bind to an algorithm-tagged commitment before the EC freeze. The
        /// signed origin authorizes this account; no separate key-possession proof is required.
        #[pallet::call_index(8)]
        #[pallet::weight(<T as Config>::WeightInfo::bind_with_commitment()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn bind_with_commitment(
            origin: OriginFor<T>,
            commitment: KeyCommitment,
        ) -> DispatchResult {
            let account = ensure_signed(origin)?;
            ensure!(
                !subtensor_runtime_common::is_in_evm(),
                Error::<T>::BindingNotAllowed
            );
            T::BindGuard::ensure_ec_bind(&account)?;
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            Self::bind_commitment(account, commitment)
        }

        #[pallet::call_index(9)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_with_seed_commitment()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn migrate_with_seed_commitment(
            origin: OriginFor<T>,
            address: T::AccountId,
            statement: SeedStatement,
            commitment: KeyCommitment,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_commitment_supported(commitment)?;
            ensure!(
                !(EcFrozen::<T>::get() && commitment.alg == KeyAlg::P384Rolling),
                Error::<T>::EcFrozen
            );
            let rebinding_p384 = Self::can_rebind_frozen_p384(&address);
            ensure!(
                (!Self::is_bound(&address) || rebinding_p384) && !Self::is_migrated(&address),
                Error::<T>::AlreadyBound
            );
            Self::ensure_migration_capacity()?;
            Self::ensure_account_state(&address)?;
            T::BindGuard::ensure_can_bind(&address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_seed_commitment_proof(
                    address.as_ref(),
                    statement,
                    commitment,
                    genesis.as_ref(),
                    &proof
                ),
                Error::<T>::InvalidMigrationProof
            );
            if rebinding_p384 {
                Self::rebind_frozen_p384_to_commitment(address, commitment)?;
            } else {
                Self::bind_commitment(address, commitment)?;
            }
            Self::note_migration();
            Ok(())
        }

        #[pallet::call_index(10)]
        #[pallet::weight(<T as Config>::WeightInfo::migrate_h160_with_commitment()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        #[frame_support::transactional]
        pub fn migrate_h160_with_commitment(
            origin: OriginFor<T>,
            address: sp_core::H160,
            commitment: KeyCommitment,
            proof: BoundedVec<u8, T::MaxMigrationProofLen>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_commitment_supported(commitment)?;
            ensure!(
                !(EcFrozen::<T>::get() && commitment.alg == KeyAlg::P384Rolling),
                Error::<T>::EcFrozen
            );
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            let repair = Self::migration_repair_key(address, &account, commitment)?;
            Self::ensure_migration_capacity()?;
            if repair.is_none() {
                Self::ensure_account_state(&account)?;
            }
            T::BindGuard::ensure_can_bind(&account)?;
            Self::ensure_h160_eoa_or_delegation(address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            ensure!(
                Self::valid_evm_commitment_proof(address, commitment, genesis.as_ref(), &proof),
                Error::<T>::InvalidMigrationProof
            );
            if let Some(key) = repair {
                // A verified commitment receipt authenticates the already revealed key.
                // Preserve an existing commitment's account reference when completing the mirror.
                let had_native = Self::is_bound(&account);
                Self::clear_eip7702_delegation_if_present(address)?;
                PqCommitmentOf::<T>::remove(&account);
                PqCommitmentOfH160::<T>::remove(address);
                PqCommitmentAccountOfH160::<T>::remove(address);
                PqCommitmentH160OfAccount::<T>::remove(&account);
                if !had_native || frame_system::Account::<T>::get(&account).sufficients == 0 {
                    frame_system::Pallet::<T>::inc_sufficients(&account);
                }
                PqKeyOf::<T>::insert(&account, &key);
                PqKeyOfH160::<T>::insert(address, &key);
                Self::index_binding_address(&account, address);
                T::BindGuard::on_authority_changed(&account);
                Self::deposit_event(Event::PqH160Bound {
                    address,
                    account,
                    scheme: key.scheme,
                });
            } else {
                Self::do_bind_h160_commitment(address, commitment)?;
            }
            Self::note_migration();
            Ok(())
        }

        #[pallet::call_index(11)]
        #[pallet::weight(<T as Config>::WeightInfo::bind_h160_with_commitment()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn bind_h160_with_commitment(
            origin: OriginFor<T>,
            address: sp_core::H160,
            commitment: KeyCommitment,
            eth_signature: [u8; 65],
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_migration_capacity()?;
            Self::ensure_h160_account_state(&address)?;
            Self::verify_h160_commitment(address, commitment, &eth_signature)?;
            Self::do_bind_h160_commitment(address, commitment)?;
            Self::note_migration();
            Ok(())
        }

        #[pallet::call_index(2)]
        #[pallet::weight(<T as Config>::WeightInfo::set_ec_frozen())]
        /// Enable or disable classical-key account authentication and EC-signed binding.
        /// Existing proof-based migrations remain available in either state.
        pub fn set_ec_frozen(origin: OriginFor<T>, frozen: bool) -> DispatchResult {
            T::FreezeOrigin::ensure_origin(origin)?;
            if frozen {
                T::BindGuard::ensure_can_freeze()?;
            }
            EcFrozen::<T>::put(frozen);
            Self::deposit_event(Event::EcFreezeChanged { frozen });
            Ok(())
        }
        /// Authorize an H160 using its Ethereum ECDSA key and the new ML-DSA key.
        /// Both signatures are checked in unsigned validation and again in dispatch.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::bind_h160_with_ec_signature()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn bind_h160_with_ec_signature(
            origin: OriginFor<T>,
            address: sp_core::H160,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            eth_signature: [u8; 65],
            pq_signature: BoundedVec<u8, ConstU32<ML_DSA_65_SIGNATURE_LEN>>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::ensure_migration_capacity()?;
            Self::ensure_h160_account_state(&address)?;
            Self::verify_h160_binding(address, scheme, &pq_public, &eth_signature, &pq_signature)?;
            Self::do_bind_h160(address, scheme, pq_public)?;
            Self::note_migration();
            Ok(())
        }

        /// Execute as the bound H160. The outer PQ signature, nonce and ordinary
        /// transaction fees are checked by Executive; EVM gas is charged by the runner.
        #[pallet::call_index(6)]
        #[pallet::weight({
            <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(*gas_limit, true)
                .saturating_add(T::DbWeight::get().reads(2))
        })]
        pub fn evm_call(
            origin: OriginFor<T>,
            source: sp_core::H160,
            target: sp_core::H160,
            input: Vec<u8>,
            value: sp_core::U256,
            gas_limit: u64,
            max_fee_per_gas: sp_core::U256,
            max_priority_fee_per_gas: Option<sp_core::U256>,
            access_list: Vec<(sp_core::H160, Vec<sp_core::H256>)>,
        ) -> DispatchResultWithPostInfo {
            use pallet_evm::Runner;
            use sp_runtime::traits::UniqueSaturatedInto;

            Self::ensure_bound_h160_origin(origin, source)?;
            let info = match <T as pallet_evm::Config>::Runner::call(
                source,
                target,
                input,
                value,
                gas_limit,
                Some(max_fee_per_gas),
                max_priority_fee_per_gas,
                None,
                access_list,
                Vec::new(),
                true,
                true,
                None,
                None,
                <T as pallet_evm::Config>::config(),
            ) {
                Ok(info) => info,
                Err(error) => {
                    return Err(DispatchErrorWithPostInfo {
                        post_info: PostDispatchInfo {
                            actual_weight: Some(error.weight),
                            pays_fee: Pays::Yes,
                        },
                        error: error.error.into(),
                    });
                }
            };
            let mut actual_weight = <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                info.used_gas.effective.unique_saturated_into(),
                true,
            );
            if let Some(proof_size_usage) =
                info.weight_info.and_then(|weight| weight.proof_size_usage)
            {
                *actual_weight.proof_size_mut() = proof_size_usage;
            }
            if matches!(info.exit_reason, fp_evm::ExitReason::Succeed(_)) {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(pallet_evm::Event::Executed {
                        address: target,
                    }),
                );
            } else {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(
                        pallet_evm::Event::ExecutedFailed { address: target },
                    ),
                );
            }
            Ok(PostDispatchInfo {
                actual_weight: Some(actual_weight.saturating_add(T::DbWeight::get().reads(2))),
                pays_fee: Pays::No,
            })
        }

        /// Deploy a contract via CREATE as the bound H160. The outer PQ signature, nonce
        /// and ordinary transaction fees are checked by Executive; EVM gas is charged by the runner.
        #[pallet::call_index(12)]
        #[pallet::weight({
            <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(*gas_limit, true)
                .saturating_add(<T as Config>::WeightInfo::evm_create())
        })]
        pub fn evm_create(
            origin: OriginFor<T>,
            source: sp_core::H160,
            init: Vec<u8>,
            value: sp_core::U256,
            gas_limit: u64,
            max_fee_per_gas: sp_core::U256,
            max_priority_fee_per_gas: Option<sp_core::U256>,
            access_list: Vec<(sp_core::H160, Vec<sp_core::H256>)>,
        ) -> DispatchResultWithPostInfo {
            use pallet_evm::Runner;
            use sp_runtime::traits::UniqueSaturatedInto;

            Self::ensure_bound_h160_origin(origin, source)?;
            let overhead = <T as Config>::WeightInfo::evm_create();
            let whitelist = pallet_evm::WhitelistedCreators::<T>::get();
            let whitelist_disabled = pallet_evm::DisableWhitelistCheck::<T>::get();
            let info = match <T as pallet_evm::Config>::Runner::create(
                source,
                init,
                value,
                gas_limit,
                Some(max_fee_per_gas),
                max_priority_fee_per_gas,
                None,
                access_list,
                whitelist,
                whitelist_disabled,
                Vec::new(),
                true,
                true,
                None,
                None,
                <T as pallet_evm::Config>::config(),
            ) {
                Ok(info) => info,
                Err(error) => {
                    return Err(DispatchErrorWithPostInfo {
                        post_info: PostDispatchInfo {
                            actual_weight: Some(error.weight.saturating_add(overhead)),
                            pays_fee: Pays::Yes,
                        },
                        error: error.error.into(),
                    });
                }
            };
            let mut actual_weight = <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                info.used_gas.effective.unique_saturated_into(),
                true,
            );
            if let Some(proof_size_usage) =
                info.weight_info.and_then(|weight| weight.proof_size_usage)
            {
                *actual_weight.proof_size_mut() = proof_size_usage;
            }
            if matches!(info.exit_reason, fp_evm::ExitReason::Succeed(_)) {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(pallet_evm::Event::Created {
                        address: info.value,
                    }),
                );
            } else {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(
                        pallet_evm::Event::CreatedFailed {
                            address: info.value,
                        },
                    ),
                );
            }
            Ok(PostDispatchInfo {
                actual_weight: Some(actual_weight.saturating_add(overhead)),
                pays_fee: Pays::No,
            })
        }

        /// Deploy a contract via CREATE2 as the bound H160. The outer PQ signature, nonce
        /// and ordinary transaction fees are checked by Executive; EVM gas is charged by the runner.
        #[pallet::call_index(13)]
        #[pallet::weight({
            <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(*gas_limit, true)
                .saturating_add(<T as Config>::WeightInfo::evm_create2())
        })]
        pub fn evm_create2(
            origin: OriginFor<T>,
            source: sp_core::H160,
            init: Vec<u8>,
            salt: sp_core::H256,
            value: sp_core::U256,
            gas_limit: u64,
            max_fee_per_gas: sp_core::U256,
            max_priority_fee_per_gas: Option<sp_core::U256>,
            access_list: Vec<(sp_core::H160, Vec<sp_core::H256>)>,
        ) -> DispatchResultWithPostInfo {
            use pallet_evm::Runner;
            use sp_runtime::traits::UniqueSaturatedInto;

            Self::ensure_bound_h160_origin(origin, source)?;
            let overhead = <T as Config>::WeightInfo::evm_create2();
            let whitelist = pallet_evm::WhitelistedCreators::<T>::get();
            let whitelist_disabled = pallet_evm::DisableWhitelistCheck::<T>::get();
            let info = match <T as pallet_evm::Config>::Runner::create2(
                source,
                init,
                salt,
                value,
                gas_limit,
                Some(max_fee_per_gas),
                max_priority_fee_per_gas,
                None,
                access_list,
                whitelist,
                whitelist_disabled,
                Vec::new(),
                true,
                true,
                None,
                None,
                <T as pallet_evm::Config>::config(),
            ) {
                Ok(info) => info,
                Err(error) => {
                    return Err(DispatchErrorWithPostInfo {
                        post_info: PostDispatchInfo {
                            actual_weight: Some(error.weight.saturating_add(overhead)),
                            pays_fee: Pays::Yes,
                        },
                        error: error.error.into(),
                    });
                }
            };
            let mut actual_weight = <T as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                info.used_gas.effective.unique_saturated_into(),
                true,
            );
            if let Some(proof_size_usage) =
                info.weight_info.and_then(|weight| weight.proof_size_usage)
            {
                *actual_weight.proof_size_mut() = proof_size_usage;
            }
            if matches!(info.exit_reason, fp_evm::ExitReason::Succeed(_)) {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(pallet_evm::Event::Created {
                        address: info.value,
                    }),
                );
            } else {
                frame_system::Pallet::<T>::deposit_event(
                    <T as frame_system::Config>::RuntimeEvent::from(
                        pallet_evm::Event::CreatedFailed {
                            address: info.value,
                        },
                    ),
                );
            }
            Ok(PostDispatchInfo {
                actual_weight: Some(actual_weight.saturating_add(overhead)),
                pays_fee: Pays::No,
            })
        }

        /// Root-only emergency recovery that binds or replaces a PQ key without an owner proof.
        ///
        /// Supports accounts that lost their seed after an EC freeze, Safes / EVM smart contracts
        /// (preserving non-EIP-7702 contract bytecode while clearing any EIP-7702 delegation), and
        /// `EvmAliases` / `HashedAccounts` accounts. Available regardless of `EcFrozen`.
        #[pallet::call_index(14)]
        #[pallet::weight(<T as Config>::WeightInfo::governance_recover()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        #[frame_support::transactional]
        pub fn governance_recover(
            origin: OriginFor<T>,
            target: RecoveryTarget,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::ensure_supported_proof_scheme(scheme)?;
            ensure!(
                valid_public_key(scheme, &pq_public),
                Error::<T>::InvalidPublicKey
            );
            let bound = BoundPqKey {
                scheme,
                public: pq_public,
            };
            match target {
                RecoveryTarget::Native(account) => {
                    ensure!(
                        account != sp_runtime::AccountId32::new([0u8; 32]),
                        Error::<T>::BindingNotAllowed
                    );
                    ensure!(
                        !crate::migrations::binding_repair_pending::<T>()
                            && !CommitmentIndexRepair::<T>::exists(),
                        Error::<T>::BindingIndexRepairPending
                    );
                    let had_native_binding = Self::is_bound(&account);
                    PqCommitmentOf::<T>::remove(&account);
                    MigratedAccounts::<T>::remove(&account);
                    let mut synced_h160 = None;
                    let commitment_address = PqCommitmentH160OfAccount::<T>::take(&account);
                    let binding_h160 = BindingH160OfAccount::<T>::get(&account);
                    if let Some(prev_h160) = binding_h160
                        && MigratedH160::<T>::get(prev_h160).as_ref() == Some(&account)
                    {
                        MigratedH160::<T>::remove(prev_h160);
                    }
                    if let Some(committed_h160) = binding_h160.or(commitment_address)
                        && !committed_h160.is_zero()
                        && !Self::is_evm_precompile(committed_h160)
                        && T::EvmAddressMapping::into_account_id(committed_h160) == account
                    {
                        PqCommitmentOfH160::<T>::remove(committed_h160);
                        PqCommitmentAccountOfH160::<T>::remove(committed_h160);
                        MigratedH160::<T>::remove(committed_h160);
                        PqKeyOfH160::<T>::insert(committed_h160, &bound);
                        Self::index_binding_address(&account, committed_h160);
                        synced_h160 = Some(committed_h160);
                    }
                    let truncated =
                        sp_core::H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&account)[..20]);
                    let truncated_was_migrated =
                        MigratedH160::<T>::get(truncated).as_ref() == Some(&account);
                    if truncated_was_migrated {
                        MigratedH160::<T>::remove(truncated);
                    }
                    let mut synced_alias = None;
                    if !truncated.is_zero()
                        && !Self::is_evm_precompile(truncated)
                        && synced_h160 != Some(truncated)
                        && T::EvmAddressMapping::into_account_id(truncated) == account
                        && (PqKeyOfH160::<T>::contains_key(truncated)
                            || PqCommitmentOfH160::<T>::contains_key(truncated)
                            || truncated_was_migrated)
                    {
                        PqCommitmentOfH160::<T>::remove(truncated);
                        PqCommitmentAccountOfH160::<T>::remove(truncated);
                        PqKeyOfH160::<T>::insert(truncated, &bound);
                        synced_alias = Some(truncated);
                    }
                    if !had_native_binding
                        || frame_system::Account::<T>::get(&account).sufficients == 0
                    {
                        frame_system::Pallet::<T>::inc_sufficients(&account);
                    }
                    PqKeyOf::<T>::insert(&account, bound);
                    T::BindGuard::on_authority_changed(&account);
                    Self::deposit_event(Event::PqKeyRecovered {
                        account: account.clone(),
                        scheme,
                    });
                    if let Some(address) = synced_h160 {
                        Self::deposit_event(Event::PqH160Recovered {
                            address,
                            account: account.clone(),
                            scheme,
                        });
                    }
                    if let Some(address) = synced_alias {
                        Self::deposit_event(Event::PqH160Recovered {
                            address,
                            account,
                            scheme,
                        });
                    }
                    Ok(())
                }
                RecoveryTarget::H160(address) => {
                    ensure!(
                        !address.is_zero() && !Self::is_evm_precompile(address),
                        Error::<T>::IncompatibleEvmMapping
                    );
                    let account = T::EvmAddressMapping::into_account_id(address);
                    ensure!(
                        account != sp_runtime::AccountId32::new([0u8; 32]),
                        Error::<T>::IncompatibleEvmMapping
                    );
                    let code = pallet_evm::AccountCodes::<T>::get(address);
                    if Self::is_eip7702_delegation(&code) {
                        pallet_evm::AccountCodes::<T>::remove(address);
                        pallet_evm::AccountCodesMetadata::<T>::remove(address);
                    }
                    let had_native_binding = Self::is_bound(&account);
                    PqCommitmentOf::<T>::remove(&account);
                    PqCommitmentOfH160::<T>::remove(address);
                    MigratedAccounts::<T>::remove(&account);
                    MigratedH160::<T>::remove(address);
                    if let Some(prev_h160) = BindingH160OfAccount::<T>::get(&account)
                        && prev_h160 != address
                        && MigratedH160::<T>::get(prev_h160).as_ref() == Some(&account)
                    {
                        MigratedH160::<T>::remove(prev_h160);
                    }
                    let truncated =
                        sp_core::H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&account)[..20]);
                    if truncated != address
                        && MigratedH160::<T>::get(truncated).as_ref() == Some(&account)
                    {
                        MigratedH160::<T>::remove(truncated);
                    }
                    if let Some(prev_account) = PqCommitmentAccountOfH160::<T>::take(address)
                        && PqCommitmentH160OfAccount::<T>::get(&prev_account) == Some(address)
                    {
                        PqCommitmentH160OfAccount::<T>::remove(&prev_account);
                    }
                    if let Some(prev_h160) = PqCommitmentH160OfAccount::<T>::take(&account)
                        && prev_h160 != address
                    {
                        PqCommitmentOfH160::<T>::remove(prev_h160);
                        if PqCommitmentAccountOfH160::<T>::get(prev_h160).as_ref() == Some(&account)
                        {
                            PqCommitmentAccountOfH160::<T>::remove(prev_h160);
                        }
                    }
                    if !had_native_binding
                        || frame_system::Account::<T>::get(&account).sufficients == 0
                    {
                        frame_system::Pallet::<T>::inc_sufficients(&account);
                    }
                    PqKeyOf::<T>::insert(&account, &bound);
                    Self::index_binding_address(&account, address);
                    PqKeyOfH160::<T>::insert(address, bound);
                    T::BindGuard::on_authority_changed(&account);
                    Self::deposit_event(Event::PqKeyRecovered {
                        account: account.clone(),
                        scheme,
                    });
                    Self::deposit_event(Event::PqH160Recovered {
                        address,
                        account,
                        scheme,
                    });
                    Ok(())
                }
            }
        }

        /// Root-only binding of a PQ key (`MlDsa44`, `MlDsa65`, or `SlhDsaShake128s`) to the
        /// active `Sudo::Key` account, requiring a PQ possession signature.
        #[pallet::call_index(15)]
        #[pallet::weight(<T as Config>::WeightInfo::bind_sudo_pq_key()
            .saturating_add(T::BindGuard::authority_change_weight()))]
        pub fn bind_sudo_pq_key(
            origin: OriginFor<T>,
            scheme: PqScheme,
            pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
            pq_signature: BoundedVec<u8, ConstU32<SLH_DSA_SHAKE_128S_SIGNATURE_LEN>>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            let account = T::BindGuard::sudo_account().ok_or(Error::<T>::SudoKeyUnset)?;
            ensure!(
                valid_public_key(scheme, &pq_public),
                Error::<T>::InvalidPublicKey
            );
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            let payload = match scheme {
                PqScheme::MlDsa65 => (genesis, &account, b"bittensor/pq-bind").encode(),
                PqScheme::SlhDsaShake128s => (genesis, &account, SLH_BINDING_DOMAIN).encode(),
                PqScheme::MlDsa44 => (genesis, &account, ML_DSA_44_BINDING_DOMAIN).encode(),
            };
            ensure!(
                verify_pq_signature(scheme, &pq_public, &pq_signature, &payload),
                Error::<T>::InvalidPqSignature
            );
            Self::bind(account, scheme, pq_public)
        }
    }

    impl<T: Config> Pallet<T> {
        fn ensure_supported_proof_scheme(scheme: PqScheme) -> DispatchResult {
            ensure!(
                matches!(scheme, PqScheme::MlDsa65 | PqScheme::SlhDsaShake128s),
                Error::<T>::UnsupportedKeyAlgorithm
            );
            Ok(())
        }

        pub fn is_non_ecc_pq_bound(account: &T::AccountId) -> bool {
            PqKeyOf::<T>::contains_key(account)
                || PqCommitmentOf::<T>::get(account).is_some_and(|commitment| {
                    commitment.alg == KeyAlg::MlDsa65 && !commitment.hash.is_zero()
                })
        }

        pub fn has_bound_pq_scheme(account: &T::AccountId, scheme: PqScheme) -> bool {
            PqKeyOf::<T>::get(account).is_some_and(|bound| bound.scheme == scheme)
        }

        pub fn has_committed_alg(account: &T::AccountId, alg: KeyAlg) -> bool {
            PqCommitmentOf::<T>::get(account)
                .is_some_and(|commitment| commitment.alg == alg && !commitment.hash.is_zero())
        }

        pub fn is_migrated(account: &T::AccountId) -> bool {
            MigratedAccounts::<T>::contains_key(account) && !Self::is_bound(account)
        }

        pub fn is_h160_migrated(address: &sp_core::H160) -> bool {
            MigratedH160::<T>::contains_key(address)
                && !PqKeyOfH160::<T>::contains_key(address)
                && !PqCommitmentOfH160::<T>::contains_key(address)
        }

        fn ensure_can_migrate_h160_to_rotating(
            address: sp_core::H160,
            account: &T::AccountId,
        ) -> DispatchResult {
            ensure!(
                !MigratedH160::<T>::contains_key(address)
                    && !MigratedAccounts::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            if Self::can_rebind_frozen_h160_p384(address, account) {
                return Ok(());
            }
            ensure!(
                !PqKeyOfH160::<T>::contains_key(address)
                    && !PqKeyOf::<T>::contains_key(account)
                    && !PqCommitmentOfH160::<T>::contains_key(address)
                    && !PqCommitmentOf::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            Ok(())
        }

        fn do_migrate_to_rotating(
            account: T::AccountId,
            descriptor: subtensor_hashed::Descriptor,
            rebinding_p384: bool,
        ) -> DispatchResult {
            ensure!(
                descriptor.is_supported(),
                Error::<T>::InvalidRotatingDescriptor
            );
            if rebinding_p384 {
                PqCommitmentOf::<T>::remove(&account);
                if let Some(h160) = PqCommitmentH160OfAccount::<T>::take(&account) {
                    PqCommitmentOfH160::<T>::remove(h160);
                    PqCommitmentAccountOfH160::<T>::remove(h160);
                }
            }
            T::RotatingAccountBinder::bind_rotating_in_place(&account, descriptor)?;
            MigratedAccounts::<T>::insert(&account, ());
            T::BindGuard::on_authority_changed(&account);
            Self::deposit_event(Event::AccountMigrated {
                account,
                scheme: descriptor.scheme,
                initial_commitment: descriptor.initial_commitment,
            });
            Ok(())
        }

        fn do_migrate_h160_to_rotating(
            address: sp_core::H160,
            account: T::AccountId,
            descriptor: subtensor_hashed::Descriptor,
        ) -> DispatchResult {
            ensure!(
                descriptor.is_supported(),
                Error::<T>::InvalidRotatingDescriptor
            );
            Self::clear_eip7702_delegation_if_present(address)?;
            let rebinding_p384 = Self::can_rebind_frozen_h160_p384(address, &account);
            if rebinding_p384 {
                PqCommitmentOf::<T>::remove(&account);
                PqCommitmentOfH160::<T>::remove(address);
                PqCommitmentAccountOfH160::<T>::remove(address);
                PqCommitmentH160OfAccount::<T>::remove(&account);
            }
            T::RotatingAccountBinder::bind_rotating_in_place(&account, descriptor)?;
            MigratedAccounts::<T>::insert(&account, ());
            Self::index_binding_address(&account, address);
            MigratedH160::<T>::insert(address, &account);
            T::BindGuard::on_authority_changed(&account);
            Self::deposit_event(Event::AccountMigrated {
                account: account.clone(),
                scheme: descriptor.scheme,
                initial_commitment: descriptor.initial_commitment,
            });
            Self::deposit_event(Event::H160Migrated {
                address,
                account,
                scheme: descriptor.scheme,
                initial_commitment: descriptor.initial_commitment,
            });
            Ok(())
        }

        fn valid_rotating_proof(
            address: &[u8],
            descriptor: &subtensor_hashed::Descriptor,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !descriptor.is_supported() {
                return false;
            }
            let (Ok(address), Ok(genesis)) =
                (<[u8; 32]>::try_from(address), <[u8; 32]>::try_from(genesis))
            else {
                return false;
            };
            T::MigrationProofVerifier::verify_rotating_statement(
                MigrationProofStatement::MiniSecret,
                &MigrationProofJournal::for_hashed_v1(address, descriptor, genesis).to_bytes(),
                proof,
            ) || T::MigrationProofVerifier::verify_rotating_statement(
                MigrationProofStatement::MiniSecret,
                &MigrationProofJournal::for_ed25519_hashed_v1(address, descriptor, genesis)
                    .to_bytes(),
                proof,
            )
        }

        fn valid_seed_rotating_proof(
            address: &[u8],
            statement: SeedStatement,
            descriptor: &subtensor_hashed::Descriptor,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !descriptor.is_supported() {
                return false;
            }
            let (Ok(address), Ok(genesis)) =
                (<[u8; 32]>::try_from(address), <[u8; 32]>::try_from(genesis))
            else {
                return false;
            };
            T::MigrationProofVerifier::verify_rotating_statement(
                MigrationProofStatement::Seed(statement),
                &MigrationProofJournal::for_seed_hashed_v1(address, statement, descriptor, genesis)
                    .to_bytes(),
                proof,
            )
        }

        fn valid_evm_rotating_proof(
            address: sp_core::H160,
            descriptor: &subtensor_hashed::Descriptor,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !descriptor.is_supported() {
                return false;
            }
            let Ok(genesis) = <[u8; 32]>::try_from(genesis) else {
                return false;
            };
            T::MigrationProofVerifier::verify_rotating_statement(
                MigrationProofStatement::Evm,
                &EvmMigrationProofJournal::for_hashed_v1(address, descriptor, genesis).to_bytes(),
                proof,
            )
        }

        pub fn can_rebind_frozen_p384(account: &T::AccountId) -> bool {
            EcFrozen::<T>::get()
                && !MigratedAccounts::<T>::contains_key(account)
                && !PqKeyOf::<T>::contains_key(account)
                && PqCommitmentOf::<T>::get(account)
                    .is_some_and(|commitment| commitment.alg == KeyAlg::P384Rolling)
        }

        fn can_rebind_frozen_h160_p384(address: sp_core::H160, account: &T::AccountId) -> bool {
            if !EcFrozen::<T>::get()
                || MigratedH160::<T>::contains_key(address)
                || MigratedAccounts::<T>::contains_key(account)
                || PqKeyOf::<T>::contains_key(account)
                || PqKeyOfH160::<T>::contains_key(address)
            {
                return false;
            }
            let h160 = PqCommitmentOfH160::<T>::get(address);
            let native = PqCommitmentOf::<T>::get(account);
            (h160.is_some() || native.is_some())
                && h160.is_none_or(|c| c.alg == KeyAlg::P384Rolling)
                && native.is_none_or(|c| c.alg == KeyAlg::P384Rolling)
        }

        fn rebind_frozen_p384_to_commitment(
            account: T::AccountId,
            commitment: KeyCommitment,
        ) -> DispatchResult {
            Self::ensure_commitment_supported(commitment)?;
            ensure!(commitment.alg != KeyAlg::P384Rolling, Error::<T>::EcFrozen);
            ensure!(
                Self::can_rebind_frozen_p384(&account),
                Error::<T>::AlreadyBound
            );
            T::BindGuard::ensure_can_bind(&account)?;
            let previous = PqCommitmentOf::<T>::get(&account).ok_or(Error::<T>::AlreadyBound)?;
            if let Some(address) = Self::h160_commitment_account(&account, previous)? {
                return Self::do_bind_h160_commitment(address, commitment);
            }
            if frame_system::Account::<T>::get(&account).sufficients == 0 {
                frame_system::Pallet::<T>::inc_sufficients(&account);
            }
            PqCommitmentOf::<T>::insert(&account, commitment);
            T::BindGuard::on_authority_changed(&account);
            Self::deposit_event(Event::PqCommitmentBound {
                account,
                commitment,
            });
            Ok(())
        }

        fn is_eip7702_delegation(code: &[u8]) -> bool {
            code.len() == 23 && code.starts_with(&[0xef, 0x01, 0x00])
        }

        fn is_evm_precompile(address: sp_core::H160) -> bool {
            use fp_evm::{IsPrecompileResult, PrecompileSet};
            !matches!(
                <T as pallet_evm::Config>::PrecompilesValue::get().is_precompile(address, u64::MAX),
                IsPrecompileResult::Answer {
                    is_precompile: false,
                    ..
                }
            )
        }

        fn ensure_h160_eoa_or_delegation(address: sp_core::H160) -> DispatchResult {
            let code = pallet_evm::AccountCodes::<T>::get(address);
            ensure!(
                code.is_empty() || Self::is_eip7702_delegation(&code),
                Error::<T>::IncompatibleEvmMapping
            );
            Ok(())
        }

        fn clear_eip7702_delegation_if_present(address: sp_core::H160) -> DispatchResult {
            let code = pallet_evm::AccountCodes::<T>::get(address);
            if !code.is_empty() {
                ensure!(
                    Self::is_eip7702_delegation(&code),
                    Error::<T>::IncompatibleEvmMapping
                );
                pallet_evm::AccountCodes::<T>::remove(address);
                pallet_evm::AccountCodesMetadata::<T>::remove(address);
            }
            Ok(())
        }

        /// Require the mapped signer and matching native and H160 migration records.
        pub fn ensure_bound_h160_origin(
            origin: OriginFor<T>,
            source: sp_core::H160,
        ) -> Result<T::AccountId, DispatchError> {
            let account = ensure_signed(origin)?;
            ensure!(
                account == T::EvmAddressMapping::into_account_id(source),
                DispatchError::BadOrigin
            );
            ensure!(
                (MigratedH160::<T>::get(source).as_ref() == Some(&account)
                    && MigratedAccounts::<T>::contains_key(&account)
                    && !Self::is_bound(&account))
                    || PqKeyOfH160::<T>::get(source).is_some_and(|binding| {
                        PqKeyOf::<T>::get(&account).is_some_and(|mirrored| {
                            mirrored.scheme == binding.scheme && mirrored.public == binding.public
                        })
                    })
                    || PqCommitmentOfH160::<T>::get(source).is_some_and(|binding| {
                        PqCommitmentOf::<T>::get(&account).is_some_and(|mirrored| {
                            mirrored == binding
                                && PqCommitmentAccountOfH160::<T>::get(source).as_ref()
                                    == Some(&account)
                                && PqCommitmentH160OfAccount::<T>::get(&account) == Some(source)
                        })
                    }),
                Error::<T>::UnboundH160
            );
            Ok(account)
        }

        fn ensure_can_bind_or_complete_h160_key(
            address: sp_core::H160,
            account: &T::AccountId,
            scheme: PqScheme,
            public: &[u8],
        ) -> DispatchResult {
            ensure!(
                !MigratedH160::<T>::contains_key(address)
                    && !MigratedAccounts::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            if Self::can_rebind_frozen_h160_p384(address, account) {
                return Ok(());
            }
            if let Some(old) = PqCommitmentOfH160::<T>::get(address) {
                // A legacy native reveal could have left the original H160
                // commitment behind. Complete the same authenticated reveal.
                ensure!(
                    old == key_commitment(KeyAlg::from_pq_scheme(scheme), public)
                        && !PqCommitmentOf::<T>::contains_key(account)
                        && !PqKeyOfH160::<T>::contains_key(address)
                        && PqKeyOf::<T>::get(account)
                            .is_some_and(|native| native.scheme == scheme
                                && native.public.as_slice() == public),
                    Error::<T>::AlreadyBound
                );
                return Ok(());
            }
            ensure!(
                !PqCommitmentOf::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            match (PqKeyOfH160::<T>::get(address), PqKeyOf::<T>::get(account)) {
                (None, None) => Ok(()),
                (Some(existing), None) | (None, Some(existing)) => {
                    ensure!(
                        existing.scheme == scheme && existing.public.as_slice() == public,
                        Error::<T>::AlreadyBound
                    );
                    Ok(())
                }
                (Some(_), Some(_)) => Err(Error::<T>::AlreadyBound.into()),
            }
        }

        pub(crate) fn index_binding_address(account: &T::AccountId, address: sp_core::H160) {
            // Prefix aliases can be looked up directly. Keep the reverse index for
            // the non-invertible hashed backing address, even if its owner has an alias.
            if address.as_bytes() != &AsRef::<[u8; 32]>::as_ref(account)[..20] {
                BindingH160OfAccount::<T>::insert(account, address);
            }
        }

        fn migration_repair_key(
            address: sp_core::H160,
            account: &T::AccountId,
            commitment: KeyCommitment,
        ) -> Result<Option<PqPublicKey<T>>, DispatchError> {
            let revealed = match (PqKeyOfH160::<T>::get(address), PqKeyOf::<T>::get(account)) {
                (Some(key), None) | (None, Some(key)) => key,
                (Some(_), Some(_)) => return Err(Error::<T>::AlreadyBound.into()),
                (None, None) => {
                    Self::ensure_can_bind_or_complete_h160_commitment(
                        address, account, commitment,
                    )?;
                    return Ok(None);
                }
            };
            ensure!(
                revealed.scheme == PqScheme::MlDsa65
                    && key_commitment(KeyAlg::MlDsa65, &revealed.public) == commitment
                    && !MigratedH160::<T>::contains_key(address)
                    && !MigratedAccounts::<T>::contains_key(account)
                    && PqCommitmentOf::<T>::get(account).is_none_or(|value| value == commitment)
                    && PqCommitmentOfH160::<T>::get(address)
                        .is_none_or(|value| value == commitment)
                    && PqCommitmentAccountOfH160::<T>::get(address)
                        .is_none_or(|linked| &linked == account)
                    && PqCommitmentH160OfAccount::<T>::get(account)
                        .is_none_or(|linked| linked == address),
                Error::<T>::AlreadyBound
            );
            Ok(Some(revealed))
        }

        fn ensure_can_bind_or_complete_h160_commitment(
            address: sp_core::H160,
            account: &T::AccountId,
            commitment: KeyCommitment,
        ) -> DispatchResult {
            ensure!(
                !MigratedH160::<T>::contains_key(address)
                    && !MigratedAccounts::<T>::contains_key(account)
                    && !PqKeyOfH160::<T>::contains_key(address)
                    && !PqKeyOf::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            if commitment.alg != KeyAlg::P384Rolling
                && Self::can_rebind_frozen_h160_p384(address, account)
            {
                return Ok(());
            }
            match (
                PqCommitmentOfH160::<T>::get(address),
                PqCommitmentOf::<T>::get(account),
            ) {
                (None, None) => Ok(()),
                (Some(existing), None) | (None, Some(existing)) => {
                    ensure!(existing == commitment, Error::<T>::AlreadyBound);
                    Ok(())
                }
                (Some(existing_h160), Some(existing_native)) => {
                    let links_complete = PqCommitmentAccountOfH160::<T>::get(address).as_ref()
                        == Some(account)
                        && PqCommitmentH160OfAccount::<T>::get(account) == Some(address);
                    ensure!(
                        !links_complete
                            && existing_h160 == commitment
                            && existing_native == commitment,
                        Error::<T>::AlreadyBound
                    );
                    Ok(())
                }
            }
        }

        /// Shared by the pre-freeze bind and post-crack seed-proof migration.
        /// Bindings are permanent and mirror the exact native balance account.
        /// Also completes pre-existing one-sided H160/native bindings when the
        /// existing side matches the requested key (#37), and allows replacing a
        /// frozen P-384 rolling commitment with a true PQ key during `EcFrozen`.
        pub fn do_bind_h160(
            address: sp_core::H160,
            scheme: PqScheme,
            public: BoundedVec<u8, T::MaxPqPublicKeyLen>,
        ) -> DispatchResult {
            ensure!(
                valid_public_key(scheme, &public),
                Error::<T>::InvalidPublicKey
            );
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            T::BindGuard::ensure_can_bind(&account)?;
            Self::ensure_can_bind_or_complete_h160_key(address, &account, scheme, &public)?;
            Self::clear_eip7702_delegation_if_present(address)?;
            let rebinding_p384 = Self::can_rebind_frozen_h160_p384(address, &account);
            if rebinding_p384 {
                PqCommitmentOf::<T>::remove(&account);
            }
            if rebinding_p384 || PqCommitmentOfH160::<T>::contains_key(address) {
                PqCommitmentOfH160::<T>::remove(address);
                PqCommitmentAccountOfH160::<T>::remove(address);
                PqCommitmentH160OfAccount::<T>::remove(&account);
            }
            let native_missing = !PqKeyOf::<T>::contains_key(&account);
            let h160_missing = !PqKeyOfH160::<T>::contains_key(address);
            if native_missing {
                if !rebinding_p384 || frame_system::Account::<T>::get(&account).sufficients == 0 {
                    frame_system::Pallet::<T>::inc_sufficients(&account);
                }
                PqKeyOf::<T>::insert(
                    &account,
                    BoundPqKey {
                        scheme,
                        public: public.clone(),
                    },
                );
                Self::deposit_event(Event::PqKeyBound {
                    account: account.clone(),
                    scheme,
                });
            }
            Self::index_binding_address(&account, address);
            T::BindGuard::on_authority_changed(&account);
            if h160_missing {
                PqKeyOfH160::<T>::insert(address, BoundPqKey { scheme, public });
                Self::deposit_event(Event::PqH160Bound {
                    address,
                    account,
                    scheme,
                });
            }
            Ok(())
        }

        pub fn ethereum_tx_allowed(address: &sp_core::H160) -> bool {
            let mapped = T::EvmAddressMapping::into_account_id(*address);
            !EcFrozen::<T>::get()
                && !MigratedH160::<T>::contains_key(address)
                && !MigratedAccounts::<T>::contains_key(&mapped)
                && !PqKeyOfH160::<T>::contains_key(address)
                && !PqCommitmentOfH160::<T>::contains_key(address)
                && !PqKeyOf::<T>::contains_key(&mapped)
                && !PqCommitmentOf::<T>::contains_key(&mapped)
        }

        fn ensure_commitment_supported(commitment: KeyCommitment) -> DispatchResult {
            ensure!(
                supported_commitment(&commitment),
                Error::<T>::UnsupportedKeyAlgorithm
            );
            Ok(())
        }

        fn ensure_unbound(account: &T::AccountId) -> DispatchResult {
            T::BindGuard::ensure_can_bind(account)?;
            ensure!(
                !PqKeyOf::<T>::contains_key(account)
                    && !PqCommitmentOf::<T>::contains_key(account)
                    && !MigratedAccounts::<T>::contains_key(account),
                Error::<T>::AlreadyBound
            );
            Ok(())
        }

        fn bind_commitment(account: T::AccountId, commitment: KeyCommitment) -> DispatchResult {
            Self::ensure_commitment_supported(commitment)?;
            if PqCommitmentOf::<T>::get(&account) == Some(commitment)
                && !PqKeyOf::<T>::contains_key(&account)
            {
                return Ok(());
            }
            Self::ensure_unbound(&account)?;
            frame_system::Pallet::<T>::inc_sufficients(&account);
            PqCommitmentOf::<T>::insert(&account, commitment);
            T::BindGuard::on_authority_changed(&account);
            Self::deposit_event(Event::PqCommitmentBound {
                account,
                commitment,
            });
            Ok(())
        }

        pub fn do_bind_h160_commitment(
            address: sp_core::H160,
            commitment: KeyCommitment,
        ) -> DispatchResult {
            Self::ensure_commitment_supported(commitment)?;
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            T::BindGuard::ensure_can_bind(&account)?;
            Self::ensure_can_bind_or_complete_h160_commitment(address, &account, commitment)?;
            Self::clear_eip7702_delegation_if_present(address)?;
            let rebinding_p384 = commitment.alg != KeyAlg::P384Rolling
                && Self::can_rebind_frozen_h160_p384(address, &account);
            let native_missing = rebinding_p384 || !PqCommitmentOf::<T>::contains_key(&account);
            let h160_missing = rebinding_p384 || !PqCommitmentOfH160::<T>::contains_key(address);
            if native_missing {
                if !rebinding_p384 || frame_system::Account::<T>::get(&account).sufficients == 0 {
                    frame_system::Pallet::<T>::inc_sufficients(&account);
                }
                PqCommitmentOf::<T>::insert(&account, commitment);
                Self::deposit_event(Event::PqCommitmentBound {
                    account: account.clone(),
                    commitment,
                });
            }
            if h160_missing {
                PqCommitmentOfH160::<T>::insert(address, commitment);
            }
            PqCommitmentAccountOfH160::<T>::insert(address, &account);
            PqCommitmentH160OfAccount::<T>::insert(&account, address);
            T::BindGuard::on_authority_changed(&account);
            if h160_missing {
                Self::deposit_event(Event::PqH160CommitmentBound {
                    address,
                    account,
                    commitment,
                });
            }
            Ok(())
        }

        pub fn commitment_bind_message(
            genesis: &[u8; 32],
            address: &sp_core::H160,
            commitment: KeyCommitment,
        ) -> Vec<u8> {
            h160_commitment_bind_message(genesis, address, &commitment)
        }

        fn verify_h160_commitment(
            address: sp_core::H160,
            commitment: KeyCommitment,
            signature: &[u8; 65],
        ) -> DispatchResult {
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            Self::ensure_h160_account_state(&address)?;
            Self::ensure_commitment_supported(commitment)?;
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            T::BindGuard::ensure_h160_ec_bind(address, &account)?;
            Self::ensure_can_bind_or_complete_h160_commitment(address, &account, commitment)?;
            Self::ensure_h160_eoa_or_delegation(address)?;
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            let genesis: [u8; 32] = genesis
                .as_ref()
                .try_into()
                .map_err(|_| Error::<T>::InvalidPqSignature)?;
            ensure!(
                recover_h160_commitment_signer(&genesis, &address, &commitment, signature)
                    .is_some_and(|recovered| recovered == address),
                Error::<T>::InvalidEthereumSignature
            );
            Ok(())
        }

        fn valid_commitment_proof(
            address: &[u8],
            commitment: KeyCommitment,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            let Ok(address32) = <[u8; 32]>::try_from(address) else {
                return false;
            };
            if Self::ensure_account_state(&address32.into()).is_err()
                || !supported_commitment(&commitment)
            {
                return false;
            }
            let (Ok(address), Ok(genesis)) =
                (<[u8; 32]>::try_from(address), <[u8; 32]>::try_from(genesis))
            else {
                return false;
            };
            T::MigrationProofVerifier::verify_commitment_statement(
                MigrationProofStatement::MiniSecret,
                &MigrationProofJournal::for_commitment(address, commitment, genesis).to_bytes(),
                proof,
            ) || T::MigrationProofVerifier::verify_commitment_statement(
                MigrationProofStatement::MiniSecret,
                &MigrationProofJournal::for_ed25519_commitment(address, commitment, genesis)
                    .to_bytes(),
                proof,
            )
        }

        fn valid_seed_commitment_proof(
            address: &[u8],
            statement: SeedStatement,
            commitment: KeyCommitment,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !supported_commitment(&commitment) {
                return false;
            }
            let (Ok(address), Ok(genesis)) =
                (<[u8; 32]>::try_from(address), <[u8; 32]>::try_from(genesis))
            else {
                return false;
            };
            T::MigrationProofVerifier::verify_commitment_statement(
                MigrationProofStatement::Seed(statement),
                &MigrationProofJournal::for_seed_commitment(
                    address, statement, commitment, genesis,
                )
                .to_bytes(),
                proof,
            )
        }

        fn valid_evm_commitment_proof(
            address: sp_core::H160,
            commitment: KeyCommitment,
            genesis: &[u8],
            proof: &[u8],
        ) -> bool {
            if !supported_commitment(&commitment) {
                return false;
            }
            let Ok(genesis) = <[u8; 32]>::try_from(genesis) else {
                return false;
            };
            T::MigrationProofVerifier::verify_commitment_statement(
                MigrationProofStatement::Evm,
                &EvmMigrationProofJournal::for_commitment(address, commitment, genesis).to_bytes(),
                proof,
            )
        }

        fn verify_h160_binding(
            address: sp_core::H160,
            scheme: PqScheme,
            public: &[u8],
            eth_signature: &[u8; 65],
            pq_signature: &[u8],
        ) -> DispatchResult {
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            ensure!(
                scheme == PqScheme::MlDsa65,
                Error::<T>::UnsupportedKeyAlgorithm
            );
            let account =
                T::h160_binding_account(address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            T::BindGuard::ensure_h160_ec_bind(address, &account)?;
            Self::ensure_can_bind_or_complete_h160_key(address, &account, scheme, public)?;
            Self::ensure_h160_eoa_or_delegation(address)?;
            ensure!(
                valid_public_key(scheme, public),
                Error::<T>::InvalidPublicKey
            );
            let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
            let genesis: [u8; 32] = genesis
                .as_ref()
                .try_into()
                .map_err(|_| Error::<T>::InvalidPqSignature)?;
            ensure!(
                recover_h160_bind_signer(&genesis, &address, public, eth_signature)
                    .is_some_and(|recovered| recovered == address),
                Error::<T>::InvalidEthereumSignature
            );
            // Fixed array, not a slice: no SCALE length prefix on the domain bytes.
            let payload = h160_bind_pq_payload(&genesis, &address);
            ensure!(
                verify_pq_signature(scheme, public, pq_signature, &payload),
                Error::<T>::InvalidPqSignature
            );
            Ok(())
        }

        pub fn is_ec_allowed(account: &T::AccountId) -> bool {
            !EcFrozen::<T>::get()
                && !PqKeyOf::<T>::contains_key(account)
                && !PqCommitmentOf::<T>::contains_key(account)
                && !MigratedAccounts::<T>::contains_key(account)
        }

        pub fn is_bound(account: &T::AccountId) -> bool {
            PqKeyOf::<T>::contains_key(account) || PqCommitmentOf::<T>::contains_key(account)
        }

        pub fn rolling_transaction_tags(
            account: &T::AccountId,
            next: sp_core::H256,
        ) -> (Vec<u8>, Vec<u8>) {
            let current = PqCommitmentOf::<T>::get(account)
                .map(|commitment| commitment.hash)
                .unwrap_or_default();
            (
                // `validate` prefixes both tags with `PqKeys:P384Rolling`.
                // Keep the required and provided payload encodings identical.
                (b"p384-current", account, current).encode(),
                (b"p384-current", account, next).encode(),
            )
        }

        pub fn verify_p384_signature(
            account: &T::AccountId,
            public: &[u8; P384_PUBLIC_KEY_LEN],
            signature: &[u8; P384_SIGNATURE_LEN],
            payload: &[u8],
            next: sp_core::H256,
        ) -> bool {
            if EcFrozen::<T>::get() || next.is_zero() {
                return false;
            }
            let Some(commitment) = PqCommitmentOf::<T>::get(account) else {
                return false;
            };
            commitment.alg == KeyAlg::P384Rolling
                && !commitment.hash.is_zero()
                && Self::h160_commitment_account(account, commitment).is_ok()
                && next != commitment.hash
                && key_commitment(KeyAlg::P384Rolling, public).hash == commitment.hash
                && verify_p384_rolling(public, signature, payload, &next)
        }

        pub fn verify_p384_transition_signature(
            account: &T::AccountId,
            public: &[u8; P384_PUBLIC_KEY_LEN],
            signature: &[u8; P384_SIGNATURE_LEN],
            payload: &[u8],
            next: KeyCommitment,
        ) -> bool {
            if EcFrozen::<T>::get() {
                return false;
            }
            let Some(commitment) = PqCommitmentOf::<T>::get(account) else {
                return false;
            };
            commitment.alg == KeyAlg::P384Rolling
                && !commitment.hash.is_zero()
                && Self::h160_commitment_account(account, commitment).is_ok()
                && supported_commitment(&next)
                && next != commitment
                && key_commitment(KeyAlg::P384Rolling, public).hash == commitment.hash
                && verify_p384_rolling_transition(
                    public,
                    signature,
                    payload,
                    next.alg.protocol_byte(),
                    &next.hash,
                )
        }

        pub fn verify_reveal_signature(
            account: &T::AccountId,
            public: &[u8],
            signature: &[u8],
            payload: &[u8],
        ) -> bool {
            let Some(commitment) = PqCommitmentOf::<T>::get(account) else {
                return false;
            };
            if commitment.alg != KeyAlg::MlDsa65
                || commitment.hash.is_zero()
                || Self::h160_commitment_account(account, commitment).is_err()
                || key_commitment(KeyAlg::MlDsa65, public).hash != commitment.hash
                || !valid_public_key(PqScheme::MlDsa65, public)
            {
                return false;
            }
            verify_pq_signature(PqScheme::MlDsa65, public, signature, payload)
        }

        pub fn commit_p384_rotation(account: &T::AccountId, next: KeyCommitment) -> DispatchResult {
            ensure!(!EcFrozen::<T>::get(), Error::<T>::EcFrozen);
            let Some(commitment) = PqCommitmentOf::<T>::get(account) else {
                return Err(Error::<T>::RollingSignatureNotPrepared.into());
            };
            ensure!(
                commitment.alg == KeyAlg::P384Rolling,
                Error::<T>::InvalidKeyCommitment
            );
            Self::ensure_commitment_supported(next)?;
            ensure!(next != commitment, Error::<T>::RepeatedRollingCommitment);
            let mirrored = Self::h160_commitment_account(account, commitment)?;
            PqCommitmentOf::<T>::insert(account, next);
            if let Some(address) = mirrored {
                PqCommitmentOfH160::<T>::insert(address, next);
            }
            Ok(())
        }

        pub fn reveal_committed_ml_dsa(
            account: &T::AccountId,
            public: BoundedVec<u8, ConstU32<{ ML_DSA_65_PUBLIC_KEY_LEN as u32 }>>,
        ) -> DispatchResult {
            let Some(commitment) = PqCommitmentOf::<T>::get(account) else {
                return Err(Error::<T>::RevealAlreadyBound.into());
            };
            ensure!(
                commitment.alg == KeyAlg::MlDsa65,
                Error::<T>::UnsupportedKeyAlgorithm
            );
            ensure!(
                key_commitment(KeyAlg::MlDsa65, &public).hash == commitment.hash,
                Error::<T>::CommitmentMismatch
            );
            let bound = PqPublicKey::<T> {
                scheme: PqScheme::MlDsa65,
                public: public
                    .into_inner()
                    .try_into()
                    .map_err(|_| Error::<T>::InvalidPublicKey)?,
            };
            let mirrored = Self::h160_commitment_account(account, commitment)?;
            PqKeyOf::<T>::insert(account, &bound);
            PqCommitmentOf::<T>::remove(account);
            Self::deposit_event(Event::PqKeyRevealed {
                account: account.clone(),
                scheme: PqScheme::MlDsa65,
            });
            if let Some(address) = mirrored {
                PqCommitmentOfH160::<T>::remove(address);
                PqCommitmentAccountOfH160::<T>::remove(address);
                PqCommitmentH160OfAccount::<T>::remove(account);
                Self::index_binding_address(account, address);
                PqKeyOfH160::<T>::insert(address, bound);
                Self::deposit_event(Event::PqH160KeyRevealed {
                    address,
                    account: account.clone(),
                    scheme: PqScheme::MlDsa65,
                });
            }
            Ok(())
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

        fn h160_commitment_account(
            account: &T::AccountId,
            commitment: KeyCommitment,
        ) -> Result<Option<sp_core::H160>, DispatchError> {
            let Some(address) = PqCommitmentH160OfAccount::<T>::get(account) else {
                // During the upgrade the reverse index is incomplete. A native-only
                // operation may resume when the forward map has been fully indexed.
                ensure!(
                    !CommitmentIndexRepair::<T>::exists(),
                    Error::<T>::UnboundH160
                );
                return Ok(None);
            };
            ensure!(
                T::h160_binding_account(address).as_ref() == Some(account)
                    && PqCommitmentAccountOfH160::<T>::get(address).as_ref() == Some(account)
                    && PqCommitmentOfH160::<T>::get(address) == Some(commitment),
                Error::<T>::UnboundH160
            );
            Ok(Some(address))
        }

        fn ensure_account_state(account: &T::AccountId) -> DispatchResult {
            ensure!(
                T::MigrationAccountState::has_state(account),
                Error::<T>::AccountStateRequired
            );
            Ok(())
        }

        fn ensure_h160_account_state(address: &sp_core::H160) -> DispatchResult {
            let account =
                T::h160_binding_account(*address).ok_or(Error::<T>::IncompatibleEvmMapping)?;
            Self::ensure_account_state(&account)
        }

        fn ensure_migration_capacity() -> Result<(), Error<T>> {
            ensure!(
                Self::migrations_this_block() < <T as Config>::MaxMigrationsPerBlock::get(),
                Error::<T>::MigrationLimitReached
            );
            Ok(())
        }

        fn migrations_this_block() -> u32 {
            let block = MigrationsBlockNumber::<T>::get();
            if block == frame_system::Pallet::<T>::block_number() {
                MigrationsThisBlock::<T>::get()
            } else {
                0
            }
        }

        fn note_migration() {
            let count = Self::migrations_this_block().saturating_add(1);
            MigrationsBlockNumber::<T>::put(frame_system::Pallet::<T>::block_number());
            MigrationsThisBlock::<T>::put(count);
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
            let requested = BoundPqKey { scheme, public };
            if let Some(existing) = PqKeyOf::<T>::get(&account) {
                ensure!(
                    existing.scheme == requested.scheme
                        && existing.public.as_slice() == requested.public.as_slice()
                        && !PqCommitmentOf::<T>::contains_key(&account),
                    Error::<T>::AlreadyBound
                );
                return Ok(());
            }
            Self::ensure_unbound(&account)?;
            frame_system::Pallet::<T>::inc_sufficients(&account);
            PqKeyOf::<T>::insert(&account, requested);
            T::BindGuard::on_authority_changed(&account);
            Self::deposit_event(Event::PqKeyBound { account, scheme });
            Ok(())
        }
    }

    impl<T: Config> Pallet<T> {
        fn cheap_migration_prechecks(call: &Call<T>) -> TransactionValidity {
            Self::ensure_migration_capacity().map_err(|_| InvalidTransaction::ExhaustsResources)?;
            let account = match call {
                Call::migrate_with_proof { address, .. }
                | Call::migrate_with_seed_proof { address, .. } => {
                    ensure!(EcFrozen::<T>::get(), InvalidTransaction::Call);
                    ensure!(
                        (!Self::is_bound(address) || Self::can_rebind_frozen_p384(address))
                            && !Self::is_migrated(address),
                        InvalidTransaction::Stale
                    );
                    address.clone()
                }
                Call::migrate_with_commitment {
                    address,
                    commitment,
                    ..
                }
                | Call::migrate_with_seed_commitment {
                    address,
                    commitment,
                    ..
                } => {
                    ensure!(
                        !(EcFrozen::<T>::get() && commitment.alg == KeyAlg::P384Rolling),
                        InvalidTransaction::Call
                    );
                    ensure!(
                        (!Self::is_bound(address) || Self::can_rebind_frozen_p384(address))
                            && !Self::is_migrated(address),
                        InvalidTransaction::Stale
                    );
                    address.clone()
                }
                Call::migrate_h160_with_proof { address, .. } => {
                    ensure!(EcFrozen::<T>::get(), InvalidTransaction::Call);
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    Self::ensure_can_migrate_h160_to_rotating(*address, &mapped)
                        .map_err(|_| InvalidTransaction::Stale)?;
                    Self::ensure_h160_eoa_or_delegation(*address)
                        .map_err(|_| InvalidTransaction::BadProof)?;
                    mapped
                }
                Call::bind_h160_with_ec_signature {
                    address,
                    scheme,
                    pq_public,
                    ..
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    Self::ensure_can_bind_or_complete_h160_key(
                        *address, &mapped, *scheme, pq_public,
                    )
                    .map_err(|_| InvalidTransaction::Stale)?;
                    Self::ensure_h160_eoa_or_delegation(*address)
                        .map_err(|_| InvalidTransaction::BadProof)?;
                    mapped
                }
                Call::migrate_h160_with_commitment {
                    address,
                    commitment,
                    ..
                } => {
                    ensure!(
                        !(EcFrozen::<T>::get() && commitment.alg == KeyAlg::P384Rolling),
                        InvalidTransaction::Call
                    );
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    Self::migration_repair_key(*address, &mapped, *commitment)
                        .map_err(|_| InvalidTransaction::Stale)?;
                    Self::ensure_h160_eoa_or_delegation(*address)
                        .map_err(|_| InvalidTransaction::BadProof)?;
                    mapped
                }
                Call::bind_h160_with_commitment {
                    address,
                    commitment,
                    ..
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    Self::ensure_can_bind_or_complete_h160_commitment(
                        *address,
                        &mapped,
                        *commitment,
                    )
                    .map_err(|_| InvalidTransaction::Stale)?;
                    Self::ensure_h160_eoa_or_delegation(*address)
                        .map_err(|_| InvalidTransaction::BadProof)?;
                    mapped
                }
                _ => return InvalidTransaction::Call.into(),
            };
            T::BindGuard::ensure_can_bind(&account).map_err(|_| InvalidTransaction::BadSigner)?;
            // A revealed H160 key is existing on-chain state even if its native mirror and
            // account reference were never installed.
            if !matches!(call, Call::migrate_h160_with_commitment { address, .. } if PqKeyOfH160::<T>::contains_key(address) || PqKeyOf::<T>::contains_key(&account))
            {
                Self::ensure_account_state(&account).map_err(|_| InvalidTransaction::BadProof)?;
            }
            match call {
                Call::migrate_with_proof { proof, .. }
                | Call::migrate_with_seed_proof { proof, .. }
                | Call::migrate_with_commitment { proof, .. }
                | Call::migrate_with_seed_commitment { proof, .. }
                | Call::migrate_h160_with_proof { proof, .. }
                | Call::migrate_h160_with_commitment { proof, .. } => ensure!(
                    T::MigrationProofVerifier::valid_proof_shape(proof),
                    InvalidTransaction::BadProof
                ),
                Call::bind_h160_with_ec_signature { address, .. }
                | Call::bind_h160_with_commitment { address, .. } => {
                    ensure!(!EcFrozen::<T>::get(), InvalidTransaction::Call);
                    T::BindGuard::ensure_h160_ec_bind(*address, &account)
                        .map_err(|_| InvalidTransaction::BadProof)?;
                }
                _ => return InvalidTransaction::Call.into(),
            }
            match call {
                Call::migrate_with_proof { descriptor, .. }
                | Call::migrate_with_seed_proof { descriptor, .. }
                | Call::migrate_h160_with_proof { descriptor, .. } => {
                    ensure!(descriptor.is_supported(), InvalidTransaction::BadProof)
                }
                Call::bind_h160_with_ec_signature {
                    scheme, pq_public, ..
                } => ensure!(
                    *scheme == PqScheme::MlDsa65 && valid_public_key(*scheme, pq_public),
                    InvalidTransaction::BadProof
                ),
                Call::migrate_with_commitment { commitment, .. }
                | Call::migrate_with_seed_commitment { commitment, .. }
                | Call::migrate_h160_with_commitment { commitment, .. }
                | Call::bind_h160_with_commitment { commitment, .. } => ensure!(
                    supported_commitment(commitment),
                    InvalidTransaction::BadProof
                ),
                _ => return InvalidTransaction::Call.into(),
            }
            Ok(ValidTransaction::default())
        }

        fn verify_migration_proofs(call: &Call<T>) -> TransactionValidity {
            let (provides, extra_provides, valid) = match call {
                Call::migrate_with_proof {
                    address,
                    descriptor,
                    proof,
                } => {
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        None,
                        Self::valid_rotating_proof(
                            address.as_ref(),
                            descriptor,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_with_seed_proof {
                    address,
                    statement,
                    descriptor,
                    proof,
                } => {
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        None,
                        Self::valid_seed_rotating_proof(
                            address.as_ref(),
                            *statement,
                            descriptor,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_h160_with_proof {
                    address,
                    descriptor,
                    proof,
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"pq-h160", address).encode(),
                        Some((b"address", &mapped).encode()),
                        Self::valid_evm_rotating_proof(
                            *address,
                            descriptor,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::bind_h160_with_ec_signature {
                    address,
                    scheme,
                    pq_public,
                    eth_signature,
                    pq_signature,
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    (
                        (b"pq-h160", address).encode(),
                        Some((b"address", &mapped).encode()),
                        Self::verify_h160_binding(
                            *address,
                            *scheme,
                            pq_public,
                            eth_signature,
                            pq_signature,
                        )
                        .is_ok(),
                    )
                }
                Call::migrate_with_commitment {
                    address,
                    commitment,
                    proof,
                } => {
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        None,
                        Self::valid_commitment_proof(
                            address.as_ref(),
                            *commitment,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_with_seed_commitment {
                    address,
                    statement,
                    commitment,
                    proof,
                } => {
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"address", address).encode(),
                        None,
                        Self::valid_seed_commitment_proof(
                            address.as_ref(),
                            *statement,
                            *commitment,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::migrate_h160_with_commitment {
                    address,
                    commitment,
                    proof,
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
                    (
                        (b"pq-h160", address).encode(),
                        Some((b"address", &mapped).encode()),
                        Self::valid_evm_commitment_proof(
                            *address,
                            *commitment,
                            genesis.as_ref(),
                            proof,
                        ),
                    )
                }
                Call::bind_h160_with_commitment {
                    address,
                    commitment,
                    eth_signature,
                } => {
                    let mapped =
                        T::h160_binding_account(*address).ok_or(InvalidTransaction::BadProof)?;
                    (
                        (b"pq-h160", address).encode(),
                        Some((b"address", &mapped).encode()),
                        Self::verify_h160_commitment(*address, *commitment, eth_signature).is_ok(),
                    )
                }
                _ => return InvalidTransaction::Call.into(),
            };
            ensure!(valid, InvalidTransaction::BadProof);
            let mut builder = ValidTransaction::with_tag_prefix("PqKeyMigration")
                .priority(T::MigrationPriority::get())
                .longevity(T::MigrationLongevity::get())
                .and_provides(provides)
                .propagate(true);
            if let Some(extra) = extra_provides {
                builder = builder.and_provides(extra);
            }
            builder.build()
        }
    }

    #[pallet::validate_unsigned]
    impl<T: Config> ValidateUnsigned for Pallet<T> {
        type Call = Call<T>;

        fn validate_unsigned(_source: TransactionSource, call: &Self::Call) -> TransactionValidity {
            Self::cheap_migration_prechecks(call)?;
            Self::verify_migration_proofs(call)
        }

        fn pre_dispatch(call: &Self::Call) -> Result<(), TransactionValidityError> {
            // Pool validation performs the full proof check. Inclusion repeats only cheap state
            // and shape checks; dispatch verifies the single selected proof exactly once.
            Self::cheap_migration_prechecks(call).map(|_| ())
        }
    }
}
