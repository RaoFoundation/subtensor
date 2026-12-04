//! Unified FRAME pallet supporting Bittensor's **existing** 10 wallet key types directly inside
//! `pallet-aura` and `pallet-grandpa`.
//!
//! - `Aura::Authorities` and `Grandpa::Authorities` remain the single source of truth; EVERY
//!   existing Bittensor key type (classical `Sr25519`/`Ed25519`, fixed quantum `ML-DSA-65`/
//!   `Falcon-512`/`Falcon-1024`, and rotating `Sr25519`/`Ed25519`/`ML-DSA-65`/`Falcon-512`/
//!   `Falcon-1024`) swaps one at a time or in batch through the existing
//!   `AdminUtils::swap_authorities` and `AdminUtils::schedule_grandpa_change` extrinsics using
//!   standard 32-byte SS58 addresses — with zero new key types and zero separate consensus
//!   registration call.
//! - Existing fixed quantum wallets (`ML-DSA-65`, `Falcon-512`, `Falcon-1024`) are 100% off-curve
//!   (`rejects_legacy_public_keys`) and stay completely stateless.
//! - Off-curve rotating wallets auto-register on first use (first Aura block in `on_initialize`,
//!   or generation-0 GRANDPA voting + first generation advance via
//!   `advance_grandpa_key_generation`).
//! - On-curve rotating wallets already registered in `pallet-hashed-accounts` (`HashedAccounts`)
//!   are automatically recognized through [`HashedAccountBridge`] using their exact existing
//!   [`RegistrationDescriptor`] — with independent Aura/GRANDPA generation counters so block
//!   signing and finality voting never desync transaction signing.
//! - While all active authorities remain classical `Sr25519`/`Ed25519`, runtime behavior is 100%
//!   identical to legacy chains so the runtime upgrade can land safely ahead of node upgrades.
//!
//! # Security Model & Key Separation
//!
//! Because Aura, GRANDPA, and wallet transactions share the same 10 Bittensor wallet formats and
//! per-generation derivation stream:
//! - Validator hosts **MUST** use dedicated, **unfunded** session wallets (separate mnemonics for
//!   Aura and GRANDPA, generated via `pqConsensus_rotateKeys` or two distinct `node-subtensor key
//!   generate` calls) and **MUST NEVER** import funded spending wallets or Sudo wallets into
//!   `pq-keystore`.
//! - Operators **MUST** bind a separate cold/hardware wallet via
//!   [`Pallet::set_validator_controller`] (`ValidatorControllers`) so Aura block fee tips and
//!   key-rotation authority stay off validator hosts.
//! - Especially for `RotatingSr25519` and `RotatingEd25519`, consensus signing reveals
//!   generation public keys `pk_0 .. pk_k` on-chain; reusing a transaction wallet's seed for
//!   consensus breaks its hidden-public-key quantum protection for future transactions.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{pallet_prelude::*, traits::FindAuthor};
use frame_system::pallet_prelude::*;
use scale_info::TypeInfo;
use sp_runtime::{ConsensusEngineId, DigestItem};
use subtensor_pq_consensus::{
    AuraAuthorityEntry, AuthorityIdHash, AuthorityRecord, AuthorityWeight, ConsensusKeyProfile,
    ConsensusRole, GrandpaAuthorityEntry, PQ_AURA_ENGINE_ID, PQ_GRANDPA_ENGINE_ID, PqAuraPreDigest,
    PqGrandpaConsensusLog, PqGrandpaEquivocationProof, ProofOfPossession, RegistrationDescriptor,
    RoundNumber, SetId, authority_set_entry_root, descriptor_account_id,
    descriptor_initial_commitment, descriptor_is_off_curve, descriptor_is_valid,
    descriptor_profile, is_valid_commitment, key_commitment, registration_descriptor_from_parts,
    rejects_legacy_public_keys, verify_grandpa_equivocation_entry, verify_pop,
};

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

pub mod weights;
pub use pallet::*;
pub use weights::WeightInfo;

/// Number of past unified GRANDPA authority sets whose per-authority entries are retained in
/// [`GrandpaHistoricalSets`] so equivocation proofs remain verifiable across key rotations
/// and set transitions.
pub const MAX_HISTORICAL_GRANDPA_SETS: u64 = 16;

/// Bridge between `pallet-pq-consensus` and the runtime's `pallet-aura` storage.
pub trait AuraBridge {
    /// Active ordered 32-byte Aura authority IDs (`pallet_aura::Authorities`).
    fn authorities() -> Vec<AuthorityIdHash>;
    /// Current Aura slot (`pallet_aura::CurrentSlot`).
    fn current_slot() -> u64;
    /// Synchronize `pallet_aura::CurrentSlot` when a `PQAU` block executes.
    fn set_current_slot(slot: u64);
    /// Extract a classical `AURA` pre-runtime slot from the current block header digests.
    fn classical_slot_from_digests() -> Option<u64>;
    /// Replace `pallet_aura::Authorities` and emit `AURA` consensus change log.
    fn change_authorities(authorities: Vec<AuthorityIdHash>) -> DispatchResult;
}

/// Bridge between `pallet-pq-consensus` and the runtime's `pallet-grandpa` storage.
pub trait GrandpaBridge<BlockNumber> {
    /// Active `(authority_id, weight)` pairs (`pallet_grandpa::Authorities`).
    fn authorities() -> Vec<(AuthorityIdHash, AuthorityWeight)>;
    /// Current monotonic `set_id` (`pallet_grandpa::CurrentSetId`).
    fn current_set_id() -> SetId;
    /// Whether `pallet_grandpa::PendingChange` currently exists.
    fn has_pending_change() -> bool;
    /// Schedule an immediate (`delay = 0`) authority change in `pallet-grandpa`, increment
    /// `CurrentSetId`, and return the new `set_id`.
    fn schedule_immediate_change(
        next_authorities: Vec<(AuthorityIdHash, AuthorityWeight)>,
    ) -> Result<SetId, DispatchError>;
    /// Directly set active GRANDPA authorities for runtime benchmarks without leaving a pending change.
    #[cfg(feature = "runtime-benchmarks")]
    fn set_authorities_for_benchmark(authorities: Vec<(AuthorityIdHash, AuthorityWeight)>);
}

/// Read-only bridge to `pallet-hashed-accounts` so existing rotating wallets (including on-curve
/// rotating wallets registered via `HashedAccounts::register`) are recognized automatically by
/// Aura and GRANDPA without any separate consensus registration call.
pub trait HashedAccountBridge {
    fn registered_descriptor(id: &AuthorityIdHash) -> Option<RegistrationDescriptor>;
}

impl HashedAccountBridge for () {
    fn registered_descriptor(_id: &AuthorityIdHash) -> Option<RegistrationDescriptor> {
        None
    }
}

/// Transient per-block record staged when a GRANDPA authority change is scheduled, enacted
/// atomically in `on_finalize` immediately after `pallet-grandpa::on_finalize` writes the new
/// authority set.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PendingGrandpaEnactmentRecord<BlockNumber> {
    pub next_set_id: SetId,
    pub forced_median: Option<BlockNumber>,
    pub staged_record_update: Option<(AuthorityIdHash, AuthorityRecord)>,
    pub removed_record_id: Option<AuthorityIdHash>,
}

#[allow(clippy::expect_used)]
#[frame_support::pallet]
pub mod pallet {
    use super::*;

    #[pallet::config]
    pub trait Config: frame_system::Config {
        #[allow(deprecated)]
        type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;

        /// Maximum number of authorities supported by the runtime's Aura/GRANDPA sets.
        #[pallet::constant]
        type MaxAuthorities: Get<u32>;

        /// Bridge to `pallet-aura` storage (`Authorities` and `CurrentSlot`).
        type AuraBridge: AuraBridge;

        /// Bridge to `pallet-grandpa` storage (`Authorities`, `CurrentSetId`, `PendingChange`).
        type GrandpaBridge: GrandpaBridge<BlockNumberFor<Self>>;

        /// Read-only lookup into `pallet-hashed-accounts` for registered rotating wallets.
        type HashedAccountBridge: HashedAccountBridge;

        type WeightInfo: WeightInfo;
    }

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    /// Latches `true` once any non-classical (stateless fixed PQ or rotating wallet) authority
    /// is enacted in `Grandpa::Authorities`. Remains `false` on pure classical networks.
    #[pallet::storage]
    pub type UnifiedGrandpaActive<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// Per-authority state for materialized rotating (or controller-rotated fixed PQ) Aura keys.
    #[pallet::storage]
    pub type AuraRecords<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, AuthorityRecord, OptionQuery>;

    /// Per-authority state for materialized rotating (or controller-rotated fixed PQ) GRANDPA keys.
    #[pallet::storage]
    pub type GrandpaRecords<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, AuthorityRecord, OptionQuery>;

    /// Canonical 32-byte Merkle root over the active unified GRANDPA authority set.
    #[pallet::storage]
    pub type GrandpaPkMerkleRoot<T: Config> = StorageValue<_, [u8; 32], ValueQuery>;

    /// Transient per-block hook consumed in `on_finalize` after `pallet-grandpa::on_finalize`.
    #[pallet::storage]
    pub type PendingGrandpaEnactment<T: Config> =
        StorageValue<_, PendingGrandpaEnactmentRecord<BlockNumberFor<T>>, OptionQuery>;

    /// Optional wallet controller account authorized to rotate/advance a validator's keys and
    /// receive Aura block fee tips (supports all 10 Bittensor wallet types).
    #[pallet::storage]
    pub type ValidatorControllers<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, T::AccountId, OptionQuery>;

    /// Prevents duplicate equivocation reports for the same `(set_id, authority_id)` (pruned in
    /// `on_finalize` alongside expired `GrandpaHistoricalSets`).
    #[pallet::storage]
    pub type ReportedEquivocations<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        SetId,
        Blake2_128Concat,
        AuthorityIdHash,
        (),
        OptionQuery,
    >;

    /// Historical per-`set_id` GRANDPA authority entries retained for the last
    /// [`MAX_HISTORICAL_GRANDPA_SETS`] authority sets so equivocation proofs across classical,
    /// stateless fixed PQ, and rotating wallet keys remain verifiable across transitions.
    #[pallet::storage]
    pub type GrandpaHistoricalSets<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        SetId,
        Blake2_128Concat,
        AuthorityIdHash,
        GrandpaAuthorityEntry,
        OptionQuery,
    >;

    #[pallet::genesis_config]
    #[derive(frame_support::DefaultNoBound)]
    pub struct GenesisConfig<T: Config> {
        #[serde(skip)]
        pub _marker: core::marker::PhantomData<T>,
    }

    #[pallet::genesis_build]
    impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
        fn build(&self) {
            let grandpa_auths = T::GrandpaBridge::authorities();
            if !grandpa_auths.is_empty() {
                let entries = Pallet::<T>::resolve_grandpa_entries(&grandpa_auths);
                if entries.iter().any(|(e, _)| !e.is_classical()) {
                    let set_id = T::GrandpaBridge::current_set_id();
                    let root = authority_set_entry_root(&entries);
                    UnifiedGrandpaActive::<T>::put(true);
                    GrandpaPkMerkleRoot::<T>::put(root);
                    for (entry, _) in entries {
                        GrandpaHistoricalSets::<T>::insert(set_id, entry.authority_id(), entry);
                    }
                }
            }
        }
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// Rotating wallet key was automatically materialized in consensus storage upon first use.
        ConsensusKeyRegistered {
            role: ConsensusRole,
            authority_id: AuthorityIdHash,
            profile: ConsensusKeyProfile,
        },
        /// Rotating Aura authority advanced its key generation on block production.
        PqAuraKeyRotated {
            authority_id: AuthorityIdHash,
            new_generation: u64,
        },
        /// Unified mixed/PQ GRANDPA authority change enacted at `set_id`.
        PqGrandpaChangeEnacted {
            set_id: SetId,
            count: u32,
            pk_merkle_root: [u8; 32],
        },
        /// Validator controller wallet bound to an authority ID.
        ValidatorControllerSet {
            authority_id: AuthorityIdHash,
            controller: T::AccountId,
        },
        /// Rotating GRANDPA authority scheduled advancement to its next committed key generation.
        PqGrandpaKeyGenerationAdvanced {
            authority_id: AuthorityIdHash,
            new_generation: u64,
            next_set_id: SetId,
        },
        /// Validator controller rotated a consensus key to a new existing wallet descriptor.
        ConsensusKeyRotatedByController {
            role: ConsensusRole,
            old_authority_id: AuthorityIdHash,
            new_authority_id: AuthorityIdHash,
            profile: ConsensusKeyProfile,
        },
        /// Valid unified GRANDPA equivocation verified and recorded on-chain.
        PqGrandpaEquivocationReported {
            set_id: SetId,
            round: RoundNumber,
            authority_id: AuthorityIdHash,
        },
        /// Equivocating GRANDPA authority scheduled for immediate removal.
        PqGrandpaOffenderRemoved {
            authority_id: AuthorityIdHash,
            set_id: SetId,
            next_set_id: SetId,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Authority set must be non-empty.
        EmptyAuthorities,
        /// Duplicate authority ID inside the submitted set.
        DuplicateAuthority,
        /// Invalid wallet descriptor version, profile, zero commitment, or invalid stateless ID.
        InvalidDescriptor,
        /// Public key length, encoding, or commitment binding is invalid for the profile.
        InvalidPublicKey,
        /// Rotating GRANDPA advancement requires a distinct valid `next_commitment`.
        InvalidNextCommitment,
        /// GRANDPA authority voting weight must be nonzero.
        ZeroAuthorityWeight,
        /// A GRANDPA authority change is already pending in this block.
        GrandpaChangePending,
        /// Arithmetic overflow on set ID or key generation.
        CounterOverflow,
        /// Authority ID is not registered or present in the active set.
        UnknownAuthority,
        /// Caller is not the registered controller for this authority.
        NotController,
        /// Only rotating wallet profiles support `advance_grandpa_key_generation`.
        NotRotatingProfile,
        /// Proof of Possession failed verification or did not match expected generation/commitment.
        InvalidProofOfPossession,
        /// Equivocation proof failed verification.
        InvalidEquivocationProof,
        /// Equivocation for `(set_id, authority_id)` was already reported.
        DuplicateEquivocationReport,
        /// Consensus key with this authority ID already exists in the active set or registry.
        AuthorityAlreadyExists,
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
            let maybe_pq = Self::extract_pq_aura_pre_digest();
            let maybe_classical = T::AuraBridge::classical_slot_from_digests();

            assert!(
                !(maybe_pq.is_some() && maybe_classical.is_some()),
                "Block must not carry both classical AURA and PQAU pre-runtime digests"
            );

            // Classical AURA block: forbid classical sealing on any slot belonging to a
            // registered rotating, HashedAccounts-registered, or off-curve PQ/rotating authority.
            if let Some(classical_slot) = maybe_classical {
                let authorities = T::AuraBridge::authorities();
                if let Some(len_u64) = u64::try_from(authorities.len()).ok().filter(|&l| l > 0)
                    && let Some(idx) = classical_slot
                        .checked_rem(len_u64)
                        .and_then(|r| usize::try_from(r).ok())
                    && let Some(expected_id) = authorities.get(idx)
                {
                    assert!(
                        !Self::requires_pq_aura(expected_id),
                        "Classical AURA pre-digest forbidden for PQ/rotating authority at slot {}",
                        classical_slot
                    );
                }
                return T::DbWeight::get().reads(4);
            }

            let Some(pre) = maybe_pq else {
                return T::DbWeight::get().reads(1);
            };

            let prev_slot = T::AuraBridge::current_slot();
            assert!(
                pre.slot > prev_slot,
                "PQ Aura pre-digest slot {} must be strictly greater than previous slot {}",
                pre.slot,
                prev_slot
            );
            T::AuraBridge::set_current_slot(pre.slot);

            let authorities = T::AuraBridge::authorities();
            assert!(
                !authorities.is_empty(),
                "Aura authority set must be non-empty for PQ Aura block"
            );
            let Some(rem) = pre.slot.checked_rem(authorities.len() as u64) else {
                panic!("Aura authority count must be non-zero");
            };
            let idx = rem as usize;
            let expected_id = authorities.get(idx).copied();
            assert!(
                expected_id == Some(pre.authority_id),
                "PQ Aura pre-digest authority mismatch at slot {}",
                pre.slot
            );

            if let Some(mut record) = AuraRecords::<T>::get(pre.authority_id) {
                let Some(record_profile) = descriptor_profile(&record.descriptor) else {
                    panic!("Corrupt stored Aura authority descriptor");
                };
                assert!(
                    pre.profile == record_profile && pre.initial_commitment.is_none(),
                    "Registered PQ Aura pre-digest profile/initial_commitment mismatch"
                );
                if record_profile.is_rotating() {
                    assert!(
                        record.generation == pre.generation,
                        "PQ Aura pre-digest generation {} does not match on-chain generation {}",
                        pre.generation,
                        record.generation
                    );
                    let Some(next_comm) = pre.next_commitment else {
                        panic!("rotating PQ Aura pre-digest missing next_commitment");
                    };
                    assert!(
                        is_valid_commitment(pre.profile, &next_comm)
                            && next_comm != record.current_commitment,
                        "rotating PQ Aura pre-digest has invalid next_commitment"
                    );
                    let Some(next_gen) = record.generation.checked_add(1) else {
                        panic!("rotating PQ Aura key generation overflow");
                    };
                    record.generation = next_gen;
                    record.current_commitment = next_comm;
                    record.active_public_key = None;
                    AuraRecords::<T>::insert(pre.authority_id, record);
                    Self::deposit_event(Event::PqAuraKeyRotated {
                        authority_id: pre.authority_id,
                        new_generation: next_gen,
                    });
                    return T::DbWeight::get().reads_writes(4, 2);
                }
                assert!(
                    pre.generation == 0 && pre.next_commitment.is_none(),
                    "registered fixed PQ Aura pre-digest must use generation 0 with no next_commitment"
                );
                return T::DbWeight::get().reads_writes(4, 1);
            }

            // Check `rejects_legacy_public_keys` BEFORE `HashedAccountBridge` so off-curve
            // wallets remain invariant (`UnregisteredOffCurve` until `AuraRecords` materializes)
            // regardless of whether `HashedAccounts` also registered the wallet, while
            // `HashedAccountBridge` applies strictly to on-curve registered rotating wallets.
            if rejects_legacy_public_keys(&pre.authority_id) {
                assert!(
                    !pre.profile.is_classical() && pre.generation == 0,
                    "Unregistered PQ Aura pre-digest must use a non-classical profile at generation 0"
                );
                if pre.profile.is_rotating() {
                    let Some(comm0) = pre.initial_commitment else {
                        panic!(
                            "unregistered rotating PQ Aura pre-digest missing initial_commitment"
                        );
                    };
                    let Some(next_comm) = pre.next_commitment else {
                        panic!("unregistered rotating PQ Aura pre-digest missing next_commitment");
                    };
                    assert!(
                        is_valid_commitment(pre.profile, &comm0)
                            && is_valid_commitment(pre.profile, &next_comm)
                            && next_comm != comm0,
                        "unregistered rotating PQ Aura pre-digest has invalid commitments"
                    );
                    let Some(descriptor) = registration_descriptor_from_parts(pre.profile, comm0)
                    else {
                        panic!(
                            "unregistered rotating PQ Aura initial_commitment invalid for profile"
                        );
                    };
                    assert!(
                        descriptor_is_valid(&descriptor)
                            && descriptor_account_id(&descriptor) == pre.authority_id,
                        "unregistered rotating PQ Aura initial_commitment does not match authority_id"
                    );
                    AuraRecords::<T>::insert(
                        pre.authority_id,
                        AuthorityRecord {
                            authority_id: pre.authority_id,
                            descriptor,
                            generation: 1,
                            current_commitment: next_comm,
                            active_public_key: None,
                            next_commitment: None,
                        },
                    );
                    Self::deposit_event(Event::ConsensusKeyRegistered {
                        role: ConsensusRole::Aura,
                        authority_id: pre.authority_id,
                        profile: pre.profile,
                    });
                    Self::deposit_event(Event::PqAuraKeyRotated {
                        authority_id: pre.authority_id,
                        new_generation: 1,
                    });
                    return T::DbWeight::get().reads_writes(6, 2);
                }
                assert!(
                    pre.initial_commitment.is_none() && pre.next_commitment.is_none(),
                    "stateless fixed PQ Aura pre-digest must not carry rotation commitments"
                );
                return T::DbWeight::get().reads_writes(6, 1);
            }

            // Existing on-curve rotating wallet registered in `pallet-hashed-accounts`:
            // materialize its independent `AuraRecords` entry on block 0.
            let Some(wallet_desc) =
                T::HashedAccountBridge::registered_descriptor(&pre.authority_id)
            else {
                panic!(
                    "Unregistered PQ Aura authority at slot {} must satisfy rejects_legacy_public_keys or be registered in HashedAccounts",
                    pre.slot
                );
            };
            let Some(wallet_profile) = descriptor_profile(&wallet_desc) else {
                panic!("Invalid HashedAccounts descriptor for Aura authority");
            };
            assert!(
                descriptor_is_valid(&wallet_desc)
                    && wallet_profile.is_rotating()
                    && pre.profile == wallet_profile
                    && pre.generation == 0,
                "HashedAccounts-backed Aura pre-digest must match registered rotating profile at generation 0"
            );
            let comm0 = descriptor_initial_commitment(&wallet_desc);
            if let Some(init_comm) = pre.initial_commitment {
                assert!(
                    init_comm == comm0,
                    "HashedAccounts-backed Aura initial_commitment mismatch"
                );
            }
            let Some(next_comm) = pre.next_commitment else {
                panic!("rotating PQ Aura pre-digest missing next_commitment");
            };
            assert!(
                is_valid_commitment(pre.profile, &next_comm) && next_comm != comm0,
                "rotating PQ Aura pre-digest has invalid next_commitment"
            );
            AuraRecords::<T>::insert(
                pre.authority_id,
                AuthorityRecord {
                    authority_id: pre.authority_id,
                    descriptor: wallet_desc,
                    generation: 1,
                    current_commitment: next_comm,
                    active_public_key: None,
                    next_commitment: None,
                },
            );
            Self::deposit_event(Event::ConsensusKeyRegistered {
                role: ConsensusRole::Aura,
                authority_id: pre.authority_id,
                profile: pre.profile,
            });
            Self::deposit_event(Event::PqAuraKeyRotated {
                authority_id: pre.authority_id,
                new_generation: 1,
            });
            T::DbWeight::get().reads_writes(6, 2)
        }

        fn on_finalize(_now: BlockNumberFor<T>) {
            let Some(pending) = PendingGrandpaEnactment::<T>::take() else {
                return;
            };

            if let Some(removed_id) = pending.removed_record_id {
                GrandpaRecords::<T>::remove(removed_id);
            }
            if let Some((id, record)) = pending.staged_record_update {
                GrandpaRecords::<T>::insert(id, record);
            }

            let set_id = pending.next_set_id;
            // Prune expired historical sets and equivocation reports even while
            // `UnifiedGrandpaActive` is still `false`, because classical Ed25519 equivocation
            // reports can already be recorded for the current set before cutover.
            if let Some(expired_set) =
                set_id.checked_sub(MAX_HISTORICAL_GRANDPA_SETS.saturating_add(1))
            {
                let _ = GrandpaHistoricalSets::<T>::clear_prefix(
                    expired_set,
                    T::MaxAuthorities::get(),
                    None,
                );
                let _ = ReportedEquivocations::<T>::clear_prefix(
                    expired_set,
                    T::MaxAuthorities::get(),
                    None,
                );
            }

            let active = T::GrandpaBridge::authorities();
            if active.is_empty() {
                return;
            }
            let entries = Self::resolve_grandpa_entries(&active);
            let has_non_classical = entries.iter().any(|(e, _)| !e.is_classical());
            if has_non_classical {
                UnifiedGrandpaActive::<T>::put(true);
            }
            if !UnifiedGrandpaActive::<T>::get() {
                return;
            }

            let pk_merkle_root = authority_set_entry_root(&entries);
            GrandpaPkMerkleRoot::<T>::put(pk_merkle_root);

            for (entry, _) in &entries {
                GrandpaHistoricalSets::<T>::insert(set_id, entry.authority_id(), entry.clone());
            }

            let log = match pending.forced_median {
                Some(median) => {
                    let median_u32: u32 = median.try_into().unwrap_or(u32::MAX);
                    PqGrandpaConsensusLog::ForcedChange {
                        median_last_finalized: median_u32,
                        set_id,
                        next_authorities: active.clone(),
                        pk_merkle_root,
                        delay: 0,
                    }
                }
                None => PqGrandpaConsensusLog::ScheduledChange {
                    set_id,
                    next_authorities: active.clone(),
                    pk_merkle_root,
                    delay: 0,
                },
            };
            frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                PQ_GRANDPA_ENGINE_ID,
                log.encode(),
            ));
            Self::deposit_event(Event::PqGrandpaChangeEnacted {
                set_id,
                count: active.len() as u32,
                pk_merkle_root,
            });
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Bind a validator authority ID (Aura or GRANDPA) to a controlling wallet account.
        ///
        /// The controller may be any of the 10 existing Bittensor wallet types and receives Aura
        /// block author fee tips.
        #[pallet::call_index(0)]
        #[pallet::weight(T::WeightInfo::set_validator_controller())]
        pub fn set_validator_controller(
            origin: OriginFor<T>,
            authority_id: AuthorityIdHash,
            controller: T::AccountId,
        ) -> DispatchResult {
            ensure_root(origin)?;
            let known = AuraRecords::<T>::contains_key(authority_id)
                || GrandpaRecords::<T>::contains_key(authority_id)
                || T::AuraBridge::authorities().contains(&authority_id)
                || T::GrandpaBridge::authorities()
                    .iter()
                    .any(|(id, _)| *id == authority_id);
            ensure!(known, Error::<T>::UnknownAuthority);
            ensure!(
                controller.encode() != authority_id.as_slice(),
                Error::<T>::InvalidDescriptor
            );
            ValidatorControllers::<T>::insert(authority_id, controller.clone());
            Self::deposit_event(Event::ValidatorControllerSet {
                authority_id,
                controller,
            });
            Ok(())
        }

        /// Advance a rotating GRANDPA authority to its next committed key generation.
        ///
        /// - Works for BOTH off-curve zero-registration rotating wallets and on-curve rotating
        ///   wallets registered in `pallet-hashed-accounts`.
        /// - On the first rotation (`generation 0 -> 1`), pass `bootstrap_gen0_pop: Some(gen0_pop)`
        ///   proving possession of generation 0 (matching `authority_id`) and committing
        ///   generation 1, alongside `pop` for generation 1 (committing generation 2).
        /// - On subsequent rotations (`generation k -> k + 1`), pass `bootstrap_gen0_pop: None`.
        #[pallet::call_index(1)]
        #[pallet::weight(T::WeightInfo::advance_grandpa_key_generation())]
        pub fn advance_grandpa_key_generation(
            origin: OriginFor<T>,
            authority_id: AuthorityIdHash,
            pop: ProofOfPossession,
            bootstrap_gen0_pop: Option<ProofOfPossession>,
        ) -> DispatchResult {
            let maybe_who = ensure_signed_or_root(origin)?;
            if let Some(controller) = ValidatorControllers::<T>::get(authority_id) {
                ensure!(
                    maybe_who.is_none() || maybe_who.as_ref() == Some(&controller),
                    Error::<T>::NotController
                );
            }
            ensure!(
                !T::GrandpaBridge::has_pending_change()
                    && PendingGrandpaEnactment::<T>::get().is_none(),
                Error::<T>::GrandpaChangePending
            );

            let current_list = T::GrandpaBridge::authorities();
            ensure!(
                current_list.iter().any(|(id, _)| *id == authority_id),
                Error::<T>::UnknownAuthority
            );

            let (next_gen, record, auto_registered_profile) = if let Some(mut record) =
                GrandpaRecords::<T>::get(authority_id)
            {
                ensure!(
                    bootstrap_gen0_pop.is_none(),
                    Error::<T>::InvalidProofOfPossession
                );
                let profile =
                    descriptor_profile(&record.descriptor).ok_or(Error::<T>::InvalidDescriptor)?;
                ensure!(profile.is_rotating(), Error::<T>::NotRotatingProfile);

                let next_gen = record
                    .generation
                    .checked_add(1)
                    .ok_or(Error::<T>::CounterOverflow)?;
                let expected_comm = record
                    .next_commitment
                    .ok_or(Error::<T>::InvalidNextCommitment)?;

                ensure!(
                    pop.authority_id == authority_id
                        && pop.role == ConsensusRole::Grandpa
                        && pop.profile == profile
                        && pop.generation == next_gen,
                    Error::<T>::InvalidProofOfPossession
                );
                let revealed_comm = key_commitment(profile, pop.public_key.as_slice())
                    .map_err(|_| Error::<T>::InvalidPublicKey)?;
                ensure!(
                    revealed_comm == expected_comm,
                    Error::<T>::InvalidProofOfPossession
                );
                ensure!(verify_pop(&pop), Error::<T>::InvalidProofOfPossession);

                record.generation = next_gen;
                record.current_commitment = revealed_comm;
                record.active_public_key = Some(pop.public_key);
                record.next_commitment = pop.next_commitment;
                (next_gen, record, None)
            } else {
                let is_off_curve = rejects_legacy_public_keys(&authority_id);
                let maybe_wallet_desc = if is_off_curve {
                    None
                } else {
                    T::HashedAccountBridge::registered_descriptor(&authority_id)
                };
                ensure!(
                    is_off_curve || maybe_wallet_desc.is_some(),
                    Error::<T>::NotRotatingProfile
                );
                let gen0_pop = bootstrap_gen0_pop.ok_or(Error::<T>::InvalidProofOfPossession)?;
                let profile = gen0_pop.profile;
                ensure!(profile.is_rotating(), Error::<T>::NotRotatingProfile);
                ensure!(
                    gen0_pop.authority_id == authority_id
                        && gen0_pop.role == ConsensusRole::Grandpa
                        && gen0_pop.generation == 0,
                    Error::<T>::InvalidProofOfPossession
                );
                let comm0 = key_commitment(profile, gen0_pop.public_key.as_slice())
                    .map_err(|_| Error::<T>::InvalidPublicKey)?;
                let descriptor = registration_descriptor_from_parts(profile, comm0)
                    .ok_or(Error::<T>::InvalidDescriptor)?;
                ensure!(
                    descriptor_is_valid(&descriptor)
                        && descriptor_account_id(&descriptor) == authority_id,
                    Error::<T>::InvalidDescriptor
                );
                if let Some(wallet_desc) = maybe_wallet_desc {
                    ensure!(wallet_desc == descriptor, Error::<T>::InvalidDescriptor);
                }
                ensure!(verify_pop(&gen0_pop), Error::<T>::InvalidProofOfPossession);
                let expected_comm1 = gen0_pop
                    .next_commitment
                    .ok_or(Error::<T>::InvalidNextCommitment)?;

                ensure!(
                    pop.authority_id == authority_id
                        && pop.role == ConsensusRole::Grandpa
                        && pop.profile == profile
                        && pop.generation == 1,
                    Error::<T>::InvalidProofOfPossession
                );
                let comm1 = key_commitment(profile, pop.public_key.as_slice())
                    .map_err(|_| Error::<T>::InvalidPublicKey)?;
                ensure!(
                    comm1 == expected_comm1,
                    Error::<T>::InvalidProofOfPossession
                );
                ensure!(verify_pop(&pop), Error::<T>::InvalidProofOfPossession);
                let next_comm2 = pop
                    .next_commitment
                    .ok_or(Error::<T>::InvalidNextCommitment)?;

                let record = AuthorityRecord {
                    authority_id,
                    descriptor,
                    generation: 1,
                    current_commitment: comm1,
                    active_public_key: Some(pop.public_key),
                    next_commitment: Some(next_comm2),
                };
                (1u64, record, Some(profile))
            };

            let next_set_id = T::GrandpaBridge::schedule_immediate_change(current_list)?;
            PendingGrandpaEnactment::<T>::put(PendingGrandpaEnactmentRecord {
                next_set_id,
                forced_median: None,
                staged_record_update: Some((authority_id, record)),
                removed_record_id: None,
            });
            if let Some(profile) = auto_registered_profile {
                Self::deposit_event(Event::ConsensusKeyRegistered {
                    role: ConsensusRole::Grandpa,
                    authority_id,
                    profile,
                });
            }
            Self::deposit_event(Event::PqGrandpaKeyGenerationAdvanced {
                authority_id,
                new_generation: next_gen,
                next_set_id,
            });
            Ok(())
        }

        /// Rotate a single validator's Aura or GRANDPA key inside `Aura::Authorities` /
        /// `Grandpa::Authorities` to a new existing Bittensor wallet descriptor without Root.
        ///
        /// Callable by the authority's registered controller wallet with a valid Proof of Possession.
        #[pallet::call_index(2)]
        #[pallet::weight(T::WeightInfo::rotate_controller_consensus_key())]
        pub fn rotate_controller_consensus_key(
            origin: OriginFor<T>,
            role: ConsensusRole,
            old_authority_id: AuthorityIdHash,
            new_descriptor: RegistrationDescriptor,
            pop: ProofOfPossession,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            let controller = ValidatorControllers::<T>::get(old_authority_id)
                .ok_or(Error::<T>::NotController)?;
            ensure!(who == controller, Error::<T>::NotController);

            ensure!(
                descriptor_is_valid(&new_descriptor) && descriptor_is_off_curve(&new_descriptor),
                Error::<T>::InvalidDescriptor
            );
            let profile =
                descriptor_profile(&new_descriptor).ok_or(Error::<T>::InvalidDescriptor)?;
            let new_id = descriptor_account_id(&new_descriptor);
            ensure!(
                new_id != old_authority_id,
                Error::<T>::AuthorityAlreadyExists
            );
            ensure!(
                who.encode() != new_id.as_slice()
                    && T::HashedAccountBridge::registered_descriptor(&new_id).is_none(),
                Error::<T>::InvalidDescriptor
            );

            ensure!(
                pop.authority_id == new_id
                    && pop.role == role
                    && pop.profile == profile
                    && pop.generation == 0,
                Error::<T>::InvalidProofOfPossession
            );
            let comm0 = key_commitment(profile, pop.public_key.as_slice())
                .map_err(|_| Error::<T>::InvalidPublicKey)?;
            ensure!(
                comm0 == descriptor_initial_commitment(&new_descriptor),
                Error::<T>::InvalidProofOfPossession
            );
            ensure!(verify_pop(&pop), Error::<T>::InvalidProofOfPossession);

            match role {
                ConsensusRole::Aura => {
                    let mut list = T::AuraBridge::authorities();
                    ensure!(
                        !list.contains(&new_id)
                            && !AuraRecords::<T>::contains_key(new_id)
                            && !GrandpaRecords::<T>::contains_key(new_id)
                            && !T::GrandpaBridge::authorities()
                                .iter()
                                .any(|(id, _)| *id == new_id),
                        Error::<T>::AuthorityAlreadyExists
                    );
                    let pos = list
                        .iter()
                        .position(|id| *id == old_authority_id)
                        .ok_or(Error::<T>::UnknownAuthority)?;
                    if let Some(slot) = list.get_mut(pos) {
                        *slot = new_id;
                    }
                    let (generation, current_commitment, active_public_key) =
                        if profile.is_rotating() {
                            let next = pop
                                .next_commitment
                                .ok_or(Error::<T>::InvalidNextCommitment)?;
                            (1u64, next, None)
                        } else {
                            (0u64, comm0, Some(pop.public_key))
                        };
                    T::AuraBridge::change_authorities(list)?;
                    AuraRecords::<T>::remove(old_authority_id);
                    AuraRecords::<T>::insert(
                        new_id,
                        AuthorityRecord {
                            authority_id: new_id,
                            descriptor: new_descriptor,
                            generation,
                            current_commitment,
                            active_public_key,
                            next_commitment: None,
                        },
                    );
                    let still_in_grandpa = GrandpaRecords::<T>::contains_key(old_authority_id)
                        || T::GrandpaBridge::authorities()
                            .iter()
                            .any(|(id, _)| *id == old_authority_id);
                    if !still_in_grandpa {
                        ValidatorControllers::<T>::remove(old_authority_id);
                    }
                    ValidatorControllers::<T>::insert(new_id, who);
                }
                ConsensusRole::Grandpa => {
                    ensure!(
                        !T::GrandpaBridge::has_pending_change()
                            && PendingGrandpaEnactment::<T>::get().is_none(),
                        Error::<T>::GrandpaChangePending
                    );
                    let mut list = T::GrandpaBridge::authorities();
                    ensure!(
                        !list.iter().any(|(id, _)| *id == new_id)
                            && !GrandpaRecords::<T>::contains_key(new_id)
                            && !AuraRecords::<T>::contains_key(new_id)
                            && !T::AuraBridge::authorities().contains(&new_id),
                        Error::<T>::AuthorityAlreadyExists
                    );
                    let pos = list
                        .iter()
                        .position(|(id, _)| *id == old_authority_id)
                        .ok_or(Error::<T>::UnknownAuthority)?;
                    if let Some((id_slot, _)) = list.get_mut(pos) {
                        *id_slot = new_id;
                    }
                    let new_record = AuthorityRecord {
                        authority_id: new_id,
                        descriptor: new_descriptor,
                        generation: 0,
                        current_commitment: comm0,
                        active_public_key: Some(pop.public_key),
                        next_commitment: pop.next_commitment,
                    };
                    let next_set_id = T::GrandpaBridge::schedule_immediate_change(list)?;
                    PendingGrandpaEnactment::<T>::put(PendingGrandpaEnactmentRecord {
                        next_set_id,
                        forced_median: None,
                        staged_record_update: Some((new_id, new_record)),
                        removed_record_id: Some(old_authority_id),
                    });
                    let still_in_aura = AuraRecords::<T>::contains_key(old_authority_id)
                        || T::AuraBridge::authorities().contains(&old_authority_id);
                    if !still_in_aura {
                        ValidatorControllers::<T>::remove(old_authority_id);
                    }
                    ValidatorControllers::<T>::insert(new_id, who);
                }
            }

            Self::deposit_event(Event::ConsensusKeyRotatedByController {
                role,
                old_authority_id,
                new_authority_id: new_id,
                profile,
            });
            Ok(())
        }

        /// Submit an unsigned unified GRANDPA equivocation proof verified in Wasm across
        /// classical Ed25519, stateless fixed PQ, and rotating wallet authority entries.
        #[pallet::call_index(3)]
        #[pallet::weight(T::WeightInfo::report_pq_grandpa_equivocation())]
        pub fn report_pq_grandpa_equivocation(
            origin: OriginFor<T>,
            proof: PqGrandpaEquivocationProof<T::Hash, BlockNumberFor<T>>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::validate_and_record_equivocation(&proof)
        }
    }

    #[pallet::validate_unsigned]
    impl<T: Config> ValidateUnsigned for Pallet<T> {
        type Call = Call<T>;

        fn validate_unsigned(_source: TransactionSource, call: &Self::Call) -> TransactionValidity {
            if let Call::report_pq_grandpa_equivocation { proof } = call {
                if Self::check_equivocation_proof(proof).is_err() {
                    return InvalidTransaction::BadProof.into();
                }
                ValidTransaction::with_tag_prefix("PqGrandpaEquivocation")
                    .priority(TransactionPriority::MAX)
                    .and_provides((proof.set_id, proof.authority_id))
                    .longevity(64)
                    .propagate(true)
                    .build()
            } else {
                InvalidTransaction::Call.into()
            }
        }
    }
}

impl<T: Config> Pallet<T> {
    /// True iff `authority_id` requires PQ/rotating Aura sealing (registered in `AuraRecords`,
    /// registered in `pallet-hashed-accounts`, or off-curve).
    pub fn requires_pq_aura(authority_id: &AuthorityIdHash) -> bool {
        AuraRecords::<T>::contains_key(authority_id)
            || rejects_legacy_public_keys(authority_id)
            || T::HashedAccountBridge::registered_descriptor(authority_id).is_some()
    }

    /// Resolve a single 32-byte Aura authority ID into its [`AuraAuthorityEntry`].
    ///
    /// Checks `rejects_legacy_public_keys` before `HashedAccountBridge` so off-curve wallets
    /// stay `UnregisteredOffCurve` until `AuraRecords` materializes and `HashedAccountBridge`
    /// applies strictly to on-curve registered rotating wallets.
    pub fn resolve_aura_entry(authority_id: AuthorityIdHash) -> AuraAuthorityEntry {
        if let Some(record) = AuraRecords::<T>::get(authority_id) {
            AuraAuthorityEntry::Registered(record)
        } else if rejects_legacy_public_keys(&authority_id) {
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id }
        } else if let Some(record) = T::HashedAccountBridge::registered_descriptor(&authority_id)
            .and_then(AuthorityRecord::from_wallet_descriptor)
        {
            AuraAuthorityEntry::Registered(record)
        } else {
            AuraAuthorityEntry::ClassicalSr25519 { authority_id }
        }
    }

    /// Resolve a single 32-byte GRANDPA authority ID into its [`GrandpaAuthorityEntry`].
    ///
    /// Checks `rejects_legacy_public_keys` before `HashedAccountBridge` so an off-curve rotating
    /// authority that later registers in `HashedAccounts` mid-set never mutates its Merkle leaf
    /// (`UnregisteredOffCurve` -> `Registered`) without a set transition.
    pub fn resolve_grandpa_entry(authority_id: AuthorityIdHash) -> GrandpaAuthorityEntry {
        if let Some(record) = GrandpaRecords::<T>::get(authority_id) {
            GrandpaAuthorityEntry::Registered(record)
        } else if rejects_legacy_public_keys(&authority_id) {
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id }
        } else if let Some(record) = T::HashedAccountBridge::registered_descriptor(&authority_id)
            .and_then(AuthorityRecord::from_wallet_descriptor)
        {
            GrandpaAuthorityEntry::Registered(record)
        } else {
            GrandpaAuthorityEntry::ClassicalEd25519 { authority_id }
        }
    }

    /// Resolve all active `Aura::Authorities` into [`AuraAuthorityEntry`] values.
    pub fn aura_authority_entries() -> Vec<AuraAuthorityEntry> {
        T::AuraBridge::authorities()
            .into_iter()
            .map(Self::resolve_aura_entry)
            .collect()
    }

    /// Look up an active Aura authority entry by 32-byte ID.
    pub fn aura_authority_entry(authority_id: AuthorityIdHash) -> Option<AuraAuthorityEntry> {
        if T::AuraBridge::authorities().contains(&authority_id) {
            Some(Self::resolve_aura_entry(authority_id))
        } else {
            None
        }
    }

    /// Whether unified mixed/PQ GRANDPA finality is active.
    pub fn is_unified_grandpa_active() -> bool {
        UnifiedGrandpaActive::<T>::get()
    }

    /// Current monotonic GRANDPA set ID (directly from `pallet-grandpa`).
    pub fn grandpa_set_id() -> SetId {
        T::GrandpaBridge::current_set_id()
    }

    /// Current canonical Merkle root over the active unified GRANDPA authority set.
    pub fn grandpa_pk_merkle_root() -> [u8; 32] {
        GrandpaPkMerkleRoot::<T>::get()
    }

    /// Resolve all active `Grandpa::Authorities` paired with voting weights.
    ///
    /// Once unified GRANDPA is active, prefers the immutable per-`set_id` snapshot committed in
    /// [`GrandpaHistoricalSets`] at enactment so active-set entries and [`GrandpaPkMerkleRoot`]
    /// remain strictly identical throughout each authority set.
    pub fn grandpa_authority_entries() -> Vec<(GrandpaAuthorityEntry, AuthorityWeight)> {
        let active = T::GrandpaBridge::authorities();
        if UnifiedGrandpaActive::<T>::get() {
            let current_set = T::GrandpaBridge::current_set_id();
            return active
                .iter()
                .map(|(id, weight)| {
                    let entry = GrandpaHistoricalSets::<T>::get(current_set, *id)
                        .unwrap_or_else(|| Self::resolve_grandpa_entry(*id));
                    (entry, *weight)
                })
                .collect();
        }
        Self::resolve_grandpa_entries(&active)
    }

    fn resolve_grandpa_entries(
        authorities: &[(AuthorityIdHash, AuthorityWeight)],
    ) -> Vec<(GrandpaAuthorityEntry, AuthorityWeight)> {
        authorities
            .iter()
            .map(|(id, weight)| (Self::resolve_grandpa_entry(*id), *weight))
            .collect()
    }

    /// Extract `PqAuraPreDigest` from the current block header digests, if present.
    pub fn extract_pq_aura_pre_digest() -> Option<PqAuraPreDigest> {
        frame_system::Pallet::<T>::digest()
            .logs()
            .iter()
            .find_map(|item| match item {
                DigestItem::PreRuntime(id, data) if *id == PQ_AURA_ENGINE_ID => {
                    PqAuraPreDigest::decode(&mut &data[..]).ok()
                }
                _ => None,
            })
    }

    /// Current slot from either a `PQAU` pre-runtime digest or a classical `AURA` digest.
    pub fn current_slot_from_digests() -> Option<u64> {
        Self::extract_pq_aura_pre_digest()
            .map(|pre| pre.slot)
            .or_else(T::AuraBridge::classical_slot_from_digests)
    }

    /// Resolve the current block's Aura author 32-byte ID (classical or PQ/rotating).
    pub fn current_aura_author() -> Option<AuthorityIdHash> {
        let slot = Self::current_slot_from_digests()?;
        let authorities = T::AuraBridge::authorities();
        let idx = slot.checked_rem(authorities.len() as u64)? as usize;
        authorities.get(idx).copied()
    }

    /// Resolve the `slot + offset` Aura author 32-byte ID (used by `pallet-shield` ML-KEM).
    pub fn future_aura_author(slot_offset: u64) -> Option<AuthorityIdHash> {
        let slot = Self::current_slot_from_digests()?.checked_add(slot_offset)?;
        let authorities = T::AuraBridge::authorities();
        let idx = slot.checked_rem(authorities.len() as u64)? as usize;
        authorities.get(idx).copied()
    }

    /// Validate an incoming `AdminUtils::schedule_grandpa_change` authority list.
    pub fn validate_grandpa_change(
        next_authorities: &[(AuthorityIdHash, AuthorityWeight)],
    ) -> DispatchResult {
        let has_non_classical = next_authorities.iter().any(|(id, _)| {
            GrandpaRecords::<T>::contains_key(id)
                || rejects_legacy_public_keys(id)
                || T::HashedAccountBridge::registered_descriptor(id).is_some()
        });
        if !has_non_classical && !UnifiedGrandpaActive::<T>::get() {
            return Ok(());
        }
        ensure!(
            PendingGrandpaEnactment::<T>::get().is_none(),
            Error::<T>::GrandpaChangePending
        );
        ensure!(!next_authorities.is_empty(), Error::<T>::EmptyAuthorities);
        let mut seen = Vec::with_capacity(next_authorities.len());
        for (id, weight) in next_authorities {
            ensure!(*weight > 0, Error::<T>::ZeroAuthorityWeight);
            ensure!(!seen.contains(id), Error::<T>::DuplicateAuthority);
            seen.push(*id);
        }
        Ok(())
    }

    /// Record that `AdminUtils::schedule_grandpa_change` scheduled an immediate GRANDPA change
    /// for `next_set_id` so `on_finalize` computes the unified Merkle root, snapshots historical
    /// entries, and emits the `PQGP` consensus log.
    pub fn note_grandpa_change_scheduled(
        next_set_id: SetId,
        forced_median: Option<BlockNumberFor<T>>,
    ) {
        PendingGrandpaEnactment::<T>::put(PendingGrandpaEnactmentRecord {
            next_set_id,
            forced_median,
            staged_record_update: None,
            removed_record_id: None,
        });
    }

    pub fn check_equivocation_proof(
        proof: &PqGrandpaEquivocationProof<T::Hash, BlockNumberFor<T>>,
    ) -> DispatchResult {
        let current_set = T::GrandpaBridge::current_set_id();
        let min_set = current_set.saturating_sub(MAX_HISTORICAL_GRANDPA_SETS);
        ensure!(
            proof.set_id <= current_set && proof.set_id >= min_set,
            Error::<T>::InvalidEquivocationProof
        );
        ensure!(
            !ReportedEquivocations::<T>::contains_key(proof.set_id, proof.authority_id),
            Error::<T>::DuplicateEquivocationReport
        );
        let entry = GrandpaHistoricalSets::<T>::get(proof.set_id, proof.authority_id)
            .or_else(|| {
                if proof.set_id == current_set
                    && T::GrandpaBridge::authorities()
                        .iter()
                        .any(|(id, _)| *id == proof.authority_id)
                {
                    Some(Self::resolve_grandpa_entry(proof.authority_id))
                } else {
                    None
                }
            })
            .ok_or(Error::<T>::InvalidEquivocationProof)?;
        ensure!(
            verify_grandpa_equivocation_entry(&entry, proof),
            Error::<T>::InvalidEquivocationProof
        );
        Ok(())
    }

    fn validate_and_record_equivocation(
        proof: &PqGrandpaEquivocationProof<T::Hash, BlockNumberFor<T>>,
    ) -> DispatchResult {
        Self::check_equivocation_proof(proof)?;
        let current_list = T::GrandpaBridge::authorities();
        let active_offender =
            current_list.len() > 1 && current_list.iter().any(|(id, _)| *id == proof.authority_id);
        if active_offender {
            ensure!(
                !T::GrandpaBridge::has_pending_change()
                    && PendingGrandpaEnactment::<T>::get().is_none(),
                Error::<T>::GrandpaChangePending
            );
        }

        ReportedEquivocations::<T>::insert(proof.set_id, proof.authority_id, ());
        Self::deposit_event(Event::PqGrandpaEquivocationReported {
            set_id: proof.set_id,
            round: proof.round,
            authority_id: proof.authority_id,
        });

        // Immediately schedule removal of an active offender when at least one honest authority
        // remains.
        if active_offender {
            let remaining: Vec<_> = current_list
                .into_iter()
                .filter(|(id, _)| *id != proof.authority_id)
                .collect();
            if !remaining.is_empty()
                && let Ok(next_set_id) = T::GrandpaBridge::schedule_immediate_change(remaining)
            {
                PendingGrandpaEnactment::<T>::put(PendingGrandpaEnactmentRecord {
                    next_set_id,
                    forced_median: None,
                    staged_record_update: None,
                    removed_record_id: Some(proof.authority_id),
                });
                let still_in_aura = AuraRecords::<T>::contains_key(proof.authority_id)
                    || T::AuraBridge::authorities().contains(&proof.authority_id);
                if !still_in_aura {
                    ValidatorControllers::<T>::remove(proof.authority_id);
                }
                Self::deposit_event(Event::PqGrandpaOffenderRemoved {
                    authority_id: proof.authority_id,
                    set_id: proof.set_id,
                    next_set_id,
                });
            }
        }
        Ok(())
    }
}

impl<T: Config> FindAuthor<AuthorityIdHash> for Pallet<T> {
    fn find_author<'a, I>(digests: I) -> Option<AuthorityIdHash>
    where
        I: 'a + IntoIterator<Item = (ConsensusEngineId, &'a [u8])>,
    {
        for (id, mut data) in digests {
            if id == PQ_AURA_ENGINE_ID
                && let Ok(pre) = PqAuraPreDigest::decode(&mut data)
            {
                let authorities = T::AuraBridge::authorities();
                let idx = pre.slot.checked_rem(authorities.len() as u64)? as usize;
                return authorities.get(idx).copied();
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
