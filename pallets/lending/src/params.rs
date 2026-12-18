//! Root selects the full unsigned range of each parameter. Position checks
//! enforce reserve and payment constraints when the parameters are used.
//! Each setter replaces its entire group immediately.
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

/// Solvency floor for `ShortParams::cover_bps` (100% = 10,000 bps, restored from release-508):
/// guarantees custody holds at least `max(P, q * spot)` at open.
pub const MIN_SHORT_COVER_BPS: u32 = 10_000;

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
    /// Cap of the yearly rate of longs and buying longs in bps.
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
    /// Base APR in bps.
    pub apr_bps: u32,
    /// Deprecated margin over the subnet's staker yield. Retained for storage/API
    /// compatibility, but ignored by both sides' rate formulas.
    pub yield_margin_bps: u32,
    /// Cap of the yearly rate in bps.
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
    /// The short base rate from the short APR and cap and the subnet staker yield:
    /// `min(cap, max(apr, yield))`.
    #[must_use]
    pub fn base_rate_bps(&self, yield_bps: u32) -> u32 {
        crate::math::base_rate_bps(self.apr_bps, self.rate_cap_bps, yield_bps)
    }
}

impl<T: Config> Pallet<T> {
    /// `set_short_params`: enforces the `cover_bps >= MIN_SHORT_COVER_BPS` floor and replaces the live group at once.
    pub(crate) fn do_set_short_params(new: ShortParams) -> DispatchResult {
        ensure!(
            new.cover_bps >= MIN_SHORT_COVER_BPS,
            Error::<T>::InvalidParams
        );
        let old = ShortParamsStore::<T>::get();
        ShortParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::ShortParamsSet { old, new });
        Ok(())
    }

    /// `set_long_params`: replaces the live group at once.
    pub(crate) fn do_set_long_params(new: LongParams) -> DispatchResult {
        let old = LongParamsStore::<T>::get();
        LongParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LongParamsSet { old, new });
        Ok(())
    }

    /// `set_lending_params`: replaces the live group at once.
    pub(crate) fn do_set_lending_params(new: LendingParams) -> DispatchResult {
        let old = LendingParamsStore::<T>::get();
        LendingParamsStore::<T>::put(new.clone());
        Self::deposit_event(Event::LendingParamsSet { old, new });
        Ok(())
    }

    /// `set_short_yield_per_root_proportion`: replaces the short multiplier.
    pub(crate) fn do_set_short_yield_per_root_proportion(new: u32) -> DispatchResult {
        let old = ShortYieldPerRootProportion::<T>::get();
        ShortYieldPerRootProportion::<T>::put(new);
        Self::deposit_event(Event::ShortYieldPerRootProportionSet { old, new });
        Ok(())
    }

    /// `set_long_yield_per_root_proportion`: replaces the long multiplier.
    pub(crate) fn do_set_long_yield_per_root_proportion(new: u32) -> DispatchResult {
        let old = LongYieldPerRootProportion::<T>::get();
        LongYieldPerRootProportion::<T>::put(new);
        Self::deposit_event(Event::LongYieldPerRootProportionSet { old, new });
        Ok(())
    }
}
