//! Longs (`docs/lending/SPEC-longs.md`): the holder's operations (`open_long`,
//! `close_long`) and the pieces the other paths share with them: the sale value of the
//! collateral, the interest of a long, its default and the removal of a position.
//!
//! The open of a long takes alpha out of the holder's stake as collateral `A` and lifts `L`
//! TAO and `floor(L * R / T)` alpha out of the pool, the pool's own ratio, so the price does
//! not move. The holder gets `L`. A close puts back exactly what was lifted. The collateral
//! is fixed at the open: there is no top-up and no withdrawal.
//!
//! The cover of an open counts alpha ([`Pallet::dump_cover`]): the collateral and the lifted
//! alpha together must be at least the alpha that makes the pool whole if the lifted TAO
//! never comes back and all the alpha there can be is sold into the pool, plus the alpha
//! that pays the most interest the long can owe on that pool. A long that passes it cannot
//! leave the pool worse off by a dump and a default, whatever the price does. The check
//! reads no price and no sale value, so a pump before the open and a split of the long
//! gain nothing.
//!
//! The collateral is valued by what the pool would pay for it only after the open:
//! `sale(A)`, the swap's own simulation of a sale, after price impact and fees
//! ([`Pallet::sale_value`]), on the live pool with the lift still out. The interest rate
//! and a default read it.
//!
//! Interest. A long owes interest on `L`, in TAO, and pays it from its collateral. The base
//! rate and the cap of every block count in full, from the subnet's rate sums (`interest`,
//! `math::RateSums`). The utilisation `u = L / sale(A)` is read at each accrual (a scheduled
//! charge, a close, an expiry, a settlement) and applies to the blocks since the one
//! before: `sale(A)` is a swap simulation of one long's collateral, which the chain does not
//! run for every long in every block. A long whose collateral sells for more than its
//! lifted TAO, the usual case, pays the base rate of each block, to the rao.
//!
//! An accrual pays its interest at once ([`Pallet::settle_long_interest`]): the chain sells
//! the least collateral whose sale pays the interest, through the normal swap, and burns
//! the TAO the sale paid. The alpha goes into the pool as any sale's does. If the whole
//! collateral does not sell for the interest, all of it is sold and the rest of the
//! interest is unpaid.
//!
//! A sale the pool does not take. The swap can refuse a sale its own simulation priced
//! (the transfer of its fee to the block author can fail, for one). Nothing is sold then
//! and nothing is burned. The collateral could have paid, so this is not a default: a
//! scheduled charge leaves the interest accrued for the next charge, a close is refused,
//! and an expiry counts the interest as unpaid in what the long owes.
//!
//! The default. A long defaults at a scheduled charge its collateral cannot pay, and at its
//! expiry. The pool keeps the least collateral whose sale would pay what the long owes (`L`
//! plus unpaid interest), or all of it if no part would; the lifted alpha and the kept
//! collateral go into the pool, and the rest of the collateral goes back to the holder's
//! stake. The lifted TAO stays with the holder. Nothing here can fail.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::{
        Get,
        tokens::{Fortitude, Preservation, fungible::Inspect},
    },
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{SubnetAlphaIn, SubnetAlphaOutEmission, SubnetMechanism, SubnetTAO};
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    Config, Error, Event, HolderPositions, IsLongingEnabled, LendingParamsStore,
    LongCollateralTotal, LongLiftTotal, LongParamsStore, LongPositions, Pallet, ShortParamsStore,
    math::{
        RateSums, bisect_smallest, dump_cover_alpha, interest_at_cap, lifted_alpha, mul_div_ceil,
        smallest_input, value_floor, with_short_mints, within_share,
    },
    params::{LendingParams, LongParams},
    positions::FEE_DEN,
    types::{LongAccrual, LongPosition, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// A long as stored.
pub type LongOf<T> = LongPosition<<T as frame_system::Config>::AccountId, BlockNumberFor<T>>;

/// The most swap simulations the search for the collateral that raises an amount of TAO
/// runs around the pool invariant's own answer. An exact answer costs two.
pub const MAX_ESTIMATE_PROBES: u32 = 6;

/// The most swap simulations the same search runs when the invariant's answer did not lead
/// to the amount: a bisection of the whole collateral, to one part in `2^10`.
pub const MAX_BISECT_PROBES: u32 = 10;

/// The basis-point denominator as `u64`.
const BPS_U64: u64 = 10_000;

/// The scale the short share goes through the pool's power function at: the function takes
/// reserves, and a reserve of ten thousand rao would lose precision.
const POWER_SCALE: u64 = 1_000_000_000_000;

/// The most swap simulations one search runs: both of its limits.
pub const MAX_PROBES_PER_SEARCH: u32 = MAX_ESTIMATE_PROBES + MAX_BISECT_PROBES;

/// The most swap simulations the two searches of an expiry of a long can run: the collateral
/// its interest sells and the collateral its default keeps. A scheduled charge and a close
/// run the first search only: a charge that defaults has no collateral left to size, or
/// keeps all of it.
pub const MAX_EXPIRY_PROBES: u32 = 2 * MAX_PROBES_PER_SEARCH;

/// What an open of a long would do: the amounts its checks read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lift {
    /// The alpha lifted with `L`: `floor(L * R / T)`.
    pub lifted_alpha: u64,
    /// The alpha the collateral and the lifted alpha together must reach
    /// ([`Pallet::dump_cover`]). Zero when the cover check is off. `None` if no amount of
    /// alpha covers this lift.
    pub required_alpha: Option<u64>,
}

impl Lift {
    /// Whether `collateral` covers this lift.
    #[must_use]
    pub fn is_covered_by(&self, collateral: u64) -> bool {
        self.required_alpha
            .is_some_and(|required| collateral.saturating_add(self.lifted_alpha) >= required)
    }
}

/// The pool an open of a long is checked on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LiftedPool {
    /// `T`: the pool TAO before the lift.
    pub tao: u64,
    /// `R`: the pool alpha before the lift.
    pub alpha: u64,
    /// `L`: the TAO the open lifts.
    pub lifted_tao: u64,
    /// The alpha the open lifts with it.
    pub lifted_alpha: u64,
}

/// What settling the accrued interest of a long did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LongInterest {
    /// The interest that was due, in rao TAO.
    pub due: u64,
    /// The collateral that was sold for it, in rao alpha.
    pub alpha_sold: u64,
    /// The TAO the sale paid: burned.
    pub burned: u64,
    /// The interest that was not paid, in rao TAO.
    pub unpaid: u64,
    /// The collateral sells for the interest by the swap's simulation, and the pool did not
    /// take the sale: nothing was sold, and all of the interest is unpaid.
    pub sale_refused: bool,
}

/// What a close of a long did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LongClosed {
    /// `L`: the TAO taken from the holder and put back into the pool.
    pub lifted_tao: u64,
    /// The alpha put back into the pool.
    pub lifted_alpha: u64,
    /// The interest the close settled.
    pub interest: LongInterest,
    /// The collateral returned to the holder's stake: what the interest left of it.
    pub collateral_returned: u64,
}

/// Why a long is being defaulted: the event it deposits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefaultCause {
    /// A scheduled charge the collateral could not pay.
    Charge,
    /// The maximum duration.
    Expiry,
}

impl<T: Config> Pallet<T> {
    /// `sale(A)`: the TAO a sale of `alpha` into the pool of `netuid` would pay now, by the
    /// swap's own simulation, after price impact and fees, rounded down. Zero if the pool
    /// would refuse the sale.
    #[must_use]
    pub fn sale_value(netuid: NetUid, alpha: u64) -> u64 {
        pallet_subtensor::Pallet::<T>::lending_sim_sell(netuid, AlphaBalance::from(alpha)).to_u64()
    }

    /// Checks 1 to 3 of an open of a long: longing is on, the subnet is not being dissolved
    /// and it is in the emission set.
    pub(crate) fn ensure_long_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(IsLongingEnabled::<T>::get(), Error::<T>::LongingDisabled);
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(
            pallet_subtensor::Pallet::<T>::lending_in_emission_set(netuid),
            Error::<T>::SubnetNotInEmission
        );
        Ok(())
    }

    /// `X`: the alpha that can reach the pool of `netuid` while a long opened now is open.
    ///
    /// `X = (issuance + max_long_duration_blocks * SubnetAlphaOutEmission) * (1 + s_max)`.
    ///
    /// - The issuance is the chain's own count: `SubnetAlphaIn + SubnetAlphaOut`, and the
    ///   alpha the swap keeps in its reservoir. `SubnetProtocolAlpha` is not added: the
    ///   protocol buys its alpha out of the pool, which already puts it in
    ///   `SubnetAlphaOut`.
    /// - The emission is what the coinbase emitted outside the pool in the last block,
    ///   for every block of the longest life of a long.
    /// - `1 + s_max` is the most the shorts can add. The proceeds of the open shorts are
    ///   at most the share `s` of the pool TAO their sales leave (`max_short_share_bps`).
    ///   A sale that takes the share `s / (1 + s)` of the pool's TAO adds
    ///   `(1 + s)^(w_tao / w_alpha) - 1` of the pool's alpha, and the pool holds at most
    ///   all the alpha there is. On an even pool `s_max = s`.
    ///
    /// `None` if it does not fit.
    #[must_use]
    pub fn dumpable_alpha(netuid: NetUid, long: &LongParams) -> Option<u128> {
        let issuance =
            u128::from(pallet_subtensor::Pallet::<T>::get_alpha_issuance(netuid).to_u64());
        let emitted = u128::from(SubnetAlphaOutEmission::<T>::get(netuid).to_u64())
            .checked_mul(u128::from(long.max_long_duration_blocks))?;
        // `(1 / (1 + s))^(w_tao / w_alpha)`, as the pool's own power function gives it.
        let short_share = u64::from(ShortParamsStore::<T>::get().max_short_share_bps);
        let shrink = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid).exp_quote_base(
            BPS_U64.saturating_mul(POWER_SCALE),
            short_share.saturating_mul(POWER_SCALE),
        );
        with_short_mints(issuance.checked_add(emitted)?, shrink)
    }

    /// The dump cover of an open (spec section 4): the alpha count that `collateral` and
    /// the lifted alpha together must reach.
    ///
    /// `required = ceil(X * (1 - (1 - l)^(1 / w_alpha)) * dump_cover_bps / 10,000) + h`
    ///
    /// - `l = L / T`, with `T` the pool TAO before the lift, and `w_alpha` the pool's alpha
    ///   weight. On an even pool the factor is `2l - l^2`.
    /// - `X` is [`Self::dumpable_alpha`].
    /// - `h` is the interest headroom: the alpha whose sale raises the most interest the
    ///   long can owe (`L` at `rate_cap_bps` for `max_long_duration_blocks`) on the pool as
    ///   it would be with all the alpha but this long's in it, `X - (A + lifted alpha)`.
    ///   The swap fee of that sale is in it.
    ///
    /// Everything is rounded up, in the pool's favour. Zero when `dump_cover_bps` is zero:
    /// the check is off. `None` if no amount covers the lift: the dumped pool could not pay
    /// the interest at any size of sale, or an amount does not fit.
    #[must_use]
    pub fn dump_cover(
        netuid: NetUid,
        pool: &LiftedPool,
        collateral: u64,
        long: &LongParams,
        lending: &LendingParams,
    ) -> Option<u64> {
        if long.dump_cover_bps == 0 {
            return Some(0);
        }
        let balancer = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid);
        let supply = Self::dumpable_alpha(netuid, long)?;
        let tao_left = pool.tao.checked_sub(pool.lifted_tao)?;
        let alpha_left = pool.alpha.checked_sub(pool.lifted_alpha)?;
        // `(1 - l)^(w_tao / w_alpha)`.
        let shrink = balancer.exp_quote_base(tao_left, pool.lifted_tao);
        let dump = dump_cover_alpha(
            supply,
            pool.tao,
            pool.lifted_tao,
            shrink,
            long.dump_cover_bps,
        )?;

        // The pool after a dump of all the alpha but this long's: its alpha, and the TAO
        // the pool's invariant leaves it, rounded down.
        let locked = collateral.saturating_add(pool.lifted_alpha);
        let dumped_alpha = u64::try_from(supply.saturating_sub(u128::from(locked)))
            .ok()?
            .max(alpha_left);
        let squeeze = balancer.exp_base_quote(alpha_left, dumped_alpha.saturating_sub(alpha_left));
        let dumped_tao = value_floor(tao_left, squeeze);
        let interest = interest_at_cap(
            pool.lifted_tao,
            lending.rate_cap_bps,
            long.max_long_duration_blocks,
        )?;
        if interest >= dumped_tao {
            return None;
        }
        let net = balancer.get_base_needed_for_quote(dumped_tao, dumped_alpha, interest);
        let fee = u128::from(pallet_subtensor_swap::FeeRate::<T>::get(netuid));
        let keep = FEE_DEN.saturating_sub(fee).max(1);
        let headroom = u64::try_from(mul_div_ceil(u128::from(net), FEE_DEN, keep)?)
            .ok()?
            .checked_add(1)?;
        dump.checked_add(headroom)
    }

    /// Checks 5 to 7 of an open of a long, and the amount check 8 reads: the size, what the
    /// lift leaves in the pool, the minimum size and the lift cap, in that order, and then
    /// the dump cover of the lift. Reads only: nothing is lifted here.
    pub(crate) fn check_lift(
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
    ) -> Result<Lift, DispatchError> {
        let long = LongParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        ensure!(lifted_tao > 0, Error::<T>::InvalidAmount);
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        let lifted_alpha =
            lifted_alpha(lifted_tao, pool_tao, pool_alpha).ok_or(Error::<T>::InvalidAmount)?;
        ensure!(
            lifted_tao < pool_tao && lifted_alpha < pool_alpha,
            Error::<T>::InvalidAmount
        );
        ensure!(
            lifted_tao >= lending.min_notional,
            Error::<T>::BelowMinNotional
        );
        let pool_tao_after = pool_tao.saturating_sub(lifted_tao);
        let lift_total =
            u128::from(LongLiftTotal::<T>::get(netuid)).saturating_add(u128::from(lifted_tao));
        ensure!(
            within_share(lift_total, pool_tao_after, long.max_long_share_bps),
            Error::<T>::LongInterestCapExceeded
        );
        let pool = LiftedPool {
            tao: pool_tao,
            alpha: pool_alpha,
            lifted_tao,
            lifted_alpha,
        };
        Ok(Lift {
            lifted_alpha,
            required_alpha: Self::dump_cover(netuid, &pool, collateral, &long, &lending),
        })
    }

    /// Takes `lifted` out of the lift total of `netuid`.
    fn lower_lift_total(netuid: NetUid, lifted: u64) {
        Self::set_book::<LongLiftTotal<T>>(
            netuid,
            LongLiftTotal::<T>::get(netuid).saturating_sub(lifted),
        );
    }

    /// Takes `alpha` out of the collateral total of `netuid`: collateral that an interest
    /// sale sold, or that left a long that ended.
    pub(crate) fn lower_collateral_total(netuid: NetUid, alpha: u64) {
        if alpha == 0 {
            return;
        }
        Self::set_book::<LongCollateralTotal<T>>(
            netuid,
            LongCollateralTotal::<T>::get(netuid).saturating_sub(alpha),
        );
    }

    /// The least part of `alpha` whose sale into the pool of `netuid` would pay at least
    /// `tao` now, or all of `alpha` if no part would. `worth` is `sale(alpha)`, which the
    /// caller has read. Every candidate is priced by the swap's own simulation.
    ///
    /// This sizes the collateral an interest charge sells and the collateral a default
    /// keeps. The search starts at the pool invariant's own answer and corrects it against
    /// the simulation. If that does not lead to the amount within its probes, a bisection
    /// of `alpha` does: its result pays `tao` and is above the least such amount by at most
    /// `alpha / 2^MAX_BISECT_PROBES`.
    #[must_use]
    pub fn alpha_to_raise(netuid: NetUid, alpha: u64, worth: u64, tao: u64) -> u64 {
        if tao == 0 {
            return 0;
        }
        if worth < tao {
            return alpha;
        }
        let pays = |amount: u64| Self::sale_value(netuid, amount) >= tao;
        Self::sale_cost_estimate(netuid, tao)
            .and_then(|estimate| smallest_input(estimate.min(alpha), pays, MAX_ESTIMATE_PROBES))
            .filter(|amount| *amount <= alpha)
            .unwrap_or_else(|| bisect_smallest(0, alpha, pays, MAX_BISECT_PROBES))
    }

    /// Where [`Self::alpha_to_raise`] starts its search: the alpha whose sale pays `tao_out`
    /// by the pool invariant, `X * ((T / (T - t))^(w_quote / w_base) - 1)`, grossed up by the
    /// swap fee. Only a starting point: the search corrects it against the swap's
    /// simulation. `None` if the invariant has no answer.
    fn sale_cost_estimate(netuid: NetUid, tao_out: u64) -> Option<u64> {
        if SubnetMechanism::<T>::get(netuid) != 1 {
            // A stable subnet trades one for one.
            return Some(tao_out);
        }
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        if tao_out >= pool_tao {
            return None;
        }
        let net = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid)
            .get_base_needed_for_quote(pool_tao, pool_alpha, tao_out);
        if net == 0 {
            return None;
        }
        let fee = u128::from(pallet_subtensor_swap::FeeRate::<T>::get(netuid));
        let keep = FEE_DEN.saturating_sub(fee).max(1);
        u64::try_from(
            u128::from(net)
                .saturating_mul(FEE_DEN)
                .saturating_add(keep.saturating_sub(1))
                .checked_div(keep)?,
        )
        .ok()
    }

    /// Sells `alpha` of a long's collateral into the pool with the normal swap and burns the
    /// TAO the sale paid: it leaves total issuance, and no account is credited. Returns the
    /// alpha the pool took and the TAO burned. It cannot fail: if the pool refuses the
    /// sale, nothing is sold and nothing is burned.
    fn sell_and_burn(netuid: NetUid, alpha: u64) -> (u64, u64) {
        if alpha == 0 {
            return (0, 0);
        }
        let sale = with_storage_layer(|| {
            pallet_subtensor::Pallet::<T>::lending_sell(netuid, AlphaBalance::from(alpha))
        });
        let Ok((sold, paid)) = sale else {
            return (0, 0);
        };
        let burned = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
            .map_or(0, |pot| Self::burn(&pot, paid.to_u64()));
        (sold.to_u64(), burned)
    }

    /// Accrues `pos` to the rate sums `rates` of its subnet, with the sale value of its
    /// collateral read now, and pays the interest from the collateral: the least collateral
    /// whose sale pays the interest is sold into the pool and the TAO the sale paid is
    /// burned. If the whole collateral does not sell for the interest, all of it is sold
    /// and the rest of the interest is unpaid.
    ///
    /// This is the accrual of a scheduled charge, of a close and of an expiry. It never
    /// defaults the long: its caller acts on unpaid interest, and on a sale the pool did not
    /// take (`sale_refused`).
    pub(crate) fn settle_long_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut LongOf<T>,
        rates: &RateSums,
        lending: &LendingParams,
    ) -> LongInterest {
        let worth = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(
            worth,
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        let due = pos.accrue_to(rates, worth);
        if due == 0 {
            return LongInterest::default();
        }
        let sell = Self::alpha_to_raise(netuid, pos.collateral, worth, due);
        let (alpha_sold, burned) = Self::sell_and_burn(netuid, sell);
        pos.collateral = pos.collateral.saturating_sub(alpha_sold);
        Self::lower_collateral_total(netuid, alpha_sold);
        if alpha_sold > 0 {
            Self::deposit_event(Event::LongInterestCharged {
                who: who.clone(),
                netuid,
                burned,
                alpha_sold,
                rate_bps,
            });
        }
        LongInterest {
            due,
            alpha_sold,
            burned,
            unpaid: due.saturating_sub(burned),
            sale_refused: alpha_sold == 0 && worth >= due,
        }
    }

    /// Removes every record of a long that ended (a close, a default, an expiry or a
    /// dissolution settlement): the position, its scheduled charge, its expiry entry, the
    /// holder's entry and the count, and takes its lifted TAO off the subnet's lift total
    /// and the collateral it still held off the collateral total. Moves no funds and no
    /// alpha.
    pub(crate) fn retire_long(netuid: NetUid, who: &T::AccountId, pos: &LongOf<T>) {
        LongPositions::<T>::remove(netuid, who);
        Self::drop_position_records(Side::Long, netuid, who, pos.charge_at, pos.opened_at);
        Self::lower_lift_total(netuid, pos.lifted_tao);
        Self::lower_collateral_total(netuid, pos.collateral);
        Self::drop_idle_debt_index(netuid);
    }

    /// Defaults a long whose accrued interest has just been settled (`interest`): the pool
    /// keeps the collateral that pays what the long owes, its lifted TAO plus the interest
    /// it could not pay ([`Self::alpha_to_raise`]), and gets the lifted alpha back; the rest
    /// of the collateral goes back to the holder's stake; and the position is removed. The
    /// lifted TAO stays with the holder.
    pub(crate) fn default_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        interest: &LongInterest,
        cause: DefaultCause,
    ) {
        let debt = pos.lifted_tao.saturating_add(interest.unpaid);
        let worth = Self::sale_value(netuid, pos.collateral);
        let alpha_kept = Self::alpha_to_raise(netuid, pos.collateral, worth, debt);
        let alpha_refunded = pos.collateral.saturating_sub(alpha_kept);
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(alpha_refunded),
        );
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(pos.lifted_alpha.saturating_add(alpha_kept)),
        );
        Self::retire_long(netuid, who, pos);
        let who = who.clone();
        let (lifted_tao, lifted_alpha) = (pos.lifted_tao, pos.lifted_alpha);
        let (unpaid_interest, tao_burned) = (interest.unpaid, interest.burned);
        Self::deposit_event(match cause {
            DefaultCause::Charge => Event::LongDefaulted {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                unpaid_interest,
                tao_burned,
            },
            DefaultCause::Expiry => Event::LongExpired {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                unpaid_interest,
                tao_burned,
            },
        });
    }

    /// Charges one long whose `Due` entry was just taken, and schedules its next charge or
    /// defaults it: a charge the collateral cannot pay is a default. A sale the pool did not
    /// take is not: the interest waits for the next charge. Returns whether the long
    /// defaulted. Nothing here can fail.
    pub(crate) fn charge_long_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> bool {
        let Some(mut pos) = LongPositions::<T>::get(netuid, who) else {
            return false;
        };
        if Self::is_dissolving(netuid) {
            // The dissolution settles this long and its interest then.
            return false;
        }
        let rates = Self::rate_sums(netuid, now, lending);
        let accrued_to = pos.accrual;
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, lending);
        if interest.sale_refused {
            // The collateral can pay and the pool did not take its sale. The interest stays
            // accrued: the long is as it was, and its next accrual settles these blocks too.
            pos.accrual = accrued_to;
        } else if interest.unpaid > 0 {
            Self::default_long(netuid, who, &pos, &interest, DefaultCause::Charge);
            return true;
        }
        pos.charge_at = Self::grid_block(pos.opened_at, now, lending.charge_interval_blocks);
        Self::schedule_charge(Side::Long, netuid, who, pos.charge_at);
        LongPositions::<T>::insert(netuid, who, pos);
        false
    }

    /// Ends one expired long: settles its accrued interest from its collateral, then
    /// defaults it. Interest whose sale the pool did not take is unpaid interest of the
    /// default. The chain does not take the lifted TAO from the holder.
    pub(crate) fn expire_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, lending);
        Self::default_long(netuid, who, &pos, &interest, DefaultCause::Expiry);
    }

    /// `open_long`: the nine checks of the spec in their order, then the position. The whole
    /// call is one storage layer: a refused open leaves nothing behind.
    pub(crate) fn do_open_long(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        with_storage_layer(|| Self::open_long_in_layer(who, netuid, lifted_tao, collateral, hotkey))
    }

    fn open_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        Self::ensure_long_open_allowed(netuid)?;
        ensure!(
            !LongPositions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < T::MaxPositionsPerHolder::get() as usize,
            Error::<T>::TooManyPositions
        );
        let lift = Self::check_lift(netuid, lifted_tao, collateral)?;
        ensure!(lift.is_covered_by(collateral), Error::<T>::CoverageNotMet);
        ensure!(
            pallet_subtensor::Pallet::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey, who, netuid
            )
            .to_u64()
                >= collateral,
            Error::<T>::InsufficientStake
        );

        // Commit.
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        pallet_subtensor::Pallet::<T>::lending_take_stake(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(collateral),
        )
        .map_err(|_| Error::<T>::InsufficientStake)?;
        pallet_subtensor::Pallet::<T>::lending_lift(
            netuid,
            who,
            TaoBalance::from(lifted_tao),
            AlphaBalance::from(lift.lifted_alpha),
        )?;

        let charge_at = Self::grid_block(now, now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).rates;
        let pos = LongOf::<T> {
            lifted_tao,
            lifted_alpha: lift.lifted_alpha,
            collateral,
            hotkey: hotkey.clone(),
            opened_at: now,
            accrual: LongAccrual { seen, remainder: 0 },
            charge_at,
        };
        LongPositions::<T>::insert(netuid, who, pos);
        Self::add_position_records(Side::Long, netuid, who, charge_at, now)?;
        LongLiftTotal::<T>::insert(
            netuid,
            LongLiftTotal::<T>::get(netuid)
                .checked_add(lifted_tao)
                .ok_or(Error::<T>::Overflow)?,
        );
        LongCollateralTotal::<T>::insert(
            netuid,
            LongCollateralTotal::<T>::get(netuid)
                .checked_add(collateral)
                .ok_or(Error::<T>::Overflow)?,
        );
        Self::deposit_event(Event::LongOpened {
            who: who.clone(),
            netuid,
            lifted_tao,
            lifted_alpha: lift.lifted_alpha,
            collateral,
        });
        Ok(())
    }

    /// `close_long`: settles the accrued interest from the collateral, takes `L` from the
    /// holder, puts it and the lifted alpha back into the pool, returns what is left of the
    /// collateral to the holder's stake and removes the position. The interest sale runs
    /// before the checks that follow it, so the whole call is one storage layer: a refused
    /// close leaves nothing behind.
    pub(crate) fn do_close_long(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<LongClosed, DispatchError> {
        with_storage_layer(|| Self::close_long_in_layer(who, netuid))
    }

    fn close_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<LongClosed, DispatchError> {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos = LongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let rates = Self::rate_sums(netuid, now, &lending);
        let interest = Self::settle_long_interest(netuid, who, &mut pos, &rates, &lending);
        // A long whose collateral cannot pay its interest does not close: its next charge
        // defaults it. Nor does one whose interest sale the pool did not take.
        ensure!(interest.unpaid == 0, Error::<T>::CloseInsolvent);
        ensure!(
            CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite)
                .to_u64()
                >= pos.lifted_tao,
            Error::<T>::InsufficientBalance
        );
        pallet_subtensor::Pallet::<T>::lending_return_lift(
            netuid,
            who,
            TaoBalance::from(pos.lifted_tao),
            AlphaBalance::from(pos.lifted_alpha),
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(pos.collateral),
        );
        Self::retire_long(netuid, who, &pos);
        Self::deposit_event(Event::LongClosed {
            who: who.clone(),
            netuid,
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest_burned: interest.burned,
            collateral_returned: pos.collateral,
        });
        Ok(LongClosed {
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest,
            collateral_returned: pos.collateral,
        })
    }
}
