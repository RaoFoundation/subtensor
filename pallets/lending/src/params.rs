//! Root-settable parameters: launch values and bounds.
//!
//! Each setter replaces a whole group, so validation is all-or-nothing: `validate` passes only
//! if every bound holds. Every setter applies at once: no change waits. Shorts and longs
//! have independent APRs and rate caps; the charge interval and minimum size stay shared.
//! Both sides use `min(cap, max(apr, subnet staker yield))`. The stored yield margin is
//! retained for layout compatibility but no longer affects either rate.
//!
//! The live groups are written once, when the pallet is initialised
//! (`migrations::initialize`), and after that only by their setters: a change of a launch
//! value in this file never moves a live chain.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{dispatch::DispatchResult, ensure};
use scale_info::TypeInfo;
use subtensor_macros::freeze_struct;

use crate::{
    Config, Error, Event, LendingParamsStore, LongParamsStore, LongYieldPerRootProportion, Pallet,
    ShortParamsStore, ShortYieldPerRootProportion, math::RAO,
};

/// FILL-IN (Jacob, 2026-12-10): highest yield-per-root-proportion multiplier root can set.
/// At `r = 1`, `y = MAX_YIELD_PER_ROOT_PROPORTION × 10,000` bps equals the max
/// `rate_cap_bps` of 10,000,000. The yield math saturates, so a larger value would not
/// wrap, but this keeps the floor from exceeding every side's rate cap.
pub const MAX_YIELD_PER_ROOT_PROPORTION: u32 = 1_000;

/// Default multiplier: today's hardcoded `YIELD_PER_ROOT_PROPORTION = 2`.
pub const DEFAULT_YIELD_PER_ROOT_PROPORTION: u32 = 2;

/// The highest `max_short_share_bps` root can set: no limit but the type.
///
/// FILL-IN 43. The cap of the shorts is `proceeds total <= share * pool TAO`. The proceeds
/// come out of the pool, so a share of `s` lets the shorts take at most `s / (1 + s)` of
/// the TAO the pool would hold with no short: half of it at 10,000 bps, and at this value
/// all of it but one part in 429,497. That is no cap. A short gets its TAO by a sale, so
/// the price falls as it takes it, the TAO stays locked in custody, and the cover asks
/// for collateral on top: the sale limits itself, and the mint stops at the alpha supply
/// cap. So no hard bound is kept for shorts.
pub const MAX_SHORT_SHARE_BPS: u32 = u32::MAX;

/// The highest `max_long_share_bps` root can set: 900% of the pool TAO that is left.
///
/// FILL-IN 44. A hard safety bound. The cap of the longs is
/// `lift total <= share * pool TAO after the lift`. A lift takes TAO and alpha out of the
/// pool and does not move the price, and the holder keeps the TAO: nothing but the dump
/// cover makes a lift dear, and root can turn the dump cover off. A share of `s` lets the
/// longs lift `s / (1 + s)` of the pool: half of it at 10,000 bps, and with no bound all
/// of it but one rao. A pool with less than the swap's minimum reserve trades for no one:
/// no stake is sold, no short is closed. With this bound the pool keeps at least one
/// tenth of the TAO, and of the alpha, it would hold with no long.
pub const MAX_LONG_SHARE_BPS: u32 = 90_000;

/// The highest maximum duration root can set, for shorts and for longs: no limit but the
/// type. At 12 seconds a block it is about 1,630 years: the chain never ends a position.
///
/// FILL-IN 45. Every sum with a duration is in `u64` and saturates (`schedule`), so no
/// block number wraps: an end window that would start after the last block number never
/// starts. The dump cover of a long holds the interest of the whole duration at the rate
/// cap (`Pallet::dump_cover`): the longer the duration, the more alpha an open needs. At
/// this value that interest is thousands of times the lifted TAO, so in practice no long
/// opens while the dump cover is on. An interest the pool could not pay is a refusal,
/// never a wrong amount.
pub const MAX_DURATION_BLOCKS: u32 = u32::MAX;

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
    /// Blocks after which a short expires: the chain closes it in full, or force-settles
    /// it as a default when the full close cannot fill.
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
        ensure_range(
            "max_short_share_bps",
            self.max_short_share_bps,
            1,
            MAX_SHORT_SHARE_BPS,
        )?;
        ensure_range(
            "max_short_duration_blocks",
            self.max_short_duration_blocks,
            7_200,
            MAX_DURATION_BLOCKS,
        )
    }
}

/// Long parameters (`set_long_params`).
#[freeze_struct("d447ebac8d4d2ada")]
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
    /// Base APR in bps for longs and buying longs, independent of shorts.
    pub apr_bps: u32,
    /// Cap of the yearly rate of longs and buying longs in bps. At least `apr_bps`.
    pub rate_cap_bps: u32,
}

/// The default long cap, 20,000 bps (200%), is the default short cap: a long pays
/// `min(cap, max(apr, staker yield))` as a short does.
impl Default for LongParams {
    fn default() -> Self {
        Self {
            dump_cover_bps: 10_000,
            max_long_share_bps: 100,
            max_long_duration_blocks: 50_400,
            apr_bps: 1_800,
            rate_cap_bps: 20_000,
        }
    }
}

impl LongParams {
    /// Checks every bound of this group.
    pub fn validate(&self) -> Result<(), OutOfRange> {
        ensure_range("dump_cover_bps", self.dump_cover_bps, 0, 100_000)?;
        ensure_range(
            "max_long_share_bps",
            self.max_long_share_bps,
            1,
            MAX_LONG_SHARE_BPS,
        )?;
        ensure_range(
            "max_long_duration_blocks",
            self.max_long_duration_blocks,
            7_200,
            MAX_DURATION_BLOCKS,
        )?;
        ensure_range("apr_bps", self.apr_bps, 1, 10_000)?;
        ensure_range("rate_cap_bps", self.rate_cap_bps, self.apr_bps, 10_000_000)
    }

    /// The long base rate from the long APR and cap and the subnet staker yield.
    #[must_use]
    pub fn base_rate_bps(&self, yield_bps: u32) -> u32 {
        crate::math::base_rate_bps(self.apr_bps, self.rate_cap_bps, yield_bps)
    }
}

/// Short interest, and the interest and size parameters both sides share
/// (`set_lending_params`).
#[freeze_struct("f64bb2b7df782c5c")]
#[derive(
    Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct LendingParams {
    /// Minimum size of a position at its open, in rao TAO: `q * spot` at the start of the
    /// block for a short, the lifted TAO `L` for a long.
    pub min_notional: u64,
    /// Base APR in bps. Positive: interest is what ends a stretched position.
    pub apr_bps: u32,
    /// Deprecated margin over the subnet's staker yield. Retained for storage/API
    /// compatibility, but ignored by both sides' rate formulas.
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
            apr_bps: 1_800,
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

    /// The short base rate from the short APR and cap and the subnet staker yield:
    /// `min(cap, max(apr, yield))`.
    #[must_use]
    pub fn base_rate_bps(&self, yield_bps: u32) -> u32 {
        crate::math::base_rate_bps(self.apr_bps, self.rate_cap_bps, yield_bps)
    }
}

impl<T: Config> Pallet<T> {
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

    /// `set_lending_params`: validates and replaces the live group at once.
    pub(crate) fn do_set_lending_params(new: LendingParams) -> DispatchResult {
        ensure!(new.validate().is_ok(), Error::<T>::InvalidParams);
        let old = LendingParamsStore::<T>::get();
        LendingParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LendingParamsSet { old, new });
        Ok(())
    }

    /// `set_short_yield_per_root_proportion`: validates and replaces the short multiplier.
    pub(crate) fn do_set_short_yield_per_root_proportion(new: u32) -> DispatchResult {
        ensure!(
            new <= MAX_YIELD_PER_ROOT_PROPORTION,
            Error::<T>::InvalidParams
        );
        let old = ShortYieldPerRootProportion::<T>::get();
        ShortYieldPerRootProportion::<T>::put(new);
        Self::deposit_event(Event::ShortYieldPerRootProportionSet { old, new });
        Ok(())
    }

    /// `set_long_yield_per_root_proportion`: validates and replaces the long multiplier.
    pub(crate) fn do_set_long_yield_per_root_proportion(new: u32) -> DispatchResult {
        ensure!(
            new <= MAX_YIELD_PER_ROOT_PROPORTION,
            Error::<T>::InvalidParams
        );
        let old = LongYieldPerRootProportion::<T>::get();
        LongYieldPerRootProportion::<T>::put(new);
        Self::deposit_event(Event::LongYieldPerRootProportionSet { old, new });
        Ok(())
    }
}
