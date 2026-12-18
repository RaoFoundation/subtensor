//! Read-only views for the runtime API: the parameters, a subnet's market, a holder's
//! positions and the quotes of an open and a close, for shorts and for longs.
//!
//! The quotes run the operation itself and roll it back, or run its checks, so a quote is
//! what the call would do on the same state: one swap prices both. The checks of an open
//! read the pool of the start of its block (`pool`). A quote of an open reads the pool as
//! it is when the quote runs: the closest reading of the start of the next block.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    ensure,
    storage::{TransactionOutcome, with_transaction},
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{NetworksAdded, SubnetAlphaIn, SubnetTAO};
use scale_info::TypeInfo;
use sp_runtime::DispatchError;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{NetUid, Token};

use crate::{
    BuyLongPositions, Config, Error, HolderPositions, IsBuyLongingEnabled, IsLongingEnabled,
    IsShortingEnabled, LendingParamsStore, LongLiftTotal, LongParamsStore, LongPositions, Pallet,
    Positions, ResidualAlpha, ShortFunding, ShortParamsStore, ShortProceedsTotal,
    SyntheticOutstanding,
    math::{BPS, Price},
    params::{LendingParams, LongParams, ShortParams},
    positions::CloseBy,
    types::{LongPosition, Position, ShortKind, Side},
};

/// The switch and every parameter group.
#[freeze_struct("5618f1e761d8d50f")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct ParamsView {
    /// Whether shorts may open.
    pub is_shorting_enabled: bool,
    /// The live short parameters.
    pub short: ShortParams,
    /// The live interest and size parameters.
    pub lending: LendingParams,
}

/// The switches of the two kinds of long and the long parameters.
#[freeze_struct("290f15f1f53523d0")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct LongParamsView {
    /// Whether longs may open.
    pub is_longing_enabled: bool,
    /// Whether buying longs may open.
    pub is_buy_longing_enabled: bool,
    /// The live long parameters. Longs and buying longs share them.
    pub long: LongParams,
}

/// One subnet as lending sees it.
#[freeze_struct("82f1ca1f4627688")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct MarketView {
    /// Live pool TAO (`SubnetTAO`), in rao.
    pub pool_tao: u64,
    /// Live pool alpha (`SubnetAlphaIn`), in rao.
    pub pool_alpha: u64,
    /// The spot price of the pool.
    pub spot_price: Price,
    /// The alpha the open shorts owe, in rao.
    pub synthetic_outstanding: u64,
    /// Minted alpha that was not bought back, in rao.
    pub residual_alpha: u64,
    /// The proceeds of the open shorts, in rao TAO.
    pub short_proceeds_total: u64,
    /// The largest protected principal one more short can add under the open-interest cap,
    /// in rao TAO: `p` with `total + p <= share * (pool_tao - p)` for a minted short and
    /// `total + 2p <= share * (pool_tao - 2p)` for a lift-funded one, whose lift `L` counts
    /// with its principal and is about `p`. The kind is the one `ShortFunding` gives the
    /// next open. The swap fee of the sale lowers it a little further. `total` is open
    /// shorts' protected principal plus `L`, plus shorts closed earlier in this block.
    /// `pool_tao` here is the live pool; the open itself uses
    /// `min(start-of-block unchanged, live after the op)`.
    pub cap_room: u64,
    /// The short-side measured staker yield (EMA of epoch nominator dividends / peak stake), in bps.
    pub staker_yield_bps: u32,
    /// The short interest rate every open short of the subnet accrues at before
    /// per-position stretch, in bps: `min(y_measured, short cap)` scaled linearly by
    /// open-interest utilisation of the short cap up to `rate_cap_bps`.
    pub base_rate_bps: u32,
    /// The lifted TAO of the open longs, in rao.
    pub long_lift_total: u64,
    /// The largest lift one more long can add under the lift cap, in rao TAO: `l` with
    /// `total + l <= share * (pool_tao - l)`.
    pub long_cap_room: u64,
    /// The long-side stakers' yearly yield `y_long = X_long × root_proportion`, in bps.
    pub long_staker_yield_bps: u32,
    /// The long base rate `min(max(long APR, y_long), long cap)`, in bps.
    pub long_base_rate_bps: u32,
    /// Whether the coinbase emits to the subnet now. This does not gate opening a position.
    pub in_emission_set: bool,
    /// Whether the subnet is being dissolved.
    pub is_dissolving: bool,
}

/// [`MarketView`] as version 1 of the runtime API returns it: without
/// `long_staker_yield_bps`. Clients built against version 1 decode this shape.
#[freeze_struct("2da82631b4d29f0c")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct MarketViewV1 {
    /// As [`MarketView::pool_tao`].
    pub pool_tao: u64,
    /// As [`MarketView::pool_alpha`].
    pub pool_alpha: u64,
    /// As [`MarketView::spot_price`].
    pub spot_price: Price,
    /// As [`MarketView::synthetic_outstanding`].
    pub synthetic_outstanding: u64,
    /// As [`MarketView::residual_alpha`].
    pub residual_alpha: u64,
    /// As [`MarketView::short_proceeds_total`].
    pub short_proceeds_total: u64,
    /// As [`MarketView::cap_room`].
    pub cap_room: u64,
    /// As [`MarketView::staker_yield_bps`]: the short-side yield.
    pub staker_yield_bps: u32,
    /// As [`MarketView::base_rate_bps`].
    pub base_rate_bps: u32,
    /// As [`MarketView::long_lift_total`].
    pub long_lift_total: u64,
    /// As [`MarketView::long_cap_room`].
    pub long_cap_room: u64,
    /// As [`MarketView::long_base_rate_bps`].
    pub long_base_rate_bps: u32,
    /// As [`MarketView::in_emission_set`].
    pub in_emission_set: bool,
    /// As [`MarketView::is_dissolving`].
    pub is_dissolving: bool,
}

impl From<MarketView> for MarketViewV1 {
    fn from(view: MarketView) -> Self {
        Self {
            pool_tao: view.pool_tao,
            pool_alpha: view.pool_alpha,
            spot_price: view.spot_price,
            synthetic_outstanding: view.synthetic_outstanding,
            residual_alpha: view.residual_alpha,
            short_proceeds_total: view.short_proceeds_total,
            cap_room: view.cap_room,
            staker_yield_bps: view.staker_yield_bps,
            base_rate_bps: view.base_rate_bps,
            long_lift_total: view.long_lift_total,
            long_cap_room: view.long_cap_room,
            long_base_rate_bps: view.long_base_rate_bps,
            in_emission_set: view.in_emission_set,
            is_dissolving: view.is_dissolving,
        }
    }
}

/// One open short with what its holder needs to read it.
#[freeze_struct("54d2e0486466380b")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct PositionView<AccountId, BlockNumber> {
    /// The subnet.
    pub netuid: NetUid,
    /// The position as stored.
    pub position: Position<BlockNumber>,
    /// Its custody account.
    pub custody: AccountId,
    /// Its debt value at the spot price, `floor(q * spot)`, in rao TAO.
    pub notional: u64,
    /// Its yearly rate at the spot price now, in bps.
    pub rate_bps: u32,
    /// The first block of its end window under the duration in force now: the chain
    /// closes it at a random block from this one on.
    pub ends_from: BlockNumber,
    /// The last block of its end window: the chain has closed it by this block.
    pub ends_by: BlockNumber,
}

/// One open long with what its holder needs to read it.
#[freeze_struct("4937ac85f7645590")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct LongPositionView<AccountId, BlockNumber> {
    /// The subnet.
    pub netuid: NetUid,
    /// The position as stored.
    pub position: LongPosition<AccountId, BlockNumber>,
    /// `sale(A)`: what the pool would pay for its collateral now, in rao TAO.
    pub sale_value: u64,
    /// Its yearly rate now, in bps.
    pub rate_bps: u32,
    /// The first block of its end window under the duration in force now: the chain
    /// defaults it at a random block from this one on.
    pub ends_from: BlockNumber,
    /// The last block of its end window: the chain has defaulted it by this block.
    pub ends_by: BlockNumber,
}

/// What `open_long(netuid, lifted_tao, collateral_alpha, ..)` would do now.
#[freeze_struct("39cb262d10b32950")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct LongOpenQuote {
    /// The alpha the lift would take out of the pool with the TAO, in rao.
    pub lifted_alpha: u64,
    /// The alpha the collateral and the lifted alpha together must reach, in rao: the dump
    /// cover of the lift and its interest headroom. The open needs
    /// `collateral_alpha + lifted_alpha >= required_alpha`. Zero when the cover check is
    /// off; `u64::MAX` if no amount of alpha covers this lift.
    pub required_alpha: u64,
}

/// What `close_long(netuid)` would do now.
#[freeze_struct("32e6c0937ffd3d35")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct LongCloseQuote {
    /// Interest the close would settle first, in rao TAO: what the sale of the collateral
    /// below would pay, and what would be burned.
    pub interest_burned: u64,
    /// The collateral the close would sell into the pool for that interest, in rao alpha.
    pub alpha_sold: u64,
    /// `L`: the TAO the close would take from the holder and put back into the pool, in rao.
    pub lifted_tao: u64,
    /// The alpha the close would put back into the pool, in rao.
    pub lifted_alpha: u64,
    /// The collateral the close would return to the holder's stake, in rao alpha: what the
    /// interest left of it.
    pub collateral_returned: u64,
}

/// What `open_buy_long(netuid, lifted_tao, collateral_alpha, ..)` would do now.
#[freeze_struct("8913fda55236315f")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct BuyLongOpenQuote {
    /// The alpha the lift would take out of the pool with the TAO, in rao.
    pub lifted_alpha: u64,
    /// The alpha the collateral and the lifted alpha together must reach, in rao, as in
    /// [`LongOpenQuote`]. The alpha the buy adds does not count towards it. Zero when the
    /// cover check is off; `u64::MAX` if no amount of alpha covers this lift.
    pub required_alpha: u64,
    /// The alpha the lifted TAO would buy from the pool, with the swap fee paid, in rao.
    /// The open locks it with the collateral.
    pub alpha_bought: u64,
}

/// What `close_buy_long(netuid)` would do now.
#[freeze_struct("46312d8de91e0a47")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct BuyLongCloseQuote {
    /// Interest the close would settle first, in rao TAO: what the first sale of locked
    /// alpha would pay, and what would be burned.
    pub interest_burned: u64,
    /// The locked alpha the close would sell for that interest, in rao.
    pub interest_alpha_sold: u64,
    /// `L`: the TAO the close would put back into the pool, in rao.
    pub lifted_tao: u64,
    /// The locked alpha the close would sell for `L`, in rao.
    pub alpha_sold: u64,
    /// The alpha the close would put back into the pool, in rao.
    pub lifted_alpha: u64,
    /// The locked alpha the close would return to the holder's stake, in rao.
    pub collateral_returned: u64,
}

/// What `open_short(netuid, q, ..)` would do now.
#[freeze_struct("80ae5cdc79637341")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct OpenQuote {
    /// `P`: the TAO the sale of `q` would pay, in rao.
    pub proceeds: u64,
    /// `floor(q * spot)`: the short's size at the spot price before its sale, in rao TAO.
    pub notional: u64,
    /// The cover `M * max(P, q * spot)`, in rao TAO.
    pub cover: u64,
    /// The least collateral that meets the cover: `cover - P`, in rao TAO.
    pub min_collateral: u64,
}

/// What `close_short(netuid, ..)` would do now.
#[freeze_struct("33b1a22a88d9388")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct CloseQuote {
    /// Interest the close would settle first, in rao TAO. It is burned.
    pub interest: u64,
    /// What buying `q` back would cost, in rao TAO.
    pub cost: u64,
    /// What the holder would get back, in rao TAO.
    pub refund: u64,
}

impl<T: Config> Pallet<T> {
    /// The switch and every parameter group.
    #[must_use]
    pub fn params_view() -> ParamsView {
        ParamsView {
            is_shorting_enabled: IsShortingEnabled::<T>::get(),
            short: ShortParamsStore::<T>::get(),
            lending: LendingParamsStore::<T>::get(),
        }
    }

    /// The switches of the two kinds of long and the long parameters.
    #[must_use]
    pub fn long_params_view() -> LongParamsView {
        LongParamsView {
            is_longing_enabled: IsLongingEnabled::<T>::get(),
            is_buy_longing_enabled: IsBuyLongingEnabled::<T>::get(),
            long: LongParamsStore::<T>::get(),
        }
    }

    /// The largest `x` one more position can take under a cap of `share_bps` of the pool
    /// TAO that is left after it, when the position adds `legs * x` to `total` and the
    /// same `legs * x` leaves the pool once:
    /// `total + legs * x <= share * (pool_tao - legs * x)`.
    fn cap_room(pool_tao: u64, total: u64, share_bps: u32, legs: u8) -> u64 {
        let share = u128::from(share_bps);
        share
            .saturating_mul(u128::from(pool_tao))
            .saturating_sub(BPS.saturating_mul(u128::from(total)))
            .checked_div(u128::from(legs).saturating_mul(BPS.saturating_add(share)))
            .and_then(|room| u64::try_from(room).ok())
            .unwrap_or(0)
    }

    /// The largest protected principal one more short of `kind` can add under the
    /// open-interest cap. The open counts protected principal plus `L` against
    /// `min(start, live after)`. This room estimate on a given `pool_tao` assumes the
    /// live-after branch, where `P + L ≈ legs * x` has left that pool once: a minted
    /// short lifts nothing (`legs = 1`), and a lift-funded short lifts about as much as
    /// it counts (`legs = 2`).
    pub(crate) fn short_cap_room(
        pool_tao: u64,
        total: u64,
        share_bps: u32,
        kind: ShortKind,
    ) -> u64 {
        let legs = match kind {
            ShortKind::Mint => 1,
            ShortKind::Lift => 2,
        };
        Self::cap_room(pool_tao, total, share_bps, legs)
    }

    /// The market of `netuid`; `None` for a subnet that does not exist.
    #[must_use]
    pub fn market_view(netuid: NetUid) -> Option<MarketView> {
        let is_dissolving = Self::is_dissolving(netuid);
        if !NetworksAdded::<T>::get(netuid) && !is_dissolving {
            return None;
        }
        let short = ShortParamsStore::<T>::get();
        let long = LongParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let short_proceeds_total = ShortProceedsTotal::<T>::get(netuid);
        // The same count the open's cap check reads: protected principal, not proceeds.
        let short_counted = u64::try_from(Self::short_cap_counted(netuid)).unwrap_or(u64::MAX);
        let long_lift_total = LongLiftTotal::<T>::get(netuid);
        let staker_yield_bps = Self::short_staker_yield_bps(netuid);
        let long_staker_yield_bps = Self::long_staker_yield_bps(netuid);
        let base_rate_bps = Self::short_rate_bps(netuid, &lending, &short);
        Some(MarketView {
            pool_tao,
            pool_alpha: SubnetAlphaIn::<T>::get(netuid).to_u64(),
            spot_price: Self::spot_price(netuid),
            synthetic_outstanding: SyntheticOutstanding::<T>::get(netuid),
            residual_alpha: ResidualAlpha::<T>::get(netuid),
            short_proceeds_total,
            cap_room: Self::short_cap_room(
                pool_tao,
                short_counted,
                short.max_short_share_bps,
                ShortFunding::<T>::get(),
            ),
            staker_yield_bps,
            base_rate_bps,
            long_lift_total,
            long_cap_room: Self::cap_room(pool_tao, long_lift_total, long.max_long_share_bps, 1),
            long_staker_yield_bps,
            long_base_rate_bps: long.base_rate_bps(long_staker_yield_bps),
            in_emission_set: pallet_subtensor::Pallet::<T>::lending_in_emission_set(netuid),
            is_dissolving,
        })
    }

    /// The short of `who` on `netuid`, if it is open.
    #[must_use]
    pub fn position_view(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Option<PositionView<T::AccountId, BlockNumberFor<T>>> {
        let position = Positions::<T>::get(netuid, who)?;
        let lending = LendingParamsStore::<T>::get();
        let spot = Self::spot_price(netuid);
        Some(PositionView {
            netuid,
            position,
            custody: Self::custody_of(who, netuid, position.opened_at),
            notional: position.notional(spot),
            rate_bps: position.rate_bps(
                Self::short_rate_bps(netuid, &lending, &ShortParamsStore::<T>::get()),
                lending.rate_cap_bps,
                Self::short_interest_price(netuid),
            ),
            ends_from: Self::ends_from(Side::Short, position.opened_at),
            ends_by: Self::ends_by(Side::Short, position.opened_at),
        })
    }

    /// Every open short of `who`.
    #[must_use]
    pub fn positions_of(who: &T::AccountId) -> Vec<PositionView<T::AccountId, BlockNumberFor<T>>> {
        HolderPositions::<T>::get(who)
            .into_iter()
            .filter(|(side, _)| *side == Side::Short)
            .filter_map(|(_, netuid)| Self::position_view(who, netuid))
            .collect()
    }

    /// The long of `who` on `netuid`, if it is open.
    #[must_use]
    pub fn long_position_view(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Option<LongPositionView<T::AccountId, BlockNumberFor<T>>> {
        Some(Self::view_of_long(
            netuid,
            LongPositions::<T>::get(netuid, who)?,
        ))
    }

    /// The buying long of `who` on `netuid`, if it is open. Its `collateral` is the alpha
    /// the holder locked and the alpha the open bought, less the alpha sold for interest.
    #[must_use]
    pub fn buy_long_position_view(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Option<LongPositionView<T::AccountId, BlockNumberFor<T>>> {
        Some(Self::view_of_long(
            netuid,
            BuyLongPositions::<T>::get(netuid, who)?,
        ))
    }

    /// Every open buying long of `who`.
    #[must_use]
    pub fn buy_longs_of(
        who: &T::AccountId,
    ) -> Vec<LongPositionView<T::AccountId, BlockNumberFor<T>>> {
        HolderPositions::<T>::get(who)
            .into_iter()
            .filter(|(side, _)| *side == Side::BuyLong)
            .filter_map(|(_, netuid)| Self::buy_long_position_view(who, netuid))
            .collect()
    }

    /// A long or a buying long with what its holder needs to read it.
    fn view_of_long(
        netuid: NetUid,
        position: LongPosition<T::AccountId, BlockNumberFor<T>>,
    ) -> LongPositionView<T::AccountId, BlockNumberFor<T>> {
        let sale_value = Self::sale_value(netuid, position.collateral);
        let long = LongParamsStore::<T>::get();
        LongPositionView {
            netuid,
            sale_value,
            rate_bps: position.rate_bps(
                sale_value,
                Self::long_base_rate_bps(netuid),
                long.rate_cap_bps,
            ),
            ends_from: Self::ends_from(Side::Long, position.opened_at),
            ends_by: Self::ends_by(Side::Long, position.opened_at),
            position,
        }
    }

    /// Every open long of `who`.
    #[must_use]
    pub fn longs_of(who: &T::AccountId) -> Vec<LongPositionView<T::AccountId, BlockNumberFor<T>>> {
        HolderPositions::<T>::get(who)
            .into_iter()
            .filter(|(side, _)| *side == Side::Long)
            .filter_map(|(_, netuid)| Self::long_position_view(who, netuid))
            .collect()
    }

    /// What `open_long(netuid, lifted_tao, collateral_alpha, ..)` would do on the pool as
    /// it is now, or the error it would fail with before it reads the caller: the checks
    /// on the switch, the subnet, the size, the minimum size and the lift cap. The cover is
    /// reported, not checked: the open needs
    /// `collateral_alpha + lifted_alpha >= required_alpha`.
    pub fn quote_open_long(
        netuid: NetUid,
        lifted_tao: u64,
        collateral_alpha: u64,
    ) -> Result<LongOpenQuote, DispatchError> {
        Self::ensure_long_open_allowed(netuid)?;
        let lift = Self::check_lift_on(
            netuid,
            lifted_tao,
            collateral_alpha,
            &Self::live_pool(netuid),
        )?;
        Ok(LongOpenQuote {
            lifted_alpha: lift.lifted_alpha,
            required_alpha: lift.required_alpha.unwrap_or(u64::MAX),
        })
    }

    /// What `open_buy_long(netuid, lifted_tao, collateral_alpha, ..)` would do on the pool
    /// as it is now, or the error it would fail with before it reads the caller. The cover
    /// is reported, not checked, as in [`Self::quote_open_long`]. The lift and the buy are
    /// run and rolled back.
    pub fn quote_open_buy_long(
        netuid: NetUid,
        lifted_tao: u64,
        collateral_alpha: u64,
    ) -> Result<BuyLongOpenQuote, DispatchError> {
        with_transaction(|| {
            let quote = (|| {
                Self::ensure_buy_long_open_allowed(netuid)?;
                let lift = Self::check_lift_on(
                    netuid,
                    lifted_tao,
                    collateral_alpha,
                    &Self::live_pool(netuid),
                )?;
                let alpha_bought = Self::lift_and_buy(
                    netuid,
                    &Self::quote_pot(netuid),
                    lifted_tao,
                    lift.lifted_alpha,
                )?;
                Ok(BuyLongOpenQuote {
                    lifted_alpha: lift.lifted_alpha,
                    required_alpha: lift.required_alpha.unwrap_or(u64::MAX),
                    alpha_bought,
                })
            })();
            TransactionOutcome::Rollback(quote)
        })
    }

    /// What `close_buy_long(netuid)` by `who` would do now, or the error it would fail
    /// with. The close is run and rolled back.
    pub fn quote_close_buy_long(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<BuyLongCloseQuote, DispatchError> {
        with_transaction(|| {
            let quote = Self::do_close_buy_long(who, netuid).map(|closed| BuyLongCloseQuote {
                interest_burned: closed.interest.burned,
                interest_alpha_sold: closed.interest.alpha_sold,
                lifted_tao: closed.lifted_tao,
                alpha_sold: closed.alpha_sold,
                lifted_alpha: closed.lifted_alpha,
                collateral_returned: closed.collateral_returned,
            });
            TransactionOutcome::Rollback(quote)
        })
    }

    /// What `close_long(netuid)` by `who` would settle now: the interest, the TAO to repay
    /// and the collateral that would come back. It does not look at the caller's free
    /// TAO, so a borrower who has spent the borrowed TAO still gets the numbers. The
    /// close extrinsic keeps that balance check. The interest sale is run and rolled back.
    pub fn quote_close_long(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<LongCloseQuote, DispatchError> {
        with_transaction(|| {
            let quote = (|| {
                ensure!(
                    !Self::is_dissolving(netuid),
                    Error::<T>::DissolutionInProgress
                );
                let mut pos = LongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
                let now = frame_system::Pallet::<T>::block_number();
                let lending = LendingParamsStore::<T>::get();
                let rates = Self::rate_sums(netuid, now, &lending);
                let interest = Self::settle_long_interest(
                    netuid,
                    who,
                    &mut pos,
                    &rates,
                    &LongParamsStore::<T>::get(),
                    false,
                );
                Ok(LongCloseQuote {
                    interest_burned: interest.burned,
                    alpha_sold: interest.alpha_sold,
                    lifted_tao: pos.lifted_tao,
                    lifted_alpha: pos.lifted_alpha,
                    collateral_returned: pos.collateral,
                })
            })();
            TransactionOutcome::Rollback(quote)
        })
    }

    /// What `open_short(netuid, q, ..)` would do, or the error it would fail with before it
    /// reads the caller: the checks on the switch, the subnet, the size, the supply cap,
    /// the minimum size and the open-interest cap. The checks read the same start-of-block
    /// pool the open reads (spot, slow cover price, and the 1% `B + L` limit). The sale is
    /// run and rolled back.
    pub fn quote_open_short(netuid: NetUid, q: u64) -> Result<OpenQuote, DispatchError> {
        with_transaction(|| {
            let quote = (|| {
                Self::ensure_open_allowed(netuid)?;
                // Same pool the open's checks read: a trade earlier in this block must not
                // move the preview's size, cover, or open-interest cap.
                let pool = Self::block_start_pool(netuid).ok_or(Error::<T>::ShortingDisabled)?;
                let sale = Self::fund_and_check(
                    netuid,
                    crate::ShortFunding::<T>::get(),
                    q,
                    0,
                    &ShortParamsStore::<T>::get(),
                    &LendingParamsStore::<T>::get(),
                    &pool,
                )?;
                let cover = sale.cover.ok_or(Error::<T>::Overflow)?;
                Ok(OpenQuote {
                    proceeds: sale.proceeds,
                    notional: sale.notional,
                    cover,
                    min_collateral: cover.saturating_sub(sale.proceeds),
                })
            })();
            TransactionOutcome::Rollback(quote)
        })
    }

    /// What `close_short(netuid, ..)` by `who` would do now with no slippage bound, or the
    /// error it would fail with. The close is run and rolled back.
    pub fn quote_close_short(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<CloseQuote, DispatchError> {
        with_transaction(|| {
            let quote =
                Self::do_close_short(who, netuid, u64::MAX, CloseBy::Holder).map(|closed| {
                    CloseQuote {
                        interest: closed.interest,
                        cost: closed.cost,
                        refund: closed.refund,
                    }
                });
            TransactionOutcome::Rollback(quote)
        })
    }
}
