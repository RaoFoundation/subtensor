//! Permanent, versioned authorization records for mnemonic-derived rotating keys.
//!
//! A runtime must reject legacy signatures and other signature-only authority
//! routes for registered accounts. Registration must precede receiving funds or
//! assigning privileged roles; an arbitrary unregistered AccountId32 hash can
//! also be a valid classical public-key encoding.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub use pallet::*;
pub use subtensor_hashed::{Descriptor, Proof, RegistrationDescriptor, Scheme};
#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod falcon_tests;
mod mldsa;
#[cfg(test)]
mod mldsa_tests;
#[cfg(test)]
mod tests;
pub mod weights;
pub use mldsa::*;

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
    dispatch::DispatchResult,
    traits::{Currency, ReservableCurrency},
};
use scale_info::TypeInfo;
use sp_runtime::AccountId32;
use weights::WeightInfo;

pub type BalanceOf<T> = <<T as Config>::Currency as Currency<AccountId32>>::Balance;

/// Granular Sudo authorization override mode for hashed and post-quantum accounts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SudoOverrideMode {
    /// Ordinary account authorization: requires `T::Enabled`, on-curve registration, and deposit.
    None,
    /// Valid opening or partial approval of a call-bearing `Multisig::as_multi*` (`threshold >= 2`,
    /// `approvals < threshold`) targeting `Sudo::Key`.
    /// ONLY lifts the `!T::Enabled` pause switch for already-registered accounts or off-curve
    /// fixed PQ keys (which still pay full tx fees and multisig deposits). NEVER bypasses
    /// on-curve registration guards or registration deposits and NEVER auto-registers while paused.
    DisabledPauseOnly,
    /// Executing Sudo call: lifts `!T::Enabled`, permits unregistered on-curve bypass, and
    /// permits zero-deposit generation-0 auto-registration.
    Full,
}

impl SudoOverrideMode {
    pub const fn from_bool(allow_full: bool) -> Self {
        if allow_full { Self::Full } else { Self::None }
    }

    pub const fn allows_disabled_pause(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn is_full(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Runtime-specific guard for incompatible roles or preexisting authorization.
/// It must not trust the sponsor to control the newly derived account. For
/// example, reject preexisting EVM aliases and authority assignments that would
/// provide a second way to authorize this account. Called transactionally.
pub trait OnRegister {
    fn on_register(
        account: &AccountId32,
        sponsor: &AccountId32,
        descriptor: &Descriptor,
    ) -> DispatchResult;

    /// Validate registration context, preexisting authorities, and prepare the
    /// permanent EVM alias. A runtime must implement this before enabling ML-DSA.
    fn on_register_mldsa(
        _: &AccountId32,
        _: &AccountId32,
        _: &subtensor_hashed::mldsa::Descriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "MlDsaRegistrationUnsupported",
        ))
    }

    /// Validate the actual derived dispatch/creation context and every existing
    /// control path. Sponsors cannot erase existing privileges to upgrade them.
    fn on_register_derived(
        _: &AccountId32,
        _: &AccountId32,
        _: &DerivedDescriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "DerivedRegistrationUnsupported",
        ))
    }

    /// Verify explicit deposit consent by the authenticated outer signer. The
    /// derived owner must independently authorize registration through its own
    /// dispatch origin; sponsorship never establishes account authority.
    fn on_sponsored_deposit(
        _: &AccountId32,
        _: &AccountId32,
        _: &DerivedDescriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "DerivedSponsorshipUnsupported",
        ))
    }

    /// Read-only guard checked during transaction validation before an off-curve
    /// rotating account auto-registers on its first generation-0 extrinsic.
    /// Implementations must not mutate storage.
    fn can_auto_register(
        _: &AccountId32,
        _is_pq: bool,
        _v1_scheme: Option<Scheme>,
    ) -> DispatchResult {
        Ok(())
    }

    /// Transactional runtime hook executed during transaction preparation when an
    /// off-curve rotating account auto-registers on its first generation-0 extrinsic.
    fn on_auto_register(
        _: &AccountId32,
        _is_pq: bool,
        _v1_scheme: Option<Scheme>,
    ) -> DispatchResult {
        Ok(())
    }

    /// Returns `true` when `account` is currently authenticated by an active
    /// stateless fixed PQ signature (`FixedMlDsa65`, `FixedFalcon512`, `FixedFalcon1024`).
    fn is_stateless_pq_signer(_: &AccountId32) -> bool {
        false
    }

    /// Validate an unregistered stateless fixed-PQ parent before permanently recording it
    /// in `StatelessPqAuthorities` as a qualifying dependency of a protected derived account.
    /// Implementations must reject existing non-PQ control paths (such as classical proxies).
    fn on_record_stateless_pq_parent(_: &AccountId32) -> DispatchResult {
        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark(_: &AccountId32, _: &AccountId32, _: &Descriptor) -> DispatchResult {
        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_mldsa(
        _: &AccountId32,
        _: &AccountId32,
        _: &subtensor_hashed::mldsa::Descriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "MlDsaBenchmarkUnsupported",
        ))
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_derived(
        _: &AccountId32,
        _: &AccountId32,
        _: &DerivedDescriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "DerivedBenchmarkUnsupported",
        ))
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_sponsored(
        _: &AccountId32,
        _: &AccountId32,
        _: &DerivedDescriptor,
    ) -> DispatchResult {
        Err(sp_runtime::DispatchError::Other(
            "DerivedSponsorshipBenchmarkUnsupported",
        ))
    }
}

impl OnRegister for () {
    fn on_register(_: &AccountId32, _: &AccountId32, _: &Descriptor) -> DispatchResult {
        Ok(())
    }
}

#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct AccountRecord {
    pub descriptor: Descriptor,
    pub generation: u64,
    pub commitment: [u8; 32],
}

/// An in-memory authorization returned only after signature validation. The
/// extension carries it to preparation, which rechecks its state prerequisites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedProof {
    account: AccountId32,
    generation: u64,
    commitment: [u8; 32],
    next_commitment: [u8; 32],
    auto_register_descriptor: Option<Descriptor>,
}

impl ValidatedProof {
    /// True when this generation-0 proof will auto-register an off-curve rotating
    /// account atomically during transaction preparation.
    pub fn is_auto_register(&self) -> bool {
        self.auto_register_descriptor.is_some()
    }
}

#[frame_support::pallet]
#[allow(clippy::expect_used)] // FRAME-generated storage and metadata code.
pub mod pallet {
    use super::*;
    use frame_support::{pallet_prelude::*, transactional};
    use frame_system::pallet_prelude::*;

    #[pallet::config]
    pub trait Config:
        frame_system::Config<AccountId = AccountId32, RuntimeEvent: From<Event<Self>>>
    {
        type Currency: ReservableCurrency<AccountId32>;
        #[pallet::constant]
        type RegistrationDeposit: Get<BalanceOf<Self>>;
        #[pallet::constant]
        type MlDsaRegistrationDeposit: Get<BalanceOf<Self>>;
        #[pallet::constant]
        type DerivedRegistrationDeposit: Get<BalanceOf<Self>>;
        /// Master registration and authorization switch for all hashed and ML-DSA accounts.
        /// Permanent identity and authority protections survive disabling it.
        type Enabled: Get<bool>;
        type OnRegister: OnRegister;
        type WeightInfo: WeightInfo;
    }

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    /// Initial shared registration reserve, supplied by the stable metadata default.
    #[pallet::type_value]
    pub fn DefaultHashedAccountRegistrationDeposit<T: Config>() -> BalanceOf<T> {
        T::RegistrationDeposit::get()
    }

    /// Permanent reserve for each new classical, PQ, or protected derived account.
    /// Changes apply only to future registrations; existing reserves are unchanged.
    #[pallet::storage]
    pub type HashedAccountRegistrationDeposit<T: Config> =
        StorageValue<_, BalanceOf<T>, ValueQuery, DefaultHashedAccountRegistrationDeposit<T>>;

    /// Permanent even when the balance becomes zero; never reset on re-registration.
    #[pallet::storage]
    #[pallet::getter(fn accounts)]
    pub type Accounts<T: Config> = StorageMap<_, Blake2_128Concat, AccountId32, AccountRecord>;

    /// Native hashed-account EVM addresses resolve to the permanent account.
    #[pallet::storage]
    pub type EvmAliases<T: Config> = StorageMap<_, Blake2_128Concat, [u8; 20], AccountId32>;

    /// Separate storage preserves every v1 record's encoded representation.
    #[pallet::storage]
    #[pallet::getter(fn mldsa_accounts)]
    pub type MlDsaAccounts<T: Config> =
        StorageMap<_, Blake2_128Concat, AccountId32, MlDsaAccountRecord>;

    /// Immutable protection, including after a pure proxy is killed.
    #[pallet::storage]
    #[pallet::getter(fn derived_authorities)]
    pub type DerivedAuthorities<T: Config> =
        StorageMap<_, Blake2_128Concat, AccountId32, DerivedAuthorityRecord>;

    /// Stateless fixed PQ keys (`FixedMlDsa65`, `FixedFalcon512`, `FixedFalcon1024`) that have
    /// opted into creating protected derived accounts, recording their PQ security floor on-chain
    /// without converting them into registered rotating identities.
    #[pallet::storage]
    pub type StatelessPqAuthorities<T: Config> = StorageMap<_, Blake2_128Concat, AccountId32, ()>;

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        // Leave removed rotation-event indices 1 and 3 unused.
        #[codec(index = 0)]
        Registered {
            account: AccountId32,
            sponsor: AccountId32,
            deposit: BalanceOf<T>,
        },
        #[codec(index = 2)]
        RegisteredMlDsa {
            account: AccountId32,
            sponsor: AccountId32,
            deposit: BalanceOf<T>,
        },
        #[codec(index = 4)]
        DerivedProtected {
            account: AccountId32,
            sponsor: AccountId32,
            deposit: BalanceOf<T>,
        },
    }

    #[pallet::extra_constants]
    impl<T: Config> Pallet<T> {
        /// Supported ML-DSA profiles: registered rotating and registration-free fixed.
        #[pallet::constant_name(MldsaAccountProfiles)]
        pub fn mldsa_account_profiles() -> [u8; 2] {
            [
                subtensor_hashed::mldsa::ALGORITHM,
                subtensor_hashed::mldsa::FIXED_ALGORITHM,
            ]
        }

        /// Rotating and registration-free Falcon profiles, grouped by degree.
        #[pallet::constant_name(FalconAccountProfiles)]
        pub fn falcon_account_profiles() -> [u8; 4] {
            [
                subtensor_hashed::falcon::ALGORITHM_512,
                subtensor_hashed::falcon::FIXED_ALGORITHM_512,
                subtensor_hashed::falcon::ALGORITHM_1024,
                subtensor_hashed::falcon::FIXED_ALGORITHM_1024,
            ]
        }

        /// Signals that this runtime supports first-spend auto-registration for off-curve
        /// rotating hashed/PQ accounts. Pre-upgrade runtimes omit this constant.
        #[pallet::constant_name(OffCurveAutoRegister)]
        pub fn off_curve_auto_register() -> bool {
            true
        }
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Hashed account registration or authorization is disabled in this runtime.
        Disabled,
        /// The descriptor version, scheme, or initial commitment is unsupported.
        UnsupportedDescriptor,
        /// The derived account is already registered with a different descriptor.
        DescriptorMismatch,
        /// Register the hashed account before submitting its authorization proof.
        NotRegistered,
        /// The proof does not use the account's currently active key generation.
        WrongGeneration,
        /// The revealed public key does not match the active key commitment.
        WrongCommitment,
        /// The next commitment must obey the immutable account rotation policy.
        InvalidNextCommitment,
        /// The key generation counter cannot advance any further.
        GenerationExhausted,
        /// The signature does not authorize this account and complete transaction.
        InvalidSignature,
        /// Another account already owns the derived EVM alias.
        AliasCollision,
        /// A different permanent authentication kind already owns this identity.
        AuthenticationKindConflict,
        /// A derived descriptor is invalid or its dependencies are not protected.
        InvalidDerivedAuthority,
        /// The derived authority graph exceeds a deterministic runtime bound.
        DerivedAuthorityTooComplex,
        /// The current registration reserve exceeds the sponsor's approved maximum.
        RegistrationDepositTooHigh,
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Bind an account to its hidden initial key for the selected scheme.
        /// Anyone may sponsor the permanent deposit without gaining authority.
        /// Idempotent registration never changes an existing authorization.
        #[pallet::call_index(0)]
        #[pallet::weight((match descriptor {
            RegistrationDescriptor::Classical(_) => T::WeightInfo::register(),
            RegistrationDescriptor::MlDsa65(_) => T::WeightInfo::register_mldsa65(),
            RegistrationDescriptor::Falcon(_) => T::WeightInfo::register_falcon(),
        }).saturating_add(T::DbWeight::get().reads(1)))]
        #[transactional]
        pub fn register(
            origin: OriginFor<T>,
            descriptor: RegistrationDescriptor,
        ) -> DispatchResult {
            let sponsor = ensure_signed(origin)?;
            match descriptor {
                RegistrationDescriptor::Classical(descriptor) => {
                    Self::do_register_classical(&sponsor, descriptor)
                }
                RegistrationDescriptor::MlDsa65(descriptor) => {
                    ensure!(
                        subtensor_hashed::mldsa::is_account_profile(descriptor.algorithm),
                        Error::<T>::UnsupportedDescriptor
                    );
                    Self::do_register_mldsa(&sponsor, descriptor)
                }
                RegistrationDescriptor::Falcon(descriptor) => {
                    ensure!(
                        subtensor_hashed::falcon::is_account_profile(descriptor.algorithm),
                        Error::<T>::UnsupportedDescriptor
                    );
                    Self::do_register_mldsa(&sponsor, descriptor)
                }
            }
        }

        /// Check a recipient's registration without reserving funds or creating
        /// an account. An atomic payment must fail if a reorg removed its setup.
        #[pallet::call_index(1)]
        #[pallet::weight(match descriptor {
            RegistrationDescriptor::Classical(_) => T::WeightInfo::check_registered(),
            RegistrationDescriptor::MlDsa65(_) => T::WeightInfo::check_registered_mldsa65(),
            RegistrationDescriptor::Falcon(_) => T::WeightInfo::check_registered_falcon(),
        })]
        pub fn check_registered(
            origin: OriginFor<T>,
            descriptor: RegistrationDescriptor,
        ) -> DispatchResult {
            ensure_signed(origin)?;
            match descriptor {
                RegistrationDescriptor::Classical(descriptor) => {
                    Self::do_check_registered_classical(descriptor)
                }
                RegistrationDescriptor::MlDsa65(descriptor) => {
                    ensure!(
                        subtensor_hashed::mldsa::is_account_profile(descriptor.algorithm),
                        Error::<T>::UnsupportedDescriptor
                    );
                    Self::do_check_registered_mldsa65(descriptor)
                }
                RegistrationDescriptor::Falcon(descriptor) => {
                    ensure!(
                        subtensor_hashed::falcon::is_account_profile(descriptor.algorithm),
                        Error::<T>::UnsupportedDescriptor
                    );
                    Self::do_check_registered_mldsa65(descriptor)
                }
            }
        }

        #[pallet::call_index(2)]
        #[pallet::weight(T::WeightInfo::register_derived().saturating_add(T::DbWeight::get().reads(1)))]
        #[transactional]
        pub fn register_derived(
            origin: OriginFor<T>,
            descriptor: DerivedDescriptor,
        ) -> DispatchResult {
            let sponsor = ensure_signed(origin)?;
            Self::register_derived_with_sponsor(&sponsor, descriptor)
        }

        /// Register through the derived account's own authority while an
        /// explicitly consenting outer signer pays the permanent deposit.
        #[pallet::call_index(3)]
        #[pallet::weight(T::WeightInfo::register_derived_sponsored().saturating_add(T::DbWeight::get().reads(1)))]
        #[transactional]
        pub fn register_derived_sponsored(
            origin: OriginFor<T>,
            descriptor: DerivedDescriptor,
            deposit_payer: AccountId32,
        ) -> DispatchResult {
            let owner = ensure_signed(origin)?;
            ensure!(
                owner == descriptor.account_id(),
                Error::<T>::InvalidDerivedAuthority
            );
            Self::register_derived_with_authorization(&owner, &deposit_payer, descriptor)
        }

        #[pallet::call_index(4)]
        #[pallet::weight(T::WeightInfo::check_derived())]
        pub fn check_derived(
            origin: OriginFor<T>,
            descriptor: DerivedDescriptor,
        ) -> DispatchResult {
            ensure_signed(origin)?;
            let account = descriptor.account_id();
            ensure!(T::Enabled::get(), Error::<T>::Disabled);
            let record = DerivedAuthorities::<T>::get(account).ok_or(Error::<T>::NotRegistered)?;
            ensure!(
                record.descriptor == descriptor,
                Error::<T>::DescriptorMismatch
            );
            Ok(())
        }

        /// Reject an atomic registration batch if its approved reserve is stale.
        /// This read-only guard remains available while registration is disabled.
        #[pallet::call_index(5)]
        #[pallet::weight(T::WeightInfo::check_registration_deposit().saturating_add(T::DbWeight::get().reads(1)))]
        pub fn check_registration_deposit(
            origin: OriginFor<T>,
            max_deposit: BalanceOf<T>,
        ) -> DispatchResult {
            ensure_signed(origin)?;
            let deposit = HashedAccountRegistrationDeposit::<T>::get();
            ensure!(
                deposit <= max_deposit,
                Error::<T>::RegistrationDepositTooHigh
            );
            Ok(())
        }
    }

    impl<T: Config> Pallet<T> {
        fn do_register_classical(sponsor: &AccountId32, descriptor: Descriptor) -> DispatchResult {
            ensure!(T::Enabled::get(), Error::<T>::Disabled);
            ensure!(descriptor.is_supported(), Error::<T>::UnsupportedDescriptor);
            let account = AccountId32::new(subtensor_hashed::account_id(&descriptor));
            if let Some(record) = Accounts::<T>::get(&account) {
                ensure!(
                    record.descriptor == descriptor,
                    Error::<T>::DescriptorMismatch
                );
                return Ok(());
            }
            ensure!(
                !MlDsaAccounts::<T>::contains_key(&account)
                    && !DerivedAuthorities::<T>::contains_key(&account),
                Error::<T>::AuthenticationKindConflict
            );
            let alias = Self::evm_alias(&account);
            ensure!(
                EvmAliases::<T>::get(alias).is_none_or(|existing| existing == account),
                Error::<T>::AliasCollision
            );
            T::OnRegister::on_register(&account, sponsor, &descriptor)?;
            let deposit = HashedAccountRegistrationDeposit::<T>::get();
            T::Currency::reserve(sponsor, deposit)?;
            frame_system::Pallet::<T>::inc_providers(&account);
            // Keep the EVM-visible account nonce nonzero (EOA, never CREATE
            // destination); key generation remains independent of that nonce.
            if frame_system::Pallet::<T>::account_nonce(&account) == Default::default() {
                frame_system::Pallet::<T>::inc_account_nonce(&account);
            }
            Accounts::<T>::insert(
                &account,
                AccountRecord {
                    descriptor,
                    generation: 0,
                    commitment: descriptor.initial_commitment,
                },
            );
            EvmAliases::<T>::insert(alias, &account);
            Self::deposit_event(Event::Registered {
                account,
                sponsor: sponsor.clone(),
                deposit,
            });
            Ok(())
        }

        fn do_check_registered_classical(descriptor: Descriptor) -> DispatchResult {
            ensure!(T::Enabled::get(), Error::<T>::Disabled);
            ensure!(descriptor.is_supported(), Error::<T>::UnsupportedDescriptor);
            let account = AccountId32::new(subtensor_hashed::account_id(&descriptor));
            let record = Accounts::<T>::get(account).ok_or(Error::<T>::NotRegistered)?;
            ensure!(
                record.descriptor == descriptor,
                Error::<T>::DescriptorMismatch
            );
            Ok(())
        }

        fn do_check_registered_mldsa65(
            descriptor: subtensor_hashed::mldsa::Descriptor,
        ) -> DispatchResult {
            ensure!(T::Enabled::get(), Error::<T>::Disabled);
            ensure!(descriptor.is_supported(), Error::<T>::UnsupportedDescriptor);
            let account = AccountId32::new(subtensor_hashed::mldsa::account_id(&descriptor));
            let record = MlDsaAccounts::<T>::get(account).ok_or(Error::<T>::NotRegistered)?;
            ensure!(
                record.descriptor == descriptor,
                Error::<T>::DescriptorMismatch
            );
            Ok(())
        }

        pub fn evm_alias(account: &AccountId32) -> [u8; 20] {
            let bytes: &[u8; 32] = account.as_ref();
            let mut alias = [0; 20];
            for (target, source) in alias.iter_mut().zip(bytes.iter()) {
                *target = *source;
            }
            alias
        }

        pub fn is_registered(account: &AccountId32) -> bool {
            Accounts::<T>::contains_key(account)
        }

        /// Read-only transaction validation. This never advances the key.
        /// Check the already authenticated v4 signer against the hidden commitment.
        pub fn check_authorization(
            account: &AccountId32,
            scheme: Scheme,
            public_key: &[u8; 32],
            generation: u64,
            next_commitment: [u8; 32],
        ) -> Result<ValidatedProof, DispatchError> {
            Self::check_authorization_with_override(
                account,
                scheme,
                public_key,
                generation,
                next_commitment,
                false,
            )
        }

        /// Same as [`Self::check_authorization`], optionally permitting an active Sudo call
        /// when `T::Enabled` is `false` so a rotating Sudo key can never brick itself.
        pub fn check_authorization_with_override(
            account: &AccountId32,
            scheme: Scheme,
            public_key: &[u8; 32],
            generation: u64,
            next_commitment: [u8; 32],
            allow_when_disabled: bool,
        ) -> Result<ValidatedProof, DispatchError> {
            Self::check_authorization_with_mode(
                account,
                scheme,
                public_key,
                generation,
                next_commitment,
                SudoOverrideMode::from_bool(allow_when_disabled),
            )
        }

        /// Same as [`Self::check_authorization`], applying granular [`SudoOverrideMode`].
        ///
        /// For unregistered accounts whose 32-byte `AccountId` strictly satisfies
        /// `rejects_legacy_public_keys`, validates generation-0 auto-registration against
        /// the reconstructed immutable descriptor so no separate `register` call is required.
        /// `SudoOverrideMode::DisabledPauseOnly` NEVER permits zero-deposit or unregistered
        /// bypasses (it only lifts `!T::Enabled` for already-registered accounts).
        pub fn check_authorization_with_mode(
            account: &AccountId32,
            scheme: Scheme,
            public_key: &[u8; 32],
            generation: u64,
            next_commitment: [u8; 32],
            mode: SudoOverrideMode,
        ) -> Result<ValidatedProof, DispatchError> {
            ensure!(
                mode.allows_disabled_pause() || T::Enabled::get(),
                Error::<T>::Disabled
            );
            let commitment = subtensor_hashed::key_commitment(scheme, public_key);
            if let Some(record) = Accounts::<T>::get(account) {
                ensure!(
                    record.descriptor.is_supported() && record.descriptor.scheme == scheme,
                    Error::<T>::UnsupportedDescriptor
                );
                ensure!(
                    record.generation != u64::MAX,
                    Error::<T>::GenerationExhausted
                );
                ensure!(record.generation == generation, Error::<T>::WrongGeneration);
                ensure!(record.commitment == commitment, Error::<T>::WrongCommitment);
                ensure!(
                    next_commitment != [0; 32] && next_commitment != record.commitment,
                    Error::<T>::InvalidNextCommitment
                );
                return Ok(ValidatedProof {
                    account: account.clone(),
                    generation,
                    commitment: record.commitment,
                    next_commitment,
                    auto_register_descriptor: None,
                });
            }

            // Unregistered rotating V1 account: allow zero-registration generation-0 auto-register
            // ONLY when the account ID is strictly off-curve (never a classical Sr25519/Ed25519 PK),
            // or under `SudoOverrideMode::Full` (executing Sudo). `DisabledPauseOnly` MUST NOT
            // bypass `!T::Enabled`, deposit reserve, or `rejects_legacy_public_keys`.
            let full_override = mode.is_full();
            ensure!(full_override || T::Enabled::get(), Error::<T>::Disabled);
            ensure!(generation == 0, Error::<T>::NotRegistered);
            if !full_override {
                let deposit = HashedAccountRegistrationDeposit::<T>::get();
                ensure!(
                    T::Currency::can_reserve(account, deposit),
                    Error::<T>::NotRegistered
                );
            }
            ensure!(
                full_override
                    || subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()),
                Error::<T>::NotRegistered
            );
            Self::check_new_kind(account)?;
            let descriptor = Descriptor {
                version: subtensor_hashed::VERSION,
                scheme,
                initial_commitment: commitment,
            };
            ensure!(descriptor.is_supported(), Error::<T>::UnsupportedDescriptor);
            ensure!(
                AccountId32::new(subtensor_hashed::account_id(&descriptor)) == *account,
                Error::<T>::WrongCommitment
            );
            ensure!(
                next_commitment != [0; 32] && next_commitment != commitment,
                Error::<T>::InvalidNextCommitment
            );
            T::OnRegister::can_auto_register(account, false, Some(scheme))?;
            Ok(ValidatedProof {
                account: account.clone(),
                generation: 0,
                commitment,
                next_commitment,
                auto_register_descriptor: Some(descriptor),
            })
        }

        /// Called by the authorization extension in `prepare`, after all
        /// validation succeeds and before dispatch. The advance must remain
        /// consumed if the inner call fails. Never call from the inner call's
        /// transactional scope, and never roll it back in post-dispatch.
        pub fn advance(validated: &ValidatedProof) -> DispatchResult {
            Self::advance_with_override(validated, false)
        }

        /// Same as [`Self::advance`], optionally permitting an active Sudo call when
        /// `T::Enabled` is `false`.
        pub fn advance_with_override(
            validated: &ValidatedProof,
            allow_when_disabled: bool,
        ) -> DispatchResult {
            Self::advance_with_mode(validated, SudoOverrideMode::from_bool(allow_when_disabled))
        }

        /// Same as [`Self::advance`], applying granular [`SudoOverrideMode`].
        pub fn advance_with_mode(
            validated: &ValidatedProof,
            mode: SudoOverrideMode,
        ) -> DispatchResult {
            ensure!(
                mode.allows_disabled_pause() || T::Enabled::get(),
                Error::<T>::Disabled
            );
            if let Some(descriptor) = validated.auto_register_descriptor {
                let full_override = mode.is_full();
                ensure!(full_override || T::Enabled::get(), Error::<T>::Disabled);
                ensure!(validated.generation == 0, Error::<T>::WrongGeneration);
                return frame_support::storage::with_transaction(|| {
                    let result = (|| -> DispatchResult {
                        Self::check_new_kind(&validated.account)?;
                        let deposit = if full_override {
                            Default::default()
                        } else {
                            let deposit = HashedAccountRegistrationDeposit::<T>::get();
                            T::Currency::reserve(&validated.account, deposit)?;
                            deposit
                        };
                        T::OnRegister::on_auto_register(
                            &validated.account,
                            false,
                            Some(descriptor.scheme),
                        )?;
                        // Do not bump `account_nonce` here: `CheckNonce::prepare` immediately
                        // validates and increments the nonce from 0 -> 1 in this same extrinsic.
                        frame_system::Pallet::<T>::inc_providers(&validated.account);
                        EvmAliases::<T>::insert(
                            Self::evm_alias(&validated.account),
                            &validated.account,
                        );
                        Accounts::<T>::insert(
                            &validated.account,
                            AccountRecord {
                                descriptor,
                                generation: 1,
                                commitment: validated.next_commitment,
                            },
                        );
                        Self::deposit_event(Event::Registered {
                            account: validated.account.clone(),
                            sponsor: validated.account.clone(),
                            deposit,
                        });
                        Ok(())
                    })();
                    match result {
                        Ok(()) => frame_support::storage::TransactionOutcome::Commit(Ok(())),
                        Err(err) => frame_support::storage::TransactionOutcome::Rollback(Err(err)),
                    }
                });
            }
            let generation = validated
                .generation
                .checked_add(1)
                .ok_or(Error::<T>::GenerationExhausted)?;
            Accounts::<T>::try_mutate(&validated.account, |maybe_record| -> DispatchResult {
                let record = maybe_record.as_mut().ok_or(Error::<T>::NotRegistered)?;
                ensure!(
                    record.generation == validated.generation,
                    Error::<T>::WrongGeneration
                );
                ensure!(
                    record.commitment == validated.commitment,
                    Error::<T>::WrongCommitment
                );
                record.generation = generation;
                record.commitment = validated.next_commitment;
                Ok(())
            })?;
            Ok(())
        }

        /// Atomically auto-register a generation-0 off-curve rotating consensus authority with
        /// zero deposit during a root authority swap/schedule (`AdminUtils::swap_authorities` /
        /// `AdminUtils::schedule_grandpa_change`).
        ///
        /// Rejects on-curve accounts (which must be explicitly registered first), non-rotating
        /// descriptors, and accounts already registered under any hashed/derived/classical kind.
        pub fn auto_register_off_curve_consensus_authority(
            descriptor: &RegistrationDescriptor,
        ) -> DispatchResult {
            match descriptor {
                RegistrationDescriptor::Classical(d) => {
                    ensure!(d.is_supported(), Error::<T>::UnsupportedDescriptor);
                    let account = AccountId32::new(subtensor_hashed::account_id(d));
                    ensure!(
                        subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()),
                        Error::<T>::NotRegistered
                    );
                    frame_support::storage::with_transaction(|| {
                        let result = (|| -> DispatchResult {
                            Self::check_new_kind(&account)?;
                            T::OnRegister::on_auto_register(&account, false, Some(d.scheme))?;
                            frame_system::Pallet::<T>::inc_providers(&account);
                            EvmAliases::<T>::insert(Self::evm_alias(&account), &account);
                            Accounts::<T>::insert(
                                &account,
                                AccountRecord {
                                    descriptor: *d,
                                    generation: 0,
                                    commitment: d.initial_commitment,
                                },
                            );
                            Self::deposit_event(Event::Registered {
                                account: account.clone(),
                                sponsor: account,
                                deposit: Default::default(),
                            });
                            Ok(())
                        })();
                        match result {
                            Ok(()) => frame_support::storage::TransactionOutcome::Commit(Ok(())),
                            Err(err) => {
                                frame_support::storage::TransactionOutcome::Rollback(Err(err))
                            }
                        }
                    })
                }
                RegistrationDescriptor::MlDsa65(d) | RegistrationDescriptor::Falcon(d) => {
                    ensure!(
                        d.is_supported() && d.is_rotating(),
                        Error::<T>::UnsupportedDescriptor
                    );
                    let account = AccountId32::new(subtensor_hashed::mldsa::account_id(d));
                    ensure!(
                        subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()),
                        Error::<T>::NotRegistered
                    );
                    frame_support::storage::with_transaction(|| {
                        let result = (|| -> DispatchResult {
                            Self::check_new_kind(&account)?;
                            T::OnRegister::on_auto_register(&account, true, None)?;
                            frame_system::Pallet::<T>::inc_providers(&account);
                            EvmAliases::<T>::insert(Self::evm_alias(&account), &account);
                            MlDsaAccounts::<T>::insert(
                                &account,
                                MlDsaAccountRecord {
                                    descriptor: *d,
                                    generation: 0,
                                    commitment: d.initial_commitment,
                                },
                            );
                            Self::deposit_event(Event::RegisteredMlDsa {
                                account: account.clone(),
                                sponsor: account,
                                deposit: Default::default(),
                            });
                            Ok(())
                        })();
                        match result {
                            Ok(()) => frame_support::storage::TransactionOutcome::Commit(Ok(())),
                            Err(err) => {
                                frame_support::storage::TransactionOutcome::Rollback(Err(err))
                            }
                        }
                    })
                }
            }
        }
    }
}
