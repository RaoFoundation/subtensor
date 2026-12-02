//! Read-only views for the runtime API: the parameters, a subnet's market, a holder's
//! positions and the quotes of an open and a close.
//!
//! The quotes run the operation itself and roll it back, so a quote is what the call would
//! do on the same state: one swap prices both.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::storage::{TransactionOutcome, with_transaction};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{NetworksAdded, SubnetAlphaIn, SubnetTAO};
use scale_info::TypeInfo;
use sp_runtime::DispatchError;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{NetUid, Token};
use subtensor_swap_interface::SwapHandler;

use crate::{
    Config, Error, HolderPositions, IsShortingEnabled, LendingParamsStore, Pallet,
    PendingLendingParams, Positions, ResidualAlpha, ShortParamsStore, ShortProceedsTotal,
    SyntheticOutstanding,
    math::{BPS, Price},
    params::{LendingParams, ShortParams, WorkBudgets},
    types::Position,
};

/// The switch and every parameter group.
#[freeze_struct("a2eb5dd5cd193d5a")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct ParamsView<BlockNumber> {
    /// Whether shorts may open.
    pub is_shorting_enabled: bool,
    /// The live short parameters.
    pub short: ShortParams,
    /// The live interest and size parameters.
    pub lending: LendingParams,
    /// A tightened group that is waiting, and the block from which it is live.
    pub pending_lending: Option<(LendingParams, BlockNumber)>,
    /// The work budgets in force (the stored ones, clamped to their hard maxima).
    pub budgets: WorkBudgets,
}

/// One subnet as lending sees it.
#[freeze_struct("adf1849fecf2d7b")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct MarketView {
    /// Live pool TAO (`SubnetTAO`), in rao.
    pub pool_tao: u64,
    /// Live pool alpha (`SubnetAlphaIn`), in rao.
    pub pool_alpha: u64,
    /// The spot price.
    pub spot_price: Price,
    /// The slow price `S`.
    pub slow_price: Price,
    /// The alpha the open shorts owe, in rao.
    pub synthetic_outstanding: u64,
    /// Minted alpha that was not bought back, in rao.
    pub residual_alpha: u64,
    /// The proceeds of the open shorts, in rao TAO.
    pub short_proceeds_total: u64,
    /// The largest proceeds one more short can add under the open-interest cap, in rao TAO:
    /// `p` with `total + p <= share * (pool_tao - p)`. The swap fee of the sale lowers it a
    /// little further.
    pub cap_room: u64,
    /// The stakers' yearly yield `y`, in bps.
    pub staker_yield_bps: u32,
    /// The base rate `min(max(apr, y + m), cap)`, in bps.
    pub base_rate_bps: u32,
    /// Whether the coinbase emits to the subnet now: shorts open only then.
    pub in_emission_set: bool,
    /// Whether the subnet is being dissolved.
    pub is_dissolving: bool,
}

/// One open short with what its holder needs to read it.
#[freeze_struct("703a8b43fdd446a5")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct PositionView<AccountId, BlockNumber> {
    /// The subnet.
    pub netuid: NetUid,
    /// The position as stored.
    pub position: Position<BlockNumber>,
    /// Its custody account.
    pub custody: AccountId,
    /// Its debt at the slow price, `floor(q * S)`, in rao TAO.
    pub notional: u64,
    /// The yearly rate it would be charged at now, in bps.
    pub rate_bps: u32,
    /// The block at which it expires under the duration in force now.
    pub expires_at: BlockNumber,
}

/// What `open_short(netuid, q, ..)` would do now.
#[freeze_struct("80ae5cdc79637341")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct OpenQuote {
    /// `P`: the TAO the sale of `q` would pay, in rao.
    pub proceeds: u64,
    /// `floor(q * S)`: the short's size at the slow price, in rao TAO.
    pub notional: u64,
    /// The cover `M * max(P, q * S)`, in rao TAO.
    pub cover: u64,
    /// The least collateral that meets the cover: `cover - P`, in rao TAO.
    pub min_collateral: u64,
}

/// What `close_short(netuid, ..)` would do now.
#[freeze_struct("33b1a22a88d9388")]
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct CloseQuote {
    /// Interest the close would settle and burn first, in rao TAO.
    pub interest: u64,
    /// What buying `q` back would cost, in rao TAO.
    pub cost: u64,
    /// What the holder would get back, in rao TAO.
    pub refund: u64,
}

impl<T: Config> Pallet<T> {
    /// The switch and every parameter group.
    #[must_use]
    pub fn params_view() -> ParamsView<BlockNumberFor<T>> {
        ParamsView {
            is_shorting_enabled: IsShortingEnabled::<T>::get(),
            short: ShortParamsStore::<T>::get(),
            lending: LendingParamsStore::<T>::get(),
            pending_lending: PendingLendingParams::<T>::get(),
            budgets: Self::work_budgets(),
        }
    }

    /// The market of `netuid`; `None` for a subnet that does not exist.
    #[must_use]
    pub fn market_view(netuid: NetUid) -> Option<MarketView> {
        let is_dissolving = Self::is_dissolving(netuid);
        if !NetworksAdded::<T>::get(netuid) && !is_dissolving {
            return None;
        }
        let short = ShortParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let short_proceeds_total = ShortProceedsTotal::<T>::get(netuid);
        let share = u128::from(short.max_short_share_bps);
        let cap_room = share
            .saturating_mul(u128::from(pool_tao))
            .saturating_sub(BPS.saturating_mul(u128::from(short_proceeds_total)))
            .checked_div(BPS.saturating_add(share))
            .and_then(|room| u64::try_from(room).ok())
            .unwrap_or(0);
        let staker_yield_bps = pallet_subtensor::Pallet::<T>::lending_staker_yield_bps(netuid);
        Some(MarketView {
            pool_tao,
            pool_alpha: SubnetAlphaIn::<T>::get(netuid).to_u64(),
            spot_price: <T as pallet_subtensor::Config>::SwapInterface::current_alpha_price(
                netuid.into(),
            ),
            slow_price: Self::slow_price(netuid),
            synthetic_outstanding: SyntheticOutstanding::<T>::get(netuid),
            residual_alpha: ResidualAlpha::<T>::get(netuid),
            short_proceeds_total,
            cap_room,
            staker_yield_bps,
            base_rate_bps: lending.base_rate_bps(staker_yield_bps),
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
        let slow = Self::slow_price(netuid);
        Some(PositionView {
            netuid,
            position,
            custody: Self::custody_of(who, netuid, position.opened_at),
            notional: position.notional(slow),
            rate_bps: position.rate_bps(
                slow,
                Self::base_rate_bps(netuid, &lending),
                lending.rate_cap_bps,
            ),
            expires_at: Self::expires_at(position.opened_at),
        })
    }

    /// Every open short of `who`.
    #[must_use]
    pub fn positions_of(who: &T::AccountId) -> Vec<PositionView<T::AccountId, BlockNumberFor<T>>> {
        HolderPositions::<T>::get(who)
            .into_iter()
            .filter_map(|netuid| Self::position_view(who, netuid))
            .collect()
    }

    /// What `open_short(netuid, q, ..)` would do now, or the error it would fail with before
    /// it reads the caller: the checks on the switch, the subnet, the size, the supply cap,
    /// the minimum size and the open-interest cap. The sale is run and rolled back.
    pub fn quote_open_short(netuid: NetUid, q: u64) -> Result<OpenQuote, DispatchError> {
        with_transaction(|| {
            let quote = (|| {
                Self::ensure_open_allowed(netuid)?;
                let sale = Self::mint_and_check(
                    netuid,
                    q,
                    0,
                    &ShortParamsStore::<T>::get(),
                    &LendingParamsStore::<T>::get(),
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
            let quote = Self::do_close_short(who, netuid, u64::MAX).map(|closed| CloseQuote {
                interest: closed.interest,
                cost: closed.cost,
                refund: closed.refund,
            });
            TransactionOutcome::Rollback(quote)
        })
    }
}
