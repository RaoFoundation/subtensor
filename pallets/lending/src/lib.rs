//! Synthetic-mint shorts on subnet pools.
//!
//! The normative spec is `docs/lending/SPEC-v2.3.md`. A short mints alpha, sells it into the
//! subnet's pool and locks the proceeds and the holder's collateral in a custody account. It
//! owes the alpha back and pays interest on its value at the pool's spot price. It ends by a
//! close, an expiry, a default or the dissolution of its subnet.
//!
//! The pallet keeps no price average and no pool of its own. Inside lending the price is the
//! pool's spot price; a dissolution settles at the subnet's moving price. The pallet reads
//! both, the live pool and the emission set from `pallet_subtensor`, and trades through its
//! swap, so every quote and every execution use the one curve the chain trades on.
//!
//! - [`positions`]: `open_short`, `add_collateral`, `close_short` and the buy-back they share
//!   with the paths below;
//! - [`interest`]: the debt index interest accrues on, the due index, the scheduled charge
//!   and the default;
//! - [`expiry`]: the expiry index and the automatic close;
//! - [`dissolution`]: the settlement of a dissolved subnet's shorts;
//! - [`hooks`]: what `pallet_subtensor` calls (`LendingInterface`);
//! - [`params`]: the root-settable parameters;
//! - [`custody`]: custody accounts and the TAO operations that cannot fail;
//! - [`math`]: the numeric core;
//! - [`views`]: the runtime API.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "runtime-benchmarks")]
pub mod benchmarking;
pub mod custody;
pub mod dissolution;
pub mod expiry;
pub mod hooks;
pub mod interest;
pub mod math;
pub mod migrations;
pub mod params;
pub mod positions;
pub mod types;
pub mod views;
pub mod weights;

// Always built: the tests run the invariants after every scenario.
mod try_state;

#[cfg(test)]
mod tests;

pub use pallet::*;
pub use weights::WeightInfo;

/// Builds the state the benchmarks need and that only the runtime can reach.
#[cfg(feature = "runtime-benchmarks")]
pub trait BenchmarkHelper {
    /// Makes a block author known and able to receive swap fees, so the benchmarks measure
    /// the fee transfer of every swap leg.
    fn setup_block_author();
}

#[cfg(feature = "runtime-benchmarks")]
impl BenchmarkHelper for () {
    fn setup_block_author() {}
}

// The pallet macros expand to `expect` on storage and error metadata.
#[allow(clippy::expect_used)]
#[frame_support::pallet]
pub mod pallet {
    use frame_support::{PalletId, pallet_prelude::*};
    use frame_system::pallet_prelude::*;
    use subtensor_runtime_common::NetUid;

    use crate::{
        WeightInfo,
        expiry::BlockKey,
        math::Price,
        migrations,
        params::{LendingParams, ShortParams, WorkBudgets},
        types::{DebtIndex, Position, Settlement},
    };

    /// Storage layout version.
    const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

    #[pallet::pallet]
    #[pallet::storage_version(STORAGE_VERSION)]
    pub struct Pallet<T>(_);

    #[pallet::config]
    pub trait Config:
        frame_system::Config + pallet_subtensor::Config + pallet_subtensor_swap::Config
    {
        /// Weight information for the calls and hooks of this pallet.
        type WeightInfo: WeightInfo;

        /// Seed of the custody accounts.
        #[pallet::constant]
        type PalletId: Get<PalletId>;

        /// The most shorts one coldkey may hold, one per subnet. An open enforces it; it
        /// bounds the re-key of a coldkey swap.
        #[pallet::constant]
        type MaxPositionsPerHolder: Get<u32>;

        /// Hard maximum of `WorkBudgets::max_charges_per_block`: the most scheduled interest
        /// charges a block runs, whatever root sets. Set from the benchmarks.
        #[pallet::constant]
        type MaxChargesPerBlockLimit: Get<u32>;

        /// Hard maximum of `WorkBudgets::max_expiries_per_block`. Set from the benchmarks.
        #[pallet::constant]
        type MaxExpiriesPerBlockLimit: Get<u32>;

        /// Hard maximum of `WorkBudgets::settlement_batch_size`. Set from the benchmarks.
        #[pallet::constant]
        type MaxSettlementBatchLimit: Get<u32>;

        /// Builds the state the benchmarks need and that only the runtime can reach.
        #[cfg(feature = "runtime-benchmarks")]
        type BenchmarkHelper: crate::BenchmarkHelper;
    }

    /// The one switch of `open_short`. Closing, adding collateral, interest, defaults, expiry
    /// and dissolution settlement do not read it. False until root turns it on.
    #[pallet::storage]
    pub type IsShortingEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// Live short parameters. Written when the pallet is initialised and by
    /// `set_short_params`.
    #[pallet::storage]
    pub type ShortParamsStore<T> = StorageValue<_, ShortParams, ValueQuery>;

    /// Live interest and size parameters. Written when the pallet is initialised, by
    /// `set_lending_params` and when a pending group becomes live.
    #[pallet::storage]
    pub type LendingParamsStore<T> = StorageValue<_, LendingParams, ValueQuery>;

    /// `LendingParams` a `set_lending_params` call that tightened the live group is waiting
    /// with, and the block from which they are live. `on_initialize` of that block makes the
    /// group live and clears the entry; a later call replaces it.
    #[pallet::storage]
    pub type PendingLendingParams<T> =
        StorageValue<_, (LendingParams, BlockNumberFor<T>), OptionQuery>;

    /// The per-block work budgets root set, each at most its hard maximum
    /// (`Pallet::work_budgets`).
    #[pallet::storage]
    pub type WorkBudgetsStore<T> = StorageValue<_, WorkBudgets, ValueQuery>;

    /// Every open short, by subnet and holder: one per coldkey per subnet. Keyed by the
    /// subnet first, so the settlement of a dissolved subnet reads that subnet's shorts and
    /// no other.
    #[pallet::storage]
    pub type Positions<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        Position<BlockNumberFor<T>>,
        OptionQuery,
    >;

    /// The subnets a coldkey holds a short on: at most `MaxPositionsPerHolder`. An open
    /// enforces the cap, so a coldkey swap moves a bounded number of positions.
    #[pallet::storage]
    pub type HolderPositions<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        BoundedVec<NetUid, T::MaxPositionsPerHolder>,
        ValueQuery,
    >;

    /// Open shorts on all subnets.
    #[pallet::storage]
    pub type TotalPositions<T> = StorageValue<_, u32, ValueQuery>;

    /// The alpha the open shorts of a subnet minted and owe, in rao: the sum of their `q`.
    #[pallet::storage]
    pub type SyntheticOutstanding<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// Minted alpha that defaulted and expired shorts could not buy back, in rao. It stays in
    /// the subnet's alpha issuance and is never burned.
    #[pallet::storage]
    pub type ResidualAlpha<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The proceeds of the open shorts of a subnet, in rao TAO: the sum of their stored `P`.
    /// The open-interest cap reads it.
    #[pallet::storage]
    pub type ShortProceedsTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The debt index of every subnet with open shorts: the running sums interest accrues on
    /// (`math::DebtSums`). `on_initialize` adds one block to each every block. A subnet gets
    /// its entry with its first short and loses it with its last, or at the first step of
    /// its dissolution settlement, which keeps the sums in the settlement record.
    #[pallet::storage]
    pub type DebtIndexes<T: Config> =
        StorageMap<_, Identity, NetUid, DebtIndex<BlockNumberFor<T>>, OptionQuery>;

    /// Scheduled interest charges by block. Every open short of a live subnet has exactly one
    /// entry, at its `charge_at`.
    #[pallet::storage]
    pub type Due<T: Config> = StorageDoubleMap<
        _,
        Twox64Concat,
        BlockNumberFor<T>,
        Blake2_128Concat,
        (NetUid, <T as frame_system::Config>::AccountId),
        (),
        OptionQuery,
    >;

    /// Earliest `Due` bucket not yet drained; no `Due` entry is scheduled before it.
    #[pallet::storage]
    pub type NextDue<T> = StorageValue<_, BlockNumberFor<T>, OptionQuery>;

    /// The expiry index: every open short of a live subnet, ordered by its opening block (the
    /// first key is the block number in big-endian bytes, stored as it is). Every short has
    /// the same maximum duration, so this is also the order of expiry.
    #[pallet::storage]
    pub type Expiries<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Identity, BlockKey>,
            NMapKey<Identity, NetUid>,
            NMapKey<Blake2_128Concat, <T as frame_system::Config>::AccountId>,
        ),
        (),
        OptionQuery,
    >;

    /// The settlement record of each subnet whose shorts the dissolution is settling or has
    /// settled, from the first settlement step until the subnet's lending records are
    /// dropped.
    #[pallet::storage]
    pub type DissolvingSubnets<T> =
        StorageMap<_, Identity, NetUid, Settlement<BlockNumberFor<T>>, OptionQuery>;

    #[pallet::event]
    #[pallet::generate_deposit(pub(crate) fn deposit_event)]
    pub enum Event<T: Config> {
        /// `IsShortingEnabled` was set by root.
        IsShortingEnabledSet { enabled: bool },
        /// `ShortParams` were replaced.
        ShortParamsSet { old: ShortParams, new: ShortParams },
        /// `LendingParams` became live: set at once, or a scheduled group reached its block.
        LendingParamsSet {
            old: LendingParams,
            new: LendingParams,
        },
        /// `set_lending_params` tightened the live group: `new` becomes live at block
        /// `apply_at`, and until then `old` stays in force.
        LendingParamsScheduled {
            old: LendingParams,
            new: LendingParams,
            apply_at: BlockNumberFor<T>,
        },
        /// A short was opened: `q` alpha was minted and sold for `proceeds`, and `collateral`
        /// was locked with them.
        PositionOpened {
            who: T::AccountId,
            netuid: NetUid,
            q: u64,
            proceeds: u64,
            collateral: u64,
        },
        /// Collateral was added to a short.
        CollateralAdded {
            who: T::AccountId,
            netuid: NetUid,
            amount: u64,
        },
        /// A short was closed by its holder: `alpha` was bought back for `cost` and burned,
        /// and `refund` went back to the holder.
        PositionClosed {
            who: T::AccountId,
            netuid: NetUid,
            alpha: u64,
            cost: u64,
            refund: u64,
        },
        /// Interest was charged from a short's collateral and burned: `burned` rao left
        /// total issuance, the interest of the blocks since the short's last accrual.
        /// `rate_bps` is the short's yearly rate at this block, before the charge.
        InterestCharged {
            who: T::AccountId,
            netuid: NetUid,
            burned: u64,
            rate_bps: u32,
        },
        /// A short defaulted at a scheduled charge that left its collateral at zero with
        /// interest still due. Its proceeds bought `alpha_bought` back for `tao_spent`; the
        /// alpha was burned, and `residual_alpha` moved to `ResidualAlpha`.
        ShortDefaulted {
            who: T::AccountId,
            netuid: NetUid,
            alpha_bought: u64,
            tao_spent: u64,
            residual_alpha: u64,
        },
        /// A short reached its maximum duration and the chain closed it: `alpha_bought` was
        /// bought back for `tao_spent` and burned, `refund` went back to the holder and
        /// `residual_alpha` moved to `ResidualAlpha`.
        ShortExpired {
            who: T::AccountId,
            netuid: NetUid,
            alpha_bought: u64,
            tao_spent: u64,
            refund: u64,
            residual_alpha: u64,
        },
        /// A short was settled when its subnet was dissolved: it owed its alpha at `price`,
        /// the subnet's moving price at the first settlement step. `paid` went to the
        /// subnet's stakers and `refund` back to the holder.
        ShortSettledOnDissolution {
            who: T::AccountId,
            netuid: NetUid,
            price: Price,
            paid: u64,
            refund: u64,
        },
        /// A coldkey swap moved a short, with its interest schedule, its expiry entry and
        /// its custody, from `old` to `new`.
        PositionRekeyed {
            old: T::AccountId,
            new: T::AccountId,
            netuid: NetUid,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Shorting is off: no short opens.
        ShortingDisabled,
        /// The subnet is being dissolved: its shorts are settled by the dissolution alone, so
        /// none opens, closes or takes collateral.
        DissolutionInProgress,
        /// The subnet is not in the emission set: a short opens only on a subnet the
        /// coinbase emits to now.
        SubnetNotInEmission,
        /// The caller already has a short on this subnet.
        PositionExists,
        /// The caller already holds the most shorts one coldkey may hold.
        TooManyPositions,
        /// The caller has no short on this subnet.
        NoPosition,
        /// An amount is zero.
        InvalidAmount,
        /// The mint would take the subnet's alpha issuance past 21,000,000.
        AlphaSupplyCap,
        /// The trade is worse than the caller's bound: the sale pays less than `min_tao_out`,
        /// or the buy-back costs more than `max_tao_in` or cannot be made at any price.
        SlippageExceeded,
        /// The short's size at the spot price before its sale is below `min_notional`.
        BelowMinNotional,
        /// The open would take the proceeds of the subnet's shorts past
        /// `max_short_share_bps` of its live pool TAO.
        ShortInterestCapExceeded,
        /// The collateral and proceeds are below the cover: `M * max(P, q * spot)`, with the
        /// spot price read before the short's sale.
        CoverageNotMet,
        /// The caller cannot pay the collateral and keep its account alive.
        InsufficientBalance,
        /// The position's proceeds and collateral cannot pay the buy-back.
        CloseInsolvent,
        /// A parameter is outside its bounds; nothing was written.
        InvalidParams,
        /// An amount does not fit; the operation is refused.
        Overflow,
    }

    /// Nothing to configure: a chain that starts with this pallet gets the state the runtime
    /// upgrade gives an existing one, with the launch parameters and shorting off.
    #[pallet::genesis_config]
    #[derive(frame_support::DefaultNoBound)]
    pub struct GenesisConfig<T: Config> {
        #[serde(skip)]
        pub _phantom: core::marker::PhantomData<T>,
    }

    #[pallet::genesis_build]
    impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
        fn build(&self) {
            migrations::initialize::<T>();
        }
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        /// Makes the pending lending parameters live if their block has come, adds this
        /// block to the debt index of every subnet with open shorts, closes the shorts that
        /// have expired and runs the interest charges that are due. Expiries and charges each
        /// run within their per-block budget; the rest carries over.
        ///
        /// The weight is the measured idle hook plus the measured parts that ran on top of
        /// it. A skipped index entry (a short of a subnet being dissolved) is charged as the
        /// work it replaces.
        fn on_initialize(now: BlockNumberFor<T>) -> Weight {
            let applied = Self::apply_pending_lending_params(now);
            let indexed = Self::step_debt_indexes(now);
            let expired = Self::expire_due(now);
            let collected = Self::collect_due(now);
            let mut weight = <T as Config>::WeightInfo::on_initialize_idle();
            if applied {
                weight = weight
                    .saturating_add(<T as Config>::WeightInfo::apply_pending_lending_params());
            }
            weight
                .saturating_add(<T as Config>::WeightInfo::step_debt_indexes(indexed))
                .saturating_add(<T as Config>::WeightInfo::expire_shorts(expired))
                .saturating_add(<T as Config>::WeightInfo::charge_due(collected.charges))
                .saturating_add(<T as Config>::WeightInfo::collect_due_buckets(
                    collected.buckets,
                ))
        }

        fn on_runtime_upgrade() -> Weight {
            migrations::initialize::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(_state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
            migrations::ensure_initialized::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn try_state(_: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
            Self::do_try_state()
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Opens a short on `netuid`: mints `q` alpha, sells it into the pool for at least
        /// `min_tao_out` and locks the proceeds with `collateral` in the position's custody.
        #[pallet::call_index(0)]
        #[pallet::weight(<T as Config>::WeightInfo::open_short())]
        pub fn open_short(
            origin: OriginFor<T>,
            netuid: NetUid,
            q: u64,
            collateral: u64,
            min_tao_out: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_open_short(&who, netuid, q, collateral, min_tao_out)
        }

        /// Adds `amount` to the collateral of the caller's short on `netuid`. The accrued
        /// interest is settled first. Collateral is never withdrawn.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as Config>::WeightInfo::add_collateral())]
        pub fn add_collateral(origin: OriginFor<T>, netuid: NetUid, amount: u64) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_add_collateral(&who, netuid, amount)
        }

        /// Closes the caller's whole short on `netuid`: settles the accrued interest, buys
        /// the minted alpha back for at most `max_tao_in`, burns it and refunds the rest of
        /// the custody.
        #[pallet::call_index(2)]
        #[pallet::weight(<T as Config>::WeightInfo::close_short())]
        pub fn close_short(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_tao_in: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_short(&who, netuid, max_tao_in).map(|_| ())
        }

        /// Turns shorting on or off: the one switch of `open_short`. Open shorts keep
        /// closing, taking collateral, paying interest, defaulting, expiring and settling at
        /// dissolution while it is off.
        #[pallet::call_index(10)]
        #[pallet::weight(<T as Config>::WeightInfo::set_is_shorting_enabled())]
        pub fn set_is_shorting_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            ensure_root(origin)?;
            IsShortingEnabled::<T>::put(enabled);
            Self::deposit_event(Event::IsShortingEnabledSet { enabled });
            Ok(())
        }

        /// Replaces `ShortParams` at once.
        #[pallet::call_index(11)]
        #[pallet::weight(<T as Config>::WeightInfo::set_short_params())]
        pub fn set_short_params(origin: OriginFor<T>, params: ShortParams) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_short_params(params)
        }

        /// Replaces `LendingParams`. A call that tightens the live group (a higher `apr_bps`,
        /// `yield_margin_bps` or `rate_cap_bps`, or a shorter `rate_delay_blocks`) is live
        /// only after the `rate_delay_blocks` in force at the call, and emits
        /// `LendingParamsScheduled`; any other call is live at once.
        #[pallet::call_index(12)]
        #[pallet::weight(<T as Config>::WeightInfo::set_lending_params())]
        pub fn set_lending_params(origin: OriginFor<T>, params: LendingParams) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_lending_params(params)
        }

        /// Replaces the per-block work budgets at once. A budget above its hard maximum is
        /// stored as that maximum.
        #[pallet::call_index(13)]
        #[pallet::weight(<T as Config>::WeightInfo::set_work_budgets())]
        pub fn set_work_budgets(origin: OriginFor<T>, budgets: WorkBudgets) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_work_budgets(budgets)
        }
    }
}
