//! The orders the hub settles and the messages it answers with.
//!
//! Every enum is append-only: a variant keeps its codec index for ever.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{BoundedVec, pallet_prelude::*};
use scale_info::TypeInfo;
use sp_core::{ConstU32, H160};
use sp_runtime::{DispatchError, Permill};
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{
    AlphaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{BasketId, BridgeId, ChainLimits},
};

/// The longest name of a token on a spoke, in bytes.
pub const MAX_TOKEN_NAME: u32 = 64;
/// The longest symbol of a token on a spoke, in bytes. Wallets show at most eleven characters.
pub const MAX_TOKEN_SYMBOL: u32 = 11;

/// The name of a token on a spoke.
pub type TokenName = BoundedVec<u8, ConstU32<MAX_TOKEN_NAME>>;
/// The symbol of a token on a spoke.
pub type TokenSymbol = BoundedVec<u8, ConstU32<MAX_TOKEN_SYMBOL>>;

/// An asset that a spoke holds for the hub: what an order pays with, and what a credit pays.
/// All amounts have 9 decimals on the hub, whatever the token has on its chain.
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum SpokeAsset {
    /// The stablecoin that the spoke's vault locks. The hub mints tUSD against it.
    #[codec(index = 0)]
    Stable,
    /// Canonical TAO: minted on the spoke one for one against TAO in the hub's reserve.
    #[codec(index = 1)]
    Tao,
    /// The alpha token of a subnet: shares of the hub's vault of that subnet's staked alpha.
    #[codec(index = 2)]
    Alpha(NetUid),
    /// The token of a validator basket: shares of the TAO that the basket has staked on
    /// root at its validators.
    #[codec(index = 3)]
    Basket(BasketId),
}

/// What an order asks for, and who receives it.
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum Destination<AccountId> {
    /// The stablecoin, released by the vault of the order's spoke.
    #[codec(index = 0)]
    Stable { to: H160 },
    /// Canonical TAO, minted on the order's spoke.
    #[codec(index = 1)]
    Tao { to: H160 },
    /// The alpha token of `netuid`, minted on the order's spoke.
    #[codec(index = 2)]
    Alpha { netuid: NetUid, to: H160 },
    /// Service credits: gamma of `netuid` burned at `service` for `beneficiary`. One way:
    /// the credit belongs to that address at that service and is never redeemed.
    #[codec(index = 3)]
    Credits {
        netuid: NetUid,
        service: AccountId,
        beneficiary: H160,
    },
    /// tUSD, at an account on Bittensor.
    #[codec(index = 4)]
    NativeTusd { to: AccountId },
    /// TAO, at an account on Bittensor.
    #[codec(index = 5)]
    NativeTao { to: AccountId },
    /// The token of the validator basket `basket`, minted on the order's spoke.
    #[codec(index = 6)]
    Basket { basket: BasketId, to: H160 },
}

/// An order from a spoke: its portal has locked or burned `amount` of `source` for `payer`.
#[freeze_struct("a3769629fe6df95f")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Order<AccountId> {
    /// The portal's sequence number of the order. The hub settles them in sequence.
    pub nonce: u64,
    /// The account on the spoke that paid. A refund goes back to it.
    pub payer: H160,
    /// What the portal locked (the stablecoin) or burned (a canonical token).
    pub source: SpokeAsset,
    /// How much of it, with 9 decimals.
    pub amount: u64,
    /// What the payer wants for it.
    pub destination: Destination<AccountId>,
    /// The least of the destination asset the payer accepts. Less is refunded.
    pub min_out: u64,
    /// Unix time in seconds after which the order is refunded instead of settled.
    pub deadline: u64,
}

/// An asset on Bittensor that an account pays a bridge order with.
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum NativeAsset {
    #[codec(index = 0)]
    Tusd,
    #[codec(index = 1)]
    Tao,
}

/// How the hub disposed of an order.
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum Outcome {
    /// Settled: the payer received `amount_out` of the destination asset.
    #[codec(index = 0)]
    Settled { amount_out: u64 },
    /// Not settled, for the reason in `error`. The spoke returns to the payer what it took.
    #[codec(index = 1)]
    Refunded { error: DispatchError },
    /// Dropped: the spoke claims to have burned more than the hub ever let it mint. Nothing
    /// is returned, because nothing the hub issued was taken.
    #[codec(index = 2)]
    Rejected { error: DispatchError },
    /// Passed over by the admin origin without being read.
    #[codec(index = 3)]
    Skipped,
}

/// What became of an order, and when.
#[freeze_struct("671a31c2aed840bb")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Receipt {
    /// The block the order was disposed of in.
    pub block: u32,
    pub outcome: Outcome,
}

/// What the hub tells a spoke to do.
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum Message {
    /// Pay `amount` of `asset` to `to`: release the stablecoin or mint the token.
    #[codec(index = 0)]
    Credit {
        asset: SpokeAsset,
        to: H160,
        /// With 9 decimals.
        amount: u64,
        /// The order of this spoke that the credit answers, if one does.
        order: Option<u64>,
        /// Whether the credit returns what `order` took, rather than paying what it bought.
        refund: bool,
        /// For an alpha token: the alpha one share is worth now, times 1e18. Zero otherwise.
        rate: u128,
        /// The order limit of the bridge when the hub queued this payment: the portal may
        /// send the orders whose nonce is below it. A total, not a number of new orders.
        order_limit: u64,
    },
    /// Create the alpha token of `netuid` at address `token`, with the name and symbol the
    /// hub derived from the subnet's identity on chain.
    #[codec(index = 1)]
    RegisterToken {
        netuid: NetUid,
        token: H160,
        name: TokenName,
        symbol: TokenSymbol,
    },
    /// Send the orders whose nonce is below `limit`: the hub has set aside what it needs
    /// to answer them. The order limit of the bridge, in a message of its own.
    #[codec(index = 2)]
    OrderLimit { limit: u64 },
    /// Keep these limits: they are the limits of the portal's chain on the hub. `version`
    /// rises with every change of the chain's limits, so the portal keeps the newest that
    /// it has seen. The portal applies them under a ceiling of its own.
    #[codec(index = 3)]
    Limits { version: u64, limits: ChainLimits },
    /// Keep this hourly rate for `netuid`, or with `None` the rate that the chain's limits
    /// give every subnet. `version` is as in [`Message::Limits`].
    #[codec(index = 4)]
    NetuidLimit {
        version: u64,
        netuid: NetUid,
        hourly: Option<TusdBalance>,
    },
    /// Reserved for lock-and-mint: mint `amount` of the wrapped gamma of `netuid` to `to`,
    /// against gamma that an account locked on the hub. The hub queues no such message,
    /// and a portal refuses it.
    #[codec(index = 5)]
    MintGamma {
        netuid: NetUid,
        to: H160,
        amount: u64,
    },
    /// Create the token of the validator basket `basket`. As [`Message::RegisterToken`].
    #[codec(index = 6)]
    RegisterBasket {
        basket: BasketId,
        token: H160,
        name: TokenName,
        symbol: TokenSymbol,
    },
}

/// A message waiting for the gateway to hand it to the transport.
#[freeze_struct("84b93997a780947d")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Outbound {
    /// The bridge whose portal receives it.
    pub bridge: BridgeId,
    /// The hub's sequence number of the message for that bridge. A portal acts on each once.
    pub nonce: u64,
    pub message: Message,
}

/// A subnet's market: the vault whose shares its alpha token is.
#[freeze_struct("725910e380ee33d3")]
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Market {
    /// Which registration of the netuid the market was opened for. A netuid that is
    /// registered again holds another subnet; this market then only winds down.
    pub generation: u64,
    /// Shares outstanding, on all spokes together.
    pub shares: u64,
    /// The most alpha the vault may hold after a purchase.
    pub cap: AlphaBalance,
}

/// A canonical token on a spoke, as wallets and integrators should know it.
#[freeze_struct("5e3ea321e3864377")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct TokenInfo {
    /// The token contract on the spoke's chain.
    pub address: H160,
    pub name: TokenName,
    pub symbol: TokenSymbol,
}

/// The most validators in one basket: as many as an index hotkey has children.
pub const MAX_BASKET_VALIDATORS: u32 = 8;

/// One validator of a basket, with its weight and its caps.
#[freeze_struct("92cc9115cc122247")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Constituent<AccountId> {
    /// The validator's hotkey on root.
    pub validator: AccountId,
    /// The part of the basket's stake that should be at this validator. The weights of a
    /// basket add up to one. A validator of weight zero is on its way out: purchases
    /// stake nothing there, and a rebalance moves its stake to the others.
    pub weight: Permill,
    /// The largest part of the basket's stake that may be at this validator after a
    /// purchase or a rebalance.
    pub max_share: Permill,
    /// The most TAO that the basket may have at this validator after a purchase or a
    /// rebalance.
    pub max_stake: TaoBalance,
}

/// The validators of a basket.
pub type Constituents<AccountId> =
    BoundedVec<Constituent<AccountId>, ConstU32<MAX_BASKET_VALIDATORS>>;

/// A validator basket: TAO staked on root at a weighted set of validators, and the shares
/// that divide it.
#[freeze_struct("57c1995035c744ab")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct Basket<AccountId> {
    /// The name and the symbol of the basket's token on every spoke.
    pub name: TokenName,
    pub symbol: TokenSymbol,
    /// Shares outstanding, on all spokes together.
    pub shares: u64,
    /// The most TAO the basket may have staked after a purchase.
    pub cap: TaoBalance,
    /// The validators, with the weights that are in force.
    pub validators: Constituents<AccountId>,
    /// The block of the last rebalance, or of the opening.
    pub rebalanced_at: u32,
    /// What harvests staked that the shares do not divide yet, as of `locked_at`. It
    /// enters the index evenly over one basket period from then.
    pub locked: TaoBalance,
    /// The block of the last harvest.
    pub locked_at: u32,
    /// What the validators held for the basket when the hub last left it. Stake on root
    /// does not move by itself: if less is there, something outside moved it, and the
    /// basket takes no order until its list names the validators that hold it.
    pub booked: TaoBalance,
}

/// Weights that the admin set for a basket and that are not in force yet.
#[freeze_struct("c216256533ee6cba")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct PendingWeights<AccountId> {
    pub validators: Constituents<AccountId>,
    /// The first block at which a rebalance puts them in force.
    pub effective_at: u32,
}
