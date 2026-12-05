//! Root-settable parameters: launch values and bounds.
//!
//! Each setter replaces a whole group, so validation is all-or-nothing: `validate` passes only
//! if every bound holds. Every setter applies at once: no change waits. The interest and
//! size parameters and the work budgets are one store for both sides.
//!
//! The live groups are written once, when the pallet is initialised
//! (`migrations::initialize`), and after that only by their setters: a change of a launch
//! value in this file never moves a live chain.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{dispatch::DispatchResult, ensure, traits::Get};
use scale_info::TypeInfo;
use subtensor_macros::freeze_struct;

use crate::{
    Config, Error, Event, LendingParamsStore, LongParamsStore, Pallet, ShortParamsStore,
    WorkBudgetsStore,
    math::{RAO, base_rate_bps},
};

/// Why a parameter group was refused (surfaced as `InvalidParams`): the field out of bounds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OutOfRange(pub &'static str);

fn ensure_range<V: PartialOrd>(
    field: &'static str,
    value: V,
    min: V,
    max: V,
) -> Result<(), OutOfRange> {
    if value < min || value > max {
        return Err(OutOfRange(field));
    }
    Ok(())
}

/// Short parameters (`set_short_params`).
#[freeze_struct("32519b45a21f3e0b")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct ShortParams {
    /// Cover multiple `M` in bps: a short opens only with `C + P >= M * max(P, q * spot)`,
    /// with the spot price of the start of the block.
    pub cover_bps: u32,
    /// The open-interest cap in bps: the proceeds of a subnet's open shorts may be at most
    /// this share of its pool TAO at the start of the block of an open, less the proceeds
    /// of that open.
    pub max_short_share_bps: u32,
    /// Blocks after which a short expires: the chain closes it in full, or it becomes
    /// overdue.
    pub max_short_duration_blocks: u32,
}

impl Default for ShortParams {
    fn default() -> Self {
        Self {
            cover_bps: 40_000,
            max_short_share_bps: 100,
            max_short_duration_blocks: 50_400,
        }
    }
}

impl ShortParams {
    /// Checks every bound of this group.
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range("cover_bps", self.cover_bps, 10_000, 100_000)?;
        ensure_range("max_short_share_bps", self.max_short_share_bps, 1, 10_000)?;
        ensure_range(
            "max_short_duration_blocks",
            self.max_short_duration_blocks,
            7_200,
            2_628_000,
        )
    }
}

/// Long parameters (`set_long_params`).
#[freeze_struct("685192208ca77a0e")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct LongParams {
    /// The dump cover in bps of the alpha count the cover check asks for: a long opens only
    /// with `A + lifted alpha >= X * (1 - (1 - l)^(1 / w_alpha)) * dump_cover_bps / 10,000
    /// + h` (`Pallet::dump_cover`), with `X` the subnet's alpha supply at the open. 10,000
    /// is the amount that keeps the pool whole after a dump of all that alpha. Zero turns
    /// the cover check off.
    pub dump_cover_bps: u32,
    /// The lift cap in bps: the lifted TAO of a subnet's open longs and buying longs may
    /// be at most this share of its pool TAO after the lift of an open, on the pool of the
    /// start of the block and on the live pool.
    pub max_long_share_bps: u32,
    /// Blocks after which a long expires and the chain defaults it.
    pub max_long_duration_blocks: u32,
}

impl Default for LongParams {
    fn default() -> Self {
        Self {
            dump_cover_bps: 10_000,
            max_long_share_bps: 100,
            max_long_duration_blocks: 50_400,
        }
    }
}

impl LongParams {
    /// Checks every bound of this group.
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range("dump_cover_bps", self.dump_cover_bps, 0, 100_000)?;
        ensure_range("max_long_share_bps", self.max_long_share_bps, 1, 10_000)?;
        ensure_range(
            "max_long_duration_blocks",
            self.max_long_duration_blocks,
            7_200,
            2_628_000,
        )
    }
}

/// Interest and size parameters (`set_lending_params`). Shorts and longs share them.
#[freeze_struct("a906b574ef5b89c5")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct LendingParams {
    /// Minimum size of a position at its open, in rao TAO: `q * spot` at the start of the
    /// block for a short, the lifted TAO `L` for a long.
    pub min_notional: u64,
    /// Base APR in bps. Positive: interest is what ends a stretched position.
    pub apr_bps: u32,
    /// Margin `m` in bps the base rate keeps over the subnet's staker yield `y`, so borrowing
    /// alpha always costs more than holding it earns.
    pub yield_margin_bps: u32,
    /// Cap of the yearly rate in bps. At least `apr_bps`.
    pub rate_cap_bps: u32,
    /// Blocks between a position's interest charges.
    pub charge_interval_blocks: u32,
}

impl Default for LendingParams {
    fn default() -> Self {
        Self {
            min_notional: 10 * RAO,
            apr_bps: 2_000,
            yield_margin_bps: 500,
            rate_cap_bps: 20_000,
            charge_interval_blocks: 1_800,
        }
    }
}

impl LendingParams {
    /// Checks every bound of this group. The cap's lower bound is the base APR of the same
    /// group, so `apr <= base <= rate <= cap` holds for every position.
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range("min_notional", self.min_notional, RAO / 10, 10_000 * RAO)?;
        ensure_range("apr_bps", self.apr_bps, 1, 10_000)?;
        ensure_range("yield_margin_bps", self.yield_margin_bps, 0, 10_000)?;
        ensure_range("rate_cap_bps", self.rate_cap_bps, self.apr_bps, 10_000_000)?;
        ensure_range(
            "charge_interval_blocks",
            self.charge_interval_blocks,
            1,
            7_200,
        )
    }

    /// The base rate of a subnet whose stakers earn `yield_bps` a year:
    /// `min(max(apr, y + m), cap)`.
    #[must_use]
    pub fn base_rate_bps(&self, yield_bps: u32) -> u32 {
        base_rate_bps(
            self.apr_bps,
            self.yield_margin_bps,
            self.rate_cap_bps,
            yield_bps,
        )
    }
}

/// Per-block work budgets (`set_work_budgets`). Each is at least one and at most its hard
/// maximum, a runtime constant set from the benchmarks.
#[freeze_struct("909ec37c5b70be3e")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct WorkBudgets {
    /// Scheduled interest charges `on_initialize` runs per block, of shorts and longs
    /// together.
    pub max_charges_per_block: u32,
    /// Expiries `on_initialize` runs per block, of shorts and longs together.
    pub max_expiries_per_block: u32,
}

impl Default for WorkBudgets {
    /// The launch budgets, from the benchmarks, each at its worst. 32 charges take about
    /// 93 ms: each one on a subnet of its own, a short that defaults, an overdue short
    /// that is charged and then closed, or a long with its search at its limit. 16 expiries
    /// take about 84 ms: each one a long on a subnet of its own (16 shorts take about
    /// 45 ms). The settlement of a dissolved subnet has no
    /// budget: it runs whole in one block.
    fn default() -> Self {
        Self {
            max_charges_per_block: 32,
            max_expiries_per_block: 16,
        }
    }
}

impl WorkBudgets {
    /// Checks the lower bound of every budget. The upper bound is not a refusal: a budget
    /// above its hard maximum is clamped to it ([`Self::clamped`]).
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range(
            "max_charges_per_block",
            self.max_charges_per_block,
            1,
            u32::MAX,
        )?;
        ensure_range(
            "max_expiries_per_block",
            self.max_expiries_per_block,
            1,
            u32::MAX,
        )
    }

    /// These budgets with each one clamped to its hard maximum.
    #[must_use]
    pub fn clamped<T: Config>(&self) -> Self {
        Self {
            max_charges_per_block: self
                .max_charges_per_block
                .min(T::MaxChargesPerBlockLimit::get()),
            max_expiries_per_block: self
                .max_expiries_per_block
                .min(T::MaxExpiriesPerBlockLimit::get()),
        }
    }
}

impl<T: Config> Pallet<T> {
    /// The work budgets in force: the stored ones, clamped to the hard maxima of this runtime.
    #[must_use]
    pub fn work_budgets() -> WorkBudgets {
        WorkBudgetsStore::<T>::get().clamped::<T>()
    }

    /// `set_short_params`: validates and replaces the live group at once.
    pub(crate) fn do_set_short_params(new: ShortParams) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        let old = ShortParamsStore::<T>::get();
        ShortParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::ShortParamsSet { old, new });
        Ok(())
    }

    /// `set_long_params`: validates and replaces the live group at once.
    pub(crate) fn do_set_long_params(new: LongParams) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        let old = LongParamsStore::<T>::get();
        LongParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LongParamsSet { old, new });
        Ok(())
    }

    /// `set_work_budgets`: validates, clamps each budget to its hard maximum and stores them.
    pub(crate) fn do_set_work_budgets(new: WorkBudgets) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        WorkBudgetsStore::<T>::put(new.clamped::<T>());
        Ok(())
    }

    /// `set_lending_params`: validates and replaces the live group at once.
    pub(crate) fn do_set_lending_params(new: LendingParams) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        let old = LendingParamsStore::<T>::get();
        LendingParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LendingParamsSet { old, new });
        Ok(())
    }
}
