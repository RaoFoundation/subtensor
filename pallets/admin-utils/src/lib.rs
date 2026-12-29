#![cfg_attr(not(feature = "std"), no_std)]
#![recursion_limit = "256"]

// extern crate alloc;

use frame_system::pallet_prelude::BlockNumberFor;
pub use pallet::*;
// - we could replace it with Vec<(AuthorityId, u64)>, but we would need
//   `sp_consensus_grandpa` for `AuthorityId` anyway
// - we could use a type parameter for `AuthorityId`, but there is
//   no sense for this as GRANDPA's `AuthorityId` is not a parameter -- it's always the same
use sp_consensus_grandpa::AuthorityList;
use sp_runtime::{DispatchResult, Vec, traits::Member};

/// Authority metadata needed by the explicit PQ registration and rotation flow.
pub trait PqAuthority {
    /// Scheme tag, absent for a raw 32-byte legacy authority.
    fn scheme(&self) -> Option<subtensor_pq_consensus::ConsensusSchemeId>;
    /// Legacy account bytes, absent for a PQ authority.
    fn legacy_bytes(&self) -> Option<&[u8; 32]>;
    /// Raw, scheme-untagged public key material.
    fn raw_public_bytes(&self) -> &[u8];
    /// Canonical SCALE authority encoding.
    fn to_raw_vec(&self) -> Vec<u8>;
}

impl PqAuthority for subtensor_pq_consensus::PqAuthorityId {
    fn scheme(&self) -> Option<subtensor_pq_consensus::ConsensusSchemeId> {
        subtensor_pq_consensus::PqAuthorityId::scheme(self)
    }
    fn legacy_bytes(&self) -> Option<&[u8; 32]> {
        subtensor_pq_consensus::PqAuthorityId::legacy_bytes(self)
    }
    fn raw_public_bytes(&self) -> &[u8] {
        subtensor_pq_consensus::PqAuthorityId::raw_public_bytes(self)
    }
    fn to_raw_vec(&self) -> Vec<u8> {
        subtensor_pq_consensus::PqAuthorityId::to_raw_vec(self)
    }
}

pub use sp_consensus_aura::Slot;
pub use sp_consensus_grandpa::SetId;

/// Maximum encoded size of an SLH-DSA-SHAKE-128s proof of possession.
pub const PQ_POP_SIGNATURE_LEN: u32 = 7_856;

/// A validated PQ authority staged for consolidated activation.
#[derive(
    codec::Encode,
    codec::Decode,
    codec::DecodeWithMemTracking,
    scale_info::TypeInfo,
    Clone,
    PartialEq,
    Eq,
    Debug,
    codec::MaxEncodedLen,
)]
#[scale_info(skip_type_params(T))]
pub struct PqAuthorityRegistration<T: Config> {
    /// Economic account receiving author attribution once enacted.
    pub account: T::AccountId,
    /// Aura public key, also used for author-account attribution.
    pub aura: <T as pallet::Config>::AuthorityId,
    /// GRANDPA public key.
    pub grandpa: sp_consensus_grandpa::AuthorityId,
}

mod benchmarking;
pub mod weights;
pub use weights::WeightInfo;

/// Access to the wallet pallet's shared registration reserve without coupling account types.
pub trait RegistrationDepositInterface:
    frame_support::traits::Get<subtensor_runtime_common::TaoBalance>
{
    /// Set the reserve charged for future registrations.
    fn set(value: subtensor_runtime_common::TaoBalance);
}

#[cfg(test)]
pub(crate) mod tests;

#[deny(missing_docs)]
#[frame_support::pallet]
#[allow(clippy::expect_used)]
pub mod pallet {
    use super::weights::WeightInfo;
    use super::*;
    use frame_support::pallet_prelude::*;
    use frame_support::traits::tokens::Balance;
    use frame_support::{dispatch::DispatchResult, pallet_prelude::StorageMap};
    use frame_system::pallet_prelude::*;
    use pallet_evm_chain_id::{self, ChainId};
    use pallet_subtensor::{
        ConsensusMode, EpochConsensus, MAX_BONDS_MOVING_AVERAGE,
        utils::rate_limiting::{Hyperparameter, TransactionType},
    };
    use sp_runtime::traits::{CheckedAdd, CheckedMul, Zero};
    use sp_runtime::{BoundedVec, PerU16};
    use substrate_fixed::types::{I64F64, I96F32, U64F64};
    use subtensor_runtime_common::{MechId, NetUid, TaoBalance, Token};

    /// The main data structure of the module.
    #[pallet::pallet]
    #[pallet::without_storage_info]
    pub struct Pallet<T>(_);

    /// Enables hashed account registration and authorization.
    /// Existing account records and authority protections survive disabling.
    #[pallet::storage]
    pub type HashedAccountsEnabled<T: Config> = StorageValue<_, bool, ValueQuery>;

    /// First Aura slot whose seals must be SLH-DSA-SHAKE-128s.
    #[pallet::storage]
    #[pallet::getter(fn pq_aura_from_slot)]
    pub type PqAuraFromSlot<T: Config> = StorageValue<_, Slot, OptionQuery>;

    /// First GRANDPA authority set whose signatures must be SLH-DSA-SHAKE-128s.
    #[pallet::storage]
    #[pallet::getter(fn pq_grandpa_from_set_id)]
    pub type PqGrandpaFromSetId<T: Config> = StorageValue<_, SetId, OptionQuery>;

    /// Explicit economic account associated with an Aura authority.
    #[pallet::storage]
    pub type AuthorityAccount<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        <T as pallet::Config>::AuthorityId,
        T::AccountId,
        OptionQuery,
    >;

    #[pallet::genesis_config]
    #[derive(frame_support::DefaultNoBound)]
    pub struct GenesisConfig<T: Config> {
        /// First Aura slot requiring PQ seals; absent preserves legacy consensus.
        pub pq_aura_from_slot: Option<Slot>,
        /// First GRANDPA authority set requiring PQ signatures.
        pub pq_grandpa_from_set_id: Option<SetId>,
        /// Economic account mapped to each Aura authority at genesis.
        pub authority_account: Vec<(<T as pallet::Config>::AuthorityId, T::AccountId)>,
    }

    #[pallet::genesis_build]
    impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
        fn build(&self) {
            PqAuraFromSlot::<T>::set(self.pq_aura_from_slot);
            PqGrandpaFromSetId::<T>::set(self.pq_grandpa_from_set_id);
            for (authority, account) in &self.authority_account {
                AuthorityAccount::<T>::insert(authority, account);
            }
        }
    }

    /// PQ authority pairs staged by PoP-checked registration.
    #[pallet::storage]
    pub type PqAuthorityRegistrations<T: Config> =
        StorageValue<_, BoundedVec<PqAuthorityRegistration<T>, T::MaxAuthorities>, ValueQuery>;

    /// Activation boundaries before the pending rotation, restored independently on cancellation.
    #[pallet::storage]
    pub type PqPreviousActivation<T: Config> =
        StorageValue<_, (Option<Slot>, Option<SetId>), OptionQuery>;

    /// Staged Aura authority-to-account mappings waiting to commit at `enact_slot`.
    #[pallet::storage]
    pub type PendingAuraAccounts<T: Config> = StorageValue<
        _,
        (
            Slot,
            BoundedVec<(<T as pallet::Config>::AuthorityId, T::AccountId), T::MaxAuthorities>,
        ),
        OptionQuery,
    >;

    /// Pending non-forced PQ GRANDPA rotation waiting to signal with `delay == 0` at `enact_at`.
    /// Tuple fields: `(enact_at, next_authorities, is_initial_pq)`.
    #[pallet::storage]
    pub type PendingGrandpaRotation<T: Config> =
        StorageValue<_, (BlockNumberFor<T>, AuthorityList, bool), OptionQuery>;

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_initialize(n: BlockNumberFor<T>) -> Weight {
            let mut reads = 2u64;
            let mut writes = 0u64;
            let mut enacted = false;
            let mut aura_waiting = false;

            if let Some((enact_slot, accounts)) = PendingAuraAccounts::<T>::get() {
                reads = reads.saturating_add(1);
                if T::Aura::current_slot() >= enact_slot {
                    for (aura, account) in &accounts {
                        AuthorityAccount::<T>::insert(aura, account);
                        writes = writes.saturating_add(1);
                    }
                    PendingAuraAccounts::<T>::kill();
                    writes = writes.saturating_add(1);
                    enacted = true;
                } else {
                    aura_waiting = true;
                }
            }

            if let Some((enact_at, grandpa, _is_initial_pq)) = PendingGrandpaRotation::<T>::get()
                && n >= enact_at
                && !aura_waiting
            {
                reads = reads.saturating_add(2);
                if let Err(err) = T::Grandpa::schedule_change(grandpa, Zero::zero(), None) {
                    log::error!(
                        target: "pallet-admin-utils",
                        "Failed to signal pending PQ GRANDPA rotation at block {n:?}: {err:?}"
                    );
                } else {
                    PendingGrandpaRotation::<T>::kill();
                    writes = writes.saturating_add(2);
                    enacted = true;
                }
            }

            if enacted {
                reads = reads.saturating_add(1);
                if !PendingGrandpaRotation::<T>::exists() {
                    PqPreviousActivation::<T>::kill();
                    writes = writes.saturating_add(1);
                }
            }

            T::DbWeight::get().reads_writes(reads, writes)
        }
    }

    impl<T: Config> Pallet<T> {
        // Leave at least one intervening slot in which governance can cancel.
        fn ensure_aura_lead_time(current: Slot, activation: Slot) -> DispatchResult {
            ensure!(
                u64::from(activation).saturating_sub(u64::from(current)) >= 2,
                Error::<T>::PqAuraSlotNotInFuture
            );
            Ok(())
        }

        fn has_pending_pq_rotation() -> bool {
            PendingAuraAccounts::<T>::exists()
                || PendingGrandpaRotation::<T>::exists()
                || T::Aura::pending_authorities().is_some()
                || T::Grandpa::has_pending_change()
        }

        fn ensure_distinct_consensus_roles(
            aura: &[<T as Config>::AuthorityId],
            grandpa: &AuthorityList,
        ) -> DispatchResult {
            for author in aura.iter().filter(|key| key.scheme().is_some()) {
                ensure!(
                    !grandpa.iter().any(|(voter, _)| {
                        author.scheme() == voter.scheme()
                            && author.raw_public_bytes() == voter.raw_public_bytes()
                    }),
                    Error::<T>::DuplicatePqAuthority
                );
            }
            Ok(())
        }

        fn verify_pq_pop(
            account: &T::AccountId,
            authority: &impl PqAuthority,
            proof: &[u8],
        ) -> bool {
            let Some(scheme) = authority.scheme() else {
                return false;
            };
            let raw_public = authority.raw_public_bytes();
            if raw_public.len() != scheme.public_len() {
                return false;
            }
            let message = subtensor_pq_consensus::pop_message(&account.encode(), raw_public);
            scheme.verify(
                raw_public,
                &message,
                subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                proof,
            )
        }

        #[allow(clippy::type_complexity)]
        fn prepare_pq_set(
            registrations: &BoundedVec<PqAuthorityRegistration<T>, T::MaxAuthorities>,
            expected_authorities: &BoundedVec<
                (
                    T::AccountId,
                    <T as pallet::Config>::AuthorityId,
                    sp_consensus_grandpa::AuthorityId,
                ),
                T::MaxAuthorities,
            >,
        ) -> Result<
            (
                BoundedVec<<T as pallet::Config>::AuthorityId, T::MaxAuthorities>,
                BoundedVec<(<T as pallet::Config>::AuthorityId, T::AccountId), T::MaxAuthorities>,
                AuthorityList,
            ),
            DispatchError,
        > {
            ensure!(
                !expected_authorities.is_empty()
                    && registrations.len() == expected_authorities.len(),
                Error::<T>::IncompletePqAuthoritySet
            );
            let mut ordered: Vec<&PqAuthorityRegistration<T>> =
                Vec::with_capacity(expected_authorities.len());
            for (account, aura, grandpa) in expected_authorities.iter() {
                let matched = registrations
                    .iter()
                    .find(|entry| {
                        &entry.account == account
                            && &entry.aura == aura
                            && &entry.grandpa == grandpa
                    })
                    .ok_or(Error::<T>::IncompletePqAuthoritySet)?;
                ordered.push(matched);
            }
            for (i, entry) in ordered.iter().enumerate() {
                ensure!(
                    entry.aura.scheme().is_some()
                        && entry.grandpa.scheme() == entry.aura.scheme()
                        && entry.aura.raw_public_bytes() != entry.grandpa.raw_public_bytes(),
                    Error::<T>::IncompletePqAuthoritySet
                );
                ensure!(
                    !ordered.iter().take(i).any(|prev| {
                        prev.aura == entry.aura
                            || prev.grandpa == entry.grandpa
                            || prev.account == entry.account
                            || prev.aura.to_raw_vec() == entry.grandpa.to_raw_vec()
                            || prev.grandpa.to_raw_vec() == entry.aura.to_raw_vec()
                    }),
                    Error::<T>::DuplicatePqAuthority
                );
            }
            let next_aura: BoundedVec<<T as pallet::Config>::AuthorityId, T::MaxAuthorities> =
                ordered
                    .iter()
                    .map(|entry| entry.aura.clone())
                    .collect::<Vec<_>>()
                    .try_into()
                    .map_err(|_| Error::<T>::IncompletePqAuthoritySet)?;
            let staged_accounts: BoundedVec<
                (<T as pallet::Config>::AuthorityId, T::AccountId),
                T::MaxAuthorities,
            > = ordered
                .iter()
                .map(|entry| (entry.aura.clone(), entry.account.clone()))
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| Error::<T>::IncompletePqAuthoritySet)?;
            let grandpa: AuthorityList = ordered
                .iter()
                .map(|entry| (entry.grandpa.clone(), 1))
                .collect();
            // The two consensus engines may enact their handoffs at different times.
            Self::ensure_distinct_consensus_roles(&next_aura, &T::Grandpa::authorities())?;
            Self::ensure_distinct_consensus_roles(&T::Aura::authorities(), &grandpa)?;
            Ok((next_aura, staged_accounts, grandpa))
        }

        /// Resolve an Aura authority to its explicit account after activation.
        /// Pending account updates take effect starting at `enact_slot`; raw Aura
        /// bytes are accepted only strictly before `PqAuraFromSlot`.
        pub fn resolve_authority_account(
            authority: &<T as pallet::Config>::AuthorityId,
            slot: Option<Slot>,
        ) -> Option<T::AccountId> {
            if let Some((enact_slot, pending)) = PendingAuraAccounts::<T>::get()
                && slot.is_some_and(|s| s >= enact_slot)
                && let Some((_, account)) = pending.iter().find(|(id, _)| id == authority)
            {
                return Some(account.clone());
            }
            let pq_active =
                PqAuraFromSlot::<T>::get().is_some_and(|from| slot.is_none_or(|slot| slot >= from));
            if pq_active {
                if let Some(account) = AuthorityAccount::<T>::get(authority) {
                    return Some(account);
                }
                // Classical authors retain their original payment account while
                // they still hold a slot in a mixed roster.
                if authority.legacy_bytes().is_none() || !T::Aura::authorities().contains(authority)
                {
                    return None;
                }
            }
            if let Some(account) = AuthorityAccount::<T>::get(authority) {
                return Some(account);
            }
            let raw: [u8; 32] = (*authority.legacy_bytes()?).into();
            let account = sp_runtime::AccountId32::new(raw);
            T::AccountId::decode(&mut account.encode().as_slice()).ok()
        }

        /// Whether the supplied slot requires PQ Aura seals.
        pub fn pq_aura_required(slot: Slot) -> bool {
            PqAuraFromSlot::<T>::get().is_some_and(|from| slot >= from)
        }
    }

    /// Configure the pallet by specifying the parameters and types on which it depends.
    #[pallet::config]
    pub trait Config:
        frame_system::Config
        + pallet_subtensor::pallet::Config
        + pallet_evm_chain_id::pallet::Config
        + subtensor_transaction_fee::transaction_fee_parameters::Config
        + pallet_subtensor_swap::Config
        + pallet_transaction_payment::Config
    {
        /// Implementation of the AuraInterface
        type Aura: crate::AuraInterface<<Self as Config>::AuthorityId, Self::MaxAuthorities>;

        /// Implementation of [`GrandpaInterface`]
        type Grandpa: crate::GrandpaInterface<Self>;

        /// The identifier type for an authority.
        type AuthorityId: Member
            + Parameter
            + PqAuthority
            + From<[u8; 32]>
            + MaybeSerializeDeserialize
            + MaxEncodedLen;

        /// The maximum number of authorities that the pallet can hold.
        type MaxAuthorities: Get<u32>;

        /// Unit of assets
        type Balance: Balance;

        /// Weight information for extrinsics in this pallet.
        type WeightInfo: WeightInfo;

        /// Access to the wallet pallet's registration reserve.
        type RegistrationDeposit: crate::RegistrationDepositInterface;
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// Event emitted when a precompile operation is updated.
        PrecompileUpdated {
            /// The type of precompile operation being updated.
            precompile_id: PrecompileEnum,
            /// Indicates if the precompile operation is enabled or not.
            enabled: bool,
        },
        /// Event emitted when the Yuma3 enable is toggled.
        Yuma3EnableToggled {
            /// The network identifier.
            netuid: NetUid,
            /// Indicates if the Yuma3 enable was enabled or disabled.
            enabled: bool,
        },
        /// Event emitted when Bonds Reset is toggled.
        BondsResetToggled {
            /// The network identifier.
            netuid: NetUid,
            /// Indicates if the Bonds Reset was enabled or disabled.
            enabled: bool,
        },
        /// Event emitted when the burn half-life parameter is set for a subnet.
        BurnHalfLifeSet {
            /// The network identifier.
            netuid: NetUid,
            /// The new burn half-life value.
            burn_half_life: u16,
        },
        /// Event emitted when the burn increase multiplier is set for a subnet.
        BurnIncreaseMultSet {
            /// The network identifier.
            netuid: NetUid,
            /// The new burn increase multiplier.
            burn_increase_mult: U64F64,
        },

        /// Pool-side subnet emission injections and chain buys were enabled or disabled.
        SubnetEmissionEnabledSet {
            /// The network identifier.
            netuid: NetUid,
            /// Whether pool-side emission injections and chain buys are enabled.
            enabled: bool,
        },

        /// Event emitted when the miner collateral lock share is set for a subnet.
        CollateralLockShareSet {
            /// The network identifier.
            netuid: NetUid,
            /// The new lock share, normalized so `u16::MAX` = 100%.
            lock_share: u16,
        },

        /// Event emitted when the miner collateral drain ratio is set for a subnet.
        CollateralDrainRatioSet {
            /// The network identifier.
            netuid: NetUid,
            /// The new drain ratio (alpha released per alpha of emission earned).
            drain_ratio: U64F64,
        },

        /// The basket concentration cap (`BasketConcentrationCap`) was set.
        BasketConcentrationCapSet {
            /// Max u16-normalized share of fund NAV one holding may reach through a
            /// `swap_basket` buy (`u16::MAX` = 100%).
            cap: u16,
        },

        /// Validator basket trading (`swap_basket`) was enabled or disabled network-wide.
        BasketTradingToggled {
            /// Whether validators can now rebalance their baskets.
            enabled: bool,
        },

        /// Basket trading was frozen or unfrozen for one validator hotkey.
        BasketTradingFrozenSet {
            /// Validator hotkey whose fund is affected.
            hotkey: T::AccountId,
            /// Whether `swap_basket` is now refused for this hotkey.
            frozen: bool,
        },

        /// The basket daily turnover budget (`BasketDailyTurnoverCap`) was set.
        BasketDailyTurnoverCapSet {
            /// Turnover bucket capacity as a u16-normalized share of fund NAV
            /// (`u16::MAX` = 100%).
            cap: u16,
        },

        /// The basket liquidity cap (`BasketLiquidityCap`) was set.
        BasketLiquidityCapSet {
            /// Max u16-normalized share of a subnet's alpha reserve a fund may hold on that
            /// subnet after a `swap_basket` buy (`u16::MAX` = 100%).
            cap: u16,
        },

        /// The root-claim dust floors were set (`BasketClaimRowDustCapTao`,
        /// `BasketClaimRowDustBps`, `BasketClaimSliceDustTao`, `BasketClaimForfeitCapTao`).
        BasketClaimDustSet {
            /// Cap, in rao, of the row floor `min(cap, bps × anchored NAV)` (`0` = row skip off).
            row_cap_rao: u64,
            /// Relative row floor in basis points of the fund's anchored NAV (`0` = row skip off).
            row_bps: u16,
            /// Rao value below which a claim leaves its own slice of a row unsold (`0` = off).
            slice_rao: u64,
            /// Largest slice, in rao, either rule may leave unsold (`0` = every skip off).
            forfeit_cap_rao: u64,
        },
        /// The minimum basket trade value was set.
        BasketMinTradeTaoSet {
            /// Minimum TAO value through each trade leg, in rao.
            min_trade_rao: u64,
        },
        /// Hashed account registration and authorization were toggled.
        HashedAccountsToggled {
            /// Whether registration and authorization are enabled.
            enabled: bool,
        },
        /// The TAO/USD price oracle was set.
        TaoUsdPriceOracleSet {
            /// The new oracle; `None` removes it.
            oracle: Option<T::AccountId>,
        },
        /// Gamma minting was enabled or disabled on a subnet.
        SubnetGammaEnabledSet {
            /// The network identifier.
            netuid: NetUid,
            /// Whether gamma minting is enabled on it.
            enabled: bool,
        },
        /// Gamma minting was enabled or disabled network-wide.
        GammaEnabledSet {
            /// Whether gamma minting is enabled.
            enabled: bool,
        },
        /// The permanent reserve required for future account registrations was set.
        HashedAccountRegistrationDepositSet {
            /// The new reserve amount, in rao; zero disables the reserve.
            value: TaoBalance,
        },
        /// A subnet was whitelisted for gamma emission or removed from the whitelist.
        SubnetGammaEmissionWhitelistedSet {
            /// The network identifier.
            netuid: NetUid,
            /// Whether subnets may give it gamma shares.
            whitelisted: bool,
        },

        /// The basket trade band (`BasketTradeMaxSlippageBps`) was set.
        BasketTradeMaxSlippageBpsSet {
            /// Maximum deviation from the selected price reference, in basis points.
            bps: u16,
        },

        /// The basket turnover-bucket refill period (`BasketTradeRefillBlocks`) was set.
        BasketTradeRefillBlocksSet {
            /// Blocks for an empty turnover bucket to refill completely.
            blocks: u64,
        },

        /// The basket trade price reference (`BasketTradePriceReference`) was set.
        BasketTradePriceReferenceSet {
            /// Price reference used to bound basket trade legs.
            reference: pallet_subtensor::BasketTradePriceReference,
        },

        /// The subnet emission weight vector owner rate limit was set.
        SubnetEmissionWeightsRateLimitSet {
            /// Blocks an owner must wait between updates to a subnet's emission weights.
            rate_limit: u64,
        },
        /// A PQ authority pair was staged with verified proofs of possession.
        PqAuthorityRegistered {
            /// Economic account receiving author attribution.
            account: T::AccountId,
            /// PQ Aura key.
            aura: <T as pallet::Config>::AuthorityId,
            /// PQ GRANDPA key.
            grandpa: sp_consensus_grandpa::AuthorityId,
        },
        /// PQ Aura and GRANDPA activation was scheduled.
        PqConsensusActivated {
            /// First PQ Aura slot.
            aura_from_slot: Slot,
            /// First PQ GRANDPA set ID.
            grandpa_from_set_id: SetId,
            /// Block at which the GRANDPA change will be signaled.
            grandpa_change_delay: BlockNumberFor<T>,
        },
        /// Pending PQ activation was reversed before enactment or GRANDPA signaling.
        PqConsensusActivationCancelled,
        /// Forced PQ Aura and GRANDPA consensus recovery was scheduled.
        PqConsensusForceActivated {
            /// First Aura slot for the forced authority set.
            aura_from_slot: Slot,
            /// GRANDPA set ID that will enact the forced authority set.
            grandpa_from_set_id: SetId,
            /// Delay in blocks before the forced GRANDPA change enacts.
            grandpa_change_delay: BlockNumberFor<T>,
            /// Median last finalized block passed to GRANDPA forced change.
            median_last_finalized: BlockNumberFor<T>,
        },
        /// All staged PQ authority registrations were cleared.
        PqAuthorityRegistrationsCleared,
        /// A single staged PQ authority registration was removed.
        PqAuthorityRemoved {
            /// Aura key of the removed staged authority.
            aura: <T as pallet::Config>::AuthorityId,
        },
        /// A channel commitment burn setting was changed by its owner or root.
        CommitBurnConfigSet {
            /// Subnet whose channel configuration changed.
            netuid: NetUid,
            /// Mechanism within that subnet.
            mecid: MechId,
            /// Channel within that mechanism.
            channel: u8,
        },
        /// Credited-flow decay time constant changed.
        FlowDecayRateSet {
            /// Blocks per decay period.
            blocks: u64,
        },
        /// Changed the liquid purchase maturity period in blocks.
        FlowMaturityRateSet {
            /// New setting.
            value: u64,
        },
        /// Changed the scale of the surviving opening debit eligible for cover.
        FlowCoverCapBpsSet {
            /// New setting.
            value: u64,
        },
        /// Changed the minimum interest duration in blocks on voluntary short close.
        FlowShortMinHoldSet {
            /// New setting.
            value: u64,
        },
        /// Changed the weight of pending short covers against open interest.
        FlowPendingCoverBpsSet {
            /// New setting.
            value: u64,
        },
        /// Changed the bonus for gamma, registration burns, alpha burns and recycling in basis points.
        FlowBurnBonusBpsSet {
            /// New setting.
            value: u64,
        },
        /// Changed the temperature of the flow gate.
        FlowGateTemperatureSet {
            /// Temperature in ranks.
            value: U64F64,
        },
        /// Changed the maturity discount strength on emission EMA prices.
        FlowPriceMaturityLambdaSet {
            /// Discount strength lambda.
            value: U64F64,
        },
        /// Toggled the Stage-2 Hill price gate on or off.
        PriceGateEnabledSet {
            /// Whether the price gate is enabled.
            enabled: bool,
        },
        /// Changed the atomic add-stake-and-lock flow bonus in basis points.
        FlowLockBonusBpsSet {
            /// New setting.
            value: u64,
        },
        /// Changed the pool-depth emission ramp half-credit constant K (in rao TAO).
        FlowPriceLiquidityKSet {
            /// Half-credit pool depth K in rao TAO (0 disables the ramp).
            value: u64,
        },
        /// Changed the daily cap on subnet TAO emission.
        EmissionReserveCapSet {
            /// The new cap; both rates 0 turn it off.
            params: pallet_subtensor::EmissionReserveCapParams,
        },
    }

    // Errors inform users that something went wrong.
    #[pallet::error]
    pub enum Error<T> {
        /// The subnet does not exist, check the netuid parameter
        SubnetDoesNotExist,
        /// The maximum number of subnet validators must be less than the maximum number of allowed UIDs in the subnet.
        MaxValidatorsLargerThanMaxUIds,
        /// The maximum number of subnet validators must be more than the current number of UIDs already in the subnet.
        MaxAllowedUIdsLessThanCurrentUIds,
        /// The maximum value for bonds moving average is reached
        BondsMovingAverageMaxReached,
        /// Only root can set negative sigmoid steepness values
        NegativeSigmoidSteepness,
        /// Value not in allowed bounds.
        ValueNotInBounds,
        /// The minimum allowed UIDs must be less than the current number of UIDs in the subnet.
        MinAllowedUidsGreaterThanCurrentUids,
        /// The minimum allowed UIDs must be less than the maximum allowed UIDs.
        MinAllowedUidsGreaterThanMaxAllowedUids,
        /// The maximum allowed UIDs must be greater than the minimum allowed UIDs.
        MaxAllowedUidsLessThanMinAllowedUids,
        /// The maximum allowed UIDs must be less than the default maximum allowed UIDs.
        MaxAllowedUidsGreaterThanDefaultMaxAllowedUids,
        /// Bad parameter value
        InvalidValue,
        /// Operation is not permitted on the root network.
        NotPermittedOnRootSubnet,
        /// POW Registration has been deprecated
        POWRegistrationDisabled,
        /// Call is deprecated
        Deprecated,
        /// The collateral lock share exceeds the settable maximum (95% of the registration price).
        CollateralLockShareTooHigh,
        /// The collateral drain ratio must be positive and at most the settable maximum.
        CollateralDrainRatioOutOfBounds,
        /// GRANDPA changes must take effect at the end of the current block.
        GrandpaChangeDelayMustBeZero,
        /// A PQ proof of possession is malformed or invalid.
        InvalidPqProofOfPossession,
        /// The complete current Aura set must be registered before activation.
        IncompletePqAuthoritySet,
        /// Authority keys or economic accounts must be unique.
        DuplicatePqAuthority,
        /// A PQ activation is already pending or has taken effect.
        PqConsensusAlreadyActivated,
        /// An activation slot must be strictly in the future.
        PqAuraSlotNotInFuture,
        /// The GRANDPA signal must be strictly in the future.
        PqGrandpaSignalNotInFuture,
        /// A signaled or enacted consensus change cannot be cancelled or bypassed.
        PqConsensusChangeAlreadySignaled,
        /// Legacy authority mutation is forbidden while a PQ change is pending or active.
        PqConsensusAuthorityChangeForbidden,
        /// GRANDPA set ID overflow.
        PqGrandpaSetIdOverflow,
    }
    /// Enum for specifying the type of precompile operation.
    #[derive(
        Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug, Copy,
    )]
    pub enum PrecompileEnum {
        /// Enum for balance transfer precompile
        BalanceTransfer,
        /// Enum for staking precompile
        Staking,
        /// Enum for subnet precompile
        Subnet,
        /// Enum for metagraph precompile
        Metagraph,
        /// Enum for neuron precompile
        Neuron,
        /// Enum for UID lookup precompile
        UidLookup,
        /// Enum for alpha precompile
        Alpha,
        /// Enum for crowdloan precompile
        Crowdloan,
        /// Proxy precompile
        Proxy,
        /// Leasing precompile
        Leasing,
        /// Address mapping precompile
        AddressMapping,
        /// Voting power precompile
        VotingPower,
        /// Account balance precompile
        AccountBalance,
        /// Scheduler metadata precompile
        Scheduler,
        /// Drand metadata precompile
        Drand,
        /// Timestamp metadata precompile
        Timestamp,
        /// Global runtime configuration metadata precompile
        RuntimeConfiguration,
        /// Precompile lifecycle and availability registry
        PrecompileRegistry,
        /// Gamma precompile
        Gamma,
    }

    #[pallet::type_value]
    /// Default value for precompile enable
    pub fn DefaultPrecompileEnabled<T: Config>() -> bool {
        true
    }

    #[pallet::storage]
    /// Map PrecompileEnum --> enabled
    pub type PrecompileEnable<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        PrecompileEnum,
        bool,
        ValueQuery,
        DefaultPrecompileEnabled<T>,
    >;

    /// Dispatchable functions allows users to interact with the pallet and invoke state changes.
    #[pallet::call]
    impl<T: Config> Pallet<T> {
        #![deny(clippy::expect_used)]

        /// Execute an Aura rotation encoded before tagged consensus keys were introduced.
        #[pallet::call_index(0)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::swap_authorities(new_authorities.len() as u32))]
        pub fn swap_legacy_authorities(
            origin: OriginFor<T>,
            new_authorities: BoundedVec<[u8; 32], T::MaxAuthorities>,
        ) -> DispatchResult {
            Self::swap_authorities(
                origin,
                new_authorities
                    .into_iter()
                    .map(Into::into)
                    .collect::<Vec<_>>()
                    .try_into()
                    .map_err(|_| Error::<T>::InvalidValue)?,
            )
        }

        /// Execute a GRANDPA rotation encoded with the original Ed25519 authority list.
        #[pallet::call_index(59)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::schedule_grandpa_change(next_authorities.len() as u32))]
        pub fn schedule_legacy_grandpa_change(
            origin: OriginFor<T>,
            next_authorities: sp_consensus_grandpa::LegacyAuthorityList,
            in_blocks: BlockNumberFor<T>,
            forced: Option<BlockNumberFor<T>>,
        ) -> DispatchResult {
            Self::schedule_grandpa_change(
                origin,
                next_authorities
                    .into_iter()
                    .map(|(id, weight)| (id.into(), weight))
                    .collect(),
                in_blocks,
                forced,
            )
        }

        /// The extrinsic sets the new authorities for Aura consensus.
        /// It is only callable by the root account.
        /// The extrinsic will call the Aura pallet to change the authorities.
        #[pallet::call_index(138)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::swap_authorities(new_authorities.len() as u32))]
        #[frame_support::transactional]
        pub fn swap_authorities(
            origin: OriginFor<T>,
            new_authorities: BoundedVec<<T as Config>::AuthorityId, T::MaxAuthorities>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(!new_authorities.is_empty(), Error::<T>::InvalidValue);
            let current = T::Aura::authorities();
            let registrations = PqAuthorityRegistrations::<T>::get();
            let uses_pq = new_authorities.iter().any(|id| id.scheme().is_some());
            let pq_state_active_or_pending = uses_pq
                || current.iter().any(|id| id.scheme().is_some())
                || PqAuraFromSlot::<T>::exists()
                || PqGrandpaFromSetId::<T>::exists()
                || T::Grandpa::authorities()
                    .iter()
                    .any(|(id, _)| id.scheme().is_some());
            // Block immediate Aura swaps while a scheduled Aura/PQ rotation is pending,
            // or while GRANDPA has a pending change and any PQ state is active/involved.
            // Preserve pre-V500 behavior when both Aura and GRANDPA are purely classical.
            ensure!(
                !PendingAuraAccounts::<T>::exists()
                    && !PendingGrandpaRotation::<T>::exists()
                    && T::Aura::pending_authorities().is_none()
                    && (!pq_state_active_or_pending || !T::Grandpa::has_pending_change()),
                Error::<T>::PqConsensusAuthorityChangeForbidden
            );
            ensure!(
                !current.iter().any(|id| id.scheme().is_some()) || uses_pq,
                Error::<T>::PqConsensusAuthorityChangeForbidden
            );
            if !current.is_empty() && current.iter().all(|id| id.scheme().is_some()) {
                ensure!(
                    new_authorities.iter().all(|id| id.scheme().is_some()),
                    Error::<T>::PqConsensusAuthorityChangeForbidden
                );
            }
            let active_grandpa = if uses_pq {
                let authorities = T::Grandpa::authorities();
                Self::ensure_distinct_consensus_roles(&new_authorities, &authorities)?;
                authorities
            } else {
                Vec::new()
            };
            for (i, authority) in new_authorities.iter().enumerate() {
                ensure!(
                    !new_authorities.iter().take(i).any(|prev| prev == authority),
                    Error::<T>::DuplicatePqAuthority
                );
                if authority.scheme().is_some() && !current.contains(authority) {
                    ensure!(
                        registrations.iter().any(|entry| &entry.aura == authority),
                        Error::<T>::PqConsensusAuthorityChangeForbidden
                    );
                }
            }
            if uses_pq && !PqAuraFromSlot::<T>::exists() {
                let next_slot = u64::from(T::Aura::current_slot())
                    .checked_add(1)
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                PqAuraFromSlot::<T>::put(Slot::from(next_slot));
            }

            T::Aura::change_authorities(new_authorities.clone());

            // The Aura change snapshots the sealing author's payout before replacing it.
            for entry in registrations
                .iter()
                .filter(|entry| new_authorities.contains(&entry.aura))
            {
                AuthorityAccount::<T>::insert(&entry.aura, &entry.account);
            }
            if uses_pq && !registrations.is_empty() {
                let mut remaining = registrations;
                remaining.retain(|entry| {
                    !(new_authorities.contains(&entry.aura)
                        && active_grandpa.iter().any(|(id, _)| id == &entry.grandpa))
                });
                PqAuthorityRegistrations::<T>::put(remaining);
            }
            log::debug!("Aura authorities changed: {new_authorities:?}");

            // Return a successful DispatchResultWithPostInfo
            Ok(())
        }

        /// The extrinsic sets the default take for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the default take.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_default_take())]
        pub fn sudo_set_default_take(origin: OriginFor<T>, default_take: PerU16) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_max_delegate_take(default_take);
            log::debug!("DefaultTakeSet( default_take: {default_take:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the transaction rate limit for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the transaction rate limit.
        #[pallet::call_index(2)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_tx_rate_limit())]
        pub fn sudo_set_tx_rate_limit(origin: OriginFor<T>, tx_rate_limit: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tx_rate_limit(tx_rate_limit);
            log::debug!("TxRateLimitSet( tx_rate_limit: {tx_rate_limit:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the serving rate limit for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the serving rate limit.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_serving_rate_limit())]
        pub fn sudo_set_serving_rate_limit(
            origin: OriginFor<T>,
            netuid: NetUid,
            serving_rate_limit: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::ServingRateLimit.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_serving_rate_limit(netuid, serving_rate_limit);
            log::debug!("ServingRateLimitSet( serving_rate_limit: {serving_rate_limit:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::ServingRateLimit.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the minimum difficulty for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the minimum difficulty.
        #[pallet::call_index(4)]
        // The measured adjustment-alpha owner setter has the same storage shape:
        // owner, cooldown, admin window, subnet existence, one u64 write + event.
        // Budget its owner proofs and cooldown write while retaining the legacy
        // weight as a lower bound; reference benchmarking can refine this envelope.
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_difficulty()
            .max(<T as pallet::Config>::WeightInfo::sudo_set_adjustment_alpha()))]
        pub fn sudo_set_min_difficulty(
            origin: OriginFor<T>,
            netuid: NetUid,
            min_difficulty: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MinDifficulty.into()],
            )?;
            ensure!(
                !netuid.is_root() || maybe_owner.is_none(),
                Error::<T>::NotPermittedOnRootSubnet
            );
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_min_difficulty(netuid, min_difficulty);
            log::debug!(
                "MinDifficultySet( netuid: {netuid:?} min_difficulty: {min_difficulty:?} ) "
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MinDifficulty.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the maximum difficulty for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the maximum difficulty.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_difficulty())]
        pub fn sudo_set_max_difficulty(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_difficulty: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MaxDifficulty.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_max_difficulty(netuid, max_difficulty);
            log::debug!(
                "MaxDifficultySet( netuid: {netuid:?} max_difficulty: {max_difficulty:?} ) "
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MaxDifficulty.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the weights version key for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the weights version key.
        #[pallet::call_index(6)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_weights_version_key())]
        pub fn sudo_set_weights_version_key(
            origin: OriginFor<T>,
            netuid: NetUid,
            weights_version_key: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin.clone(),
                netuid,
                &[TransactionType::SetWeightsVersionKey],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[TransactionType::SetWeightsVersionKey],
            );

            pallet_subtensor::Pallet::<T>::set_weights_version_key(netuid, weights_version_key);
            log::debug!(
                "WeightsVersionKeySet( netuid: {netuid:?} weights_version_key: {weights_version_key:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the weights set rate limit for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the weights set rate limit.
        #[pallet::call_index(7)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_weights_set_rate_limit())]
        pub fn sudo_set_weights_set_rate_limit(
            origin: OriginFor<T>,
            netuid: NetUid,
            weights_set_rate_limit: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_weights_set_rate_limit(
                netuid,
                weights_set_rate_limit,
            );
            log::debug!(
                "WeightsSetRateLimitSet( netuid: {netuid:?} weights_set_rate_limit: {weights_set_rate_limit:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the adjustment interval for a subnet.
        /// It is only callable by the root account, not changeable by the subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the adjustment interval.
        #[pallet::call_index(8)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_adjustment_interval())]
        pub fn sudo_set_adjustment_interval(
            origin: OriginFor<T>,
            netuid: NetUid,
            adjustment_interval: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_adjustment_interval(netuid, adjustment_interval);
            log::debug!(
                "AdjustmentIntervalSet( netuid: {netuid:?} adjustment_interval: {adjustment_interval:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the adjustment alpha for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the adjustment alpha.
        #[pallet::call_index(9)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_adjustment_alpha())]
        pub fn sudo_set_adjustment_alpha(
            origin: OriginFor<T>,
            netuid: NetUid,
            adjustment_alpha: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::AdjustmentAlpha.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_adjustment_alpha(netuid, adjustment_alpha);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::AdjustmentAlpha.into()],
            );
            log::debug!("AdjustmentAlphaSet( adjustment_alpha: {adjustment_alpha:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the immunity period for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the immunity period.
        #[pallet::call_index(13)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_immunity_period())]
        pub fn sudo_set_immunity_period(
            origin: OriginFor<T>,
            netuid: NetUid,
            immunity_period: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::ImmunityPeriod.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            pallet_subtensor::Pallet::<T>::set_immunity_period(netuid, immunity_period);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::ImmunityPeriod.into()],
            );
            log::debug!(
                "ImmunityPeriodSet( netuid: {netuid:?} immunity_period: {immunity_period:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the minimum allowed weights for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the minimum allowed weights.
        #[pallet::call_index(14)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_allowed_weights())]
        pub fn sudo_set_min_allowed_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            min_allowed_weights: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MinAllowedWeights.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_min_allowed_weights(netuid, min_allowed_weights);
            log::debug!(
                "MinAllowedWeightSet( netuid: {netuid:?} min_allowed_weights: {min_allowed_weights:?} ) "
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MinAllowedWeights.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the maximum allowed UIDs for a subnet.
        /// It is only callable by the root account and subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the maximum allowed UIDs for a subnet.
        #[pallet::call_index(15)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_allowed_uids())]
        pub fn sudo_set_max_allowed_uids(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_allowed_uids: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MaxAllowedUids.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                max_allowed_uids >= pallet_subtensor::Pallet::<T>::get_min_allowed_uids(netuid),
                Error::<T>::MaxAllowedUidsLessThanMinAllowedUids
            );
            ensure!(
                pallet_subtensor::Pallet::<T>::get_subnetwork_n(netuid) <= max_allowed_uids,
                Error::<T>::MaxAllowedUIdsLessThanCurrentUIds
            );
            ensure!(
                max_allowed_uids
                    <= pallet_subtensor::Pallet::<T>::epoch_uid_budget(
                        pallet_subtensor::Pallet::<T>::get_epoch_consensus(netuid)
                    ),
                Error::<T>::MaxAllowedUidsGreaterThanDefaultMaxAllowedUids
            );
            // Prevent chain bloat: Require max UIDs to be limited
            let mechanism_count = pallet_subtensor::MechanismCountCurrent::<T>::get(netuid);
            pallet_subtensor::Pallet::<T>::ensure_max_uids_over_all_mechanisms(
                netuid,
                max_allowed_uids,
                mechanism_count.into(),
            )?;
            pallet_subtensor::Pallet::<T>::set_max_allowed_uids(netuid, max_allowed_uids);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MaxAllowedUids.into()],
            );
            log::debug!(
                "MaxAllowedUidsSet( netuid: {netuid:?} max_allowed_uids: {max_allowed_uids:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the kappa for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the kappa.
        #[pallet::call_index(16)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_kappa())]
        pub fn sudo_set_kappa(origin: OriginFor<T>, netuid: NetUid, kappa: u16) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_kappa(netuid, kappa);
            log::debug!("KappaSet( netuid: {netuid:?} kappa: {kappa:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the rho for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the rho.
        #[pallet::call_index(17)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_rho())]
        pub fn sudo_set_rho(origin: OriginFor<T>, netuid: NetUid, rho: u16) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::Rho.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_rho(netuid, rho);
            log::debug!("RhoSet( netuid: {netuid:?} rho: {rho:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::Rho.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the activity cutoff for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the activity cutoff.
        // #[deprecated(
        //     note = "Please use set_activity_cutoff_factor instead. This extrinsic will be removed soon."
        // )]
        #[pallet::call_index(18)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_activity_cutoff())]
        pub fn sudo_set_activity_cutoff(
            origin: OriginFor<T>,
            netuid: NetUid,
            activity_cutoff: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::ActivityCutoff.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            ensure!(
                activity_cutoff >= pallet_subtensor::MinActivityCutoff::<T>::get(),
                pallet_subtensor::Error::<T>::ActivityCutoffTooLow
            );

            pallet_subtensor::Pallet::<T>::set_activity_cutoff(netuid, activity_cutoff);
            log::debug!(
                "ActivityCutoffSet( netuid: {netuid:?} activity_cutoff: {activity_cutoff:?} ) "
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::ActivityCutoff.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the activity-cutoff factor for a subnet, in per-mille
        /// (1/1000) of the tempo: the effective cutoff in blocks is
        /// `(factor × tempo) / 1000`. Bounded to `[MinActivityCutoffFactorMilli,
        /// MaxActivityCutoffFactorMilli]`. It is callable by the subnet owner
        /// (rate-limited via `OwnerHyperparamUpdate`, respects the admin freeze
        /// window) or the root account (bypasses both). This supersedes the
        /// absolute-blocks `sudo_set_activity_cutoff`.
        #[pallet::call_index(97)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_activity_cutoff_factor())]
        pub fn sudo_set_activity_cutoff_factor(
            origin: OriginFor<T>,
            netuid: NetUid,
            factor_milli: u32,
        ) -> DispatchResult {
            pallet_subtensor::Pallet::<T>::do_set_activity_cutoff_factor(
                origin,
                netuid,
                factor_milli,
            )?;
            log::debug!(
                "ActivityCutoffFactorMilliSet( netuid: {netuid:?} factor_milli: {factor_milli:?} ) "
            );
            Ok(())
        }

        /// Enable or disable burned registration independently of PoW.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the network registration allowed.
        #[pallet::call_index(19)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_network_registration_allowed())]
        pub fn sudo_set_network_registration_allowed(
            origin: OriginFor<T>,
            netuid: NetUid,
            registration_allowed: bool,
        ) -> DispatchResult {
            // Root retains its separate burn-only administration path.
            if netuid.is_root() {
                ensure_root(origin)?;
                pallet_subtensor::Pallet::<T>::set_network_registration_allowed(
                    netuid,
                    registration_allowed,
                );
                return Ok(());
            }
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BurnRegistrationAllowed.into()],
            )?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                registration_allowed
                    || pallet_subtensor::Pallet::<T>::get_network_pow_registration_allowed(netuid),
                Error::<T>::InvalidValue
            );
            pallet_subtensor::Pallet::<T>::set_network_registration_allowed(
                netuid,
                registration_allowed,
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BurnRegistrationAllowed.into()],
            );
            log::debug!(
                "NetworkRegistrationAllowed( registration_allowed: {registration_allowed:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the network PoW registration allowed for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the network PoW registration allowed.
        #[pallet::call_index(20)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_network_pow_registration_allowed())]
        pub fn sudo_set_network_pow_registration_allowed(
            origin: OriginFor<T>,
            netuid: NetUid,
            registration_allowed: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::PowRegistrationAllowed.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            ensure!(
                registration_allowed
                    || pallet_subtensor::Pallet::<T>::get_network_registration_allowed(netuid),
                Error::<T>::InvalidValue
            );
            pallet_subtensor::Pallet::<T>::set_network_pow_registration_allowed(
                netuid,
                registration_allowed,
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::PowRegistrationAllowed.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the target registrations per interval for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the target registrations per interval.
        #[pallet::call_index(21)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_target_registrations_per_interval())]
        pub fn sudo_set_target_registrations_per_interval(
            origin: OriginFor<T>,
            netuid: NetUid,
            target_registrations_per_interval: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_target_registrations_per_interval(
                netuid,
                target_registrations_per_interval,
            );
            log::debug!(
                "RegistrationPerIntervalSet( netuid: {netuid:?} target_registrations_per_interval: {target_registrations_per_interval:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the minimum burn for a subnet.
        /// It is only callable by root and subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the minimum burn.
        #[pallet::call_index(22)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_burn())]
        pub fn sudo_set_min_burn(
            origin: OriginFor<T>,
            netuid: NetUid,
            min_burn: TaoBalance,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MinBurn.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                min_burn < T::MinBurnUpperBound::get(),
                Error::<T>::ValueNotInBounds
            );
            // Min burn must be less than max burn
            ensure!(
                min_burn < pallet_subtensor::Pallet::<T>::get_max_burn(netuid),
                Error::<T>::ValueNotInBounds
            );
            pallet_subtensor::Pallet::<T>::set_min_burn(netuid, min_burn);
            log::debug!("MinBurnSet( netuid: {netuid:?} min_burn: {min_burn:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MinBurn.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the maximum burn for a subnet.
        /// It is only callable by root and subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the maximum burn.
        #[pallet::call_index(23)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_burn())]
        pub fn sudo_set_max_burn(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_burn: TaoBalance,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MaxBurn.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                max_burn > T::MaxBurnLowerBound::get(),
                Error::<T>::ValueNotInBounds
            );
            // Max burn must be greater than min burn
            ensure!(
                max_burn > pallet_subtensor::Pallet::<T>::get_min_burn(netuid),
                Error::<T>::ValueNotInBounds
            );
            pallet_subtensor::Pallet::<T>::set_max_burn(netuid, max_burn);
            log::debug!("MaxBurnSet( netuid: {netuid:?} max_burn: {max_burn:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MaxBurn.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the difficulty for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the difficulty.
        #[pallet::call_index(24)]
        // The measured adjustment-alpha owner setter has the same storage shape:
        // owner, cooldown, admin window, subnet existence, one u64 write + event.
        // Budget its owner proofs and cooldown write while retaining the legacy
        // weight as a lower bound; reference benchmarking can refine this envelope.
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_difficulty()
            .max(<T as pallet::Config>::WeightInfo::sudo_set_adjustment_alpha()))]
        pub fn sudo_set_difficulty(
            origin: OriginFor<T>,
            netuid: NetUid,
            difficulty: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::Difficulty.into()],
            )?;
            ensure!(
                !netuid.is_root() || maybe_owner.is_none(),
                Error::<T>::NotPermittedOnRootSubnet
            );
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_difficulty(netuid, difficulty);
            log::debug!("DifficultySet( netuid: {netuid:?} difficulty: {difficulty:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::Difficulty.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the maximum allowed validators for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the maximum allowed validators.
        #[pallet::call_index(25)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_allowed_validators())]
        pub fn sudo_set_max_allowed_validators(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_allowed_validators: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                pallet_subtensor::Pallet::<T>::get_epoch_consensus(netuid)
                    != pallet_subtensor::EpochConsensus::Null
                    || max_allowed_validators == 1,
                Error::<T>::InvalidValue
            );
            ensure!(
                max_allowed_validators
                    <= pallet_subtensor::Pallet::<T>::get_max_allowed_uids(netuid),
                Error::<T>::MaxValidatorsLargerThanMaxUIds
            );

            pallet_subtensor::Pallet::<T>::set_max_allowed_validators(
                netuid,
                max_allowed_validators,
            );
            log::debug!(
                "MaxAllowedValidatorsSet( netuid: {netuid:?} max_allowed_validators: {max_allowed_validators:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the bonds moving average for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the bonds moving average.
        #[pallet::call_index(26)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_bonds_moving_average())]
        pub fn sudo_set_bonds_moving_average(
            origin: OriginFor<T>,
            netuid: NetUid,
            bonds_moving_average: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BondsMovingAverage.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            if maybe_owner.is_some() {
                ensure!(
                    bonds_moving_average <= MAX_BONDS_MOVING_AVERAGE,
                    Error::<T>::BondsMovingAverageMaxReached
                )
            }

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_bonds_moving_average(netuid, bonds_moving_average);
            log::debug!(
                "BondsMovingAverageSet( netuid: {netuid:?} bonds_moving_average: {bonds_moving_average:?} ) "
            );
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BondsMovingAverage.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the bonds penalty for a subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the bonds penalty.
        #[pallet::call_index(60)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_bonds_penalty())]
        pub fn sudo_set_bonds_penalty(
            origin: OriginFor<T>,
            netuid: NetUid,
            bonds_penalty: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BondsPenalty.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_bonds_penalty(netuid, bonds_penalty);
            log::debug!("BondsPenalty( netuid: {netuid:?} bonds_penalty: {bonds_penalty:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BondsPenalty.into()],
            );
            Ok(())
        }

        /// The extrinsic sets the maximum registrations per block for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the maximum registrations per block.
        #[pallet::call_index(27)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_registrations_per_block())]
        pub fn sudo_set_max_registrations_per_block(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_registrations_per_block: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_max_registrations_per_block(
                netuid,
                max_registrations_per_block,
            );
            log::debug!(
                "MaxRegistrationsPerBlock( netuid: {netuid:?} max_registrations_per_block: {max_registrations_per_block:?} ) "
            );
            Ok(())
        }

        /// Deprecated. The global owner cut was replaced by the per-subnet emission
        /// weight vector; set slot 2 (owner) through
        /// [`Call::sudo_set_subnet_emission_weights`]. Always returns `Error::Deprecated`.
        #[pallet::call_index(28)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_subnet_owner_cut())]
        pub fn sudo_set_subnet_owner_cut(
            _origin: OriginFor<T>,
            _subnet_owner_cut: u16,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// The extrinsic sets the network rate limit for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the network rate limit.
        #[pallet::call_index(29)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_network_rate_limit())]
        pub fn sudo_set_network_rate_limit(
            origin: OriginFor<T>,
            rate_limit: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_network_rate_limit(rate_limit);
            log::debug!("NetworkRateLimit( rate_limit: {rate_limit:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the tempo for a subnet.
        /// It is callable by the subnet owner (bounded to `[MinTempo, MaxTempo]` and
        /// rate-limited to one change per `MinTempo` blocks) or the root account (any
        /// u16, no rate limit). Both respect the admin freeze window. A successful
        /// change resets the epoch cycle (`LastEpochBlock = current_block`).
        #[pallet::call_index(30)]
        #[pallet::weight(
            <T as pallet::Config>::WeightInfo::sudo_set_tempo().max(
                // Conservative floor from the original owner-call benchmark,
                // plus the additional subnet-existence read performed by this call.
                // Remove once weights are regenerated with the owner-path benchmark.
                Weight::from_parts(44_877_000, 4_498)
                    .saturating_add(<T as frame_system::Config>::DbWeight::get().reads(7_u64))
                    .saturating_add(<T as frame_system::Config>::DbWeight::get().writes(3_u64))
            )
        )]
        pub fn sudo_set_tempo(origin: OriginFor<T>, netuid: NetUid, tempo: u16) -> DispatchResult {
            pallet_subtensor::Pallet::<T>::do_set_tempo(origin, netuid, tempo)?;
            log::debug!("TempoSet( netuid: {netuid:?} tempo: {tempo:?} ) ");
            Ok(())
        }

        /// Deprecated. This extrinsic is no longer supported and always returns `Error::Deprecated`.
        #[pallet::call_index(33)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_total_issuance())]
        pub fn sudo_set_total_issuance(
            _origin: OriginFor<T>,
            _total_issuance: TaoBalance,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// The extrinsic sets the immunity period for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the immunity period for the network.
        #[pallet::call_index(35)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_network_immunity_period())]
        pub fn sudo_set_network_immunity_period(
            origin: OriginFor<T>,
            immunity_period: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;

            pallet_subtensor::Pallet::<T>::set_network_immunity_period(immunity_period);

            log::debug!("NetworkImmunityPeriod( period: {immunity_period:?} ) ");

            Ok(())
        }

        /// The extrinsic sets the min lock cost for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the min lock cost for the network.
        #[pallet::call_index(36)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_network_min_lock_cost())]
        pub fn sudo_set_network_min_lock_cost(
            origin: OriginFor<T>,
            lock_cost: TaoBalance,
        ) -> DispatchResult {
            ensure_root(origin)?;

            pallet_subtensor::Pallet::<T>::set_network_min_lock(lock_cost);

            log::debug!("NetworkMinLockCost( lock_cost: {lock_cost:?} ) ");

            Ok(())
        }

        /// The extrinsic sets the subnet limit for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the subnet limit.
        #[pallet::call_index(37)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_subnet_limit())]
        pub fn sudo_set_subnet_limit(origin: OriginFor<T>, max_subnets: u16) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_max_subnets(max_subnets);
            log::debug!("MaxSubnets ( max_subnets: {max_subnets:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the lock reduction interval for the network.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the lock reduction interval.
        #[pallet::call_index(38)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_lock_reduction_interval())]
        pub fn sudo_set_lock_reduction_interval(
            origin: OriginFor<T>,
            interval: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;

            pallet_subtensor::Pallet::<T>::set_lock_reduction_interval(interval);

            log::debug!("NetworkLockReductionInterval( interval: {interval:?} ) ");

            Ok(())
        }

        /// The extrinsic sets the recycled RAO for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the recycled RAO.
        #[pallet::call_index(39)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_rao_recycled())]
        pub fn sudo_set_rao_recycled(
            origin: OriginFor<T>,
            netuid: NetUid,
            rao_recycled: TaoBalance,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_rao_recycled(netuid, rao_recycled);
            Ok(())
        }

        /// The extrinsic sets the weights min stake.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the weights min stake.
        #[pallet::call_index(42)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_stake_threshold())]
        pub fn sudo_set_stake_threshold(origin: OriginFor<T>, min_stake: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_stake_threshold(min_stake);
            Ok(())
        }

        /// The extrinsic sets the minimum stake required for nominators.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the minimum stake required for nominators.
        #[pallet::call_index(43)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_nominator_min_required_stake())]
        pub fn sudo_set_nominator_min_required_stake(
            origin: OriginFor<T>,
            // The minimum stake required for nominators.
            min_stake: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            let prev_min_stake = pallet_subtensor::Pallet::<T>::get_nominator_min_required_stake();
            log::trace!("Setting minimum stake to: {min_stake}");
            pallet_subtensor::Pallet::<T>::set_nominator_min_required_stake(min_stake);
            if min_stake > prev_min_stake {
                log::trace!("Clearing small nominations if possible");
                pallet_subtensor::Pallet::<T>::clear_small_nominations();
                log::trace!("Small nominations cleared");
            }
            Ok(())
        }

        /// The extrinsic sets the rate limit for delegate take transactions.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the rate limit for delegate take transactions.
        #[pallet::call_index(45)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_tx_delegate_take_rate_limit())]
        pub fn sudo_set_tx_delegate_take_rate_limit(
            origin: OriginFor<T>,
            tx_rate_limit: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tx_delegate_take_rate_limit(tx_rate_limit);
            log::debug!(
                "TxRateLimitDelegateTakeSet( tx_delegate_take_rate_limit: {tx_rate_limit:?} ) "
            );
            Ok(())
        }

        /// The extrinsic sets the minimum delegate take.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the minimum delegate take.
        #[pallet::call_index(46)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_delegate_take())]
        pub fn sudo_set_min_delegate_take(origin: OriginFor<T>, take: PerU16) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_min_delegate_take(take);
            log::debug!("TxMinDelegateTakeSet( tx_min_delegate_take: {take:?} ) ");
            Ok(())
        }

        /// The extrinsic sets the minimum childkey take for a subnet.
        /// It is callable by root or the subnet owner.
        /// The subnet minimum can only make the global minimum stricter.
        #[pallet::call_index(93)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_childkey_take_per_subnet())]
        pub fn sudo_set_min_childkey_take_per_subnet(
            origin: OriginFor<T>,
            netuid: NetUid,
            take: PerU16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::MinChildkeyTake.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                take.deconstruct() >= pallet_subtensor::Pallet::<T>::get_min_childkey_take()
                    && take.deconstruct() <= pallet_subtensor::Pallet::<T>::get_max_childkey_take(),
                Error::<T>::InvalidValue
            );

            pallet_subtensor::Pallet::<T>::set_min_childkey_take_for_subnet(netuid, take);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::MinChildkeyTake.into()],
            );
            log::debug!(
                "MinChildkeyTakePerSubnetSet( netuid: {netuid:?}, min_childkey_take: {take:?} ) "
            );
            Ok(())
        }

        /// The extrinsic enabled/disables commit/reaveal for a given subnet.
        /// It is only callable by the root account or subnet owner.
        /// The extrinsic will call the Subtensor pallet to set the value.
        #[pallet::call_index(49)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_commit_reveal_weights_enabled())]
        pub fn sudo_set_commit_reveal_weights_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::CommitRevealEnabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            pallet_subtensor::Pallet::<T>::set_commit_reveal_weights_enabled(netuid, enabled);
            log::debug!("ToggleSetWeightsCommitReveal( netuid: {netuid:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::CommitRevealEnabled.into()],
            );
            Ok(())
        }

        /// Enables or disables Liquid Alpha for a given subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account or subnet owner.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `enabled`: A boolean flag to enable or disable Liquid Alpha.
        ///
        /// # Weight
        /// This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.
        #[pallet::call_index(50)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_liquid_alpha_enabled())]
        pub fn sudo_set_liquid_alpha_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::LiquidAlphaEnabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_liquid_alpha_enabled(netuid, enabled);
            log::debug!("LiquidAlphaEnableToggled( netuid: {netuid:?}, Enabled: {enabled:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::LiquidAlphaEnabled.into()],
            );
            Ok(())
        }

        /// Sets values for liquid alpha
        #[pallet::call_index(51)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_alpha_values())]
        pub fn sudo_set_alpha_values(
            origin: OriginFor<T>,
            netuid: NetUid,
            alpha_low: u16,
            alpha_high: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin.clone(),
                netuid,
                &[Hyperparameter::AlphaValues.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            let res = pallet_subtensor::Pallet::<T>::do_set_alpha_values(
                origin, netuid, alpha_low, alpha_high,
            );
            if res.is_ok() {
                pallet_subtensor::Pallet::<T>::record_owner_rl(
                    maybe_owner,
                    netuid,
                    &[Hyperparameter::AlphaValues.into()],
                );
            }
            res
        }

        /// Sets which consensus values liquid alpha uses for a subnet.
        #[pallet::call_index(104)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_alpha_values())]
        pub fn sudo_set_liquid_alpha_consensus_mode(
            origin: OriginFor<T>,
            netuid: NetUid,
            mode: ConsensusMode,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::LiquidAlphaConsensusMode.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_liquid_alpha_consensus_mode(netuid, mode);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::LiquidAlphaConsensusMode.into()],
            );
            Ok(())
        }

        /// Selects Yuma or Null reward calculation while preserving epoch scheduling.
        #[pallet::call_index(111)]
        #[pallet::weight(
            <T as pallet::Config>::WeightInfo::sudo_set_epoch_consensus()
                .saturating_add(<T as frame_system::Config>::DbWeight::get().reads_writes(25, 3))
        )]
        pub fn sudo_set_epoch_consensus(
            origin: OriginFor<T>,
            netuid: NetUid,
            mode: EpochConsensus,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::EpochConsensus.into()],
            )?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                pallet_subtensor::Error::<T>::SubnetNotExists
            );
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::do_set_epoch_consensus(netuid, mode)?;
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::EpochConsensus.into()],
            );
            Ok(())
        }

        /// Sets the duration of the dissolve network schedule.
        ///
        /// This extrinsic allows the root account to set the duration for the dissolve network schedule.
        /// The dissolve network schedule determines how long it takes for a network dissolution operation to complete.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `duration`: The new duration for the dissolve network schedule, in number of blocks.
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(55)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_dissolve_network_schedule_duration())]
        pub fn sudo_set_dissolve_network_schedule_duration(
            origin: OriginFor<T>,
            duration: BlockNumberFor<T>,
        ) -> DispatchResult {
            // Ensure the call is made by the root account
            ensure_root(origin)?;

            // Set the duration of schedule dissolve network
            pallet_subtensor::Pallet::<T>::set_dissolve_network_schedule_duration(duration);

            // Log the change
            log::trace!("DissolveNetworkScheduleDurationSet( duration: {duration:?} )");

            Ok(())
        }

        /// Sets the commit-reveal weights periods for a specific subnet.
        ///
        /// This extrinsic allows the subnet owner or root account to set the duration (in epochs) during which committed weights must be revealed.
        /// The commit-reveal mechanism ensures that users commit weights in advance and reveal them only within a specified period.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the subnet owner or the root account.
        /// * `netuid`: The unique identifier of the subnet for which the periods are being set.
        /// * `periods`: The number of epochs that define the commit-reveal period.
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is neither the subnet owner nor the root account.
        /// * `SubnetDoesNotExist`: If the specified subnet does not exist.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(57)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_commit_reveal_weights_interval())]
        pub fn sudo_set_commit_reveal_weights_interval(
            origin: OriginFor<T>,
            netuid: NetUid,
            interval: u64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::WeightCommitInterval.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            log::debug!("SetWeightCommitInterval( netuid: {netuid:?}, interval: {interval:?} ) ");

            pallet_subtensor::Pallet::<T>::set_reveal_period(netuid, interval)?;
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::WeightCommitInterval.into()],
            );

            Ok(())
        }

        /// Sets the EVM ChainID.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the subnet owner or the root account.
        /// * `chainId`: The u64 chain ID
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is neither the subnet owner nor the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(58)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_evm_chain_id())]
        pub fn sudo_set_evm_chain_id(origin: OriginFor<T>, chain_id: u64) -> DispatchResult {
            // Ensure the call is made by the root account
            ensure_root(origin)?;

            ChainId::<T>::set(chain_id);
            Ok(())
        }

        /// A public interface for `pallet_grandpa::Pallet::schedule_grandpa_change`.
        ///
        /// Schedule a change in the authorities.
        ///
        /// The change is applied at the end of the current block, so `in_blocks` must be 0. This
        /// keeps the authority set and its set ID consistent in every persisted block state.
        ///
        /// If the `forced` parameter is defined, this indicates that the current set has been
        /// synchronously determined to be offline. The given block number indicates the median
        /// last finalized block number and it should be used as the canon block when starting the
        /// new grandpa voter.
        ///
        /// No change should be signaled while any change is pending. Returns an error if a change
        /// is already pending.
        #[pallet::call_index(139)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::schedule_grandpa_change(next_authorities.len() as u32))]
        #[frame_support::transactional]
        pub fn schedule_grandpa_change(
            origin: OriginFor<T>,
            // grandpa ID is always the same type, so we don't need to parametrize it via `Config`
            next_authorities: AuthorityList,
            in_blocks: BlockNumberFor<T>,
            forced: Option<BlockNumberFor<T>>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                !PendingGrandpaRotation::<T>::exists(),
                Error::<T>::PqConsensusAuthorityChangeForbidden
            );
            ensure!(
                in_blocks.is_zero(),
                Error::<T>::GrandpaChangeDelayMustBeZero
            );
            let now = frame_system::Pallet::<T>::block_number();
            now.checked_add(&in_blocks)
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            if forced.is_some() {
                let twice_delay = in_blocks
                    .checked_mul(&2u32.into())
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                now.checked_add(&twice_delay)
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            }
            ensure!(
                !next_authorities.is_empty()
                    && next_authorities.len() <= T::MaxAuthorities::get() as usize,
                Error::<T>::InvalidValue
            );
            let current = T::Grandpa::authorities();
            let registrations = PqAuthorityRegistrations::<T>::get();
            let uses_pq = next_authorities.iter().any(|(id, _)| id.scheme().is_some());
            ensure!(
                !current.iter().any(|(id, _)| id.scheme().is_some()) || uses_pq,
                Error::<T>::PqConsensusAuthorityChangeForbidden
            );
            if !current.is_empty() && current.iter().all(|(id, _)| id.scheme().is_some()) {
                ensure!(
                    next_authorities.iter().all(|(id, _)| id.scheme().is_some()),
                    Error::<T>::PqConsensusAuthorityChangeForbidden
                );
            }
            for (i, (authority, weight)) in next_authorities.iter().enumerate() {
                ensure!(*weight > 0, Error::<T>::InvalidValue);
                ensure!(
                    authority.legacy_bytes().is_some()
                        || current.iter().any(|(id, _)| id == authority)
                        || registrations
                            .iter()
                            .any(|entry| &entry.grandpa == authority),
                    Error::<T>::PqConsensusAuthorityChangeForbidden
                );
                ensure!(
                    !next_authorities
                        .iter()
                        .take(i)
                        .any(|(prev, _)| prev == authority),
                    Error::<T>::DuplicatePqAuthority
                );
            }
            if uses_pq {
                let active_aura = T::Aura::authorities();
                Self::ensure_distinct_consensus_roles(&active_aura, &next_authorities)?;
                if let Some((_, pending_aura)) = T::Aura::pending_authorities() {
                    Self::ensure_distinct_consensus_roles(&pending_aura, &next_authorities)?;
                }
                let mut remaining = registrations;
                remaining.retain(|entry| {
                    !(active_aura.contains(&entry.aura)
                        && AuthorityAccount::<T>::get(&entry.aura).as_ref() == Some(&entry.account)
                        && next_authorities.iter().any(|(id, _)| id == &entry.grandpa))
                });
                PqAuthorityRegistrations::<T>::put(remaining);
                if !PqGrandpaFromSetId::<T>::exists() {
                    let next_set = T::Grandpa::current_set_id()
                        .checked_add(1)
                        .ok_or(Error::<T>::PqGrandpaSetIdOverflow)?;
                    PqGrandpaFromSetId::<T>::put(next_set);
                }
            }
            T::Grandpa::schedule_change(next_authorities, in_blocks, forced)
        }

        /// Enable or disable atomic alpha transfers for a given subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account or subnet owner.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `enabled`: A boolean flag to enable or disable Liquid Alpha.
        ///
        /// # Weight
        /// This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.
        #[pallet::call_index(61)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_toggle_transfer())]
        pub fn sudo_set_toggle_transfer(
            origin: OriginFor<T>,
            netuid: NetUid,
            toggle: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::TransferEnabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            let res = pallet_subtensor::Pallet::<T>::toggle_transfer(netuid, toggle);
            if res.is_ok() {
                pallet_subtensor::Pallet::<T>::record_owner_rl(
                    maybe_owner,
                    netuid,
                    &[Hyperparameter::TransferEnabled.into()],
                );
            }
            res
        }

        /// Set the behaviour of the "burn" UID(s) for a given subnet.
        /// If set to `Burn`, the miner emission sent to the burn UID(s) will be burned.
        /// If set to `Recycle`, the miner emission sent to the burn UID(s) will be recycled.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account or subnet owner.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `recycle_or_burn`: The desired behaviour of the "burn" UID(s) for the subnet.
        ///
        #[pallet::call_index(80)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_recycle_or_burn())]
        pub fn sudo_set_recycle_or_burn(
            origin: OriginFor<T>,
            netuid: NetUid,
            recycle_or_burn: pallet_subtensor::RecycleOrBurnEnum,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::RecycleOrBurn.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::set_recycle_or_burn(netuid, recycle_or_burn);
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::RecycleOrBurn.into()],
            );

            Ok(())
        }

        /// Toggles the enablement of an EVM precompile.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `precompile_id`: The identifier of the EVM precompile to toggle.
        /// * `enabled`: The new enablement state of the precompile.
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(62)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_toggle_evm_precompile())]
        pub fn sudo_toggle_evm_precompile(
            origin: OriginFor<T>,
            precompile_id: PrecompileEnum,
            enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            if PrecompileEnable::<T>::get(precompile_id) != enabled {
                PrecompileEnable::<T>::insert(precompile_id, enabled);
                Self::deposit_event(Event::PrecompileUpdated {
                    precompile_id,
                    enabled,
                });
            }
            Ok(())
        }

        ///
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `alpha`: The new moving alpha value for the SubnetMovingAlpha.
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(63)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_subnet_moving_alpha())]
        pub fn sudo_set_subnet_moving_alpha(origin: OriginFor<T>, alpha: I96F32) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::SubnetMovingAlpha::<T>::set(alpha);

            log::debug!("SubnetMovingAlphaSet( alpha: {alpha:?} )");
            Ok(())
        }

        // Deprecated for sudo_set_sn_owner_hotkey
        // #[pallet::call_index(64)]
        // #[pallet::weight(Weight::from_parts(3_918_000, 0) // TODO: add benchmarks
        // .saturating_add(T::DbWeight::get().writes(1_u64)))]
        // pub fn sudo_set_subnet_owner_hotkey(
        //     origin: OriginFor<T>,
        //     netuid: NetUid,
        //     hotkey: <T as frame_system::Config>::AccountId,
        // ) -> DispatchResult {
        //     pallet_subtensor::Pallet::<T>::do_set_sn_owner_hotkey(origin, netuid, &hotkey)
        // }

        ///
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `ema_alpha_period`: Number of blocks for EMA price to halve
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(65)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_ema_price_halving_period())]
        pub fn sudo_set_ema_price_halving_period(
            origin: OriginFor<T>,
            netuid: NetUid,
            ema_halving: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::EMAPriceHalvingBlocks::<T>::set(netuid, ema_halving);

            log::debug!(
                "EMAPriceHalvingBlocks( netuid: {netuid:?}, ema_halving: {ema_halving:?} )"
            );
            Ok(())
        }

        ///
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `steepness`: The Steepness for the alpha sigmoid function. (range is 0-int16::MAX,
        /// negative values are reserved for future use)
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        /// * `SubnetDoesNotExist`: If the specified subnet does not exist.
        /// * `NegativeSigmoidSteepness`: If the steepness is negative and the caller is
        /// root.
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(68)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_alpha_sigmoid_steepness())]
        pub fn sudo_set_alpha_sigmoid_steepness(
            origin: OriginFor<T>,
            netuid: NetUid,
            steepness: i16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin.clone(),
                netuid,
                &[Hyperparameter::AlphaSigmoidSteepness.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );

            let is_root = ensure_root(origin).is_ok();
            ensure!(
                is_root || steepness >= 0,
                Error::<T>::NegativeSigmoidSteepness
            );

            pallet_subtensor::Pallet::<T>::set_alpha_sigmoid_steepness(netuid, steepness);

            log::debug!("AlphaSigmoidSteepnessSet( netuid: {netuid:?}, steepness: {steepness:?} )");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::AlphaSigmoidSteepness.into()],
            );
            Ok(())
        }

        /// Enables or disables Yuma3 for a given subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account or subnet owner.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `enabled`: A boolean flag to enable or disable Yuma3.
        ///
        /// # Weight
        /// This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.
        #[pallet::call_index(69)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_yuma3_enabled())]
        pub fn sudo_set_yuma3_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::Yuma3Enabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_yuma3_enabled(netuid, enabled);

            Self::deposit_event(Event::Yuma3EnableToggled { netuid, enabled });
            log::debug!("Yuma3EnableToggled( netuid: {netuid:?}, Enabled: {enabled:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::Yuma3Enabled.into()],
            );
            Ok(())
        }

        /// Enables or disables Bonds Reset for a given subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account or subnet owner.
        /// * `netuid`: The unique identifier for the subnet.
        /// * `enabled`: A boolean flag to enable or disable Bonds Reset.
        ///
        /// # Weight
        /// This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.
        #[pallet::call_index(70)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_bonds_reset_enabled())]
        pub fn sudo_set_bonds_reset_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BondsResetEnabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_bonds_reset(netuid, enabled);

            Self::deposit_event(Event::BondsResetToggled { netuid, enabled });
            log::debug!("BondsResetToggled( netuid: {netuid:?} bonds_reset: {enabled:?} ) ");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BondsResetEnabled.into()],
            );
            Ok(())
        }

        /// Sets or updates the hotkey account associated with the owner of a specific subnet.
        ///
        /// This function allows either the root origin or the current subnet owner to set or update
        /// the hotkey for a given subnet. The subnet must already exist. To prevent abuse, the call is
        /// rate-limited to once per configured interval (default: one week) per subnet.
        ///
        /// # Arguments
        /// * `origin`: The dispatch origin of the call. Must be either root or the current owner of the subnet.
        /// * `netuid`: The unique identifier of the subnet whose owner hotkey is being set.
        /// * `hotkey`: The new hotkey account to associate with the subnet owner.
        ///
        /// # Returns
        /// * `DispatchResult`: Returns `Ok(())` if the hotkey was successfully set, or an appropriate error otherwise.
        ///
        /// # Errors
        /// * `Error::SubnetNotExists`: If the specified subnet does not exist.
        /// * `Error::TxRateLimitExceeded`: If the function is called more frequently than the allowed rate limit.
        ///
        /// # Access Control
        /// Only callable by:
        /// * Root origin, or
        /// * The coldkey account that owns the subnet.
        ///
        /// # Storage
        /// * Updates [`SubnetOwnerHotkey`] for the given `netuid`.
        /// * Reads and updates [`LastRateLimitedBlock`] for rate-limiting.
        /// * Reads [`DefaultSetSNOwnerHotkeyRateLimit`] to determine the interval between allowed updates.
        ///
        /// # Rate Limiting
        /// This function is rate-limited to one call per subnet per interval (e.g., one week).
        #[pallet::call_index(67)]
        #[pallet::weight(
            <T as pallet::Config>::WeightInfo::sudo_set_sn_owner_hotkey()
                .saturating_add(pallet_subtensor::Pallet::<T>::set_sn_owner_hotkey_locks_weight_bound())
        )]
        pub fn sudo_set_sn_owner_hotkey(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: <T as frame_system::Config>::AccountId,
        ) -> DispatchResultWithPostInfo {
            let base = <T as pallet::Config>::WeightInfo::sudo_set_sn_owner_hotkey();
            match pallet_subtensor::Pallet::<T>::do_set_sn_owner_hotkey_weighing(
                origin, netuid, &hotkey,
            ) {
                Ok(locks_weight) => Ok(Some(base.saturating_add(locks_weight)).into()),
                Err(error) => Err(frame_support::dispatch::DispatchErrorWithPostInfo {
                    post_info: Some(base).into(),
                    error,
                }),
            }
        }

        /// Enables or disables subtoken trading for a given subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the root account.
        /// * `netuid`: The unique identifier of the subnet.
        /// * `subtoken_enabled`: A boolean indicating whether subtoken trading should be enabled or disabled.
        ///
        /// # Errors
        /// * `BadOrigin`: If the caller is not the root account.
        ///
        /// # Weight
        /// Weight is handled by the `#[pallet::weight]` attribute.
        #[pallet::call_index(66)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_subtoken_enabled())]
        pub fn sudo_set_subtoken_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            subtoken_enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::SubtokenEnabled::<T>::set(netuid, subtoken_enabled);

            log::debug!(
                "SubtokenEnabled( netuid: {netuid:?}, subtoken_enabled: {subtoken_enabled:?} )"
            );
            Ok(())
        }

        /// Sets the commit-reveal weights version for all subnets
        #[pallet::call_index(71)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_commit_reveal_version())]
        pub fn sudo_set_commit_reveal_version(
            origin: OriginFor<T>,
            version: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_commit_reveal_weights_version(version);
            Ok(())
        }

        /// Sets the number of immune owner neurons
        #[pallet::call_index(72)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_owner_immune_neuron_limit())]
        pub fn sudo_set_owner_immune_neuron_limit(
            origin: OriginFor<T>,
            netuid: NetUid,
            immune_neurons: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::ImmuneNeuronLimit.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::set_owner_immune_neuron_limit(netuid, immune_neurons)?;
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::ImmuneNeuronLimit.into()],
            );
            Ok(())
        }

        /// Sets the childkey burn for a subnet.
        /// It is only callable by the root account.
        /// The extrinsic will call the Subtensor pallet to set the childkey burn.
        #[pallet::call_index(73)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_ck_burn())]
        pub fn sudo_set_ck_burn(origin: OriginFor<T>, burn: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_ck_burn(burn);
            log::debug!("CKBurnSet( burn: {burn:?} ) ");
            Ok(())
        }

        /// Sets the admin freeze window length (in blocks) at the end of a tempo.
        /// Only callable by root.
        #[pallet::call_index(74)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_admin_freeze_window())]
        pub fn sudo_set_admin_freeze_window(origin: OriginFor<T>, window: u16) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_admin_freeze_window(window);
            log::debug!("AdminFreezeWindowSet( window: {window:?} ) ");
            Ok(())
        }

        /// Sets the owner hyperparameter rate limit in epochs (global multiplier).
        /// Only callable by root.
        #[pallet::call_index(75)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_owner_hparam_rate_limit())]
        pub fn sudo_set_owner_hparam_rate_limit(
            origin: OriginFor<T>,
            epochs: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_owner_hyperparam_rate_limit(epochs);
            log::debug!("OwnerHyperparamRateLimitSet( epochs: {epochs:?} ) ");
            Ok(())
        }

        /// Sets the desired number of mechanisms in a subnet
        #[pallet::call_index(76)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_mechanism_count()
            .saturating_add(T::DbWeight::get().reads(17)))]
        pub fn sudo_set_mechanism_count(
            origin: OriginFor<T>,
            netuid: NetUid,
            mechanism_count: MechId,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[TransactionType::MechanismCountUpdate],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::do_set_mechanism_count(netuid, mechanism_count)?;

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[TransactionType::MechanismCountUpdate],
            );
            Ok(())
        }

        /// Sets the emission split between mechanisms in a subnet
        #[pallet::call_index(77)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_mechanism_emission_split())]
        pub fn sudo_set_mechanism_emission_split(
            origin: OriginFor<T>,
            netuid: NetUid,
            maybe_split: Option<Vec<u16>>,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[TransactionType::MechanismEmission],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::do_set_emission_split(netuid, maybe_split)?;

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[TransactionType::MechanismEmission],
            );
            Ok(())
        }

        /// Trims the maximum number of UIDs for a subnet.
        ///
        /// The trimming is done by sorting the UIDs by emission descending and then trimming
        /// the lowest emitters while preserving temporally and owner immune UIDs. The UIDs are
        /// then compressed to the left and storage is migrated to the new compressed UIDs.
        #[pallet::call_index(78)]
        #[pallet::weight(if pallet_subtensor::Pallet::<T>::get_epoch_consensus(*netuid) == pallet_subtensor::EpochConsensus::Null {
            <T as pallet::Config>::WeightInfo::sudo_trim_null_uids_batch().max(<T as pallet::Config>::WeightInfo::sudo_trim_null_uids_batch_many_mechanisms())
        } else {
            <T as pallet::Config>::WeightInfo::sudo_trim_to_max_allowed_uids()
        }.saturating_add(T::DbWeight::get().reads(1)))]
        pub fn sudo_trim_to_max_allowed_uids(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_n: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin.clone(),
                netuid,
                &[TransactionType::MaxUidsTrimming],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::trim_to_max_allowed_uids(netuid, max_n)?;

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[TransactionType::MaxUidsTrimming],
            );
            Ok(())
        }

        /// Continue explicit Null pruning by at most 64 UID deletions. Every
        /// batch leaves the subnet usable. Only the same final target may
        /// continue the original operation without restarting its cooldown.
        #[pallet::call_index(112)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_trim_null_uids_batch().max(<T as pallet::Config>::WeightInfo::sudo_trim_null_uids_batch_many_mechanisms()))]
        pub fn sudo_trim_null_uids_batch(
            origin: OriginFor<T>,
            netuid: NetUid,
            target: u16,
        ) -> DispatchResult {
            let continuing = pallet_subtensor::NullPruningTarget::<T>::get(netuid) == Some(target);
            let limits: &[TransactionType] = if continuing {
                &[]
            } else {
                &[TransactionType::MaxUidsTrimming]
            };
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin, netuid, limits,
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::trim_null_uids_batch(netuid, target)?;
            if !continuing {
                pallet_subtensor::Pallet::<T>::record_owner_rl(
                    maybe_owner,
                    netuid,
                    &[TransactionType::MaxUidsTrimming],
                );
            }
            Ok(())
        }

        /// The extrinsic sets the minimum allowed UIDs for a subnet.
        /// It is only callable by the root account.
        #[pallet::call_index(79)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_allowed_uids())]
        pub fn sudo_set_min_allowed_uids(
            origin: OriginFor<T>,
            netuid: NetUid,
            min_allowed_uids: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(
                min_allowed_uids < pallet_subtensor::Pallet::<T>::get_max_allowed_uids(netuid),
                Error::<T>::MinAllowedUidsGreaterThanMaxAllowedUids
            );
            ensure!(
                min_allowed_uids < pallet_subtensor::Pallet::<T>::get_subnetwork_n(netuid),
                Error::<T>::MinAllowedUidsGreaterThanCurrentUids
            );

            pallet_subtensor::Pallet::<T>::set_min_allowed_uids(netuid, min_allowed_uids);

            log::debug!(
                "MinAllowedUidsSet( netuid: {netuid:?} min_allowed_uids: {min_allowed_uids:?} ) "
            );
            Ok(())
        }

        /// Sets TAO flow cutoff value (A)
        #[pallet::call_index(81)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_tao_flow_cutoff())]
        pub fn sudo_set_tao_flow_cutoff(
            origin: OriginFor<T>,
            flow_cutoff: I64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tao_flow_cutoff(flow_cutoff);
            log::debug!("set_tao_flow_cutoff( {flow_cutoff:?} ) ");
            Ok(())
        }

        /// Sets TAO flow normalization exponent (p)
        #[pallet::call_index(82)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_tao_flow_normalization_exponent())]
        pub fn sudo_set_tao_flow_normalization_exponent(
            origin: OriginFor<T>,
            exponent: U64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tao_flow_normalization_exponent(exponent);
            log::debug!("set_tao_flow_normalization_exponent( {exponent:?} ) ");
            Ok(())
        }

        /// Sets the emission bar quantile (q): the fraction of demand carried by
        /// subnets above the emission gate bar. Also forces a bar recompute on the
        /// next block so the new quantile takes effect immediately.
        #[pallet::call_index(100)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_emission_bar_quantile())]
        pub fn sudo_set_emission_bar_quantile(
            origin: OriginFor<T>,
            quantile: U64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_emission_bar_quantile(quantile);
            log::debug!("set_emission_bar_quantile( {quantile:?} ) ");
            Ok(())
        }

        /// Sets the emission bar rank (N): when non-zero, the emission gate bar
        /// (theta) is pinned to the Nth-largest demand share instead of the
        /// q-mass quantile, so the eligible set tracks rank N as the demand
        /// distribution shifts. Setting 0 restores quantile mode. Also forces a
        /// bar recompute on the next block so the change takes effect
        /// immediately.
        #[pallet::call_index(102)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_emission_bar_rank())]
        pub fn sudo_set_emission_bar_rank(origin: OriginFor<T>, rank: u16) -> DispatchResult {
            ensure_root(origin)?;

            pallet_subtensor::Pallet::<T>::set_emission_bar_rank(rank);
            log::debug!("set_emission_bar_rank( {rank:?} ) ");
            Ok(())
        }

        /// Cut over to credited flow, preserving the history collected since upgrade.
        /// Clear the cached price bar. Flow ranking uses K directly.
        #[pallet::call_index(143)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_enable_flow_gate())]
        pub fn sudo_enable_flow_gate(origin: OriginFor<T>) -> DispatchResult {
            ensure_root(origin)?;
            if !pallet_subtensor::FlowGateEnabled::<T>::get() {
                pallet_subtensor::FlowGateEnabled::<T>::put(true);
                pallet_subtensor::EmissionGateBar::<T>::kill();
            }
            Ok(())
        }

        /// Set the time constant for credited flow forgetting.
        #[pallet::call_index(144)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_decay_rate())]
        pub fn sudo_set_flow_decay_rate(origin: OriginFor<T>, blocks: u64) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(blocks != 0, Error::<T>::InvalidValue);
            pallet_subtensor::Pallet::<T>::set_flow_decay_rate(blocks);
            Self::deposit_event(Event::FlowDecayRateSet { blocks });
            Ok(())
        }

        /// Set the liquid purchase maturity period in blocks.
        #[pallet::call_index(145)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_maturity_rate())]
        pub fn sudo_set_flow_maturity_rate(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(value != 0, Error::<T>::InvalidValue);
            pallet_subtensor::Pallet::<T>::set_flow_maturity_rate(value);
            Self::deposit_event(Event::FlowMaturityRateSet { value });
            Ok(())
        }

        /// Set the scale of the surviving opening debit eligible for cover.
        #[pallet::call_index(148)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_cover_cap_bps())]
        pub fn sudo_set_flow_cover_cap_bps(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowCoverCapBps::<T>::put(value);
            Self::deposit_event(Event::FlowCoverCapBpsSet { value });
            Ok(())
        }

        /// Set the minimum interest duration in blocks on voluntary short close.
        #[pallet::call_index(149)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_short_min_hold())]
        pub fn sudo_set_flow_short_min_hold(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowShortMinHold::<T>::put(value);
            Self::deposit_event(Event::FlowShortMinHoldSet { value });
            Ok(())
        }

        /// Set the weight of pending short covers against open interest.
        #[pallet::call_index(150)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_pending_cover_bps())]
        pub fn sudo_set_flow_pending_cover_bps(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowPendingCoverBps::<T>::put(value);
            Self::deposit_event(Event::FlowPendingCoverBpsSet { value });
            Ok(())
        }

        /// Set the bonus for gamma, registration burns, alpha burns and recycling in basis points.
        #[pallet::call_index(151)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_burn_bonus_bps())]
        pub fn sudo_set_flow_burn_bonus_bps(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowBurnBonusBps::<T>::put(value);
            Self::deposit_event(Event::FlowBurnBonusBpsSet { value });
            Ok(())
        }

        /// Set the flow gate temperature in ranks.
        #[pallet::call_index(153)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_gate_temperature())]
        pub fn sudo_set_flow_gate_temperature(
            origin: OriginFor<T>,
            value: U64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(value > U64F64::default(), Error::<T>::InvalidValue);
            pallet_subtensor::FlowGateTemperature::<T>::put(value);
            Self::deposit_event(Event::FlowGateTemperatureSet { value });
            Ok(())
        }

        /// Set the maturity discount strength on emission EMA prices (0 disables it).
        #[pallet::call_index(154)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_price_maturity_lambda())]
        pub fn sudo_set_flow_price_maturity_lambda(
            origin: OriginFor<T>,
            value: U64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowPriceMaturityLambda::<T>::put(value);
            Self::deposit_event(Event::FlowPriceMaturityLambdaSet { value });
            Ok(())
        }

        /// Enable or disable the Stage-2 Hill price gate independently of the flow gate.
        #[pallet::call_index(155)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_price_gate_enabled())]
        pub fn sudo_set_price_gate_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::PriceGateEnabled::<T>::put(enabled);
            Self::deposit_event(Event::PriceGateEnabledSet { enabled });
            Ok(())
        }

        /// Set the bonus in basis points for TAO atomically bought and locked via `add_stake_and_lock`.
        #[pallet::call_index(156)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_lock_bonus_bps())]
        pub fn sudo_set_flow_lock_bonus_bps(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowLockBonusBps::<T>::put(value);
            Self::deposit_event(Event::FlowLockBonusBpsSet { value });
            Ok(())
        }

        /// Set the pool-depth emission ramp half-credit constant `K` in rao TAO (0 disables the ramp).
        #[pallet::call_index(164)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_flow_price_liquidity_k())]
        pub fn sudo_set_flow_price_liquidity_k(origin: OriginFor<T>, value: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::FlowPriceLiquidityK::<T>::put(value);
            Self::deposit_event(Event::FlowPriceLiquidityKSet { value });
            Ok(())
        }

        /// Set the most TAO a subnet may receive as emission per day: `first_bps` of the first
        /// `first_tranche` rao of its pool reserve plus `rest_bps` of the reserve above it.
        /// Both rates 0 turn the cap off; `first_bps` cannot be below `rest_bps`.
        #[pallet::call_index(165)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_emission_reserve_cap())]
        pub fn sudo_set_emission_reserve_cap(
            origin: OriginFor<T>,
            first_tranche: u64,
            first_bps: u16,
            rest_bps: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(first_bps >= rest_bps, Error::<T>::InvalidValue);
            let params = pallet_subtensor::EmissionReserveCapParams {
                first_tranche,
                first_bps,
                rest_bps,
            };
            pallet_subtensor::EmissionReserveCap::<T>::put(params);
            Self::deposit_event(Event::EmissionReserveCapSet { params });
            Ok(())
        }

        /// Sets the emission gate Hill exponent (h): cliff sharpness at the bar.
        #[pallet::call_index(101)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_emission_gate_exponent())]
        pub fn sudo_set_emission_gate_exponent(
            origin: OriginFor<T>,
            exponent: U64F64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_emission_gate_exponent(exponent);
            log::debug!("set_emission_gate_exponent( {exponent:?} ) ");
            Ok(())
        }

        /// Sets TAO flow smoothing factor (alpha)
        #[pallet::call_index(83)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_tao_flow_smoothing_factor())]
        pub fn sudo_set_tao_flow_smoothing_factor(
            origin: OriginFor<T>,
            smoothing_factor: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tao_flow_smoothing_factor(smoothing_factor);
            log::debug!("set_tao_flow_smoothing_factor( {smoothing_factor:?} ) ");
            Ok(())
        }

        /// Enables or disables net TAO flow (protocol cost deduction from emission shares).
        /// When enabled, emission shares use net flow = user flow - protocol cost.
        /// When disabled, emission shares use gross user flow only (current behavior).
        #[pallet::call_index(91)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_net_tao_flow_enabled())]
        pub fn sudo_set_net_tao_flow_enabled(
            origin: OriginFor<T>,
            enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_net_tao_flow_enabled(enabled);
            log::debug!("set_net_tao_flow_enabled( {enabled:?} ) ");
            Ok(())
        }

        /// Sets the global maximum number of mechanisms in a subnet
        #[pallet::call_index(88)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_max_mechanism_count())]
        pub fn sudo_set_max_mechanism_count(
            origin: OriginFor<T>,
            max_mechanism_count: MechId,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::do_set_max_mechanism_count(max_mechanism_count)?;
            Ok(())
        }

        /// Sets the minimum number of non-immortal & non-immune UIDs that must remain in a subnet
        #[pallet::call_index(84)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_min_non_immune_uids())]
        pub fn sudo_set_min_non_immune_uids(
            origin: OriginFor<T>,
            netuid: NetUid,
            min: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_min_non_immune_uids(netuid, min);
            Ok(())
        }

        /// Sets the delay before a subnet can call start
        #[pallet::call_index(85)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_start_call_delay())]
        pub fn sudo_set_start_call_delay(origin: OriginFor<T>, delay: u64) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_start_call_delay(delay);
            log::debug!("StartCallDelay( delay: {delay:?} ) ");
            Ok(())
        }

        /// Sets the announcement delay for coldkey swap.
        #[pallet::call_index(86)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_coldkey_swap_announcement_delay())]
        pub fn sudo_set_coldkey_swap_announcement_delay(
            origin: OriginFor<T>,
            duration: BlockNumberFor<T>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_coldkey_swap_announcement_delay(duration);
            log::trace!("ColdkeySwapAnnouncementDelaySet( duration: {duration:?} )");
            Ok(())
        }

        /// Sets the coldkey swap reannouncement delay.
        #[pallet::call_index(87)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_coldkey_swap_reannouncement_delay())]
        pub fn sudo_set_coldkey_swap_reannouncement_delay(
            origin: OriginFor<T>,
            duration: BlockNumberFor<T>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_coldkey_swap_reannouncement_delay(duration);
            log::trace!("ColdkeySwapReannouncementDelaySet( duration: {duration:?} )");
            Ok(())
        }

        /// Set BurnHalfLife for a subnet.
        /// It is only callable by root and subnet owner.
        #[pallet::call_index(89)]
        #[pallet::weight((<T as Config>::WeightInfo::sudo_set_burn_half_life(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_burn_half_life(
            origin: OriginFor<T>,
            netuid: NetUid,
            burn_half_life: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BurnHalfLife.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            ensure!(
                burn_half_life > 0
                    && burn_half_life <= pallet_subtensor::MaxBurnHalfLife::<T>::get(),
                Error::<T>::InvalidValue
            );

            pallet_subtensor::BurnHalfLife::<T>::insert(netuid, burn_half_life);
            Self::deposit_event(Event::BurnHalfLifeSet {
                netuid,
                burn_half_life,
            });

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BurnHalfLife.into()],
            );

            Ok(())
        }

        /// Set BurnIncreaseMult for a subnet.
        /// It is only callable by root and subnet owner.
        #[pallet::call_index(90)]
        #[pallet::weight((<T as Config>::WeightInfo::sudo_set_burn_increase_mult(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_burn_increase_mult(
            origin: OriginFor<T>,
            netuid: NetUid,
            burn_increase_mult: U64F64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::BurnIncreaseMult.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            ensure!(
                (1..=3).contains(&burn_increase_mult),
                Error::<T>::InvalidValue
            );

            pallet_subtensor::BurnIncreaseMult::<T>::insert(
                netuid,
                U64F64::from_num(burn_increase_mult),
            );
            Self::deposit_event(Event::BurnIncreaseMultSet {
                netuid,
                burn_increase_mult,
            });

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::BurnIncreaseMult.into()],
            );

            Ok(())
        }

        /// Deprecated. Owner cut on/off is now expressed by slot 2 (owner) of the
        /// per-subnet emission weight vector: set it to zero to disable the owner cut
        /// through [`Call::sudo_set_subnet_emission_weights`]. Always returns
        /// `Error::Deprecated`.
        #[pallet::call_index(92)]
        #[pallet::weight((<T as Config>::WeightInfo::sudo_set_owner_cut_enabled(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_owner_cut_enabled(
            _origin: OriginFor<T>,
            _netuid: NetUid,
            _enabled: bool,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// Set whether subnet owner cut is auto-locked for a subnet.
        /// It is only callable by root and subnet owner.
        #[pallet::call_index(95)]
        #[pallet::weight((<T as Config>::WeightInfo::sudo_set_owner_cut_auto_lock_enabled(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_owner_cut_auto_lock_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            pallet_subtensor::Pallet::<T>::ensure_subnet_owner_or_root(origin, netuid)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);

            pallet_subtensor::Pallet::<T>::set_owner_cut_auto_lock_enabled(netuid, enabled);
            log::debug!("OwnerCutAutoLockEnabledSet( netuid: {netuid:?}, enabled: {enabled:?} ) ");

            Ok(())
        }

        /// Enables or disables subnet pool-side emission for a subnet.
        ///
        /// This does not remove the subnet from emission share calculation and does not
        /// change `alpha_out`, owner cut, root proportion, pending server emission, or
        /// pending validator emission. It only zeros the pool-side `alpha_in`, `tao_in`,
        /// and `excess_tao` chain-buy paths.
        #[pallet::call_index(94)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_subnet_emission_enabled())]
        pub fn sudo_set_subnet_emission_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);

            pallet_subtensor::SubnetEmissionEnabled::<T>::insert(netuid, enabled);
            Self::deposit_event(Event::SubnetEmissionEnabledSet { netuid, enabled });
            log::debug!("SubnetEmissionEnabledSet( netuid: {netuid:?}, enabled: {enabled:?} )");

            Ok(())
        }

        /// Sets the miner collateral lock share (p) for a subnet: the share of
        /// the registration price that is staked to the registering hotkey and
        /// locked as collateral instead of burned. Normalized so `u16::MAX` =
        /// 100%; capped at 95% so the burned share stays positive. 0 disables
        /// collateral. Callable by root and subnet owner. Applies only to
        /// future registrations; standing collateral is never re-priced.
        #[pallet::call_index(98)]
        #[pallet::weight((<T as pallet::Config>::WeightInfo::sudo_set_collateral_lock_share(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_collateral_lock_share(
            origin: OriginFor<T>,
            netuid: NetUid,
            lock_share: u16,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::CollateralLockShare.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            ensure!(
                lock_share <= pallet_subtensor::MaxCollateralLockShare::<T>::get(),
                Error::<T>::CollateralLockShareTooHigh
            );

            pallet_subtensor::CollateralLockShare::<T>::insert(netuid, lock_share);
            Self::deposit_event(Event::CollateralLockShareSet { netuid, lock_share });
            log::debug!("CollateralLockShareSet( netuid: {netuid:?}, lock_share: {lock_share:?} )");

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::CollateralLockShare.into()],
            );

            Ok(())
        }

        /// Sets the miner collateral drain ratio (k) for a subnet: how much
        /// locked collateral is released per alpha of hotkey emission earned
        /// (miner incentive and validator dividends).
        /// Must be positive, at most 10. Callable by root and subnet owner.
        /// Snapshot per miner at registration; changing it never affects
        /// already-locked collateral.
        #[pallet::call_index(99)]
        #[pallet::weight((<T as pallet::Config>::WeightInfo::sudo_set_collateral_drain_ratio(), DispatchClass::Operational, Pays::Yes))]
        pub fn sudo_set_collateral_drain_ratio(
            origin: OriginFor<T>,
            netuid: NetUid,
            drain_ratio: U64F64,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::CollateralDrainRatio.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            ensure!(
                drain_ratio > U64F64::from_num(0)
                    && drain_ratio <= pallet_subtensor::MaxCollateralDrainRatio::<T>::get(),
                Error::<T>::CollateralDrainRatioOutOfBounds
            );

            pallet_subtensor::CollateralDrainRatio::<T>::insert(netuid, drain_ratio);
            Self::deposit_event(Event::CollateralDrainRatioSet {
                netuid,
                drain_ratio,
            });
            log::debug!(
                "CollateralDrainRatioSet( netuid: {netuid:?}, drain_ratio: {drain_ratio:?} )"
            );

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::CollateralDrainRatio.into()],
            );

            Ok(())
        }

        /// Sets the minimum TAO value through each basket trade leg, in rao. Root-only.
        /// Zero disables this additional floor; the general staking minimum still applies.
        #[pallet::call_index(113)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_min_trade_tao())]
        pub fn sudo_set_basket_min_trade_tao(
            origin: OriginFor<T>,
            min_trade_rao: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::BasketMinTradeTao::<T>::put(min_trade_rao);
            Self::deposit_event(Event::BasketMinTradeTaoSet { min_trade_rao });
            Ok(())
        }

        /// Sets entries of a subnet's emission weight vector
        /// `[burn, recycle, owner, validator, miner]`, each a `u64` share of `u64::MAX`.
        ///
        /// `uids` names the slots to write and `values` their new shares; slots that are
        /// not named keep their current value, and so do the subnet's gamma shares.
        /// The merged vector must satisfy every rule, each of which has its own error:
        /// `burn + recycle ≤ 33%`, `0 ≤ owner ≤ 33%` (lease-created subnets `≥ 18%`),
        /// `validator ≤ 50%`, `miner ≥ 33%`, and the five slots and the gamma shares
        /// must sum to exactly `u64::MAX`.
        ///
        /// Root is paid its baseline share of the subnet's emission (what root earns with
        /// the default validator share and the global `TaoWeight`) off the top of the
        /// validator slot every block, capped at the slot; alpha validators get the rest.
        /// The call fails if the new validator share is at or below that baseline right
        /// now. Callable by the subnet owner under the configured per-subnet rate limit
        /// (the first call is never rate-limited) or root (no rate limit). Both respect
        /// the admin freeze window.
        #[pallet::call_index(114)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_subnet_emission_weights())]
        pub fn sudo_set_subnet_emission_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            uids: Vec<u16>,
            values: Vec<u64>,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::EmissionWeights.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::do_set_subnet_emission_weights(netuid, uids, values)?;

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::EmissionWeights.into()],
            );
            Ok(())
        }

        /// Sets the basket concentration cap ([`pallet_subtensor::BasketConcentrationCap`]):
        /// the largest u16-normalized share (`u16::MAX` = 100%) of fund NAV any single
        /// holding may reach through a `swap_basket` buy. A cap of `u16::MAX / 16 + 1`
        /// forces traded funds to spread across at least 16 holdings. The check is skipped
        /// while fewer subnets exist on chain than the cap demands. Root-only.
        #[pallet::call_index(105)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_concentration_cap())]
        pub fn sudo_set_basket_concentration_cap(origin: OriginFor<T>, cap: u16) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(cap > 0, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketConcentrationCap::<T>::put(cap);
            Self::deposit_event(Event::BasketConcentrationCapSet { cap });
            log::debug!("BasketConcentrationCapSet( cap: {cap:?} )");
            Ok(())
        }

        /// Enables or disables validator basket trading (`swap_basket`) network-wide.
        /// Defaults OFF. Gates only the trade path: deposits, claims, dividend accrual,
        /// and reads are unaffected. Root-only.
        #[pallet::call_index(106)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_trading_enabled())]
        pub fn sudo_set_basket_trading_enabled(
            origin: OriginFor<T>,
            enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::BasketTradingEnabled::<T>::put(enabled);
            Self::deposit_event(Event::BasketTradingToggled { enabled });
            log::debug!("BasketTradingToggled( enabled: {enabled:?} )");
            Ok(())
        }

        /// Freezes or unfreezes basket trading for one validator hotkey
        /// ([`pallet_subtensor::BasketTradingFrozen`]), e.g. after a suspected key
        /// compromise. A frozen fund still accepts deposits and pays claims. Root-only.
        #[pallet::call_index(107)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_trading_frozen())]
        pub fn sudo_set_basket_trading_frozen(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            frozen: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            if frozen {
                pallet_subtensor::BasketTradingFrozen::<T>::insert(&hotkey, ());
            } else {
                pallet_subtensor::BasketTradingFrozen::<T>::remove(&hotkey);
            }
            log::debug!("BasketTradingFrozenSet( hotkey: {hotkey:?}, frozen: {frozen:?} )");
            Self::deposit_event(Event::BasketTradingFrozenSet { hotkey, frozen });
            Ok(())
        }

        /// Sets the basket daily turnover budget ([`pallet_subtensor::BasketDailyTurnoverCap`]):
        /// the capacity of each fund's `swap_basket` turnover bucket as a u16-normalized share
        /// of fund NAV (`u16::MAX` = 100%). The bucket refills over
        /// [`pallet_subtensor::BasketTradeRefillBlocks`], so at most one capacity can be traded
        /// at any instant. Root-only.
        #[pallet::call_index(108)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_daily_turnover_cap())]
        pub fn sudo_set_basket_daily_turnover_cap(
            origin: OriginFor<T>,
            cap: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(cap > 0, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketDailyTurnoverCap::<T>::put(cap);
            Self::deposit_event(Event::BasketDailyTurnoverCapSet { cap });
            log::debug!("BasketDailyTurnoverCapSet( cap: {cap:?} )");
            Ok(())
        }

        /// Sets the basket liquidity cap ([`pallet_subtensor::BasketLiquidityCap`]): the
        /// largest u16-normalized share of a subnet's alpha reserve (`u16::MAX` = 100%) a fund
        /// may hold on that subnet after a `swap_basket` buy. Bounds the fund's exposure to
        /// any one pool's liquidity: with cap `L` the value at risk on a pool with TAO
        /// reserve `R` is about `R × L² / (1 + L)`. Root-only.
        #[pallet::call_index(109)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_liquidity_cap())]
        pub fn sudo_set_basket_liquidity_cap(origin: OriginFor<T>, cap: u16) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(cap > 0, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketLiquidityCap::<T>::put(cap);
            Self::deposit_event(Event::BasketLiquidityCapSet { cap });
            log::debug!("BasketLiquidityCapSet( cap: {cap:?} )");
            Ok(())
        }

        /// Sets the four root-claim dust knobs at once. A claim does not sell a fund row
        /// whose whole holding is worth less than `min(row_cap_rao, row_bps × anchored NAV)`
        /// ([`pallet_subtensor::BasketClaimRowDustCapTao`],
        /// [`pallet_subtensor::BasketClaimRowDustBps`]), nor a row where the claimant's own
        /// slice is worth less than `slice_rao` ([`pallet_subtensor::BasketClaimSliceDustTao`]),
        /// provided that slice is worth at most `forfeit_cap_rao`
        /// ([`pallet_subtensor::BasketClaimForfeitCapTao`]) — all at the anchored mark; the
        /// skipped slices stay in the fund for the other holders. Zero turns the respective
        /// skip off (a zero cap turns every skip off). `row_bps` is at most 10_000 (100%).
        /// Declared at four times the sibling one-write basket setter's weight (four
        /// writes; a dedicated benchmark exists for CI to measure). Root-only.
        #[pallet::call_index(110)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_liquidity_cap().saturating_mul(4))]
        pub fn sudo_set_basket_claim_dust(
            origin: OriginFor<T>,
            row_cap_rao: u64,
            row_bps: u16,
            slice_rao: u64,
            forfeit_cap_rao: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(row_bps <= 10_000, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketClaimRowDustCapTao::<T>::put(row_cap_rao);
            pallet_subtensor::BasketClaimRowDustBps::<T>::put(row_bps);
            pallet_subtensor::BasketClaimSliceDustTao::<T>::put(slice_rao);
            pallet_subtensor::BasketClaimForfeitCapTao::<T>::put(forfeit_cap_rao);
            Self::deposit_event(Event::BasketClaimDustSet {
                row_cap_rao,
                row_bps,
                slice_rao,
                forfeit_cap_rao,
            });
            log::debug!(
                "BasketClaimDustSet( row_cap_rao: {row_cap_rao:?}, row_bps: {row_bps:?}, slice_rao: {slice_rao:?}, forfeit_cap_rao: {forfeit_cap_rao:?} )"
            );
            Ok(())
        }

        /// Enables or disables registration and signing for all hashed SR/ED and
        /// fixed/rotating ML-DSA accounts. Ordinary SR/ED signing is unaffected. Root-only.
        /// Defaults off. Disabling pauses existing accounts too; their records,
        /// generations, EVM aliases and restrictions on alternate authority remain.
        #[pallet::call_index(115)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_hashed_accounts_enabled())]
        pub fn sudo_set_hashed_accounts_enabled(
            origin: OriginFor<T>,
            enabled: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            HashedAccountsEnabled::<T>::put(enabled);
            Self::deposit_event(Event::HashedAccountsToggled { enabled });
            Ok(())
        }

        /// Sets the per-block cap on subnet epochs (dynamic tempo throttle).
        #[pallet::call_index(96)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_max_epochs_per_block())]
        pub fn sudo_set_max_epochs_per_block(
            origin: OriginFor<T>,
            max_epochs_per_block: u8,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(max_epochs_per_block >= 1, Error::<T>::ValueNotInBounds);
            pallet_subtensor::Pallet::<T>::set_max_epochs_per_block(max_epochs_per_block);

            Ok(())
        }

        /// Sets the account that feeds the TAO/USD price; `None` removes it. The stored price
        /// is cleared, so the next feed is accepted as it is. Root-only.
        #[pallet::call_index(116)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_tao_usd_price_oracle())]
        pub fn sudo_set_tao_usd_price_oracle(
            origin: OriginFor<T>,
            oracle: Option<T::AccountId>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::TaoUsdPriceOracle::<T>::set(oracle.clone());
            pallet_subtensor::TaoUsdPrice::<T>::kill();
            log::debug!("TaoUsdPriceOracleSet( oracle: {oracle:?} )");
            Self::deposit_event(Event::TaoUsdPriceOracleSet { oracle });
            Ok(())
        }

        /// Enables or disables gamma minting on a subnet. Callable by the subnet owner or
        /// root; the root subnet is refused.
        #[pallet::call_index(117)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_subnet_gamma_enabled())]
        pub fn sudo_set_subnet_gamma_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::SubnetGammaEnabled.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            pallet_subtensor::SubnetGammaEnabled::<T>::insert(netuid, enabled);

            Self::deposit_event(Event::SubnetGammaEnabledSet { netuid, enabled });
            log::debug!("SubnetGammaEnabledSet( netuid: {netuid:?}, enabled: {enabled:?} )");
            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::SubnetGammaEnabled.into()],
            );
            Ok(())
        }

        /// Enables or disables gamma minting network-wide; a subnet also needs its own flag.
        /// Root-only.
        #[pallet::call_index(118)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_gamma_enabled())]
        pub fn sudo_set_gamma_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::GammaEnabled::<T>::put(enabled);
            Self::deposit_event(Event::GammaEnabledSet { enabled });
            log::debug!("GammaEnabledSet( enabled: {enabled:?} )");
            Ok(())
        }

        /// Sets the permanent reserve for future classical, PQ, and protected derived
        /// account registrations. Existing reserves remain unchanged. Root-only; zero
        /// permits registration without a reserve.
        #[pallet::call_index(119)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_hashed_account_registration_deposit())]
        pub fn sudo_set_hashed_account_registration_deposit(
            origin: OriginFor<T>,
            value: TaoBalance,
        ) -> DispatchResult {
            ensure_root(origin)?;
            T::RegistrationDeposit::set(value);
            Self::deposit_event(Event::HashedAccountRegistrationDepositSet { value });
            Ok(())
        }

        /// Replaces a subnet's whole emission split: the burn, recycle, owner, validator and
        /// miner shares and the shares of whitelisted subnets' gamma, each a `u64` share of
        /// `u64::MAX`, slots in strictly ascending order. A slot left out is zero.
        ///
        /// Every rule of [`Call::sudo_set_subnet_emission_weights`] applies, with the gamma
        /// shares counted in the sum. There are at most 16 gamma shares, each at most 10% to a
        /// whitelisted subnet with gamma enabled, other than this one. A gamma share that leaves
        /// the split moves its unconverted alpha to the subnet's miners. Callable by the subnet
        /// owner, under the same rate limit as [`Call::sudo_set_subnet_emission_weights`], or
        /// root; both respect the admin freeze window.
        #[pallet::call_index(120)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_subnet_emission_weights_v2()
            .saturating_add(T::DbWeight::get().reads_writes(
                u64::from(pallet_subtensor::MAX_EMISSION_SLOTS).saturating_mul(4),
                u64::from(pallet_subtensor::MAX_EMISSION_SLOTS).saturating_mul(2).saturating_add(1),
            )))]
        pub fn sudo_set_subnet_emission_weights_v2(
            origin: OriginFor<T>,
            netuid: NetUid,
            split: pallet_subtensor::EmissionSplit,
        ) -> DispatchResult {
            let maybe_owner = pallet_subtensor::Pallet::<T>::ensure_sn_owner_or_root_with_limits(
                origin,
                netuid,
                &[Hyperparameter::EmissionWeights.into()],
            )?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;

            pallet_subtensor::Pallet::<T>::do_set_subnet_emission_weights_v2(netuid, split)?;

            pallet_subtensor::Pallet::<T>::record_owner_rl(
                maybe_owner,
                netuid,
                &[Hyperparameter::EmissionWeights.into()],
            );
            Ok(())
        }

        /// Whitelists a subnet for gamma emission, so subnets may give it gamma shares, or
        /// removes it, which moves every share of it to its subnet's miner slot. Root-only.
        #[pallet::call_index(121)]
        #[pallet::weight({
            let weight = <T as Config>::WeightInfo::sudo_set_subnet_gamma_emission_whitelisted();
            if *whitelisted {
                weight
            } else {
                weight.saturating_add(
                    pallet_subtensor::Pallet::<T>::remove_gamma_emission_target_weight(),
                )
            }
        })]
        pub fn sudo_set_subnet_gamma_emission_whitelisted(
            origin: OriginFor<T>,
            netuid: NetUid,
            whitelisted: bool,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            ensure!(!netuid.is_root(), Error::<T>::NotPermittedOnRootSubnet);
            if whitelisted {
                pallet_subtensor::SubnetGammaEmissionWhitelisted::<T>::insert(netuid, true);
            } else {
                pallet_subtensor::Pallet::<T>::remove_gamma_emission_target(netuid);
            }
            Self::deposit_event(Event::SubnetGammaEmissionWhitelistedSet {
                netuid,
                whitelisted,
            });
            Ok(())
        }
        /// Sets the maximum number of timelocked commitments a hotkey may queue in
        /// one Yuma subnet mechanism and commit epoch. Zero pauses new admissions;
        /// already queued commitments remain eligible to reveal. Root-only.
        #[pallet::call_index(122)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_max_timelocked_commits_per_hotkey())]
        pub fn sudo_set_max_timelocked_commits_per_hotkey(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_commits: u8,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                pallet_subtensor::Pallet::<T>::if_subnet_exist(netuid),
                Error::<T>::SubnetDoesNotExist
            );
            pallet_subtensor::Pallet::<T>::set_max_timelocked_commits_per_hotkey(
                netuid,
                max_commits,
            );
            Ok(())
        }

        /// Sets the maximum deviation of a `swap_basket` leg from its configured price
        /// reference, in basis points. Must be greater than zero and at most 10_000 (100%).
        /// Defaults to 200 (2%). Root-only.
        #[pallet::call_index(128)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_trade_max_slippage_bps())]
        pub fn sudo_set_basket_trade_max_slippage_bps(
            origin: OriginFor<T>,
            bps: u16,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(bps > 0 && bps <= 10_000, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketTradeMaxSlippageBps::<T>::put(bps);
            Self::deposit_event(Event::BasketTradeMaxSlippageBpsSet { bps });
            log::debug!("BasketTradeMaxSlippageBpsSet( bps: {bps:?} )");
            Ok(())
        }

        /// Sets the number of blocks over which a `swap_basket` turnover bucket fully
        /// refills and destination-pool flow usage decays to zero. Defaults to 7200 blocks;
        /// zero is rejected. Root-only.
        #[pallet::call_index(129)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_trade_refill_blocks())]
        pub fn sudo_set_basket_trade_refill_blocks(
            origin: OriginFor<T>,
            blocks: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(blocks > 0, Error::<T>::ValueNotInBounds);
            pallet_subtensor::BasketTradeRefillBlocks::<T>::put(blocks);
            Self::deposit_event(Event::BasketTradeRefillBlocksSet { blocks });
            log::debug!("BasketTradeRefillBlocksSet( blocks: {blocks:?} )");
            Ok(())
        }

        /// Selects the price reference for `swap_basket` leg bounds: the legacy strictest of
        /// the slow EMA, fast EMA, and spot (default), or current spot only. Root-only.
        #[pallet::call_index(130)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_basket_trade_price_reference())]
        pub fn sudo_set_basket_trade_price_reference(
            origin: OriginFor<T>,
            reference: pallet_subtensor::BasketTradePriceReference,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::BasketTradePriceReferenceMode::<T>::put(reference);
            Self::deposit_event(Event::BasketTradePriceReferenceSet { reference });
            log::debug!("BasketTradePriceReferenceSet( reference: {reference:?} )");
            Ok(())
        }

        /// Enable or disable the optional burn for one commitment channel.
        #[pallet::call_index(123)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_commit_burn())]
        pub fn sudo_set_commit_burn_enabled(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            enabled: bool,
        ) -> DispatchResult {
            Self::mutate_commit_burn(origin, netuid, mecid, channel, |config| {
                config.enabled = enabled;
                Ok(())
            })
        }

        /// Set the commitment burn floor.
        #[pallet::call_index(124)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_commit_burn())]
        pub fn sudo_set_commit_burn_min(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            value: TaoBalance,
        ) -> DispatchResult {
            Self::mutate_commit_burn(origin, netuid, mecid, channel, |config| {
                ensure!(value <= config.max_burn, Error::<T>::InvalidValue);
                config.min_burn = value;
                config.burn = config.burn.max(value);
                Ok(())
            })
        }

        /// Set the commitment burn ceiling.
        #[pallet::call_index(125)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_commit_burn())]
        pub fn sudo_set_commit_burn_max(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            value: TaoBalance,
        ) -> DispatchResult {
            Self::mutate_commit_burn(origin, netuid, mecid, channel, |config| {
                ensure!(value >= config.min_burn, Error::<T>::InvalidValue);
                config.max_burn = value;
                config.burn = config.burn.min(value);
                Ok(())
            })
        }

        /// Set the commitment burn half-life in blocks.
        #[pallet::call_index(126)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_commit_burn())]
        pub fn sudo_set_commit_burn_half_life(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            value: u16,
        ) -> DispatchResult {
            ensure!(
                value > 0 && value <= pallet_subtensor::MaxBurnHalfLife::<T>::get(),
                Error::<T>::InvalidValue
            );
            Self::mutate_commit_burn(origin, netuid, mecid, channel, |config| {
                config.half_life = value;
                Ok(())
            })
        }

        /// Set the commitment burn multiplier, using registration's `[1, 3]` bounds.
        #[pallet::call_index(127)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_commit_burn())]
        pub fn sudo_set_commit_burn_increase_mult(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            value: U64F64,
        ) -> DispatchResult {
            ensure!((1..=3).contains(&value), Error::<T>::InvalidValue);
            Self::mutate_commit_burn(origin, netuid, mecid, channel, |config| {
                config.increase_mult = value;
                Ok(())
            })
        }

        /// Sets the global per-subnet rate limit for owner updates to the emission weight
        /// vector, in blocks. Defaults to 360 (one default tempo). Zero disables the limit.
        /// Root remains exempt and each subnet's first owner call is always allowed.
        #[pallet::call_index(131)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_subnet_emission_weights_rate_limit())]
        pub fn sudo_set_subnet_emission_weights_rate_limit(
            origin: OriginFor<T>,
            rate_limit: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::SubnetEmissionWeightsRateLimit::<T>::put(rate_limit);
            Self::deposit_event(Event::SubnetEmissionWeightsRateLimitSet { rate_limit });
            log::debug!("SubnetEmissionWeightsRateLimitSet( rate_limit: {rate_limit:?} )");
            Ok(())
        }

        /// Stage a PQ authority pair and its economic account after real PoP checks.
        #[pallet::call_index(132)]
        #[pallet::weight(<T as Config>::WeightInfo::register_pq_authority())]
        #[frame_support::transactional]
        pub fn register_pq_authority(
            origin: OriginFor<T>,
            account: T::AccountId,
            aura: <T as pallet::Config>::AuthorityId,
            aura_pop: BoundedVec<u8, ConstU32<PQ_POP_SIGNATURE_LEN>>,
            grandpa: sp_consensus_grandpa::AuthorityId,
            grandpa_pop: BoundedVec<u8, ConstU32<PQ_POP_SIGNATURE_LEN>>,
        ) -> DispatchResult {
            ensure_root(origin)?;
            // Block staging while a cancellable rotation is pending (use
            // `cancel_pq_consensus_activation` first) or while GRANDPA already
            // has an in-flight change. Once either Aura has enacted before GRANDPA
            // signals (#38) or GRANDPA has signaled/enacted before Aura activates,
            // normal cancellation is unavailable, so allow staging a replacement
            // roster for `force_activate_pq_consensus`.
            let cancellable_rotation_pending = PendingGrandpaRotation::<T>::exists()
                && PendingAuraAccounts::<T>::get()
                    .is_some_and(|(aura_slot, _)| T::Aura::current_slot() < aura_slot)
                && T::Aura::pending_authorities().is_some();
            ensure!(
                !cancellable_rotation_pending && !T::Grandpa::has_pending_change(),
                Error::<T>::PqConsensusAlreadyActivated
            );
            // All four PQ consensus schemes (SLH-DSA-SHAKE-128s, ML-DSA-44/65/87) are supported.
            ensure!(
                aura.scheme().is_some() && grandpa.scheme() == aura.scheme(),
                Error::<T>::InvalidPqProofOfPossession
            );
            ensure!(
                aura.raw_public_bytes() != grandpa.raw_public_bytes(),
                Error::<T>::DuplicatePqAuthority
            );
            ensure!(
                Self::verify_pq_pop(&account, &aura, &aura_pop)
                    && Self::verify_pq_pop(&account, &grandpa, &grandpa_pop),
                Error::<T>::InvalidPqProofOfPossession
            );

            PqAuthorityRegistrations::<T>::try_mutate(|registrations| {
                ensure!(
                    !registrations.iter().any(|entry| {
                        entry.aura == aura
                            || entry.grandpa == grandpa
                            || entry.account == account
                            || entry.aura.to_raw_vec() == grandpa.to_raw_vec()
                            || entry.grandpa.to_raw_vec() == aura.to_raw_vec()
                    }),
                    Error::<T>::DuplicatePqAuthority
                );
                registrations
                    .try_push(PqAuthorityRegistration {
                        account: account.clone(),
                        aura: aura.clone(),
                        grandpa: grandpa.clone(),
                    })
                    .map_err(|_| Error::<T>::ValueNotInBounds)?;
                Ok::<(), Error<T>>(())
            })?;

            Self::deposit_event(Event::PqAuthorityRegistered {
                account,
                aura,
                grandpa,
            });
            Ok(())
        }

        /// Schedule the staged PQ authority set for delayed Aura and GRANDPA enactment,
        /// verifying an exact match against `expected_authorities` so neither a missing
        /// registration nor a leftover registration from an earlier rotation can slip in.
        #[pallet::call_index(133)]
        #[pallet::weight(<T as Config>::WeightInfo::activate_pq_consensus(
            expected_authorities.len().max(PqAuthorityRegistrations::<T>::get().len()) as u32
        ))]
        #[frame_support::transactional]
        #[allow(clippy::type_complexity)]
        pub fn activate_pq_consensus(
            origin: OriginFor<T>,
            aura_from_slot: Slot,
            grandpa_change_delay: BlockNumberFor<T>,
            expected_authorities: BoundedVec<
                (
                    T::AccountId,
                    <T as pallet::Config>::AuthorityId,
                    sp_consensus_grandpa::AuthorityId,
                ),
                T::MaxAuthorities,
            >,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                !Self::has_pending_pq_rotation(),
                Error::<T>::PqConsensusChangeAlreadySignaled
            );
            ensure!(
                !grandpa_change_delay.is_zero(),
                Error::<T>::PqGrandpaSignalNotInFuture
            );
            let now = frame_system::Pallet::<T>::block_number();
            let enact_at = now
                .checked_add(&grandpa_change_delay)
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            let current_slot = T::Aura::current_slot();
            Self::ensure_aura_lead_time(current_slot, aura_from_slot)?;
            let next_set_id = T::Grandpa::current_set_id()
                .checked_add(1)
                .ok_or(Error::<T>::PqGrandpaSetIdOverflow)?;
            let registrations = PqAuthorityRegistrations::<T>::get();
            let (next_aura, staged_accounts, grandpa) =
                Self::prepare_pq_set(&registrations, &expected_authorities)?;

            let previous_activation = (PqAuraFromSlot::<T>::get(), PqGrandpaFromSetId::<T>::get());
            let is_initial_pq = previous_activation.1.is_none();

            ensure!(
                T::Aura::schedule_authorities_change(aura_from_slot, next_aura),
                Error::<T>::IncompletePqAuthoritySet
            );
            PendingAuraAccounts::<T>::put((aura_from_slot, staged_accounts));
            PendingGrandpaRotation::<T>::put((enact_at, grandpa, is_initial_pq));
            PqPreviousActivation::<T>::put(previous_activation);

            if PqAuraFromSlot::<T>::get().is_none_or(|existing| current_slot < existing) {
                PqAuraFromSlot::<T>::put(aura_from_slot);
            }
            if PqGrandpaFromSetId::<T>::get().is_none() {
                PqGrandpaFromSetId::<T>::put(next_set_id);
            }
            // The registered set has been consumed. A subsequent rotation must stage a
            // complete new set rather than accidentally inheriting these registrations.
            PqAuthorityRegistrations::<T>::kill();
            Self::deposit_event(Event::PqConsensusActivated {
                aura_from_slot,
                grandpa_from_set_id: next_set_id,
                grandpa_change_delay,
            });
            Ok(())
        }

        /// Cancel a pending non-forced PQ activation before Aura enacts or GRANDPA signals.
        #[pallet::call_index(134)]
        #[pallet::weight(<T as Config>::WeightInfo::cancel_pq_consensus_activation())]
        #[frame_support::transactional]
        pub fn cancel_pq_consensus_activation(origin: OriginFor<T>) -> DispatchResult {
            ensure_root(origin)?;
            let Some((_enact_at, _grandpa, is_initial_pq)) = PendingGrandpaRotation::<T>::get()
            else {
                ensure!(
                    !PendingAuraAccounts::<T>::exists()
                        && T::Aura::pending_authorities().is_none()
                        && !T::Grandpa::has_pending_change()
                        && PqGrandpaFromSetId::<T>::get().is_none()
                        && PqAuraFromSlot::<T>::get().is_none(),
                    Error::<T>::PqConsensusChangeAlreadySignaled
                );
                return Ok(());
            };
            let Some((aura_slot, _)) = PendingAuraAccounts::<T>::get() else {
                return Err(Error::<T>::PqConsensusChangeAlreadySignaled.into());
            };
            ensure!(
                T::Aura::current_slot() < aura_slot && T::Aura::pending_authorities().is_some(),
                Error::<T>::PqConsensusChangeAlreadySignaled
            );

            T::Aura::cancel_scheduled_authorities_change();
            PendingAuraAccounts::<T>::kill();
            PendingGrandpaRotation::<T>::kill();
            if let Some((prev_aura, prev_grandpa)) = PqPreviousActivation::<T>::take() {
                PqAuraFromSlot::<T>::set(prev_aura);
                PqGrandpaFromSetId::<T>::set(prev_grandpa);
            } else if is_initial_pq {
                PqAuraFromSlot::<T>::kill();
                PqGrandpaFromSetId::<T>::kill();
            }
            Self::deposit_event(Event::PqConsensusActivationCancelled);
            Ok(())
        }

        /// Schedule a forced PQ GRANDPA recovery alongside a coordinated Aura authority update,
        /// verifying an exact match against `expected_authorities`.
        #[pallet::call_index(135)]
        #[pallet::weight(<T as Config>::WeightInfo::force_activate_pq_consensus(
            expected_authorities.len().max(PqAuthorityRegistrations::<T>::get().len()) as u32
        ))]
        #[frame_support::transactional]
        #[allow(clippy::type_complexity)]
        pub fn force_activate_pq_consensus(
            origin: OriginFor<T>,
            aura_from_slot: Slot,
            grandpa_change_delay: BlockNumberFor<T>,
            median_last_finalized: BlockNumberFor<T>,
            expected_authorities: BoundedVec<
                (
                    T::AccountId,
                    <T as pallet::Config>::AuthorityId,
                    sp_consensus_grandpa::AuthorityId,
                ),
                T::MaxAuthorities,
            >,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                !T::Grandpa::has_pending_change(),
                Error::<T>::PqConsensusChangeAlreadySignaled
            );
            let now = frame_system::Pallet::<T>::block_number();
            now.checked_add(&grandpa_change_delay)
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            let twice_delay = grandpa_change_delay
                .checked_mul(&2u32.into())
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            now.checked_add(&twice_delay)
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            ensure!(median_last_finalized <= now, Error::<T>::InvalidValue);
            let current_slot = T::Aura::current_slot();
            Self::ensure_aura_lead_time(current_slot, aura_from_slot)?;
            let current_set_id = T::Grandpa::current_set_id();
            let next_set_id = current_set_id
                .checked_add(1)
                .ok_or(Error::<T>::PqGrandpaSetIdOverflow)?;
            let previous_aura = PqAuraFromSlot::<T>::get();
            let previous_grandpa = PqGrandpaFromSetId::<T>::get();
            ensure!(
                previous_aura.is_some_and(|slot| current_slot >= slot)
                    || previous_grandpa.is_some_and(|set| current_set_id >= set),
                Error::<T>::PqConsensusAuthorityChangeForbidden
            );
            let registrations = PqAuthorityRegistrations::<T>::get();
            let (next_aura, staged_accounts, grandpa) =
                Self::prepare_pq_set(&registrations, &expected_authorities)?;

            // Clear any un-signaled non-forced pending rotation before scheduling forced recovery.
            PendingGrandpaRotation::<T>::kill();
            PendingAuraAccounts::<T>::kill();
            PqPreviousActivation::<T>::kill();
            T::Aura::cancel_scheduled_authorities_change();

            T::Grandpa::schedule_change(
                grandpa,
                grandpa_change_delay,
                Some(median_last_finalized),
            )?;
            ensure!(
                T::Aura::schedule_authorities_change(aura_from_slot, next_aura),
                Error::<T>::IncompletePqAuthoritySet
            );
            PendingAuraAccounts::<T>::put((aura_from_slot, staged_accounts));
            if previous_aura.is_none_or(|existing| current_slot < existing) {
                PqAuraFromSlot::<T>::put(aura_from_slot);
            }
            if previous_grandpa.is_none_or(|existing| current_set_id < existing) {
                PqGrandpaFromSetId::<T>::put(next_set_id);
            }
            PqAuthorityRegistrations::<T>::kill();
            Self::deposit_event(Event::PqConsensusForceActivated {
                aura_from_slot,
                grandpa_from_set_id: next_set_id,
                grandpa_change_delay,
                median_last_finalized,
            });
            Ok(())
        }

        /// Clear all staged PQ authority registrations without touching live authorities or accounts.
        #[pallet::call_index(136)]
        #[pallet::weight(<T as Config>::WeightInfo::clear_pq_authority_registrations())]
        pub fn clear_pq_authority_registrations(origin: OriginFor<T>) -> DispatchResult {
            ensure_root(origin)?;
            PqAuthorityRegistrations::<T>::kill();
            Self::deposit_event(Event::PqAuthorityRegistrationsCleared);
            Ok(())
        }

        /// Remove a single staged PQ authority registration by Aura key without touching live accounts.
        #[pallet::call_index(137)]
        #[pallet::weight(<T as Config>::WeightInfo::remove_pq_authority())]
        pub fn remove_pq_authority(
            origin: OriginFor<T>,
            aura: <T as pallet::Config>::AuthorityId,
        ) -> DispatchResult {
            ensure_root(origin)?;
            PqAuthorityRegistrations::<T>::try_mutate(|registrations| {
                let pos = registrations
                    .iter()
                    .position(|entry| entry.aura == aura)
                    .ok_or(Error::<T>::InvalidValue)?;
                registrations.remove(pos);
                Ok::<(), Error<T>>(())
            })?;
            Self::deposit_event(Event::PqAuthorityRemoved { aura });
            Ok(())
        }

        /// Sets the annual pool liquidity tax in basis points (default 0 = off).
        /// Applied each block to every non-root subnet's TAO and alpha reserves at a
        /// matched fraction so the pool price does not change. Root only. `bps` must be
        /// at most 5_000.
        #[pallet::call_index(140)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_pool_liquidity_tax_bps())]
        pub fn sudo_set_pool_liquidity_tax_bps(origin: OriginFor<T>, bps: u16) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_pool_liquidity_tax_bps(bps)
        }

        /// Sets the exact EMA half-life (blocks) of the measured alpha-staker yield used
        /// by lending shorts (`a = 1 − 2^(−tempo/H)`). Default 50_400 = 7 days. Must be
        /// at least 1.
        #[pallet::call_index(141)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_staker_yield_half_life_blocks())]
        pub fn sudo_set_staker_yield_half_life_blocks(
            origin: OriginFor<T>,
            blocks: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_staker_yield_half_life_blocks(blocks)
        }

        /// Sets the global TAO removal mode for every recycle_or_burn site (fees, dust,
        /// swaps, lending custody, pool-tax TAO, root registration, leftover emission).
        /// - `Burn` (default): Balances issuance falls; Subtensor `TotalIssuance` does not.
        /// - `Recycle`: both fall (legacy re-mintable behaviour).
        /// Root only.
        #[pallet::call_index(142)]
        #[pallet::weight(<T as pallet::Config>::WeightInfo::sudo_set_tao_removal_mode())]
        pub fn sudo_set_tao_removal_mode(
            origin: OriginFor<T>,
            mode: pallet_subtensor::TaoRemovalMode,
        ) -> DispatchResult {
            ensure_root(origin)?;
            pallet_subtensor::Pallet::<T>::set_tao_removal_mode(mode)
        }

        /// Set native weight fee in Perbill parts. Zero disables this component.
        #[pallet::call_index(157)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn sudo_set_weight_fee(origin: OriginFor<T>, parts: u32) -> DispatchResult {
            ensure_root(origin)?;
            subtensor_transaction_fee::transaction_fee_parameters::WeightFeePerRefTime::<T>::put(
                sp_runtime::Perbill::from_parts(parts),
            );
            Ok(())
        }

        /// Set native length fee in Perbill parts. Zero disables this component.
        #[pallet::call_index(158)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn sudo_set_length_fee(origin: OriginFor<T>, parts: u32) -> DispatchResult {
            ensure_root(origin)?;
            subtensor_transaction_fee::transaction_fee_parameters::LengthFeePerByte::<T>::put(
                sp_runtime::Perbill::from_parts(parts),
            );
            Ok(())
        }

        /// Set the native fee multiplier and update the active multiplier immediately.
        #[pallet::call_index(160)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 2))]
        pub fn sudo_set_minimum_fee_multiplier(
            origin: OriginFor<T>,
            multiplier: sp_runtime::FixedU128,
        ) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                multiplier <= sp_runtime::FixedU128::from_u32(1),
                Error::<T>::InvalidValue
            );
            subtensor_transaction_fee::transaction_fee_parameters::MinimumFeeMultiplier::<T>::put(
                multiplier,
            );
            pallet_transaction_payment::NextFeeMultiplier::<T>::put(multiplier);
            Ok(())
        }

        /// Set the global fallback swap fee. Explicit per-subnet rates are unchanged.
        #[pallet::call_index(161)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn sudo_set_default_swap_fee_rate(origin: OriginFor<T>, rate: u16) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                rate <= <T as pallet_subtensor_swap::Config>::MaxFeeRate::get(),
                Error::<T>::InvalidValue
            );
            pallet_subtensor_swap::DefaultFeeRateStore::<T>::put(rate);
            Ok(())
        }

        /// Set the coldkey-swap cost. Zero makes future swaps free.
        #[pallet::call_index(162)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn sudo_set_coldkey_swap_cost(
            origin: OriginFor<T>,
            cost: TaoBalance,
        ) -> DispatchResult {
            ensure_root(origin)?;
            subtensor_transaction_fee::transaction_fee_parameters::ColdkeySwapCost::<T>::put(cost);
            Ok(())
        }

        /// Set the per-subnet hotkey-swap cost. Zero makes future swaps free.
        #[pallet::call_index(163)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn sudo_set_hotkey_swap_cost(origin: OriginFor<T>, cost: TaoBalance) -> DispatchResult {
            ensure_root(origin)?;
            subtensor_transaction_fee::transaction_fee_parameters::HotkeySwapCost::<T>::put(cost);
            Ok(())
        }
    }

    impl<T: Config> Pallet<T> {
        fn mutate_commit_burn(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            channel: u8,
            update: impl FnOnce(&mut pallet_commitments::CommitBurnParameters) -> DispatchResult,
        ) -> DispatchResult {
            // Commit-burn setup uses one Hyperparameter::CommitBurn key for all five
            // channel setters. Skip owner hyperparam rate-limiting so owners can
            // configure multiple channels in one window; keep owner/root + admin window.
            pallet_subtensor::Pallet::<T>::ensure_subnet_owner_or_root(origin, netuid)?;
            pallet_subtensor::Pallet::<T>::ensure_admin_window_open(netuid)?;
            pallet_subtensor::Pallet::<T>::ensure_mechanism_exists(netuid, mecid)?;
            let index = pallet_subtensor::Pallet::<T>::get_mechanism_storage_index(netuid, mecid);
            let mut config = if let Some(current) =
                pallet_subtensor::Pallet::<T>::get_commit_burn(netuid, mecid, channel)
            {
                current
            } else {
                pallet_commitments::CommitBurnConfig::<T>::get((index, channel)).unwrap_or(
                    pallet_commitments::CommitBurnParameters {
                        enabled: false,
                        burn: TaoBalance::ZERO,
                        min_burn: TaoBalance::ZERO,
                        max_burn: TaoBalance::ZERO,
                        half_life: 1,
                        increase_mult: U64F64::from_num(1),
                        last_update_block: pallet_subtensor::Pallet::<T>::get_current_block_as_u64(
                        ),
                    },
                )
            };
            config.last_update_block = pallet_subtensor::Pallet::<T>::get_current_block_as_u64();
            update(&mut config)?;
            pallet_commitments::CommitBurnConfig::<T>::insert((index, channel), config);
            Self::deposit_event(Event::CommitBurnConfigSet {
                netuid,
                mecid,
                channel,
            });
            Ok(())
        }
    }
}

// PQ signing is explicit in the node keystore; there is no fixed-size application pair.
// Interfaces to interact with other pallets
use sp_runtime::BoundedVec;

pub trait AuraInterface<AuthorityId, MaxAuthorities> {
    fn change_authorities(new: BoundedVec<AuthorityId, MaxAuthorities>);
    fn schedule_authorities_change(
        activate_at: Slot,
        new: BoundedVec<AuthorityId, MaxAuthorities>,
    ) -> bool;
    fn cancel_scheduled_authorities_change();
    fn pending_authorities() -> Option<(Slot, BoundedVec<AuthorityId, MaxAuthorities>)>;
    fn authorities() -> BoundedVec<AuthorityId, MaxAuthorities>;
    fn current_slot() -> Slot;
}

impl<A, M> AuraInterface<A, M> for () {
    fn change_authorities(_: BoundedVec<A, M>) {}
    fn schedule_authorities_change(_: Slot, _: BoundedVec<A, M>) -> bool {
        true
    }
    fn cancel_scheduled_authorities_change() {}
    fn pending_authorities() -> Option<(Slot, BoundedVec<A, M>)> {
        None
    }
    fn authorities() -> BoundedVec<A, M> {
        BoundedVec::new()
    }
    fn current_slot() -> Slot {
        Slot::from(0)
    }
}

pub trait GrandpaInterface<Runtime>
where
    Runtime: frame_system::Config,
{
    fn authorities() -> AuthorityList;
    fn current_set_id() -> SetId;
    fn has_pending_change() -> bool;
    fn schedule_change(
        next_authorities: AuthorityList,
        in_blocks: BlockNumberFor<Runtime>,
        forced: Option<BlockNumberFor<Runtime>>,
    ) -> DispatchResult;
}

impl<R> GrandpaInterface<R> for ()
where
    R: frame_system::Config,
{
    fn authorities() -> AuthorityList {
        Vec::new()
    }
    fn current_set_id() -> SetId {
        0
    }
    fn has_pending_change() -> bool {
        false
    }
    fn schedule_change(
        _next_authorities: AuthorityList,
        _in_blocks: BlockNumberFor<R>,
        _forced: Option<BlockNumberFor<R>>,
    ) -> DispatchResult {
        Ok(())
    }
}
