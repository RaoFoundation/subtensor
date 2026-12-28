//! # The tUSD/TAO pool on Liquidity Book
//!
//! The one place where tUSD and TAO trade, on the algorithm of Trader Joe's Liquidity Book
//! (LFJ v2). It replaces the canonical pool, a constant-product pool.
//!
//! - **Bins.** Liquidity sits in bins of one price each (`math`). Bin `id` trades at
//!   `(1 + BinStep / 10_000) ^ (id - 2^23)` tUSD per TAO. The active bin holds the price.
//!   Bins above it hold TAO only, bins below it tUSD only. A swap uses up the active bin and
//!   moves to the next bin with liquidity, at most [`Config::MaxBinsPerSwap`] bins.
//! - **Shares of a bin.** A provider deposits into the bins of its choice and gets shares of
//!   each: TAO above the price, tUSD below it, and the active bin's own mix in the active
//!   bin. One-sided liquidity is a range of bins on one side of the price. A share redeems
//!   its part of the bin at any time, even while the pool is disabled.
//! - **The fee.** A base fee, and a variable fee that grows with the bins that the price
//!   crossed recently, as Liquidity Book's volatility accumulator counts them
//!   ([`FeeParameters`]). The fee stays in the bin, for its providers.
//! - **The first deposit** opens the pool at the oracle's price: the active bin is the one
//!   of the oracle's price. Nobody opens it at a price of their choosing.
//! - **Limits**: one swap pays in at most a part of the value of the reserve it buys from,
//!   and all swaps in one direction a larger part in a window ([`SwapCaps`]).
//! - **Optional oracle guard.** If the admin sets [`OracleGuard`], swaps stop while the
//!   pool's price is further from the oracle's than that.
//! - **Time-weighted price** of the active bin, as the canonical pool kept it.
//! - **Protocol liquidity.** The hub puts tUSD of the protocol (the interest of the vaults on
//!   the spokes) into the bins below the price ([`Pallet::add_protocol_tusd`]). It belongs
//!   to [`Pallet::protocol_account`].

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
pub mod math;
#[cfg(test)]
mod mock;
pub mod runtime_api;
#[cfg(test)]
mod tests;
pub mod weights;

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
    PalletId,
    pallet_prelude::*,
    storage::with_storage_layer,
    traits::{
        fungible::{Inspect, Mutate},
        tokens::Preservation,
    },
};
use frame_system::pallet_prelude::*;
use scale_info::TypeInfo;
use sp_runtime::{Permill, traits::AccountIdConversion};
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{TaoBalance, Token, TusdBalance, rails::RateWindow};

pub use math::{PRICE_SCALE, Reserves, Side};
pub use pallet::*;
pub use weights::WeightInfo;

/// The TAO price of the oracle, tUSD per TAO times [`PRICE_SCALE`].
pub trait TaoUsdOracle {
    fn tao_usd_price() -> Option<u64>;
}

impl TaoUsdOracle for () {
    fn tao_usd_price() -> Option<u64> {
        None
    }
}

/// How many bins below the price the protocol's tUSD spreads over.
pub const PROTOCOL_BINS: u32 = 10;

/// The least value, in tUSD with 9 decimals, of the deposit that opens a bin: ten
/// dollars. Bins cost a place in the pool's list ([`Config::MaxBins`]) and a read in every
/// swap that crosses them; a bin of dust would cost others that for nothing.
pub const MIN_BIN_VALUE: u128 = 10_000_000_000;

/// What rounding may take off a position of [`MIN_BIN_VALUE`]: a tenth of a cent. The
/// virtual shares and the rounding down of a redemption leave a deposit of exactly the
/// least a little below it.
const ROUNDING_SLACK: u128 = 1_000_000;

#[freeze_struct("d39872e81ac42c56")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct SwapCaps {
    pub per_swap: Permill,
    pub per_window: Permill,
    pub window: u32,
}

#[freeze_struct("5d84175f80151c6b")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Flow {
    pub tusd_in: RateWindow,
    pub tao_in: RateWindow,
}

#[freeze_struct("4cae4cd6a67cb0c1")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct PriceAccumulator {
    pub cumulative: u128,
    pub updated_at: u32,
    pub reference: (u32, u128),
    pub checkpoint: (u32, u128),
}

/// One bin: what it holds and its shares.
#[freeze_struct("5236b5ed99afa899")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Bin {
    pub tao: u64,
    pub tusd: u64,
    pub shares: u128,
}

impl Bin {
    fn reserves(&self) -> Reserves {
        Reserves {
            tao: self.tao,
            tusd: self.tusd,
        }
    }
}

/// The parameters of the fee, as Liquidity Book's. Times in blocks; see [`math::FeeParams`].
#[freeze_struct("d2ccea7be9f7564d")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct FeeParameters {
    pub base_factor: u32,
    pub filter_period: u32,
    pub decay_period: u32,
    pub reduction_factor: u32,
    pub variable_fee_control: u32,
    pub max_volatility: u32,
}

impl From<FeeParameters> for math::FeeParams {
    fn from(p: FeeParameters) -> Self {
        math::FeeParams {
            base_factor: p.base_factor,
            filter_period: p.filter_period,
            decay_period: p.decay_period,
            reduction_factor: p.reduction_factor,
            variable_fee_control: p.variable_fee_control,
            max_volatility: p.max_volatility,
        }
    }
}

/// The volatility of the price, as Liquidity Book keeps it; see [`math::Volatility`].
#[freeze_struct("d09db2421c844a54")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct VolatilityState {
    pub accumulator: u32,
    pub reference: u32,
    pub id_reference: u32,
    pub updated_at: u32,
}

impl From<VolatilityState> for math::Volatility {
    fn from(v: VolatilityState) -> Self {
        math::Volatility {
            accumulator: v.accumulator,
            reference: v.reference,
            id_reference: v.id_reference,
            updated_at: v.updated_at,
        }
    }
}

impl From<math::Volatility> for VolatilityState {
    fn from(v: math::Volatility) -> Self {
        VolatilityState {
            accumulator: v.accumulator,
            reference: v.reference,
            id_reference: v.id_reference,
            updated_at: v.updated_at,
        }
    }
}

/// A deposit into one bin.
#[freeze_struct("84c44853073ad490")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct BinDeposit {
    pub id: u32,
    pub tao: TaoBalance,
    pub tusd: TusdBalance,
}

/// What one swap did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwapQuote {
    pub fee: u64,
    pub amount_out: u64,
}

/// Counts `amount` against a window of [`Flow`] at `now`, under the `limit` and `period`
/// that hold now; the limit follows the reserves. Returns `false`, changing nothing, if it
/// does not fit.
///
/// A swap may take what the window has under the new terms, with what was used given back
/// at the slower of the old and the new rate: a deposit that raises the limit does not
/// refill what was used before it. What was used beyond a limit that fell counts as a full
/// window here, not more: else a provider who leaves after a busy window, or who swaps
/// against its own liquidity and withdraws it, would shut the direction for many windows.
///
/// But the window keeps all that was used. While it holds more than the limit, it gives
/// the excess back at the highest limit that it held since (the rate it stores), and the
/// rest at the slower rate. So a limit that dips and returns does not reopen the window,
/// and a window full under a limit that fell is empty again within one window.
pub(crate) fn consume_window(
    window: &mut RateWindow,
    now: u32,
    limit: u64,
    period: u32,
    amount: u64,
) -> bool {
    let counted = RateWindow {
        used: window.used.min(limit),
        ..*window
    }
    .under_new_terms(now, limit, period)
    .used;
    match counted.checked_add(amount) {
        Some(next) if next <= limit => {}
        _ => return false,
    }
    let used = used_beyond_limit(window, now, limit, period)
        .max(counted)
        .saturating_add(amount);
    let rate = if used > limit {
        window.limit.max(limit)
    } else {
        limit
    };
    *window = RateWindow {
        limit: rate,
        period,
        used,
        updated_at: now,
    };
    true
}

/// What `window` still holds at `now` under `limit` and `period`, without dropping what
/// it holds beyond the limit: that excess goes at the window's own rate, under the slower
/// of the two periods, and then the rest at the slower of the two rates.
fn used_beyond_limit(window: &RateWindow, now: u32, limit: u64, period: u32) -> u64 {
    let Some(excess) = window.used.checked_sub(limit).filter(|excess| *excess != 0) else {
        return window.under_new_terms(now, limit, period).used;
    };
    let slower_period = window.period.max(period).max(1);
    let at_peak = RateWindow {
        period: slower_period,
        ..*window
    };
    // The blocks that the excess takes to go at the peak rate, rounded up.
    let blocks = u128::from(excess)
        .saturating_mul(u128::from(slower_period))
        .div_ceil(u128::from(window.limit.max(1)));
    let elapsed = u128::from(now.saturating_sub(window.updated_at));
    if blocks >= elapsed {
        return at_peak.used_at(now);
    }
    // Within `elapsed`, so it fits in a block number.
    let drained_at = window
        .updated_at
        .saturating_add(u32::try_from(blocks).unwrap_or(u32::MAX));
    RateWindow {
        used: limit,
        updated_at: drained_at,
        ..*window
    }
    .under_new_terms(now, limit, period)
    .used
}

#[frame_support::pallet]
#[allow(clippy::expect_used)]
pub mod pallet {
    use super::*;

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    #[pallet::config]
    pub trait Config: frame_system::Config + pallet_tusd::Config {
        /// TAO.
        type Currency: Mutate<Self::AccountId, Balance = TaoBalance>;

        /// Sets the fee, the caps, the guard, and enables the pool.
        type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// May disable the pool, and nothing else.
        type PauseOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// The TAO price that opens the pool, and that the guard compares with.
        type PriceOracle: TaoUsdOracle;

        /// The account of the reserves, and of the protocol's liquidity.
        #[pallet::constant]
        type PalletId: Get<PalletId>;

        /// The step between the prices of two bins, in basis points.
        #[pallet::constant]
        type BinStep: Get<u16>;

        /// The most bins that one swap crosses.
        #[pallet::constant]
        type MaxBinsPerSwap: Get<u32>;

        /// The most bins with liquidity.
        #[pallet::constant]
        type MaxBins: Get<u32>;

        /// The most bins that one deposit or withdrawal names.
        #[pallet::constant]
        type MaxBinsPerCall: Get<u32>;

        /// The blocks that the time-weighted price averages over, at least.
        #[pallet::constant]
        type TwapPeriod: Get<u32>;

        type WeightInfo: WeightInfo;
    }

    #[pallet::type_value]
    pub fn DefaultFeeParameters() -> FeeParameters {
        // A base fee of 0.3% at a step of 20 basis points; the variable fee and its periods
        // as Liquidity Book's pairs have them, with blocks of 12 seconds.
        FeeParameters {
            base_factor: 15_000,
            filter_period: 3,
            decay_period: 50,
            reduction_factor: 5_000,
            variable_fee_control: 40_000,
            max_volatility: 350_000,
        }
    }

    #[pallet::type_value]
    pub fn DefaultSwapCaps() -> SwapCaps {
        SwapCaps {
            per_swap: Permill::from_percent(2),
            per_window: Permill::from_percent(20),
            window: 300,
        }
    }

    /// ITEM --> bool | Whether swaps and deposits are open.
    #[pallet::storage]
    pub type Enabled<T> = StorageValue<_, bool, ValueQuery>;

    /// ITEM --> TAO | The TAO in all bins.
    #[pallet::storage]
    pub type ReserveTao<T> = StorageValue<_, TaoBalance, ValueQuery>;

    /// ITEM --> tUSD | The tUSD in all bins.
    #[pallet::storage]
    pub type ReserveTusd<T> = StorageValue<_, TusdBalance, ValueQuery>;

    /// ITEM --> id | The bin of the price. Zero until the first deposit.
    #[pallet::storage]
    pub type ActiveId<T> = StorageValue<_, u32, ValueQuery>;

    /// MAP ( id ) --> Bin | The bins with shares.
    #[pallet::storage]
    pub type Bins<T> = StorageMap<_, Twox64Concat, u32, Bin, OptionQuery>;

    /// ITEM --> [id] | The ids of [`Bins`], in order.
    #[pallet::storage]
    pub type BinIds<T: Config> = StorageValue<_, BoundedVec<u32, T::MaxBins>, ValueQuery>;

    /// DMAP ( provider, id ) --> shares | The shares of each provider in each bin.
    #[pallet::storage]
    pub type Positions<T: Config> =
        StorageDoubleMap<_, Blake2_128Concat, T::AccountId, Twox64Concat, u32, u128, ValueQuery>;

    /// ITEM --> FeeParameters | The fee.
    #[pallet::storage]
    pub type Fees<T> = StorageValue<_, FeeParameters, ValueQuery, DefaultFeeParameters>;

    /// ITEM --> VolatilityState | The volatility of the price.
    #[pallet::storage]
    pub type Volatility<T> = StorageValue<_, VolatilityState, ValueQuery>;

    /// ITEM --> SwapCaps | The limits of swaps.
    #[pallet::storage]
    pub type Caps<T> = StorageValue<_, SwapCaps, ValueQuery, DefaultSwapCaps>;

    /// ITEM --> Flow | What swaps paid in, in each direction, in the window.
    #[pallet::storage]
    pub type RecentFlow<T> = StorageValue<_, Flow, ValueQuery>;

    /// ITEM --> PriceAccumulator | The history of the price.
    #[pallet::storage]
    pub type Accumulator<T> = StorageValue<_, PriceAccumulator, ValueQuery>;

    /// ITEM --> Permill | If set, swaps stop while the price is further than this from
    /// the oracle's.
    #[pallet::storage]
    pub type OracleGuard<T> = StorageValue<_, Permill, OptionQuery>;

    /// ITEM --> (block, tao, tusd) | The reserves that a swap reached in that block before
    /// the first deposit, withdrawal or swap of the block changed them. The swap caps follow
    /// the lower of these and the reserves now: a deposit and a swap in one block cannot
    /// raise the caps for the swap, and a withdrawal lowers them at once.
    #[pallet::storage]
    pub type CapReserves<T> = StorageValue<_, (u32, u64, u64), ValueQuery>;

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        EnabledSet {
            enabled: bool,
        },
        FeeParametersSet {
            fees: FeeParameters,
        },
        SwapCapsSet {
            caps: SwapCaps,
        },
        OracleGuardSet {
            guard: Option<Permill>,
        },
        /// `who` put `tao` and `tusd` into bin `id` for `shares` of it.
        LiquidityAdded {
            who: T::AccountId,
            id: u32,
            tao: TaoBalance,
            tusd: TusdBalance,
            shares: u128,
        },
        /// `who` took `tao` and `tusd` out of bin `id` for `shares` of it.
        LiquidityRemoved {
            who: T::AccountId,
            id: u32,
            tao: TaoBalance,
            tusd: TusdBalance,
            shares: u128,
        },
        TusdSwappedForTao {
            who: T::AccountId,
            tusd_in: TusdBalance,
            tao_out: TaoBalance,
            fee: TusdBalance,
            active_id: u32,
        },
        TaoSwappedForTusd {
            who: T::AccountId,
            tao_in: TaoBalance,
            tusd_out: TusdBalance,
            fee: TaoBalance,
            active_id: u32,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        PoolDisabled,
        NoLiquidity,
        AmountTooLow,
        SlippageExceeded,
        SwapTooLarge,
        SwapRateLimited,
        InsufficientShares,
        OracleUnavailable,
        /// The pool's price is further from the oracle's than the guard allows.
        PriceOffOracle,
        /// A deposit puts tUSD above the price or TAO below it.
        WrongSide,
        /// The active bin moved further than the deposit allows.
        PriceMoved,
        /// No more bins fit.
        TooManyBins,
        /// The bin is beyond the prices that the pool has.
        BinOutOfRange,
        InvalidFees,
        InvalidCaps,
        Overflow,
        /// The protocol holds no shares in the bin.
        NoProtocolShares,
        /// The bin is further from the price than a deposit may be
        /// ([`Pallet::max_deposit_distance`]).
        TooFarFromPrice,
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        #[cfg(feature = "try-runtime")]
        fn try_state(_n: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
            Self::do_try_state()
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Puts liquidity into bins: TAO into bins above the price, tUSD into bins below it,
        /// and into the active bin as much of its own mix as the deposit covers. The first
        /// deposit opens the pool at the bin of the oracle's price. Refused if the active bin
        /// is more than `max_drift` bins from `expected_active`.
        #[pallet::call_index(0)]
        #[pallet::weight(<T as Config>::WeightInfo::add_liquidity(bins.len() as u32))]
        pub fn add_liquidity(
            origin: OriginFor<T>,
            bins: BoundedVec<BinDeposit, T::MaxBinsPerCall>,
            expected_active: u32,
            max_drift: u32,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_add_liquidity(&who, &bins, expected_active, max_drift)
        }

        /// Redeems shares of bins: their part of what each bin holds, at least `min_tao` and
        /// `min_tusd` in all. Open even while the pool is disabled.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as Config>::WeightInfo::remove_liquidity(bins.len() as u32))]
        pub fn remove_liquidity(
            origin: OriginFor<T>,
            bins: BoundedVec<(u32, u128), T::MaxBinsPerCall>,
            min_tao: TaoBalance,
            min_tusd: TusdBalance,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_remove_liquidity(&who, &bins, min_tao, min_tusd)
        }

        /// Swaps `amount_in` of the signer's tUSD for at least `min_out` TAO.
        #[pallet::call_index(2)]
        #[pallet::weight(<T as Config>::WeightInfo::swap_tusd_for_tao(T::MaxBinsPerSwap::get()))]
        pub fn swap_tusd_for_tao(
            origin: OriginFor<T>,
            amount_in: TusdBalance,
            min_out: TaoBalance,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_swap_tusd_for_tao(&who, amount_in, min_out).map(|_| ())
        }

        /// Swaps `amount_in` of the signer's TAO for at least `min_out` tUSD.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::swap_tao_for_tusd(T::MaxBinsPerSwap::get()))]
        pub fn swap_tao_for_tusd(
            origin: OriginFor<T>,
            amount_in: TaoBalance,
            min_out: TusdBalance,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_swap_tao_for_tusd(&who, amount_in, min_out).map(|_| ())
        }

        /// Enables or disables swaps and deposits. The pause origin may only disable.
        #[pallet::call_index(4)]
        #[pallet::weight(<T as Config>::WeightInfo::set_enabled())]
        pub fn set_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            let may_pause =
                !enabled && <T as Config>::PauseOrigin::try_origin(origin.clone()).is_ok();
            if !may_pause {
                <T as Config>::AdminOrigin::ensure_origin(origin)?;
            }
            if enabled && !Enabled::<T>::get() && Self::has_liquidity() {
                // The price stood still while nobody could trade: it says nothing of the
                // market since. The average starts again from now, and there is none for
                // `TwapPeriod`.
                Self::accrue_price();
                Accumulator::<T>::mutate(|accumulator| {
                    let now = Self::now();
                    accumulator.updated_at = now;
                    accumulator.reference = (now, accumulator.cumulative);
                    accumulator.checkpoint = (now, accumulator.cumulative);
                });
            }
            Enabled::<T>::put(enabled);
            Self::deposit_event(Event::EnabledSet { enabled });
            Ok(())
        }

        /// Sets the parameters of the fee.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::set_fee_parameters())]
        pub fn set_fee_parameters(origin: OriginFor<T>, fees: FeeParameters) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                fees.reduction_factor <= 10_000 && fees.filter_period < fees.decay_period,
                Error::<T>::InvalidFees
            );
            Fees::<T>::put(fees);
            Self::deposit_event(Event::FeeParametersSet { fees });
            Ok(())
        }

        /// Sets the swap caps.
        #[pallet::call_index(6)]
        #[pallet::weight(<T as Config>::WeightInfo::set_swap_caps())]
        pub fn set_swap_caps(origin: OriginFor<T>, caps: SwapCaps) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                !caps.per_swap.is_zero() && !caps.per_window.is_zero() && caps.window != 0,
                Error::<T>::InvalidCaps
            );
            Caps::<T>::put(caps);
            Self::deposit_event(Event::SwapCapsSet { caps });
            Ok(())
        }

        /// Sets, or removes, how far the price may be from the oracle's for swaps to run.
        #[pallet::call_index(7)]
        #[pallet::weight(<T as Config>::WeightInfo::set_swap_caps())]
        pub fn set_oracle_guard(origin: OriginFor<T>, guard: Option<Permill>) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            OracleGuard::<T>::set(guard);
            Self::deposit_event(Event::OracleGuardSet { guard });
            Ok(())
        }

        /// Redeems every share that the protocol holds in `bins` and pays what they redeem
        /// to `to`. The protocol's liquidity has no key: without this call its bins would
        /// hold places of the pool's list for good once the price leaves them.
        #[pallet::call_index(8)]
        #[pallet::weight(<T as Config>::WeightInfo::remove_liquidity(bins.len() as u32))]
        pub fn remove_protocol_liquidity(
            origin: OriginFor<T>,
            bins: BoundedVec<u32, T::MaxBinsPerCall>,
            to: T::AccountId,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let owner = Self::protocol_account();
            let mut redeemed = alloc::vec::Vec::with_capacity(bins.len());
            for id in bins {
                let shares = Positions::<T>::get(&owner, id);
                ensure!(shares != 0, Error::<T>::NoProtocolShares);
                redeemed.push((id, shares));
            }
            Self::remove_for(&owner, &to, &redeemed, 0.into(), 0.into())
        }
    }
}

impl<T: Config> Pallet<T> {
    /// Moves every share that `old` holds in the pool's bins to `new`: the swap of a
    /// coldkey. The bins and their totals do not change. An account holds shares in at
    /// most every bin there is ([`Config::MaxBins`]). Returns the positions moved.
    pub fn rekey(old: &T::AccountId, new: &T::AccountId) -> u64 {
        if old == new {
            return 0;
        }
        let held: alloc::vec::Vec<(u32, u128)> = Positions::<T>::drain_prefix(old).collect();
        let moved = held.len() as u64;
        for (id, shares) in held {
            Positions::<T>::mutate(new, id, |position| {
                *position = position.saturating_add(shares)
            });
        }
        moved
    }

    /// The account that holds the reserves.
    pub fn account_id() -> T::AccountId {
        <T as Config>::PalletId::get().into_account_truncating()
    }

    /// The account that owns the protocol's liquidity. It has no key.
    pub fn protocol_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating(*b"prot")
    }

    /// The reserves of the bins that a swap can reach from the price now: the active bin
    /// and the bins at most [`Config::MaxBinsPerSwap`] bins from it.
    pub fn reachable_reserves() -> Reserves {
        let ids = BinIds::<T>::get();
        let active = ActiveId::<T>::get();
        let reach = T::MaxBinsPerSwap::get();
        let low = active.saturating_sub(reach);
        let high = active.saturating_add(reach);
        let from = ids.partition_point(|id| *id < low);
        let mut reserves = Reserves::default();
        for id in ids.iter().skip(from).take_while(|id| **id <= high) {
            if let Some(bin) = Bins::<T>::get(id) {
                reserves.tao = reserves.tao.saturating_add(bin.tao);
                reserves.tusd = reserves.tusd.saturating_add(bin.tusd);
            }
        }
        reserves
    }

    /// The pool's reserves, all bins together.
    pub fn reserves() -> Reserves {
        Reserves {
            tao: ReserveTao::<T>::get().to_u64(),
            tusd: ReserveTusd::<T>::get().to_u64(),
        }
    }

    fn has_liquidity() -> bool {
        !BinIds::<T>::get().is_empty()
    }

    fn price_of(id: u32) -> Result<u128, Error<T>> {
        math::price_of(id, T::BinStep::get()).ok_or(Error::<T>::BinOutOfRange)
    }

    /// The tUSD price of one TAO now, the active bin's, scaled by [`PRICE_SCALE`]. `None`
    /// without liquidity.
    pub fn spot_price() -> Option<u64> {
        if !Self::has_liquidity() {
            return None;
        }
        Self::price_of(ActiveId::<T>::get())
            .ok()
            .map(math::to_public)
    }

    /// The tUSD price of one TAO averaged over at least [`Config::TwapPeriod`] blocks,
    /// scaled by [`PRICE_SCALE`]. `None` until the pool has that much history. The price of a
    /// block enters the average only through what stood at its end.
    pub fn twap_price() -> Option<u64> {
        if !Self::has_liquidity() {
            return None;
        }
        let now = Self::now();
        let accumulator = Self::accrued(Accumulator::<T>::get(), now);
        let (since, cumulative_then) = accumulator.reference;
        let blocks = now.checked_sub(since)?;
        if blocks < T::TwapPeriod::get().max(1) {
            return None;
        }
        let average = accumulator
            .cumulative
            .checked_sub(cumulative_then)?
            .checked_div(u128::from(blocks))?;
        u64::try_from(average).ok()
    }

    /// What `amount_in` tUSD buys in TAO now, caps aside.
    pub fn quote_tusd_for_tao(amount_in: TusdBalance) -> Option<TaoBalance> {
        Self::simulate(Side::TusdIn, amount_in.to_u64())
            .ok()
            .map(|(quote, ..)| quote.amount_out.into())
    }

    /// What `amount_in` TAO buys in tUSD now, caps aside.
    pub fn quote_tao_for_tusd(amount_in: TaoBalance) -> Option<TusdBalance> {
        Self::simulate(Side::TaoIn, amount_in.to_u64())
            .ok()
            .map(|(quote, ..)| quote.amount_out.into())
    }

    /// Runs a swap on copies of the bins: what it pays, the bins it changes, where the
    /// price ends and the volatility then. Pays all of `amount_in` or fails.
    #[allow(clippy::type_complexity)]
    fn simulate(
        side: Side,
        amount_in: u64,
    ) -> Result<(SwapQuote, alloc::vec::Vec<(u32, Bin)>, u32, VolatilityState), Error<T>> {
        ensure!(Self::has_liquidity(), Error::<T>::NoLiquidity);
        ensure!(amount_in != 0, Error::<T>::AmountTooLow);
        let step = T::BinStep::get();
        let params: math::FeeParams = Fees::<T>::get().into();
        let ids = BinIds::<T>::get();
        let mut active = ActiveId::<T>::get();
        let start = active;
        let mut volatility: math::Volatility =
            math::Volatility::from(Volatility::<T>::get()).started(&params, Self::now(), active);
        let mut changed = alloc::vec::Vec::new();
        let mut remaining = amount_in;
        let mut quote = SwapQuote::default();
        let mut crossed: u32 = 0;
        while remaining != 0 {
            crossed = crossed.saturating_add(1);
            ensure!(
                crossed <= T::MaxBinsPerSwap::get(),
                Error::<T>::SwapTooLarge
            );
            volatility = volatility.at(&params, active);
            let mut bin = Bins::<T>::get(active).unwrap_or_default();
            let result = math::swap_in_bin(
                bin.reserves(),
                Self::price_of(active)?,
                side,
                remaining,
                volatility.fee(&params, step),
            )
            .ok_or(Error::<T>::Overflow)?;
            if result.amount_in != 0 {
                match side {
                    Side::TusdIn => {
                        bin.tusd = bin
                            .tusd
                            .checked_add(result.amount_in)
                            .ok_or(Error::<T>::Overflow)?;
                        bin.tao = bin.tao.saturating_sub(result.amount_out);
                    }
                    Side::TaoIn => {
                        bin.tao = bin
                            .tao
                            .checked_add(result.amount_in)
                            .ok_or(Error::<T>::Overflow)?;
                        bin.tusd = bin.tusd.saturating_sub(result.amount_out);
                    }
                }
                changed.push((active, bin));
                remaining = remaining.saturating_sub(result.amount_in);
                quote.fee = quote.fee.saturating_add(result.fee);
                quote.amount_out = quote.amount_out.saturating_add(result.amount_out);
            }
            if remaining == 0 {
                break;
            }
            // The bin has nothing left to pay: the price moves to the next bin with
            // liquidity, up for TAO bought, down for TAO sold.
            let next = match side {
                Side::TusdIn => ids.iter().copied().find(|id| *id > active),
                Side::TaoIn => ids.iter().rev().copied().find(|id| *id < active),
            };
            active = next.ok_or(Error::<T>::NoLiquidity)?;
            // The price moves at most as many bins as a swap may cross, empty bins
            // counted: a jump over a gap would move the price, and the averages that
            // follow it, as far as the gap is wide.
            ensure!(
                active.abs_diff(start) <= T::MaxBinsPerSwap::get(),
                Error::<T>::SwapTooLarge
            );
        }
        ensure!(quote.amount_out != 0, Error::<T>::AmountTooLow);
        Ok((quote, changed, active, volatility.into()))
    }

    /// See [`Pallet::add_liquidity`].
    pub fn do_add_liquidity(
        who: &T::AccountId,
        bins: &[BinDeposit],
        expected_active: u32,
        max_drift: u32,
    ) -> DispatchResult {
        ensure!(Enabled::<T>::get(), Error::<T>::PoolDisabled);
        ensure!(!bins.is_empty(), Error::<T>::AmountTooLow);
        let first = !Self::has_liquidity();
        let active = if first {
            let oracle = T::PriceOracle::tao_usd_price().ok_or(Error::<T>::OracleUnavailable)?;
            let price = math::to_internal(oracle).ok_or(Error::<T>::Overflow)?;
            math::id_of(price, T::BinStep::get()).ok_or(Error::<T>::BinOutOfRange)?
        } else {
            ActiveId::<T>::get()
        };
        ensure!(
            active.abs_diff(expected_active) <= max_drift,
            Error::<T>::PriceMoved
        );
        with_storage_layer(|| {
            Self::accrue_price();
            if first {
                ActiveId::<T>::put(active);
                let now = Self::now();
                Accumulator::<T>::put(PriceAccumulator {
                    cumulative: 0,
                    updated_at: now,
                    reference: (now, 0),
                    checkpoint: (now, 0),
                });
                Volatility::<T>::put(VolatilityState {
                    id_reference: active,
                    updated_at: now,
                    ..Default::default()
                });
            }
            let mut cost = Reserves::default();
            for deposit in bins {
                cost = Self::sum(cost, Self::deposit_into(who, deposit, active)?)?;
            }
            Self::take(who, cost)
        })
    }

    fn sum(a: Reserves, b: Reserves) -> Result<Reserves, DispatchError> {
        Ok(Reserves {
            tao: a.tao.checked_add(b.tao).ok_or(Error::<T>::Overflow)?,
            tusd: a.tusd.checked_add(b.tusd).ok_or(Error::<T>::Overflow)?,
        })
    }

    /// Takes `cost` from `payer` into the pool account, all of a deposit's bins at once: a
    /// payer who puts in all its tUSD is not left below the tUSD minimum between bins.
    fn take(payer: &T::AccountId, cost: Reserves) -> DispatchResult {
        let pool = Self::account_id();
        if cost.tao != 0 {
            <T as Config>::Currency::transfer(
                payer,
                &pool,
                cost.tao.into(),
                Preservation::Expendable,
            )?;
        }
        if cost.tusd != 0 {
            pallet_tusd::Pallet::<T>::do_transfer(payer, &pool, cost.tusd.into())?;
        }
        Ok(())
    }

    /// Pays `amount` TAO of the pool to `to`. The pool account keeps the existential
    /// deposit: below it the account would be reaped and the reserve lost to dust removal.
    /// A payment that would take it below keeps the difference, at most the existential
    /// deposit, so only the pool's last payments can be short by it.
    /// Returns what reached `to`.
    fn pay_tao(to: &T::AccountId, amount: u64) -> Result<u64, DispatchError> {
        if amount == 0 {
            return Ok(0);
        }
        let pool = Self::account_id();
        let keep = <T as Config>::Currency::minimum_balance().to_u64();
        let free = <T as Config>::Currency::balance(&pool).to_u64();
        let paid = amount.min(free.saturating_sub(keep));
        if paid == 0 {
            return Ok(0);
        }
        <T as Config>::Currency::transfer(&pool, to, paid.into(), Preservation::Preserve)?;
        Ok(paid)
    }

    /// Pays `amount` tUSD of the pool to `to`. The pool may keep less than the tUSD
    /// minimum. A payment that would leave `to` below that minimum stays in the pool: at
    /// most a cent, so that a withdrawal of a TAO-heavy position never fails on it.
    /// Returns what reached `to`.
    fn pay_tusd(to: &T::AccountId, amount: u64, keep_dust: bool) -> Result<u64, DispatchError> {
        if amount == 0 {
            return Ok(0);
        }
        let held = pallet_tusd::Pallet::<T>::balance(to).to_u64();
        let least = <T as pallet_tusd::Config>::MinBalance::get().to_u64();
        if keep_dust && held.saturating_add(amount) < least {
            return Ok(0);
        }
        pallet_tusd::Pallet::<T>::do_transfer_from_reserve(&Self::account_id(), to, amount.into())?;
        Ok(amount)
    }

    /// The price that values a position in bin `id`: the lower of the bin's own and the
    /// active bin's. TAO far above the price is worth the market's price, not the bin's:
    /// else a few rao in a far bin would count as the least of a position.
    fn value_price(id: u32, active: u32) -> Result<u128, Error<T>> {
        Ok(Self::price_of(id)?.min(Self::price_of(active)?))
    }

    /// Puts `deposit` into its bin, for shares of `owner`, and returns what it costs. The
    /// caller takes the cost from the payer ([`Pallet::take`]).
    /// How many bins from the active one a deposit may be: a quarter of
    /// [`Config::MaxBins`], so that the bins about the price hold at most half of the list.
    pub fn max_deposit_distance() -> u32 {
        T::MaxBins::get() / 4
    }

    fn deposit_into(
        owner: &T::AccountId,
        deposit: &BinDeposit,
        active: u32,
    ) -> Result<Reserves, DispatchError> {
        Self::note_cap_reserves();
        let offered = Reserves {
            tao: deposit.tao.to_u64(),
            tusd: deposit.tusd.to_u64(),
        };
        // A deposit far from the price pays nobody's swap, and holds a place of the list
        // of bins that all providers share: within this distance, a griefer cannot fill
        // the list at once, and $10 at the bin's price is near $10 at the market's.
        ensure!(
            deposit.id.abs_diff(active) <= Self::max_deposit_distance(),
            Error::<T>::TooFarFromPrice
        );
        let mut bin = Bins::<T>::get(deposit.id).unwrap_or_default();
        let cost = if deposit.id > active {
            ensure!(offered.tusd == 0, Error::<T>::WrongSide);
            offered
        } else if deposit.id < active {
            ensure!(offered.tao == 0, Error::<T>::WrongSide);
            offered
        } else {
            math::active_cost(bin.reserves(), offered).ok_or(Error::<T>::Overflow)?
        };
        let price = Self::price_of(deposit.id)?;
        let shares = math::shares_for(bin.reserves(), bin.shares, cost, price)
            .ok_or(Error::<T>::Overflow)?;
        ensure!(shares != 0, Error::<T>::AmountTooLow);
        // A bin holds a place of the pool's list of bins for as long as it has shares,
        // and every swap that crosses it reads it. So every position is worth at least
        // [`MIN_BIN_VALUE`] when it is made or changed, and a bin with shares is worth
        // as much: dust cannot hold the places. The protocol's own deposits of tUSD may
        // be smaller.
        if *owner != Self::protocol_account() {
            let held = Positions::<T>::get(owner, deposit.id).saturating_add(shares);
            let after = Reserves {
                tao: bin.tao.checked_add(cost.tao).ok_or(Error::<T>::Overflow)?,
                tusd: bin
                    .tusd
                    .checked_add(cost.tusd)
                    .ok_or(Error::<T>::Overflow)?,
            };
            let total = bin.shares.checked_add(shares).ok_or(Error::<T>::Overflow)?;
            let worth = Self::value_price(deposit.id, active)?;
            ensure!(
                Self::position_value(after, total, held, worth)?.saturating_add(ROUNDING_SLACK)
                    >= MIN_BIN_VALUE,
                Error::<T>::AmountTooLow
            );
        }
        if bin.shares == 0 {
            BinIds::<T>::try_mutate(|ids| {
                let at = ids.binary_search(&deposit.id).unwrap_or_else(|at| at);
                ids.try_insert(at, deposit.id)
                    .map_err(|_| Error::<T>::TooManyBins)
            })?;
        }
        bin.tao = bin.tao.checked_add(cost.tao).ok_or(Error::<T>::Overflow)?;
        bin.tusd = bin
            .tusd
            .checked_add(cost.tusd)
            .ok_or(Error::<T>::Overflow)?;
        bin.shares = bin.shares.checked_add(shares).ok_or(Error::<T>::Overflow)?;
        Bins::<T>::insert(deposit.id, bin);
        Positions::<T>::mutate(owner, deposit.id, |held| {
            *held = held.saturating_add(shares)
        });
        Self::add_reserves(cost)?;
        Self::deposit_event(Event::LiquidityAdded {
            who: owner.clone(),
            id: deposit.id,
            tao: cost.tao.into(),
            tusd: cost.tusd.into(),
            shares,
        });
        Ok(cost)
    }

    /// Puts `amount` tUSD of `from` into the [`PROTOCOL_BINS`] bins below the price, in equal
    /// parts, for shares of [`Pallet::protocol_account`]: the protocol's liquidity, bids for
    /// TAO. Fails while the pool has no liquidity.
    pub fn add_protocol_tusd(from: &T::AccountId, amount: TusdBalance) -> DispatchResult {
        ensure!(Self::has_liquidity(), Error::<T>::NoLiquidity);
        let active = ActiveId::<T>::get();
        let total = amount.to_u64();
        let part = total
            .checked_div(u64::from(PROTOCOL_BINS))
            .ok_or(Error::<T>::Overflow)?;
        ensure!(part != 0, Error::<T>::AmountTooLow);
        let owner = Self::protocol_account();
        with_storage_layer(|| {
            Self::accrue_price();
            let mut left = total;
            for below in 1..=PROTOCOL_BINS {
                let id = active.checked_sub(below).ok_or(Error::<T>::BinOutOfRange)?;
                // The last bin takes what division left over.
                let tusd = if below == PROTOCOL_BINS { left } else { part };
                left = left.saturating_sub(tusd);
                let deposit = BinDeposit {
                    id,
                    tao: TaoBalance::from(0),
                    tusd: tusd.into(),
                };
                Self::deposit_into(&owner, &deposit, active)?;
            }
            Self::take(
                from,
                Reserves {
                    tao: 0,
                    tusd: total,
                },
            )
        })
    }

    /// What `held` of the `total` shares of a bin with `reserves` are worth in tUSD at
    /// `price`.
    fn position_value(
        reserves: Reserves,
        total: u128,
        held: u128,
        price: u128,
    ) -> Result<u128, DispatchError> {
        let part = math::redemption(reserves, total, held).ok_or(Error::<T>::Overflow)?;
        Ok(math::value(part, price).ok_or(Error::<T>::Overflow)?)
    }

    /// See [`Pallet::remove_liquidity`].
    pub fn do_remove_liquidity(
        who: &T::AccountId,
        bins: &[(u32, u128)],
        min_tao: TaoBalance,
        min_tusd: TusdBalance,
    ) -> DispatchResult {
        Self::remove_for(who, who, bins, min_tao, min_tusd)
    }

    /// Redeems `bins` of the shares of `who` and pays what they redeem to `to`.
    fn remove_for(
        who: &T::AccountId,
        to: &T::AccountId,
        bins: &[(u32, u128)],
        min_tao: TaoBalance,
        min_tusd: TusdBalance,
    ) -> DispatchResult {
        ensure!(!bins.is_empty(), Error::<T>::AmountTooLow);
        with_storage_layer(|| {
            Self::accrue_price();
            let active = ActiveId::<T>::get();
            let mut paid = Reserves::default();
            for (id, shares) in bins {
                let held = Positions::<T>::get(who, id);
                ensure!(*shares != 0, Error::<T>::AmountTooLow);
                ensure!(*shares <= held, Error::<T>::InsufficientShares);
                let mut bin = Bins::<T>::get(id).ok_or(Error::<T>::InsufficientShares)?;
                let mut out = math::redemption(bin.reserves(), bin.shares, *shares)
                    .ok_or(Error::<T>::Overflow)?;
                bin.tao = bin.tao.saturating_sub(out.tao);
                bin.tusd = bin.tusd.saturating_sub(out.tusd);
                bin.shares = bin.shares.saturating_sub(*shares);
                // A burn that pays nothing would only move value to the shares that stay.
                ensure!(
                    out.tao != 0 || out.tusd != 0 || bin.shares == 0,
                    Error::<T>::AmountTooLow
                );
                if bin.shares == 0 {
                    Bins::<T>::remove(id);
                    BinIds::<T>::mutate(|ids| ids.retain(|kept| kept != id));
                    // What rounding left in the bin goes with the last share, and its
                    // event says so.
                    out.tao = out.tao.saturating_add(bin.tao);
                    out.tusd = out.tusd.saturating_add(bin.tusd);
                } else {
                    Bins::<T>::insert(id, bin);
                }
                let rest = held.saturating_sub(*shares);
                // A position that stays is worth the least that a deposit makes: else a
                // deposit and a burn of all but a share would hold the bin's place for dust.
                if rest != 0 && bin.shares != 0 && *who != Self::protocol_account() {
                    let worth = Self::value_price(*id, active)?;
                    ensure!(
                        Self::position_value(bin.reserves(), bin.shares, rest, worth)?
                            .saturating_add(ROUNDING_SLACK)
                            >= MIN_BIN_VALUE,
                        Error::<T>::AmountTooLow
                    );
                }
                if rest == 0 {
                    Positions::<T>::remove(who, id);
                } else {
                    Positions::<T>::insert(who, id, rest);
                }
                paid.tao = paid.tao.saturating_add(out.tao);
                paid.tusd = paid.tusd.saturating_add(out.tusd);
                Self::deposit_event(Event::LiquidityRemoved {
                    who: who.clone(),
                    id: *id,
                    tao: out.tao.into(),
                    tusd: out.tusd.into(),
                    shares: *shares,
                });
            }
            ensure!(
                paid.tao >= min_tao.to_u64() && paid.tusd >= min_tusd.to_u64(),
                Error::<T>::SlippageExceeded
            );
            Self::sub_reserves(paid);
            // The minimums hold for what arrives: the pool keeps its existential deposit,
            // and tUSD dust below the account minimum stays in the pool.
            let tao = Self::pay_tao(to, paid.tao)?;
            let tusd = Self::pay_tusd(to, paid.tusd, true)?;
            ensure!(
                tao >= min_tao.to_u64() && tusd >= min_tusd.to_u64(),
                Error::<T>::SlippageExceeded
            );
            if !Self::has_liquidity() {
                ActiveId::<T>::kill();
            }
            Ok::<(), DispatchError>(())
        })
    }

    /// See [`Pallet::swap_tusd_for_tao`]. Returns the TAO paid out.
    pub fn do_swap_tusd_for_tao(
        who: &T::AccountId,
        amount_in: TusdBalance,
        min_out: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        let (quote, active) = Self::swap(who, Side::TusdIn, amount_in.to_u64(), min_out.to_u64())?;
        Self::deposit_event(Event::TusdSwappedForTao {
            who: who.clone(),
            tusd_in: amount_in,
            tao_out: quote.amount_out.into(),
            fee: quote.fee.into(),
            active_id: active,
        });
        Ok(quote.amount_out.into())
    }

    /// See [`Pallet::swap_tao_for_tusd`]. Returns the tUSD paid out.
    pub fn do_swap_tao_for_tusd(
        who: &T::AccountId,
        amount_in: TaoBalance,
        min_out: TusdBalance,
    ) -> Result<TusdBalance, DispatchError> {
        let (quote, active) = Self::swap(who, Side::TaoIn, amount_in.to_u64(), min_out.to_u64())?;
        Self::deposit_event(Event::TaoSwappedForTusd {
            who: who.clone(),
            tao_in: amount_in,
            tusd_out: quote.amount_out.into(),
            fee: quote.fee.into(),
            active_id: active,
        });
        Ok(quote.amount_out.into())
    }

    fn swap(
        who: &T::AccountId,
        side: Side,
        amount_in: u64,
        min_out: u64,
    ) -> Result<(SwapQuote, u32), DispatchError> {
        ensure!(Enabled::<T>::get(), Error::<T>::PoolDisabled);
        Self::ensure_near_oracle()?;
        // The caps follow what a swap can reach. Liquidity in bins that no swap reaches
        // would let a provider raise the caps with a deposit it takes back right after.
        // They follow the reserve that the swap takes from, valued in what it pays: the
        // side it pays into is not consumed by it, so a deposit there, or the swap's own
        // input, raises no cap.
        let reserves = Self::reserves_for_caps();
        let caps = Caps::<T>::get();
        ensure!(
            amount_in <= caps.per_swap.mul_floor(Self::value_in(side, reserves)),
            Error::<T>::SwapTooLarge
        );
        let (quote, changed, active, volatility) = Self::simulate(side, amount_in)?;
        ensure!(quote.amount_out >= min_out, Error::<T>::SlippageExceeded);
        // The price that the swap leaves must be near the oracle too: one swap may not
        // take the price far from it, whatever the price was before.
        Self::ensure_price_near_oracle(math::to_public(Self::price_of(active)?))?;

        let delivered = with_storage_layer(|| {
            Self::consume_flow(side, reserves, caps, amount_in)?;
            Self::accrue_price();
            let pool = Self::account_id();
            let mut delivered = quote.amount_out;
            match side {
                Side::TusdIn => {
                    pallet_tusd::Pallet::<T>::do_transfer(who, &pool, amount_in.into())?;
                    // What arrives must meet the minimum: the pool keeps its existential
                    // deposit.
                    let paid = Self::pay_tao(who, quote.amount_out)?;
                    ensure!(paid >= min_out, Error::<T>::SlippageExceeded);
                    delivered = paid;
                    Self::add_reserves(Reserves {
                        tao: 0,
                        tusd: amount_in,
                    })?;
                    Self::sub_reserves(Reserves {
                        tao: quote.amount_out,
                        tusd: 0,
                    });
                }
                Side::TaoIn => {
                    <T as Config>::Currency::transfer(
                        who,
                        &pool,
                        amount_in.into(),
                        Preservation::Expendable,
                    )?;
                    Self::pay_tusd(who, quote.amount_out, false)?;
                    Self::add_reserves(Reserves {
                        tao: amount_in,
                        tusd: 0,
                    })?;
                    Self::sub_reserves(Reserves {
                        tao: 0,
                        tusd: quote.amount_out,
                    });
                }
            }
            for (id, bin) in changed {
                Bins::<T>::insert(id, bin);
            }
            ActiveId::<T>::put(active);
            Volatility::<T>::put(volatility);
            Ok::<u64, DispatchError>(delivered)
        })?;
        // The caller credits what arrived, not the quote: the pool keeps its existential
        // deposit.
        let mut quote = quote;
        quote.amount_out = delivered;
        Ok((quote, active))
    }

    /// Keeps the reserves that a swap reaches as they stood before the first deposit of
    /// this block ([`CapReserves`]). Called before every deposit into a bin.
    fn note_cap_reserves() {
        let now = Self::now();
        if CapReserves::<T>::get().0 != now {
            let reserves = Self::reachable_reserves();
            CapReserves::<T>::put((now, reserves.tao, reserves.tusd));
        }
    }

    /// The reserves that the swap caps follow: those that a swap reaches now, and no more
    /// than it reached before this block's first deposit. A deposit in the block does not
    /// raise the caps; a withdrawal or a swap lowers them at once.
    fn reserves_for_caps() -> Reserves {
        let now = Self::reachable_reserves();
        let (block, tao, tusd) = CapReserves::<T>::get();
        if block != Self::now() {
            return now;
        }
        Reserves {
            tao: tao.min(now.tao),
            tusd: tusd.min(now.tusd),
        }
    }

    /// What the reserve that a swap on `side` pays out of is worth in what it pays in.
    fn value_in(side: Side, reserves: Reserves) -> u64 {
        let price = Self::price_of(ActiveId::<T>::get()).unwrap_or(math::P);
        let value = match side {
            Side::TusdIn => math::mul_div(
                u128::from(reserves.tao),
                price,
                math::P,
                sp_arithmetic::Rounding::Down,
            ),
            Side::TaoIn => math::mul_div(
                u128::from(reserves.tusd),
                math::P,
                price,
                sp_arithmetic::Rounding::Down,
            ),
        };
        value
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(u64::MAX)
    }

    /// With the guard set, the pool's price must be near the oracle's.
    fn ensure_near_oracle() -> DispatchResult {
        let Some(_) = OracleGuard::<T>::get() else {
            return Ok(());
        };
        let price = Self::spot_price().ok_or(Error::<T>::NoLiquidity)?;
        Self::ensure_price_near_oracle(price)
    }

    /// Whether `price`, scaled by [`PRICE_SCALE`], is within the guard of the oracle.
    fn ensure_price_near_oracle(price: u64) -> DispatchResult {
        let Some(guard) = OracleGuard::<T>::get() else {
            return Ok(());
        };
        let oracle = T::PriceOracle::tao_usd_price().ok_or(Error::<T>::OracleUnavailable)?;
        ensure!(
            price.abs_diff(oracle) <= guard.mul_floor(oracle),
            Error::<T>::PriceOffOracle
        );
        Ok(())
    }

    /// Counts `amount_in` against the window of `side`, whose limit follows the value of
    /// the reserve that the swap takes from.
    fn consume_flow(
        side: Side,
        reserves: Reserves,
        caps: SwapCaps,
        amount_in: u64,
    ) -> DispatchResult {
        let now = Self::now();
        let base = Self::value_in(side, reserves);
        let limit = caps.per_window.mul_floor(base);
        RecentFlow::<T>::try_mutate(|flow| {
            let window = match side {
                Side::TusdIn => &mut flow.tusd_in,
                Side::TaoIn => &mut flow.tao_in,
            };
            ensure!(
                consume_window(window, now, limit, caps.window, amount_in),
                Error::<T>::SwapRateLimited
            );
            Ok(())
        })
    }

    fn add_reserves(added: Reserves) -> DispatchResult {
        let reserves = Self::reserves();
        ReserveTao::<T>::put(TaoBalance::from(
            reserves
                .tao
                .checked_add(added.tao)
                .ok_or(Error::<T>::Overflow)?,
        ));
        ReserveTusd::<T>::put(TusdBalance::from(
            reserves
                .tusd
                .checked_add(added.tusd)
                .ok_or(Error::<T>::Overflow)?,
        ));
        Ok(())
    }

    fn sub_reserves(taken: Reserves) {
        let reserves = Self::reserves();
        ReserveTao::<T>::put(TaoBalance::from(reserves.tao.saturating_sub(taken.tao)));
        ReserveTusd::<T>::put(TusdBalance::from(reserves.tusd.saturating_sub(taken.tusd)));
    }

    /// Brings the accumulator up to this block at the price that stood until now. Called
    /// before every change of the bins.
    fn accrue_price() {
        if Self::has_liquidity() {
            let accumulator = Self::accrued(Accumulator::<T>::get(), Self::now());
            Accumulator::<T>::put(accumulator);
        }
    }

    /// `accumulator` brought up to `now` at the current price.
    fn accrued(mut accumulator: PriceAccumulator, now: u32) -> PriceAccumulator {
        let blocks = now.saturating_sub(accumulator.updated_at);
        if blocks == 0 {
            return accumulator;
        }
        let price = Self::spot_price().unwrap_or(0);
        accumulator.cumulative = accumulator
            .cumulative
            .saturating_add(u128::from(price).saturating_mul(u128::from(blocks)));
        accumulator.updated_at = now;
        if now.saturating_sub(accumulator.checkpoint.0) >= T::TwapPeriod::get().max(1) {
            accumulator.reference = accumulator.checkpoint;
            accumulator.checkpoint = (now, accumulator.cumulative);
        }
        accumulator
    }

    fn now() -> u32 {
        frame_system::Pallet::<T>::block_number()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// Benchmark setup: an enabled pool at a price of 400 tUSD whose `provider`, funded
    /// here, put
    /// 1,000 TAO into each of `bins` bins above the price and 400,000 tUSD into each of as
    /// many below it, with a price history old enough that every call takes its costliest
    /// path.
    #[cfg(feature = "runtime-benchmarks")]
    pub fn benchmark_seed(provider: &T::AccountId, bins: u32) -> DispatchResult {
        const UNIT: u64 = 1_000_000_000;
        let active = math::id_of(math::P.saturating_mul(400), T::BinStep::get())
            .ok_or(Error::<T>::BinOutOfRange)?;
        Enabled::<T>::put(true);
        // Twice the tUSD that the TAO above the price is worth: the caps follow the value of
        // the reserve that a swap takes from, and a swap of TAO stays within them.
        let mut deposits = alloc::vec::Vec::new();
        for i in 1..=bins {
            deposits.push(BinDeposit {
                id: active.saturating_add(i),
                tao: TaoBalance::from(1_000 * UNIT),
                tusd: TusdBalance::from(0),
            });
            deposits.push(BinDeposit {
                id: active.saturating_sub(i),
                tao: TaoBalance::from(0),
                tusd: TusdBalance::from(800_000 * UNIT),
            });
        }
        <T as Config>::Currency::set_balance(
            provider,
            TaoBalance::from(
                u64::from(bins)
                    .saturating_add(1)
                    .saturating_mul(1_000 * UNIT),
            ),
        );
        pallet_tusd::Pallet::<T>::benchmark_fund(
            provider,
            TusdBalance::from(u64::from(bins).saturating_mul(800_000 * UNIT)),
        )?;
        ActiveId::<T>::put(active);
        Accumulator::<T>::put(PriceAccumulator::default());
        let mut cost = Reserves::default();
        for deposit in &deposits {
            cost = Self::sum(cost, Self::deposit_into(provider, deposit, active)?)?;
        }
        Self::take(provider, cost)?;
        frame_system::Pallet::<T>::set_block_number(T::TwapPeriod::get().saturating_mul(3).into());
        Ok(())
    }

    /// Checks that the pool account covers the reserves, that the reserves are the sum of
    /// the bins, and that every bin with shares is listed and sits on its side of the price.
    pub fn do_try_state() -> Result<(), sp_runtime::TryRuntimeError> {
        let pool = Self::account_id();
        let reserves = Self::reserves();
        ensure!(
            <T as Config>::Currency::balance(&pool).to_u64() >= reserves.tao,
            "pool account holds less TAO than the reserve"
        );
        ensure!(
            pallet_tusd::Pallet::<T>::balance(&pool).to_u64() >= reserves.tusd,
            "pool account holds less tUSD than the reserve"
        );
        let ids = BinIds::<T>::get();
        let active = ActiveId::<T>::get();
        let mut sum = Reserves::default();
        for id in ids.iter() {
            let bin = Bins::<T>::get(id).ok_or("a listed bin is missing")?;
            ensure!(bin.shares != 0, "a listed bin has no shares");
            ensure!(
                *id <= active || bin.tusd == 0,
                "a bin above the price holds tUSD"
            );
            ensure!(
                *id >= active || bin.tao == 0,
                "a bin below the price holds TAO"
            );
            sum.tao = sum.tao.saturating_add(bin.tao);
            sum.tusd = sum.tusd.saturating_add(bin.tusd);
        }
        ensure!(sum == reserves, "the reserves are not the sum of the bins");
        ensure!(
            ids.windows(2).all(|pair| matches!(pair, [a, b] if a < b)),
            "the bin ids are not in order"
        );
        ensure!(
            Bins::<T>::iter_keys().count() == ids.len(),
            "a bin with shares is not listed"
        );
        Ok(())
    }
}
