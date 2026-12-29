//! Read-only views of the hub for clients.

use alloc::vec::Vec;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{
    GammaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{BasketId, BridgeId, ChainLimits, Direction, OriginChain},
};

use sp_core::{H160, H256};

use crate::{Destination, NativeAsset, SpokeAsset, transport::Relayable};

sp_api::decl_runtime_apis! {
    pub trait RailsApi<AccountId> where AccountId: codec::Codec {
        /// What an order of `amount` of `source` from the spoke of `bridge` would deliver
        /// to `destination` now, or why the hub would refund or drop it.
        fn quote_order(
            bridge: BridgeId,
            source: SpokeAsset,
            amount: u64,
            destination: Destination<AccountId>,
        ) -> Result<u64, DispatchError>;

        /// What `who` paying `amount` of its `source` through `Rails.bridge_out` would
        /// deliver to `destination` on the spoke of `bridge` now, or why the call would fail.
        fn quote_bridge_out(
            who: AccountId,
            bridge: BridgeId,
            source: NativeAsset,
            amount: u64,
            destination: Destination<AccountId>,
        ) -> Result<u64, DispatchError>;

        /// The alpha that one share of the vault of `netuid` is worth now, times 1e18.
        /// `None` if the subnet has no market or its market only winds down.
        fn alpha_rate(netuid: NetUid) -> Option<u128>;

        /// The messages to the portal of `bridge` that have the threshold of signatures
        /// and wait for delivery: what a relayer passes to `Mailbox.process`.
        fn relayable(bridge: BridgeId) -> Vec<Relayable>;

        /// The hub's domain and sender in Hyperlane's messages, and the identifier of its
        /// merkle tree in a checkpoint.
        fn hub_identity() -> (u32, H256, H256);

        /// The bridge validators now: the epoch, their addresses and the threshold.
        fn bridge_authorities() -> (u32, Vec<H160>, u32);

        /// The limits on what the bridges of `chain` carry, in dollars with 9 decimals,
        /// and their version: how often the admin changed them. A portal should have the
        /// limits of this version.
        fn bridge_limits(chain: OriginChain) -> (ChainLimits, u64);

        /// What the hourly rate of `chain`, or with `netuid` that of the subnet on the
        /// chain, admits in `direction` now, in dollars with 9 decimals.
        fn bridge_limit_available(
            chain: OriginChain,
            netuid: Option<NetUid>,
            direction: Direction,
        ) -> TusdBalance;

        /// The stablecoin that the portals of `chain` hold for the hub, in dollars with 9
        /// decimals: what the chain's escrow cap bounds.
        fn chain_escrow(chain: OriginChain) -> TusdBalance;

        /// The gamma of `netuid` in escrow behind wrapped gamma on `chain`. Reserved for
        /// lock-and-mint: nothing is in escrow in this version.
        fn bridge_escrow(netuid: NetUid, chain: OriginChain) -> GammaBalance;

        /// The TAO that one share of the validator basket `basket` is worth now, times
        /// 1e18. `None` if there is no such basket.
        fn basket_rate(basket: BasketId) -> Option<u128>;

        /// What each validator of `basket` holds for it, in TAO staked on root.
        fn basket_stakes(basket: BasketId) -> Vec<(AccountId, TaoBalance)>;

        /// The TAO in the account of `basket` that is not staked and counts for the
        /// basket: a sale pays from it first, and a rebalance stakes it.
        fn basket_idle(basket: BasketId) -> TaoBalance;

        /// What the hourly rate of `basket` on `chain` admits in `direction` now, in
        /// dollars with 9 decimals.
        /// The alpha tokens listed on `bridge`, with what their markets take.
        fn markets(bridge: BridgeId) -> Vec<crate::MarketView>;

        /// The validator baskets, as a client of `bridge` shows them: name, symbol, the
        /// token on the bridge's spoke, cap, what each holds, what a share is worth,
        /// whether it takes orders, and its validators with the names of their on-chain
        /// identities.
        fn baskets(bridge: BridgeId) -> Vec<crate::BasketView<AccountId>>;

        /// The TAO vault behind canonical TAO: what its shares divide, the shares of all
        /// bridges, and what one share is worth times 1e18.
        fn tao_vault() -> (TaoBalance, u64, u128);

        fn basket_limit_available(
            chain: OriginChain,
            basket: BasketId,
            direction: Direction,
        ) -> TusdBalance;
    }
}
