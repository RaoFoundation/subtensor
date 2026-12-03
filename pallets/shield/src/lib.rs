// pallets/mev-shield/src/lib.rs
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::{boxed::Box, vec, vec::Vec};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    dispatch::{GetDispatchInfo, PostDispatchInfo},
    pallet_prelude::*,
    traits::{BalanceStatus, ConstU64, Currency, IsSubType, IsType, ReservableCurrency},
};
use frame_system::{ensure_none, ensure_root, ensure_signed, pallet_prelude::*};
use mev_shield_ibe_runtime_api::{
    DkgAuthorityInfo, DkgConsensusKeyKind, DkgConsensusSource, EpochDkgPlan, EpochDkgPublication,
};
use ml_kem::{
    Ciphertext, EncodedSizeUser, MlKem768, MlKem768Params,
    kem::{Decapsulate, DecapsulationKey},
};
use sp_io::hashing::twox_128;
use sp_runtime::{
    traits::{
        Applyable, Block as BlockT, Checkable, Dispatchable, Hash, SaturatedConversion, Saturating,
        Zero,
    },
    transaction_validity::{
        InvalidTransaction, TransactionSource, TransactionValidity, ValidTransaction,
    },
};
use stp_mev_shield_ibe::{
    BoundedDkgPublicShareAtoms, BoundedMasterPublicKey, COMPRESSED_MASTER_PUBLIC_KEY_LEN,
    IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID, IbeBlockDecryptionKeyPreRuntimeDigestData,
    IbeBlockDecryptionKeyV1, IbeEncryptedExtrinsicV1, IbeEpochPublicKey, IbeIdentityKind,
    IbePendingIdentity, KEY_ID_LEN, MAX_DKG_AUTHORITIES, MEV_SHIELD_IBE_VERSION,
    block_key_storage_key, ceil_two_thirds, conditional_key_storage_key, expected_dkg_atom_weights,
    threshold_atoms_for_active_stake,
};
use stp_shield::{
    INHERENT_IDENTIFIER, InherentType, LOG_TARGET, MLKEM768_ENC_KEY_LEN, ShieldEncKey,
    ShieldedTransaction,
};
use subtensor_macros::freeze_struct;

pub use pallet::*;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

pub mod weights;
pub use weights::WeightInfo;

#[cfg(test)]
pub mod mock;

#[cfg(test)]
mod tests;

mod extension;
mod migrations;

pub use extension::CheckShieldedTxValidity;

type MigrationKeyMaxLen = ConstU32<128>;

type ExtrinsicOf<Block> = <Block as BlockT>::Extrinsic;
type CheckedOf<T, Context> = <T as Checkable<Context>>::Checked;
type ApplyableCallOf<T> = <T as Applyable>::Call;

const MAX_EXTRINSIC_DEPTH: u32 = 8;

/// Weight for `store_encrypted`, intentionally set higher than the benchmark
/// to discourage abuse of the encrypted extrinsic queue.
const STORE_ENCRYPTED_WEIGHT: u64 = 20_000_000_000;

pub const IBE_TARGET_LOOKAHEAD_BLOCKS: u64 = 2;
pub const IBE_DKG_EPOCHS_AHEAD: u64 = 2;
/// Fixed-point denominator used by the queue-depth pricing curve.
pub const IBE_QUEUE_PRICE_SCALE: u128 = 1_000_000;
/// Full-queue multiplier for v2 encrypted submissions.
///
/// The MVP curve is convex: multiplier = 1 + (FULL - 1) * fill_ratio^2.
/// At 50% queue fill this is about 16.75x; near the hard cap it approaches 64x.
pub const IBE_QUEUE_PRICE_FULL_MULTIPLIER: u128 = 64;
/// Maximum lifetime for a conditional encrypted transaction in blocks.
///
/// This MVP caps pre-paid condition evaluation at 5,000 blocks to match the
/// Section 8 conditional-transaction launch profile and to bound storage plus
/// per-block evaluation work.
pub const MAX_CONDITIONAL_IBE_LIFETIME_BLOCKS: u32 = 5_000;

/// Fixed condition-evaluation weight charged once per pre-paid lifetime block.
pub const CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME: u64 = 1_000_000;
/// Per-byte, per-block storage-rent/backpressure weight for conditional entries.
pub const CONDITIONAL_IBE_STORAGE_RENT_WEIGHT_PER_BYTE_BLOCK: u64 = 128;
/// Per-block committee compensation premium reserved by conditional entries.
pub const CONDITIONAL_IBE_COMMITTEE_PREMIUM_WEIGHT_REF_TIME: u64 = 5_000_000;
/// Conservative verification weight per BLS12-381 pairing check during pre-runtime digest import.
pub const IBE_PAIRING_VERIFY_WEIGHT_REF_TIME: u64 = 10_000_000;
/// Conservative decryption weight per threshold-IBE ciphertext in on_initialize.
pub const IBE_DECRYPT_WEIGHT_REF_TIME: u64 = 10_000_000;
/// Maximum number of blocks a fired conditional entry with a missing key may block
/// plaintext non-operational transactions before plaintext liveness resumes.
pub const MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS: u64 = 4;

/// Generic conditional execution bounds & weights.
pub const MAX_CONDITION_INPUT_BYTES: u32 = 512;
pub const MAX_CONDITION_STORAGE_KEY_BYTES: u32 = 128;
pub const MAX_CONDITION_COMPARE_BYTES: u32 = 64;
pub const MAX_CONDITION_COMBINATOR_LEAVES: u32 = 8;
pub const MAX_CONDITION_GAS_LIMIT: u64 = 200_000;
pub const MAX_CONSECUTIVE_CONDITION_EVAL_ERRORS: u8 = 5;
/// Phase-1 epoch retention horizon for conditional encrypted transactions before §8.6 handoff.
pub const MAX_CONDITIONAL_RETENTION_EPOCHS: u64 = 3;
/// Maximum lifetime for `KeeperTriggered` conditional entries (bounded further by retention horizon).
pub const MAX_KEEPER_CONDITIONAL_LIFETIME_BLOCKS: u32 = 50_000;
/// Maximum total per-block `ref_time` across all live `AutoPoll` conditional entries (100 ms).
pub const MAX_CONDITIONAL_AUTOPOLL_WEIGHT_PER_BLOCK: u64 = 100_000_000_000;
/// Maximum live `KeeperTriggered` conditional entries (zero per-block `on_initialize` CPU).
pub const MAX_KEEPER_CONDITIONAL_ENTRIES: u32 = 10_000;
pub const CONDITIONAL_STORAGE_COMPARE_EVAL_WEIGHT_REF_TIME: u64 = 25_000_000;
pub const CONDITIONAL_STORAGE_COMPARE_PROOF_SIZE: u64 = 4_096;
pub const CONDITIONAL_EVM_BASE_OVERHEAD_REF_TIME: u64 = 150_000_000;
pub const CONDITIONAL_EVM_WEIGHT_PER_GAS_ESTIMATE: u64 = 40_000;
pub const CONDITIONAL_EVM_PROOF_SIZE_PER_GAS: u64 = 16;

/// Result of evaluating a generic user-supplied on-chain condition.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum ConditionEvalOutcome {
    /// Condition is not yet satisfied.
    False,
    /// Condition is satisfied and the entry should transition to `Fired`.
    True,
    /// Evaluation failed deterministically (e.g. EVM revert, OOG, bad ABI return, missing code).
    Error,
}

/// Validation error returned by `ConditionEvaluator::validate_and_weight`.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum ConditionValidationError {
    /// Syntax, bounds, gas limit, or unauthorized storage key violation.
    InvalidCondition,
    /// Condition variant is not enabled on this runtime evaluator.
    UnsupportedCondition,
}

/// Generic trait decoupled from EVM / storage / application specifics.
///
/// The runtime implements this once for generic user-supplied primitives (`AtBlock`,
/// `EvmStaticCall`, `StorageCompare`, and flat `Combinator`); individual use cases never
/// need dedicated pallet `impl` blocks.
pub trait ConditionEvaluator<AccountId> {
    /// Validate syntax, bounds, and compute worst-case per-evaluation `Weight`
    /// (both `ref_time` and `proof_size`).
    fn validate_and_weight(
        submitter: Option<&AccountId>,
        condition: &ConditionalIbeCondition,
        trigger_mode: TriggerMode,
        now: u64,
    ) -> Result<Weight, ConditionValidationError>;

    /// Pure, deterministic, side-effect-free evaluation of a user-supplied condition.
    /// Implementations MUST NOT persist any state changes or events.
    fn evaluate(condition: &ConditionalIbeCondition, now: u64) -> (ConditionEvalOutcome, Weight);
}

impl<AccountId> ConditionEvaluator<AccountId> for () {
    fn validate_and_weight(
        _submitter: Option<&AccountId>,
        condition: &ConditionalIbeCondition,
        _trigger_mode: TriggerMode,
        _now: u64,
    ) -> Result<Weight, ConditionValidationError> {
        conditional::validate_default_condition_and_weight(condition, false)
    }

    fn evaluate(condition: &ConditionalIbeCondition, now: u64) -> (ConditionEvalOutcome, Weight) {
        conditional::evaluate_default_condition(condition, now)
    }
}

pub trait IbeDkgAuthorityProvider {
    fn authorities_for_epoch(epoch: u64) -> Vec<DkgAuthorityInfo>;
    fn consensus_source_for_epoch(epoch: u64) -> DkgConsensusSource;

    fn verify_authority_signature(
        authority_id: &[u8],
        payload_hash: sp_core::H256,
        signature: &[u8],
    ) -> bool;
}

impl IbeDkgAuthorityProvider for () {
    fn authorities_for_epoch(_: u64) -> Vec<DkgAuthorityInfo> {
        Vec::new()
    }
    fn consensus_source_for_epoch(_: u64) -> DkgConsensusSource {
        DkgConsensusSource::PoaAuraRootValidators
    }

    fn verify_authority_signature(
        _authority_id: &[u8],
        _payload_hash: sp_core::H256,
        _signature: &[u8],
    ) -> bool {
        false
    }
}

pub fn store_encrypted_weight() -> Weight {
    Weight::from_parts(STORE_ENCRYPTED_WEIGHT, 0)
}

/// Return the v2 encrypted-submission price multiplier in fixed-point units.
///
/// This is the queue-depth backpressure curve required by the v2 spec. It is
/// intentionally convex so congestion becomes expensive well before the hard
/// queue cap binds, while an empty queue pays the normal base weight.
pub fn queue_depth_price_multiplier_microunits(pending_count: u32, max_pending: u32) -> u128 {
    if max_pending == 0 {
        return IBE_QUEUE_PRICE_SCALE;
    }

    let pending = u128::from(core::cmp::min(pending_count, max_pending));
    if pending == 0 {
        return IBE_QUEUE_PRICE_SCALE;
    }

    let capacity = u128::from(max_pending);
    let denominator = capacity.saturating_mul(capacity).max(1);
    let max_premium = IBE_QUEUE_PRICE_FULL_MULTIPLIER
        .saturating_sub(1)
        .saturating_mul(IBE_QUEUE_PRICE_SCALE);
    let premium_numerator = max_premium.saturating_mul(pending).saturating_mul(pending);
    let premium = premium_numerator
        .checked_div(denominator)
        .unwrap_or(max_premium)
        .min(max_premium);

    IBE_QUEUE_PRICE_SCALE.saturating_add(premium)
}

/// Apply the queue-depth pricing multiplier to a base dispatch weight.
pub fn queue_depth_priced_weight(base: Weight, pending_count: u32, max_pending: u32) -> Weight {
    let multiplier = queue_depth_price_multiplier_microunits(pending_count, max_pending);
    let capped_ref_time = u128::from(base.ref_time())
        .saturating_mul(multiplier)
        .checked_div(IBE_QUEUE_PRICE_SCALE)
        .unwrap_or(u128::MAX)
        .min(u128::from(u64::MAX));
    let ref_time = u64::try_from(capped_ref_time).unwrap_or(u64::MAX);

    Weight::from_parts(ref_time, base.proof_size())
}

/// Default implementation that always returns an error.
/// Trait for decrypting stored extrinsics before dispatch.
pub trait ExtrinsicDecryptor<RuntimeCall> {
    /// Decrypt the stored bytes and return the decoded RuntimeCall.
    fn decrypt(data: &[u8]) -> Result<RuntimeCall, DispatchError>;
}

impl<RuntimeCall> ExtrinsicDecryptor<RuntimeCall> for () {
    fn decrypt(_data: &[u8]) -> Result<RuntimeCall, DispatchError> {
        Err(DispatchError::Other("ExtrinsicDecryptor not implemented"))
    }
}

pub enum IbeDecryptOutcome<InnerExtrinsic> {
    NotReady,
    InvalidAfterKeyAvailable,
    Ready(InnerExtrinsic),
}

pub trait IbeEncryptedTxDecryptor<InnerExtrinsic> {
    fn decrypt(data: &[u8]) -> IbeDecryptOutcome<InnerExtrinsic>;

    /// Decrypt a generic conditional MEV Shield v2 ciphertext using the verified key
    /// for `(envelope.epoch, envelope.key_id, envelope.target_block /* not_before */, condition_hash)`.
    fn decrypt_conditional(
        data: &[u8],
        _condition_hash: sp_core::H256,
    ) -> IbeDecryptOutcome<InnerExtrinsic> {
        Self::decrypt(data)
    }
}

impl<InnerExtrinsic> IbeEncryptedTxDecryptor<InnerExtrinsic> for () {
    fn decrypt(_data: &[u8]) -> IbeDecryptOutcome<InnerExtrinsic> {
        IbeDecryptOutcome::InvalidAfterKeyAvailable
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct IbeAppliedExtrinsic {
    /// Total execution weight counted against `OnInitializeWeight`.
    pub consumed_weight: Weight,
    /// Portion of `consumed_weight` not already recorded in `frame_system::BlockWeight`
    /// by the inner extrinsic's own `CheckWeight` extension. Returning only this portion
    /// from `on_initialize` prevents double-counting signed inner extrinsics in `BlockWeight`.
    pub unaccounted_weight: Weight,
    pub success: bool,
}

pub trait DecryptedExtrinsicExecutor<AccountId, InnerExtrinsic> {
    /// Returns `true` iff `outer_submitter` is authorized to submit `inner` for
    /// decrypted execution in the MEVShield v2 queue.
    fn is_authorized_submitter(outer_submitter: &AccountId, inner: &InnerExtrinsic) -> bool;

    fn dispatch_info(inner: &InnerExtrinsic) -> Option<frame_support::dispatch::DispatchInfo>;

    fn apply(inner: InnerExtrinsic) -> IbeAppliedExtrinsic;
}

impl<AccountId, InnerExtrinsic> DecryptedExtrinsicExecutor<AccountId, InnerExtrinsic> for () {
    fn is_authorized_submitter(_outer_submitter: &AccountId, _inner: &InnerExtrinsic) -> bool {
        false
    }

    fn dispatch_info(_inner: &InnerExtrinsic) -> Option<frame_support::dispatch::DispatchInfo> {
        None
    }

    fn apply(_inner: InnerExtrinsic) -> IbeAppliedExtrinsic {
        IbeAppliedExtrinsic {
            consumed_weight: Weight::zero(),
            unaccounted_weight: Weight::zero(),
            success: false,
        }
    }
}

pub trait IbeKeyVerifier<HashT> {
    /// Validates that `point_bytes` is a valid, non-identity compressed BLS12-381 G2 point.
    fn validate_public_key_point(point_bytes: &[u8]) -> bool;

    fn verify_block_identity_key(
        genesis_hash: HashT,
        epoch_key: &IbeEpochPublicKey,
        target_block: u64,
        identity_decryption_key: &[u8],
    ) -> bool;

    /// Verifies either a per-block or a content-addressed conditional IBE decryption key.
    fn verify_identity_key(
        genesis_hash: HashT,
        epoch_key: &IbeEpochPublicKey,
        target_block: u64,
        identity_kind: IbeIdentityKind,
        identity_decryption_key: &[u8],
    ) -> bool {
        match identity_kind {
            IbeIdentityKind::Block => Self::verify_block_identity_key(
                genesis_hash,
                epoch_key,
                target_block,
                identity_decryption_key,
            ),
            IbeIdentityKind::Conditional { .. } => false,
        }
    }
}

impl<HashT> IbeKeyVerifier<HashT> for () {
    fn validate_public_key_point(point_bytes: &[u8]) -> bool {
        point_bytes.len() == COMPRESSED_MASTER_PUBLIC_KEY_LEN && point_bytes.iter().any(|&b| b != 0)
    }

    fn verify_block_identity_key(
        _genesis_hash: HashT,
        _epoch_key: &IbeEpochPublicKey,
        _target_block: u64,
        _identity_decryption_key: &[u8],
    ) -> bool {
        false
    }
}

enum PendingProcess {
    /// `(budget_weight, reported_weight)`
    Continue(Weight, Weight),
    /// `(budget_weight, reported_weight)`
    Break(Weight, Weight),
}
pub mod conditional;
mod deposits;
mod ibe;
#[frame_support::pallet]
pub mod pallet {
    use super::*;
    use crate::weights::WeightInfo;

    pub type BalanceOf<T> =
        <<T as Config>::Currency as Currency<<T as frame_system::Config>::AccountId>>::Balance;

    #[pallet::config]
    pub trait Config: frame_system::Config {
        /// The identifier type for an authority.
        type AuthorityId: Member + Parameter + MaybeSerializeDeserialize + MaxEncodedLen;

        /// A way to find the current and next block author.
        type FindAuthors: FindAuthors<Self>;

        /// The overarching call type for dispatching stored extrinsics.
        type RuntimeCall: Parameter
            + Dispatchable<RuntimeOrigin = Self::RuntimeOrigin, PostInfo = PostDispatchInfo>
            + GetDispatchInfo
            + IsSubType<Call<Self>>
            + IsType<<Self as frame_system::Config>::RuntimeCall>;

        /// Decryptor for stored extrinsics.
        type ExtrinsicDecryptor: ExtrinsicDecryptor<<Self as Config>::RuntimeCall>;

        /// Signed inner extrinsic decrypted by MEVShield v2 threshold IBE.
        type InnerExtrinsic: Parameter + Encode + Decode;

        /// Decryptor for MEVShield v2 threshold-IBE envelopes.
        type IbeEncryptedTxDecryptor: IbeEncryptedTxDecryptor<Self::InnerExtrinsic>;

        /// Applies decrypted signed inner extrinsics.
        type DecryptedExtrinsicExecutor: DecryptedExtrinsicExecutor<Self::AccountId, Self::InnerExtrinsic>;

        /// Verifies a reconstructed IBE block identity key against the epoch master public key.
        type IbeKeyVerifier: IbeKeyVerifier<Self::Hash>;

        /// Weight information for extrinsics in this pallet.
        type WeightInfo: WeightInfo;

        #[pallet::constant]
        type EpochLength: frame_support::traits::Get<u64>;
        #[pallet::constant]
        type MaxDkgAtoms: frame_support::traits::Get<u32>;
        #[pallet::constant]
        type MaxPendingIbePerSender: frame_support::traits::Get<u32>;

        /// Currency used to reserve v2 encrypted-submission deposits.
        type Currency: Currency<Self::AccountId> + ReservableCurrency<Self::AccountId>;

        /// Deposit reserved for every queued threshold-IBE encrypted transaction.
        #[pallet::constant]
        type SubmissionDeposit: Get<BalanceOf<Self>>;

        type IbeDkgAuthorityProvider: crate::IbeDkgAuthorityProvider;

        /// Generic runtime evaluator for user-supplied conditional predicates.
        type ConditionEvaluator: crate::ConditionEvaluator<Self::AccountId>;
    }

    #[pallet::pallet]
    #[pallet::without_storage_info]
    pub struct Pallet<T>(_);

    /// Current block author's ML-KEM-768 encapsulation key (internal, not for encryption).
    #[pallet::storage]
    pub type CurrentKey<T> = StorageValue<_, ShieldEncKey, OptionQuery>;

    /// Next block author's key, staged here before promoting to `CurrentKey`.
    #[pallet::storage]
    pub type PendingKey<T> = StorageValue<_, ShieldEncKey, OptionQuery>;

    /// Key users should encrypt with (N+2 author's key).
    #[pallet::storage]
    pub type NextKey<T> = StorageValue<_, ShieldEncKey, OptionQuery>;

    /// Per-author ML-KEM-768 encapsulation key, updated each time the author produces a block.
    #[pallet::storage]
    pub type AuthorKeys<T: Config> =
        StorageMap<_, Twox64Concat, T::AuthorityId, ShieldEncKey, OptionQuery>;

    /// Block number at which `PendingKey` is no longer valid (exclusive upper bound).
    /// Updated every block during rotation.
    #[pallet::storage]
    pub type PendingKeyExpiresAt<T: Config> = StorageValue<_, BlockNumberFor<T>, OptionQuery>;

    /// Block number at which `NextKey` is no longer valid (exclusive upper bound).
    /// Updated every block during rotation.
    #[pallet::storage]
    pub type NextKeyExpiresAt<T: Config> = StorageValue<_, BlockNumberFor<T>, OptionQuery>;

    /// Stores whether some migration has been run.
    #[pallet::storage]
    pub type HasMigrationRun<T: Config> =
        StorageMap<_, Identity, BoundedVec<u8, MigrationKeyMaxLen>, bool, ValueQuery>;

    /// Maximum size of a single encoded call.
    pub type MaxEncryptedCallSize = ConstU32<8192>;

    /// Default maximum number of pending extrinsics.
    pub type DefaultMaxPendingExtrinsics = ConstU32<100>;

    /// Configurable maximum number of pending extrinsics.
    /// Defaults to 100 if not explicitly set via `set_max_pending_extrinsics`.
    #[pallet::storage]
    pub type MaxPendingExtrinsicsLimit<T: Config> =
        StorageValue<_, u32, ValueQuery, DefaultMaxPendingExtrinsics>;

    /// Default extrinsic lifetime in blocks.
    pub const DEFAULT_EXTRINSIC_LIFETIME: u32 = 10;

    /// Configurable extrinsic lifetime (max block difference between submission and execution).
    /// Defaults to 10 blocks if not explicitly set.
    #[pallet::storage]
    pub type ExtrinsicLifetime<T: Config> =
        StorageValue<_, u32, ValueQuery, ConstU32<DEFAULT_EXTRINSIC_LIFETIME>>;

    /// Default maximum weight reserved for pre-user encrypted-queue drainage.
    pub const DEFAULT_ON_INITIALIZE_WEIGHT: u64 = 500_000_000_000;

    /// Absolute maximum weight for on_initialize: half the total block weight (2s of 4s).
    pub const MAX_ON_INITIALIZE_WEIGHT: u64 = 2_000_000_000_000;

    /// Configurable maximum weight reserved for pre-user encrypted-queue drainage.
    /// Defaults to 500_000_000_000 ref_time if not explicitly set.
    #[pallet::storage]
    pub type OnInitializeWeight<T: Config> =
        StorageValue<_, u64, ValueQuery, ConstU64<DEFAULT_ON_INITIALIZE_WEIGHT>>;

    /// Default maximum weight for a single extrinsic.
    pub const DEFAULT_MAX_EXTRINSIC_WEIGHT: u64 = 50_000_000_000;

    /// Configurable maximum weight for a single extrinsic dispatched during pre-user drainage.
    /// Extrinsics exceeding this limit are removed from the queue.
    #[pallet::storage]
    pub type MaxExtrinsicWeight<T: Config> =
        StorageValue<_, u64, ValueQuery, ConstU64<DEFAULT_MAX_EXTRINSIC_WEIGHT>>;

    /// A pending extrinsic stored for later execution.
    #[freeze_struct("f13d2a9d7bd4767d")]
    #[derive(Clone, Encode, Decode, TypeInfo, MaxEncodedLen, PartialEq, Debug)]
    #[scale_info(skip_type_params(T))]
    pub struct PendingExtrinsic<T: Config> {
        /// The account that submitted the extrinsic.
        pub who: T::AccountId,

        /// The encoded encrypted envelope/call data.
        pub encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,

        /// The block number when the extrinsic was submitted.
        pub submitted_at: BlockNumberFor<T>,
    }

    /// Storage map for encrypted extrinsics drained in on_initialize before user extrinsics.
    /// Uses u32 index for O(1) insertion and removal. Count is maintained automatically.
    #[pallet::storage]
    pub type PendingExtrinsics<T: Config> =
        CountedStorageMap<_, Identity, u32, PendingExtrinsic<T>, OptionQuery>;

    /// Next index to use when inserting a pending extrinsic (unique auto-increment).
    #[pallet::storage]
    pub type NextPendingExtrinsicIndex<T: Config> = StorageValue<_, u32, ValueQuery>;

    /// Lowest active pending queue index (prevents gap-induced stranding when
    /// entries are removed out of strict index order).
    #[pallet::storage]
    pub type HeadPendingExtrinsicIndex<T: Config> = StorageValue<_, u32, ValueQuery>;

    /// MEVShield v2 threshold-IBE epoch master public keys.

    #[freeze_struct("5a9a72dffce049d7")]
    #[derive(Clone, Encode, Decode, TypeInfo, MaxEncodedLen, PartialEq, Debug)]
    #[scale_info(skip_type_params(T))]
    pub struct PendingIbeMeta<T: Config> {
        pub epoch: u64,
        pub target_block: u64,
        pub key_id: [u8; KEY_ID_LEN],
        pub commitment: sp_core::H256,
        pub submitted_at: BlockNumberFor<T>,
        pub submitted_tx_index: u32,
        pub submitter: T::AccountId,
    }

    #[pallet::storage]
    pub type PendingIbeMetadata<T: Config> =
        StorageMap<_, Identity, u32, PendingIbeMeta<T>, OptionQuery>;
    #[pallet::storage]
    pub type PendingIbeCommitments<T: Config> =
        StorageMap<_, Blake2_128Concat, (T::AccountId, sp_core::H256), u32, OptionQuery>;
    #[pallet::storage]
    pub type PendingIbeBySubmitter<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, u32, ValueQuery>;

    /// Reserved deposits keyed by pending queue index.
    ///
    /// Each v2 encrypted queue entry reserves `SubmissionDeposit` from the
    /// submitter while the ciphertext waits for its scheduled block identity.
    /// The reserve is refunded only after a successful decrypted inner call and
    /// forfeited for decryptable invalid payloads or failed inner execution.
    #[pallet::storage]
    pub type PendingIbeSubmissionDeposits<T: Config> =
        StorageMap<_, Identity, u32, (T::AccountId, BalanceOf<T>), OptionQuery>;

    #[pallet::storage]
    pub type PublishedDkgOutputHashes<T: Config> =
        StorageMap<_, Twox64Concat, u64, sp_core::H256, OptionQuery>;

    /// Finalized NPoS/BABE validator authority snapshots for MEV Shield DKG.
    ///
    /// This storage is intentionally populated by the PoA->NPoS runtime transition
    /// migration once real session/BABE state exists. It is not a public user
    /// extrinsic and it is not derived from the PoA fallback path.
    #[pallet::storage]
    pub type IbeNposDkgAuthoritySnapshots<T: Config> =
        StorageMap<_, Blake2_128Concat, u64, Vec<DkgAuthorityInfo>, ValueQuery>;
    #[pallet::storage]
    pub type IbeDkgAuthoritySnapshots<T: Config> =
        StorageMap<_, Twox64Concat, u64, Vec<DkgAuthorityInfo>, ValueQuery>;
    #[pallet::storage]
    pub type IbeDkgConsensusSources<T: Config> =
        StorageMap<_, Twox64Concat, u64, DkgConsensusSource, OptionQuery>;
    #[pallet::storage]
    pub type LatestPublishedIbeEpoch<T: Config> = StorageValue<_, u64, OptionQuery>;

    #[pallet::storage]
    pub type IbeEpochKeys<T: Config> =
        StorageMap<_, Twox64Concat, u64, IbeEpochPublicKey, OptionQuery>;

    /// Published/reconstructed MEVShield v2 block identity decryption keys.
    #[pallet::storage]
    pub type IbeBlockDecryptionKeys<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        (u64, u64, [u8; KEY_ID_LEN]),
        IbeBlockDecryptionKeyV1,
        OptionQuery,
    >;

    /// Published/reconstructed MEVShield v2 content-addressed conditional decryption keys,
    /// keyed by `(epoch, key_id, not_before_block, condition_hash)`.
    #[pallet::storage]
    pub type IbeConditionalDecryptionKeys<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        (u64, [u8; KEY_ID_LEN], u64, sp_core::H256),
        IbeBlockDecryptionKeyV1,
        OptionQuery,
    >;

    /// Active fired conditional identities awaiting key release / decryption, mapped to
    /// `(fired_at_block, active_entry_count)`. Allows `pending_ibe_identities` and pre-runtime
    /// digest key verification to operate in O(fired_groups) instead of scanning all pending entries.
    #[pallet::storage]
    pub type FiredConditionalIdentities<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        (u64, [u8; KEY_ID_LEN], u64, sp_core::H256),
        (u64, u32),
        OptionQuery,
    >;

    /// Replay guard recording conditional identity keys that have already been published on-chain.
    /// Prevents future submissions from encrypting under an already-public conditional identity.
    #[pallet::storage]
    pub type ReleasedConditionKeys<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        (u64, [u8; KEY_ID_LEN], u64, sp_core::H256),
        u64,
        OptionQuery,
    >;

    /// True only while the pallet is applying decrypted MEV Shield v2 queue entries.
    ///
    /// The transaction extension uses this guard to distinguish encrypted-queue
    /// execution from ordinary plaintext user transactions. Without it, a
    /// queued encrypted inner extrinsic would be rejected whenever another due
    /// encrypted entry remains behind it in the queue.
    #[pallet::storage]
    pub type IbeQueueDrainInProgress<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// O(1) cached no-preemption flag set by `on_initialize` when at least one due
    /// regular threshold-IBE queue entry could not be drained this block.
    #[pallet::storage]
    pub type HasDueIbeQueueHeadPending<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// O(1) cached no-preemption flag set by `on_initialize` when at least one fired
    /// conditional threshold-IBE entry within its preemption grace window could not
    /// be drained this block.
    #[pallet::storage]
    pub type HasFiredConditionalIbePending<T: Config> = StorageValue<_, bool, ValueQuery>;

    #[derive(
        Clone,
        Copy,
        Eq,
        PartialEq,
        Debug,
        Encode,
        Decode,
        DecodeWithMemTracking,
        TypeInfo,
        MaxEncodedLen,
    )]
    pub enum CompareOp {
        #[codec(index = 0)]
        Eq,
        #[codec(index = 1)]
        Ne,
        #[codec(index = 2)]
        Lt,
        #[codec(index = 3)]
        Le,
        #[codec(index = 4)]
        Gt,
        #[codec(index = 5)]
        Ge,
    }

    impl CompareOp {
        pub fn eval_u64(self, lhs: u64, rhs: u64) -> bool {
            match self {
                Self::Eq => lhs == rhs,
                Self::Ne => lhs != rhs,
                Self::Lt => lhs < rhs,
                Self::Le => lhs <= rhs,
                Self::Gt => lhs > rhs,
                Self::Ge => lhs >= rhs,
            }
        }

        pub fn eval_u128(self, lhs: u128, rhs: u128) -> bool {
            match self {
                Self::Eq => lhs == rhs,
                Self::Ne => lhs != rhs,
                Self::Lt => lhs < rhs,
                Self::Le => lhs <= rhs,
                Self::Gt => lhs > rhs,
                Self::Ge => lhs >= rhs,
            }
        }
    }

    #[derive(
        Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
    )]
    pub enum StorageCompareOp {
        #[codec(index = 0)]
        Exists,
        #[codec(index = 1)]
        NotExists,
        #[codec(index = 2)]
        EqBytes(BoundedVec<u8, ConstU32<MAX_CONDITION_COMPARE_BYTES>>),
        #[codec(index = 3)]
        U64 { op: CompareOp, value: u64 },
        #[codec(index = 4)]
        U128 { op: CompareOp, value: u128 },
    }

    #[derive(
        Clone,
        Copy,
        Eq,
        PartialEq,
        Debug,
        Encode,
        Decode,
        DecodeWithMemTracking,
        TypeInfo,
        MaxEncodedLen,
    )]
    pub enum CombinatorOp {
        #[codec(index = 0)]
        All,
        #[codec(index = 1)]
        Any,
        #[codec(index = 2)]
        Not,
    }

    #[derive(
        Clone,
        Copy,
        Default,
        Eq,
        PartialEq,
        Debug,
        Encode,
        Decode,
        DecodeWithMemTracking,
        TypeInfo,
        MaxEncodedLen,
    )]
    pub enum TriggerMode {
        /// Automatically polled every block in `on_initialize` (censorship-resistant, budget-capped).
        #[default]
        #[codec(index = 0)]
        AutoPoll,
        /// Zero per-block `on_initialize` CPU; evaluated on-chain when poked via `trigger_conditional`
        /// (with an optional user-funded bounty paid to the caller who triggers or cleans up).
        #[codec(index = 1)]
        KeeperTriggered { keeper_bounty: u128 },
    }

    /// Non-recursive generic leaf condition used directly or composed inside `Combinator`.
    #[derive(
        Clone, Eq, PartialEq, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
    )]
    pub enum ConditionalLeaf {
        #[codec(index = 0)]
        AtBlock { block: u64 },
        #[codec(index = 1)]
        EvmStaticCall {
            target: sp_core::H160,
            input: BoundedVec<u8, ConstU32<MAX_CONDITION_INPUT_BYTES>>,
            gas_limit: u64,
        },
        #[codec(index = 2)]
        StorageCompare {
            key: BoundedVec<u8, ConstU32<MAX_CONDITION_STORAGE_KEY_BYTES>>,
            op: StorageCompareOp,
        },
    }

    impl ConditionalLeaf {
        pub fn estimated_eval_weight(&self) -> Weight {
            match self {
                Self::AtBlock { .. } => Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0),
                Self::StorageCompare { .. } => Weight::from_parts(
                    CONDITIONAL_STORAGE_COMPARE_EVAL_WEIGHT_REF_TIME,
                    CONDITIONAL_STORAGE_COMPARE_PROOF_SIZE,
                ),
                Self::EvmStaticCall { gas_limit, .. } => {
                    let capped_gas = (*gas_limit).min(MAX_CONDITION_GAS_LIMIT);
                    let ref_time = CONDITIONAL_EVM_BASE_OVERHEAD_REF_TIME.saturating_add(
                        capped_gas.saturating_mul(CONDITIONAL_EVM_WEIGHT_PER_GAS_ESTIMATE),
                    );
                    let proof_size = capped_gas
                        .saturating_mul(CONDITIONAL_EVM_PROOF_SIZE_PER_GAS)
                        .saturating_add(8_192);
                    Weight::from_parts(ref_time, proof_size)
                }
            }
        }
    }

    /// Section 8 generic user-supplied conditional encrypted transaction predicate.
    ///
    /// - `AtBlock` (`index = 0`): zero-overhead block-height gate (backwards-compatible).
    /// - `EvmStaticCall` (`index = 1`): arbitrary read-only Solidity / Subtensor-precompile call
    ///   executed in EVM `STATICCALL` mode inside a rolled-back transaction boundary.
    /// - `StorageCompare` (`index = 2`): native Substrate storage read + comparison against
    ///   whitelisted domain pallet prefixes without EVM VM startup overhead.
    /// - `Combinator` (`index = 3`): flat boolean combination (`All`/`Any`/`Not`, max 8 leaves),
    ///   enabling two-branch decoy limit orders, multi-clause governance, and compound triggers.
    /// - `index = 4`: reserved for optional future ink! / Revive read-only contract calls.
    #[derive(
        Clone, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, Eq, PartialEq, Debug,
    )]
    pub enum ConditionalIbeCondition {
        /// Fire once the current block is at least `block`.
        #[codec(index = 0)]
        AtBlock { block: u64 },
        /// Arbitrary user-defined read-only EVM call returning a 32-byte ABI-encoded `bool`.
        #[codec(index = 1)]
        EvmStaticCall {
            target: sp_core::H160,
            input: BoundedVec<u8, ConstU32<MAX_CONDITION_INPUT_BYTES>>,
            gas_limit: u64,
        },
        /// Ultra-cheap native storage comparison against a whitelisted Substrate storage key.
        #[codec(index = 2)]
        StorageCompare {
            key: BoundedVec<u8, ConstU32<MAX_CONDITION_STORAGE_KEY_BYTES>>,
            op: StorageCompareOp,
        },
        /// Flat boolean combinator over up to 8 non-recursive leaves.
        #[codec(index = 3)]
        Combinator {
            op: CombinatorOp,
            leaves: BoundedVec<ConditionalLeaf, ConstU32<MAX_CONDITION_COMBINATOR_LEAVES>>,
        },
    }

    impl ConditionalIbeCondition {
        pub fn condition_hash(&self) -> sp_core::H256 {
            sp_core::H256::from(sp_core::blake2_256(&self.encode()))
        }

        /// Returns `true` for generic predicates that use a content-addressed conditional
        /// IBE identity rather than a shared per-block identity.
        pub fn uses_conditional_identity(&self) -> bool {
            !matches!(self, Self::AtBlock { .. })
        }

        pub fn identity_kind(&self, not_before_block: u64) -> IbeIdentityKind {
            if self.uses_conditional_identity() {
                IbeIdentityKind::Conditional {
                    condition_hash: self.condition_hash(),
                    not_before_block,
                }
            } else {
                IbeIdentityKind::Block
            }
        }

        pub fn fixed_target_block(&self) -> Option<u64> {
            match self {
                Self::AtBlock { block } => Some(*block),
                _ => None,
            }
        }

        pub fn target_block(&self) -> u64 {
            self.fixed_target_block().unwrap_or(0)
        }

        pub fn encoded_condition_len(&self) -> u64 {
            u64::try_from(self.encode().len()).unwrap_or(u64::MAX)
        }

        pub fn estimated_eval_weight(&self) -> Weight {
            match self {
                Self::AtBlock { .. } => Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0),
                Self::StorageCompare { .. } => Weight::from_parts(
                    CONDITIONAL_STORAGE_COMPARE_EVAL_WEIGHT_REF_TIME,
                    CONDITIONAL_STORAGE_COMPARE_PROOF_SIZE,
                ),
                Self::EvmStaticCall { gas_limit, .. } => {
                    let capped_gas = (*gas_limit).min(MAX_CONDITION_GAS_LIMIT);
                    let ref_time = CONDITIONAL_EVM_BASE_OVERHEAD_REF_TIME.saturating_add(
                        capped_gas.saturating_mul(CONDITIONAL_EVM_WEIGHT_PER_GAS_ESTIMATE),
                    );
                    let proof_size = capped_gas
                        .saturating_mul(CONDITIONAL_EVM_PROOF_SIZE_PER_GAS)
                        .saturating_add(8_192);
                    Weight::from_parts(ref_time, proof_size)
                }
                Self::Combinator { leaves, .. } => {
                    let mut total = Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);
                    for leaf in leaves.iter() {
                        total = total.saturating_add(leaf.estimated_eval_weight());
                    }
                    total
                }
            }
        }

        pub fn condition_eval_weight_ref_time(&self) -> u64 {
            self.estimated_eval_weight().ref_time()
        }

        pub fn is_fired(&self, current_block: u64) -> bool {
            match self {
                Self::AtBlock { block } => current_block >= *block,
                _ => false,
            }
        }
    }

    #[derive(
        Clone,
        Copy,
        Default,
        Eq,
        PartialEq,
        Debug,
        Encode,
        Decode,
        DecodeWithMemTracking,
        TypeInfo,
        MaxEncodedLen,
    )]
    pub enum ConditionalEntryState {
        #[default]
        #[codec(index = 0)]
        Pending,
        #[codec(index = 1)]
        Fired { fired_at: u64 },
    }

    /// A conditional encrypted entry stored separately from the regular v2 FIFO queue.
    #[freeze_struct("a8881228ecf68991")]
    #[derive(Clone, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Debug)]
    #[scale_info(skip_type_params(T))]
    pub struct PendingConditionalIbe<T: Config> {
        pub who: T::AccountId,
        pub encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
        pub condition: ConditionalIbeCondition,
        pub condition_hash: sp_core::H256,
        pub trigger_mode: TriggerMode,
        pub state: ConditionalEntryState,
        pub eval_weight: Weight,
        pub consecutive_eval_errors: u8,
        pub submitted_at: BlockNumberFor<T>,
        pub expires_at: u64,
        pub epoch: u64,
        /// For `AtBlock`: target block T. For generic conditions: `not_before_block`.
        pub target_block: u64,
        pub key_id: [u8; KEY_ID_LEN],
        pub commitment: sp_core::H256,
    }

    #[pallet::storage]
    pub type PendingConditionalIbeQueue<T: Config> =
        CountedStorageMap<_, Identity, u32, PendingConditionalIbe<T>, OptionQuery>;

    /// Indices that need `on_initialize` attention: all `Pending` `AutoPoll` entries plus
    /// all `Fired` entries (both `AutoPoll` and `KeeperTriggered`). Pending `KeeperTriggered`
    /// entries are intentionally absent, giving them zero per-block `on_initialize` overhead.
    #[pallet::storage]
    pub type ActiveConditionalWatchlist<T: Config> = StorageMap<_, Identity, u32, (), OptionQuery>;

    /// Total per-block evaluation weight currently committed across all `Pending` `AutoPoll` entries.
    #[pallet::storage]
    pub type ActiveAutoPollWeight<T: Config> = StorageValue<_, Weight, ValueQuery>;

    /// Number of currently queued `KeeperTriggered` conditional entries.
    #[pallet::storage]
    pub type PendingKeeperConditionalCount<T: Config> = StorageValue<_, u32, ValueQuery>;

    /// Reserved keeper bounties for `KeeperTriggered` entries, keyed by conditional queue index.
    #[pallet::storage]
    pub type PendingConditionalIbeKeeperBounties<T: Config> =
        StorageMap<_, Identity, u32, (T::AccountId, BalanceOf<T>), OptionQuery>;

    #[pallet::storage]
    pub type NextPendingConditionalIbeIndex<T: Config> = StorageValue<_, u32, ValueQuery>;

    #[pallet::storage]
    pub type PendingConditionalIbeCommitments<T: Config> =
        StorageMap<_, Blake2_128Concat, (T::AccountId, sp_core::H256), u32, OptionQuery>;

    #[pallet::storage]
    pub type PendingConditionalIbeBySubmitter<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, u32, ValueQuery>;

    #[pallet::storage]
    pub type PendingConditionalIbeSubmissionDeposits<T: Config> =
        StorageMap<_, Identity, u32, (T::AccountId, BalanceOf<T>), OptionQuery>;

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// Encrypted wrapper accepted.
        EncryptedSubmitted {
            id: T::Hash,
            who: T::AccountId,
        },
        /// Encrypted extrinsic was stored for later execution.
        ExtrinsicStored {
            index: u32,
            who: T::AccountId,
        },
        /// Extrinsic decode failed during on_initialize.
        ExtrinsicDecodeFailed {
            index: u32,
        },
        /// Extrinsic dispatch failed during on_initialize.
        ExtrinsicDispatchFailed {
            index: u32,
            error: DispatchError,
        },
        /// Extrinsic was successfully dispatched during on_initialize.
        ExtrinsicDispatched {
            index: u32,
        },
        /// Extrinsic expired (exceeded max block lifetime).
        ExtrinsicExpired {
            index: u32,
        },
        /// Extrinsic postponed due to missing key or weight limit.
        ExtrinsicPostponed {
            index: u32,
        },
        /// Maximum pending extrinsics limit was updated.
        MaxPendingExtrinsicsNumberSet {
            value: u32,
        },
        /// Maximum on_initialize weight was updated.
        OnInitializeWeightSet {
            value: u64,
        },
        /// Extrinsic lifetime was updated.
        ExtrinsicLifetimeSet {
            value: u32,
        },
        /// Maximum per-extrinsic weight was updated.
        MaxExtrinsicWeightSet {
            value: u64,
        },
        /// Extrinsic exceeded the per-extrinsic weight limit and was removed.
        ExtrinsicWeightExceeded {
            index: u32,
        },

        /// A v2 encrypted-submission deposit was reserved.
        IbeSubmissionDepositReserved {
            index: u32,
            who: T::AccountId,
            amount: BalanceOf<T>,
        },
        /// A v2 encrypted-submission deposit was refunded after successful inner execution.
        IbeSubmissionDepositRefunded {
            index: u32,
            who: T::AccountId,
            amount: BalanceOf<T>,
        },
        /// A v2 encrypted-submission deposit was forfeited after invalid or failed inner execution.
        IbeSubmissionDepositForfeited {
            index: u32,
            who: T::AccountId,
            amount: BalanceOf<T>,
        },
        /// MEVShield v2 IBE encrypted extrinsic accepted into the pending queue.
        IbeEncryptedSubmitted {
            index: u32,
            who: T::AccountId,
            epoch: u64,
            target_block: u64,
            key_id: [u8; KEY_ID_LEN],
            commitment: sp_core::H256,
        },
        /// MEVShield v2 IBE epoch master public key was set.
        IbeEpochPublicKeySet {
            epoch: u64,
            key_id: [u8; KEY_ID_LEN],
        },
        /// MEVShield v2 block identity decryption key was submitted.
        IbeBlockDecryptionKeySubmitted {
            epoch: u64,
            target_block: u64,
            key_id: [u8; KEY_ID_LEN],
        },
        IbeEpochDkgPublicKeyPublished {
            epoch: u64,
            key_id: [u8; KEY_ID_LEN],
            attested_weight: u128,
        },
        IbeDkgAuthoritySnapshotStored {
            epoch: u64,
            authority_count: u32,
        },
        IbeEpochKeyEmergencyExtended {
            source_epoch: u64,
            extended_epoch: u64,
            key_id: [u8; KEY_ID_LEN],
            new_last_block: u64,
        },

        /// A due MEVShield v2 entry could not decrypt because its block key is unavailable.
        IbeBlockKeyUnavailable {
            index: u32,
            epoch: u64,
            target_block: u64,
            key_id: [u8; KEY_ID_LEN],
        },

        /// MEVShield v2 encrypted extrinsic was invalid after the block key became available.
        IbeEncryptedExtrinsicInvalid {
            index: u32,
        },

        /// MEVShield v2 encrypted extrinsic consumed its canonical queue position.
        IbeEncryptedExtrinsicExecuted {
            index: u32,
            success: bool,
        },

        /// Conditional encrypted transaction accepted into the Section 8 queue.
        ConditionalIbeEncryptedSubmitted {
            index: u32,
            who: T::AccountId,
            target_block: u64,
            expires_at: u64,
            commitment: sp_core::H256,
        },
        /// Conditional encrypted transaction expired before its condition fired.
        ConditionalIbeExpired {
            index: u32,
        },
        /// Conditional encrypted transaction was invalid after its key became available.
        ConditionalIbeInvalid {
            index: u32,
        },
        /// Conditional encrypted transaction fired and consumed its queue position.
        ConditionalIbeExecuted {
            index: u32,
            success: bool,
        },
        /// Generic conditional identity decryption key verified and stored on-chain.
        IbeConditionalDecryptionKeySubmitted {
            epoch: u64,
            key_id: [u8; KEY_ID_LEN],
            not_before_block: u64,
            condition_hash: sp_core::H256,
        },
        /// Conditional predicate evaluated to `True` and unlocked its IBE identity for release.
        ConditionalIbeTriggered {
            index: u32,
            triggered_by: Option<T::AccountId>,
            fired_at: u64,
        },
        /// Submitter cancelled a pending conditional encrypted transaction before it fired.
        ConditionalIbeCancelled {
            index: u32,
            who: T::AccountId,
        },
        /// Conditional entry auto-expired after hitting consecutive evaluation errors.
        ConditionalIbeEvalFailed {
            index: u32,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// The announced ML-KEM encapsulation key length is invalid.
        BadEncKeyLen,
        /// Unreachable.
        Unreachable,
        /// Too many pending extrinsics in storage.
        TooManyPendingExtrinsics,
        /// Weight exceeds the absolute maximum (half of total block weight).
        WeightExceedsAbsoluteMax,
        /// Invalid MEVShield v2 IBE envelope.
        BadIbeEnvelope,
        /// Unknown MEVShield v2 IBE epoch.
        UnknownIbeEpoch,
        /// IBE key id does not match the epoch key.
        WrongIbeEpochKey,
        /// The encrypted target block is stale.
        StaleEncryptedTarget,
        /// The IBE block identity key has already been published.
        IbeKeyAlreadyPublished,
        /// IBE block identity key was submitted before its target block.
        IbeKeyTooEarly,
        /// Invalid IBE block identity decryption key.
        InvalidIbeBlockDecryptionKey,
        IbeEpochKeyInactive,
        InvalidIbeTargetWindow,
        DuplicateIbeCommitment,
        TooManyPendingIbeForSender,
        InvalidIbeFinalityPoint,
        BadIbeDkgPublication,
        BadIbeDkgAuthoritySnapshot,
        InsufficientIbeDkgAttestationWeight,
        IbeDkgPublicationAlreadyKnown,

        /// Invalid conditional encrypted-transaction condition or lifetime.
        InvalidConditionalIbeCondition,
        /// Conditional encrypted transaction was submitted after its expiry window.
        ConditionalIbeExpired,
        /// `MevShield::shieldable` cannot wrap another `MevShield` call.
        NestedShieldCallNotAllowed,
        /// `MevShield::shieldable` may only execute when decrypted from the MEV Shield queue.
        ShieldableCallMustBeEncrypted,
        /// Global per-block `AutoPoll` evaluation weight budget is full.
        AutoPollWeightBudgetExceeded,
        /// Submitted `AutoPoll` condition is already satisfied at admission time.
        ConditionAlreadySatisfied,
        /// Condition evaluated to `False` on `trigger_conditional`.
        ConditionNotMet,
        /// Condition evaluation reverted or returned malformed output.
        ConditionEvaluationFailed,
        /// Conditional queue entry does not exist.
        ConditionalEntryNotFound,
        /// Conditional entry has already fired and cannot be cancelled or re-triggered.
        ConditionalAlreadyFired,
        /// Conditional entry has not expired yet.
        ConditionalNotExpired,
        /// Caller is not the submitter of this conditional entry.
        NotConditionalSubmitter,
        /// Condition variant is not supported by the active `ConditionEvaluator`.
        UnsupportedCondition,
        /// This conditional IBE identity key has already been released on-chain.
        ConditionKeyAlreadyReleased,
        /// Too many pending `KeeperTriggered` conditional entries.
        TooManyKeeperConditionals,
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_initialize(_block_number: BlockNumberFor<T>) -> Weight {
            let mut budget_weight = Self::ensure_epoch_ahead_dkg_snapshots();
            budget_weight = budget_weight.saturating_add(Self::ensure_ibe_dkg_liveness());
            budget_weight =
                budget_weight.saturating_add(Self::ingest_ibe_block_key_preruntime_digests());
            let mut reported_weight = budget_weight;

            let (regular_budget, regular_reported) =
                Self::process_pending_extrinsics_after(budget_weight);
            budget_weight = budget_weight.saturating_add(regular_budget);
            reported_weight = reported_weight.saturating_add(regular_reported);

            let (_cond_budget, cond_reported) =
                Self::process_conditional_ibe_queue_after(budget_weight);
            reported_weight = reported_weight.saturating_add(cond_reported);

            reported_weight =
                reported_weight.saturating_add(Self::prune_stale_ibe_block_decryption_keys());
            reported_weight
        }

        fn on_runtime_upgrade() -> frame_support::weights::Weight {
            let mut weight = frame_support::weights::Weight::from_parts(0, 0);

            weight = weight.saturating_add(
                migrations::migrate_clear_v1_storage::migrate_clear_v1_storage::<T>(),
            );

            weight
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Rotate the key chain and announce the current author's ML-KEM encapsulation key.
        ///
        /// Called as an inherent every block. `enc_key` is `None` on node failure,
        /// which removes the author from future shielded tx eligibility.
        ///
        /// Key rotation order (using pre-update AuthorKeys):
        /// 1. CurrentKey ← PendingKey
        /// 2. PendingKey ← NextKey
        /// 3. NextKey ← next-next author's key (user-facing)
        /// 4. AuthorKeys[current] ← announced key
        #[pallet::call_index(0)]
        #[pallet::weight(T::WeightInfo::announce_next_key())]
        pub fn announce_next_key(
            origin: OriginFor<T>,
            enc_key: Option<ShieldEncKey>,
        ) -> DispatchResult {
            ensure_none(origin)?;

            let author = T::FindAuthors::find_current_author().ok_or(Error::<T>::Unreachable)?;
            let now = <frame_system::Pallet<T>>::block_number();

            // 1. CurrentKey ← PendingKey
            if let Some(pending_key) = PendingKey::<T>::take() {
                CurrentKey::<T>::put(pending_key);
            } else {
                CurrentKey::<T>::kill();
            }

            // 2. PendingKey ← NextKey (what was N+2 last block is now N+1)
            if let Some(next_key) = NextKey::<T>::take() {
                PendingKey::<T>::put(next_key);
            } else {
                PendingKey::<T>::kill();
            }

            // 3. NextKey ← next-next author's key
            if let Some(next_next_author) = T::FindAuthors::find_next_next_author()
                && let Some(key) = AuthorKeys::<T>::get(&next_next_author)
            {
                NextKey::<T>::put(key);
            } else {
                NextKey::<T>::kill();
            }

            // 4. Update AuthorKeys after rotations for consistent reads above.
            if let Some(enc_key) = &enc_key {
                ensure!(
                    enc_key.len() == MLKEM768_ENC_KEY_LEN,
                    Error::<T>::BadEncKeyLen
                );
                AuthorKeys::<T>::insert(&author, enc_key.clone());
            } else {
                AuthorKeys::<T>::remove(&author);
            }

            // 5. Set expiration blocks for user-facing keys.
            if PendingKey::<T>::get().is_some() {
                PendingKeyExpiresAt::<T>::put(now.saturating_add(2u32.into()));
            } else {
                PendingKeyExpiresAt::<T>::kill();
            }
            if NextKey::<T>::get().is_some() {
                NextKeyExpiresAt::<T>::put(now.saturating_add(3u32.into()));
            } else {
                NextKeyExpiresAt::<T>::kill();
            }

            Ok(())
        }

        /// Users submit an encrypted wrapper.
        ///
        /// v1:
        /// ciphertext = key_hash || kem_len || kem_ct || nonce || aead_ct
        ///
        /// v2:
        /// ciphertext is SCALE(IbeEncryptedExtrinsicV1), prefixed with the v2 magic.
        #[pallet::call_index(1)]
        #[pallet::weight(Pallet::<T>::submit_encrypted_dispatch_weight(ciphertext.as_slice()))]
        pub fn submit_encrypted(
            origin: OriginFor<T>,
            ciphertext: BoundedVec<u8, MaxEncryptedCallSize>,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;

            if IbeEncryptedExtrinsicV1::is_v2_prefixed(ciphertext.as_slice()) {
                return Self::submit_encrypted_v2_inner(who, ciphertext);
            }

            let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
            if Self::ibe_v2_submission_bootstrap_ready(now)
                && PendingKey::<T>::get().is_none()
                && NextKey::<T>::get().is_none()
            {
                return Err(Error::<T>::BadIbeEnvelope.into());
            }

            let id: T::Hash = T::Hashing::hash_of(&(who.clone(), &ciphertext));
            Self::deposit_event(Event::EncryptedSubmitted { id, who });
            Ok(())
        }

        /// Store an encrypted extrinsic for later execution in on_initialize.
        #[pallet::call_index(2)]
        #[pallet::weight(Pallet::<T>::store_encrypted_dispatch_weight(encrypted_call.as_slice()))]
        pub fn store_encrypted(
            origin: OriginFor<T>,
            encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::store_encrypted_inner(who, encrypted_call)
        }

        /// Set the maximum number of pending extrinsics allowed in the queue.
        #[pallet::call_index(3)]
        #[pallet::weight(T::WeightInfo::set_max_pending_extrinsics_number())]
        pub fn set_max_pending_extrinsics_number(
            origin: OriginFor<T>,
            value: u32,
        ) -> DispatchResult {
            ensure_root(origin)?;

            MaxPendingExtrinsicsLimit::<T>::put(value);

            Self::deposit_event(Event::MaxPendingExtrinsicsNumberSet { value });
            Ok(())
        }

        /// Set the maximum weight allowed for on_initialize processing.
        /// Rejects values exceeding the absolute limit (half of total block weight).
        #[pallet::call_index(4)]
        #[pallet::weight(T::WeightInfo::set_on_initialize_weight())]
        pub fn set_on_initialize_weight(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;

            ensure!(
                value <= MAX_ON_INITIALIZE_WEIGHT,
                Error::<T>::WeightExceedsAbsoluteMax
            );

            OnInitializeWeight::<T>::put(value);

            Self::deposit_event(Event::OnInitializeWeightSet { value });
            Ok(())
        }

        /// Set the extrinsic lifetime (max blocks between submission and execution).
        #[pallet::call_index(5)]
        #[pallet::weight(T::WeightInfo::set_stored_extrinsic_lifetime())]
        pub fn set_stored_extrinsic_lifetime(origin: OriginFor<T>, value: u32) -> DispatchResult {
            ensure_root(origin)?;

            ExtrinsicLifetime::<T>::put(value);

            Self::deposit_event(Event::ExtrinsicLifetimeSet { value });
            Ok(())
        }

        /// Set the maximum weight allowed for a single extrinsic during on_initialize processing.
        /// Extrinsics exceeding this limit are removed from the queue.
        /// Rejects values exceeding the absolute limit.
        #[pallet::call_index(6)]
        #[pallet::weight(T::WeightInfo::set_max_extrinsic_weight())]
        pub fn set_max_extrinsic_weight(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;

            ensure!(
                value <= MAX_ON_INITIALIZE_WEIGHT,
                Error::<T>::WeightExceedsAbsoluteMax
            );

            MaxExtrinsicWeight::<T>::put(value);

            Self::deposit_event(Event::MaxExtrinsicWeightSet { value });
            Ok(())
        }

        /// Set a MEVShield v2 IBE epoch public key.
        ///
        /// In production this should be called by the DKG output pipeline or governance/root
        /// after epoch-ahead DKG completes.
        #[pallet::call_index(7)]
        #[pallet::weight(T::WeightInfo::set_max_pending_extrinsics_number().saturating_add(T::DbWeight::get().writes(2)))]
        pub fn set_ibe_epoch_public_key(
            origin: OriginFor<T>,
            epoch_key: IbeEpochPublicKey,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                epoch_key.threshold_weight > 0
                    && epoch_key.threshold_weight <= epoch_key.total_weight
                    && epoch_key.first_block <= epoch_key.last_block,
                Error::<T>::BadIbeDkgPublication
            );
            ensure!(
                T::IbeKeyVerifier::validate_public_key_point(
                    epoch_key.master_public_key.as_slice()
                ),
                Error::<T>::BadIbeDkgPublication
            );
            for atom in epoch_key.public_atoms.iter() {
                ensure!(
                    atom.share_id > 0
                        && atom.weight > 0
                        && T::IbeKeyVerifier::validate_public_key_point(
                            atom.public_share.as_slice()
                        ),
                    Error::<T>::BadIbeDkgPublication
                );
            }
            let epoch = epoch_key.epoch;
            let key_id = epoch_key.key_id;
            IbeEpochKeys::<T>::insert(epoch, epoch_key);
            Self::update_latest_published_ibe_epoch(epoch);
            Self::deposit_event(Event::IbeEpochPublicKeySet { epoch, key_id });
            Ok(())
        }

        #[pallet::call_index(9)]
        #[pallet::weight(Pallet::<T>::publish_ibe_epoch_public_key_weight(publication))]
        pub fn publish_ibe_epoch_public_key(
            origin: OriginFor<T>,
            publication: EpochDkgPublication,
        ) -> DispatchResult {
            ensure_none(origin)?;
            Self::publish_ibe_epoch_public_key_inner(publication)
        }

        /// Mandatory MEV Shield v1 key-rotation inherent.
        ///
        /// Threshold-IBE block-key release bundles are deliberately not accepted
        /// through this call. They are delivered only through the header
        /// pre-runtime digest so `on_initialize` can verify the key material and
        /// drain the encrypted queue before any ordinary user extrinsic.
        #[pallet::call_index(10)]
        #[pallet::weight((
            T::WeightInfo::announce_next_key(),
            frame_support::dispatch::DispatchClass::Mandatory,
            frame_support::dispatch::Pays::No,
        ))]
        pub fn provide_mev_shield_inherent(
            origin: OriginFor<T>,
            rotate_author_key: bool,
            enc_key: Option<ShieldEncKey>,
        ) -> DispatchResult {
            ensure_none(origin)?;
            if rotate_author_key {
                Self::announce_next_key(frame_system::RawOrigin::None.into(), enc_key)?;
            }
            Ok(())
        }

        /// Submit a conditional MEV Shield v2 encrypted transaction in `AutoPoll` mode.
        ///
        /// Supports any generic `ConditionalIbeCondition` (`AtBlock`, `EvmStaticCall`,
        /// `StorageCompare`, or flat `Combinator`). Backwards-compatible entry point.
        #[pallet::call_index(8)]
        #[pallet::weight(Pallet::<T>::conditional_encrypted_submission_weight_for_len_and_mode(
            ciphertext.len(),
            condition,
            *lifetime_blocks,
            TriggerMode::AutoPoll,
        ))]
        pub fn submit_conditional_encrypted(
            origin: OriginFor<T>,
            ciphertext: BoundedVec<u8, MaxEncryptedCallSize>,
            condition: ConditionalIbeCondition,
            lifetime_blocks: u32,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::submit_conditional_encrypted_inner(
                who,
                ciphertext,
                condition,
                lifetime_blocks,
                TriggerMode::AutoPoll,
            )
        }

        /// Explicitly opt a signed inner call into third-party MEV Shield submission
        /// (for example, external or personal relays such as tao.app).
        ///
        /// - `relayer: None` permits any third-party submitter to wrap this signed extrinsic.
        /// - `relayer: Some(account)` restricts third-party submission to `account`.
        ///
        /// Self-submitted shielded extrinsics (`outer_submitter == inner_signer`) do not
        /// need this wrapper. Plain unshielded calls without this wrapper cannot be
        /// hijacked into the MEV Shield queue by third parties.
        #[pallet::call_index(11)]
        #[pallet::weight({
            let dispatch_info = call.get_dispatch_info();
            (
                dispatch_info.call_weight.saturating_add(T::DbWeight::get().reads(1)),
                dispatch_info.class,
                dispatch_info.pays_fee,
            )
        })]
        #[allow(clippy::useless_conversion)]
        pub fn shieldable(
            origin: OriginFor<T>,
            relayer: Option<T::AccountId>,
            call: Box<<T as Config>::RuntimeCall>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin.clone())?;
            ensure!(
                IsSubType::<Call<T>>::is_sub_type(call.as_ref()).is_none(),
                Error::<T>::NestedShieldCallNotAllowed
            );
            ensure!(
                IbeQueueDrainInProgress::<T>::get(),
                Error::<T>::ShieldableCallMustBeEncrypted
            );
            let _ = relayer;
            (*call).dispatch(origin)
        }

        /// Submit a generic conditional MEV Shield v2 encrypted transaction with an explicit
        /// `TriggerMode` (`AutoPoll` or `KeeperTriggered { keeper_bounty }`).
        #[pallet::call_index(12)]
        #[pallet::weight(Pallet::<T>::conditional_encrypted_submission_weight_for_len_and_mode(
            ciphertext.len(),
            condition,
            *lifetime_blocks,
            *trigger_mode,
        ))]
        pub fn submit_conditional_encrypted_with_mode(
            origin: OriginFor<T>,
            ciphertext: BoundedVec<u8, MaxEncryptedCallSize>,
            condition: ConditionalIbeCondition,
            lifetime_blocks: u32,
            trigger_mode: TriggerMode,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::submit_conditional_encrypted_inner(
                who,
                ciphertext,
                condition,
                lifetime_blocks,
                trigger_mode,
            )
        }

        /// Permissionless trigger for a pending conditional encrypted transaction.
        ///
        /// Evaluates the entry's generic user-supplied condition on-chain inside the read-only
        /// sandbox; if satisfied, transitions the entry to `Fired`, unlocks its conditional IBE
        /// identity for threshold key release after finality, and pays any reserved `keeper_bounty`
        /// to the caller.
        #[pallet::call_index(13)]
        #[pallet::weight(Pallet::<T>::trigger_conditional_weight(*index))]
        pub fn trigger_conditional(origin: OriginFor<T>, index: u32) -> DispatchResult {
            let caller = ensure_signed(origin)?;
            Self::trigger_conditional_inner(caller, index)
        }

        /// Cancel a `Pending` (not yet fired) conditional encrypted transaction.
        ///
        /// Only the original submitter may cancel; refunds the reserved submission deposit
        /// and any keeper bounty and releases any committed `AutoPoll` weight budget.
        #[pallet::call_index(14)]
        #[pallet::weight(T::WeightInfo::set_max_pending_extrinsics_number().saturating_add(T::DbWeight::get().reads_writes(4, 6)))]
        pub fn cancel_conditional_encrypted(origin: OriginFor<T>, index: u32) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::cancel_conditional_inner(who, index)
        }

        /// Permissionless garbage collection for an expired conditional encrypted transaction.
        ///
        /// Refunds the submitter's execution deposit and pays any reserved `keeper_bounty` to
        /// the caller as a cleanup incentive.
        #[pallet::call_index(15)]
        #[pallet::weight(T::WeightInfo::set_max_pending_extrinsics_number().saturating_add(T::DbWeight::get().reads_writes(4, 6)))]
        pub fn expire_conditional(origin: OriginFor<T>, index: u32) -> DispatchResult {
            let caller = ensure_signed(origin)?;
            Self::expire_conditional_inner(caller, index)
        }
    }

    #[pallet::validate_unsigned]
    impl<T: Config> sp_runtime::traits::ValidateUnsigned for Pallet<T> {
        type Call = Call<T>;

        fn validate_unsigned(source: TransactionSource, call: &Self::Call) -> TransactionValidity {
            if <Self as ProvideInherent>::is_inherent(call) {
                return match source {
                    TransactionSource::InBlock => Ok(ValidTransaction::default()),
                    _ => InvalidTransaction::Call.into(),
                };
            }

            if let Call::publish_ibe_epoch_public_key { publication } = call {
                if Self::verify_epoch_dkg_publication(publication).is_err() {
                    return InvalidTransaction::BadProof.into();
                }
                return ValidTransaction::with_tag_prefix("MevShieldIbeEpochDkg")
                    .priority(2_000_000)
                    .and_provides((
                        b"mev-shield-ibe-epoch-dkg".as_slice(),
                        publication.epoch,
                        publication.key_id,
                    ))
                    .longevity(256)
                    .propagate(true)
                    .build();
            }

            // Block decryption keys are not valid unsigned/body transactions in
            // the MVP. Authors must put threshold-release bundles in the header
            // pre-runtime digest, where `on_initialize` can see them before
            // queue drainage.
            InvalidTransaction::Call.into()
        }
    }

    #[pallet::inherent]
    impl<T: Config> ProvideInherent for Pallet<T> {
        type Call = Call<T>;
        type Error = sp_inherents::MakeFatalError<()>;
        const INHERENT_IDENTIFIER: InherentIdentifier = INHERENT_IDENTIFIER;

        fn create_inherent(data: &InherentData) -> Option<Self::Call> {
            data.get_data::<InherentType>(&INHERENT_IDENTIFIER)
                .inspect_err(|e| {
                    log::debug!(target: LOG_TARGET, "failed to read MEV Shield key-rotation inherent data: {:?}", e);
                })
                .ok()
                .flatten()
                .map(|enc_key| Call::provide_mev_shield_inherent {
                    rotate_author_key: true,
                    enc_key,
                })
        }

        fn is_inherent(call: &Self::Call) -> bool {
            matches!(
                call,
                Call::announce_next_key { .. } | Call::provide_mev_shield_inherent { .. }
            )
        }

        fn check_inherent(_call: &Self::Call, _data: &InherentData) -> Result<(), Self::Error> {
            Ok(())
        }
    }
}

impl<T: Config> Pallet<T> {
    pub fn ensure_legacy_queue_disabled_after_v2_activation(
        encrypted_call: &[u8],
    ) -> DispatchResult {
        if IbeEncryptedExtrinsicV1::is_v2_prefixed(encrypted_call) {
            return Ok(());
        }

        let current_block_u64: u64 =
            frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        ensure!(
            !Self::ibe_v2_submission_bootstrap_ready(current_block_u64),
            Error::<T>::BadIbeEnvelope
        );
        Ok(())
    }

    /// Dispatch weight for `submit_encrypted`.
    ///
    /// v1 remains at its legacy flat weight. v2 pays a convex queue-depth
    /// premium, which feeds directly into transaction-payment fees.
    pub fn submit_encrypted_dispatch_weight(ciphertext: &[u8]) -> Weight {
        if IbeEncryptedExtrinsicV1::is_v2_prefixed(ciphertext) {
            Self::current_ibe_queue_depth_priced_weight(Self::ibe_encrypted_submission_base_weight())
        } else {
            T::WeightInfo::submit_encrypted()
        }
    }

    /// Dispatch weight for `store_encrypted`.
    ///
    /// This closes the legacy `store_encrypted` bypass for v2-prefixed
    /// envelopes while preserving the existing deferred-call weight for v1.
    pub fn store_encrypted_dispatch_weight(encrypted_call: &[u8]) -> Weight {
        if IbeEncryptedExtrinsicV1::is_v2_prefixed(encrypted_call) {
            Self::current_ibe_queue_depth_priced_weight(Self::ibe_encrypted_submission_base_weight())
        } else {
            store_encrypted_weight()
        }
    }

    pub fn consensus_source_from_authorities(
        authorities: &[DkgAuthorityInfo],
    ) -> Option<DkgConsensusSource> {
        if authorities.is_empty() {
            return None;
        }
        if authorities.iter().any(|a| {
            matches!(
                a.consensus_key_kind,
                DkgConsensusKeyKind::BabeSr25519 | DkgConsensusKeyKind::BabeEd25519
            )
        }) {
            Some(DkgConsensusSource::PosBabeRootValidators)
        } else {
            Some(DkgConsensusSource::PoaAuraRootValidators)
        }
    }
    pub fn after_v2_pending_push(
        who: &T::AccountId,
        index: u32,
        envelope: &IbeEncryptedExtrinsicV1,
    ) -> DispatchResult {
        ensure!(
            PendingIbeBySubmitter::<T>::get(who) < T::MaxPendingIbePerSender::get(),
            Error::<T>::TooManyPendingIbeForSender
        );
        let submitted_at = frame_system::Pallet::<T>::block_number();
        let submitted_tx_index = frame_system::Pallet::<T>::extrinsic_index().unwrap_or_default();
        PendingIbeMetadata::<T>::insert(
            index,
            PendingIbeMeta::<T> {
                epoch: envelope.epoch,
                target_block: envelope.target_block,
                key_id: envelope.key_id,
                commitment: envelope.commitment,
                submitted_at,
                submitted_tx_index,
                submitter: who.clone(),
            },
        );
        PendingIbeCommitments::<T>::insert((who.clone(), envelope.commitment), index);
        PendingIbeBySubmitter::<T>::mutate(who, |n| *n = n.saturating_add(1));
        Ok(())
    }

    fn rollback_pending_insert(index: u32) {
        PendingExtrinsics::<T>::remove(index);
        let next = NextPendingExtrinsicIndex::<T>::get();
        if next == index.saturating_add(1) {
            NextPendingExtrinsicIndex::<T>::put(index);
        }
        if PendingExtrinsics::<T>::count() == 0 {
            HeadPendingExtrinsicIndex::<T>::put(NextPendingExtrinsicIndex::<T>::get());
        }
    }

    pub fn remove_pending_index(index: u32) {
        PendingExtrinsics::<T>::remove(index);
        if let Some(meta) = PendingIbeMetadata::<T>::take(index) {
            PendingIbeCommitments::<T>::remove((&meta.submitter, meta.commitment));
            let remaining = PendingIbeBySubmitter::<T>::get(&meta.submitter).saturating_sub(1);
            if remaining == 0 {
                PendingIbeBySubmitter::<T>::remove(&meta.submitter);
            } else {
                PendingIbeBySubmitter::<T>::insert(&meta.submitter, remaining);
            }
        }
        let next_index = NextPendingExtrinsicIndex::<T>::get();
        if PendingExtrinsics::<T>::count() == 0 {
            HeadPendingExtrinsicIndex::<T>::put(next_index);
        } else {
            let mut head = HeadPendingExtrinsicIndex::<T>::get();
            if index <= head {
                while head < next_index && !PendingExtrinsics::<T>::contains_key(head) {
                    head = head.saturating_add(1);
                }
                HeadPendingExtrinsicIndex::<T>::put(head);
            }
        }
    }

    pub(crate) fn pending_queue_start_index(next_index: u32, count: u32) -> u32 {
        let head = HeadPendingExtrinsicIndex::<T>::get();
        let fallback = next_index.saturating_sub(count);
        if head < next_index {
            head.min(fallback)
        } else {
            fallback
        }
    }

    fn submit_encrypted_v2_inner(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
    ) -> DispatchResult {
        let (index, envelope) = Self::enqueue_ibe_encrypted(who.clone(), encrypted_call)?;
        Self::deposit_event(Event::IbeEncryptedSubmitted {
            index,
            who,
            epoch: envelope.epoch,
            target_block: envelope.target_block,
            key_id: envelope.key_id,
            commitment: envelope.commitment,
        });
        Ok(())
    }
    fn store_encrypted_inner(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
    ) -> DispatchResult {
        Self::ensure_legacy_queue_disabled_after_v2_activation(encrypted_call.as_slice())?;
        if IbeEncryptedExtrinsicV1::is_v2_prefixed(encrypted_call.as_slice()) {
            let (index, _) = Self::enqueue_ibe_encrypted(who.clone(), encrypted_call)?;
            Self::deposit_event(Event::ExtrinsicStored { index, who });
            return Ok(());
        }

        let index = Self::store_pending_encrypted(who.clone(), encrypted_call)?;
        Self::deposit_event(Event::ExtrinsicStored { index, who });
        Ok(())
    }

    pub fn validate_v2_envelope_for_submission(
        who: Option<&T::AccountId>,
        envelope: &IbeEncryptedExtrinsicV1,
    ) -> DispatchResult {
        ensure!(
            envelope.version == MEV_SHIELD_IBE_VERSION,
            Error::<T>::BadIbeEnvelope
        );
        let current_block_u64: u64 =
            frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let max_target_block = current_block_u64.saturating_add(IBE_TARGET_LOOKAHEAD_BLOCKS);
        ensure!(
            envelope.target_block > current_block_u64 && envelope.target_block <= max_target_block,
            Error::<T>::InvalidIbeTargetWindow
        );
        if let Some(submitter) = who {
            ensure!(
                !PendingIbeCommitments::<T>::contains_key((submitter, envelope.commitment))
                    && !PendingConditionalIbeCommitments::<T>::contains_key((
                        submitter,
                        envelope.commitment,
                    )),
                Error::<T>::DuplicateIbeCommitment
            );
        }
        let epoch_key =
            IbeEpochKeys::<T>::get(envelope.epoch).ok_or(Error::<T>::UnknownIbeEpoch)?;
        ensure!(
            epoch_key.key_id == envelope.key_id,
            Error::<T>::WrongIbeEpochKey
        );
        ensure!(
            envelope.target_block >= epoch_key.first_block
                && envelope.target_block <= epoch_key.last_block,
            Error::<T>::IbeEpochKeyInactive
        );
        ensure!(
            IbeBlockDecryptionKeys::<T>::get(block_key_storage_key(
                envelope.epoch,
                envelope.target_block,
                envelope.key_id,
            ))
            .is_none(),
            Error::<T>::IbeKeyAlreadyPublished
        );
        ensure!(
            Self::ibe_v2_submission_bootstrap_ready(current_block_u64),
            Error::<T>::UnknownIbeEpoch
        );
        Ok(())
    }

    fn store_pending_encrypted(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
    ) -> Result<u32, DispatchError> {
        let pending_count: u32 = PendingExtrinsics::<T>::count();
        let max_pending: u32 = MaxPendingExtrinsicsLimit::<T>::get();

        ensure!(
            pending_count < max_pending,
            Error::<T>::TooManyPendingExtrinsics
        );

        let index = NextPendingExtrinsicIndex::<T>::get();
        let next_index = index
            .checked_add(1)
            .ok_or(Error::<T>::TooManyPendingExtrinsics)?;

        if pending_count == 0 {
            HeadPendingExtrinsicIndex::<T>::put(index);
        }

        let pending = PendingExtrinsic::<T> {
            who,
            encrypted_call,
            submitted_at: frame_system::Pallet::<T>::block_number(),
        };

        PendingExtrinsics::<T>::insert(index, pending);
        NextPendingExtrinsicIndex::<T>::put(next_index);

        Ok(index)
    }

    pub fn process_pending_extrinsics() -> Weight {
        Self::process_pending_extrinsics_after(Weight::zero()).1
    }

    /// Drain pending regular extrinsics while tracking `(budget_weight, reported_weight)`.
    ///
    /// - `budget_weight` tracks total work (including signed inner extrinsics) against
    ///   `OnInitializeWeight`.
    /// - `reported_weight` excludes signed inner-extrinsic weight already recorded into
    ///   `frame_system::BlockWeight` by `CheckWeight`, preventing double-counting.
    pub(crate) fn process_pending_extrinsics_after(base_weight: Weight) -> (Weight, Weight) {
        let next_index = NextPendingExtrinsicIndex::<T>::get();
        let count: u32 = PendingExtrinsics::<T>::count();
        let mut budget_weight = T::DbWeight::get().reads(3);
        let mut reported_weight = budget_weight;

        if count == 0 {
            HasDueIbeQueueHeadPending::<T>::put(false);
            let w = T::DbWeight::get().writes(1);
            return (
                budget_weight.saturating_add(w),
                reported_weight.saturating_add(w),
            );
        }

        let start_index = Self::pending_queue_start_index(next_index, count);
        let current_block = frame_system::Pallet::<T>::block_number();
        let current_block_u64: u64 = current_block.saturated_into();

        // Separate due v2 entries (ordered by `(target_block, index)` so a `B+2`
        // entry ahead of a `B+1` entry cannot head-of-line block or invert priority)
        // from legacy non-v2 entries (ordered by `index`).
        let mut legacy_indices = Vec::<u32>::new();
        let mut due_v2_entries = Vec::<(u64, u32)>::new();

        for index in start_index..next_index {
            if !PendingExtrinsics::<T>::contains_key(index) {
                let r = T::DbWeight::get().reads(1);
                budget_weight = budget_weight.saturating_add(r);
                reported_weight = reported_weight.saturating_add(r);
                continue;
            }
            if let Some(meta) = PendingIbeMetadata::<T>::get(index) {
                let r = T::DbWeight::get().reads(1);
                budget_weight = budget_weight.saturating_add(r);
                reported_weight = reported_weight.saturating_add(r);
                if meta.target_block <= current_block_u64 {
                    due_v2_entries.push((meta.target_block, index));
                }
            } else {
                legacy_indices.push(index);
            }
        }

        due_v2_entries.sort_unstable();

        // Drain due MEV Shield v2 entries in strict `(target_block, insertion_index)` order.
        for (_target_block, index) in due_v2_entries {
            let Some(pending) = PendingExtrinsics::<T>::get(index) else {
                continue;
            };
            let remove_weight = T::DbWeight::get().reads_writes(1, 3);
            match Self::process_pending_ibe_extrinsic(
                index,
                pending,
                base_weight.saturating_add(budget_weight),
                budget_weight,
                reported_weight,
                remove_weight,
            ) {
                PendingProcess::Continue(new_budget, new_reported) => {
                    budget_weight = new_budget;
                    reported_weight = new_reported;
                }
                PendingProcess::Break(new_budget, new_reported) => {
                    budget_weight = new_budget;
                    reported_weight = new_reported;
                    break;
                }
            }
        }

        // Legacy/non-v2 deferred RuntimeCall queue behavior.
        for index in legacy_indices {
            let Some(pending) = PendingExtrinsics::<T>::get(index) else {
                let r = T::DbWeight::get().reads(1);
                budget_weight = budget_weight.saturating_add(r);
                reported_weight = reported_weight.saturating_add(r);
                continue;
            };

            let remove_weight = T::DbWeight::get().reads_writes(1, 2);

            if IbeEncryptedExtrinsicV1::is_v2_prefixed(pending.encrypted_call.as_slice()) {
                match Self::process_pending_ibe_extrinsic(
                    index,
                    pending,
                    base_weight.saturating_add(budget_weight),
                    budget_weight,
                    reported_weight,
                    remove_weight,
                ) {
                    PendingProcess::Continue(new_budget, new_reported) => {
                        budget_weight = new_budget;
                        reported_weight = new_reported;
                        continue;
                    }
                    PendingProcess::Break(new_budget, new_reported) => {
                        budget_weight = new_budget;
                        reported_weight = new_reported;
                        break;
                    }
                }
            }

            let age = current_block.saturating_sub(pending.submitted_at);

            if age > ExtrinsicLifetime::<T>::get().into() {
                Self::remove_pending_index(index);
                budget_weight = budget_weight.saturating_add(remove_weight);
                reported_weight = reported_weight.saturating_add(remove_weight);
                Self::deposit_event(Event::ExtrinsicExpired { index });
                continue;
            }

            let Ok(call) = T::ExtrinsicDecryptor::decrypt(pending.encrypted_call.as_slice()) else {
                Self::remove_pending_index(index);
                budget_weight = budget_weight.saturating_add(remove_weight);
                reported_weight = reported_weight.saturating_add(remove_weight);
                Self::deposit_event(Event::ExtrinsicDecodeFailed { index });
                continue;
            };

            let info = call.get_dispatch_info();
            let dispatch_weight = T::DbWeight::get()
                .writes(2)
                .saturating_add(info.call_weight);

            if info.call_weight.ref_time() > MaxExtrinsicWeight::<T>::get() {
                Self::remove_pending_index(index);
                budget_weight = budget_weight.saturating_add(remove_weight);
                reported_weight = reported_weight.saturating_add(remove_weight);

                Self::deposit_event(Event::ExtrinsicWeightExceeded { index });

                continue;
            }

            if base_weight
                .saturating_add(budget_weight)
                .saturating_add(dispatch_weight)
                .ref_time()
                > OnInitializeWeight::<T>::get()
            {
                Self::deposit_event(Event::ExtrinsicPostponed { index });
                break;
            }

            Self::remove_pending_index(index);
            budget_weight = budget_weight.saturating_add(remove_weight);
            reported_weight = reported_weight.saturating_add(remove_weight);

            let origin: T::RuntimeOrigin = frame_system::RawOrigin::Signed(pending.who).into();
            let result = call.dispatch(origin);

            match result {
                Ok(post_info) => {
                    let actual_weight = post_info.actual_weight.unwrap_or(info.call_weight);
                    budget_weight = budget_weight.saturating_add(actual_weight);
                    reported_weight = reported_weight.saturating_add(actual_weight);

                    Self::deposit_event(Event::ExtrinsicDispatched { index });
                }
                Err(e) => {
                    budget_weight = budget_weight.saturating_add(info.call_weight);
                    reported_weight = reported_weight.saturating_add(info.call_weight);

                    Self::deposit_event(Event::ExtrinsicDispatchFailed {
                        index,
                        error: e.error,
                    });
                }
            }
        }

        let has_due = Self::due_ibe_queue_head_at(current_block_u64).is_some();
        HasDueIbeQueueHeadPending::<T>::put(has_due);
        let flag_write = T::DbWeight::get().writes(1);
        (
            budget_weight.saturating_add(flag_write),
            reported_weight.saturating_add(flag_write),
        )
    }

    pub fn pending_encrypted_queue_len() -> u32 {
        PendingExtrinsics::<T>::count()
    }

    /// If `call` is `MevShield::shieldable { relayer, call: inner }` wrapping a
    /// non-`MevShield` call, return `Some((relayer, inner))`.
    pub fn unwrap_shieldable(
        call: &<T as Config>::RuntimeCall,
    ) -> Option<(&Option<T::AccountId>, &<T as Config>::RuntimeCall)> {
        match IsSubType::<Call<T>>::is_sub_type(call)? {
            Call::shieldable {
                relayer,
                call: inner,
            } => {
                if IsSubType::<Call<T>>::is_sub_type(inner.as_ref()).is_some() {
                    return None;
                }
                Some((relayer, inner.as_ref()))
            }
            _ => None,
        }
    }

    /// Returns `true` iff `outer_submitter` is authorized to submit an encrypted
    /// inner extrinsic signed by `inner_signer` executing `inner_call`:
    ///
    /// - Self-submission (`outer_submitter == inner_signer`) is allowed without a wrapper,
    ///   while still rejecting invalid nested `MevShield::shieldable` calls.
    /// - Third-party submission (`outer_submitter != inner_signer`, e.g. relays such as
    ///   tao.app) requires `inner_call` to be wrapped in `MevShield::shieldable { relayer, call }`
    ///   with `relayer == None` (any relayer) or `relayer == Some(outer_submitter)`.
    pub fn is_authorized_shield_submission(
        outer_submitter: &T::AccountId,
        inner_signer: &T::AccountId,
        inner_call: &<T as Config>::RuntimeCall,
    ) -> bool {
        if outer_submitter == inner_signer {
            if let Some(Call::shieldable { call: inner, .. }) =
                IsSubType::<Call<T>>::is_sub_type(inner_call)
            {
                return IsSubType::<Call<T>>::is_sub_type(inner.as_ref()).is_none();
            }
            return true;
        }

        let Some((relayer, _inner)) = Self::unwrap_shieldable(inner_call) else {
            return false;
        };

        match relayer {
            None => true,
            Some(allowed_relayer) => allowed_relayer == outer_submitter,
        }
    }

    pub fn try_decode_shielded_tx<Block: BlockT, Context: Default>(
        uxt: ExtrinsicOf<Block>,
    ) -> Option<ShieldedTransaction>
    where
        Block::Extrinsic: Checkable<Context>,
        CheckedOf<Block::Extrinsic, Context>: Applyable,
        ApplyableCallOf<CheckedOf<Block::Extrinsic, Context>>: IsSubType<Call<T>>,
    {
        let encoded = uxt.encode();
        let uxt = <Block::Extrinsic as codec::DecodeLimit>::decode_all_with_depth_limit(
            MAX_EXTRINSIC_DEPTH,
            &mut &encoded[..],
        )
        .inspect_err(
            |e| log::debug!(target: LOG_TARGET, "Failed to decode shielded extrinsic: {:?}", e),
        )
        .ok()?;

        let xt = ExtrinsicOf::<Block>::check(uxt, &Context::default())
            .inspect_err(
                |e| log::debug!(target: LOG_TARGET, "Failed to check shielded extrinsic: {:?}", e),
            )
            .ok()?;
        let call = xt.call();

        let Some(Call::submit_encrypted { ciphertext }) = IsSubType::<Call<T>>::is_sub_type(call)
        else {
            return None;
        };

        // v2 envelopes are handled by the threshold-IBE queue, not by the v1
        // author-local unshielding path.
        if IbeEncryptedExtrinsicV1::is_v2_prefixed(ciphertext.as_slice()) {
            return None;
        }

        ShieldedTransaction::parse(ciphertext)
    }

    pub fn is_shielded_using_current_key(key_hash: &[u8; 16]) -> bool {
        let pending = PendingKey::<T>::get();
        let pending_hash = pending.as_ref().map(|k| twox_128(&k[..]));
        pending_hash.as_ref() == Some(key_hash)
    }

    pub fn try_unshield_tx<Block: BlockT>(
        dec_key_bytes: alloc::vec::Vec<u8>,
        shielded_tx: ShieldedTransaction,
    ) -> Option<<Block as BlockT>::Extrinsic> {
        let plaintext = unshield(&dec_key_bytes, &shielded_tx).or_else(|| {
            log::debug!(target: LOG_TARGET, "Failed to unshield transaction");
            None
        })?;

        if plaintext.is_empty() {
            return None;
        }

        ExtrinsicOf::<Block>::decode(&mut &plaintext[..])
            .inspect_err(
                |e| log::debug!(target: LOG_TARGET, "Failed to decode shielded transaction: {:?}", e),
            )
            .ok()
    }
}

pub trait FindAuthors<T: crate::pallet::Config> {
    fn find_current_author() -> Option<T::AuthorityId>;
    fn find_next_next_author() -> Option<T::AuthorityId>;
}

impl<T: crate::pallet::Config> FindAuthors<T> for () {
    fn find_current_author() -> Option<T::AuthorityId> {
        None
    }
    fn find_next_next_author() -> Option<T::AuthorityId> {
        None
    }
}

/// Decrypt a shielded transaction using the raw decapsulation key bytes.
///
/// Performs ML-KEM-768 decapsulation followed by XChaCha20-Poly1305 AEAD decryption.
/// Runs entirely in WASM — no host functions needed.
fn unshield(
    dec_key_bytes: &[u8],
    shielded_tx: &ShieldedTransaction,
) -> Option<alloc::vec::Vec<u8>> {
    let dec_key = DecapsulationKey::<MlKem768Params>::from_bytes(dec_key_bytes.try_into().ok()?);
    let ciphertext = Ciphertext::<MlKem768>::try_from(shielded_tx.kem_ct.as_slice()).ok()?;
    let shared_secret = dec_key.decapsulate(&ciphertext).ok()?;

    let aead = XChaCha20Poly1305::new(shared_secret.as_slice().into());
    let nonce = XNonce::from_slice(&shielded_tx.nonce);
    aead.decrypt(
        nonce,
        Payload {
            msg: &shielded_tx.aead_ct,
            aad: &[],
        },
    )
    .ok()
}
