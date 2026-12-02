//! Synthetic-mint shorts and lifted longs on subnet pools.
//!
//! The normative specs are `docs/lending/SPEC-v2.3.md` (shorts) and
//! `docs/lending/SPEC-longs.md` (longs).
//!
//! A short mints alpha, sells it into the subnet's pool and locks the proceeds and the
//! holder's collateral in a custody account. It owes the alpha back and pays interest on its
//! value at the pool's spot price. It ends by a close, an expiry, a default or the
//! dissolution of its subnet.
//!
//! A long locks alpha collateral from the holder's stake and lifts TAO and alpha out of the
//! pool in the pool's own ratio, so the price does not move. The holder gets the TAO and
//! pays interest on it from an interest balance. It ends by a close that puts back exactly
//! what was lifted, a default (a missed interest charge or the expiry) or the dissolution of
//! its subnet.
//!
//! Each side has its own switch, off until root turns it on, and its own cover, cap and
//! duration. The interest parameters, the minimum size, the per-holder limit, the work
//! budgets and the indexes of charges and expiries are shared.
//!
//! The pallet keeps no price average and no pool of its own. Inside lending the price is the
//! pool's spot price and the swap's own simulation; a dissolution settles at the subnet's
//! moving price. The pallet reads them, the live pool and the emission set from
//! `pallet_subtensor`, and trades through its swap, so every quote and every execution use
//! the one curve the chain trades on.
//!
//! - [`positions`]: `open_short`, `add_collateral`, `close_short` and the buy-back they share
//!   with the paths below;
//! - [`longs`]: `open_long`, `add_long_collateral`, `add_long_interest`, `close_long`, the
//!   interest of a long and its default;
//! - [`interest`]: the debt index interest accrues on, the due index, the scheduled charge
//!   and the default of a short;
//! - [`expiry`]: the expiry index, the automatic close of a short and the expiry of a long;
//! - [`dissolution`]: the settlement of a dissolved subnet's positions;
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
pub mod longs;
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
        params::{LendingParams, LongParams, ShortParams, WorkBudgets},
        types::{DebtIndex, LongPosition, Position, Settlement, Side},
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

        /// The most positions one coldkey may hold, shorts and longs together: at most one
        /// of each side per subnet. An open enforces it; it bounds the re-key of a coldkey
        /// swap.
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

    /// The one switch of `open_long`. Closing, adding collateral or interest, interest
    /// charges, defaults, expiry and dissolution settlement do not read it. False until root
    /// turns it on.
    #[pallet::storage]
    pub type IsLongingEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// Live short parameters. Written when the pallet is initialised and by
    /// `set_short_params`.
    #[pallet::storage]
    pub type ShortParamsStore<T> = StorageValue<_, ShortParams, ValueQuery>;

    /// Live long parameters. Written when the pallet is initialised and by
    /// `set_long_params`.
    #[pallet::storage]
    pub type LongParamsStore<T> = StorageValue<_, LongParams, ValueQuery>;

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

    /// Every open long, by subnet and holder: one per coldkey per subnet. Keyed by the
    /// subnet first, as `Positions` is.
    #[pallet::storage]
    pub type LongPositions<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        LongPosition<<T as frame_system::Config>::AccountId, BlockNumberFor<T>>,
        OptionQuery,
    >;

    /// The positions a coldkey holds, each by its side and its subnet: at most
    /// `MaxPositionsPerHolder`, shorts and longs together. An open enforces the cap, so a
    /// coldkey swap moves a bounded number of positions.
    #[pallet::storage]
    pub type HolderPositions<T: Config> = StorageMap<
        _,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        BoundedVec<(Side, NetUid), T::MaxPositionsPerHolder>,
        ValueQuery,
    >;

    /// Open positions on all subnets, shorts and longs together.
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

    /// The lifted TAO of the open longs of a subnet, in rao: the sum of their stored `L`. The
    /// lift cap reads it.
    #[pallet::storage]
    pub type LongLiftTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The debt index of every subnet with open positions: the running sums interest accrues
    /// on (`math::DebtSums` for its shorts, `math::RateSums` for its longs). `on_initialize`
    /// adds one block to each every block. A subnet gets its entry with its first position
    /// and loses it with its last, or at the first step of its dissolution settlement, which
    /// keeps the sums in the settlement record.
    #[pallet::storage]
    pub type DebtIndexes<T: Config> =
        StorageMap<_, Identity, NetUid, DebtIndex<BlockNumberFor<T>>, OptionQuery>;

    /// Scheduled interest charges by block. Every open position of a live subnet has exactly
    /// one entry, at its `charge_at`.
    #[pallet::storage]
    pub type Due<T: Config> = StorageDoubleMap<
        _,
        Twox64Concat,
        BlockNumberFor<T>,
        Blake2_128Concat,
        (Side, NetUid, <T as frame_system::Config>::AccountId),
        (),
        OptionQuery,
    >;

    /// Earliest `Due` bucket not yet drained; no `Due` entry is scheduled before it.
    #[pallet::storage]
    pub type NextDue<T> = StorageValue<_, BlockNumberFor<T>, OptionQuery>;

    /// The expiry index: every open position of a live subnet, by its side and then ordered
    /// by its opening block (the block number in big-endian bytes, stored as it is). Every
    /// position of one side has the same maximum duration, so within a side this is also the
    /// order of expiry.
    #[pallet::storage]
    pub type Expiries<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Identity, Side>,
            NMapKey<Identity, BlockKey>,
            NMapKey<Identity, NetUid>,
            NMapKey<Blake2_128Concat, <T as frame_system::Config>::AccountId>,
        ),
        (),
        OptionQuery,
    >;

    /// The settlement record of each subnet whose positions the dissolution is settling or
    /// has settled, from the first settlement step until the subnet's lending records are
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
        /// A coldkey swap moved a position (a short or a long), with its interest schedule,
        /// its expiry entry and its custody, from `old` to `new`.
        PositionRekeyed {
            old: T::AccountId,
            new: T::AccountId,
            netuid: NetUid,
        },
        /// `IsLongingEnabled` was set by root.
        IsLongingEnabledSet { enabled: bool },
        /// `LongParams` were replaced.
        LongParamsSet { old: LongParams, new: LongParams },
        /// A long was opened: `lifted_tao` and `lifted_alpha` left the pool, the TAO was paid
        /// to the holder, `collateral` alpha left the holder's stake and `interest` TAO was
        /// locked as the interest balance.
        LongOpened {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            collateral: u64,
            interest: u64,
        },
        /// Alpha collateral was added to a long.
        LongCollateralAdded {
            who: T::AccountId,
            netuid: NetUid,
            amount: u64,
        },
        /// TAO was added to the interest balance of a long.
        LongInterestAdded {
            who: T::AccountId,
            netuid: NetUid,
            amount: u64,
        },
        /// A long was closed by its holder: `lifted_tao` from the holder and `lifted_alpha`
        /// went back into the pool, the collateral went back to the holder's stake,
        /// `interest_burned` was settled first and `refund` of the interest balance went
        /// back to the holder.
        LongClosed {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            interest_burned: u64,
            refund: u64,
        },
        /// Interest was charged from a long's interest balance and burned: `burned` rao left
        /// total issuance. `rate_bps` is the long's yearly rate at this block, before the
        /// charge.
        LongInterestCharged {
            who: T::AccountId,
            netuid: NetUid,
            burned: u64,
            rate_bps: u32,
        },
        /// A long defaulted at a scheduled charge its interest balance could not pay. The
        /// pool kept `alpha_kept` of the collateral and got `lifted_alpha` back;
        /// `alpha_refunded` went back to the holder's stake. `lifted_tao` stays with the
        /// holder. `tao_burned` is the interest this charge burned, `unpaid_interest` the
        /// interest it could not take, and `refund` what was left of the interest balance.
        LongDefaulted {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            unpaid_interest: u64,
            tao_burned: u64,
            refund: u64,
        },
        /// A long reached its maximum duration and the chain defaulted it. The fields are
        /// those of `LongDefaulted`.
        LongExpired {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            unpaid_interest: u64,
            tao_burned: u64,
            refund: u64,
        },
        /// A long was settled when its subnet was dissolved: its collateral was valued at
        /// `price`, the subnet's moving price at the first settlement step, and paid out of
        /// the subnet's pot. `paid` stayed with the subnet's stakers and `refund` went to
        /// the holder.
        LongSettledOnDissolution {
            who: T::AccountId,
            netuid: NetUid,
            price: Price,
            paid: u64,
            refund: u64,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Shorting is off: no short opens.
        ShortingDisabled,
        /// The subnet is being dissolved: its positions are settled by the dissolution alone,
        /// so none opens, closes or takes a top-up.
        DissolutionInProgress,
        /// The subnet is not in the emission set: a position opens only on a subnet the
        /// coinbase emits to now.
        SubnetNotInEmission,
        /// The caller already has a position of this side on this subnet.
        PositionExists,
        /// The caller already holds the most positions one coldkey may hold.
        TooManyPositions,
        /// The caller has no position of this side on this subnet.
        NoPosition,
        /// An amount is zero, a lift would leave the pool without TAO or alpha, or an
        /// interest balance would be below the existential deposit.
        InvalidAmount,
        /// The mint would take the subnet's alpha issuance past 21,000,000.
        AlphaSupplyCap,
        /// The trade is worse than the caller's bound: the sale pays less than `min_tao_out`,
        /// or the buy-back costs more than `max_tao_in` or cannot be made at any price.
        SlippageExceeded,
        /// The position is below `min_notional`: a short's size at the spot price before its
        /// sale, a long's lifted TAO.
        BelowMinNotional,
        /// The open would take the proceeds of the subnet's shorts past
        /// `max_short_share_bps` of its live pool TAO.
        ShortInterestCapExceeded,
        /// The cover is not met. A short: the collateral and proceeds are below
        /// `M * max(P, q * spot)`, with the spot price read before its sale. A long: the sale
        /// value of the collateral, measured before the lift, is below `M * L`.
        CoverageNotMet,
        /// The caller cannot pay the TAO (a short's collateral, a long's interest balance or
        /// the lifted TAO a close repays) and keep its account alive.
        InsufficientBalance,
        /// The position's proceeds and collateral cannot pay the buy-back.
        CloseInsolvent,
        /// A parameter is outside its bounds; nothing was written.
        InvalidParams,
        /// An amount does not fit; the operation is refused.
        Overflow,
        /// Longing is off: no long opens.
        LongingDisabled,
        /// The open would take the lifted TAO of the subnet's longs past
        /// `max_long_share_bps` of its live pool TAO.
        LongInterestCapExceeded,
        /// The caller does not have that much free stake on the hotkey on this subnet. Stake
        /// that a lock or a miner collateral holds does not count.
        InsufficientStake,
        /// The interest balance cannot pay the interest the long has accrued: a close needs
        /// it paid. Add interest first.
        InsufficientInterest,
    }

    /// Nothing to configure: a chain that starts with this pallet gets the state the runtime
    /// upgrade gives an existing one, with the launch parameters and both switches off.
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
        /// block to the debt index of every subnet with open positions, ends the positions
        /// that have expired (a short is closed, a long defaults) and runs the interest
        /// charges that are due. Expiries and charges each run within their per-block
        /// budget, which shorts and longs share; the rest carries over.
        ///
        /// The weight is the measured idle hook plus the measured parts that ran on top of
        /// it, each side by its own measurement. A part that had nothing to do adds nothing:
        /// the idle hook's measurement has its fixed cost. A skipped index entry (a position
        /// of a subnet being dissolved) is charged as the work it replaces.
        fn on_initialize(now: BlockNumberFor<T>) -> Weight {
            let applied = Self::apply_pending_lending_params(now);
            let indexed = Self::step_debt_indexes(now);
            let expired = Self::expire_due(now);
            let collected = Self::collect_due(now);
            // The measured weight of `count` items of one part, or nothing for none.
            let part = |count: u32, weight: fn(u32) -> Weight| {
                if count == 0 {
                    Weight::zero()
                } else {
                    weight(count)
                }
            };
            let mut weight = <T as Config>::WeightInfo::on_initialize_idle();
            if applied {
                weight = weight
                    .saturating_add(<T as Config>::WeightInfo::apply_pending_lending_params());
            }
            weight
                .saturating_add(part(indexed, <T as Config>::WeightInfo::step_debt_indexes))
                .saturating_add(part(
                    expired.shorts,
                    <T as Config>::WeightInfo::expire_shorts,
                ))
                .saturating_add(part(expired.longs, <T as Config>::WeightInfo::expire_longs))
                .saturating_add(part(
                    collected.charges,
                    <T as Config>::WeightInfo::charge_due,
                ))
                .saturating_add(part(
                    collected.long_charges,
                    <T as Config>::WeightInfo::charge_due_longs,
                ))
                .saturating_add(part(
                    collected.buckets,
                    <T as Config>::WeightInfo::collect_due_buckets,
                ))
        }

        fn on_runtime_upgrade() -> Weight {
            migrations::initialize::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<alloc::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
            Ok(migrations::switches::<T>().encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
            let before = <(Option<bool>, Option<bool>)>::decode(&mut state.as_slice())
                .map_err(|_| "lending: the pre-upgrade state does not decode")?;
            migrations::ensure_initialized::<T>(before)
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

        /// Opens a long on `netuid`: locks `collateral_alpha` of the caller's stake on
        /// `hotkey`, lifts `lifted_tao` and the matching alpha out of the pool, pays the TAO
        /// to the caller and locks `interest_tao` (which may be zero) as the interest
        /// balance.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::open_long())]
        pub fn open_long(
            origin: OriginFor<T>,
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
            interest_tao: u64,
            hotkey: T::AccountId,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_open_long(
                &who,
                netuid,
                lifted_tao,
                collateral_alpha,
                interest_tao,
                &hotkey,
            )
        }

        /// Adds `amount` of the caller's stake on `hotkey` to the alpha collateral of the
        /// caller's long on `netuid`. Collateral is never withdrawn.
        #[pallet::call_index(4)]
        #[pallet::weight(<T as Config>::WeightInfo::add_long_collateral())]
        pub fn add_long_collateral(
            origin: OriginFor<T>,
            netuid: NetUid,
            amount: u64,
            hotkey: T::AccountId,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_add_long_collateral(&who, netuid, amount, &hotkey)
        }

        /// Adds `amount` of TAO to the interest balance of the caller's long on `netuid`,
        /// then settles the accrued interest from it. The balance is never withdrawn.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::add_long_interest())]
        pub fn add_long_interest(
            origin: OriginFor<T>,
            netuid: NetUid,
            amount: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_add_long_interest(&who, netuid, amount)
        }

        /// Closes the caller's whole long on `netuid`: settles the accrued interest, takes
        /// the lifted TAO from the caller, puts it and the lifted alpha back into the pool,
        /// returns the collateral to the caller's stake and refunds the rest of the interest
        /// balance.
        #[pallet::call_index(6)]
        #[pallet::weight(<T as Config>::WeightInfo::close_long())]
        pub fn close_long(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_long(&who, netuid).map(|_| ())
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

        /// Turns longing on or off: the one switch of `open_long`. Open longs keep closing,
        /// taking collateral and interest, paying interest, defaulting, expiring and
        /// settling at dissolution while it is off.
        #[pallet::call_index(14)]
        #[pallet::weight(<T as Config>::WeightInfo::set_is_longing_enabled())]
        pub fn set_is_longing_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            ensure_root(origin)?;
            IsLongingEnabled::<T>::put(enabled);
            Self::deposit_event(Event::IsLongingEnabledSet { enabled });
            Ok(())
        }

        /// Replaces `LongParams` at once.
        #[pallet::call_index(15)]
        #[pallet::weight(<T as Config>::WeightInfo::set_long_params())]
        pub fn set_long_params(origin: OriginFor<T>, params: LongParams) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_long_params(params)
        }
    }
}
