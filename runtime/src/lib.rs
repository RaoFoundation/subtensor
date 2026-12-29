#![cfg_attr(not(feature = "std"), no_std)]
// `construct_runtime!` does a lot of recursion and requires us to increase the limit to 256.
#![recursion_limit = "256"]
// Some arithmetic operations can't use the saturating equivalent, such as the PerThing types
#![allow(clippy::arithmetic_side_effects)]

// Make the WASM binary available.
#[cfg(feature = "std")]
include!(concat!(env!("OUT_DIR"), "/wasm_binary.rs"));

use core::num::NonZeroU64;

pub mod authority_codec_migration;
pub mod check_mortality;
pub mod check_nonce;
pub mod check_nonzero_sender;
pub mod evm_origin;
mod fee_filters;
pub mod hashed_auth;
mod hashed_evm_runner;
pub mod hashed_extrinsic;
mod hashed_owner;
#[cfg(test)]
mod hashed_tests;
#[cfg(test)]
mod mldsa_test_weights;
mod proxy_filters;
pub use subtensor_runtime_common::small_order;
pub mod staking_fee;
pub mod sudo_wrapper;
pub mod transaction_payment_wrapper;

extern crate alloc;

use alloc::collections::BTreeMap;
use codec::{Compact, Decode, Encode};
use ethereum::AuthorizationList;
use frame_support::{
    PalletId,
    dispatch::{DispatchErrorWithPostInfo, DispatchResult, PostDispatchInfo},
    genesis_builder_helper::{build_state, get_preset},
    pallet_prelude::Get,
    traits::{
        Contains, EitherOfDiverse, InsideBoth, LinearStoragePrice, fungible::HoldConsideration,
    },
};
use frame_system::{EnsureRoot, EnsureRootWithSuccess, EnsureSigned};
use pallet_commitments::{CanCommit, OnMetadataCommitment};
use pallet_grandpa::{AuthorityId as GrandpaId, fg_primitives};
pub use pallet_shield;
use pallet_subtensor::rpc_info::{
    delegate_info::DelegateInfo,
    dynamic_info::DynamicInfo,
    metagraph::{Metagraph, SelectiveMetagraph},
    neuron_info::{NeuronInfo, NeuronInfoLite},
    show_subnet::SubnetState,
    stake_info::{StakeAvailability, StakeInfo},
    subnet_info::{
        SubnetEmissionWeightsInfo, SubnetEmissionWeightsInfoV2, SubnetHyperparams,
        SubnetHyperparamsV2, SubnetHyperparamsV3, SubnetInfo, SubnetInfov2,
    },
};
use pallet_subtensor::{CommitmentsInterface, ProxyInterface};
use pallet_subtensor_proxy as pallet_proxy;
use pallet_subtensor_swap_runtime_api::{SimSwapResult, SubnetPrice};
use pallet_subtensor_utility as pallet_utility;
use runtime_common::prod_or_fast;
use safe_math::FixedExt;
use sp_api::impl_runtime_apis;
use sp_consensus_babe::BabeConfiguration;
use sp_consensus_babe::BabeEpochConfiguration;
use sp_core::{H160, H256, OpaqueMetadata, U256, crypto::KeyTypeId};
use sp_runtime::{
    AccountId32, ApplyExtrinsicResult, ConsensusEngineId, Cow, FixedPointNumber, Percent,
    Perquintill, generic, impl_opaque_keys,
    traits::{
        AccountIdConversion, AccountIdLookup, BlakeTwo256, Block as BlockT, DispatchInfoOf,
        Dispatchable, ExtrinsicCall, One, PostDispatchInfoOf, UniqueSaturatedInto, Verify,
    },
    transaction_validity::{
        TransactionPriority, TransactionSource, TransactionValidity, TransactionValidityError,
    },
};
use sp_std::cmp::Ordering;
use sp_std::prelude::*;
#[cfg(feature = "std")]
use sp_version::NativeVersion;
use sp_version::RuntimeVersion;
use stp_shield::ShieldedTransaction;
use substrate_fixed::types::U64F64;
use subtensor_pq_consensus::PqAuthorityId as AuraId;
use subtensor_precompiles::Precompiles;
use subtensor_runtime_common::{AlphaBalance, AuthorshipInfo, TaoBalance, time::*, *};
use subtensor_swap_interface::{Order, SwapHandler};

// A few exports that help ease life for downstream crates.
pub use frame_support::{
    StorageValue, construct_runtime, parameter_types,
    traits::{
        ConstBool, ConstU8, ConstU32, ConstU64, ConstU128, FindAuthor, GetCallIndex, GetCallName,
        InstanceFilter, KeyOwnerProofSystem, OnFinalize, OnTimestampSet, PalletInfoAccess,
        PrivilegeCmp, Randomness, StorageInfo,
    },
    weights::{
        Weight, WeightToFeeCoefficient, WeightToFeeCoefficients, WeightToFeePolynomial,
        constants::{
            BlockExecutionWeight, ExtrinsicBaseWeight, RocksDbWeight, WEIGHT_REF_TIME_PER_SECOND,
        },
    },
};
pub use frame_system::Call as SystemCall;
pub use pallet_balances::Call as BalancesCall;
use pallet_commitments::GetCommitments;
pub use pallet_timestamp::Call as TimestampCall;
use pallet_transaction_payment::Multiplier;
#[cfg(any(feature = "std", test))]
pub use sp_runtime::BuildStorage;
pub use sp_runtime::{Perbill, Permill};
use subtensor_transaction_fee::{
    SubtensorEvmFeeHandler, SubtensorTxFeeHandler, TransactionFeeHandler,
};

use core::marker::PhantomData;

use scale_info::TypeInfo;

// Frontier
use fp_rpc::TransactionStatus;
use pallet_ethereum::{Call::transact, PostLogContent, Transaction as EthereumTransaction};
use pallet_evm::{
    Account as EVMAccount, BalanceConverter, EvmBalance, FeeCalculator, Runner, SubstrateBalance,
};

// Drand
impl pallet_drand::Config for Runtime {
    type AuthorityId = pallet_drand::crypto::RuntimeAuthId;
    type Verifier = pallet_drand::verifier::QuicknetVerifier;
    type UnsignedPriority = ConstU64<{ 1 << 20 }>;
    type HttpFetchTimeout = ConstU64<1_000>;
    type WeightInfo = pallet_drand::weights::SubstrateWeight<Runtime>;
}

impl frame_system::offchain::SigningTypes for Runtime {
    type Public = <Signature as Verify>::Signer;
    type Signature = Signature;
}

pub struct FindAuraAuthors;
impl pallet_shield::FindAuthors<Runtime> for FindAuraAuthors {
    fn find_current_author() -> Option<AuraId> {
        let slot = Aura::current_slot_from_digests()?;
        let authorities = Aura::authorities_for_slot(slot).into_inner();
        let author_index = *slot % NonZeroU64::new(authorities.len() as u64)?;

        authorities.get(author_index as usize).cloned()
    }

    fn find_next_author() -> Option<AuraId> {
        let slot = Aura::current_slot_from_digests()?.checked_add(1)?;
        let authorities =
            Aura::authorities_for_slot(sp_consensus_aura::Slot::from(slot)).into_inner();
        let author_index = slot % NonZeroU64::new(authorities.len() as u64)?;

        authorities.get(author_index as usize).cloned()
    }

    fn find_next_next_author() -> Option<AuraId> {
        let slot = Aura::current_slot_from_digests()?.checked_add(2)?;
        let authorities =
            Aura::authorities_for_slot(sp_consensus_aura::Slot::from(slot)).into_inner();
        let author_index = slot % NonZeroU64::new(authorities.len() as u64)?;

        authorities.get(author_index as usize).cloned()
    }
}

impl pallet_shield::Config for Runtime {
    type AuthorityId = AuraId;
    type FindAuthors = FindAuraAuthors;
    type RuntimeCall = RuntimeCall;
    type ExtrinsicDecryptor = ();
    type CarrierLocator = ShieldCarrierLocator;
    #[cfg(not(test))]
    type WeightInfo = pallet_shield::weights::SubstrateWeight<Runtime>;
    #[cfg(test)]
    type WeightInfo = mldsa_test_weights::Shield;
}

/// Accepts `MevShield::submit_encrypted` at the top level, or wrapped in exactly one
/// `Proxy::proxy`. The proxied form lets a delegate submit the carrier for the real
/// account, so a `RealPaysFee` opt-in covers the carrier fee as it covers the inner
/// transaction. `Proxy::proxy` dispatches the carrier as the real account, where it only
/// emits an event; the decrypted inner transaction is applied separately and needs its
/// own signature and authorization. `proxy_announced`, nested proxies and batches are
/// not carriers: keeping the shape to one level keeps the proposer's check cheap and
/// matches the single-hop fee resolution.
pub struct ShieldCarrierLocator;

impl pallet_shield::CarrierLocator<RuntimeCall, pallet_shield::Call<Runtime>>
    for ShieldCarrierLocator
{
    fn locate(call: &RuntimeCall) -> Option<&pallet_shield::Call<Runtime>> {
        match call {
            RuntimeCall::MevShield(carrier) => Some(carrier),
            RuntimeCall::Proxy(pallet_proxy::Call::proxy { call, .. }) => match call.as_ref() {
                RuntimeCall::MevShield(carrier) => Some(carrier),
                _ => None,
            },
            _ => None,
        }
    }

    /// `Proxy::proxy` returns success once it has authorized the delegate (proxy grant
    /// found, no delay), even when the proxy-type filter then rejects the carrier: the
    /// proxied call's own result goes only to `LastCallResult` and the event. A
    /// successful outer dispatch therefore means `do_proxy` just wrote `LastCallResult`
    /// for `real` in this extrinsic, and the carrier ran only if that result is `Ok`.
    ///
    /// `LastCallResult` is keyed by account, not by extrinsic, so this holds only because
    /// nothing writes it after the carrier's `do_proxy` and before the check:
    /// - the proposer calls this right after applying the carrier, before applying any
    ///   other extrinsic (including the decrypted inner one);
    /// - no transaction extension dispatches calls in `post_dispatch`;
    /// - the proxy call is the carrier's last call (a deposit guard puts it last in its
    ///   `batch_all`).
    ///
    /// Changing any of these (checking later in the proposer, a `post_dispatch` that
    /// dispatches proxied calls, or a carrier wrapper with calls after the proxy) would let
    /// another call's result stand in for the carrier's. Matching this extrinsic's own
    /// `ProxyExecuted` event would not depend on them, at the cost of reading the block's
    /// events on each check.
    fn carrier_dispatched(call: &RuntimeCall) -> bool {
        use sp_runtime::traits::StaticLookup;

        let RuntimeCall::Proxy(pallet_proxy::Call::proxy { real, .. }) = call else {
            return true;
        };
        <Runtime as frame_system::Config>::Lookup::lookup(real.clone())
            .is_ok_and(|real| pallet_proxy::LastCallResult::<Runtime>::get(&real) == Some(Ok(())))
    }
}

parameter_types! {
    /// Stable metadata default for descriptor-based and protected derived accounts.
    /// HashedAccounts owns the live reserve; AdminUtils provides its root setter.
    pub const AccountRegistrationDeposit: Balance = TaoBalance::new(200_000_000);
    pub WalletRegistrationDeposit: Balance =
        pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();
}

// Preserve the existing runtime names and stable pallet metadata defaults.
pub type HashedRegistrationDeposit = AccountRegistrationDeposit;
pub type MlDsaRegistrationDeposit = AccountRegistrationDeposit;
pub type DerivedRegistrationDeposit = AccountRegistrationDeposit;

parameter_types! {
    pub HashedEnabled: bool = pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get();
}

impl pallet_hashed_accounts::Config for Runtime {
    type Enabled = HashedEnabled;
    type Currency = Balances;
    type RegistrationDeposit = HashedRegistrationDeposit;
    type MlDsaRegistrationDeposit = MlDsaRegistrationDeposit;
    type DerivedRegistrationDeposit = DerivedRegistrationDeposit;
    #[cfg(not(test))]
    type WeightInfo = pallet_hashed_accounts::weights::SubstrateWeight<Runtime>;
    #[cfg(test)]
    type WeightInfo = hashed_auth::TestWeights;
    type OnRegister = hashed_auth::OnHashedRegistered;
    type ExternalPqAuthority = hashed_auth::PqKeysExternalAuthority;
}

parameter_types! {
    /// Milliseconds per slot; use the chain’s configured slot duration.
    pub const ShieldSlotMs: u64 = SLOT_DURATION;
    /// Emit the *next* ephemeral public key event at 7s.
    pub const ShieldAnnounceAtMs: u64 = 7_000;
    /// Old key remains accepted until 9s (2s grace).
    pub const ShieldGraceMs: u64 = 2_000;
    /// Last 3s of the slot reserved for decrypt+execute.
    pub const ShieldDecryptWindowMs: u64 = 3_000;
}

impl<C> frame_system::offchain::CreateTransactionBase<C> for Runtime
where
    RuntimeCall: From<C>,
{
    type Extrinsic = UncheckedExtrinsic;
    type RuntimeCall = RuntimeCall;
}

impl frame_system::offchain::CreateBare<pallet_drand::Call<Runtime>> for Runtime {
    fn create_bare(call: Self::RuntimeCall) -> Self::Extrinsic {
        UncheckedExtrinsic::new_bare(call)
    }
}

impl frame_system::offchain::CreateBare<pallet_rails::Call<Runtime>> for Runtime {
    fn create_bare(call: Self::RuntimeCall) -> Self::Extrinsic {
        UncheckedExtrinsic::new_bare(call)
    }
}

// Subtensor module
pub use pallet_scheduler;
pub use pallet_subtensor;

// Method used to calculate the fee of an extrinsic
pub const fn deposit(items: u32, bytes: u32) -> Balance {
    pub const ITEMS_FEE: u64 = 2_000 * 10_000;
    pub const BYTES_FEE: u64 = 100 * 10_000;
    TaoBalance::new(
        (items as u64)
            .saturating_mul(ITEMS_FEE)
            .saturating_add((bytes as u64).saturating_mul(BYTES_FEE)),
    )
}

// Opaque types. These are used by the CLI to instantiate machinery that don't need to know
// the specifics of the runtime. They can then be made to be agnostic over specific formats
// of data like extrinsics, allowing for them to continue syncing the network through upgrades
// to even the core data structures.
pub mod opaque {
    use super::*;

    pub use sp_runtime::OpaqueExtrinsic as UncheckedExtrinsic;

    // Opaque block header type.
    pub type Header = generic::Header<BlockNumber, BlakeTwo256>;
    // Opaque block type.
    pub type Block = generic::Block<Header, UncheckedExtrinsic>;
    // Opaque block identifier type.
    pub type BlockId = generic::BlockId<Block>;

    // Keep the v498 session bundle for classical validator provisioning.
    // Tagged PQ keys are provisioned through author_generatePqConsensusKeys.
    impl_opaque_keys! {
        pub struct SessionKeys {
            pub aura: sp_consensus_aura::sr25519::AuthorityId,
            pub grandpa: fg_primitives::SessionAuthorityId,
        }
    }
}

// To learn more about runtime versioning, see:
// https://docs.substrate.io/main-docs/build/upgrade#runtime-versioning
#[sp_version::runtime_version]
pub const VERSION: RuntimeVersion = RuntimeVersion {
    spec_name: Cow::Borrowed("node-subtensor"),
    impl_name: Cow::Borrowed("node-subtensor"),
    authoring_version: 1,
    // The version of the runtime specification. A full node will not attempt to use its native
    //   runtime in substitute for the on-chain Wasm runtime unless all of `spec_name`,
    //   `spec_version`, and `authoring_version` are the same between Wasm and native.
    // This value is set to 100 to notify Polkadot-JS App (https://polkadot.js.org/apps) to use
    //   the compatible custom types.
    spec_version: 606,
    impl_version: 1,
    apis: RUNTIME_API_VERSIONS,
    transaction_version: 3,
    system_version: 1,
};

pub const MAXIMUM_BLOCK_WEIGHT: Weight =
    Weight::from_parts(4u64 * WEIGHT_REF_TIME_PER_SECOND, u64::MAX);

// The version information used to identify this runtime when compiled natively.
#[cfg(feature = "std")]
pub fn native_version() -> NativeVersion {
    NativeVersion {
        runtime_version: VERSION,
        can_author_with: Default::default(),
    }
}

const NORMAL_DISPATCH_RATIO: Perbill = Perbill::from_percent(75);

parameter_types! {
    pub const BlockHashCount: BlockNumber = 2400;
    pub const Version: RuntimeVersion = VERSION;
    // We allow for 2 seconds of compute with a 6 second average block time.
    pub BlockWeights: frame_system::limits::BlockWeights =
        frame_system::limits::BlockWeights::with_sensible_defaults(
            MAXIMUM_BLOCK_WEIGHT,
            NORMAL_DISPATCH_RATIO,
        );
    pub BlockLength: frame_system::limits::BlockLength = frame_system::limits::BlockLength
        ::max_with_normal_ratio(10 * 1024 * 1024, NORMAL_DISPATCH_RATIO);
    pub const SS58Prefix: u8 = 42;
}

pub struct NoNestingCallFilter;

/// Runtime adapter for `pallet_subtensor::LendingInterface`: delegates lending hooks to
/// `pallet_lending` while providing runtime-specific coldkey-swap extension weight and
/// root-tunable key-swap costs from `TransactionFeeParameters`.
pub struct RuntimeLending;

impl pallet_subtensor::LendingInterface<AccountId> for RuntimeLending {
    fn coldkey_swap_destination_ok(old: &AccountId, new: &AccountId) -> bool {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_destination_ok(
            old, new,
        )
    }

    fn coldkey_swap_admission_weight() -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_admission_weight()
    }

    fn on_coldkey_swap(
        old: &AccountId,
        new: &AccountId,
    ) -> Result<Weight, pallet_subtensor::DestinationHoldsLendingPositions> {
        let weight =
            <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_coldkey_swap(old, new)?;
        // The tUSD of the coldkey and its shares in the tUSD/TAO pool follow it too: a
        // swap after a theft would otherwise leave them to the old key.
        let accounts = pallet_tusd::Pallet::<Runtime>::rekey(old, new);
        let positions = pallet_liquidity_book::Pallet::<Runtime>::rekey(old, new);
        let touched = accounts.saturating_add(positions.saturating_mul(2));
        Ok(weight.saturating_add(
            <Runtime as frame_system::Config>::DbWeight::get().reads_writes(touched, touched),
        ))
    }

    fn coldkey_swap_weight(budget: Weight) -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_weight(budget)
    }

    fn coldkey_swap_source_weight() -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_source_weight()
    }

    fn coldkey_swap_actual_weight(positions: u32) -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_actual_weight(
            positions,
        )
    }

    fn coldkey_swap_positions(old: &AccountId, new: &AccountId) -> u32 {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_positions(old, new)
    }

    fn on_coldkey_locks_migrated(
        old: &AccountId,
        new: &AccountId,
        policies: &alloc::collections::BTreeMap<NetUid, (bool, bool)>,
    ) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_coldkey_locks_migrated(
            old, new, policies,
        )
    }

    fn on_dissolve(netuid: NetUid, counted_alpha: u128) -> (Weight, u128) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_dissolve(
            netuid,
            counted_alpha,
        )
    }

    fn on_trading_start(netuid: NetUid) -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_trading_start(netuid)
    }

    fn uses_staking_hotkey(coldkey: &AccountId, hotkey: &AccountId) -> bool {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::uses_staking_hotkey(
            coldkey, hotkey,
        )
    }

    fn uses_staking_hotkey_weight() -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::uses_staking_hotkey_weight()
    }

    fn has_non_moving_hotkey_use(
        coldkey: &AccountId,
        hotkey: &AccountId,
        moving_netuid: Option<NetUid>,
    ) -> bool {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::has_non_moving_hotkey_use(
            coldkey,
            hotkey,
            moving_netuid,
        )
    }

    fn alpha_held_per_subnet() -> (alloc::collections::BTreeMap<NetUid, u128>, u64) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::alpha_held_per_subnet()
    }

    fn root_stake_locked(coldkey: &AccountId, hotkey: &AccountId) -> u64 {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::root_stake_locked(
            coldkey, hotkey,
        )
    }

    fn total_root_stake_locked(coldkey: &AccountId) -> u64 {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::total_root_stake_locked(coldkey)
    }

    fn lock_move_weight(coldkey: &AccountId, netuid: NetUid) -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::lock_move_weight(
            coldkey, netuid,
        )
    }

    fn on_lock_move(
        coldkey: &AccountId,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
        netuid: NetUid,
    ) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_lock_move(
            coldkey, old_hotkey, new_hotkey, netuid,
        )
    }

    fn move_side_buy_long_lock(
        coldkey: &AccountId,
        netuid: NetUid,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
        preserve_conviction: bool,
    ) -> bool {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::move_side_buy_long_lock(
            coldkey,
            netuid,
            old_hotkey,
            new_hotkey,
            preserve_conviction,
        )
    }

    fn buy_long_uses_hotkey(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId) -> bool {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::buy_long_uses_hotkey(
            coldkey, netuid, hotkey,
        )
    }

    fn on_lock_policy_change(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_lock_policy_change(
            coldkey, netuid, hotkey,
        )
    }

    fn on_source_lock_policy_change(
        coldkey: &AccountId,
        netuid: NetUid,
        hotkey: &AccountId,
        source_owner_lock: bool,
    ) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_source_lock_policy_change(
            coldkey,
            netuid,
            hotkey,
            source_owner_lock,
        )
    }

    fn lock_move_weight_bound() -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::lock_move_weight_bound()
    }

    fn root_hotkey_swap_weight(coldkey: &AccountId, old_hotkey: &AccountId) -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::root_hotkey_swap_weight(
            coldkey, old_hotkey,
        )
    }

    fn root_hotkey_swap_bound() -> Weight {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::root_hotkey_swap_bound()
    }

    fn on_root_stake_hotkey_swap(
        coldkey: &AccountId,
        old_hotkey: &AccountId,
        new_hotkey: &AccountId,
    ) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_root_stake_hotkey_swap(
            coldkey, old_hotkey, new_hotkey,
        );
        // A validator basket of the rails follows its validator's new hotkey in the same
        // swap.
        pallet_rails::Pallet::<Runtime>::on_root_hotkey_swap(coldkey, old_hotkey, new_hotkey);
    }

    fn on_root_slot_swap(old_hotkey: &AccountId, new_hotkey: &AccountId) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_root_slot_swap(
            old_hotkey, new_hotkey,
        );
        // A blocked validator stays blocked under its new hotkey, however it swaps.
        pallet_rails::Pallet::<Runtime>::on_root_slot_swap(old_hotkey, new_hotkey);
    }

    fn on_lock_change(coldkey: &AccountId, netuid: NetUid, hotkey: &AccountId) {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_lock_change(
            coldkey, netuid, hotkey,
        )
    }

    fn buy_long_lock_hotkey(coldkey: &AccountId, netuid: NetUid) -> Option<AccountId> {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::buy_long_lock_hotkey(
            coldkey, netuid,
        )
    }

    fn buy_long_lock_netuids(coldkey: &AccountId) -> alloc::collections::BTreeSet<NetUid> {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::buy_long_lock_netuids(coldkey)
    }

    fn rolled_buy_long_lock(
        coldkey: &AccountId,
        netuid: NetUid,
        hotkey: &AccountId,
    ) -> pallet_subtensor::staking::lock::LockState {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::rolled_buy_long_lock(
            coldkey, netuid, hotkey,
        )
    }

    fn on_perpetual_lock_change(
        coldkey: &AccountId,
        netuid: NetUid,
        old_perpetual: bool,
        new_perpetual: bool,
    ) -> Option<(AccountId, pallet_subtensor::staking::lock::LockState)> {
        <Lending as pallet_subtensor::LendingInterface<AccountId>>::on_perpetual_lock_change(
            coldkey,
            netuid,
            old_perpetual,
            new_perpetual,
        )
    }

    fn coldkey_swap_transaction_extension_weight(_announced: bool) -> Weight {
        use pallet_evm::{AddressMapping as _, GasWeightMapping as _};
        // Keep this flat: SubtensorTransactionExtension::weight consults dispatch info for
        // fee-free wrappers, which would recursively evaluate this coldkey declaration.
        // Mortal transaction checking conservatively covers both immortal and mortal eras.
        // Direct and announced coldkey swaps do not use a fee-discount lookup.
        let system = <frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_non_zero_sender()
            .saturating_add(<frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_spec_version())
            .saturating_add(<frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_tx_version())
            .saturating_add(<frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_genesis())
            .saturating_add(<frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_mortality_mortal_transaction())
            .saturating_add(<frame_system::SubstrateExtensionsWeight<Runtime> as frame_system::ExtensionsWeightInfo>::check_weight());
        let nonce = RocksDbWeight::get().reads_writes(3, 1);
        let payment = <pallet_transaction_payment::weights::SubstrateWeight<Runtime> as pallet_transaction_payment::WeightInfo>::charge_transaction_payment()
            .saturating_add(RocksDbWeight::get().reads(8));
        let shield = Weight::from_parts(1_000_000, 0).saturating_add(RocksDbWeight::get().reads(1));
        let subtensor = <<Runtime as pallet_subtensor::Config>::WeightInfo as pallet_subtensor::weights::WeightInfo>::check_coldkey_swap_extension();
        let pq = <<Runtime as pallet_pq_keys::Config>::WeightInfo as pallet_pq_keys::WeightInfo>::check_pq_binding();

        // Worst-case PQ / Hashed authorization overhead (conservative 1024-byte wrapped call):
        // covers SLH-DSA-SHAKE-128s (+ commitment reveal) and gen-0 Hashed V1 / ML-DSA-65 / Falcon.
        const CONSERVATIVE_CALL_LEN: u32 = 1024;
        let slh_verify = <<Runtime as pallet_pq_keys::Config>::WeightInfo as pallet_pq_keys::WeightInfo>::slh_dsa_shake_128s_signature_verify(
            CONSERVATIVE_CALL_LEN,
        )
        .saturating_add(<<Runtime as pallet_pq_keys::Config>::WeightInfo as pallet_pq_keys::WeightInfo>::reveal_ml_dsa_commitment());
        let hashed_v1 = hashed_auth::v1_authorization_weight(
            subtensor_hashed::Scheme::Sr25519,
            0,
            CONSERVATIVE_CALL_LEN,
        )
        .max(hashed_auth::v1_authorization_weight(
            subtensor_hashed::Scheme::Ed25519,
            0,
            CONSERVATIVE_CALL_LEN,
        ));
        let hashed_mldsa = hashed_auth::mldsa_authorization_weight(
            subtensor_hashed::mldsa::ALGORITHM,
            0,
            CONSERVATIVE_CALL_LEN,
        );
        let hashed_falcon = hashed_auth::falcon_authorization_weight(
            subtensor_hashed::falcon::ALGORITHM_1024,
            0,
            CONSERVATIVE_CALL_LEN,
        )
        .max(hashed_auth::falcon_authorization_weight(
            subtensor_hashed::falcon::ALGORITHM_512,
            0,
            CONSERVATIVE_CALL_LEN,
        ));
        let worst_auth = slh_verify
            .max(hashed_v1)
            .max(hashed_mldsa)
            .max(hashed_falcon);

        // Wrapper + EVM overhead: covers `Utility::as_protected_derivative`, Proxy,
        // Multisig, and EVM::call dispatch so PQ/Hashed direct swaps, single-layer
        // protected derivatives, Proxy/Multisig wrappers, and EVM::call all fit under
        // `Normal::max_extrinsic` without collapsing the lending position cap.
        let protected_derivative_overhead =
            <<Runtime as pallet_utility::Config>::WeightInfo as pallet_utility::WeightInfo>::as_protected_derivative()
                .saturating_add(RocksDbWeight::get().reads(1));
        let proxy_overhead =
            <<Runtime as pallet_subtensor_proxy::Config>::WeightInfo as pallet_subtensor_proxy::WeightInfo>::proxy(
                <Runtime as pallet_subtensor_proxy::Config>::MaxProxies::get(),
            );
        let multisig_overhead =
            <<Runtime as pallet_multisig::Config>::WeightInfo as pallet_multisig::WeightInfo>::as_multi_complete(
                <Runtime as pallet_multisig::Config>::MaxSignatories::get(),
                CONSERVATIVE_CALL_LEN,
            );
        let evm_overhead =
            <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(50_000, true)
                .saturating_add(evm_origin::HashedAddressMapping::extra_read_weight());

        system
            .saturating_add(nonce)
            .saturating_add(payment)
            .saturating_add(shield)
            .saturating_add(subtensor)
            .saturating_add(pq)
            .saturating_add(worst_auth)
            .saturating_add(
                protected_derivative_overhead
                    .max(proxy_overhead)
                    .max(multisig_overhead)
                    .max(evm_overhead),
            )
    }

    fn coldkey_swap_cost() -> Option<TaoBalance> {
        Some(subtensor_transaction_fee::RuntimeColdkeySwapCost::<Runtime>::get())
    }

    fn hotkey_swap_cost() -> Option<TaoBalance> {
        Some(subtensor_transaction_fee::RuntimeHotkeySwapCost::<Runtime>::get())
    }
}

impl pallet_subtensor::ColdkeySwapWeightBudget<AccountId> for RuntimeLending {
    fn transaction_extension_weight(announced: bool) -> Weight {
        <Self as pallet_subtensor::LendingInterface<AccountId>>::coldkey_swap_transaction_extension_weight(announced)
    }
}

impl Contains<RuntimeCall> for NoNestingCallFilter {
    fn contains(call: &RuntimeCall) -> bool {
        match call {
            RuntimeCall::Utility(inner) => {
                let calls = match inner {
                    pallet_utility::Call::force_batch { calls } => calls,
                    pallet_utility::Call::batch { calls } => calls,
                    pallet_utility::Call::batch_all { calls } => calls,
                    _ => &Vec::new(),
                };

                !calls.iter().any(|call| {
					matches!(call, RuntimeCall::Utility(inner) if matches!(inner, pallet_utility::Call::force_batch { .. } | pallet_utility::Call::batch_all { .. } | pallet_utility::Call::batch { .. }))
				})
            }
            _ => true,
        }
    }
}

// Configure FRAME pallets to include in runtime.

impl frame_system::Config for Runtime {
    // The basic call filter to use in dispatchable.
    type BaseCallFilter = InsideBoth<
        SafeMode,
        InsideBoth<NoNestingCallFilter, evm_origin::FrozenClassicalEvmCallFilter>,
    >;
    // Block & extrinsics weights: base values and limits.
    type BlockWeights = BlockWeights;
    // The maximum length of a block (in bytes).
    type BlockLength = BlockLength;
    // The identifier used to distinguish between accounts.
    type AccountId = AccountId;
    // The aggregated dispatch type that is available for extrinsics.
    type RuntimeCall = RuntimeCall;
    // The aggregated runtime tasks.
    type RuntimeTask = RuntimeTask;
    // The lookup mechanism to get account ID from whatever is passed in dispatchers.
    type Lookup = AccountIdLookup<AccountId, ()>;
    // The type for hashing blocks and tries.
    type Hash = Hash;
    // The hashing algorithm used.
    type Hashing = BlakeTwo256;
    // The ubiquitous event type.
    type RuntimeEvent = RuntimeEvent;
    // The ubiquitous origin type.
    type RuntimeOrigin = RuntimeOrigin;
    // Maximum number of block number to block hash mappings to keep (oldest pruned first).
    type BlockHashCount = BlockHashCount;
    // The weight of database operations that the runtime can invoke.
    type DbWeight = RocksDbWeight;
    // Version of the runtime.
    type Version = Version;
    // Converts a module to the index of the module in `construct_runtime!`.
    //
    // This type is being generated by `construct_runtime!`.
    type PalletInfo = PalletInfo;
    // What to do if a new account is created.
    type OnNewAccount = ();
    // What to do if an account is fully reaped from the system.
    type OnKilledAccount = LimitOrders;
    // The data to be stored in an account.
    type AccountData = pallet_balances::AccountData<Balance>;
    // Weight information for the extrinsics of this pallet.
    type SystemWeightInfo = frame_system::weights::SubstrateWeight<Runtime>;
    // This is used as an identifier of the chain. 42 is the generic substrate prefix.
    type SS58Prefix = SS58Prefix;
    // The set code logic, just the default since we're not a parachain.
    type OnSetCode = ();
    type MaxConsumers = frame_support::traits::ConstU32<16>;
    type Nonce = Nonce;
    type Block = Block;
    type SingleBlockMigrations = ();
    type MultiBlockMigrator = ();
    type PreInherents = ();
    type PostInherents = ();
    type PostTransactions = ();
    type ExtensionsWeightInfo = frame_system::SubstrateExtensionsWeight<Runtime>;
    type DispatchExtension = (
        pallet_subtensor::CheckColdkeySwap<Runtime>,
        pallet_subtensor::CheckWeights<Runtime>,
        pallet_subtensor::CheckRateLimits<Runtime>,
        pallet_subtensor::CheckDelegateTake<Runtime>,
        pallet_subtensor::CheckServingEndpoints<Runtime>,
        pallet_subtensor::CheckEvmKeyAssociation<Runtime>,
    );
}

impl pallet_insecure_randomness_collective_flip::Config for Runtime {}

impl pallet_aura::Config for Runtime {
    type AuthorityId = AuraId;
    type DisabledValidators = ();
    type MaxAuthorities = ConstU32<32>;
    type AllowMultipleBlocksPerSlot = ConstBool<false>;
    type SlotDuration = pallet_aura::MinimumPeriodTimesTwo<Runtime>;
}

impl pallet_grandpa::Config for Runtime {
    type RuntimeEvent = RuntimeEvent;

    type KeyOwnerProof = sp_core::Void;

    type WeightInfo = (); // pallet_grandpa exports only default implementation
    type MaxAuthorities = ConstU32<32>;
    type MaxSetIdSessionEntries = ConstU64<0>;
    type MaxNominators = ConstU32<20>;

    type EquivocationReportSystem = ();
}

/// Babe epoch duration.
///
/// Staging this Babe constant prior to enacting the full Babe upgrade so the node
/// can build itself a `BabeConfiguration` prior to the upgrade taking place.
pub const EPOCH_DURATION_IN_SLOTS: u64 = prod_or_fast!(4 * HOURS as u64, MINUTES as u64 / 6);

/// 1 in 4 blocks (on average, not counting collisions) will be primary babe blocks.
/// The choice of is done in accordance to the slot duration and expected target
/// block time, for safely resisting network delays of maximum two seconds.
/// <https://research.web3.foundation/en/latest/polkadot/BABE/Babe/#6-practical-results>
///
/// Staging this Babe constant prior to enacting the full Babe upgrade so the node
/// can build itself a `BabeConfiguration` prior to the upgrade taking place.
pub const PRIMARY_PROBABILITY: (u64, u64) = (1, 4);

/// The BABE epoch configuration at genesis.
///
/// Staging this Babe constant prior to enacting the full Babe upgrade so the node
/// can build itself a `BabeConfiguration` prior to the upgrade taking place.
pub const BABE_GENESIS_EPOCH_CONFIG: sp_consensus_babe::BabeEpochConfiguration =
    sp_consensus_babe::BabeEpochConfiguration {
        c: PRIMARY_PROBABILITY,
        allowed_slots: sp_consensus_babe::AllowedSlots::PrimaryAndSecondaryVRFSlots,
    };

impl pallet_timestamp::Config for Runtime {
    // A timestamp: milliseconds since the unix epoch.
    type Moment = u64;
    type OnTimestampSet = Aura;
    type MinimumPeriod = ConstU64<{ SLOT_DURATION / 2 }>;
    type WeightInfo = pallet_timestamp::weights::SubstrateWeight<Runtime>;
}

impl pallet_utility::Config for Runtime {
    type RuntimeCall = RuntimeCall;
    type DerivedAccountPolicy = hashed_auth::HashedDerivedPolicy;
    type SafeDerivationWeight = SafeDerivationWeight;
    type PalletsOrigin = OriginCaller;
    #[cfg(not(test))]
    type WeightInfo = pallet_utility::weights::SubstrateWeight<Runtime>;
    #[cfg(test)]
    type WeightInfo = mldsa_test_weights::Utility;
}

parameter_types! {
    pub const DisallowPermissionlessEnterDuration: BlockNumber = 0;
    pub const DisallowPermissionlessExtendDuration: BlockNumber = 0;

    pub const RootEnterDuration: BlockNumber = 5 * 60 * 24; // 24 hours

    pub const RootExtendDuration: BlockNumber = 5 * 60 * 12; // 12 hours

    pub const DisallowPermissionlessEntering: Option<Balance> = None;
    pub const DisallowPermissionlessExtending: Option<Balance> = None;
    pub const DisallowPermissionlessRelease: Option<BlockNumber> = None;
}

/// Calls that still dispatch while safe mode is active.
///
/// `MevShield` calls are deliberately absent: encrypted submission is unavailable during
/// safe mode. Its key announcement inherent fails, so the shield keys stop rotating, and
/// a `submit_encrypted` carrier fails with `CallFiltered`, so the proposer never decrypts
/// it. Allowing encrypted submission here would require both `submit_encrypted` and
/// `announce_next_key`, and is a policy decision to make explicitly (see the
/// pallet-shield README, "Safe mode").
pub struct SafeModeWhitelistedCalls;
impl Contains<RuntimeCall> for SafeModeWhitelistedCalls {
    fn contains(call: &RuntimeCall) -> bool {
        matches!(
            call,
            RuntimeCall::Sudo(_)
                | RuntimeCall::Multisig(_)
                | RuntimeCall::System(_)
                | RuntimeCall::SafeMode(_)
                | RuntimeCall::Timestamp(_)
                | RuntimeCall::SubtensorModule(
                    pallet_subtensor::Call::set_weights { .. }
                        | pallet_subtensor::Call::serve_axon { .. }
                )
                | RuntimeCall::Commitments(pallet_commitments::Call::set_commitment { .. })
                // The guardian (or root) can still stop the hub. Resuming it waits for
                // the end of safe mode.
                | RuntimeCall::Rails(pallet_rails::Call::set_paused { paused: true })
        )
    }
}

impl pallet_safe_mode::Config for Runtime {
    type RuntimeEvent = RuntimeEvent;
    type Currency = Balances;
    type RuntimeHoldReason = RuntimeHoldReason;
    type WhitelistedCalls = SafeModeWhitelistedCalls;
    type EnterDuration = DisallowPermissionlessEnterDuration;
    type ExtendDuration = DisallowPermissionlessExtendDuration;
    type EnterDepositAmount = DisallowPermissionlessEntering;
    type ExtendDepositAmount = DisallowPermissionlessExtending;
    type ForceEnterOrigin = EnsureRootWithSuccess<AccountId, RootEnterDuration>;
    type ForceExtendOrigin = EnsureRootWithSuccess<AccountId, RootExtendDuration>;
    type ForceExitOrigin = EnsureRoot<AccountId>;
    type ForceDepositOrigin = EnsureRoot<AccountId>;
    type Notify = ();
    type ReleaseDelay = DisallowPermissionlessRelease;
    type WeightInfo = pallet_safe_mode::weights::SubstrateWeight<Runtime>;
}

// Existential deposit.
pub const EXISTENTIAL_DEPOSIT: u64 = 500;
parameter_types! {
    pub const ExistentialDeposit: TaoBalance = TaoBalance::new(500);
}

impl pallet_balances::Config for Runtime {
    type MaxLocks = ConstU32<50>;
    type MaxReserves = ConstU32<50>;
    type ReserveIdentifier = [u8; 8];
    // The type for recording an account's balance.
    type Balance = Balance;
    // The ubiquitous event type.
    type RuntimeEvent = RuntimeEvent;
    type DustRemoval = pallet_subtensor::SubtensorDustRemoval<Runtime>;
    type ExistentialDeposit = ExistentialDeposit;
    type AccountStore = System;
    type WeightInfo = pallet_balances::weights::SubstrateWeight<Runtime>;

    type RuntimeHoldReason = RuntimeHoldReason;
    type RuntimeFreezeReason = RuntimeFreezeReason;
    type FreezeIdentifier = RuntimeFreezeReason;
    type MaxFreezes = ConstU32<50>;
    type DoneSlashHandler = ();
}

impl pallet_alpha_assets::Config for Runtime {}

// Implement AuthorshipInfo trait for Runtime to satisfy pallet transaction
// fee OnUnbalanced trait bounds
fn aura_authority_account(
    authority_id: &AuraId,
    slot: Option<sp_consensus_aura::Slot>,
) -> Option<AccountId32> {
    AdminUtils::resolve_authority_account(authority_id, slot)
}

parameter_types! {
    // A replacement made during execution is effective for child slots. Remember the
    // sealing account (including an unmapped author) before the first replacement.
    storage AuraRotationBlockAuthor: Option<(BlockNumber, sp_consensus_aura::Slot, Option<AccountId32>)> = None;
}

fn rotation_block_author(slot: sp_consensus_aura::Slot) -> Option<Option<AccountId32>> {
    let (number, saved_slot, account) = AuraRotationBlockAuthor::get()?;
    (saved_slot == slot && System::block_number() == number).then_some(account)
}

fn roster_author_account(slot: sp_consensus_aura::Slot) -> Option<AccountId32> {
    let authorities = Aura::authorities_for_slot(slot);
    let index = *slot % NonZeroU64::new(authorities.len() as u64)?;
    aura_authority_account(authorities.get(index as usize)?, Some(slot))
}

fn block_author_account(slot: sp_consensus_aura::Slot) -> Option<AccountId32> {
    rotation_block_author(slot).unwrap_or_else(|| roster_author_account(slot))
}

fn fallback_author_account<'a, F: FindAuthor<u32>>(
    digests: impl IntoIterator<Item = (ConsensusEngineId, &'a [u8])> + 'a,
) -> Option<AccountId32> {
    let index = F::find_author(digests)?;
    aura_authority_account(
        pallet_aura::Authorities::<Runtime>::get().get(index as usize)?,
        None,
    )
}

pub struct BlockAuthorFromAura<F>(core::marker::PhantomData<F>);

impl<F: FindAuthor<u32>> BlockAuthorFromAura<F> {
    pub fn get_block_author() -> Option<AccountId32> {
        if let Some(slot) = Aura::current_slot_from_digests() {
            return block_author_account(slot);
        }
        let digest = System::digest();
        fallback_author_account::<F>(
            digest
                .logs()
                .iter()
                .filter_map(|item| item.as_pre_runtime()),
        )
    }
}

impl AuthorshipInfo<AccountId32> for Runtime {
    fn author() -> Option<AccountId32> {
        BlockAuthorFromAura::<Aura>::get_block_author()
    }
}

impl<F: FindAuthor<u32>> AuthorshipInfo<sp_runtime::AccountId32> for BlockAuthorFromAura<F> {
    fn author() -> Option<sp_runtime::AccountId32> {
        Self::get_block_author()
    }
}

parameter_types! {
    pub const TargetBlockFullness: Perquintill = Perquintill::from_percent(25);
    /// Tuned for 12s blocks: ~4.3h empty (1,288 blocks) 1.0 -> 0.2, ~1.4h full (430 blocks) 0.2 -> 1.0.
    pub AdjustmentVariable: Multiplier = Multiplier::saturating_from_rational(5, 1_000);
    /// Cap at 1.0x so dynamic fees never rise above the baseline schedule.
    pub MaximumMultiplier: Multiplier = Multiplier::one();
}

impl subtensor_transaction_fee::transaction_fee_parameters::Config for Runtime {}

impl pallet_transaction_payment::Config for Runtime {
    type RuntimeEvent = RuntimeEvent;
    type OnChargeTransaction = SubtensorTxFeeHandler<Balances, TransactionFeeHandler<Runtime>>;
    // Convert dispatch weight to a chargeable fee.
    type WeightToFee = subtensor_transaction_fee::LinearWeightToFee<Runtime>;
    type OperationalFeeMultiplier = ConstU8<5>;
    type LengthToFee = subtensor_transaction_fee::LinearLengthToFee<Runtime>;
    type FeeMultiplierUpdate = subtensor_transaction_fee::RuntimeFeeMultiplier<
        Self,
        TargetBlockFullness,
        AdjustmentVariable,
        MaximumMultiplier,
    >;
    type WeightInfo = pallet_transaction_payment::weights::SubstrateWeight<Runtime>;
}

impl pallet_sudo::Config for Runtime {
    type RuntimeEvent = RuntimeEvent;
    type RuntimeCall = RuntimeCall;

    type WeightInfo = pallet_sudo::weights::SubstrateWeight<Runtime>;

    fn ensure_key_change(successor: Option<&AccountId>) -> sp_runtime::DispatchResult {
        if pallet_pq_keys::EcFrozen::<Runtime>::get() {
            hashed_auth::ensure_freeze_sudo(successor)?;
        }
        Ok(())
    }
}

parameter_types! {
    // According to multisig pallet, key and value size be computed as follows:
    // value size is `4 + sizeof((BlockNumber, Balance, AccountId))` bytes
    // key size is `32 + sizeof(AccountId)` bytes.
    // For our case, One storage item; key size is 32+32=64 bytes; value is size 4+4+8+32 bytes = 48 bytes.
    pub const DepositBase: Balance = deposit(1, 112);
    // Additional storage item size of 32 bytes.
    pub const DepositFactor: Balance = deposit(0, 32);
    pub const MaxSignatories: u32 = subtensor_hashed::safe::MAX_MULTISIG_SIGNATORIES;
}

impl pallet_multisig::Config for Runtime {
    type RuntimeEvent = RuntimeEvent;
    type RuntimeCall = RuntimeCall;
    type Currency = Balances;
    type DepositBase = DepositBase;
    type DepositFactor = DepositFactor;
    type MaxSignatories = MaxSignatories;
    type WeightInfo = pallet_multisig::weights::SubstrateWeight<Runtime>;
    type BlockNumberProvider = System;
    type SafeDerivationWeight = SafeDerivationWeight;
    type AccountPolicy = hashed_auth::HashedMultisigPolicy;
}

/// Weight for bounded off-curve composite account derivation.
pub struct SafeDerivationWeight;
impl Get<Weight> for SafeDerivationWeight {
    fn get() -> Weight {
        #[cfg(test)]
        {
            hashed_auth::TestVerificationWeight::get()
        }
        #[cfg(not(test))]
        {
            Weight::from_parts(298_264_000, 0)
        }
    }
}

// Proxy Pallet config
parameter_types! {
    // One storage item; key size sizeof(AccountId) = 32, value sizeof(Balance) = 8; 40 total
    pub const ProxyDepositBase: Balance = deposit(1, 40);
    // Adding 32 bytes + sizeof(ProxyType) = 32 + 1
    pub const ProxyDepositFactor: Balance = deposit(0, 33);
    pub const MaxProxies: u32 = 20; // max num proxies per acct
    pub const MaxPending: u32 = 15 * 5; // max blocks pending ~15min
    // 16 bytes
    pub const AnnouncementDepositBase: Balance =  deposit(1, 16);
    // 68 bytes per announcement
    pub const AnnouncementDepositFactor: Balance = deposit(0, 68);
}

impl pallet_proxy::Config for Runtime {
    type RuntimeCall = RuntimeCall;
    type Currency = Balances;
    type AccountPolicy = hashed_auth::HashedProxyPolicy;
    type SafeDerivationWeight = SafeDerivationWeight;
    type ProxyType = ProxyType;
    type ProxyDepositBase = ProxyDepositBase;
    type ProxyDepositFactor = ProxyDepositFactor;
    type MaxProxies = MaxProxies;
    #[cfg(not(test))]
    type WeightInfo = pallet_proxy::weights::SubstrateWeight<Runtime>;
    #[cfg(test)]
    type WeightInfo = mldsa_test_weights::Proxy;
    type MaxPending = MaxPending;
    type CallHasher = BlakeTwo256;
    type AnnouncementDepositBase = AnnouncementDepositBase;
    type AnnouncementDepositFactor = AnnouncementDepositFactor;
    type BlockNumberProvider = System;
}

pub struct Proxier;
impl ProxyInterface<AccountId> for Proxier {
    fn add_lease_beneficiary_proxy(lease: &AccountId, beneficiary: &AccountId) -> DispatchResult {
        pallet_proxy::Pallet::<Runtime>::add_proxy_delegate(
            lease,
            beneficiary.clone(),
            ProxyType::SubnetLeaseBeneficiary,
            0,
        )
    }

    fn remove_lease_beneficiary_proxy(
        lease: &AccountId,
        beneficiary: &AccountId,
    ) -> DispatchResult {
        pallet_proxy::Pallet::<Runtime>::remove_proxy_delegate(
            lease,
            beneficiary.clone(),
            ProxyType::SubnetLeaseBeneficiary,
            0,
        )
    }

    fn has_lease_beneficiary_proxy(lease: &AccountId, beneficiary: &AccountId) -> bool {
        pallet_proxy::Proxies::<Runtime>::get(lease)
            .0
            .iter()
            .any(|proxy| {
                proxy.delegate == *beneficiary
                    && proxy.proxy_type == ProxyType::SubnetLeaseBeneficiary
                    && proxy.delay == 0
            })
    }

    fn has_delegator_proxies(delegator: &AccountId) -> bool {
        !pallet_proxy::Proxies::<Runtime>::get(delegator)
            .0
            .is_empty()
    }

    fn any_proxy_is_immediate(delegator: &AccountId, delegate: &AccountId) -> Option<bool> {
        use frame_support::traits::Contains;
        if !crate::hashed_auth::HashedProxyPolicy::contains(&(delegator.clone(), delegate.clone()))
        {
            return None;
        }
        let proxies = pallet_proxy::Proxies::<Runtime>::get(delegator).0;
        let mut has_delayed_self = false;
        let mut has_other_any = false;
        for p in &proxies {
            if p.proxy_type != ProxyType::Any {
                continue;
            }
            if p.delegate == *delegate {
                if p.delay == 0 {
                    return Some(true);
                }
                has_delayed_self = true;
            } else {
                has_other_any = true;
            }
        }
        (has_delayed_self && !has_other_any).then_some(false)
    }
}

pub struct CommitmentsI;

#[test]
#[allow(clippy::unwrap_used)]
fn lease_recovery_rolls_back_real_proxy_storage_on_a_late_failure() {
    use frame_support::{assert_noop, assert_ok};
    use pallet_subtensor::{
        Lock, SubnetLeaseShares, SubnetLeases, SubnetUidToLeaseId, staking::lock::LockState,
        subnets::leasing::SubnetLease,
    };
    use sp_runtime::{BuildStorage, Percent};
    use substrate_fixed::types::U64F64;

    let old = AccountId::new([81; 32]);
    let new = AccountId::new([82; 32]);
    let lease_coldkey = AccountId::new([83; 32]);
    let lease_hotkey = AccountId::new([84; 32]);
    let netuid = subtensor_runtime_common::NetUid::from(1);
    let storage = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![(lease_coldkey.clone(), 100_000_000_000u64.into())],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        System::set_block_number(1);
        SubnetLeases::<Runtime>::insert(
            0,
            SubnetLease {
                beneficiary: old.clone(),
                coldkey: lease_coldkey.clone(),
                hotkey: lease_hotkey.clone(),
                emissions_share: Percent::from_percent(30),
                end_block: None,
                netuid,
                cost: 0u64.into(),
            },
        );
        SubnetUidToLeaseId::<Runtime>::insert(netuid, 0);
        SubnetLeaseShares::<Runtime>::insert(0, &old, U64F64::from_num(1));
        assert_ok!(Proxier::add_lease_beneficiary_proxy(&lease_coldkey, &old));
        SubtensorModule::insert_lock_state(
            &new,
            netuid,
            &lease_hotkey,
            LockState {
                locked_mass: 1_000u64.into(),
                conviction: U64F64::from_num(0),
                last_update: 1,
            },
        );
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&old, &new),
            pallet_subtensor::Error::<Runtime>::ActiveLockExists
        );
        assert!(
            Proxy::find_proxy(
                &lease_coldkey,
                &old,
                Some(ProxyType::SubnetLeaseBeneficiary)
            )
            .is_ok()
        );
        assert!(
            Proxy::find_proxy(
                &lease_coldkey,
                &new,
                Some(ProxyType::SubnetLeaseBeneficiary)
            )
            .is_err()
        );
        assert_eq!(
            SubnetLeaseShares::<Runtime>::get(0, &old),
            U64F64::from_num(1)
        );
        assert!(!SubnetLeaseShares::<Runtime>::contains_key(0, &new));
        assert_eq!(SubnetLeases::<Runtime>::get(0).unwrap().beneficiary, old);

        Lock::<Runtime>::remove((&new, netuid, &lease_hotkey));
        assert_ok!(SubtensorModule::do_swap_coldkey(&old, &new));
        assert!(
            Proxy::find_proxy(
                &lease_coldkey,
                &old,
                Some(ProxyType::SubnetLeaseBeneficiary)
            )
            .is_err()
        );
        assert!(
            Proxy::find_proxy(
                &lease_coldkey,
                &new,
                Some(ProxyType::SubnetLeaseBeneficiary)
            )
            .is_ok()
        );
        assert_eq!(SubnetLeases::<Runtime>::get(0).unwrap().beneficiary, new);
    });
}

impl CommitmentsInterface<AccountId> for CommitmentsI {
    fn purge_netuid(
        netuid: NetUid,
        weight_meter: &mut frame_support::weights::WeightMeter,
    ) -> bool {
        pallet_commitments::Pallet::<Runtime>::purge_channel_netuid(netuid, weight_meter)
            && pallet_commitments::Pallet::<Runtime>::purge_netuid(netuid, weight_meter)
    }

    fn purge_neuron(netuid: NetUid, account: &AccountId) {
        pallet_commitments::Pallet::<Runtime>::purge_neuron(netuid, account);
        pallet_commitments::Pallet::<Runtime>::purge_channel_neuron(netuid, account);
    }

    fn swap_neuron(netuid: NetUid, old_hotkey: &AccountId, new_hotkey: &AccountId) {
        pallet_commitments::Pallet::<Runtime>::swap_neuron(netuid, old_hotkey, new_hotkey);
    }
}

parameter_types! {
    pub MaximumSchedulerWeight: Weight = Perbill::from_percent(80) *
        BlockWeights::get().max_block;
    pub const MaxScheduledPerBlock: u32 = 50;
    pub const NoPreimagePostponement: Option<u32> = Some(10);
}

/// Used the compare the privilege of an origin inside the scheduler.
pub struct OriginPrivilegeCmp;

impl PrivilegeCmp<OriginCaller> for OriginPrivilegeCmp {
    fn cmp_privilege(left: &OriginCaller, right: &OriginCaller) -> Option<Ordering> {
        if left == right {
            return Some(Ordering::Equal);
        }

        match (left, right) {
            // Root is greater than anything.
            (OriginCaller::system(frame_system::RawOrigin::Root), _) => Some(Ordering::Greater),
            // For every other origin we don't care, as they are not used for `ScheduleOrigin`.
            _ => None,
        }
    }
}

impl pallet_scheduler::Config for Runtime {
    type RuntimeOrigin = RuntimeOrigin;
    type RuntimeEvent = RuntimeEvent;
    type PalletsOrigin = OriginCaller;
    type RuntimeCall = RuntimeCall;
    type MaximumWeight = MaximumSchedulerWeight;
    type ScheduleOrigin = EnsureRoot<AccountId>;
    type MaxScheduledPerBlock = MaxScheduledPerBlock;
    type WeightInfo = pallet_scheduler::weights::SubstrateWeight<Runtime>;
    type OriginPrivilegeCmp = OriginPrivilegeCmp;
    type Preimages = Preimage;
    type BlockNumberProvider = System;
}

parameter_types! {
    pub const PreimageMaxSize: u32 = 4096 * 1024;
    pub const PreimageBaseDeposit: Balance = deposit(2, 64);
    pub const PreimageByteDeposit: Balance = deposit(0, 1);
    pub const PreimageHoldReason: RuntimeHoldReason =
        RuntimeHoldReason::Preimage(pallet_preimage::HoldReason::Preimage);
}

impl pallet_preimage::Config for Runtime {
    type WeightInfo = pallet_preimage::weights::SubstrateWeight<Runtime>;
    type RuntimeEvent = RuntimeEvent;
    type Currency = Balances;
    type ManagerOrigin = EnsureRoot<AccountId>;
    type Consideration = HoldConsideration<
        AccountId,
        Balances,
        PreimageHoldReason,
        LinearStoragePrice<PreimageBaseDeposit, PreimageByteDeposit, Balance>,
    >;
}

parameter_types! {
    pub const MaxCommitFieldsInner: u32 = 3;
    pub const CommitmentInitialDeposit: Balance = TaoBalance::ZERO; // Free
    pub const CommitmentFieldDeposit: Balance = TaoBalance::ZERO; // Free
}

#[subtensor_macros::freeze_struct("7c76bd954afbb54e")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, TypeInfo)]
pub struct MaxCommitFields;
impl Get<u32> for MaxCommitFields {
    fn get() -> u32 {
        MaxCommitFieldsInner::get()
    }
}

#[subtensor_macros::freeze_struct("c39297f5eb97ee82")]
pub struct AllowCommitments;
impl CanCommit<AccountId> for AllowCommitments {
    type Error = pallet_subtensor::Error<Runtime>;

    #[cfg(not(feature = "runtime-benchmarks"))]
    fn validate(netuid: NetUid, address: &AccountId) -> Result<(), Self::Error> {
        if !SubtensorModule::if_subnet_exist(netuid) {
            return Err(pallet_subtensor::Error::<Runtime>::SubnetNotExists);
        }
        if !SubtensorModule::is_hotkey_registered_on_network(netuid, address) {
            return Err(pallet_subtensor::Error::<Runtime>::HotKeyNotRegisteredInSubNet);
        }
        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn validate(_: NetUid, _: &AccountId) -> Result<(), Self::Error> {
        Ok(())
    }

    fn validation_weight() -> frame_support::weights::Weight {
        #[cfg(not(feature = "runtime-benchmarks"))]
        {
            <Runtime as frame_system::Config>::DbWeight::get().reads(2)
        }

        #[cfg(feature = "runtime-benchmarks")]
        {
            frame_support::weights::Weight::zero()
        }
    }
}

pub struct ResetBondsOnCommit;
impl OnMetadataCommitment<AccountId> for ResetBondsOnCommit {
    fn on_metadata_commitment(netuid: NetUid, address: &AccountId) -> Weight {
        SubtensorModule::reset_bonds_for_subnet(netuid, address)
    }

    fn reset_bonds_weight() -> frame_support::weights::Weight {
        SubtensorModule::reset_bonds_weight()
    }
}

pub struct GetCommitmentsStruct;
impl GetCommitments<AccountId> for GetCommitmentsStruct {
    fn get_commitments(netuid: NetUid) -> Vec<(AccountId, Vec<u8>)> {
        pallet_commitments::Pallet::<Runtime>::get_commitments(netuid)
    }
}

impl pallet_commitments::Config for Runtime {
    type Currency = Balances;
    type WeightInfo = pallet_commitments::weights::SubstrateWeight<Runtime>;

    type CanCommit = AllowCommitments;
    type OnMetadataCommitment = ResetBondsOnCommit;

    type MaxFields = MaxCommitFields;
    type InitialDeposit = CommitmentInitialDeposit;
    type FieldDeposit = CommitmentFieldDeposit;
    type TempoInterface = TempoInterface;
    type CommitBurn = SubtensorModule;
}

pub struct TempoInterface;
impl pallet_commitments::GetTempoInterface for TempoInterface {
    fn get_epoch_index(netuid: NetUid, cur_block: u64) -> u64 {
        SubtensorModule::get_epoch_index(netuid, cur_block)
    }
}

impl pallet_commitments::GetTempoInterface for Runtime {
    fn get_epoch_index(netuid: NetUid, cur_block: u64) -> u64 {
        SubtensorModule::get_epoch_index(netuid, cur_block)
    }
}

pub const INITIAL_SUBNET_TEMPO: u16 = prod_or_fast!(360, 10);

// 30 days at 12 seconds per block = 216000
pub const INITIAL_CHILDKEY_TAKE_RATELIMIT: u64 = prod_or_fast!(216000, 5);

pub const EVM_KEY_ASSOCIATE_RATELIMIT: u64 = prod_or_fast!(7200, 1); // 24 * 60 * 60 / 12; // 1 day

// Configure the pallet subtensor.
parameter_types! {
    pub const SubtensorInitialRho: u16 = 10;
    pub const SubtensorInitialAlphaSigmoidSteepness: i16 = 1000;
    pub const SubtensorInitialKappa: u16 = 32_767; // 0.5 = 65535/2
    pub const SubtensorInitialMaxAllowedUids: u16 = 256;
    pub const SubtensorInitialIssuance: TaoBalance = TaoBalance::ZERO;
    pub const SubtensorInitialMinAllowedWeights: u16 = 1024;
    pub const SubtensorInitialEmissionValue: u16 = 0;
    pub const SubtensorInitialValidatorPruneLen: u64 = 1;
    pub const SubtensorInitialScalingLawPower: u16 = 50; // 0.5
    pub const SubtensorInitialMaxAllowedValidators: u16 = 128;
    pub const SubtensorInitialTempo: u16 = INITIAL_SUBNET_TEMPO;
    pub const SubtensorInitialDifficulty: u64 = 10_000_000;
    pub const SubtensorInitialAdjustmentInterval: u16 = 100;
    pub const SubtensorInitialAdjustmentAlpha: u64 = 0; // no weight to previous value.
    pub const SubtensorInitialTargetRegistrationsPerInterval: u16 = 2;
    pub const SubtensorInitialImmunityPeriod: u16 = 4096;
    pub const SubtensorInitialActivityCutoff: u16 = 5000;
    pub const SubtensorInitialMaxRegistrationsPerBlock: u16 = 1;
    pub const SubtensorInitialPruningScore : u16 = u16::MAX;
    pub const SubtensorInitialBondsMovingAverage: u64 = 900_000;
    pub const SubtensorInitialBondsPenalty: u16 = u16::MAX;
    pub const SubtensorInitialBondsResetOn: bool = false;
    pub const SubtensorInitialDefaultTake: u16 = 11_796; // 18% honest number.
    pub const SubtensorInitialMinDelegateTake: u16 = 0; // Allow 0% delegate take
    pub const SubtensorInitialDefaultChildKeyTake: u16 = 0; // Allow 0% childkey take
    pub const SubtensorInitialMinChildKeyTake: u16 = 0; // 0 %
    pub const SubtensorInitialMaxChildKeyTake: u16 = 11_796; // 18 %
    pub const SubtensorInitialWeightsVersionKey: u64 = 0;
    pub const SubtensorInitialMinDifficulty: u64 = 10_000_000;
    pub const SubtensorInitialMaxDifficulty: u64 = u64::MAX / 4;
    pub const SubtensorInitialServingRateLimit: u64 = 50;
    pub const SubtensorInitialBurn: TaoBalance = TaoBalance::new(100_000_000); // 0.1 tao
    pub const SubtensorInitialMinBurn: TaoBalance = TaoBalance::new(500_000); // 500k RAO
    pub const SubtensorInitialMinStake: TaoBalance = TaoBalance::new(2_000_000); // 0.002 tao
    pub const SubtensorInitialMinTransfer: TaoBalance = TaoBalance::new(100_000); // 0.0001 tao
    pub const SubtensorInitialMaxBurn: TaoBalance = TaoBalance::new(100_000_000_000); // 100 tao
    pub const MinBurnUpperBound: TaoBalance = TaoBalance::new(1_000_000_000); // 1 TAO
    pub const MaxBurnLowerBound: TaoBalance = TaoBalance::new(100_000_000); // 0.1 TAO
    pub const SubtensorMinTempo: u16 = pallet_subtensor::MIN_TEMPO;
    pub const SubtensorMaxTempo: u16 = pallet_subtensor::MAX_TEMPO;
    pub const SubtensorMinActivityCutoffFactorMilli: u32 =
        pallet_subtensor::MIN_ACTIVITY_CUTOFF_FACTOR_MILLI;
    pub const SubtensorMaxActivityCutoffFactorMilli: u32 =
        pallet_subtensor::MAX_ACTIVITY_CUTOFF_FACTOR_MILLI;
    pub const SubtensorInitialTxRateLimit: u64 = 1000;
    pub const SubtensorInitialTxDelegateTakeRateLimit: u64 = 216000; // 30 days at 12 seconds per block
    pub const SubtensorInitialTxChildKeyTakeRateLimit: u64 = INITIAL_CHILDKEY_TAKE_RATELIMIT;
    pub const SubtensorInitialRAORecycledForRegistration: TaoBalance = TaoBalance::ZERO; // 0 rao
    pub const SubtensorInitialRequiredStakePercentage: u64 = 1; // 1 percent of total stake
    pub const SubtensorInitialNetworkImmunity: u64 = 1_296_000;
    pub const SubtensorInitialMinAllowedUids: u16 = 64;
    pub const SubtensorInitialMinLockCost: TaoBalance = TaoBalance::new(1_000_000_000_000_u64); // 1000 TAO
    pub const SubtensorInitialSubnetOwnerCut: u16 = 11_796; // 18 percent
    pub const SubtensorInitialNetworkLockReductionInterval: u64 = 14 * 7200;
    pub const SubtensorInitialNetworkRateLimit: u64 = 7200;
    pub const SubtensorInitialKeySwapCost: TaoBalance = TaoBalance::new(100_000_000); // 0.1 TAO
    pub const InitialAlphaHigh: u16 = 58982; // Represents 0.9 as per the production default
    pub const InitialAlphaLow: u16 = 45875; // Represents 0.7 as per the production default
    pub const InitialLiquidAlphaOn: bool = false; // Default value for LiquidAlphaOn
    pub const InitialYuma3On: bool = false; // Default value for Yuma3On
    pub const InitialColdkeySwapAnnouncementDelay: BlockNumber = prod_or_fast!(5 * 24 * 60 * 60 / 12, 50); // 5 days
    pub const InitialColdkeySwapReannouncementDelay: BlockNumber = prod_or_fast!(24 * 60 * 60 / 12, 10); // 1 day
    pub const InitialDissolveNetworkScheduleDuration: BlockNumber = 5 * 24 * 60 * 60 / 12; // 5 days
    pub const SubtensorInitialTaoWeight: u64 = 971_718_665_099_567_868; // ~5.27% TAO weight.
    pub const InitialEmaPriceHalvingPeriod: u64 = 201_600_u64; // 4 weeks
    // 0 days
    pub const InitialStartCallDelay: u64 = 0;
    pub const SubtensorInitialKeySwapOnSubnetCost: TaoBalance = TaoBalance::new(1_000_000); // 0.001 TAO
    pub const HotkeySwapOnSubnetInterval : BlockNumber = prod_or_fast!(24 * 60 * 60 / 12, 1); // 1 day
    pub const LeaseDividendsDistributionInterval: BlockNumber = 100; // 100 blocks
    pub const MaxImmuneUidsPercentage: Percent = Percent::from_percent(80);
    pub const EvmKeyAssociateRateLimit: u64 = EVM_KEY_ASSOCIATE_RATELIMIT;
    pub const SubtensorPalletId: PalletId = PalletId(*b"subtensr");
    pub const BurnAccountId: PalletId = PalletId(*b"burntnsr");
    pub const SubtensorMaxEpochsPerBlock: u8 = prod_or_fast!(2, 32);
}

impl pallet_subtensor::Config for Runtime {
    type HotkeyOwnerPolicy = hashed_owner::HashedHotkeyOwnerPolicy;
    type RuntimeCall = RuntimeCall;
    type SudoRuntimeCall = RuntimeCall;
    type Currency = Balances;
    type Scheduler = Scheduler;
    type InitialRho = SubtensorInitialRho;
    type InitialAlphaSigmoidSteepness = SubtensorInitialAlphaSigmoidSteepness;
    type InitialKappa = SubtensorInitialKappa;
    type InitialMinAllowedUids = SubtensorInitialMinAllowedUids;
    type InitialMaxAllowedUids = SubtensorInitialMaxAllowedUids;
    type InitialBondsMovingAverage = SubtensorInitialBondsMovingAverage;
    type InitialBondsPenalty = SubtensorInitialBondsPenalty;
    type InitialBondsResetOn = SubtensorInitialBondsResetOn;
    type InitialIssuance = SubtensorInitialIssuance;
    type InitialMinAllowedWeights = SubtensorInitialMinAllowedWeights;
    type InitialEmissionValue = SubtensorInitialEmissionValue;
    type InitialValidatorPruneLen = SubtensorInitialValidatorPruneLen;
    type InitialScalingLawPower = SubtensorInitialScalingLawPower;
    type InitialTempo = SubtensorInitialTempo;
    type InitialDifficulty = SubtensorInitialDifficulty;
    type InitialAdjustmentInterval = SubtensorInitialAdjustmentInterval;
    type InitialAdjustmentAlpha = SubtensorInitialAdjustmentAlpha;
    type InitialTargetRegistrationsPerInterval = SubtensorInitialTargetRegistrationsPerInterval;
    type InitialImmunityPeriod = SubtensorInitialImmunityPeriod;
    type InitialActivityCutoff = SubtensorInitialActivityCutoff;
    type InitialMaxRegistrationsPerBlock = SubtensorInitialMaxRegistrationsPerBlock;
    type InitialPruningScore = SubtensorInitialPruningScore;
    type InitialMaxAllowedValidators = SubtensorInitialMaxAllowedValidators;
    type InitialDefaultDelegateTake = SubtensorInitialDefaultTake;
    type InitialDefaultChildKeyTake = SubtensorInitialDefaultChildKeyTake;
    type InitialMinDelegateTake = SubtensorInitialMinDelegateTake;
    type InitialMinChildKeyTake = SubtensorInitialMinChildKeyTake;
    type InitialWeightsVersionKey = SubtensorInitialWeightsVersionKey;
    type InitialMaxDifficulty = SubtensorInitialMaxDifficulty;
    type InitialMinDifficulty = SubtensorInitialMinDifficulty;
    type InitialServingRateLimit = SubtensorInitialServingRateLimit;
    type InitialBurn = SubtensorInitialBurn;
    type InitialMaxBurn = SubtensorInitialMaxBurn;
    type InitialMinBurn = SubtensorInitialMinBurn;
    type InitialMinStake = SubtensorInitialMinStake;
    type InitialMinTransfer = SubtensorInitialMinTransfer;
    type MinBurnUpperBound = MinBurnUpperBound;
    type MaxBurnLowerBound = MaxBurnLowerBound;
    type MinTempo = SubtensorMinTempo;
    type MaxTempo = SubtensorMaxTempo;
    type MinActivityCutoffFactorMilli = SubtensorMinActivityCutoffFactorMilli;
    type MaxActivityCutoffFactorMilli = SubtensorMaxActivityCutoffFactorMilli;
    type InitialTxRateLimit = SubtensorInitialTxRateLimit;
    type InitialTxDelegateTakeRateLimit = SubtensorInitialTxDelegateTakeRateLimit;
    type InitialTxChildKeyTakeRateLimit = SubtensorInitialTxChildKeyTakeRateLimit;
    type InitialMaxChildKeyTake = SubtensorInitialMaxChildKeyTake;
    type InitialRAORecycledForRegistration = SubtensorInitialRAORecycledForRegistration;
    type InitialNetworkImmunityPeriod = SubtensorInitialNetworkImmunity;
    type InitialNetworkMinLockCost = SubtensorInitialMinLockCost;
    type InitialNetworkLockReductionInterval = SubtensorInitialNetworkLockReductionInterval;
    type InitialSubnetOwnerCut = SubtensorInitialSubnetOwnerCut;
    type InitialNetworkRateLimit = SubtensorInitialNetworkRateLimit;
    type KeySwapCost = SubtensorInitialKeySwapCost;
    type AlphaHigh = InitialAlphaHigh;
    type AlphaLow = InitialAlphaLow;
    type LiquidAlphaOn = InitialLiquidAlphaOn;
    type Yuma3On = InitialYuma3On;
    type InitialTaoWeight = SubtensorInitialTaoWeight;
    type Preimages = Preimage;
    type InitialColdkeySwapAnnouncementDelay = InitialColdkeySwapAnnouncementDelay;
    type InitialColdkeySwapReannouncementDelay = InitialColdkeySwapReannouncementDelay;
    type InitialDissolveNetworkScheduleDuration = InitialDissolveNetworkScheduleDuration;
    type InitialEmaPriceHalvingPeriod = InitialEmaPriceHalvingPeriod;
    type InitialStartCallDelay = InitialStartCallDelay;
    type SwapInterface = Swap;
    type KeySwapOnSubnetCost = SubtensorInitialKeySwapOnSubnetCost;
    type HotkeySwapOnSubnetInterval = HotkeySwapOnSubnetInterval;
    type ProxyInterface = Proxier;
    type LeaseDividendsDistributionInterval = LeaseDividendsDistributionInterval;
    type GetCommitments = GetCommitmentsStruct;
    type MaxImmuneUidsPercentage = MaxImmuneUidsPercentage;
    type CommitmentsInterface = CommitmentsI;
    type AlphaAssets = AlphaAssets;
    type Lending = RuntimeLending;
    type EvmKeyAssociateRateLimit = EvmKeyAssociateRateLimit;
    type AuthorshipProvider = BlockAuthorFromAura<Aura>;
    type SubtensorPalletId = SubtensorPalletId;
    type BurnAccountId = BurnAccountId;
    type InitialMaxEpochsPerBlock = SubtensorMaxEpochsPerBlock;
    type WeightInfo = pallet_subtensor::weights::SubstrateWeight<Runtime>;
    type LegacyAlphaCompatibility = ConstBool<false>;
}

parameter_types! {
    pub const SwapProtocolId: PalletId = PalletId(*b"ten/swap");
    pub const SwapMaxFeeRate: u16 = 10000; // 15.26%
    pub const SwapMinimumLiquidity: u64 = 1_000;
    pub const SwapMinimumReserve: NonZeroU64 = unsafe { NonZeroU64::new_unchecked(1_000_000) };
}

impl pallet_subtensor_swap::Config for Runtime {
    type SubnetInfo = SubtensorModule;
    type BalanceOps = SubtensorModule;
    type ProtocolId = SwapProtocolId;
    type TaoReserve = pallet_subtensor::TaoBalanceReserve<Self>;
    type AlphaReserve = pallet_subtensor::AlphaBalanceReserve<Self>;
    type MaxFeeRate = SwapMaxFeeRate;
    type MinimumLiquidity = SwapMinimumLiquidity;
    type MinimumReserve = SwapMinimumReserve;
    type WeightInfo = pallet_subtensor_swap::weights::SubstrateWeight<Runtime>;
    #[cfg(feature = "runtime-benchmarks")]
    type BenchmarkHelper = SwapBenchmarkHelper;
}

#[cfg(feature = "runtime-benchmarks")]
pub struct SwapBenchmarkHelper;

#[cfg(feature = "runtime-benchmarks")]
impl pallet_subtensor_swap::BenchmarkHelper<AccountId> for SwapBenchmarkHelper {
    fn setup_subnet(netuid: subtensor_runtime_common::NetUid) {
        pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
    }
    fn register_hotkey(hotkey: &AccountId, coldkey: &AccountId) {
        pallet_subtensor::Owner::<Runtime>::insert(hotkey, coldkey);
    }
}

use crate::sudo_wrapper::SudoTransactionExtension;
use crate::transaction_payment_wrapper::ChargeTransactionPaymentWrapper;
use sp_runtime::BoundedVec;

pub struct AuraPalletIntrf;
impl pallet_pq_keys::Config for Runtime {
    type BindGuard = hashed_auth::PqBindingGuard;
    type RotatingAccountBinder = hashed_auth::PqBindingGuard;
    type MigrationAccountState = hashed_auth::PqMigrationAccountState;
    type EvmAddressMapping = evm_origin::HashedAddressMapping;
    fn h160_binding_account(address: sp_core::H160) -> Option<AccountId> {
        if evm_origin::hashed_owner(&address).is_some() {
            return None;
        }
        Some(<evm_origin::HashedAddressMapping as pallet_evm::AddressMapping<
            AccountId,
        >>::into_account_id(address))
    }
    type MigrationProofVerifier = pallet_pq_keys::Risc0Verifier;
    type FreezeOrigin = EnsureRoot<AccountId>;
    type MaxPqPublicKeyLen = ConstU32<1952>;
    type MaxMigrationProofLen = ConstU32<262144>;
    type MaxMigrationsPerBlock = ConstU32<4>;
    type MigrationLongevity = ConstU64<16>;
    type MigrationPriority = ConstU64<1000>;
    type FrozenEcAllowedCalls = proxy_filters::FrozenEcAllowedCalls;
    type WeightInfo = pallet_pq_keys::weights::SubstrateWeight<Runtime>;
}

impl pallet_admin_utils::AuraInterface<AuraId, ConstU32<32>> for AuraPalletIntrf {
    fn change_authorities(new: BoundedVec<AuraId, ConstU32<32>>) {
        if let Some(slot) = Aura::current_slot_from_digests()
            && rotation_block_author(slot).is_none()
        {
            AuraRotationBlockAuthor::set(&Some((
                System::block_number(),
                slot,
                roster_author_account(slot),
            )));
        }
        Aura::change_authorities(new);
        MevShield::on_authorities_changed();
    }

    fn schedule_authorities_change(
        activate_at: pallet_admin_utils::Slot,
        new: BoundedVec<AuraId, ConstU32<32>>,
    ) -> bool {
        let scheduled = Aura::schedule_authorities_change(activate_at, new);
        if scheduled {
            MevShield::on_authorities_changed();
        }
        scheduled
    }

    fn cancel_scheduled_authorities_change() {
        Aura::cancel_scheduled_authorities_change();
        MevShield::on_authorities_changed();
    }

    fn pending_authorities() -> Option<(pallet_admin_utils::Slot, BoundedVec<AuraId, ConstU32<32>>)>
    {
        Aura::pending_authorities()
    }

    fn authorities() -> BoundedVec<AuraId, ConstU32<32>> {
        pallet_aura::Authorities::<Runtime>::get()
    }

    fn current_slot() -> pallet_admin_utils::Slot {
        pallet_aura::CurrentSlot::<Runtime>::get()
    }
}

pub struct GrandpaInterfaceImpl;
impl pallet_admin_utils::GrandpaInterface<Runtime> for GrandpaInterfaceImpl {
    fn authorities() -> sp_consensus_grandpa::AuthorityList {
        Grandpa::grandpa_authorities()
    }

    fn current_set_id() -> u64 {
        Grandpa::current_set_id()
    }

    fn has_pending_change() -> bool {
        pallet_grandpa::PendingChange::<Runtime>::exists()
    }

    fn schedule_change(
        next_authorities: Vec<(pallet_grandpa::AuthorityId, u64)>,
        in_blocks: BlockNumber,
        forced: Option<BlockNumber>,
    ) -> sp_runtime::DispatchResult {
        Grandpa::current_set_id()
            .checked_add(1)
            .ok_or(sp_runtime::ArithmeticError::Overflow)?;
        Grandpa::schedule_change(next_authorities, in_blocks, forced)
    }
}

impl pallet_admin_utils::RegistrationDepositInterface for WalletRegistrationDeposit {
    fn set(value: TaoBalance) {
        pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::put(value);
    }
}

impl pallet_admin_utils::Config for Runtime {
    type AuthorityId = AuraId;
    type MaxAuthorities = ConstU32<32>;
    type Aura = AuraPalletIntrf;
    type Grandpa = GrandpaInterfaceImpl;
    type Balance = Balance;
    type WeightInfo = pallet_admin_utils::weights::SubstrateWeight<Runtime>;
    type RegistrationDeposit = WalletRegistrationDeposit;
}

/// Define the ChainId
/// EVM Chain ID will be set by sudo transaction for each chain
///     Mainnet Finney: 0x03C4 - Unicode for lowercase tau
///     TestNet Finney: 0x03B1 - Unicode for lowercase alpha
impl pallet_evm_chain_id::Config for Runtime {}

pub struct ConfigurableChainId;

impl Get<u64> for ConfigurableChainId {
    fn get() -> u64 {
        pallet_evm_chain_id::ChainId::<Runtime>::get()
    }
}

pub struct FindAuthorTruncated<F>(PhantomData<F>);
impl<F: FindAuthor<u32>> FindAuthor<H160> for FindAuthorTruncated<F> {
    fn find_author<'a, I>(digests: I) -> Option<H160>
    where
        I: 'a + IntoIterator<Item = (ConsensusEngineId, &'a [u8])>,
    {
        let digests: Vec<(ConsensusEngineId, &'a [u8])> = digests.into_iter().collect();
        let slot = digests
            .iter()
            .find_map(|(id, data)| {
                (*id == sp_consensus_aura::AURA_ENGINE_ID)
                    .then(|| sp_consensus_aura::Slot::decode(&mut &data[..]).ok())
                    .flatten()
            })
            .or_else(Aura::current_slot_from_digests);
        let account = match slot {
            Some(slot) => block_author_account(slot),
            None => fallback_author_account::<F>(digests),
        }?;
        AsRef::<[u8]>::as_ref(&account)
            .get(4..24)
            .map(H160::from_slice)
    }
}

const BLOCK_GAS_LIMIT: u64 = 75_000_000;
const MAX_RPC_EVM_GAS_LIMIT: u64 = BLOCK_GAS_LIMIT.saturating_mul(10);
pub const NORMAL_DISPATCH_BASE_PRIORITY: TransactionPriority = 1;
pub const OPERATIONAL_DISPATCH_PRIORITY: TransactionPriority = 10_000_000_000;
// const EVM_TRANSACTION_BASE_PRIORITY: TransactionPriority = NORMAL_DISPATCH_BASE_PRIORITY;

/// `WeightPerGas` is an approximate ratio of the amount of Weight per Gas.
///
fn weight_per_gas() -> Weight {
    (NORMAL_DISPATCH_RATIO * MAXIMUM_BLOCK_WEIGHT)
        .checked_div(BLOCK_GAS_LIMIT)
        .unwrap_or_default()
}

parameter_types! {
    pub BlockGasLimit: U256 = U256::from(BLOCK_GAS_LIMIT);
    pub const GasLimitPovSizeRatio: u64 = 0;
    pub PrecompilesValue: Precompiles<Runtime> = Precompiles::<Runtime>::new();
    pub WeightPerGas: Weight = weight_per_gas();
}

/// The difference between EVM decimals and Substrate decimals.
/// Substrate balances has 9 decimals, while EVM has 18, so the
/// difference factor is 9 decimals, or 10^9
const EVM_TO_SUBSTRATE_DECIMALS: u64 = 1_000_000_000_u64;

pub struct SubtensorEvmBalanceConverter;

impl BalanceConverter for SubtensorEvmBalanceConverter {
    /// Convert from Substrate balance (TaoBalance) to EVM balance (U256)
    fn into_evm_balance(value: SubstrateBalance) -> Option<EvmBalance> {
        let value = value.into_u256();
        if let Some(evm_value) = value.checked_mul(U256::from(EVM_TO_SUBSTRATE_DECIMALS)) {
            // Ensure the result fits within the maximum U256 value
            if evm_value <= U256::MAX {
                Some(EvmBalance::new(evm_value))
            } else {
                // Log value too large
                log::debug!(
                    "SubtensorEvmBalanceConverter::into_evm_balance( {value:?} ) larger than U256::MAX"
                );
                None
            }
        } else {
            // Log overflow
            log::debug!("SubtensorEvmBalanceConverter::into_evm_balance( {value:?} ) overflow");
            None
        }
    }

    /// Convert from EVM balance (U256) to Substrate balance (TaoBalance)
    fn into_substrate_balance(value: EvmBalance) -> Option<SubstrateBalance> {
        let value = value.into_u256();
        if let Some(substrate_value) = value.checked_div(U256::from(EVM_TO_SUBSTRATE_DECIMALS)) {
            // Ensure the result fits within the TAO balance type (u64)
            if substrate_value <= U256::from(u64::MAX) {
                Some(SubstrateBalance::new(substrate_value))
            } else {
                // Log value too large
                log::debug!(
                    "SubtensorEvmBalanceConverter::into_substrate_balance( {value:?} ) larger than u64::MAX"
                );
                None
            }
        } else {
            // Log overflow
            log::debug!(
                "SubtensorEvmBalanceConverter::into_substrate_balance( {value:?} ) overflow"
            );
            None
        }
    }
}

impl subtensor_precompiles::EcFreezePolicy for Runtime {
    fn value_movement_frozen() -> bool {
        evm_origin::classical_value_movement_frozen()
    }
}

impl pallet_evm::Config for Runtime {
    type FeeCalculator = BaseFee;
    type GasWeightMapping = pallet_evm::FixedGasWeightMapping<Self>;
    type WeightPerGas = WeightPerGas;
    type BlockHashMapping = pallet_ethereum::EthereumBlockHashMapping<Self>;
    type CallOrigin = evm_origin::EnsureAddressTruncatedNonZero;
    type WithdrawOrigin = evm_origin::EnsureWithdrawAddressTruncatedNonZero;
    type AddressMapping = evm_origin::HashedAddressMapping;
    type Currency = Balances;
    type PrecompilesType = Precompiles<Runtime>;
    type PrecompilesValue = PrecompilesValue;
    type ChainId = ConfigurableChainId;
    type BlockGasLimit = BlockGasLimit;
    type Runner = hashed_evm_runner::HashedEvmRunner;
    type OnChargeTransaction = SubtensorEvmFeeHandler<Balances, TransactionFeeHandler<Runtime>>;
    type OnCreate = ();
    type FindAuthor = FindAuthorTruncated<Aura>;
    type GasLimitPovSizeRatio = GasLimitPovSizeRatio;
    type Timestamp = Timestamp;
    type WeightInfo = evm_origin::EvmWeights;
    type BalanceConverter = SubtensorEvmBalanceConverter;
    type AccountProvider = pallet_evm::NoncePreservingAccountProvider<Self>;
    type GasLimitStorageGrowthRatio = ();
    type CreateOriginFilter = ();
    type CreateInnerOriginFilter = ();
}

parameter_types! {
    pub const PostBlockAndTxnHashes: PostLogContent = PostLogContent::BlockAndTxnHashes;
}

// Required for the IntermediateStateRoot
impl sp_core::Get<sp_version::RuntimeVersion> for Runtime {
    fn get() -> sp_version::RuntimeVersion {
        VERSION
    }
}

impl pallet_ethereum::Config for Runtime {
    type StateRoot = pallet_ethereum::IntermediateStateRoot<Self>;
    type PostLogContent = PostBlockAndTxnHashes;
    type ExtraDataLength = ConstU32<30>;
}

parameter_types! {
    pub BoundDivision: U256 = U256::from(1024);
}

parameter_types! {
    // 10 gwei = 10 rao per gas. Spec 467 halved this from 20 gwei. With the 50% ideal
    // threshold below, quiet blocks settle at half of this value (5 gwei).
    pub DefaultBaseFeePerGas: U256 = U256::from(10_000_000_000_u128);
    pub DefaultElasticity: Permill = Permill::from_parts(125_000);
}
pub struct BaseFeeThreshold;
impl pallet_base_fee::BaseFeeThreshold for BaseFeeThreshold {
    fn lower() -> Permill {
        Permill::zero()
    }
    fn ideal() -> Permill {
        Permill::from_parts(500_000)
    }
    fn upper() -> Permill {
        Permill::from_parts(1_000_000)
    }
}
impl pallet_base_fee::Config for Runtime {
    type Threshold = BaseFeeThreshold;
    type DefaultBaseFeePerGas = DefaultBaseFeePerGas;
    type DefaultElasticity = DefaultElasticity;
}

#[derive(Clone)]
pub struct TransactionConverter<B>(PhantomData<B>);

impl<B> Default for TransactionConverter<B> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

#[allow(clippy::expect_used)]
impl<B: BlockT> fp_rpc::ConvertTransaction<<B as BlockT>::Extrinsic> for TransactionConverter<B> {
    fn convert_transaction(
        &self,
        transaction: pallet_ethereum::Transaction,
    ) -> <B as BlockT>::Extrinsic {
        let extrinsic = UncheckedExtrinsic::new_bare(
            pallet_ethereum::Call::<Runtime>::transact { transaction }.into(),
        );
        let encoded = extrinsic.encode();
        <B as BlockT>::Extrinsic::decode(&mut &encoded[..])
            .expect("Encoded extrinsic is always valid")
    }
}

impl fp_self_contained::SelfContainedCall for RuntimeCall {
    type SignedInfo = H160;

    fn is_self_contained(&self) -> bool {
        match self {
            RuntimeCall::Ethereum(call) => call.is_self_contained(),
            _ => false,
        }
    }

    fn check_self_contained(&self) -> Option<Result<Self::SignedInfo, TransactionValidityError>> {
        match self {
            RuntimeCall::Ethereum(call) => call.check_self_contained().map(|result| {
                result.and_then(|info| {
                    evm_origin::ensure_legacy_ethereum_allowed(&info)?;
                    evm_origin::ensure_frozen_call_value_allowed(call)?;
                    Ok(info)
                })
            }),
            _ => None,
        }
    }

    fn validate_self_contained(
        &self,
        info: &Self::SignedInfo,
        dispatch_info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> Option<TransactionValidity> {
        match self {
            RuntimeCall::Ethereum(call) => {
                if let Err(error) = evm_origin::ensure_legacy_ethereum_allowed(info) {
                    Some(Err(error))
                } else if let Err(error) = evm_origin::ensure_frozen_call_value_allowed(call) {
                    Some(Err(error))
                } else {
                    call.validate_self_contained(info, dispatch_info, len)
                }
            }
            _ => None,
        }
    }

    fn pre_dispatch_self_contained(
        &self,
        info: &Self::SignedInfo,
        dispatch_info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> Option<Result<(), TransactionValidityError>> {
        match self {
            RuntimeCall::Ethereum(call) => {
                if let Err(error) = evm_origin::ensure_legacy_ethereum_allowed(info) {
                    Some(Err(error))
                } else if let Err(error) = evm_origin::ensure_frozen_call_value_allowed(call) {
                    Some(Err(error))
                } else {
                    call.pre_dispatch_self_contained(info, dispatch_info, len)
                }
            }
            _ => None,
        }
    }

    fn apply_self_contained(
        self,
        info: Self::SignedInfo,
    ) -> Option<sp_runtime::DispatchResultWithInfo<PostDispatchInfoOf<Self>>> {
        match self {
            RuntimeCall::Ethereum(pallet_ethereum::Call::transact { transaction }) => {
                if evm_origin::ensure_legacy_ethereum_allowed(&info).is_err() {
                    return Some(Err(DispatchErrorWithPostInfo {
                        post_info: PostDispatchInfo::default(),
                        error: sp_runtime::DispatchError::BadOrigin,
                    }));
                }
                Some(
                    RuntimeCall::Ethereum(pallet_ethereum::Call::transact { transaction })
                        .dispatch(RuntimeOrigin::from(
                            pallet_ethereum::RawOrigin::EthereumTransaction(info),
                        )),
                )
            }
            _ => None,
        }
    }
}

// Crowdloan
parameter_types! {
    pub const CrowdloanPalletId: PalletId = PalletId(*b"bt/cloan");
    pub const MinimumDeposit: Balance = TaoBalance::new(10_000_000_000); // 10 TAO
    pub const AbsoluteMinimumContribution: Balance = TaoBalance::new(100_000_000); // 0.1 TAO
    // 7 days minimum (7 * 24 * 60 * 60 / 12)
    pub const MinimumBlockDuration: BlockNumber = prod_or_fast!(50400, 50);
    // 60 days maximum (60 * 24 * 60 * 60 / 12)
    pub const MaximumBlockDuration: BlockNumber = prod_or_fast!(432000, 20000);
    pub const RefundContributorsLimit: u32 = 50;
    pub const MaxContributors: u32 = 500;
}

pub struct CrowdloanFinalizationCalls;

impl Contains<RuntimeCall> for CrowdloanFinalizationCalls {
    fn contains(call: &RuntimeCall) -> bool {
        use pallet_subtensor::Call as SubtensorCall;
        use pallet_utility::Call as UtilityCall;

        // Creation charges the stored call's dispatch weight. Only walk wrappers
        // that include the child's weight or meter their entire encoded call.
        // Execution enforces the policy even through opaque or unchecked wrappers.
        match call {
            RuntimeCall::SubtensorModule(
                SubtensorCall::register { .. }
                | SubtensorCall::burned_register { .. }
                | SubtensorCall::register_limit { .. },
            ) => false,
            RuntimeCall::Utility(
                UtilityCall::batch { calls }
                | UtilityCall::batch_all { calls }
                | UtilityCall::force_batch { calls },
            ) => calls.iter().all(Self::contains),
            RuntimeCall::Utility(UtilityCall::if_else { main, fallback }) => {
                Self::contains(main) && Self::contains(fallback)
            }
            RuntimeCall::Utility(
                UtilityCall::as_derivative { call, .. }
                | UtilityCall::as_safe_derivative { call, .. }
                | UtilityCall::as_protected_derivative { call, .. }
                | UtilityCall::dispatch_as { call, .. }
                | UtilityCall::dispatch_as_fallible { call, .. },
            )
            | RuntimeCall::Proxy(
                pallet_proxy::Call::proxy { call, .. }
                | pallet_proxy::Call::proxy_announced { call, .. },
            )
            | RuntimeCall::Multisig(
                pallet_multisig::Call::as_multi { call, .. }
                | pallet_multisig::Call::as_multi_safe { call, .. }
                | pallet_multisig::Call::as_multi_threshold_1 { call, .. }
                | pallet_multisig::Call::as_multi_threshold_1_safe { call, .. },
            )
            | RuntimeCall::Sudo(
                pallet_sudo::Call::sudo { call, .. } | pallet_sudo::Call::sudo_as { call, .. },
            ) => Self::contains(call),
            _ => true,
        }
    }
}

impl pallet_crowdloan::Config for Runtime {
    type FinalizationCallFilter = CrowdloanFinalizationCalls;
    type PalletId = CrowdloanPalletId;
    type RuntimeCall = RuntimeCall;
    type Currency = Balances;
    type WeightInfo = pallet_crowdloan::weights::SubstrateWeight<Runtime>;
    type Preimages = Preimage;
    type MinimumDeposit = MinimumDeposit;
    type AbsoluteMinimumContribution = AbsoluteMinimumContribution;
    type MinimumBlockDuration = MinimumBlockDuration;
    fn is_finalization_call_allowed(call: &RuntimeCall) -> bool {
        proxy_filters::crowdloan_finalization_call_allowed(call)
    }
    type MaximumBlockDuration = MaximumBlockDuration;
    type RefundContributorsLimit = RefundContributorsLimit;
    type MaxContributors = MaxContributors;
}

// Lending
parameter_types! {
    /// Seed of every lending custody account.
    pub const LendingPalletId: PalletId = PalletId(*b"bt/lends");
    /// The most positions one coldkey holds, shorts and longs together, at most one of each
    /// side per subnet. Coldkey swaps separately limit their atomic re-key to the measured range.
    pub const LendingMaxPositionsPerHolder: u32 = 256;
}

impl pallet_lending::Config for Runtime {
    type WeightInfo = pallet_lending::weights::SubstrateWeight<Runtime>;
    type PalletId = LendingPalletId;
    type MaxPositionsPerHolder = LendingMaxPositionsPerHolder;
    #[cfg(feature = "runtime-benchmarks")]
    type BenchmarkHelper = LendingBenchmarkHelper;
}

/// Makes a block author known to the lending benchmarks, so they measure the fee transfer of
/// every swap leg.
#[cfg(feature = "runtime-benchmarks")]
pub struct LendingBenchmarkHelper;

#[cfg(feature = "runtime-benchmarks")]
impl pallet_lending::BenchmarkHelper for LendingBenchmarkHelper {
    /// Seeds one Aura authority and the pre-runtime digest naming it, then funds that author.
    fn setup_block_author() {
        let authorities_key: Vec<u8> = [
            sp_io::hashing::twox_128(b"Aura"),
            sp_io::hashing::twox_128(b"Authorities"),
        ]
        .concat();
        frame_support::storage::unhashed::put(&authorities_key, &vec![[7u8; 32]]);
        let digest = sp_runtime::Digest {
            logs: vec![sp_runtime::DigestItem::PreRuntime(*b"aura", 0u64.encode())],
        };
        // `initialize` records the parent's hash, so the block is at least 1.
        let block = System::block_number().max(1);
        System::initialize(&block, &Default::default(), &digest);
        if let Some(author) = <BlockAuthorFromAura<Aura> as AuthorshipInfo<AccountId>>::author() {
            let credit = SubtensorModule::mint_tao(TaoBalance::new(1_000_000_000));
            let _ = SubtensorModule::spend_tao(&author, credit, TaoBalance::new(1_000_000_000));
        }
    }
}

// Limit Orders
parameter_types! {
    pub const LimitOrdersPalletId: PalletId = PalletId(*b"bt/limit");
    pub const LimitOrdersMaxOrdersPerBatch: u32 = 100;
    /// Provider records stay drawable for 180 days.
    pub const LimitOrdersLinkedOutputTtl: u64 = 180 * 24 * 60 * 60 * 1000;
}

pub struct LimitOrdersPalletHotkey;
impl Get<AccountId> for LimitOrdersPalletHotkey {
    fn get() -> AccountId {
        PalletId(*b"bt/lmhky").into_account_truncating()
    }
}

#[cfg(feature = "runtime-benchmarks")]
pub struct LimitOrdersUnixTime;

#[cfg(feature = "runtime-benchmarks")]
impl frame_support::traits::UnixTime for LimitOrdersUnixTime {
    fn now() -> core::time::Duration {
        core::time::Duration::from_millis(pallet_timestamp::Pallet::<Runtime>::get())
    }
}

pub struct LimitOrderSignerFilter;
pub struct AuthenticatedLimitOrderSignerFilter;
impl frame_support::traits::Contains<AccountId> for AuthenticatedLimitOrderSignerFilter {
    fn contains(signer: &AccountId) -> bool {
        (!pallet_pq_keys::EcFrozen::<Runtime>::get()
            || hashed_auth::account_active_during_freeze(signer))
            && !pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::contains_key(signer)
            && !pallet_subtensor::ColdkeySwapDisputes::<Runtime>::contains_key(signer)
    }
}

impl frame_support::traits::Contains<AccountId> for LimitOrderSignerFilter {
    fn contains(signer: &AccountId) -> bool {
        // The current order envelope only supports classical signatures. Never let
        // that separate authorization path bypass a registered Hashed's policy.
        !small_order::is_small_order_ed25519_encoding(signer.as_ref())
            && !HashedAccounts::is_protected(signer)
            && !HashedAccounts::is_stateless_pq_authority(signer)
            && PqKeys::is_ec_allowed(signer)
            && !pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::contains_key(signer)
            && !pallet_subtensor::ColdkeySwapDisputes::<Runtime>::contains_key(signer)
    }
}

impl pallet_limit_orders::OwnerAuthPolicy<AccountId> for LimitOrderSignerFilter {
    fn allows(owner: &AccountId) -> bool {
        <Self as frame_support::traits::Contains<AccountId>>::contains(owner)
    }
}

// PROTECTED_REGRESSION: bound order owners cannot use classical owner authorization; changes require explicit human approval.
#[test]
fn pq_bound_order_owners_require_pq_authorization() {
    use frame_support::traits::Contains;
    sp_io::TestExternalities::default().execute_with(|| {
        let signer = AccountId::new([72; 32]);
        assert!(LimitOrderSignerFilter::contains(&signer));
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &signer,
            pallet_pq_keys::KeyCommitment {
                alg: pallet_pq_keys::KeyAlg::P384Rolling,
                hash: Hash::repeat_byte(1),
            },
        );
        assert!(!LimitOrderSignerFilter::contains(&signer));
    });
}

#[test]
fn limit_order_signers_are_blocked_during_recovery_or_dispute() {
    use frame_support::traits::Contains;
    sp_io::TestExternalities::default().execute_with(|| {
        let signer = AccountId::new([71; 32]);
        assert!(LimitOrderSignerFilter::contains(&signer));
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(&signer, (0, Hash::zero()));
        assert!(!LimitOrderSignerFilter::contains(&signer));
        pallet_subtensor::ColdkeySwapDisputes::<Runtime>::insert(&signer, 0);
        assert!(!LimitOrderSignerFilter::contains(&signer));
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::remove(&signer);
        assert!(!LimitOrderSignerFilter::contains(&signer));
        pallet_subtensor::ColdkeySwapDisputes::<Runtime>::remove(&signer);
        assert!(LimitOrderSignerFilter::contains(&signer));
        frame_support::assert_ok!(SubtensorModule::reset_coldkey_swap_keep_locked(
            RuntimeOrigin::root(),
            signer.clone()
        ));
        assert!(!LimitOrderSignerFilter::contains(&signer));
        frame_support::assert_ok!(SubtensorModule::reset_coldkey_swap(
            RuntimeOrigin::root(),
            signer.clone()
        ));
        assert!(LimitOrderSignerFilter::contains(&signer));
    });
}

impl pallet_limit_orders::Config for Runtime {
    type SwapInterface = SubtensorModule;
    type OrderSignerFilter = LimitOrderSignerFilter;
    type AuthenticatedOrderSignerFilter = AuthenticatedLimitOrderSignerFilter;
    type OwnerAuthPolicy = LimitOrderSignerFilter;
    #[cfg(feature = "runtime-benchmarks")]
    type TimeProvider = LimitOrdersUnixTime;
    #[cfg(not(feature = "runtime-benchmarks"))]
    type TimeProvider = Timestamp;
    type MaxOrdersPerBatch = LimitOrdersMaxOrdersPerBatch;
    type PalletId = LimitOrdersPalletId;
    type PalletHotkey = LimitOrdersPalletHotkey;
    #[cfg(not(test))]
    type WeightInfo = pallet_limit_orders::weights::SubstrateWeight<Runtime>;
    #[cfg(test)]
    type WeightInfo = mldsa_test_weights::Orders;
    type ChainId = ConfigurableChainId;
    type LinkedOutputTtl = LimitOrdersLinkedOutputTtl;
}

parameter_types! {
    /// An account holds no tUSD or at least a cent.
    pub const TusdMinBalance: TusdBalance = TusdBalance::new(10_000_000);
    pub const LiquidityBookPalletId: PalletId = subtensor_runtime_common::rails::LIQUIDITY_BOOK_PALLET_ID;
    /// Two bins differ in price by 0.2%: 0.3% of base fee covers a step and a half.
    pub const LiquidityBookBinStep: u16 = 20;
    /// One swap moves the price at most 64 bins, some 13.6%.
    pub const LiquidityBookMaxBinsPerSwap: u32 = 64;
    /// 1,024 bins span a factor of some 7.7 around the price.
    pub const LiquidityBookMaxBins: u32 = 1_024;
    pub const LiquidityBookMaxBinsPerCall: u32 = 64;
    /// The pool's time-weighted price covers an hour.
    pub const LiquidityBookTwapPeriod: u32 = prod_or_fast!(300, 20);
    pub const RailsPalletId: PalletId = PalletId(*b"bt/rails");
    pub const RailsMaxOutbox: u32 = 1_024;
    /// Anyone can defer a message that has been at the head of a queue for an hour.
    /// The hub's domain in Hyperlane's messages: Bittensor's EVM chain id, as Hyperlane
    /// names the chain.
    pub const RailsHubDomain: u32 = 964;
    pub const RailsMaxAttestationsPerBlock: u32 = 256;
    pub const RailsReceiptsKept: u64 = 100_000;
    /// The windows of a chain's hourly rates refill over an hour.
    pub const RailsLimitPeriod: u32 = prod_or_fast!(300, 40);
    /// A day: a validator basket is rebalanced at most once in it, and what a harvest
    /// stakes enters the basket's index over it.
    pub const RailsBasketPeriod: u32 = prod_or_fast!(7_200, 60);
    /// A harvest at a validator of a basket's list brings at least 0.1 TAO. A claim of
    /// the staking pallet pays nothing for the parts of what the claimant earned that
    /// are too small to sell (`BasketClaimSliceDustTao`, 0.0001 TAO for each subnet
    /// position of the validator's fund). On mainnet's state of 2 December 2026, a
    /// claim of 0.02 TAO at one of the nine largest root validators left 6% to 22% of
    /// it in the validator's fund, and a claim of 0.1 TAO left 0.2% to 2.4%.
    pub const RailsMinHarvest: TaoBalance = TaoBalance::new(100_000_000);
    /// Each leg of a round trip through tUSD, a deposit of the stablecoin for tUSD on
    /// Bittensor and an exit of tUSD to the stablecoin, pays 10 basis points (0.1%) to the
    /// treasury of the rails, until root sets another fee for the chain.
    pub const RailsDefaultTusdFee: u16 = 10;
}

/// Root, or the guardian account that root named: may pause the rails and nothing else.
pub type RailsPauseOrigin =
    EitherOfDiverse<EnsureRoot<AccountId>, pallet_rails::EnsureGuardian<Runtime>>;

impl pallet_tusd::Config for Runtime {
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = RailsPauseOrigin;
    type MinBalance = TusdMinBalance;
    type WeightInfo = pallet_tusd::weights::SubstrateWeight<Runtime>;
}

/// The root-fed TAO/USD price that gamma mints at, while it is fresh.
pub struct RootTaoUsdOracle;
impl pallet_liquidity_book::TaoUsdOracle for RootTaoUsdOracle {
    fn tao_usd_price() -> Option<u64> {
        SubtensorModule::mint_tao_usd_price(SubtensorModule::get_current_block_as_u64()).ok()
    }
}

impl pallet_liquidity_book::Config for Runtime {
    type Currency = Balances;
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = RailsPauseOrigin;
    type PriceOracle = RootTaoUsdOracle;
    type PalletId = LiquidityBookPalletId;
    type BinStep = LiquidityBookBinStep;
    type MaxBinsPerSwap = LiquidityBookMaxBinsPerSwap;
    type MaxBins = LiquidityBookMaxBins;
    type MaxBinsPerCall = LiquidityBookMaxBinsPerCall;
    type TwapPeriod = LiquidityBookTwapPeriod;
    type WeightInfo = pallet_liquidity_book::weights::SubstrateWeight<Runtime>;
}

impl pallet_rails::Config for Runtime {
    type Staking = SubtensorModule;
    type Time = Timestamp;
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = RailsPauseOrigin;
    type PalletId = RailsPalletId;
    type MaxOutbox = RailsMaxOutbox;
    type HubDomain = RailsHubDomain;
    type MaxAttestationsPerBlock = RailsMaxAttestationsPerBlock;
    type ReceiptsKept = RailsReceiptsKept;
    type LimitPeriod = RailsLimitPeriod;
    type BasketPeriod = RailsBasketPeriod;
    type MinHarvest = RailsMinHarvest;
    type DefaultTusdFee = RailsDefaultTusdFee;
    type WeightInfo = pallet_rails::weights::SubstrateWeight<Runtime>;
}

fn contracts_schedule<T: pallet_contracts::Config>() -> pallet_contracts::Schedule<T> {
    pallet_contracts::Schedule {
        limits: pallet_contracts::Limits {
            runtime_memory: 1024 * 1024 * 1024,
            validator_runtime_memory: 1024 * 1024 * 1024 * 2,
            ..Default::default()
        },
        ..Default::default()
    }
}

const CONTRACT_STORAGE_KEY_PERCENT: u64 = 15;
const CONTRACT_STORAGE_BYTE_PERCENT: u64 = 6;

/// Contracts deposits charged at 15% of the existential deposit per key, 6% per byte.
pub const fn contract_deposit(items: u32, bytes: u32) -> Balance {
    let key_fee = EXISTENTIAL_DEPOSIT.saturating_mul(CONTRACT_STORAGE_KEY_PERCENT) / 100;
    let byte_fee = EXISTENTIAL_DEPOSIT.saturating_mul(CONTRACT_STORAGE_BYTE_PERCENT) / 100;

    TaoBalance::new(
        (items as u64)
            .saturating_mul(key_fee)
            .saturating_add((bytes as u64).saturating_mul(byte_fee)),
    )
}

parameter_types! {
    pub const ContractDepositPerItem: Balance = contract_deposit(1, 0);
    pub const ContractDepositPerByte: Balance = contract_deposit(0, 1);
    pub const ContractDefaultDepositLimit: Balance = contract_deposit(1024, 1024 * 1024);
    pub ContractsSchedule: pallet_contracts::Schedule<Runtime> = contracts_schedule::<Runtime>();
    pub const CodeHashLockupDepositPercent: Perbill = Perbill::from_percent(30);
    pub const ContractMaxDelegateDependencies: u32 = 32;
}

pub struct ContractCallFilter;

/// Whitelist dispatchables that are allowed to be called from contracts
impl Contains<RuntimeCall> for ContractCallFilter {
    fn contains(call: &RuntimeCall) -> bool {
        match call {
            RuntimeCall::Proxy(inner) => matches!(inner, pallet_proxy::Call::proxy { .. }),
            // Since the proxy origin-filter inheritance fix (release 453), calls
            // dispatched *inside* Proxy::proxy must also pass this filter. A
            // contract holding an explicit user proxy delegation could
            // previously execute transfer_stake on the user's behalf; allow
            // that inner call again. Security is unchanged: the transfer still
            // requires the user to have registered the contract as a proxy,
            // and the inherited-filter fix keeps every other call blocked.
            RuntimeCall::SubtensorModule(inner) => {
                matches!(inner, pallet_subtensor::Call::transfer_stake { .. })
            }
            _ => false,
        }
    }
}

impl pallet_contracts::Config for Runtime {
    type Time = Timestamp;
    type Randomness = RandomnessCollectiveFlip;
    type Currency = Balances;
    type RuntimeEvent = RuntimeEvent;
    type RuntimeCall = RuntimeCall;
    type CallFilter = ContractCallFilter;
    type DepositPerItem = ContractDepositPerItem;
    type DepositPerByte = ContractDepositPerByte;
    type DefaultDepositLimit = ContractDefaultDepositLimit;
    type CallStack = [pallet_contracts::Frame<Self>; 5];
    type WeightPrice = pallet_transaction_payment::Pallet<Self>;
    type WeightInfo = pallet_contracts::weights::SubstrateWeight<Self>;
    type ChainExtension = subtensor_chain_extensions::SubtensorChainExtension<Self>;
    type Schedule = ContractsSchedule;
    type AddressGenerator = pallet_contracts::DefaultAddressGenerator;
    type MaxCodeLen = ConstU32<{ 128 * 1024 }>;
    type MaxStorageKeyLen = ConstU32<128>;
    type UnsafeUnstableInterface = ConstBool<false>;
    type MaxDebugBufferLen = ConstU32<{ 2 * 1024 * 1024 }>;
    type RuntimeHoldReason = RuntimeHoldReason;
    #[cfg(not(feature = "runtime-benchmarks"))]
    type Migrations = ();
    #[cfg(feature = "runtime-benchmarks")]
    type Migrations = pallet_contracts::migration::codegen::BenchMigrations;
    type MaxDelegateDependencies = ContractMaxDelegateDependencies;
    type CodeHashLockupDepositPercent = CodeHashLockupDepositPercent;
    type Debug = ();
    type Environment = ();
    type Xcm = ();
    type MaxTransientStorageSize = ConstU32<{ 1024 * 1024 }>;
    type UploadOrigin = EnsureSigned<AccountId>;
    type InstantiateOrigin = EnsureSigned<AccountId>;
    type ApiVersion = ();
}

// Create the runtime by composing the FRAME pallets that were previously configured.
construct_runtime!(
    pub struct Runtime
    {
        System: frame_system = 0,
        RandomnessCollectiveFlip: pallet_insecure_randomness_collective_flip = 1,
        Timestamp: pallet_timestamp = 2,
        Aura: pallet_aura = 3,
        Grandpa: pallet_grandpa = 4,
        Balances: pallet_balances = 5,
        TransactionPayment: pallet_transaction_payment = 6,
        SubtensorModule: pallet_subtensor = 7,
        // pallet_collective::<Instance1> (triumvirate) was 8
        // pallet_membership::<Instance1> (triumvirate members) was 9
        // pallet_membership::<Instance2> (senate members) was 10
        Utility: pallet_utility = 11,
        Sudo: pallet_sudo = 12,
        Multisig: pallet_multisig = 13,
        Preimage: pallet_preimage = 14,
        Scheduler: pallet_scheduler = 15,
        Proxy: pallet_proxy = 16,
        // pallet_registry was 17
        Commitments: pallet_commitments = 18,
        AdminUtils: pallet_admin_utils = 19,
        SafeMode: pallet_safe_mode = 20,

        // Frontier
        Ethereum: pallet_ethereum = 21,
        EVM: pallet_evm = 22,
        EVMChainId: pallet_evm_chain_id = 23,
        // pallet_dynamic_fee was 24
        BaseFee: pallet_base_fee = 25,

        Drand: pallet_drand = 26,
        Crowdloan: pallet_crowdloan = 27,
        Swap: pallet_subtensor_swap = 28,
        Contracts: pallet_contracts = 29,
        MevShield: pallet_shield = 30,
        AlphaAssets: pallet_alpha_assets = 31,
        LimitOrders: pallet_limit_orders = 32,
        HashedAccounts: pallet_hashed_accounts = 33,
        PqKeys: pallet_pq_keys = 34,
        Lending: pallet_lending = 35,
        TransactionFeeParameters: subtensor_transaction_fee::transaction_fee_parameters = 36,
        Tusd: pallet_tusd = 37,
        LiquidityBook: pallet_liquidity_book = 38,
        Rails: pallet_rails = 39,
    }
);

// The address format for describing accounts.
pub type Address = sp_runtime::MultiAddress<AccountId, ()>;
// Block header type as expected by this runtime.
pub type Header = generic::Header<BlockNumber, BlakeTwo256>;
// Block type as expected by this runtime.
pub type Block = generic::Block<Header, UncheckedExtrinsic>;
// The extensions to the basic transaction logic.
pub type SystemTxExtension = (
    check_nonzero_sender::CheckNonZeroSender<Runtime>,
    frame_system::CheckSpecVersion<Runtime>,
    frame_system::CheckTxVersion<Runtime>,
    frame_system::CheckGenesis<Runtime>,
    check_mortality::CheckMortality<Runtime>,
    check_nonce::CheckNonce<Runtime>,
    frame_system::CheckWeight<Runtime>,
);
pub type CustomTxExtension<const AUTHORIZED: bool = false> = (
    ChargeTransactionPaymentWrapper<Runtime, AUTHORIZED>,
    SudoTransactionExtension<Runtime>,
    pallet_shield::CheckShieldedTxValidity<Runtime>,
    pallet_subtensor::SubtensorTransactionExtension<Runtime>,
    pallet_drand::drand_priority::DrandPriority<Runtime>,
    pallet_pq_keys::CheckPqBinding<Runtime>,
);
pub type TxExtension<const AUTHORIZED: bool = false> = (
    SystemTxExtension,
    CustomTxExtension<AUTHORIZED>,
    frame_metadata_hash_extension::CheckMetadataHash<Runtime>,
);

type Migrations = (
    authority_codec_migration::MigrateAuthorityCodec,
    // Schedule bounded conversion; transitional staking getters read both formats.
    pallet_subtensor::migrations::migrate_alpha_v2::Migration<Runtime>,
    // Rebuild historically missing associations in bounded idle batches, after
    // alpha conversion and the destructive storage/index cleanups finish.
    pallet_subtensor::migrations::migrate_restore_staking_hotkeys::Migration<Runtime>,
    // Leave this migration in the runtime, so every runtime upgrade tiny rounding errors (fractions of fractions
    // of a cent) are cleaned up. These tiny rounding errors occur due to floating point coversion.
    pallet_subtensor::migrations::migrate_init_total_issuance::initialise_total_issuance::Migration<
        Runtime,
    >,
    // Seed frozen per-fund display baselines (index splice) from the SDK table for funds
    // that predate on-chain stamping. Lives here rather than in the pallet hook so
    // try-runtime validates its pre/post-upgrade invariants against real network state.
    pallet_subtensor::migrations::migrate_stamp_beta_baselines::stamp_beta_baselines::Migration<
        Runtime,
    >,
    // Mint the historical root dividend shortfall into the root subnet account and raise
    // SubnetTAO[0] / TotalStake to match root holdings, so every root staker can exit.
    // One-shot, guarded by HasMigrationRun; try-runtime checks the reconciliation invariants.
    pallet_subtensor::migrations::migrate_fix_root_pot_shortfall::fix_root_pot_shortfall::Migration<
        Runtime,
    >,
    // Set TotalStake to the sum of SubnetTAO over live subnets (issue #3156). One-shot,
    // guarded by HasMigrationRun; try-runtime checks the sum and that issuance is untouched.
    pallet_subtensor::migrations::migrate_resync_total_stake::resync_total_stake::Migration<
        Runtime,
    >,
    // Rewrite the denominator of the share pools identified by the production scan to the
    // sum of their live shares, so every member is quoted exactly its fraction. One-shot,
    // guarded by HasMigrationRun; try-runtime checks each target pool before and after.
    pallet_subtensor::migrations::migrate_reconcile_share_pools::reconcile_share_pools::Migration<
        Runtime,
    >,
    // Retry of the 464 share-pool reconcile: same targets, but does not stamp
    // `HasMigrationRun` when a target is oversized or undecodable, so a later
    // spec can try again. No-op when the pool is already consistent.
    pallet_subtensor::migrations::migrate_reconcile_share_pools::reconcile_share_pools_v2::Migration<
        Runtime,
    >,
    // Remove the root weight vector design: clear Weights[ROOT], kill the
    // set_root_weights gate, and carry the 1/16 concentration cap over to
    // BasketConcentrationCap (now a swap_basket guardrail only). Funds have no target
    // composition: dividends accumulate in place and deposits mirror the holdings; only
    // swap_basket changes composition. Lives here so try-runtime checks the cleanup and
    // the cap carry-over against real network state.
    pallet_subtensor::migrations::migrate_remove_root_weights::remove_root_weights::Migration<
        Runtime,
    >,
    // Spec 468: turn validator-directed basket trading on (`BasketTradingEnabled = true`),
    // one-shot and stamped in HasMigrationRun so `sudo_set_basket_trading_enabled(false)`
    // stays a durable emergency off. Already-on chains (devnet, testnet) only get the stamp.
    pallet_subtensor::migrations::migrate_enable_basket_trading::enable_basket_trading::Migration<
        Runtime,
    >,
    // Spec 468: TotalStake drifted 26.516982241 TAO below the sum of live SubnetTAO when
    // subnet 108 dissolved on finney (block 9111229; the conversion of fund holdings
    // subtracted it twice, fixed in `convert_basket_holding_to_root`). Second one-shot
    // resync under its own HasMigrationRun marker; try-runtime checks the sum and that
    // issuance is untouched.
    pallet_subtensor::migrations::migrate_resync_total_stake::resync_total_stake_v2::Migration<
        Runtime,
    >,
    // Spec 480 (etao): seed every subnet's emission weight vector
    // `[burn, recycle, owner, validator, miner]` and its accrued owner cut from the legacy
    // `SubnetOwnerCut` / `OwnerCutEnabled` state so the first post-upgrade block pays
    // what the last pre-upgrade block did. One-shot, stamped in HasMigrationRun;
    // try-runtime checks every seeded vector.
    pallet_subtensor::migrations::migrate_seed_subnet_emission_weights::seed_subnet_emission_weights::Migration<
        Runtime,
    >,
    // Spec 481: root is paid its live baseline share off the top of the validator slot
    // every block, so spec 480's per-subnet frozen `SubnetTaoWeight` has no reader. Clear
    // any entries written while 480 ran (testnet). One-shot, stamped in HasMigrationRun;
    // try-runtime checks the map is empty and reports subnets off the default split.
    pallet_subtensor::migrations::migrate_remove_subnet_tao_weight::remove_subnet_tao_weight::Migration<
        Runtime,
    >,
    // Spec 484: backfill the reporting-only lifecycle map from the active subnet set and
    // dissolution queue before the first post-upgrade idle block can advance cleanup.
    // try-runtime compares the complete result with a pre-upgrade snapshot and checks the
    // one-shot marker.
    pallet_subtensor::migrations::migrate_subnet_state::subnet_state::Migration<Runtime>,
    // Inflation-matched basket sell cap: seed SubnetBasketLiveAlpha from current escrow
    // holdings; R / banked allowance / cumulative start at 0 and grow only from forward
    // inflation while funds hold live alpha. One-shot, stamped in HasMigrationRun.
    pallet_subtensor::migrations::migrate_seed_basket_sell_cap::seed_basket_sell_cap::Migration<
        Runtime,
    >,
    // v2: rebuild SubnetBasketLiveAlpha from escrow + pending and seed per-fund
    // BasketLiveAlpha watermarks. Separate stamp so chains that already ran v1 do not
    // re-run the escrow-only seed; try-runtime checks totals include pending.
    pallet_subtensor::migrations::migrate_seed_basket_sell_cap_v2::seed_basket_sell_cap_v2::Migration<
        Runtime,
    >,
    // v3: resync per-fund and per-subnet basket live alpha to escrow + pending after
    // unnoted dividend growth and over-subtracted debits drifted them.
    pallet_subtensor::migrations::migrate_resync_basket_sell_cap_v3::resync_basket_sell_cap_v3::Migration<
        Runtime,
    >,
    // One-shot reconciliation of SubnetAlphaOut against live alpha claims plus AlphaBurned.
    pallet_subtensor::migrations::migrate_reconcile_alpha_accounting::Migration<Runtime>,
);

// Unchecked extrinsic type as expected by this runtime.
pub use hashed_extrinsic::UncheckedExtrinsic;

/// Extrinsic type that has already been checked.
pub use hashed_extrinsic::CheckedExtrinsic;

// The payload being signed in transactions.
pub type SignedPayload = generic::SignedPayload<RuntimeCall, TxExtension>;

// Chain context for the executive.
pub type ChainContext = frame_system::ChainContext<Runtime>;
// Executive: handles dispatch to the various modules.
pub type Executive = frame_executive::Executive<
    Runtime,
    Block,
    ChainContext,
    Runtime,
    AllPalletsWithSystem,
    Migrations,
>;

#[cfg(feature = "runtime-benchmarks")]
#[macro_use]
extern crate frame_benchmarking;

#[cfg(feature = "runtime-benchmarks")]
mod benches {
    define_benchmarks!(
        [frame_benchmarking, BaselineBench::<Runtime>]
        [frame_system, SystemBench::<Runtime>]
        [pallet_balances, Balances]
        [pallet_timestamp, Timestamp]
        [pallet_sudo, Sudo]
        [pallet_commitments, Commitments]
        [pallet_admin_utils, AdminUtils]
        [pallet_subtensor, SubtensorModule]
        [pallet_drand, Drand]
        [pallet_crowdloan, Crowdloan]
        [pallet_subtensor_swap, Swap]
        [pallet_shield, MevShield]
        [pallet_subtensor_proxy, Proxy]
        [pallet_subtensor_utility, Utility]
        [pallet_limit_orders, LimitOrders]
        [pallet_hashed_accounts, HashedAccounts]
        [pallet_pq_keys, PqKeys]
        [pallet_lending, Lending]
        [pallet_tusd, Tusd]
        [pallet_liquidity_book, LiquidityBook]
        [pallet_rails, Rails]
    );
}

fn generate_genesis_json() -> Vec<u8> {
    let json_str = r#"{
      "aura": {
        "authorities": [
          "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
        ]
      },
      "balances": {
        "balances": [
          [
            "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
            1000000000000000
          ],
          [
            "5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty",
            1000000000000000
          ]
        ]
      },
      "grandpa": {
        "authorities": [
          [
            "5FA9nQDVg267DEd8m1ZypXLBnvN7SFxYwV7ndqSYGiN9TTpu",
            1
          ]
        ]
      },
      "sudo": {
        "key": "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
      },
      "subtensorModule": {
        "balancesIssuance": 0,
        "stakes": []
      }
    }"#;

    json_str.as_bytes().to_vec()
}

type EventRecord = frame_system::EventRecord<RuntimeEvent, Hash>;

impl_runtime_apis! {
    impl sp_api::Core<Block> for Runtime {
        fn version() -> RuntimeVersion {
            VERSION
        }

        fn execute_block(block: Block) {
            Executive::execute_block(block);
        }

        fn initialize_block(header: &<Block as BlockT>::Header) -> sp_runtime::ExtrinsicInclusionMode {
            Executive::initialize_block(header)
        }
    }

    impl sp_api::Metadata<Block> for Runtime {
        fn metadata() -> OpaqueMetadata {
            OpaqueMetadata::new(Runtime::metadata().into())
        }

        fn metadata_at_version(version: u32) -> Option<OpaqueMetadata> {
            hashed_extrinsic::metadata_at_version(version)
        }

        fn metadata_versions() -> sp_std::vec::Vec<u32> {
            Runtime::metadata_versions()
        }
    }

    impl sp_block_builder::BlockBuilder<Block> for Runtime {
        fn apply_extrinsic(extrinsic: <Block as BlockT>::Extrinsic) -> ApplyExtrinsicResult {
            Executive::apply_extrinsic(extrinsic)
        }

        fn finalize_block() -> <Block as BlockT>::Header {
            Executive::finalize_block()
        }

        fn inherent_extrinsics(data: sp_inherents::InherentData) -> Vec<<Block as BlockT>::Extrinsic> {
            data.create_extrinsics()
        }

        fn check_inherents(
            block: Block,
            data: sp_inherents::InherentData,
        ) -> sp_inherents::CheckInherentsResult {
            data.check_extrinsics(&block)
        }
    }

    impl sp_genesis_builder::GenesisBuilder<Block> for Runtime {
        fn build_state(config: Vec<u8>) -> sp_genesis_builder::Result {
            build_state::<RuntimeGenesisConfig>(config)
        }

        fn get_preset(id: &Option<sp_genesis_builder::PresetId>) -> Option<Vec<u8>> {
            get_preset::<RuntimeGenesisConfig>(id, |preset_id| {
                let benchmark_id: sp_genesis_builder::PresetId = "benchmark".into();
                if *preset_id == benchmark_id {
                    Some(generate_genesis_json())
                } else {
                    None
                }
            })
        }

        fn preset_names() -> Vec<sp_genesis_builder::PresetId> {
            vec!["benchmark".into()]
        }
    }

    impl sp_transaction_pool::runtime_api::TaggedTransactionQueue<Block> for Runtime {
        fn validate_transaction(
            source: TransactionSource,
            tx: <Block as BlockT>::Extrinsic,
            block_hash: <Block as BlockT>::Hash,
        ) -> TransactionValidity {
            use codec::DecodeLimit;
            use frame_support::pallet_prelude::{InvalidTransaction, TransactionValidityError};
            use sp_runtime::traits::ExtrinsicCall;
            let encoded = tx.call().encode();
            if RuntimeCall::decode_all_with_depth_limit(8, &mut encoded.as_slice()).is_err() {
                log::warn!("failed to decode with depth limit of 8");
                return Err(TransactionValidityError::Invalid(InvalidTransaction::Call));
            }
            Executive::validate_transaction(source, tx, block_hash)
        }
    }

    impl sp_offchain::OffchainWorkerApi<Block> for Runtime {
        fn offchain_worker(header: &<Block as BlockT>::Header) {
            Executive::offchain_worker(header)
        }
    }

    impl sp_consensus_aura::AuraApi<Block, sp_consensus_aura::sr25519::AuthorityId> for Runtime {
        fn slot_duration() -> sp_consensus_aura::SlotDuration {
            sp_consensus_aura::SlotDuration::from_millis(Aura::slot_duration())
        }

        fn authorities() -> Vec<sp_consensus_aura::sr25519::AuthorityId> {
            authority_codec_migration::legacy_aura_authorities_for_v498()
        }
    }

    impl sp_consensus_aura::PqConsensusApi<Block> for Runtime {
        fn pq_aura_from_slot() -> Option<sp_consensus_aura::Slot> {
            pallet_admin_utils::PqAuraFromSlot::<Runtime>::get()
        }

        fn pending_aura_authorities() -> Option<(sp_consensus_aura::Slot, Vec<Vec<u8>>)> {
            Aura::pending_authorities().map(|(slot, authorities)| {
                (
                    slot,
                    authorities.into_iter().map(|id| id.encode()).collect(),
                )
            })
        }

        fn aura_authorities() -> Vec<Vec<u8>> {
            authority_codec_migration::current_aura_authorities()
                .into_iter()
                .map(|id| id.encode())
                .collect()
        }
    }

    impl fg_primitives::PqGrandpaConsensusApi<Block> for Runtime {
        fn pq_aura_from_slot() -> Option<u64> {
            pallet_admin_utils::PqAuraFromSlot::<Runtime>::get().map(Into::into)
        }

        fn pq_grandpa_from_set_id() -> Option<fg_primitives::SetId> {
            pallet_admin_utils::PqGrandpaFromSetId::<Runtime>::get()
        }

        fn pq_grandpa_authorities() -> Vec<(GrandpaId, u64)> {
            authority_codec_migration::current_grandpa_authorities()
        }
    }

    impl sp_session::SessionKeys<Block> for Runtime {
        fn generate_session_keys(seed: Option<Vec<u8>>) -> Vec<u8> {
            opaque::SessionKeys::generate(seed)
        }

        fn decode_session_keys(
            encoded: Vec<u8>,
        ) -> Option<Vec<(Vec<u8>, KeyTypeId)>> {
            opaque::SessionKeys::decode_into_raw_public_keys(&encoded)
        }
    }

    impl fg_primitives::GrandpaApi<Block> for Runtime {
        fn grandpa_authorities() -> fg_primitives::LegacyAuthorityList {
            authority_codec_migration::legacy_grandpa_authorities_for_v498()
        }

        fn current_set_id() -> fg_primitives::SetId {
            Grandpa::current_set_id()
        }

        fn submit_report_equivocation_unsigned_extrinsic(
            equivocation_proof: fg_primitives::EquivocationProof<
                <Block as BlockT>::Hash,
                sp_runtime::traits::NumberFor<Block>,
            >,
            key_owner_proof: fg_primitives::OpaqueKeyOwnershipProof,
        ) -> Option<()> {
            let key_owner_proof = key_owner_proof.decode()?;

            Grandpa::submit_unsigned_equivocation_report(
                equivocation_proof,
                key_owner_proof,
            )
        }

        fn generate_key_ownership_proof(
            _set_id: fg_primitives::SetId,
            _authority_id: fg_primitives::AuthorityId,
        ) -> Option<fg_primitives::OpaqueKeyOwnershipProof> {
            // NOTE: this is the only implementation possible since we've
            // defined our key owner proof type as a bottom type (i.e. a type
            // with no values).
            None
        }
    }

    impl frame_system_rpc_runtime_api::AccountNonceApi<Block, AccountId, Index> for Runtime {
        fn account_nonce(account: AccountId) -> Index {
            System::account_nonce(account)
        }
    }

    impl pallet_transaction_payment_rpc_runtime_api::TransactionPaymentApi<Block, Balance> for Runtime {
        fn query_info(
            uxt: <Block as BlockT>::Extrinsic,
            len: u32,
        ) -> pallet_transaction_payment_rpc_runtime_api::RuntimeDispatchInfo<Balance> {
            use frame_support::dispatch::GetDispatchInfo;
            use sp_runtime::traits::ExtrinsicLike;
            staking_fee::query_info(uxt.call(), &uxt.get_dispatch_info(), len, uxt.is_bare())
        }
        fn query_fee_details(
            uxt: <Block as BlockT>::Extrinsic,
            len: u32,
        ) -> pallet_transaction_payment::FeeDetails<Balance> {
            use frame_support::dispatch::GetDispatchInfo;
            use sp_runtime::traits::ExtrinsicLike;
            staking_fee::query_fee_details(uxt.call(), &uxt.get_dispatch_info(), len, uxt.is_bare())
        }
        fn query_weight_to_fee(weight: Weight) -> Balance {
            TransactionPayment::weight_to_fee(weight)
        }
        fn query_length_to_fee(length: u32) -> Balance {
            TransactionPayment::length_to_fee(length)
        }
    }

    impl pallet_transaction_payment_rpc_runtime_api::TransactionPaymentCallApi<Block, Balance, RuntimeCall>
        for Runtime
    {
        fn query_call_info(
            call: RuntimeCall,
            len: u32,
        ) -> pallet_transaction_payment::RuntimeDispatchInfo<Balance> {
            use frame_support::dispatch::GetDispatchInfo;
            staking_fee::query_info(&call, &call.get_dispatch_info(), len, false)
        }
        fn query_call_fee_details(
            call: RuntimeCall,
            len: u32,
        ) -> pallet_transaction_payment::FeeDetails<Balance> {
            use frame_support::dispatch::GetDispatchInfo;
            staking_fee::query_fee_details(&call, &call.get_dispatch_info(), len, false)
        }
        fn query_weight_to_fee(weight: Weight) -> Balance {
            TransactionPayment::weight_to_fee(weight)
        }
        fn query_length_to_fee(length: u32) -> Balance {
            TransactionPayment::length_to_fee(length)
        }
    }

    impl fp_rpc::EthereumRuntimeRPCApi<Block> for Runtime {
        fn chain_id() -> u64 {
            <Runtime as pallet_evm::Config>::ChainId::get()
        }

        fn account_basic(address: H160) -> EVMAccount {
            let (account, _) = pallet_evm::Pallet::<Runtime>::account_basic(&address);
            account
        }

        fn gas_price() -> U256 {
            let (gas_price, _) = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price();
            gas_price
        }

        fn account_code_at(address: H160) -> Vec<u8> {
            pallet_evm::AccountCodes::<Runtime>::get(address)
        }

        fn author() -> H160 {
            <pallet_evm::Pallet<Runtime>>::find_author()
        }

        fn storage_at(address: H160, index: U256) -> H256 {
            let index_hash = H256::from_slice(&index.to_big_endian());
            pallet_evm::AccountStorages::<Runtime>::get(address, index_hash)
        }

        fn call(
            from: H160,
            to: H160,
            data: Vec<u8>,
            value: U256,
            gas_limit: U256,
            max_fee_per_gas: Option<U256>,
            max_priority_fee_per_gas: Option<U256>,
            nonce: Option<U256>,
            estimate: bool,
            access_list: Option<Vec<(H160, Vec<H256>)>>,
            authorization_list: Option<AuthorizationList>,
        ) -> Result<pallet_evm::CallInfo, sp_runtime::DispatchError> {
            use pallet_evm::GasWeightMapping as _;

            let config = if estimate {
                let mut config = <Runtime as pallet_evm::Config>::config().clone();
                config.estimate = true;
                Some(config)
            } else {
                None
            };

                    // Estimated encoded transaction size must be based on the heaviest transaction
                    // type (EIP1559Transaction) to be compatible with all transaction types.
                    let mut estimated_transaction_len = data.len() +
                        // pallet ethereum index: 1
                        // transact call index: 1
                        // Transaction enum variant: 1
                        // chain_id 8 bytes
                        // nonce: 32
                        // max_priority_fee_per_gas: 32
                        // max_fee_per_gas: 32
                        // gas_limit: 32
                        // action: 21 (enum varianrt + call address)
                        // value: 32
                        // access_list: 1 (empty vec size)
                        // 65 bytes signature
                        258;

                    if access_list.is_some() {
                        estimated_transaction_len += access_list.encoded_size();
                    }


                    let gas_limit = gas_limit.min(U256::from(MAX_RPC_EVM_GAS_LIMIT)).low_u64();
            let without_base_extrinsic_weight = true;

            let (weight_limit, proof_size_base_cost) =
                match <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                    gas_limit,
                    without_base_extrinsic_weight
                ) {
                    weight_limit if weight_limit.proof_size() > 0 => {
                        (Some(weight_limit), Some(estimated_transaction_len as u64))
                    }
                    _ => (None, None),
                };

            let (pq_auth, pq_signer) = crate::evm_origin::rpc_authorization_for(from);
            pallet_pq_keys::with_pq_authorization_for(pq_auth, pq_signer, || {
                <Runtime as pallet_evm::Config>::Runner::call(
                    from,
                    to,
                    data,
                    value,
                    gas_limit.unique_saturated_into(),
                    max_fee_per_gas,
                    max_priority_fee_per_gas,
                    nonce,
                    access_list.unwrap_or_default(),
                    authorization_list.unwrap_or_default(),
                    false,
                    true,
                    weight_limit,
                    proof_size_base_cost,
                    config.as_ref().unwrap_or(<Runtime as pallet_evm::Config>::config()),
                )
            })
            .map_err(|err| err.error.into())
        }

        fn create(
            from: H160,
            data: Vec<u8>,
            value: U256,
            gas_limit: U256,
            max_fee_per_gas: Option<U256>,
            max_priority_fee_per_gas: Option<U256>,
            nonce: Option<U256>,
            estimate: bool,
            access_list: Option<Vec<(H160, Vec<H256>)>>,
            authorization_list: Option<AuthorizationList>,
        ) -> Result<pallet_evm::CreateInfo, sp_runtime::DispatchError> {
            use pallet_evm::GasWeightMapping as _;

            let config = if estimate {
                let mut config = <Runtime as pallet_evm::Config>::config().clone();
                config.estimate = true;
                Some(config)
            } else {
                None
            };


            let mut estimated_transaction_len = data.len() +
                // from: 20
                // value: 32
                // gas_limit: 32
                // nonce: 32
                // 1 byte transaction action variant
                // chain id 8 bytes
                // 65 bytes signature
                190;

            if max_fee_per_gas.is_some() {
                estimated_transaction_len += 32;
            }
            if max_priority_fee_per_gas.is_some() {
                estimated_transaction_len += 32;
            }
            if access_list.is_some() {
                estimated_transaction_len += access_list.encoded_size();
            }


            let gas_limit = gas_limit.min(U256::from(MAX_RPC_EVM_GAS_LIMIT)).low_u64();
            let without_base_extrinsic_weight = true;

            let (weight_limit, proof_size_base_cost) =
                match <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                    gas_limit,
                    without_base_extrinsic_weight
                ) {
                    weight_limit if weight_limit.proof_size() > 0 => {
                        (Some(weight_limit), Some(estimated_transaction_len as u64))
                    }
                    _ => (None, None),
                };

            let whitelist = pallet_evm::WhitelistedCreators::<Runtime>::get();
            let whitelist_disabled = pallet_evm::DisableWhitelistCheck::<Runtime>::get();
            let (pq_auth, pq_signer) = crate::evm_origin::rpc_authorization_for(from);
            pallet_pq_keys::with_pq_authorization_for(pq_auth, pq_signer, || {
                <Runtime as pallet_evm::Config>::Runner::create(
                    from,
                    data,
                    value,
                    gas_limit.unique_saturated_into(),
                    max_fee_per_gas,
                    max_priority_fee_per_gas,
                    nonce,
                    access_list.unwrap_or_default(),
                    whitelist,
                    whitelist_disabled,
                    authorization_list.unwrap_or_default(),
                    false,
                    true,
                    weight_limit,
                    proof_size_base_cost,
                    config.as_ref().unwrap_or(<Runtime as pallet_evm::Config>::config()),
                )
            })
            .map_err(|err| err.error.into())
        }

        fn current_transaction_statuses() -> Option<Vec<TransactionStatus>> {
            pallet_ethereum::CurrentTransactionStatuses::<Runtime>::get()
        }

        fn current_block() -> Option<pallet_ethereum::Block> {
            pallet_ethereum::CurrentBlock::<Runtime>::get()
        }

        fn current_receipts() -> Option<Vec<pallet_ethereum::Receipt>> {
            pallet_ethereum::CurrentReceipts::<Runtime>::get()
        }

        fn current_all() -> (
            Option<pallet_ethereum::Block>,
            Option<Vec<pallet_ethereum::Receipt>>,
            Option<Vec<TransactionStatus>>
        ) {
            (
                pallet_ethereum::CurrentBlock::<Runtime>::get(),
                pallet_ethereum::CurrentReceipts::<Runtime>::get(),
                pallet_ethereum::CurrentTransactionStatuses::<Runtime>::get()
            )
        }

        fn extrinsic_filter(
            xts: Vec<<Block as BlockT>::Extrinsic>,
        ) -> Vec<EthereumTransaction> {
            xts.into_iter().filter_map(|xt| match xt.into_call() {
                RuntimeCall::Ethereum(transact { transaction }) => Some(transaction),
                _ => None
            }).collect::<Vec<EthereumTransaction>>()
        }

        fn elasticity() -> Option<Permill> {
            Some(pallet_base_fee::Elasticity::<Runtime>::get())
        }

        fn gas_limit_multiplier_support() {}

        fn pending_block(
            xts: Vec<<Block as BlockT>::Extrinsic>,
        ) -> (Option<pallet_ethereum::Block>, Option<Vec<TransactionStatus>>) {
            for ext in xts.into_iter() {
                let _ = Executive::apply_extrinsic(ext);
            }

            Ethereum::on_finalize(System::block_number() + 1);

            (
                pallet_ethereum::CurrentBlock::<Runtime>::get(),
                pallet_ethereum::CurrentTransactionStatuses::<Runtime>::get()
            )
        }

        fn initialize_pending_block(header: &<Block as BlockT>::Header) {
            Executive::initialize_block(header);
        }
    }

    impl fp_rpc::ConvertTransactionRuntimeApi<Block> for Runtime {
        fn convert_transaction(transaction: EthereumTransaction) -> <Block as BlockT>::Extrinsic {
            UncheckedExtrinsic::new_bare(
                pallet_ethereum::Call::<Runtime>::transact { transaction }.into(),
            )
        }
    }

    impl pallet_contracts::ContractsApi<Block, AccountId, Balance, BlockNumber, Hash, EventRecord>
        for Runtime
    {
        fn call(
            origin: AccountId,
            dest: AccountId,
            value: Balance,
            gas_limit: Option<Weight>,
            storage_deposit_limit: Option<Balance>,
            input_data: Vec<u8>,
        ) -> pallet_contracts::ContractExecResult<Balance, EventRecord> {
            let max_gas = BlockWeights::get().max_block;
            let gas_limit = gas_limit.map_or(max_gas, |g| g.min(max_gas));
            Contracts::bare_call(
                origin,
                dest,
                value,
                gas_limit,
                storage_deposit_limit,
                input_data,
                pallet_contracts::DebugInfo::Skip,
                pallet_contracts::CollectEvents::Skip,
                pallet_contracts::Determinism::Enforced,
            )
        }

        fn instantiate(
            origin: AccountId,
            value: Balance,
            gas_limit: Option<Weight>,
            storage_deposit_limit: Option<Balance>,
            code: pallet_contracts::Code<Hash>,
            data: Vec<u8>,
            salt: Vec<u8>,
        ) -> pallet_contracts::ContractInstantiateResult<AccountId, Balance, EventRecord>
        {
            let max_gas = BlockWeights::get().max_block;
            let gas_limit = gas_limit.map_or(max_gas, |g| g.min(max_gas));
            Contracts::bare_instantiate(
                origin,
                value,
                gas_limit,
                storage_deposit_limit,
                code,
                data,
                salt,
                pallet_contracts::DebugInfo::Skip,
                pallet_contracts::CollectEvents::Skip,
            )
        }

        fn upload_code(
            origin: AccountId,
            code: Vec<u8>,
            storage_deposit_limit: Option<Balance>,
            determinism: pallet_contracts::Determinism,
        ) -> pallet_contracts::CodeUploadResult<Hash, Balance> {
            Contracts::bare_upload_code(
                origin,
                code,
                storage_deposit_limit,
                determinism,
            )
        }

        fn get_storage(
            address: AccountId,
            key: Vec<u8>,
        ) -> pallet_contracts::GetStorageResult {
            Contracts::get_storage(address, key)
        }
    }

    #[cfg(feature = "runtime-benchmarks")]
    impl frame_benchmarking::Benchmark<Block> for Runtime {
        fn benchmark_metadata(extra: bool) -> (
            Vec<frame_benchmarking::BenchmarkList>,
            Vec<frame_support::traits::StorageInfo>,
        ) {
            use frame_benchmarking::{baseline, BenchmarkList};
            use frame_support::traits::StorageInfoTrait;
            use frame_system_benchmarking::Pallet as SystemBench;
            use baseline::Pallet as BaselineBench;

            let mut list = Vec::<BenchmarkList>::new();
            list_benchmarks!(list, extra);

            let storage_info = AllPalletsWithSystem::storage_info();

            (list, storage_info)
        }

        fn dispatch_benchmark(
            config: frame_benchmarking::BenchmarkConfig
        ) -> Result<Vec<frame_benchmarking::BenchmarkBatch>, alloc::string::String> {
            use frame_benchmarking::{baseline, BenchmarkBatch};
            use sp_storage::TrackedStorageKey;

            use frame_system_benchmarking::Pallet as SystemBench;
            use baseline::Pallet as BaselineBench;

            #[allow(non_local_definitions)]
            impl frame_system_benchmarking::Config for Runtime {}

            #[allow(non_local_definitions)]
            impl baseline::Config for Runtime {}

            use frame_support::traits::WhitelistedStorageKeys;
            let whitelist: Vec<TrackedStorageKey> = AllPalletsWithSystem::whitelisted_storage_keys();

            let mut batches = Vec::<BenchmarkBatch>::new();
            let params = (&config, &whitelist);
            add_benchmarks!(params, batches);

            Ok(batches)
        }
    }

    #[cfg(feature = "try-runtime")]
    impl frame_try_runtime::TryRuntime<Block> for Runtime {
        #[allow(clippy::unwrap_used)]
        fn on_runtime_upgrade(checks: frame_try_runtime::UpgradeCheckSelect) -> (Weight, Weight) {
            // NOTE: intentional unwrap: we don't want to propagate the error backwards, and want to
            // have a backtrace here. If any of the pre/post migration checks fail, we shall stop
            // right here and right now.
            let weight = Executive::try_runtime_upgrade(checks).unwrap();
            (weight, BlockWeights::get().max_block)
        }

        #[allow(clippy::expect_used)]
        fn execute_block(
            block: Block,
            state_root_check: bool,
            signature_check: bool,
            select: frame_try_runtime::TryStateSelect
        ) -> Weight {
            // NOTE: intentional unwrap: we don't want to propagate the error backwards, and want to
            // have a backtrace here.
            Executive::try_execute_block(block, state_root_check, signature_check, select).expect("execute-block failed")
        }
    }

    impl subtensor_custom_rpc_runtime_api::DelegateInfoRuntimeApi<Block> for Runtime {
        fn get_delegates() -> Vec<DelegateInfo<AccountId32>> {
            SubtensorModule::get_delegates()
        }

        fn get_delegate(delegate_account: AccountId32) -> Option<DelegateInfo<AccountId32>> {
            SubtensorModule::get_delegate(delegate_account)
        }

        fn get_delegated(delegatee_account: AccountId32) -> Vec<(DelegateInfo<AccountId32>, (Compact<NetUid>, Compact<AlphaBalance>))> {
            SubtensorModule::get_delegated(delegatee_account)
        }
    }

    impl subtensor_custom_rpc_runtime_api::NeuronInfoRuntimeApi<Block> for Runtime {
        fn get_neurons_lite(netuid: NetUid) -> Vec<NeuronInfoLite<AccountId32>> {
            SubtensorModule::get_neurons_lite(netuid)
        }

        fn get_neuron_lite(netuid: NetUid, uid: u16) -> Option<NeuronInfoLite<AccountId32>> {
            SubtensorModule::get_neuron_lite(netuid, uid)
        }

        fn get_neurons(netuid: NetUid) -> Vec<NeuronInfo<AccountId32>> {
            SubtensorModule::get_neurons(netuid)
        }

        fn get_neuron(netuid: NetUid, uid: u16) -> Option<NeuronInfo<AccountId32>> {
            SubtensorModule::get_neuron(netuid, uid)
        }
    }

    #[api_version(5)]
    impl subtensor_custom_rpc_runtime_api::SubnetInfoRuntimeApi<Block> for Runtime {
        fn get_subnet_info(netuid: NetUid) -> Option<SubnetInfo<AccountId32>> {
            SubtensorModule::get_subnet_info(netuid)
        }

        fn get_subnets_info() -> Vec<Option<SubnetInfo<AccountId32>>> {
            SubtensorModule::get_subnets_info()
        }

        fn get_subnet_info_v2(netuid: NetUid) -> Option<SubnetInfov2<AccountId32>> {
            SubtensorModule::get_subnet_info_v2(netuid)
        }

        fn get_subnets_info_v2() -> Vec<Option<SubnetInfov2<AccountId32>>> {
            SubtensorModule::get_subnets_info_v2()
        }

        #[allow(deprecated)]
        fn get_subnet_hyperparams(netuid: NetUid) -> Option<SubnetHyperparams> {
            SubtensorModule::get_subnet_hyperparams(netuid)
        }

        #[allow(deprecated)]
        fn get_subnet_hyperparams_v2(netuid: NetUid) -> Option<SubnetHyperparamsV2> {
            SubtensorModule::get_subnet_hyperparams_v2(netuid)
        }

        fn get_subnet_hyperparams_v3(netuid: NetUid) -> Option<SubnetHyperparamsV3> {
            SubtensorModule::get_subnet_hyperparams_v3(netuid)
        }

        fn get_credited_flow(netuid: NetUid) -> (Option<u64>, bool, i128, u128, i128) {
            let (n, u, r) = SubtensorModule::credited_flow(netuid);
            (pallet_subtensor::FlowStartBlock::<Runtime>::get(), pallet_subtensor::FlowGateEnabled::<Runtime>::get(), n, u.to_bits(), r.to_bits())
        }

        fn get_all_credited_flow() -> Vec<(NetUid, i128, u128, i128, u16)> {
            SubtensorModule::get_all_credited_flow()
        }

        fn get_emission_gate_info(netuid: NetUid) -> Option<pallet_subtensor::rpc_info::flow_info::EmissionGateInfo> {
            SubtensorModule::get_emission_gate_info(netuid)
        }

        fn get_all_emission_gate_info() -> Vec<pallet_subtensor::rpc_info::flow_info::EmissionGateInfo> {
            SubtensorModule::get_all_emission_gate_info()
        }

        fn get_flow_params() -> pallet_subtensor::rpc_info::flow_info::FlowParams {
            SubtensorModule::get_flow_params()
        }
        fn get_dynamic_info(netuid: NetUid) -> Option<DynamicInfo<AccountId32>> {
            SubtensorModule::get_dynamic_info(netuid)
        }

        fn get_metagraph(netuid: NetUid) -> Option<Metagraph<AccountId32>> {
            SubtensorModule::get_metagraph(netuid)
        }

        fn get_mechagraph(netuid: NetUid, mecid: MechId) -> Option<Metagraph<AccountId32>> {
            SubtensorModule::get_mechagraph(netuid, mecid)
        }

        fn get_subnet_state(netuid: NetUid) -> Option<SubnetState<AccountId32>> {
            SubtensorModule::get_subnet_state(netuid)
        }

        fn get_all_metagraphs() -> Vec<Option<Metagraph<AccountId32>>> {
            SubtensorModule::get_all_metagraphs()
        }

        fn get_all_mechagraphs() -> Vec<Option<Metagraph<AccountId32>>> {
            SubtensorModule::get_all_mechagraphs()
        }

        fn get_all_dynamic_info() -> Vec<Option<DynamicInfo<AccountId32>>> {
            SubtensorModule::get_all_dynamic_info()
        }

        fn get_selective_metagraph(netuid: NetUid, metagraph_indexes: Vec<u16>) -> Option<SelectiveMetagraph<AccountId32>> {
            SubtensorModule::get_selective_metagraph(netuid, metagraph_indexes)
        }
        fn get_subnet_to_prune() -> Option<NetUid> {
        pallet_subtensor::Pallet::<Runtime>::get_network_to_prune()
        }

        fn get_coldkey_auto_stake_hotkey(coldkey: AccountId32, netuid: NetUid) -> Option<AccountId32> {
            SubtensorModule::get_coldkey_auto_stake_hotkey(coldkey, netuid)
        }

        fn get_selective_mechagraph(netuid: NetUid, mecid: MechId, metagraph_indexes: Vec<u16>) -> Option<SelectiveMetagraph<AccountId32>> {
            SubtensorModule::get_selective_mechagraph(netuid, mecid, metagraph_indexes)
        }

        fn get_subnet_account_id(netuid: NetUid) -> Option<AccountId32> {
            SubtensorModule::get_subnet_account_id(netuid)
        }

        fn get_next_epoch_start_block(netuid: NetUid) -> Option<u64> {
            SubtensorModule::get_next_epoch_start_block(netuid)
        }

        fn get_block_emission() -> TaoBalance {
            match SubtensorModule::calculate_block_emission() {
                Ok(block_emission) => block_emission.into(),
                Err(_) => TaoBalance::ZERO,
            }
        }

        #[allow(deprecated)]
        fn get_subnet_emission_weights(netuid: NetUid) -> Option<SubnetEmissionWeightsInfo> {
            SubtensorModule::get_subnet_emission_weights_info(netuid)
        }

        fn get_subnet_emission_weights_v2(netuid: NetUid) -> Option<SubnetEmissionWeightsInfoV2> {
            SubtensorModule::get_subnet_emission_weights_info_v2(netuid)
        }
    }

    impl subtensor_custom_rpc_runtime_api::StakeInfoRuntimeApi<Block> for Runtime {
        fn get_stake_info_for_coldkey( coldkey_account: AccountId32 ) -> Vec<StakeInfo<AccountId32>> {
            SubtensorModule::get_stake_info_for_coldkey( coldkey_account )
        }

        fn get_stake_info_for_coldkeys( coldkey_accounts: Vec<AccountId32> ) -> Vec<(AccountId32, Vec<StakeInfo<AccountId32>>)> {
            SubtensorModule::get_stake_info_for_coldkeys( coldkey_accounts )
        }

        fn get_stake_info_for_hotkey_coldkey_netuid( hotkey_account: AccountId32, coldkey_account: AccountId32, netuid: NetUid ) -> Option<StakeInfo<AccountId32>> {
            SubtensorModule::get_stake_info_for_hotkey_coldkey_netuid( hotkey_account, coldkey_account, netuid )
        }

        fn get_stake_availability_for_coldkeys( coldkey_accounts: Vec<AccountId32>, netuids: Option<Vec<NetUid>> ) -> BTreeMap<AccountId32, BTreeMap<NetUid, StakeAvailability>> {
            SubtensorModule::get_stake_availability_for_coldkeys( coldkey_accounts, netuids )
        }

        fn get_stake_fee( origin: Option<(AccountId32, NetUid)>, origin_coldkey_account: AccountId32, destination: Option<(AccountId32, NetUid)>, destination_coldkey_account: AccountId32, amount: u64 ) -> u64 {
            SubtensorModule::get_stake_fee( origin, origin_coldkey_account, destination, destination_coldkey_account, amount )
        }

        fn get_coldkey_lock(coldkey: AccountId32, netuid: NetUid) -> Option<pallet_subtensor::staking::lock::LockState> {
            SubtensorModule::get_coldkey_lock(&coldkey, netuid)
        }

        fn get_hotkey_conviction(hotkey: AccountId32, netuid: NetUid) -> U64F64 {
            SubtensorModule::hotkey_conviction(&hotkey, netuid)
        }

        fn get_most_convicted_hotkey_on_subnet(netuid: NetUid) -> Option<AccountId32> {
            SubtensorModule::subnet_king(netuid)
        }
    }

    #[api_version(2)]
    impl subtensor_custom_rpc_runtime_api::SubnetRegistrationRuntimeApi<Block> for Runtime {
        fn get_network_registration_cost() -> TaoBalance {
            SubtensorModule::get_network_lock_cost()
        }
        fn get_commit_burn(netuid: NetUid, mecid: MechId, channel: u8) -> Option<pallet_commitments::CommitBurnParameters> {
            SubtensorModule::get_commit_burn(netuid, mecid, channel)
        }
        fn get_channel_commitment(netuid: NetUid, mecid: MechId, channel: u8, hotkey: AccountId32) -> Option<Vec<u8>> {
            Commitments::get_channel_commitment(netuid, mecid, channel, &hotkey).map(|registration| registration.encode())
        }
        fn get_mech_weight_delegate(netuid: NetUid, mecid: MechId, hotkey: AccountId32) -> Option<AccountId32> {
            let index = SubtensorModule::get_mechanism_storage_index(netuid, mecid);
            pallet_subtensor::MechWeightDelegate::<Runtime>::get((index, hotkey))
        }
    }

    #[api_version(6)]
    impl subtensor_custom_rpc_runtime_api::BetaBasketRuntimeApi<Block> for Runtime {
        fn get_root_basket_owed(coldkey: AccountId32) -> TaoBalance {
            SubtensorModule::get_root_basket_owed_tao(&coldkey)
        }
        fn get_basket_payout(hotkey: AccountId32, coldkey: AccountId32) -> TaoBalance {
            SubtensorModule::get_basket_payout_tao(&hotkey, &coldkey).into()
        }
        fn get_validator_basket_nav(hotkey: AccountId32) -> TaoBalance {
            SubtensorModule::get_validator_basket_nav_tao(&hotkey)
        }
        fn get_validator_basket(hotkey: AccountId32) -> Vec<(NetUid, AlphaBalance, TaoBalance)> {
            SubtensorModule::get_validator_basket(&hotkey)
        }
        fn get_root_basket_total_nav() -> TaoBalance {
            SubtensorModule::get_root_basket_total_nav_tao()
        }
        fn get_validator_basket_summary(hotkey: AccountId32) -> pallet_subtensor::rpc_info::basket_info::BasketSummary<AccountId32> {
            SubtensorModule::get_validator_basket_summary(&hotkey)
        }
        fn get_all_validator_baskets() -> Vec<pallet_subtensor::rpc_info::basket_info::BasketSummary<AccountId32>> {
            SubtensorModule::get_all_validator_baskets()
        }
        fn get_root_basket_positions(coldkey: AccountId32) -> Vec<(AccountId32, u64, TaoBalance)> {
            SubtensorModule::get_root_basket_positions(&coldkey)
        }
        fn get_basket_position(hotkey: AccountId32, coldkey: AccountId32) -> Option<pallet_subtensor::rpc_info::basket_info::BasketPosition<AccountId32>> {
            SubtensorModule::get_basket_position(&hotkey, &coldkey)
        }
        fn get_root_basket_portfolio(coldkey: AccountId32) -> Vec<pallet_subtensor::rpc_info::basket_info::BasketPosition<AccountId32>> {
            SubtensorModule::get_root_basket_portfolio(&coldkey)
        }
        fn get_beta_pricing(hotkey: AccountId32) -> Option<pallet_subtensor::rpc_info::basket_info::BetaPricing<AccountId32>> {
            SubtensorModule::get_beta_pricing(&hotkey)
        }
        fn get_all_beta_pricing(start_after: Option<AccountId32>, limit: u32) -> pallet_subtensor::rpc_info::basket_info::BetaPricingPage<AccountId32> {
            SubtensorModule::get_all_beta_pricing(start_after, limit)
        }
        fn get_beta_index() -> (U64F64, U64F64) {
            SubtensorModule::get_beta_index_levels()
        }
        fn get_beta_position(hotkey: AccountId32, coldkey: AccountId32) -> Option<pallet_subtensor::rpc_info::basket_info::BetaPosition<AccountId32>> {
            SubtensorModule::get_beta_position(&hotkey, &coldkey)
        }
        fn get_beta_portfolio(coldkey: AccountId32) -> Vec<pallet_subtensor::rpc_info::basket_info::BetaPosition<AccountId32>> {
            SubtensorModule::get_beta_portfolio(&coldkey)
        }
        fn get_basket_trading_status(hotkey: AccountId32) -> pallet_subtensor::rpc_info::basket_info::BasketTradingStatus {
            SubtensorModule::get_basket_trading_status(&hotkey)
        }
        fn get_basket_claim_preview(hotkey: AccountId32, coldkey: AccountId32) -> Option<pallet_subtensor::rpc_info::basket_info::BasketClaimPreview<AccountId32>> {
            SubtensorModule::get_basket_claim_preview(&hotkey, &coldkey)
        }
        fn get_root_basket_claim_previews(coldkey: AccountId32) -> Vec<pallet_subtensor::rpc_info::basket_info::BasketClaimPreview<AccountId32>> {
            SubtensorModule::get_root_basket_claim_previews(&coldkey)
        }
        fn get_basket_redeem_preview(hotkey: AccountId32, coldkey: AccountId32, shares: Option<u64>) -> Option<pallet_subtensor::rpc_info::basket_info::BasketRedeemPreview<AccountId32>> {
            SubtensorModule::get_basket_redeem_preview(&hotkey, &coldkey, shares)
        }
    }

    #[api_version(3)]
    impl subtensor_custom_rpc_runtime_api::GammaRuntimeApi<Block> for Runtime {
        fn get_gamma_deposit(netuid: NetUid, hotkey: AccountId32) -> Option<pallet_subtensor::rpc_info::gamma_info::GammaDepositInfo<AccountId32>> {
            SubtensorModule::get_gamma_deposit(netuid, hotkey)
        }
        fn get_gamma_deposits_for_coldkey(coldkey: AccountId32) -> Vec<pallet_subtensor::rpc_info::gamma_info::GammaDepositInfo<AccountId32>> {
            SubtensorModule::get_gamma_deposits_for_coldkey(&coldkey)
        }
        fn sim_mint_gamma(netuid: NetUid, amount: TaoBalance) -> Result<(AlphaBalance, TaoBalance, GammaBalance), sp_runtime::DispatchError> {
            SubtensorModule::sim_mint_gamma(netuid, amount)
        }
        fn sim_mint_gamma_with_stake(netuid: NetUid, alpha_amount: AlphaBalance) -> Result<(AlphaBalance, TaoBalance, GammaBalance), sp_runtime::DispatchError> {
            SubtensorModule::sim_mint_gamma_with_stake(netuid, alpha_amount)
        }
        fn get_gamma_balances(coldkey: AccountId32) -> Vec<(NetUid, GammaBalance)> {
            SubtensorModule::get_gamma_balances(&coldkey)
        }
    }

    impl subtensor_custom_rpc_runtime_api::ProxyFilterRuntimeApi<Block> for Runtime {
        fn get_proxy_types() -> Vec<ProxyTypeInfo> {
            proxy_filters::get_all_proxy_type_infos()
        }

        fn get_proxy_filters(proxy_types: Option<Vec<u8>>) -> Vec<ProxyFilterInfo> {
            proxy_filters::get_proxy_filters(proxy_types)
        }
    }

    impl subtensor_custom_rpc_runtime_api::TaoRemovalRuntimeApi<Block> for Runtime {
        fn get_total_tao_burned() -> TaoBalance {
            pallet_subtensor::TotalTaoBurned::<Runtime>::get()
        }
        fn get_total_tao_recycled() -> TaoBalance {
            pallet_subtensor::TotalTaoRecycled::<Runtime>::get()
        }
        fn get_tao_burned_last_block() -> TaoBalance {
            pallet_subtensor::TaoBurnedLastBlock::<Runtime>::get()
        }
        fn get_tao_recycled_last_block() -> TaoBalance {
            pallet_subtensor::TaoRecycledLastBlock::<Runtime>::get()
        }
        fn get_tao_removal_mode() -> u8 {
            match pallet_subtensor::RemovalMode::<Runtime>::get() {
                pallet_subtensor::TaoRemovalMode::Burn => 0u8,
                pallet_subtensor::TaoRemovalMode::Recycle => 1u8,
            }
        }
    }

    impl sp_consensus_babe::BabeApi<Block> for Runtime {
        fn configuration() -> BabeConfiguration {
            let config = BabeEpochConfiguration::default();
            BabeConfiguration {
                slot_duration: Default::default(),
                epoch_length: Default::default(),
                authorities: vec![],
                randomness: Default::default(),
                c: config.c,
                allowed_slots: config.allowed_slots,

            }
        }

        fn current_epoch_start() -> sp_consensus_babe::Slot {
            Default::default()
        }

        fn current_epoch() -> sp_consensus_babe::Epoch {
            sp_consensus_babe::Epoch {
                epoch_index: Default::default(),
                start_slot: Default::default(),
                duration: Default::default(),
                authorities: vec![],
                randomness: Default::default(),
                config: BabeEpochConfiguration::default(),
            }
        }

        fn next_epoch() -> sp_consensus_babe::Epoch {
            sp_consensus_babe::Epoch {
                epoch_index: Default::default(),
                start_slot: Default::default(),
                duration: Default::default(),
                authorities: vec![],
                randomness: Default::default(),
                config: BabeEpochConfiguration::default(),
            }
        }

        fn generate_key_ownership_proof(
            _slot: sp_consensus_babe::Slot,
            _authority_id: sp_consensus_babe::AuthorityId,
        ) -> Option<sp_consensus_babe::OpaqueKeyOwnershipProof> {
            None
        }

        fn submit_report_equivocation_unsigned_extrinsic(
            _equivocation_proof: sp_consensus_babe::EquivocationProof<<Block as BlockT>::Header>,
            _key_owner_proof: sp_consensus_babe::OpaqueKeyOwnershipProof,
        ) -> Option<()> {
            None
        }
    }

    impl pallet_liquidity_book::runtime_api::LiquidityBookApi<Block> for Runtime {
        fn quote_tusd_for_tao(amount: TusdBalance) -> Option<TaoBalance> {
            LiquidityBook::quote_tusd_for_tao(amount)
        }

        fn quote_tao_for_tusd(amount: TaoBalance) -> Option<TusdBalance> {
            LiquidityBook::quote_tao_for_tusd(amount)
        }

        fn spot_price() -> Option<u64> {
            LiquidityBook::spot_price()
        }

        fn twap_price() -> Option<u64> {
            LiquidityBook::twap_price()
        }
    }

    impl pallet_rails::runtime_api::RailsApi<Block, AccountId> for Runtime {
        fn quote_order(
            bridge: subtensor_runtime_common::rails::BridgeId,
            source: pallet_rails::SpokeAsset,
            amount: u64,
            destination: pallet_rails::Destination<AccountId>,
        ) -> Result<u64, sp_runtime::DispatchError> {
            Rails::quote_order(bridge, source, amount, destination)
        }

        fn quote_bridge_out(
            who: AccountId,
            bridge: subtensor_runtime_common::rails::BridgeId,
            source: pallet_rails::NativeAsset,
            amount: u64,
            destination: pallet_rails::Destination<AccountId>,
        ) -> Result<u64, sp_runtime::DispatchError> {
            Rails::quote_bridge_out(&who, bridge, source, amount, destination)
        }

        fn alpha_rate(netuid: NetUid) -> Option<u128> {
            Rails::alpha_rate(netuid)
        }

        fn relayable(
            bridge: subtensor_runtime_common::rails::BridgeId,
        ) -> Vec<pallet_rails::transport::Relayable> {
            Rails::relayable(bridge)
        }

        fn hub_identity() -> (u32, sp_core::H256, sp_core::H256) {
            (RailsHubDomain::get(), Rails::hub_sender(), Rails::hook_id())
        }

        fn bridge_authorities() -> (u32, Vec<sp_core::H160>, u32) {
            (
                pallet_rails::AuthorityEpoch::<Runtime>::get(),
                pallet_rails::BridgeAuthorities::<Runtime>::get().into_inner(),
                pallet_rails::BridgeThreshold::<Runtime>::get(),
            )
        }

        fn bridge_limits(
            chain: subtensor_runtime_common::rails::OriginChain,
        ) -> (subtensor_runtime_common::rails::ChainLimits, u64) {
            Rails::bridge_limits(chain)
        }

        fn bridge_limit_available(
            chain: subtensor_runtime_common::rails::OriginChain,
            netuid: Option<NetUid>,
            direction: subtensor_runtime_common::rails::Direction,
        ) -> TusdBalance {
            Rails::limit_available(chain, netuid, direction)
        }

        fn chain_escrow(chain: subtensor_runtime_common::rails::OriginChain) -> TusdBalance {
            Rails::chain_escrow(chain)
        }

        fn bridge_escrow(
            netuid: NetUid,
            chain: subtensor_runtime_common::rails::OriginChain,
        ) -> subtensor_runtime_common::GammaBalance {
            pallet_rails::BridgeEscrow::<Runtime>::get(netuid, chain)
        }

        fn basket_rate(basket: subtensor_runtime_common::rails::BasketId) -> Option<u128> {
            Rails::basket_rate(basket)
        }

        fn basket_stakes(
            basket: subtensor_runtime_common::rails::BasketId,
        ) -> Vec<(AccountId, TaoBalance)> {
            Rails::basket_stakes(basket)
        }

        fn basket_idle(basket: subtensor_runtime_common::rails::BasketId) -> TaoBalance {
            Rails::basket_idle(basket)
        }

        fn basket_limit_available(
            chain: subtensor_runtime_common::rails::OriginChain,
            basket: subtensor_runtime_common::rails::BasketId,
            direction: subtensor_runtime_common::rails::Direction,
        ) -> TusdBalance {
            Rails::basket_limit_available(chain, basket, direction)
        }

        fn markets(
            bridge: subtensor_runtime_common::rails::BridgeId,
        ) -> Vec<pallet_rails::MarketView> {
            Rails::markets_of(bridge)
        }

        fn baskets(
            bridge: subtensor_runtime_common::rails::BridgeId,
        ) -> Vec<pallet_rails::BasketView<AccountId>> {
            Rails::baskets_of(bridge)
        }

        fn tao_vault() -> (TaoBalance, u64, u128) {
            (
                Rails::tao_index().into(),
                pallet_rails::TaoShares::<Runtime>::get(),
                Rails::tao_rate(),
            )
        }
    }

    #[api_version(2)]
    impl pallet_lending_runtime_api::LendingRuntimeApi<Block, AccountId, BlockNumber> for Runtime {
        fn params() -> pallet_lending::views::ParamsView {
            Lending::params_view()
        }

        fn market(netuid: NetUid) -> Option<pallet_lending::views::MarketViewV1> {
            Lending::market_view(netuid).map(Into::into)
        }

        fn market_v2(netuid: NetUid) -> Option<pallet_lending::views::MarketView> {
            Lending::market_view(netuid)
        }

        fn position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<pallet_lending::views::PositionView<AccountId, BlockNumber>> {
            Lending::position_view(&coldkey, netuid)
        }

        fn positions_of(
            coldkey: AccountId,
        ) -> Vec<pallet_lending::views::PositionView<AccountId, BlockNumber>> {
            Lending::positions_of(&coldkey)
        }

        fn quote_open_short(
            netuid: NetUid,
            q: u64,
        ) -> Result<pallet_lending::views::OpenQuote, sp_runtime::DispatchError> {
            Lending::quote_open_short(netuid, q)
        }

        fn quote_close_short(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<pallet_lending::views::CloseQuote, sp_runtime::DispatchError> {
            Lending::quote_close_short(&coldkey, netuid)
        }

        fn long_params() -> pallet_lending::views::LongParamsView {
            Lending::long_params_view()
        }

        fn long_position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<pallet_lending::views::LongPositionView<AccountId, BlockNumber>> {
            Lending::long_position_view(&coldkey, netuid)
        }

        fn longs_of(
            coldkey: AccountId,
        ) -> Vec<pallet_lending::views::LongPositionView<AccountId, BlockNumber>> {
            Lending::longs_of(&coldkey)
        }

        fn quote_open_long(
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
        ) -> Result<pallet_lending::views::LongOpenQuote, sp_runtime::DispatchError> {
            Lending::quote_open_long(netuid, lifted_tao, collateral_alpha)
        }

        fn quote_close_long(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<pallet_lending::views::LongCloseQuote, sp_runtime::DispatchError> {
            Lending::quote_close_long(&coldkey, netuid)
        }

        fn buy_long_position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<pallet_lending::views::LongPositionView<AccountId, BlockNumber>> {
            Lending::buy_long_position_view(&coldkey, netuid)
        }

        fn buy_longs_of(
            coldkey: AccountId,
        ) -> Vec<pallet_lending::views::LongPositionView<AccountId, BlockNumber>> {
            Lending::buy_longs_of(&coldkey)
        }

        fn quote_open_buy_long(
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
        ) -> Result<pallet_lending::views::BuyLongOpenQuote, sp_runtime::DispatchError> {
            Lending::quote_open_buy_long(netuid, lifted_tao, collateral_alpha)
        }

        fn quote_close_buy_long(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<pallet_lending::views::BuyLongCloseQuote, sp_runtime::DispatchError> {
            Lending::quote_close_buy_long(&coldkey, netuid)
        }
    }

    impl pallet_subtensor_swap_runtime_api::SwapRuntimeApi<Block> for Runtime {
        fn current_alpha_price(netuid: NetUid) -> u64 {
            pallet_subtensor_swap::Pallet::<Runtime>::current_price(netuid.into())
                .saturating_mul(U64F64::from_num(1_000_000_000))
                .saturating_to_num()
        }

        fn current_alpha_price_all() -> Vec<SubnetPrice> {
            pallet_subtensor::Pallet::<Runtime>::get_all_reportable_subnet_netuids()
                .into_iter()
                .map(|netuid| {
                    SubnetPrice {
                        netuid,
                        price: Self::current_alpha_price(netuid),
                    }
                })
                .collect()
        }

        fn sim_swap_tao_for_alpha(netuid: NetUid, tao: TaoBalance) -> SimSwapResult {
            let price = pallet_subtensor_swap::Pallet::<Runtime>::current_price(netuid.into());
            let tao_u64: u64 = tao.into();
            let no_slippage_alpha = U64F64::saturating_from_num(tao_u64).safe_div(price).saturating_to_num::<u64>();
            let order = pallet_subtensor::GetAlphaForTao::<Runtime>::with_amount(tao);
            // fee_to_block_author is included in sr.fee_paid, so it is absent in this calculation
            pallet_subtensor_swap::Pallet::<Runtime>::sim_swap(
                netuid.into(),
                order,
            )
            .map_or_else(
                |_| SimSwapResult {
                    tao_amount:   0.into(),
                    alpha_amount: 0.into(),
                    tao_fee:      0.into(),
                    alpha_fee:    0.into(),
                    tao_slippage: 0.into(),
                    alpha_slippage: 0.into(),
                },
                |sr| SimSwapResult {
                    tao_amount:   sr.amount_paid_in.into(),
                    alpha_amount: sr.amount_paid_out.into(),
                    tao_fee:      sr.fee_paid.into(),
                    alpha_fee:    0.into(),
                    tao_slippage: 0.into(),
                    alpha_slippage: no_slippage_alpha.saturating_sub(sr.amount_paid_out.into()).into(),
                },
            )
        }

        fn sim_swap_alpha_for_tao(netuid: NetUid, alpha: AlphaBalance) -> SimSwapResult {
            let price = pallet_subtensor_swap::Pallet::<Runtime>::current_price(netuid.into());
            let alpha_u64: u64 = alpha.into();
            let no_slippage_tao = U64F64::saturating_from_num(alpha_u64).saturating_mul(price).saturating_to_num::<u64>();
            let order = pallet_subtensor::GetTaoForAlpha::<Runtime>::with_amount(alpha);
            // fee_to_block_author is included in sr.fee_paid, so it is absent in this calculation
            pallet_subtensor_swap::Pallet::<Runtime>::sim_swap(
                netuid.into(),
                order,
            )
            .map_or_else(
                |_| SimSwapResult {
                    tao_amount:   0.into(),
                    alpha_amount: 0.into(),
                    tao_fee:      0.into(),
                    alpha_fee:    0.into(),
                    tao_slippage: 0.into(),
                    alpha_slippage: 0.into(),
                },
                |sr| SimSwapResult {
                    tao_amount:   sr.amount_paid_out.into(),
                    alpha_amount: sr.amount_paid_in.into(),
                    tao_fee:      0.into(),
                    alpha_fee:    sr.fee_paid.into(),
                    tao_slippage: no_slippage_tao.saturating_sub(sr.amount_paid_out.into()).into(),
                    alpha_slippage: 0.into(),
                },
            )
        }
    }

    #[api_version(2)]
    impl stp_shield::ShieldApi<Block> for Runtime {
        fn try_decode_shielded_tx(uxt: <Block as BlockT>::Extrinsic) -> Option<ShieldedTransaction> {
            hashed_extrinsic::shielded_transaction(uxt)
        }

        fn is_shielded_using_current_key(key_hash: &[u8; 16]) -> bool {
            MevShield::is_shielded_using_current_key(key_hash)
        }

        fn try_unshield_tx(dec_key_bytes: Vec<u8>, shielded_tx: ShieldedTransaction) -> Option<<Block as BlockT>::Extrinsic> {
            MevShield::try_unshield_tx::<Block>(dec_key_bytes, shielded_tx)
                .filter(hashed_extrinsic::is_unshieldable_tx)
        }

        fn carrier_dispatched(uxt: <Block as BlockT>::Extrinsic) -> bool {
            hashed_extrinsic::carrier_dispatched(uxt)
        }
    }
}

#[test]
fn check_whitelist() {
    use crate::*;
    use frame_support::traits::WhitelistedStorageKeys;
    use sp_core::hexdisplay::HexDisplay;
    use std::collections::HashSet;
    let whitelist: HashSet<String> = AllPalletsWithSystem::whitelisted_storage_keys()
        .iter()
        .map(|e| HexDisplay::from(&e.key).to_string())
        .collect();

    // Block Number
    assert!(whitelist.contains("26aa394eea5630e07c48ae0c9558cef702a5c1b19ab7a04f536c519aca4983ac"));
    // Total Issuance
    assert!(whitelist.contains("c2261276cc9d1f8598ea4b6a74b15c2f57c875e4cff74148e4628f264b974c80"));
    // Execution Phase
    assert!(whitelist.contains("26aa394eea5630e07c48ae0c9558cef7ff553b5a9862a516939d82b3d3d8661a"));
    // Event Count
    assert!(whitelist.contains("26aa394eea5630e07c48ae0c9558cef70a98fdbe9ce6c55837576c60c7af3850"));
    // System Events
    assert!(whitelist.contains("26aa394eea5630e07c48ae0c9558cef780d41e5e16056765bc8461851072c9d7"));
}

#[test]
fn test_into_substrate_balance_valid() {
    // Valid conversion within u64 range
    let evm_balance: EvmBalance = 1_000_000_000_000_000_000u128.into(); // 1 TAO in EVM
    let expected_substrate_balance: SubstrateBalance = 1_000_000_000u128.into(); // 1 TAO in Substrate

    let result = SubtensorEvmBalanceConverter::into_substrate_balance(evm_balance);
    assert_eq!(result, Some(expected_substrate_balance));
}

#[test]
fn test_into_substrate_balance_large_value() {
    // Maximum valid balance for u64
    let evm_balance = EvmBalance::new(U256::from(u64::MAX) * U256::from(EVM_TO_SUBSTRATE_DECIMALS)); // Max u64 TAO in EVM
    let expected_substrate_balance = SubstrateBalance::new(U256::from(u64::MAX));

    let result = SubtensorEvmBalanceConverter::into_substrate_balance(evm_balance);
    assert_eq!(result, Some(expected_substrate_balance));
}

#[test]
fn test_into_substrate_balance_exceeds_u64() {
    // EVM balance that exceeds u64 after conversion
    let evm_balance = EvmBalance::new(
        (U256::from(u64::MAX) + U256::from(1)) * U256::from(EVM_TO_SUBSTRATE_DECIMALS),
    );

    let result = SubtensorEvmBalanceConverter::into_substrate_balance(evm_balance);
    assert_eq!(result, None); // Exceeds u64, should return None
}

#[test]
fn test_into_substrate_balance_precision_loss() {
    // EVM balance with precision loss
    let evm_balance = EvmBalance::new(U256::from(1_000_000_000_123_456_789u128)); // 1 TAO + extra precision in EVM
    let expected_substrate_balance = SubstrateBalance::new(U256::from(1_000_000_000u128)); // Truncated to 1 TAO in Substrate

    let result = SubtensorEvmBalanceConverter::into_substrate_balance(evm_balance);
    assert_eq!(result, Some(expected_substrate_balance));
}

#[test]
fn test_into_substrate_balance_zero_value() {
    // Zero balance should convert to zero
    let evm_balance = EvmBalance::new(U256::from(0));
    let expected_substrate_balance = SubstrateBalance::new(U256::from(0));

    let result = SubtensorEvmBalanceConverter::into_substrate_balance(evm_balance);
    assert_eq!(result, Some(expected_substrate_balance));
}

#[test]
fn test_into_evm_balance_valid() {
    // Valid conversion from Substrate to EVM
    let substrate_balance: SubstrateBalance = 1_000_000_000u128.into(); // 1 TAO in Substrate
    let expected_evm_balance = EvmBalance::new(U256::from(1_000_000_000_000_000_000u128)); // 1 TAO in EVM

    let result = SubtensorEvmBalanceConverter::into_evm_balance(substrate_balance);
    assert_eq!(result, Some(expected_evm_balance));
}

#[test]
fn test_into_evm_balance_overflow() {
    // Substrate balance larger than u64::MAX but valid within U256
    let substrate_balance = SubstrateBalance::new(U256::from(u64::MAX) + U256::from(1)); // Large balance
    let expected_evm_balance =
        EvmBalance::new(substrate_balance.into_u256() * U256::from(EVM_TO_SUBSTRATE_DECIMALS));

    let result = SubtensorEvmBalanceConverter::into_evm_balance(substrate_balance);
    assert_eq!(result, Some(expected_evm_balance)); // Should return the scaled value
}

#[cfg(test)]
mod evm_mapping_meter_tests;
