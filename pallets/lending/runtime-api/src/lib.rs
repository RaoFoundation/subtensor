//! Read-only runtime API of the lending pallet. The view types are the pallet's own
//! (`pallet_lending::views`); nothing here writes state.

#![cfg_attr(not(feature = "std"), no_std)]

use codec::Codec;
use pallet_lending::views::{CloseQuote, MarketView, OpenQuote, ParamsView, PositionView};
use sp_runtime::DispatchError;
use sp_std::vec::Vec;
use subtensor_runtime_common::NetUid;

sp_api::decl_runtime_apis! {
    pub trait LendingRuntimeApi<AccountId, BlockNumber>
    where
        AccountId: Codec,
        BlockNumber: Codec,
    {
        /// The shorting switch, the live parameter groups, a pending lending group and the
        /// work budgets in force.
        fn params() -> ParamsView<BlockNumber>;
        /// The pool, the slow price, the books, the open-interest cap room, the staker yield
        /// and the base rate of `netuid`; `None` for a subnet that does not exist.
        fn market(netuid: NetUid) -> Option<MarketView>;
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
    }
}
