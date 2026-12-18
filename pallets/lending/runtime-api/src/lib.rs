//! Read-only runtime API of the lending pallet. The view types are the pallet's own
//! (`pallet_lending::views`); nothing here writes state.
//!
//! Version 2 adds `market_v2`, the market with the long-side staker yield. `market` keeps
//! the version 1 shape for clients that decode it.

#![cfg_attr(not(feature = "std"), no_std)]

use codec::Codec;
use pallet_lending::views::{
    BuyLongCloseQuote, BuyLongOpenQuote, CloseQuote, LongCloseQuote, LongOpenQuote, LongParamsView,
    LongPositionView, MarketView, MarketViewV1, OpenQuote, ParamsView, PositionView,
};
use sp_runtime::DispatchError;
use sp_std::vec::Vec;
use subtensor_runtime_common::NetUid;

sp_api::decl_runtime_apis! {
    #[api_version(2)]
    pub trait LendingRuntimeApi<AccountId, BlockNumber>
    where
        AccountId: Codec,
        BlockNumber: Codec,
    {
        /// The shorting switch, the live parameter groups and the work budgets in force.
        fn params() -> ParamsView;
        /// The pool, the spot price, the books of the shorts and of the longs, the room under
        /// each cap, the short staker yield and the base rates of `netuid`; `None` for a
        /// subnet that does not exist. The version 1 shape: `market_v2` adds the long-side
        /// staker yield.
        fn market(netuid: NetUid) -> Option<MarketViewV1>;
        /// `market` with the long-side staker yield `long_staker_yield_bps`.
        #[api_version(2)]
        fn market_v2(netuid: NetUid) -> Option<MarketView>;
        /// The short `coldkey` holds on `netuid`, if it is open.
        fn position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<PositionView<AccountId, BlockNumber>>;
        /// Every short `coldkey` holds.
        fn positions_of(coldkey: AccountId) -> Vec<PositionView<AccountId, BlockNumber>>;
        /// What `open_short(netuid, q, ..)` would do now, or the error it would fail with
        /// before it reads the caller.
        fn quote_open_short(netuid: NetUid, q: u64) -> Result<OpenQuote, DispatchError>;
        /// What `close_short(netuid, ..)` by `coldkey` would do now with no slippage bound,
        /// or the error it would fail with.
        fn quote_close_short(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<CloseQuote, DispatchError>;
        /// The switches of the longs and of the buying longs, and the live long parameters.
        fn long_params() -> LongParamsView;
        /// The long `coldkey` holds on `netuid`, if it is open.
        fn long_position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<LongPositionView<AccountId, BlockNumber>>;
        /// Every long `coldkey` holds.
        fn longs_of(coldkey: AccountId) -> Vec<LongPositionView<AccountId, BlockNumber>>;
        /// What `open_long(netuid, lifted_tao, collateral_alpha, ..)` would do now, or the
        /// error it would fail with before it reads the caller. The cover is reported, not
        /// checked.
        fn quote_open_long(
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
        ) -> Result<LongOpenQuote, DispatchError>;
        /// What `close_long(netuid)` by `coldkey` would do now, or the error it would fail
        /// with.
        fn quote_close_long(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<LongCloseQuote, DispatchError>;
        /// The buying long `coldkey` holds on `netuid`, if it is open.
        fn buy_long_position(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Option<LongPositionView<AccountId, BlockNumber>>;
        /// Every buying long `coldkey` holds.
        fn buy_longs_of(coldkey: AccountId) -> Vec<LongPositionView<AccountId, BlockNumber>>;
        /// What `open_buy_long(netuid, lifted_tao, collateral_alpha, ..)` would do now: the
        /// alpha the lift takes, the alpha the cover asks for and the alpha the lifted TAO
        /// buys, or the error it would fail with before it reads the caller. The cover is
        /// reported, not checked.
        fn quote_open_buy_long(
            netuid: NetUid,
            lifted_tao: u64,
            collateral_alpha: u64,
        ) -> Result<BuyLongOpenQuote, DispatchError>;
        /// What `close_buy_long(netuid)` by `coldkey` would do now, or the error it would
        /// fail with.
        fn quote_close_buy_long(
            coldkey: AccountId,
            netuid: NetUid,
        ) -> Result<BuyLongCloseQuote, DispatchError>;
    }
}
