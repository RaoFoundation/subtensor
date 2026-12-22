//! Shorts and lifted longs on subnet pools.
//!
//! The normative specs are `docs/lending/SPEC-v2.3.md` (shorts) and
//! `docs/lending/SPEC-longs.md` (longs).
//!
//! A short sells alpha into the subnet's pool and locks the proceeds and the holder's
//! collateral in a custody account. It owes the alpha back and pays interest on its opening
//! TAO value (the sale proceeds `P`): the interest is taken from the collateral and burned
//! as TAO, and the pool is not touched. The rate stretches with the slow cover price
//! (`ShortSlowPrice`), not with live one-block spot. It ends by a close, an expiry, a
//! default or the dissolution of its subnet.
//!
//! A short gets the alpha it sells in one of two ways, which root chooses for new opens
//! ([`ShortFunding`]). A lift-funded short, the default, lifts the alpha and TAO in the
//! pool's ratio, the way a long does, and keeps the lifted TAO in custody, apart from what
//! the holder owns; every end puts the bought-back alpha and the lifted TAO back into the
//! pool, so nothing is minted or burned. A minted short mints the alpha it sells and burns
//! the alpha it buys back. Each position records its kind.
//!
//! A long locks alpha collateral from the holder's stake and lifts TAO and alpha out of the
//! pool in the pool's own ratio, so the price does not move. The holder gets the TAO and
//! pays interest on it from the collateral: the chain sells collateral into the pool and
//! burns the TAO the sale pays. It ends by a close that puts back exactly what was lifted,
//! a default (a charge that leaves no collateral, or the expiry) or the dissolution of its
//! subnet.
//!
//! A buying long is a second kind of long. It locks alpha and lifts TAO in the same way,
//! but the holder does not get the TAO: the same call spends it on alpha from the pool,
//! and that alpha is locked with the holder's. A close sells locked alpha for the lifted
//! TAO and returns the rest to the holder's stake.
//!
//! A trade a holder asks for (the sale of an open, the buy-back of a close) pays the swap
//! fee. A trade the chain makes for lending (interest, a default, an expiry) pays none.
//!
//! A position is opened and then ends: there is no top-up and no withdrawal on either side.
//! Shorts, longs and buying longs each have their own switch, off until root turns it on.
//! A short has its own cover, cap and duration; the two kinds of long share theirs. The
//! interest parameters, the minimum size, the per-holder limit and the
//! schedule of charges and ends are shared. Any non-root subnet with a pool may be used,
//! though shorts additionally require start_call. Subtoken and registration eligibility do
//! not gate an open.
//!
//! The chain charges the interest of a position once in every charge window, and ends a
//! position that has reached its maximum duration in the day after it, each at a random
//! block that the hash of the parent block decides at that block ([`schedule`]). No one
//! knows the block ahead of time.
//!
//! The pallet keeps a slow buy-back price average for dissolution settlement and a
//! matching alpha-reserve average, continuous per trading subnet (seeded at `start_call`
//! / migration, stepped every block, frozen while dissolving, cleared at cleanup), a
//! separate slow cover price for short opens (half-life 25 blocks), and no pool of its
//! own. Inside lending the price is the pool's spot price and the swap's own simulation;
//! a dissolution settles shorts at their subnet's slow buy-back price. The pallet reads
//! the live pool from `pallet_subtensor`, and trades through its swap, so every quote and
//! every execution uses the one curve the chain trades on.
//!
//! - [`positions`]: `open_short`, `open_short_with_root_stake`, `close_short` and the
//!   buy-back they share with the paths below;
//! - [`root_collateral`]: the root-stake lock that is the collateral of a short opened with
//!   `open_short_with_root_stake`;
//! - [`longs`]: `open_long`, `close_long`, the interest of a long and its default;
//! - [`buy_longs`]: `open_buy_long`, `close_buy_long` and the default of a buying long;
//! - [`interest`]: the debt index interest accrues on, the charges of a block and the
//!   default of a short;
//! - [`expiry`]: the ends of a block, the chain's full close of a short or its force settle
//!   when the close cannot fill, and the end of a long;
//! - [`schedule`]: the windows of the charges and of the ends, the coin that decides the
//!   block a position fires at, and the walk that finds the positions that fire;
//! - [`dissolution`]: the settlement of a dissolved subnet's positions;
//! - [`hooks`]: what `pallet_subtensor` calls (`LendingInterface`);
//! - [`pool`]: the pool of a subnet at the start of a block, which the checks of an open
//!   read;
//! - [`params`]: the root-settable parameters;
//! - [`custody`]: custody accounts and the TAO operations that cannot fail;
//! - [`math`]: the numeric core;
//! - [`views`]: the runtime API.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "runtime-benchmarks")]
pub mod benchmarking;
pub mod buy_longs;
pub mod custody;
pub mod dissolution;
pub mod expiry;
pub mod hooks;
pub mod interest;
pub mod longs;
pub mod math;
pub mod migrations;
pub mod params;
pub mod pool;
pub mod positions;
pub mod root_collateral;
pub mod schedule;
pub mod types;
pub mod views;
pub mod weights;

// Always built: the tests run the invariants after every scenario.
mod try_state;

#[cfg(test)]
mod tests;

pub use pallet::*;
pub use weights::WeightInfo;

/// Largest lending re-key admitted by one coldkey swap. The existing re-key weights were
/// measured through 32 positions; a larger wallet cap does not extend those measurements.
/// Raise this only together with reference-hardware measurements that cover the larger range.
pub const MAX_COLDKEY_SWAP_REKEY_POSITIONS: u32 = 32;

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
        math::Price,
        migrations,
        params::{LendingParams, LongParams, ShortParams},
        positions::CloseBy,
        schedule::{BlockKey, Lane, TicketKey},
        types::{
            BlockStartPool, DebtIndex, LongPosition, Position, ShortKind, ShortRootLock, Side,
        },
    };

    /// Storage layout version.
    const STORAGE_VERSION: StorageVersion = StorageVersion::new(crate::migrations::VERSION);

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
        /// of each side per subnet. An open enforces it. A coldkey swap additionally limits
        /// its atomic re-key to [`crate::MAX_COLDKEY_SWAP_REKEY_POSITIONS`].
        #[pallet::constant]
        type MaxPositionsPerHolder: Get<u32>;

        /// Builds the state the benchmarks need and that only the runtime can reach.
        #[cfg(feature = "runtime-benchmarks")]
        type BenchmarkHelper: crate::BenchmarkHelper;
    }

    /// The one switch of `open_short`. Closing, interest, defaults, expiry and dissolution
    /// settlement do not read it. False until root turns it on.
    #[pallet::storage]
    pub type IsShortingEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// The one switch of `open_long`. Closing, interest charges, defaults, expiry and
    /// dissolution settlement do not read it. False until root turns it on.
    #[pallet::storage]
    pub type IsLongingEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// The one switch of `open_buy_long`. Closing, interest, defaults, expiry and
    /// dissolution do not read it. False until root turns it on.
    #[pallet::storage]
    pub type IsBuyLongingEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// How new shorts are funded: lifted out of the pool (the default) or minted. Set by
    /// root with `set_short_funding`. Only an open reads it: an open short closes, defaults
    /// and settles by the kind it opened with.
    #[pallet::storage]
    pub type ShortFunding<T> = StorageValue<_, ShortKind, ValueQuery>;

    /// FILL-IN (Jacob, 2026-12-10): default and bounds of the short/long yield multipliers.
    /// Default `2` matches today's hardcoded `YIELD_PER_ROOT_PROPORTION`. Bounds `0..=1_000`
    /// keep `y = X × r` at most `10_000_000` bps when `r = 1`, which is the max
    /// `rate_cap_bps`. Zero turns the yield floor off (base rate = that side's APR).
    #[pallet::type_value]
    pub fn DefaultYieldPerRootProportion<T: Config>() -> u32 {
        2
    }

    /// Short-side multiplier `X_short` on root proportion. Default 2. After the
    /// measured-yield change (2026-12-16) shorts use the EMA of nominator
    /// dividends when stored; when [`pallet_subtensor::SubnetStakerYieldEma`] is
    /// absent this value still seeds the short yield as `X_short × root_proportion`
    /// (and the first EMA sample blends from `2 × root_proportion`). Set by root
    /// with `set_short_yield_per_root_proportion`.
    #[pallet::storage]
    pub type ShortYieldPerRootProportion<T: Config> =
        StorageValue<_, u32, ValueQuery, DefaultYieldPerRootProportion<T>>;

    /// Long-side multiplier `X_long` on root proportion for the long staker yield:
    /// `y_long = X_long × root_proportion` (in bps). Default 2. Set by root with
    /// `set_long_yield_per_root_proportion`.
    #[pallet::storage]
    pub type LongYieldPerRootProportion<T: Config> =
        StorageValue<_, u32, ValueQuery, DefaultYieldPerRootProportion<T>>;

    /// Live short parameters. Written when the pallet is initialised and by
    /// `set_short_params`.
    #[pallet::storage]
    pub type ShortParamsStore<T> = StorageValue<_, ShortParams, ValueQuery>;

    /// Live long parameters. Written when the pallet is initialised and by
    /// `set_long_params`.
    #[pallet::storage]
    pub type LongParamsStore<T> = StorageValue<_, LongParams, ValueQuery>;

    /// Live interest and size parameters. Written when the pallet is initialised and by
    /// `set_lending_params`.
    #[pallet::storage]
    pub type LendingParamsStore<T> = StorageValue<_, LendingParams, ValueQuery>;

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

    /// Flow clock at short open. Absent for shorts predating collection,
    /// whose proceeds were never debited. Removed with the position.
    #[pallet::storage]
    pub type ShortFlowOpened<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        substrate_fixed::types::U64F64,
        OptionQuery,
    >;

    /// Decay clock at a tracked external borrow.
    #[pallet::storage]
    pub type LongFlowOpened<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        substrate_fixed::types::U64F64,
        OptionQuery,
    >;

    /// The root-stake lock backing the collateral `C` of a short, by subnet and holder.
    /// Present exactly while the short, opened with `open_short_with_root_stake`, has
    /// locked stake left; its `locked` is the short's `C`, and its custody holds `P + L`.
    #[pallet::storage]
    pub type ShortRootCollateral<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        ShortRootLock<<T as frame_system::Config>::AccountId>,
        OptionQuery,
    >;

    /// The sum of `ShortRootCollateral.locked` per `(coldkey, hotkey)` over all subnets:
    /// what the unstake, move, transfer and lock guards of `pallet_subtensor` read.
    #[pallet::storage]
    pub type RootStakeLockedTotal<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        u64,
        ValueQuery,
    >;

    /// Total root stake locked across all hotkeys for `coldkey` by its open
    /// root-collateral shorts. Maintained O(1) alongside `RootStakeLockedTotal` so
    /// `total_root_stake_locked` is a single-key lookup instead of a prefix scan.
    #[pallet::storage]
    pub type ColdkeyRootStakeLockedTotal<T: Config> =
        StorageMap<_, Blake2_128Concat, <T as frame_system::Config>::AccountId, u64, ValueQuery>;

    /// Number of live positions of `coldkey` (root-collateral shorts, longs, and
    /// buy-longs) that currently reference `hotkey`. Maintained O(1) on every open,
    /// retire, move, hotkey swap, and coldkey swap so `uses_staking_hotkey` is an O(1)
    /// single-key lookup instead of scanning all holder positions.
    #[pallet::storage]
    pub type HolderHotkeyUseCount<T: Config> = StorageDoubleMap<
        _,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        u32,
        ValueQuery,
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

    /// Every open buying long, by subnet and holder. The holder never receives the lifted
    /// TAO: it is spent buying alpha, which is locked in `collateral` with the holder's own.
    #[pallet::storage]
    pub type BuyLongPositions<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        LongPosition<<T as frame_system::Config>::AccountId, BlockNumberFor<T>>,
        OptionQuery,
    >;

    /// The exact conviction state at a buying long's open. Kept separately from
    /// `LongPosition` so existing mainnet positions need no migration. The lock decays in
    /// place while the collateral is off-stake; collateral sales reduce it pro rata.
    #[pallet::storage]
    pub type BuyLongLockedCollateral<T: Config> = StorageDoubleMap<
        _,
        Identity,
        NetUid,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        // The source hotkey is explicit so returning collateral never scans an unbounded
        // lock index when its original hotkey has moved.
        (
            <T as frame_system::Config>::AccountId,
            pallet_subtensor::staking::lock::LockState,
        ),
        OptionQuery,
    >;

    #[pallet::type_value]
    pub fn DefaultMaxPositionsPerHolder() -> u32 {
        256
    }

    /// Active per-wallet position limit. The encoded vector and default permit the
    /// compile-time bound of 256; root may lower it to preserve a smaller active limit.
    #[pallet::storage]
    pub type MaxPositionsPerHolderStore<T> =
        StorageValue<_, u32, ValueQuery, DefaultMaxPositionsPerHolder>;

    /// The positions a coldkey holds, each by its side and its subnet: at most
    /// `MaxPositionsPerHolder`, shorts and longs together. An open enforces the cap, so a
    /// coldkey swap moves a bounded number of positions. Swap admission has the smaller
    /// measured re-key cap in [`crate::MAX_COLDKEY_SWAP_REKEY_POSITIONS`].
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

    /// `(block_number, count)` of new positions opened in the current block, used to bound
    /// per-block schedule spam at extrinsic admission so `on_initialize` stays atomic.
    #[pallet::storage]
    pub type OpensInBlock<T: Config> = StorageValue<_, (BlockNumberFor<T>, u32), ValueQuery>;

    /// The alpha the open shorts of a subnet sold and owe, in rao: the sum of their `q`,
    /// minted and lift-funded alike.
    #[pallet::storage]
    pub type SyntheticOutstanding<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The slow average unclamped spot price used at dissolution for shorts and longs.
    /// Seeded at trading start (`start_call`) and by the storage migration for every
    /// trading subnet, from `max(ShortSlowPrice, SubnetMovingPrice)` when the slow cover
    /// EMA exists, else from the live pool spot. Stepped every block for every trading
    /// subnet with the same factor as `SubnetMovingPrice`, even with no open loans;
    /// frozen while the subnet is dissolving; cleared at dissolution cleanup.
    #[pallet::storage]
    pub type ShortSettlePrice<T> = StorageMap<_, Identity, NetUid, Price, OptionQuery>;

    /// The slow average `SubnetAlphaIn` reserve used with `ShortSettlePrice` to price each
    /// short's own buy-back and each long's simulated debt sale at dissolution. Tracks with
    /// [`ShortSettlePrice`]: seeded and stepped for every trading subnet, frozen while
    /// dissolving, cleared at cleanup.
    #[pallet::storage]
    pub type ShortSettleAlpha<T> = StorageMap<_, Identity, NetUid, u64, OptionQuery>;

    /// Slow spot price used only for short cover at open: half-life 25 blocks (~5 minutes).
    /// Seeded from the live pool spot the first time the always-on block hook visits a
    /// subnet, then stepped every block for every active trading subnet before any
    /// extrinsic — independent of the lending switches and of open position counts. Cover
    /// uses `max(start-of-block spot, this)`. Not [`ShortSettlePrice`] and not
    /// `SubnetMovingPrice`. Decided by Jacob on 2026-12-10; always-on walk approved as
    /// auditor finding 6.
    #[pallet::storage]
    pub type ShortSlowPrice<T> = StorageMap<_, Identity, NetUid, Price, OptionQuery>;

    /// Minted alpha that defaulted minted shorts could not buy back and that the chain
    /// could not burn from the subnet's alpha reserve (the reserve floor), in rao. It
    /// stays in the subnet's alpha issuance. A lift-funded short adds nothing: it minted
    /// nothing. When the reserve can take the residual, that alpha is burned from
    /// `SubnetAlphaIn` at settlement and never lands here.
    #[pallet::storage]
    pub type ResidualAlpha<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The proceeds of the open shorts of a subnet, in rao TAO: the sum of their stored `P`.
    /// The TAO the shorts actually hold; the open-interest cap counts
    /// [`ShortCapPrincipalTotal`] instead.
    #[pallet::storage]
    pub type ShortProceedsTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The protected opening principal of the open shorts of a subnet, in rao TAO: the sum
    /// of their `Position::opening_tao` (the frozen `max(P, floor(q * slow price))` of a
    /// new short, the stored `P` of one opened before it existed). The open-interest cap
    /// reads it with [`ShortLiftTotal`] and [`ShortClosedCountedThisBlock`]
    /// (Jacob, 2026-12-14), so a dump in the block of an open cannot shrink what a short
    /// counts against the cap. It moves no funds.
    #[pallet::storage]
    pub type ShortCapPrincipalTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The lifted TAO of the open shorts of a subnet, in rao: the sum of their stored `L`.
    /// Zero for every minted short. The open-interest cap counts it with the protected
    /// opening principal (Jacob, 2026-12-10 / update 48: `L + B` toward the 1% limit).
    #[pallet::storage]
    pub type ShortLiftTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The counted amount (`L` plus the protected opening principal) of shorts closed in the
    /// current block, in rao TAO.
    /// The open-interest cap still counts it until the next block, so a close cannot free
    /// room for a reopen in the same block (Igor / Jacob, 2026-12-10). Cleared at the
    /// start of every block in the lending hook.
    #[pallet::storage]
    pub type ShortClosedCountedThisBlock<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The lifted TAO of the open longs of a subnet, in rao: the sum of their stored `L`. The
    /// lift cap reads it.
    #[pallet::storage]
    pub type LongLiftTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The alpha locked as collateral in the open longs of a subnet, in rao: the sum of
    /// their stored `A`. A dissolution splits the subnet's pot, with the lifted TAO of the
    /// longs counted in it, over this alpha with the alpha the cleanup counts: collateral
    /// is on no stake, so that count misses it.
    #[pallet::storage]
    pub type LongCollateralTotal<T> = StorageMap<_, Identity, NetUid, u64, ValueQuery>;

    /// The debt index of every subnet with open positions: the running sums interest accrues
    /// on (`math::DebtSums` for its shorts, `math::RateSums` for its longs). `on_initialize`
    /// adds one block to each every block. A subnet gets its entry with its first position
    /// and loses it with its last, or at its dissolution settlement, which settles every
    /// position of the subnet at once.
    #[pallet::storage]
    pub type DebtIndexes<T: Config> =
        StorageMap<_, Identity, NetUid, DebtIndex<BlockNumberFor<T>>, OptionQuery>;

    /// The pool of each live subnet at the start of the block of its `at`: the reserves and
    /// the spot price the checks of an open read (`pool`). `on_initialize` writes it every
    /// block while any switch is on. A record of an earlier block is not read. The entry of
    /// a subnet is removed at its dissolution settlement.
    #[pallet::storage]
    pub type BlockStartPools<T: Config> =
        StorageMap<_, Identity, NetUid, BlockStartPool<BlockNumberFor<T>>, OptionQuery>;

    /// When the chain acts on a position by itself (`schedule`): the window of its next
    /// interest charge and the window of its end. Every open position of a live subnet
    /// has one entry of the charge lane, in the window that ends at its `charge_by`, and
    /// one entry of the end lane of its side, in the set of its opening block, until the
    /// chain has ended it. A long whose end was refused has no end entry, and its charges
    /// try its default again.
    ///
    /// The keys are stored as they are, so the map iterates a lane by window and a window
    /// by ticket: the place of the position on the circle for that window. The hook reads
    /// the positions that fire at a block with one walk of an arc of each window in play.
    #[pallet::storage]
    pub type Schedule<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Identity, Lane>,
            NMapKey<Identity, BlockKey>,
            NMapKey<Identity, TicketKey>,
            NMapKey<Blake2_128Concat, (Side, NetUid, <T as frame_system::Config>::AccountId)>,
        ),
        (),
        OptionQuery,
    >;

    /// Exact `Schedule` ticket of a position in a lane: `(window, ticket)`. The ticket mixes
    /// in the parent hash at schedule time, so remove and contains cannot recompute it.
    /// This map makes unschedule and "is scheduled" one lookup instead of a scan of the
    /// window. Kept apart from `Position` / `LongPosition` so those layouts stay unchanged.
    #[pallet::storage]
    pub type ScheduleTicket<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Identity, Lane>,
            NMapKey<Twox64Concat, Side>,
            NMapKey<Identity, NetUid>,
            NMapKey<Blake2_128Concat, <T as frame_system::Config>::AccountId>,
        ),
        (BlockKey, TicketKey),
        OptionQuery,
    >;

    #[pallet::event]
    #[pallet::generate_deposit(pub(crate) fn deposit_event)]
    pub enum Event<T: Config> {
        /// `IsShortingEnabled` was set by root.
        IsShortingEnabledSet { enabled: bool },
        /// `ShortParams` were replaced.
        ShortParamsSet { old: ShortParams, new: ShortParams },
        /// `LendingParams` were replaced.
        LendingParamsSet {
            old: LendingParams,
            new: LendingParams,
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
        /// A short was closed by its holder: `alpha` was bought back for `cost` and burned,
        /// and `refund` went back to the holder.
        PositionClosed {
            who: T::AccountId,
            netuid: NetUid,
            alpha: u64,
            cost: u64,
            refund: u64,
        },
        /// Interest was charged from a short's collateral: `tao` rao, the interest of the
        /// blocks since the short's last accrual, left the collateral and was burned. It
        /// left total issuance, and the pool was not touched. `rate_bps` is the short's
        /// yearly rate at this block.
        InterestCharged {
            who: T::AccountId,
            netuid: NetUid,
            tao: u64,
            rate_bps: u32,
        },
        /// A short defaulted: at a scheduled charge that left its collateral at zero with
        /// interest still due, or at its end block when the chain could not close it in
        /// full. Its proceeds and remaining collateral bought `alpha_bought` back for
        /// `tao_spent`, with no swap fee; a minted short burned the bought alpha and then
        /// burned what it could of the unbought residual from the subnet's alpha reserve
        /// (`residual_burned`), writing only the unburnable remainder to `ResidualAlpha`
        /// as `residual_alpha`; a lift-funded short returned the alpha to the pool and
        /// burns nothing from the reserve. `tao_to_pool` is locked TAO the buy-back did
        /// not spend and that went into the pool with no alpha out. A default refunds
        /// nothing to the holder.
        ShortDefaulted {
            who: T::AccountId,
            netuid: NetUid,
            alpha_bought: u64,
            tao_spent: u64,
            tao_to_pool: u64,
            residual_alpha: u64,
            residual_burned: u64,
        },
        /// A short reached its maximum duration and the chain closed it in full:
        /// `alpha_bought`, all of its `q`, was bought back for `tao_spent` with no swap fee
        /// and burned (or returned for a lift-funded short), and `refund` went back to the
        /// holder. When the full close cannot fill, the short is force-settled as a
        /// [`ShortDefaulted`] in the same block instead.
        ShortExpired {
            who: T::AccountId,
            netuid: NetUid,
            alpha_bought: u64,
            tao_spent: u64,
            refund: u64,
        },
        /// Deprecated placeholder kept at its live-spec-507 index (8) so that
        /// [`ShortSettledOnDissolution`] and later variants keep stable indexes.
        /// Pre-v8 overdue shorts no longer emit this; force-settle at end uses
        /// [`ShortDefaulted`] / [`ShortExpired`] instead. Never deposited.
        ShortOverdue { who: T::AccountId, netuid: NetUid },
        /// A short was settled when its subnet was dissolved: it owed its alpha at `price`,
        /// the slow buy-back price used by the settlement. `paid` went into the subnet's pot
        /// and `refund` back to the holder. The settlement charged no interest. Dissolution
        /// does not buy alpha back and does not burn residual from the reserve: the
        /// subnet's cleanup retires the pool.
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
        /// `IsBuyLongingEnabled` was set by root.
        IsBuyLongingEnabledSet { enabled: bool },
        /// A buying long was opened. `collateral_locked` is the holder's alpha plus the
        /// alpha the lifted TAO bought. The holder did not receive the TAO.
        BuyLongOpened {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            collateral_locked: u64,
            alpha_bought: u64,
        },
        /// A buying long was closed. Collateral was sold to put the lifted TAO back into
        /// the pool, and the rest of the alpha went back to the holder's stake.
        BuyLongClosed {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            alpha_sold: u64,
            collateral_returned: u64,
            interest_burned: u64,
        },
        /// A buying long defaulted. The pool kept the collateral whose sale would pay the
        /// lifted TAO. The rest went back to the holder's stake.
        BuyLongDefaulted {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            tao_burned: u64,
        },
        /// A buying long reached its maximum duration and was defaulted.
        BuyLongExpired {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            tao_burned: u64,
        },
        /// `LongParams` were replaced.
        LongParamsSet { old: LongParams, new: LongParams },
        /// `ShortFunding` was set by root: new shorts are funded by `kind`.
        ShortFundingSet { kind: ShortKind },
        /// `ShortYieldPerRootProportion` was replaced.
        ShortYieldPerRootProportionSet { old: u32, new: u32 },
        /// `LongYieldPerRootProportion` was replaced.
        LongYieldPerRootProportionSet { old: u32, new: u32 },
        /// A lift-funded short was opened: `lifted_alpha` (its `q`) and `lifted_tao` left
        /// the pool in its ratio. The alpha was sold (`PositionOpened`) and the TAO is
        /// locked in custody for the pool.
        ShortLifted {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
        },
        /// A lift-funded short ended (a close, an expiry, a default or a dissolution) and
        /// `lifted_tao` went back to the pool, with `alpha_returned` bought-back alpha. At a
        /// dissolution the TAO went into the pot and no alpha moved.
        ShortLiftReturned {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            alpha_returned: u64,
        },
        /// A long of either kind ended, and `alpha` of its collateral went back to its
        /// holder's stake on `owner_hotkey`, the owner hotkey of the subnet, and not on
        /// `hotkey`, the hotkey of the open: that hotkey could not take the stake as a
        /// position the holder can unstake.
        CollateralReturnedToOwnerHotkey {
            who: T::AccountId,
            netuid: NetUid,
            hotkey: T::AccountId,
            owner_hotkey: T::AccountId,
            alpha: u64,
        },
        /// A long of either kind reached its maximum duration, and the chain could not
        /// return its collateral to a stake its holder can use: neither `hotkey`, the
        /// hotkey of the open, nor the owner hotkey of the subnet can take it. The expiry
        /// is refused and the long stays open. It keeps paying interest, and the chain
        /// tries again at each of its scheduled charges.
        CollateralReturnRefused {
            who: T::AccountId,
            netuid: NetUid,
            hotkey: T::AccountId,
        },
        /// A long was opened: `lifted_tao` and `lifted_alpha` left the pool, the TAO was paid
        /// to the holder and `collateral` alpha left the holder's stake.
        LongOpened {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            collateral: u64,
        },
        /// A long was closed by its holder: `lifted_tao` from the holder and `lifted_alpha`
        /// went back into the pool, the accrued interest was settled first by a sale of
        /// collateral that paid `interest_burned` rao TAO, and `collateral_returned`, what
        /// was left of the collateral, went back to the holder's stake.
        LongClosed {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            interest_burned: u64,
            collateral_returned: u64,
        },
        /// Interest was charged from a long's collateral: `alpha_sold` of the collateral
        /// left the long and went into the pool, in a sale with no swap fee, and the
        /// `burned` rao TAO the sale paid left total issuance. `burned` is zero if the pool
        /// did not take the sale: the alpha went into the pool all the same. `rate_bps` is
        /// the long's yearly rate at this block, before the charge.
        LongInterestCharged {
            who: T::AccountId,
            netuid: NetUid,
            burned: u64,
            alpha_sold: u64,
            rate_bps: u32,
        },
        /// A long defaulted at a scheduled charge that left it no collateral. The pool got
        /// `lifted_alpha` back, and kept `alpha_kept` of the collateral; `alpha_refunded`
        /// went back to the holder's stake. `lifted_tao` stays with the holder.
        /// `tao_burned` is the interest this charge burned.
        LongDefaulted {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            tao_burned: u64,
        },
        /// A long reached its maximum duration and the chain defaulted it: the pool kept
        /// the collateral whose sale would pay `lifted_tao`, or all of it. The fields are
        /// those of `LongDefaulted`.
        LongExpired {
            who: T::AccountId,
            netuid: NetUid,
            lifted_tao: u64,
            lifted_alpha: u64,
            alpha_kept: u64,
            alpha_refunded: u64,
            tao_burned: u64,
        },
        /// A long was settled when its subnet was dissolved: its collateral got the share
        /// the same alpha gets as stake, of the subnet's pot with the lifted TAO of its
        /// longs counted in it. `price` is the TAO one alpha got in that split. Of the
        /// share, `paid` (the long's debt, TAO the holder has already) was deducted and
        /// `refund` went to the holder out of the pot.
        LongSettledOnDissolution {
            who: T::AccountId,
            netuid: NetUid,
            price: Price,
            paid: u64,
            refund: u64,
        },
        /// A short close burned pool TAO above what the short removed at open. On a
        /// holder's voluntary close, `tao` is the measured SubnetTAO excess after fees
        /// (buy-back swap fees are not burned). On a chain end that closes in full, `tao` is
        /// `cost − P` of the fee-free buy-back (update 39). The holder's cost and refund are
        /// unchanged either way. A force settle at end (default) does not burn a squeeze
        /// gain.
        ShortSqueezeBurned {
            who: T::AccountId,
            netuid: NetUid,
            tao: u64,
        },
        /// A short opened with `open_short_with_root_stake` locked `locked` of the
        /// holder's root stake on `hotkey` as its collateral. The stake stays staked and
        /// keeps earning; `PositionOpened` reports the same amount as `collateral`.
        ShortRootCollateralLocked {
            who: T::AccountId,
            netuid: NetUid,
            hotkey: T::AccountId,
            locked: u64,
        },
        /// `drawn` of the locked root stake of a short left the holder's stake: burned as
        /// interest, or moved into the short's custody to pay its end.
        ShortRootCollateralDrawn {
            who: T::AccountId,
            netuid: NetUid,
            hotkey: T::AccountId,
            drawn: u64,
        },
        /// A short ended and `released` of its locked root stake, the part its end did not
        /// draw, became free stake of the holder again.
        ShortRootCollateralReleased {
            who: T::AccountId,
            netuid: NetUid,
            hotkey: T::AccountId,
            released: u64,
        },
        /// Root changed the active per-wallet position limit.
        MaxPositionsPerHolderSet { limit: u32 },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Shorting is off: no short opens. Also in the block in which the first switch
        /// of the pallet was turned on: that block has no record of the pool at its
        /// start, and shorts open from the next block.
        ShortingDisabled,
        /// The subnet is being dissolved: its positions are settled by the dissolution alone,
        /// so none opens or closes.
        DissolutionInProgress,
        /// A short cannot open on root or before start_call; a long cannot open on root.
        SubnetNotInEmission,
        /// The caller already has a position of this side on this subnet.
        PositionExists,
        /// The caller already holds the most positions one coldkey may hold.
        TooManyPositions,
        /// The caller has no position of this side on this subnet.
        NoPosition,
        /// An amount is zero, or a lift would leave the pool without TAO or alpha.
        InvalidAmount,
        /// The mint would take the subnet's alpha issuance past 21,000,000.
        AlphaSupplyCap,
        /// The trade is worse than the caller's bound: the sale pays less than `min_tao_out`,
        /// or the buy-back costs more than `max_tao_in` or cannot be made at any price.
        SlippageExceeded,
        /// The position is below `min_notional`: a short's size at the spot price of the
        /// start of the block, a long's lifted TAO.
        BelowMinNotional,
        /// The open would take the counted amount of the subnet's shorts (each short's
        /// lifted TAO plus its proceeds, including shorts closed earlier in this block)
        /// past `max_short_share_bps` of its pool TAO at the start of the block, less the
        /// proceeds of this short.
        ShortInterestCapExceeded,
        /// The cover is not met. A short: the collateral and proceeds are below
        /// `M * max(P, q * spot)`, with the spot price of the start of the block. A long: the
        /// collateral and the lifted alpha together are below the dump cover of the lift,
        /// the alpha count that makes the pool whole after a dump of all the alpha the
        /// subnet has at the open, plus the alpha that pays the most interest the long can
        /// owe, on the pool of the start of the block or on the live pool.
        CoverageNotMet,
        /// The caller cannot pay the TAO (a short's collateral, or the lifted TAO the close
        /// of a long repays) and keep its account alive.
        InsufficientBalance,
        /// A position cannot pay for its close. A short: its proceeds and collateral do
        /// not pay the buy-back of all the alpha it owes, including the safety margin on
        /// that cost. A buying long: the sale of its locked alpha does not pay the lifted
        /// TAO. The close takes nothing from the holder's free balance. A long that is not
        /// a buying long never gets this error.
        CloseInsolvent,
        /// A parameter is outside its bounds; nothing was written.
        InvalidParams,
        /// An amount does not fit; the operation is refused.
        Overflow,
        /// Longing is off: no long opens. Also in the block in which the first switch of
        /// the pallet was turned on: that block has no record of the pool at its start,
        /// and longs open from the next block.
        LongingDisabled,
        /// The open would take the lifted TAO of the subnet's longs and buying longs past
        /// `max_long_share_bps` of its pool TAO after the lift, on the pool of the start
        /// of the block or on the live pool.
        LongInterestCapExceeded,
        /// The caller does not have that much free stake on the hotkey on this subnet. Stake
        /// that a lock or a miner collateral holds does not count.
        InsufficientStake,
        /// Buying longs are off: no buying long opens. Also in the block in which the first
        /// switch of the pallet was turned on: that block has no record of the pool at
        /// its start, and buying longs open from the next block.
        BuyLongingDisabled,
        /// The buy-back paid the rounded-up cost plus its safety margin, and the swap
        /// returned less alpha than the short owes. The close is refused and nothing is
        /// kept. Alpha the swap returned above the amount owed stays in the pool.
        BuyBackUnderfilled,
        /// A stable one-for-one subnet cannot open a short, long or buying long.
        StableSubnetNotAllowed,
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
        /// Records the pool of every subnet as it is at the start of this block, if any
        /// switch is on (`pool`): the checks of an open in this block read that record.
        /// Then adds this block to the debt index of every subnet with open positions, ends
        /// the positions whose end fires at this block (a short is closed in full or
        /// force-settled as a default, a long defaults) and runs the interest charges that
        /// fire at this block (`schedule`). There is no per-block budget: every position
        /// the draw picks, and every position left in a window that has ended, is processed
        /// here.
        ///
        /// The weight is counted after the work, from what ran: the measured idle hook
        /// plus the measured parts that ran on top of it, each side by its own measurement
        /// times the number of items it processed. A part that had nothing to do adds
        /// nothing: the idle hook's measurement has its fixed cost. A skipped index entry
        /// (a position of a subnet being dissolved) is charged as the work it replaces. A
        /// charge and an expiry are charged at the heaviest way each can end
        /// (`Self::short_charges_weight`, `Self::short_expiries_weight`), and those of a
        /// long at their own measurements (`Self::long_charges_weight`,
        /// `Self::long_expiries_weight`). The keys the walks read are charged at the
        /// database weight (`Self::schedule_reads_weight`), the always-on slow cover price
        /// walk (`Self::short_slow_price_update_weight`), and the switch-gated pool records
        /// (`Self::block_start_weight`). Per-block due work is capped by
        /// `MAX_DUE_EXPIRIES_PER_BLOCK` and `MAX_DUE_CHARGES_PER_BLOCK` so `on_initialize`
        /// stays safely below `MAXIMUM_BLOCK_WEIGHT` without a global position-count DoS cap;
        /// any remaining due items drain on the next block.
        fn on_initialize(now: BlockNumberFor<T>) -> Weight {
            // Room freed by closes in the previous block is available from this block.
            Self::clear_short_closed_counted_this_block();
            // Single pass over live subnets: settle averages (trading subnets), ShortSlowPrice
            // (always-on), and BlockStartPools (switch-gated).
            let (short_settle_price, slow_updated, recorded) = Self::step_pools_and_averages(now);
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
            <T as Config>::WeightInfo::on_initialize_idle()
                .saturating_add(short_settle_price)
                .saturating_add(Self::short_slow_price_update_weight(slow_updated))
                .saturating_add(Self::block_start_weight(recorded))
                .saturating_add(part(indexed, <T as Config>::WeightInfo::step_debt_indexes))
                .saturating_add(part(expired.shorts, Self::short_expiries_weight))
                .saturating_add(part(expired.longs, Self::long_expiries_weight))
                .saturating_add(part(collected.charges, Self::short_charges_weight))
                .saturating_add(part(collected.long_charges, Self::long_charges_weight))
                .saturating_add(Self::schedule_reads_weight(
                    expired.reads.saturating_add(collected.reads),
                ))
                .saturating_add(collected.flush_weight)
                .saturating_add(expired.flush_weight)
        }

        fn on_runtime_upgrade() -> Weight {
            migrations::initialize::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<alloc::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
            Ok(migrations::before::<T>().encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
            let before = migrations::Before::decode(&mut state.as_slice())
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

        /// Closes the caller's whole short on `netuid`: settles the accrued interest, buys
        /// the minted alpha back for at most `max_tao_in`, burns it and refunds the rest of
        /// the custody.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as Config>::WeightInfo::close_short())]
        pub fn close_short(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_tao_in: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_short(&who, netuid, max_tao_in, CloseBy::Holder).map(|_| ())
        }

        /// Opens a long on `netuid`: locks `collateral_alpha` of the caller's stake on
        /// `hotkey`, lifts `lifted_tao` and the matching alpha out of the pool and pays the
        /// TAO to the caller. The collateral is fixed here: it is never topped up.
        #[pallet::call_index(2)]
        #[pallet::weight(
            <T as Config>::WeightInfo::open_long()
                .saturating_add(pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_bound())
        )]
        pub fn open_long(
            origin: OriginFor<T>,
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let who = ensure_signed(origin)?;
            let result = Self::do_open_long(&who, netuid, lifted_tao, collateral_alpha, &hotkey);
            pallet_subtensor::Pallet::<T>::with_actual_weight(
                result,
                <T as Config>::WeightInfo::open_long().saturating_add(
                    pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_actual(&who),
                ),
            )
        }

        /// Closes the caller's whole long on `netuid`: settles the accrued interest from the
        /// collateral, takes the lifted TAO from the caller, puts it and the lifted alpha
        /// back into the pool and returns what is left of the collateral to the caller's
        /// stake.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::close_long())]
        pub fn close_long(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_long(&who, netuid).map(|_| ())
        }

        /// Turns shorting on or off: the one switch of `open_short`. Open shorts keep
        /// closing, paying interest, defaulting, expiring and settling at dissolution while
        /// it is off.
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

        /// Replaces `LendingParams` at once.
        #[pallet::call_index(12)]
        #[pallet::weight(<T as Config>::WeightInfo::set_lending_params())]
        pub fn set_lending_params(origin: OriginFor<T>, params: LendingParams) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_lending_params(params)
        }

        /// Turns longing on or off: the one switch of `open_long`. Open longs keep closing,
        /// paying interest, defaulting, expiring and settling at dissolution while it is
        /// off.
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

        /// Opens a buying long: locks `collateral_alpha` of the caller's stake, lifts
        /// `lifted_tao` out of the pool and spends it buying alpha. The bought alpha is
        /// locked with the collateral. The caller does not receive the TAO. Refused if the
        /// buy returns less than `min_alpha_out`.
        #[pallet::call_index(4)]
        #[pallet::weight(
            <T as Config>::WeightInfo::open_buy_long()
                .saturating_add(pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_bound())
        )]
        pub fn open_buy_long(
            origin: OriginFor<T>,
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
            hotkey: T::AccountId,
            min_alpha_out: u64,
        ) -> DispatchResultWithPostInfo {
            let who = ensure_signed(origin)?;
            let result = Self::do_open_buy_long(
                &who,
                netuid,
                lifted_tao,
                collateral_alpha,
                &hotkey,
                min_alpha_out,
            );
            pallet_subtensor::Pallet::<T>::with_actual_weight(
                result,
                <T as Config>::WeightInfo::open_buy_long().saturating_add(
                    pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_actual(&who),
                ),
            )
        }

        /// Closes the caller's buying long: sells locked alpha to put the lifted TAO back
        /// into the pool and returns the rest to the caller's stake. No TAO is taken from
        /// the caller's free balance.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::close_buy_long())]
        pub fn close_buy_long(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_buy_long(&who, netuid).map(|_| ())
        }

        /// Closes the caller's buying long with an opt-in free-TAO top-up cap (`max_tao_in`)
        /// to cover any interest or principal shortfall when unlocked/sellable alpha is
        /// insufficient to repay `lifted_tao` + accrued interest without burning conviction-locked
        /// collateral.
        #[pallet::call_index(22)]
        #[pallet::weight(
            <T as Config>::WeightInfo::close_buy_long()
                .saturating_add(T::DbWeight::get().reads_writes(2, 2))
        )]
        pub fn close_buy_long_v2(
            origin: OriginFor<T>,
            netuid: NetUid,
            max_tao_in: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_close_buy_long_with_max_tao(&who, netuid, max_tao_in).map(|_| ())
        }

        /// Turns buying longs on or off. Open buying longs keep closing, paying interest,
        /// defaulting, expiring and settling at dissolution while it is off.
        #[pallet::call_index(16)]
        #[pallet::weight(<T as Config>::WeightInfo::set_is_buy_longing_enabled())]
        pub fn set_is_buy_longing_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            ensure_root(origin)?;
            IsBuyLongingEnabled::<T>::put(enabled);
            Self::deposit_event(Event::IsBuyLongingEnabledSet { enabled });
            Ok(())
        }

        /// Sets how new shorts are funded: lifted out of the pool or minted. Open shorts
        /// keep the kind they opened with.
        #[pallet::call_index(17)]
        #[pallet::weight(<T as Config>::WeightInfo::set_short_funding())]
        pub fn set_short_funding(origin: OriginFor<T>, kind: ShortKind) -> DispatchResult {
            ensure_root(origin)?;
            ShortFunding::<T>::put(kind);
            Self::deposit_event(Event::ShortFundingSet { kind });
            Ok(())
        }

        /// Sets the active per-wallet position limit, within the encoded vector's bound.
        #[pallet::call_index(21)]
        #[pallet::weight(T::DbWeight::get().reads_writes(0, 1))]
        pub fn set_max_positions_per_holder(origin: OriginFor<T>, limit: u32) -> DispatchResult {
            ensure_root(origin)?;
            ensure!(
                (1..=T::MaxPositionsPerHolder::get()).contains(&limit),
                Error::<T>::InvalidParams
            );
            MaxPositionsPerHolderStore::<T>::put(limit);
            Self::deposit_event(Event::MaxPositionsPerHolderSet { limit });
            Ok(())
        }

        /// Sets the short-side multiplier on root proportion for the short staker yield:
        /// `y_short = multiplier × root_proportion`. Default 2.
        #[pallet::call_index(18)]
        #[pallet::weight(<T as Config>::WeightInfo::set_short_yield_per_root_proportion())]
        pub fn set_short_yield_per_root_proportion(
            origin: OriginFor<T>,
            multiplier: u32,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_short_yield_per_root_proportion(multiplier)
        }

        /// Sets the long-side multiplier on root proportion for the long staker yield:
        /// `y_long = multiplier × root_proportion`. Default 2.
        #[pallet::call_index(19)]
        #[pallet::weight(<T as Config>::WeightInfo::set_long_yield_per_root_proportion())]
        pub fn set_long_yield_per_root_proportion(
            origin: OriginFor<T>,
            multiplier: u32,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_long_yield_per_root_proportion(multiplier)
        }

        /// Opens a short on `netuid` as `open_short` does, with `collateral` locked out of
        /// the caller's root stake on `hotkey` instead of paid from its free balance. The
        /// stake stays staked and keeps earning root dividends; only `collateral` of it is
        /// locked. Custody holds the proceeds (and a lift-funded short's lifted TAO) alone.
        #[pallet::call_index(20)]
        #[pallet::weight(
            <T as Config>::WeightInfo::open_short_with_root_stake()
                .saturating_add(pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_bound())
        )]
        pub fn open_short_with_root_stake(
            origin: OriginFor<T>,
            netuid: NetUid,
            q: u64,
            collateral: u64,
            min_tao_out: u64,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let who = ensure_signed(origin)?;
            let result = Self::do_open_short_with_root_stake(
                &who,
                netuid,
                q,
                collateral,
                min_tao_out,
                &hotkey,
            );
            pallet_subtensor::Pallet::<T>::with_actual_weight(
                result,
                <T as Config>::WeightInfo::open_short_with_root_stake().saturating_add(
                    pallet_subtensor::Pallet::<T>::staking_hotkeys_walk_actual(&who),
                ),
            )
        }
    }
}

/// Maximum due expiries (shorts + longs combined) processed in one `on_initialize` hook.
/// Remaining due expiries stay in `Schedule` and drain on the next block, keeping
/// `Lending::on_initialize` safely below `MAXIMUM_BLOCK_WEIGHT` without a global position cap.
pub const MAX_DUE_EXPIRIES_PER_BLOCK: usize = 64;

/// Maximum due interest charges (shorts + longs combined) processed in one `on_initialize` hook.
/// Remaining due charges stay in `Schedule` and drain on the next block.
pub const MAX_DUE_CHARGES_PER_BLOCK: usize = 64;

/// Per-block cap on newly opened lending positions, enforced at extrinsic admission so no
/// single `END_SET_BLOCKS` expiry window can be spammed unboundedly.
pub const MAX_OPENS_PER_BLOCK: u32 = 512;

impl<T: Config> Pallet<T> {
    pub(crate) fn inc_holder_hotkey_use(coldkey: &T::AccountId, hotkey: &T::AccountId) {
        HolderHotkeyUseCount::<T>::mutate(coldkey, hotkey, |count| {
            *count = count.saturating_add(1);
        });
    }

    pub(crate) fn dec_holder_hotkey_use(coldkey: &T::AccountId, hotkey: &T::AccountId) {
        HolderHotkeyUseCount::<T>::mutate_exists(coldkey, hotkey, |count| {
            let next = count.unwrap_or(0).saturating_sub(1);
            *count = (next > 0).then_some(next);
        });
    }

    pub(crate) fn move_holder_hotkey_use(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) {
        if old_hotkey != new_hotkey {
            Self::dec_holder_hotkey_use(coldkey, old_hotkey);
            Self::inc_holder_hotkey_use(coldkey, new_hotkey);
        }
    }
}
