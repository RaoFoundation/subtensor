//! Root-settable parameters: launch values, bounds and the rate-tightening delay.
//!
//! Each setter replaces a whole group, so validation is all-or-nothing: `validate` passes only
//! if every bound holds. `set_short_params`, `set_long_params` and `set_work_budgets` apply at
//! once. The interest and size parameters and the work budgets are one store for both sides.
//! `set_lending_params` applies at once unless the call tightens the group: a raise of
//! `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, or a cut of `rate_delay_blocks`, waits the
//! `rate_delay_blocks` in force at the call in `PendingLendingParams`, so a holder sees a
//! higher rate coming before it is charged.
//!
//! The live groups are written once, when the pallet is initialised
//! (`migrations::initialize`), and after that only by their setters: a change of a launch
//! value in this file never moves a live chain.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{dispatch::DispatchResult, ensure, traits::Get};
use frame_system::pallet_prelude::BlockNumberFor;
use scale_info::TypeInfo;
use sp_runtime::traits::Saturating;
use subtensor_macros::freeze_struct;

use crate::{
    Config, Error, Event, LendingParamsStore, LongParamsStore, Pallet, PendingLendingParams,
    ShortParamsStore, WorkBudgetsStore,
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
#[freeze_struct("dd18e406fdd5bb08")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct ShortParams {
    /// Cover multiple `M` in bps: a short opens only with `C + P >= M * max(P, q * spot)`,
    /// with the spot price read before its sale.
    pub cover_bps: u32,
    /// The open-interest cap in bps: the proceeds of a subnet's open shorts may be at most
    /// this share of its live pool TAO, measured right after each open.
    pub max_short_share_bps: u32,
    /// Blocks after which a short expires and the chain closes it.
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
#[freeze_struct("ea58a6e82769e568")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct LongParams {
    /// Cover multiple `M` in bps: a long opens only with `sale(A) >= M * L`, with the sale
    /// value of its collateral measured on the pool after its lift.
    pub cover_bps: u32,
    /// The lift cap in bps: the lifted TAO of a subnet's open longs may be at most this
    /// share of its live pool TAO, measured right after each open.
    pub max_long_share_bps: u32,
    /// Blocks after which a long expires and the chain defaults it.
    pub max_long_duration_blocks: u32,
}

impl Default for LongParams {
    fn default() -> Self {
        Self {
            cover_bps: 40_000,
            max_long_share_bps: 100,
            max_long_duration_blocks: 50_400,
        }
    }
}

impl LongParams {
    /// Checks every bound of this group.
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range("cover_bps", self.cover_bps, 10_000, 100_000)?;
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
#[freeze_struct("55a30f5e415928a5")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct LendingParams {
    /// Minimum size of a position at its open, in rao TAO: `q * spot` before its sale for a
    /// short, the lifted TAO `L` for a long.
    pub min_notional: u64,
    /// Base APR in bps. Positive: interest is what ends a stretched position.
    pub apr_bps: u32,
    /// Margin `m` in bps the base rate keeps over the subnet's staker yield `y`, so borrowing
    /// alpha always costs more than holding it earns.
    pub yield_margin_bps: u32,
    /// Cap of the yearly rate in bps. At least `apr_bps`.
    pub rate_cap_bps: u32,
    /// Blocks a call that tightens this group waits before it is live. The value in force at
    /// the call sets that call's wait.
    pub rate_delay_blocks: u32,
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
            rate_delay_blocks: 21_600,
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
        ensure_range("rate_cap_bps", self.rate_cap_bps, self.apr_bps, 1_000_000)?;
        ensure_range("rate_delay_blocks", self.rate_delay_blocks, 0, 216_000)?;
        ensure_range(
            "charge_interval_blocks",
            self.charge_interval_blocks,
            1,
            7_200,
        )
    }

    /// Whether moving from `live` to these parameters tightens the group: a raise of
    /// `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, or a cut of `rate_delay_blocks`.
    #[must_use]
    pub fn tightens(&self, live: &Self) -> bool {
        self.apr_bps > live.apr_bps
            || self.yield_margin_bps > live.yield_margin_bps
            || self.rate_cap_bps > live.rate_cap_bps
            || self.rate_delay_blocks < live.rate_delay_blocks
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
#[freeze_struct("260a341bc79f8075")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct WorkBudgets {
    /// Scheduled interest charges `on_initialize` runs per block, of shorts and longs
    /// together.
    pub max_charges_per_block: u32,
    /// Expiries `on_initialize` runs per block, of shorts and longs together.
    pub max_expiries_per_block: u32,
    /// Positions one step of a dissolution settlement settles.
    pub settlement_batch_size: u32,
}

impl Default for WorkBudgets {
    /// The launch budgets, from the benchmarks, each at its worst. 32 charges take about
    /// 98 ms: each one on a subnet of its own, a short that defaults or a long with its
    /// search at its limit. 16 expiries take about 89 ms: each one a long on a subnet of its
    /// own (16 shorts take about 49 ms). A settlement step of 64 positions takes about 59 ms
    /// of idle weight.
    fn default() -> Self {
        Self {
            max_charges_per_block: 32,
            max_expiries_per_block: 16,
            settlement_batch_size: 64,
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
        )?;
        ensure_range(
            "settlement_batch_size",
            self.settlement_batch_size,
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
            settlement_batch_size: self
                .settlement_batch_size
                .min(T::MaxSettlementBatchLimit::get()),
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

    /// `set_lending_params`: validates the group. A call that tightens the live group with a
    /// delay in force is stored in `PendingLendingParams` and becomes live at its block; any
    /// other call replaces the live group at once. Either way the call replaces a group that
    /// was still pending: the newest call is the whole group root wants.
    pub(crate) fn do_set_lending_params(new: LendingParams) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        let old = LendingParamsStore::<T>::get();
        if new.tightens(&old) && old.rate_delay_blocks > 0 {
            let now = frame_system::Pallet::<T>::block_number();
            let apply_at = now.saturating_add(old.rate_delay_blocks.into());
            PendingLendingParams::<T>::put((new.clone(), apply_at));
            Self::deposit_event(Event::LendingParamsScheduled { old, new, apply_at });
        } else {
            PendingLendingParams::<T>::kill();
            LendingParamsStore::<T>::put(new.clone());
            Self::deposit_event(Event::LendingParamsSet { old, new });
        }
        Ok(())
    }

    /// Makes the pending lending parameters live once their block has come. Returns whether a
    /// group was applied.
    pub(crate) fn apply_pending_lending_params(now: BlockNumberFor<T>) -> bool {
        let Some((new, apply_at)) = PendingLendingParams::<T>::get() else {
            return false;
        };
        if now < apply_at {
            return false;
        }
        PendingLendingParams::<T>::kill();
        let old = LendingParamsStore::<T>::get();
        LendingParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LendingParamsSet { old, new });
        true
    }
}
