//! FRAME pallet managing post-quantum and rotating chain validator keys for Aura and GRANDPA.
//!
//! Supports all three Subtensor key families:
//! - Fixed quantum (`ML-DSA-65`, `Falcon-512`, `Falcon-1024`)
//! - Quantum rotating (`Rotating ML-DSA-65`, `Rotating Falcon-512`, `Rotating Falcon-1024`)
//! - Rotating classical (`Rotating Sr25519`, `Rotating Ed25519`)
//!
//! Legacy classical `pallet-aura` and `pallet-grandpa` remain intact so historical Finney/Testnet
//! blocks continue syncing undisturbed and networks can cut over live mid-chain without a halt.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
    pallet_prelude::*,
    traits::{FindAuthor, OnTimestampSet},
};
use frame_system::pallet_prelude::*;
use scale_info::TypeInfo;
use sp_runtime::{ConsensusEngineId, DigestItem, traits::Saturating};
use subtensor_pq_consensus::{
    AuraAuthorityInput, AuthorityIdHash, AuthorityRecord, AuthorityWeight, COMMITMENT_LEN,
    ConsensusDescriptor, ConsensusKeyProfile, ConsensusRole, GrandpaAuthorityInput,
    PQ_AURA_ENGINE_ID, PQ_GRANDPA_ENGINE_ID, PqAuraConsensusLog, PqAuraPreDigest,
    PqGrandpaConsensusLog, PqGrandpaEquivocationProof, ProofOfPossession, RoundNumber, SetId,
    authority_set_pk_root, key_commitment, validate_public_key, verify_grandpa_equivocation,
    verify_pop,
};

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

pub mod weights;
pub use pallet::*;
pub use weights::WeightInfo;

/// Number of past PQ GRANDPA authority sets whose per-authority records are retained in
/// [`GrandpaHistoricalRecords`] so equivocation proofs remain verifiable across key rotations
/// and set transitions.
pub const MAX_HISTORICAL_GRANDPA_SETS: u64 = 16;

/// Staged GRANDPA authority set change enacted in `on_finalize` at `scheduled_at + delay`.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
#[scale_info(skip_type_params(MaxAuthorities))]
pub struct PendingGrandpaChangeRecord<BlockNumber, MaxAuthorities: Get<u32>> {
    pub scheduled_at: BlockNumber,
    pub delay: BlockNumber,
    pub next_set_id: SetId,
    pub activate: bool,
    pub next_authorities: BoundedVec<GrandpaAuthorityInput, MaxAuthorities>,
    pub pk_merkle_root: [u8; 32],
}

#[allow(clippy::expect_used)]
#[frame_support::pallet]
pub mod pallet {
    use super::*;

    #[pallet::config]
    pub trait Config: frame_system::Config {
        #[allow(deprecated)]
        type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;

        /// Maximum number of active PQ/rotating Aura authorities.
        #[pallet::constant]
        type MaxAuraAuthorities: Get<u32>;

        /// Maximum number of active PQ/rotating GRANDPA finality authorities.
        #[pallet::constant]
        type MaxGrandpaAuthorities: Get<u32>;

        /// Slot duration in milliseconds (matches `SLOT_DURATION`).
        #[pallet::constant]
        type SlotDurationMs: Get<u64>;

        type WeightInfo: WeightInfo;
    }

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    /// Whether PQ/rotating Aura block production is active.
    #[pallet::storage]
    pub type PqAuraActive<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// Whether PQ/rotating GRANDPA finality is active.
    #[pallet::storage]
    pub type PqGrandpaActive<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// Ordered active PQ/rotating Aura authority IDs (32-byte permanent hashes).
    #[pallet::storage]
    pub type AuraAuthorities<T: Config> =
        StorageValue<_, BoundedVec<AuthorityIdHash, T::MaxAuraAuthorities>, ValueQuery>;

    /// Per-authority state for PQ/rotating Aura (tracks profile, generation, commitment/PK).
    #[pallet::storage]
    pub type AuraRecords<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, AuthorityRecord, OptionQuery>;

    /// Last observed slot under PQ/rotating Aura (enforces strict slot monotonicity).
    #[pallet::storage]
    pub type AuraCurrentSlot<T: Config> = StorageValue<_, u64, ValueQuery>;

    /// Canonical 32-byte Merkle root over the active Aura authority set commitments.
    #[pallet::storage]
    pub type AuraPkMerkleRoot<T: Config> = StorageValue<_, [u8; 32], ValueQuery>;

    /// Active PQ/rotating GRANDPA authority set (`(32-byte ID, voting weight)`).
    #[pallet::storage]
    pub type GrandpaAuthorities<T: Config> = StorageValue<
        _,
        BoundedVec<(AuthorityIdHash, AuthorityWeight), T::MaxGrandpaAuthorities>,
        ValueQuery,
    >;

    /// Per-authority state for PQ/rotating GRANDPA (active PK for current `set_id` + next commitment).
    #[pallet::storage]
    pub type GrandpaRecords<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, AuthorityRecord, OptionQuery>;

    /// Monotonic PQ GRANDPA authority-set identifier.
    #[pallet::storage]
    pub type GrandpaSetId<T: Config> = StorageValue<_, SetId, ValueQuery>;

    /// Canonical 32-byte Merkle root over the active GRANDPA authority set commitments.
    #[pallet::storage]
    pub type GrandpaPkMerkleRoot<T: Config> = StorageValue<_, [u8; 32], ValueQuery>;

    /// Pending scheduled PQ GRANDPA authority change.
    #[pallet::storage]
    pub type PendingGrandpaChange<T: Config> = StorageValue<
        _,
        PendingGrandpaChangeRecord<BlockNumberFor<T>, T::MaxGrandpaAuthorities>,
        OptionQuery,
    >;

    /// Optional wallet controller account authorized to rotate/advance a validator's keys
    /// (supports fixed/rotating ML-DSA-65, Falcon-512/1024, classical hashed, or standard accounts).
    #[pallet::storage]
    pub type ValidatorControllers<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, T::AccountId, OptionQuery>;

    /// Prevents duplicate equivocation reports for the same `(set_id, round, authority_id)`.
    #[pallet::storage]
    pub type ReportedEquivocations<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        (SetId, RoundNumber),
        Blake2_128Concat,
        AuthorityIdHash,
        (),
        OptionQuery,
    >;

    /// Historical per-`set_id` GRANDPA authority records retained for the last
    /// [`MAX_HISTORICAL_GRANDPA_SETS`] authority sets so equivocation proofs from recent
    /// sets (including prior rotating generations and rotated-out keys) remain verifiable.
    #[pallet::storage]
    pub type GrandpaHistoricalRecords<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        SetId,
        Blake2_128Concat,
        AuthorityIdHash,
        AuthorityRecord,
        OptionQuery,
    >;

    /// Authorities proven to have equivocated in PQ/rotating GRANDPA, mapped to the `set_id`
    /// of the reported offense.
    #[pallet::storage]
    pub type EquivocatedAuthorities<T: Config> =
        StorageMap<_, Blake2_128Concat, AuthorityIdHash, SetId, OptionQuery>;

    #[pallet::genesis_config]
    #[derive(frame_support::DefaultNoBound)]
    pub struct GenesisConfig<T: Config> {
        pub activate_pq_aura: bool,
        pub activate_pq_grandpa: bool,
        pub aura_authorities: Vec<AuraAuthorityInput>,
        pub grandpa_authorities: Vec<GrandpaAuthorityInput>,
        #[serde(skip)]
        pub _marker: core::marker::PhantomData<T>,
    }

    #[pallet::genesis_build]
    impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
        fn build(&self) {
            if !self.aura_authorities.is_empty()
                && let Ok(bounded) =
                    BoundedVec::<AuraAuthorityInput, T::MaxAuraAuthorities>::try_from(
                        self.aura_authorities.clone(),
                    )
            {
                let _ = Pallet::<T>::apply_aura_authorities(bounded, self.activate_pq_aura);
            }
            if !self.grandpa_authorities.is_empty()
                && let Ok(bounded) =
                    BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::try_from(
                        self.grandpa_authorities.clone(),
                    )
            {
                let _ = Pallet::<T>::apply_grandpa_authorities_now(
                    bounded,
                    0,
                    self.activate_pq_grandpa,
                );
            }
        }
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// PQ/rotating Aura authority set updated.
        PqAuraAuthoritiesUpdated {
            count: u32,
            pk_merkle_root: [u8; 32],
            active: bool,
        },
        /// Rotating Aura authority advanced its key generation on block production.
        PqAuraKeyRotated {
            authority_id: AuthorityIdHash,
            new_generation: u64,
        },
        /// PQ/rotating GRANDPA authority change scheduled.
        PqGrandpaChangeScheduled {
            next_set_id: SetId,
            count: u32,
            pk_merkle_root: [u8; 32],
            delay: BlockNumberFor<T>,
            activate: bool,
        },
        /// PQ/rotating GRANDPA authority change enacted.
        PqGrandpaChangeEnacted {
            set_id: SetId,
            count: u32,
            pk_merkle_root: [u8; 32],
            active: bool,
        },
        /// Validator controller wallet bound to an authority ID.
        ValidatorControllerSet {
            authority_id: AuthorityIdHash,
            controller: T::AccountId,
        },
        /// Rotating GRANDPA authority advanced to its next committed key generation.
        PqGrandpaKeyGenerationAdvanced {
            authority_id: AuthorityIdHash,
            new_generation: u64,
            next_set_id: SetId,
        },
        /// Validator controller rotated a consensus key to a new descriptor/profile.
        ConsensusKeyRotatedByController {
            role: ConsensusRole,
            old_authority_id: AuthorityIdHash,
            new_authority_id: AuthorityIdHash,
            profile: ConsensusKeyProfile,
        },
        /// Valid PQ/rotating GRANDPA equivocation verified and recorded on-chain.
        PqGrandpaEquivocationReported {
            set_id: SetId,
            round: RoundNumber,
            authority_id: AuthorityIdHash,
        },
        /// Equivocating PQ/rotating GRANDPA authority scheduled for immediate removal.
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
        /// Invalid descriptor version, role, or zero commitment.
        InvalidDescriptor,
        /// Public key length, encoding, or commitment binding is invalid for the profile.
        InvalidPublicKey,
        /// Rotating Aura registration must not reveal generation-0 public key up front.
        RotatingAuraMustNotDiscloseInitialKey,
        /// Fixed profile requires a public key and forbids next-commitment rotation fields.
        InvalidFixedProfileInput,
        /// Rotating GRANDPA registration requires a distinct nonzero `next_commitment`.
        InvalidNextCommitment,
        /// GRANDPA authority voting weight must be nonzero.
        ZeroAuthorityWeight,
        /// A PQ GRANDPA authority change is already pending.
        GrandpaChangePending,
        /// Arithmetic overflow on set ID or key generation.
        CounterOverflow,
        /// Authority ID is not registered in the active set.
        UnknownAuthority,
        /// Caller is not the registered controller for this authority.
        NotController,
        /// Only rotating GRANDPA profiles support `advance_grandpa_key_generation`.
        NotRotatingProfile,
        /// Proof of Possession failed verification or did not match expected generation/commitment.
        InvalidProofOfPossession,
        /// Equivocation proof failed verification.
        InvalidEquivocationProof,
        /// Equivocation for `(set_id, round, authority_id)` was already reported.
        DuplicateEquivocationReport,
        /// New authority ID collides with an already active authority.
        AuthorityAlreadyExists,
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
            if !PqAuraActive::<T>::get() {
                return Weight::zero();
            }
            let Some(pre) = Self::extract_pq_aura_pre_digest() else {
                panic!("PQ Aura block must carry a PqAuraPreDigest when PqAuraActive is true");
            };

            let prev_slot = AuraCurrentSlot::<T>::get();
            assert!(
                pre.slot > prev_slot,
                "PQ Aura pre-digest slot {} must be strictly greater than previous slot {}",
                pre.slot,
                prev_slot
            );
            AuraCurrentSlot::<T>::put(pre.slot);

            let authorities = AuraAuthorities::<T>::get();
            assert!(
                !authorities.is_empty(),
                "PQ Aura authority set must be non-empty when PqAuraActive is true"
            );
            let Some(rem) = pre.slot.checked_rem(authorities.len() as u64) else {
                panic!("PQ Aura authority count must be non-zero");
            };
            let idx = rem as usize;
            let expected_id = authorities.get(idx).copied();
            assert!(
                expected_id == Some(pre.authority_id),
                "PQ Aura pre-digest authority mismatch at slot {}",
                pre.slot
            );

            // Advance rotating Aura authorities' on-chain generation & commitment atomically
            // with block execution so every fork carries exact per-branch key state.
            let Some(mut record) = AuraRecords::<T>::get(pre.authority_id) else {
                panic!(
                    "PQ Aura authority record missing for expected author at slot {}",
                    pre.slot
                );
            };
            if record.descriptor.profile.is_rotating() {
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
                    next_comm != [0u8; COMMITMENT_LEN] && next_comm != record.current_commitment,
                    "rotating PQ Aura pre-digest has invalid next_commitment"
                );
                let Some(next_gen) = record.generation.checked_add(1) else {
                    panic!("rotating PQ Aura key generation overflow");
                };
                record.generation = next_gen;
                record.current_commitment = next_comm;
                record.active_public_key = None;
                AuraRecords::<T>::insert(pre.authority_id, record);
                Self::recompute_aura_pk_root();
                Self::deposit_event(Event::PqAuraKeyRotated {
                    authority_id: pre.authority_id,
                    new_generation: next_gen,
                });
                return T::DbWeight::get().reads_writes(5, 3);
            }

            assert!(
                pre.generation == 0 && pre.next_commitment.is_none(),
                "fixed PQ Aura pre-digest must use generation 0 with no next_commitment"
            );
            T::DbWeight::get().reads_writes(4, 1)
        }

        fn on_finalize(now: BlockNumberFor<T>) {
            if let Some(pending) = PendingGrandpaChange::<T>::get() {
                let target = pending.scheduled_at.saturating_add(pending.delay);
                if now >= target {
                    PendingGrandpaChange::<T>::kill();
                    let _ = Self::apply_grandpa_authorities_now(
                        pending.next_authorities,
                        pending.next_set_id,
                        pending.activate,
                    );
                }
            }
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Set the active PQ/rotating Aura authority set (Root only).
        ///
        /// Supports mixed or homogeneous sets across fixed quantum (`ML-DSA-65`, `Falcon-512`,
        /// `Falcon-1024`), quantum rotating, and classical rotating profiles.
        #[pallet::call_index(0)]
        #[pallet::weight(T::WeightInfo::set_pq_aura_authorities(authorities.len() as u32))]
        pub fn set_pq_aura_authorities(
            origin: OriginFor<T>,
            authorities: BoundedVec<AuraAuthorityInput, T::MaxAuraAuthorities>,
            activate: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            let (ids, root) = Self::apply_aura_authorities(authorities, activate)?;
            frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                PQ_AURA_ENGINE_ID,
                PqAuraConsensusLog::AuthoritiesChange {
                    authorities: ids.clone(),
                    pk_merkle_root: root,
                }
                .encode(),
            ));
            Self::deposit_event(Event::PqAuraAuthoritiesUpdated {
                count: ids.len() as u32,
                pk_merkle_root: root,
                active: activate,
            });
            Ok(())
        }

        /// Schedule a PQ/rotating GRANDPA authority set change (Root only).
        ///
        /// Pass `delay = 0` to enact at the end of the current block.
        #[pallet::call_index(1)]
        #[pallet::weight(T::WeightInfo::schedule_pq_grandpa_change(next_authorities.len() as u32))]
        pub fn schedule_pq_grandpa_change(
            origin: OriginFor<T>,
            next_authorities: BoundedVec<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>,
            delay: BlockNumberFor<T>,
            activate: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                PendingGrandpaChange::<T>::get().is_none(),
                Error::<T>::GrandpaChangePending
            );

            let (digest_list, pk_merkle_root) =
                Self::validate_grandpa_authorities(&next_authorities)?;
            let next_set_id = GrandpaSetId::<T>::get()
                .checked_add(1)
                .ok_or(Error::<T>::CounterOverflow)?;
            let now = frame_system::Pallet::<T>::block_number();

            PendingGrandpaChange::<T>::put(PendingGrandpaChangeRecord {
                scheduled_at: now,
                delay,
                next_set_id,
                activate,
                next_authorities,
                pk_merkle_root,
            });

            let delay_u32: u32 = delay.try_into().unwrap_or(u32::MAX);
            frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                PQ_GRANDPA_ENGINE_ID,
                PqGrandpaConsensusLog::ScheduledChange {
                    set_id: next_set_id,
                    next_authorities: digest_list.clone(),
                    pk_merkle_root,
                    delay: delay_u32,
                }
                .encode(),
            ));
            Self::deposit_event(Event::PqGrandpaChangeScheduled {
                next_set_id,
                count: digest_list.len() as u32,
                pk_merkle_root,
                delay,
                activate,
            });
            Ok(())
        }

        /// Bind a validator authority ID (Aura or GRANDPA) to a controlling wallet account.
        ///
        /// The controller may be any Subtensor account, including a fixed/rotating ML-DSA-65,
        /// Falcon-512/1024, or classical rotating wallet from `pallet-hashed-accounts`.
        #[pallet::call_index(2)]
        #[pallet::weight(T::WeightInfo::set_validator_controller())]
        pub fn set_validator_controller(
            origin: OriginFor<T>,
            authority_id: AuthorityIdHash,
            controller: T::AccountId,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                AuraRecords::<T>::contains_key(authority_id)
                    || GrandpaRecords::<T>::contains_key(authority_id),
                Error::<T>::UnknownAuthority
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
        /// Callable by the authority's registered controller wallet (including quantum and
        /// rotating wallets). Reveals the pre-committed `generation + 1` public key, verifies
        /// its Proof of Possession, commits `generation + 2`, and schedules an immediate
        /// GRANDPA `set_id` increment so peers seamlessly transition verification keys.
        #[pallet::call_index(3)]
        #[pallet::weight(T::WeightInfo::advance_grandpa_key_generation())]
        pub fn advance_grandpa_key_generation(
            origin: OriginFor<T>,
            authority_id: AuthorityIdHash,
            pop: ProofOfPossession,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            let controller =
                ValidatorControllers::<T>::get(authority_id).ok_or(Error::<T>::NotController)?;
            ensure!(who == controller, Error::<T>::NotController);
            ensure!(
                PendingGrandpaChange::<T>::get().is_none(),
                Error::<T>::GrandpaChangePending
            );

            let mut record =
                GrandpaRecords::<T>::get(authority_id).ok_or(Error::<T>::UnknownAuthority)?;
            let profile = record.descriptor.profile;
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
            let revealed_comm =
                key_commitment(ConsensusRole::Grandpa, profile, pop.public_key.as_slice())
                    .map_err(|_| Error::<T>::InvalidPublicKey)?;
            ensure!(
                revealed_comm == expected_comm,
                Error::<T>::InvalidProofOfPossession
            );
            ensure!(verify_pop(&pop), Error::<T>::InvalidProofOfPossession);

            record.generation = next_gen;
            record.current_commitment = revealed_comm;
            record.active_public_key = Some(pop.public_key.clone());
            record.next_commitment = pop.next_commitment;

            // Rebuild authority inputs & schedule immediate set_id bump at block finalization.
            // Do not mutate `GrandpaRecords` until `on_finalize` enacts `next_set_id` so the
            // active set record remains consistent with `GrandpaSetId` throughout block execution.
            let current_list = GrandpaAuthorities::<T>::get();
            let mut next_inputs =
                BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
            let mut digest_list = Vec::with_capacity(current_list.len());
            let mut merkle_leaves = Vec::with_capacity(current_list.len());
            for (id, weight) in current_list.iter() {
                let rec = if *id == authority_id {
                    record.clone()
                } else {
                    GrandpaRecords::<T>::get(id).ok_or(Error::<T>::UnknownAuthority)?
                };
                let active_pk = rec
                    .active_public_key
                    .clone()
                    .ok_or(Error::<T>::InvalidPublicKey)?;
                merkle_leaves.push((*id, rec.descriptor.profile, rec.current_commitment, *weight));
                digest_list.push((*id, *weight));
                next_inputs
                    .try_push(GrandpaAuthorityInput {
                        descriptor: rec.descriptor,
                        active_public_key: active_pk,
                        next_commitment: rec.next_commitment,
                        weight: *weight,
                    })
                    .map_err(|_| Error::<T>::InvalidDescriptor)?;
            }

            let pk_merkle_root = authority_set_pk_root(&merkle_leaves);
            let next_set_id = GrandpaSetId::<T>::get()
                .checked_add(1)
                .ok_or(Error::<T>::CounterOverflow)?;
            let now = frame_system::Pallet::<T>::block_number();
            let active = PqGrandpaActive::<T>::get();

            PendingGrandpaChange::<T>::put(PendingGrandpaChangeRecord {
                scheduled_at: now,
                delay: Zero::zero(),
                next_set_id,
                activate: active,
                next_authorities: next_inputs,
                pk_merkle_root,
            });

            frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                PQ_GRANDPA_ENGINE_ID,
                PqGrandpaConsensusLog::ScheduledChange {
                    set_id: next_set_id,
                    next_authorities: digest_list,
                    pk_merkle_root,
                    delay: 0,
                }
                .encode(),
            ));
            Self::deposit_event(Event::PqGrandpaKeyGenerationAdvanced {
                authority_id,
                new_generation: next_gen,
                next_set_id,
            });
            Ok(())
        }

        /// Rotate a validator's Aura or GRANDPA key to a new descriptor/profile (e.g. upgrading
        /// from rotating classical to fixed/rotating ML-DSA-65 or Falcon-1024).
        ///
        /// Callable by the authority's registered controller wallet with a valid Proof of Possession.
        #[pallet::call_index(4)]
        #[pallet::weight(T::WeightInfo::rotate_controller_consensus_key())]
        pub fn rotate_controller_consensus_key(
            origin: OriginFor<T>,
            role: ConsensusRole,
            old_authority_id: AuthorityIdHash,
            new_descriptor: ConsensusDescriptor,
            pop: ProofOfPossession,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            let controller = ValidatorControllers::<T>::get(old_authority_id)
                .ok_or(Error::<T>::NotController)?;
            ensure!(who == controller, Error::<T>::NotController);

            ensure!(
                new_descriptor.is_valid() && new_descriptor.role == role,
                Error::<T>::InvalidDescriptor
            );
            let new_id = new_descriptor.authority_id();
            ensure!(
                new_id != old_authority_id,
                Error::<T>::AuthorityAlreadyExists
            );

            let profile = new_descriptor.profile;
            ensure!(
                pop.authority_id == new_id
                    && pop.role == role
                    && pop.profile == profile
                    && pop.generation == 0,
                Error::<T>::InvalidProofOfPossession
            );
            let comm0 = key_commitment(role, profile, pop.public_key.as_slice())
                .map_err(|_| Error::<T>::InvalidPublicKey)?;
            ensure!(
                comm0 == new_descriptor.initial_commitment,
                Error::<T>::InvalidProofOfPossession
            );
            ensure!(verify_pop(&pop), Error::<T>::InvalidProofOfPossession);

            match role {
                ConsensusRole::Aura => {
                    ensure!(
                        !AuraRecords::<T>::contains_key(new_id),
                        Error::<T>::AuthorityAlreadyExists
                    );
                    let mut list = AuraAuthorities::<T>::get();
                    let pos = list
                        .iter()
                        .position(|id| *id == old_authority_id)
                        .ok_or(Error::<T>::UnknownAuthority)?;
                    if let Some(slot) = list.get_mut(pos) {
                        *slot = new_id;
                    }
                    AuraRecords::<T>::remove(old_authority_id);
                    // For rotating Aura, keep generation 1 staged via pop.next_commitment since
                    // pop disclosed generation 0's public key on-chain!
                    let (generation, current_commitment, active_public_key) =
                        if profile.is_rotating() {
                            let next = pop
                                .next_commitment
                                .ok_or(Error::<T>::InvalidNextCommitment)?;
                            (1u64, next, None)
                        } else {
                            (0u64, comm0, Some(pop.public_key.clone()))
                        };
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
                    AuraAuthorities::<T>::put(list.clone());
                    let root = Self::recompute_aura_pk_root();
                    ValidatorControllers::<T>::remove(old_authority_id);
                    ValidatorControllers::<T>::insert(new_id, who);
                    frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                        PQ_AURA_ENGINE_ID,
                        PqAuraConsensusLog::AuthoritiesChange {
                            authorities: list.into_inner(),
                            pk_merkle_root: root,
                        }
                        .encode(),
                    ));
                }
                ConsensusRole::Grandpa => {
                    ensure!(
                        PendingGrandpaChange::<T>::get().is_none(),
                        Error::<T>::GrandpaChangePending
                    );
                    ensure!(
                        !GrandpaRecords::<T>::contains_key(new_id),
                        Error::<T>::AuthorityAlreadyExists
                    );
                    let current_list = GrandpaAuthorities::<T>::get();
                    let mut next_inputs =
                        BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
                    let mut digest_list = Vec::with_capacity(current_list.len());
                    let mut merkle_leaves = Vec::with_capacity(current_list.len());
                    let mut found = false;

                    for (id, weight) in current_list.iter() {
                        if *id == old_authority_id {
                            found = true;
                            merkle_leaves.push((new_id, profile, comm0, *weight));
                            digest_list.push((new_id, *weight));
                            next_inputs
                                .try_push(GrandpaAuthorityInput {
                                    descriptor: new_descriptor,
                                    active_public_key: pop.public_key.clone(),
                                    next_commitment: pop.next_commitment,
                                    weight: *weight,
                                })
                                .map_err(|_| Error::<T>::InvalidDescriptor)?;
                        } else {
                            let rec =
                                GrandpaRecords::<T>::get(id).ok_or(Error::<T>::UnknownAuthority)?;
                            let active_pk = rec
                                .active_public_key
                                .clone()
                                .ok_or(Error::<T>::InvalidPublicKey)?;
                            merkle_leaves.push((
                                *id,
                                rec.descriptor.profile,
                                rec.current_commitment,
                                *weight,
                            ));
                            digest_list.push((*id, *weight));
                            next_inputs
                                .try_push(GrandpaAuthorityInput {
                                    descriptor: rec.descriptor,
                                    active_public_key: active_pk,
                                    next_commitment: rec.next_commitment,
                                    weight: *weight,
                                })
                                .map_err(|_| Error::<T>::InvalidDescriptor)?;
                        }
                    }
                    ensure!(found, Error::<T>::UnknownAuthority);

                    let pk_merkle_root = authority_set_pk_root(&merkle_leaves);
                    let next_set_id = GrandpaSetId::<T>::get()
                        .checked_add(1)
                        .ok_or(Error::<T>::CounterOverflow)?;
                    let now = frame_system::Pallet::<T>::block_number();
                    PendingGrandpaChange::<T>::put(PendingGrandpaChangeRecord {
                        scheduled_at: now,
                        delay: Zero::zero(),
                        next_set_id,
                        activate: PqGrandpaActive::<T>::get(),
                        next_authorities: next_inputs,
                        pk_merkle_root,
                    });
                    ValidatorControllers::<T>::remove(old_authority_id);
                    ValidatorControllers::<T>::insert(new_id, who);
                    frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                        PQ_GRANDPA_ENGINE_ID,
                        PqGrandpaConsensusLog::ScheduledChange {
                            set_id: next_set_id,
                            next_authorities: digest_list,
                            pk_merkle_root,
                            delay: 0,
                        }
                        .encode(),
                    ));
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

        /// Submit an unsigned PQ/rotating GRANDPA equivocation proof verified in Wasm.
        #[pallet::call_index(5)]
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
                    .and_provides((proof.set_id, proof.round, proof.authority_id))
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
    /// Whether PQ/rotating Aura block production is currently active.
    pub fn is_pq_aura_active() -> bool {
        PqAuraActive::<T>::get()
    }

    /// Whether PQ/rotating GRANDPA finality is currently active.
    pub fn is_pq_grandpa_active() -> bool {
        PqGrandpaActive::<T>::get()
    }

    /// Current monotonic PQ GRANDPA authority-set ID.
    pub fn grandpa_set_id() -> SetId {
        GrandpaSetId::<T>::get()
    }

    /// Current 32-byte Merkle root over the active PQ GRANDPA authority commitments.
    pub fn grandpa_pk_merkle_root() -> [u8; 32] {
        GrandpaPkMerkleRoot::<T>::get()
    }

    /// Look up a single Aura authority record by permanent 32-byte ID.
    pub fn aura_record(authority_id: AuthorityIdHash) -> Option<AuthorityRecord> {
        AuraRecords::<T>::get(authority_id)
    }

    /// Extract the `PqAuraPreDigest` from the current block header digests, if present.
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

    /// Return the current PQ/rotating Aura authority records in slot order.
    pub fn aura_authority_records() -> Vec<AuthorityRecord> {
        AuraAuthorities::<T>::get()
            .iter()
            .filter_map(AuraRecords::<T>::get)
            .collect()
    }

    /// Return the active PQ/rotating GRANDPA authority records paired with weights.
    pub fn grandpa_authority_records() -> Vec<(AuthorityRecord, AuthorityWeight)> {
        GrandpaAuthorities::<T>::get()
            .iter()
            .filter_map(|(id, w)| GrandpaRecords::<T>::get(id).map(|rec| (rec, *w)))
            .collect()
    }

    /// Resolve the current block's PQ Aura authority ID from the pre-runtime digest.
    pub fn current_aura_author() -> Option<AuthorityIdHash> {
        if !PqAuraActive::<T>::get() {
            return None;
        }
        let pre = Self::extract_pq_aura_pre_digest()?;
        let authorities = AuraAuthorities::<T>::get();
        let idx = pre.slot.checked_rem(authorities.len() as u64)? as usize;
        authorities.get(idx).copied()
    }

    /// Resolve the `slot + offset` PQ Aura authority ID (used by `pallet-shield` ML-KEM-768).
    pub fn future_aura_author(slot_offset: u64) -> Option<AuthorityIdHash> {
        if !PqAuraActive::<T>::get() {
            return None;
        }
        let pre = Self::extract_pq_aura_pre_digest()?;
        let target_slot = pre.slot.checked_add(slot_offset)?;
        let authorities = AuraAuthorities::<T>::get();
        let idx = target_slot.checked_rem(authorities.len() as u64)? as usize;
        authorities.get(idx).copied()
    }

    fn apply_aura_authorities(
        authorities: BoundedVec<AuraAuthorityInput, T::MaxAuraAuthorities>,
        activate: bool,
    ) -> Result<(Vec<AuthorityIdHash>, [u8; 32]), DispatchError> {
        ensure!(!authorities.is_empty(), Error::<T>::EmptyAuthorities);
        let mut new_ids = BoundedVec::<AuthorityIdHash, T::MaxAuraAuthorities>::new();
        let mut new_records = Vec::with_capacity(authorities.len());
        let mut merkle_leaves = Vec::with_capacity(authorities.len());

        for entry in authorities.into_iter() {
            let desc = entry.descriptor;
            ensure!(
                desc.is_valid() && desc.role == ConsensusRole::Aura,
                Error::<T>::InvalidDescriptor
            );
            let id = desc.authority_id();
            ensure!(!new_ids.contains(&id), Error::<T>::DuplicateAuthority);

            let active_public_key = if desc.profile.is_fixed() {
                let pk = entry
                    .public_key
                    .ok_or(Error::<T>::InvalidFixedProfileInput)?;
                ensure!(
                    validate_public_key(desc.profile, pk.as_slice()),
                    Error::<T>::InvalidPublicKey
                );
                let comm = key_commitment(ConsensusRole::Aura, desc.profile, pk.as_slice())
                    .map_err(|_| Error::<T>::InvalidPublicKey)?;
                ensure!(
                    comm == desc.initial_commitment,
                    Error::<T>::InvalidPublicKey
                );
                Some(pk)
            } else {
                ensure!(
                    entry.public_key.is_none(),
                    Error::<T>::RotatingAuraMustNotDiscloseInitialKey
                );
                None
            };

            merkle_leaves.push((id, desc.profile, desc.initial_commitment, 1u64));
            new_records.push(AuthorityRecord {
                authority_id: id,
                descriptor: desc,
                generation: 0,
                current_commitment: desc.initial_commitment,
                active_public_key,
                next_commitment: None,
            });
            new_ids
                .try_push(id)
                .map_err(|_| Error::<T>::InvalidDescriptor)?;
        }

        // Remove stale authority records no longer in the active set.
        for old_id in AuraAuthorities::<T>::get().iter() {
            if !new_ids.contains(old_id) {
                AuraRecords::<T>::remove(old_id);
            }
        }
        for rec in new_records {
            AuraRecords::<T>::insert(rec.authority_id, rec);
        }

        let root = authority_set_pk_root(&merkle_leaves);
        AuraAuthorities::<T>::put(new_ids.clone());
        AuraPkMerkleRoot::<T>::put(root);
        PqAuraActive::<T>::put(activate);
        Ok((new_ids.into_inner(), root))
    }

    fn validate_grandpa_authorities(
        authorities: &BoundedVec<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>,
    ) -> Result<(Vec<(AuthorityIdHash, AuthorityWeight)>, [u8; 32]), DispatchError> {
        ensure!(!authorities.is_empty(), Error::<T>::EmptyAuthorities);
        let mut seen = Vec::with_capacity(authorities.len());
        let mut digest_list = Vec::with_capacity(authorities.len());
        let mut merkle_leaves = Vec::with_capacity(authorities.len());

        for entry in authorities.iter() {
            ensure!(entry.weight > 0, Error::<T>::ZeroAuthorityWeight);
            let desc = entry.descriptor;
            ensure!(
                desc.is_valid() && desc.role == ConsensusRole::Grandpa,
                Error::<T>::InvalidDescriptor
            );
            let id = desc.authority_id();
            ensure!(!seen.contains(&id), Error::<T>::DuplicateAuthority);
            seen.push(id);

            ensure!(
                validate_public_key(desc.profile, entry.active_public_key.as_slice()),
                Error::<T>::InvalidPublicKey
            );
            let comm = key_commitment(
                ConsensusRole::Grandpa,
                desc.profile,
                entry.active_public_key.as_slice(),
            )
            .map_err(|_| Error::<T>::InvalidPublicKey)?;
            ensure!(
                comm == desc.initial_commitment,
                Error::<T>::InvalidPublicKey
            );

            if desc.profile.is_rotating() {
                let next = entry
                    .next_commitment
                    .ok_or(Error::<T>::InvalidNextCommitment)?;
                ensure!(
                    next != [0u8; COMMITMENT_LEN] && next != comm,
                    Error::<T>::InvalidNextCommitment
                );
            } else {
                ensure!(
                    entry.next_commitment.is_none(),
                    Error::<T>::InvalidFixedProfileInput
                );
            }

            digest_list.push((id, entry.weight));
            merkle_leaves.push((id, desc.profile, comm, entry.weight));
        }

        Ok((digest_list, authority_set_pk_root(&merkle_leaves)))
    }

    fn apply_grandpa_authorities_now(
        authorities: BoundedVec<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>,
        set_id: SetId,
        activate: bool,
    ) -> DispatchResult {
        ensure!(!authorities.is_empty(), Error::<T>::EmptyAuthorities);
        let mut new_list =
            BoundedVec::<(AuthorityIdHash, AuthorityWeight), T::MaxGrandpaAuthorities>::new();
        let mut new_ids = Vec::with_capacity(authorities.len());
        let mut merkle_leaves = Vec::with_capacity(authorities.len());

        for entry in authorities.into_iter() {
            let id = entry.descriptor.authority_id();
            let comm = key_commitment(
                ConsensusRole::Grandpa,
                entry.descriptor.profile,
                entry.active_public_key.as_slice(),
            )
            .map_err(|_| Error::<T>::InvalidPublicKey)?;

            // Preserve unchanged generation on carry-over and advance by 1 when enacting a
            // pre-committed rotating key generation.
            let generation = GrandpaRecords::<T>::get(id)
                .filter(|prev| prev.descriptor == entry.descriptor)
                .map(|prev| {
                    if prev.current_commitment == comm {
                        prev.generation
                    } else if prev.next_commitment == Some(comm) {
                        prev.generation.saturating_add(1)
                    } else {
                        0
                    }
                })
                .unwrap_or(0);

            let record = AuthorityRecord {
                authority_id: id,
                descriptor: entry.descriptor,
                generation,
                current_commitment: comm,
                active_public_key: Some(entry.active_public_key),
                next_commitment: entry.next_commitment,
            };
            GrandpaRecords::<T>::insert(id, record.clone());
            GrandpaHistoricalRecords::<T>::insert(set_id, id, record);
            new_ids.push(id);
            merkle_leaves.push((id, entry.descriptor.profile, comm, entry.weight));
            new_list
                .try_push((id, entry.weight))
                .map_err(|_| Error::<T>::InvalidDescriptor)?;
        }

        for (old_id, _) in GrandpaAuthorities::<T>::get().iter() {
            if !new_ids.contains(old_id) {
                GrandpaRecords::<T>::remove(old_id);
            }
        }

        if let Some(expired_set) = set_id.checked_sub(MAX_HISTORICAL_GRANDPA_SETS.saturating_add(1))
        {
            let _ = GrandpaHistoricalRecords::<T>::clear_prefix(
                expired_set,
                T::MaxGrandpaAuthorities::get(),
                None,
            );
        }

        let pk_merkle_root = authority_set_pk_root(&merkle_leaves);
        GrandpaAuthorities::<T>::put(new_list.clone());
        GrandpaSetId::<T>::put(set_id);
        GrandpaPkMerkleRoot::<T>::put(pk_merkle_root);
        PqGrandpaActive::<T>::put(activate);

        Self::deposit_event(Event::PqGrandpaChangeEnacted {
            set_id,
            count: new_list.len() as u32,
            pk_merkle_root,
            active: activate,
        });
        Ok(())
    }

    fn recompute_aura_pk_root() -> [u8; 32] {
        let leaves: Vec<_> = AuraAuthorities::<T>::get()
            .iter()
            .filter_map(|id| {
                AuraRecords::<T>::get(id)
                    .map(|rec| (*id, rec.descriptor.profile, rec.current_commitment, 1u64))
            })
            .collect();
        let root = authority_set_pk_root(&leaves);
        AuraPkMerkleRoot::<T>::put(root);
        root
    }

    pub fn check_equivocation_proof(
        proof: &PqGrandpaEquivocationProof<T::Hash, BlockNumberFor<T>>,
    ) -> DispatchResult {
        let current_set = GrandpaSetId::<T>::get();
        let min_set = current_set.saturating_sub(MAX_HISTORICAL_GRANDPA_SETS);
        ensure!(
            proof.set_id <= current_set && proof.set_id >= min_set,
            Error::<T>::InvalidEquivocationProof
        );
        ensure!(
            !ReportedEquivocations::<T>::contains_key(
                (proof.set_id, proof.round),
                proof.authority_id
            ),
            Error::<T>::DuplicateEquivocationReport
        );
        let record = GrandpaHistoricalRecords::<T>::get(proof.set_id, proof.authority_id)
            .or_else(|| {
                if proof.set_id == current_set {
                    GrandpaRecords::<T>::get(proof.authority_id)
                } else {
                    None
                }
            })
            .ok_or(Error::<T>::InvalidEquivocationProof)?;
        ensure!(
            verify_grandpa_equivocation(&record, proof),
            Error::<T>::InvalidEquivocationProof
        );
        Ok(())
    }

    fn validate_and_record_equivocation(
        proof: &PqGrandpaEquivocationProof<T::Hash, BlockNumberFor<T>>,
    ) -> DispatchResult {
        Self::check_equivocation_proof(proof)?;
        ReportedEquivocations::<T>::insert((proof.set_id, proof.round), proof.authority_id, ());
        EquivocatedAuthorities::<T>::insert(proof.authority_id, proof.set_id);
        Self::deposit_event(Event::PqGrandpaEquivocationReported {
            set_id: proof.set_id,
            round: proof.round,
            authority_id: proof.authority_id,
        });

        // Immediately schedule removal of an equivocating authority when no change is pending
        // and at least one honest authority remains in the active GRANDPA set.
        if PendingGrandpaChange::<T>::get().is_none() {
            let current_list = GrandpaAuthorities::<T>::get();
            if current_list.len() > 1
                && current_list.iter().any(|(id, _)| *id == proof.authority_id)
            {
                let mut next_inputs =
                    BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
                let mut digest_list = Vec::with_capacity(current_list.len().saturating_sub(1));
                let mut merkle_leaves = Vec::with_capacity(current_list.len().saturating_sub(1));
                let mut valid = true;

                for (id, weight) in current_list.iter() {
                    if *id == proof.authority_id {
                        continue;
                    }
                    let Some(rec) = GrandpaRecords::<T>::get(id) else {
                        valid = false;
                        break;
                    };
                    let Some(active_pk) = rec.active_public_key.clone() else {
                        valid = false;
                        break;
                    };
                    merkle_leaves.push((
                        *id,
                        rec.descriptor.profile,
                        rec.current_commitment,
                        *weight,
                    ));
                    digest_list.push((*id, *weight));
                    if next_inputs
                        .try_push(GrandpaAuthorityInput {
                            descriptor: rec.descriptor,
                            active_public_key: active_pk,
                            next_commitment: rec.next_commitment,
                            weight: *weight,
                        })
                        .is_err()
                    {
                        valid = false;
                        break;
                    }
                }

                if valid
                    && !next_inputs.is_empty()
                    && let Some(next_set_id) = GrandpaSetId::<T>::get().checked_add(1)
                {
                    let pk_merkle_root = authority_set_pk_root(&merkle_leaves);
                    let now = frame_system::Pallet::<T>::block_number();
                    PendingGrandpaChange::<T>::put(PendingGrandpaChangeRecord {
                        scheduled_at: now,
                        delay: Zero::zero(),
                        next_set_id,
                        activate: PqGrandpaActive::<T>::get(),
                        next_authorities: next_inputs,
                        pk_merkle_root,
                    });
                    ValidatorControllers::<T>::remove(proof.authority_id);
                    frame_system::Pallet::<T>::deposit_log(DigestItem::Consensus(
                        PQ_GRANDPA_ENGINE_ID,
                        PqGrandpaConsensusLog::ScheduledChange {
                            set_id: next_set_id,
                            next_authorities: digest_list,
                            pk_merkle_root,
                            delay: 0,
                        }
                        .encode(),
                    ));
                    Self::deposit_event(Event::PqGrandpaOffenderRemoved {
                        authority_id: proof.authority_id,
                        set_id: proof.set_id,
                        next_set_id,
                    });
                }
            }
        }
        Ok(())
    }
}

impl<T: Config> OnTimestampSet<u64> for Pallet<T> {
    fn on_timestamp_set(moment: u64) {
        if !PqAuraActive::<T>::get() {
            return;
        }
        let slot_duration = T::SlotDurationMs::get();
        assert!(slot_duration > 0, "PQ Aura slot duration must be non-zero");
        let Some(pre) = Self::extract_pq_aura_pre_digest() else {
            panic!("PQ Aura block missing pre-runtime digest during on_timestamp_set");
        };
        let Some(timestamp_slot) = moment.checked_div(slot_duration) else {
            panic!("PQ Aura slot duration division failed");
        };
        assert!(
            pre.slot == timestamp_slot,
            "PQ Aura pre-digest slot {} differs from timestamp slot {}",
            pre.slot,
            timestamp_slot
        );
    }
}

impl<T: Config> FindAuthor<AuthorityIdHash> for Pallet<T> {
    fn find_author<'a, I>(digests: I) -> Option<AuthorityIdHash>
    where
        I: 'a + IntoIterator<Item = (ConsensusEngineId, &'a [u8])>,
    {
        if !PqAuraActive::<T>::get() {
            return None;
        }
        for (id, mut data) in digests {
            if id == PQ_AURA_ENGINE_ID
                && let Ok(pre) = PqAuraPreDigest::decode(&mut data)
            {
                let authorities = AuraAuthorities::<T>::get();
                let idx = pre.slot.checked_rem(authorities.len() as u64)? as usize;
                return authorities.get(idx).copied();
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
