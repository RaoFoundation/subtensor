//! The orders the hub settles and the messages it answers with.
//!
//! Every enum is append-only: a variant keeps its codec index for ever.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{BoundedVec, pallet_prelude::*};
use scale_info::TypeInfo;
use sp_core::{ConstU32, H160, H256};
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
    ///
    /// `coin` is the coin to pay in: its place in the vault's list of coins, from one.
    /// Zero, or a number that names no coin, pays in the coin the recipient chose there.
    #[codec(index = 0)]
    Stable { to: H160, coin: u16 },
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
    /// The interest that the savings of the spoke's vault earned, which its portal sends
    /// as its own order: minted as tUSD into the protocol's liquidity in the pool
    /// (`pallet_liquidity_book::Pallet::add_protocol_tusd`). Only the portal is its payer.
    #[codec(index = 7)]
    Interest,
}

/// An order from a spoke: its portal has locked or burned `amount` of `source` for `payer`.
#[freeze_struct("e41ab94abd1d39a8")]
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
    /// For a deposit of the stablecoin: the coin it paid in, as in [`Destination::Stable`].
    /// A refund pays in it. Zero otherwise.
    pub coin: u16,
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
        /// For the stablecoin: the coin to pay in, as in [`Destination::Stable`]. Zero
        /// otherwise.
        coin: u16,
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
    /// A new set of bridge validators and the number of them whose signatures a message
    /// needs. The portal's security module checks the messages after this one against
    /// it; this message and those before it are checked against the set that signed them.
    #[codec(index = 7)]
    ValidatorSet {
        /// How often the set changed: one more each time.
        epoch: u32,
        /// The validators' addresses: the Ethereum addresses of their bridge keys.
        validators: BoundedVec<H160, ConstU32<MAX_AUTHORITIES>>,
        /// How many of them must sign a message.
        threshold: u32,
    },
    /// Starts the portal: until it receives this, it takes no order.
    #[codec(index = 8)]
    Start,
    /// Give the alpha token of `netuid` this name: the subnet published a new one. The
    /// symbol stays.
    #[codec(index = 9)]
    RenameToken { netuid: NetUid, name: TokenName },
    /// What the vault behind `asset` holds and the shares of all bridges that divide it:
    /// the spoke's token keeps them, and a share is worth `stake / shares`. The holders'
    /// balances do not change (lazy accounting).
    #[codec(index = 10)]
    Totals {
        entries: BoundedVec<TotalsEntry, ConstU32<MAX_TOTALS_ENTRIES>>,
    },
    /// The validators of `basket` and their weights, in force from now: what the token
    /// stands for, for explorers. The portal only tells it in an event.
    #[codec(index = 11)]
    BasketComposition {
        basket: BasketId,
        validators: BoundedVec<(H256, Permill), ConstU32<MAX_BASKET_VALIDATORS>>,
    },
}

/// The most tokens whose totals one message carries.
pub const MAX_TOTALS_ENTRIES: u32 = 64;

/// What the vault behind the token of `asset` holds, and the shares of all bridges that
/// divide it.
#[freeze_struct("4615bea09de1bf62")]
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
pub struct TotalsEntry {
    pub asset: SpokeAsset,
    pub stake: u128,
    pub shares: u128,
}

/// When the hub sends a token's totals: once `period` blocks have passed since it last
/// did and what a share is worth has changed, or as soon as that changed by `change`.
#[freeze_struct("98acc6808d08c9b1")]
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
pub struct TotalsPolicy {
    pub period: u32,
    pub change: Permill,
}

impl Default for TotalsPolicy {
    /// 361 blocks, some 72 minutes, or a change of 1%.
    fn default() -> Self {
        Self {
            period: 361,
            change: Permill::from_percent(1),
        }
    }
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

/// The most validators in one basket.
pub const MAX_BASKET_VALIDATORS: u32 = 8;

/// The most bridges that the hub sends the totals of the TAO vault after a harvest.
pub const MAX_TAO_BRIDGES: u32 = 16;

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
    /// basket takes no order until the walk of the baskets follows it.
    pub booked: TaoBalance,
}

/// The most bridge validators in one set.
pub const MAX_AUTHORITIES: u32 = 32;

/// The longest order that a portal sends: twelve ABI words.
pub const MAX_ORDER_BODY: u32 = 384;

/// The body of an order as its portal encoded it.
pub type OrderBody = BoundedVec<u8, ConstU32<MAX_ORDER_BODY>>;

/// The bridge validators: the Ethereum addresses of their bridge keys.
pub type Authorities = BoundedVec<H160, ConstU32<MAX_AUTHORITIES>>;

/// The validators that did something, by the Ethereum address of their bridge key. Not
/// by their place in the set: a removal moves the places of those after it, and a vote
/// kept by place would then count for another validator. Only the votes of validators in
/// the set in force count.
pub type Voters = BoundedVec<H160, ConstU32<MAX_AUTHORITIES>>;

/// A set of bridge validators and how many of them must agree.
#[freeze_struct("a833fbc07188cd46")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct AuthoritySet {
    pub validators: Authorities,
    pub threshold: u32,
}

/// Which bridges a start applies to.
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
pub enum StartTarget {
    /// Every bridge that the hub knows.
    #[codec(index = 0)]
    All,
    /// The bridges of one chain.
    #[codec(index = 1)]
    Chain(subtensor_runtime_common::rails::OriginChain),
    /// One bridge.
    #[codec(index = 2)]
    Bridge(BridgeId),
}

/// How long a bridge validator waits on a chain before it takes what happened there as
/// done: a reorganization of that chain must not undo it.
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
pub enum Confirmations {
    /// This many blocks on top of the block.
    #[codec(index = 0)]
    Blocks(u32),
    /// The chain's own finality: the block is at or below its `finalized` block.
    #[codec(index = 1)]
    Finalized,
}

impl Default for Confirmations {
    fn default() -> Self {
        Self::Blocks(10)
    }
}

/// What a bridge validator attests in a transaction to the hub.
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
pub enum Attestation {
    /// The portal of `bridge` sent order `nonce` with this body, and enough blocks
    /// confirm it.
    #[codec(index = 0)]
    Order {
        bridge: BridgeId,
        nonce: u64,
        body: OrderBody,
    },
    /// The validator's signature of the checkpoint of message `nonce` to `bridge`, in
    /// Hyperlane's form: `r`, `s` and `v`.
    #[codec(index = 1)]
    Signature {
        bridge: BridgeId,
        nonce: u64,
        signature: [u8; 65],
    },
    /// Message `nonce` was delivered to the portal of `bridge`, and enough blocks confirm
    /// it.
    #[codec(index = 2)]
    Delivered { bridge: BridgeId, nonce: u64 },
}

impl Attestation {
    /// The bridge and the nonce that the attestation is about.
    pub fn subject(&self) -> (BridgeId, u64) {
        match self {
            Self::Order { bridge, nonce, .. }
            | Self::Signature { bridge, nonce, .. }
            | Self::Delivered { bridge, nonce } => (*bridge, *nonce),
        }
    }

    /// A number for the kind of the attestation.
    pub fn kind(&self) -> u8 {
        match self {
            Self::Order { .. } => 0,
            Self::Signature { .. } => 1,
            Self::Delivered { .. } => 2,
        }
    }
}

/// The length of an ML-DSA-65 public key (FIPS 204).
pub const MLDSA65_PUBLIC_KEY_LEN: usize = 1952;
/// The length of an ML-DSA-65 signature (FIPS 204).
pub const MLDSA65_SIGNATURE_LEN: usize = 3309;

/// The post-quantum key of a bridge validator: an ML-DSA-65 public key.
pub type PqKey = [u8; MLDSA65_PUBLIC_KEY_LEN];

/// An ML-DSA-65 signature. A vector, not an array: the metadata keeps fixed arrays at
/// most 2048 long for older clients. One of another length does not verify.
pub type PqSignature = BoundedVec<u8, ConstU32<{ MLDSA65_SIGNATURE_LEN as u32 }>>;

/// What proves that a bridge validator made an attestation to the hub.
///
/// The hub knows each validator by the Ethereum address of its bridge key, which the
/// spokes know it by too. A validator may also have a post-quantum key at the hub
/// ([`crate::PqKeys`]). Which proofs the hub takes is the [`AttestationPolicy`].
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
pub enum AttestationProof {
    /// A secp256k1 signature of the bridge key, `r`, `s` and `v`, of
    /// [`crate::transport::attestation_digest`].
    #[codec(index = 0)]
    Secp256k1([u8; 65]),
    /// An ML-DSA-65 signature of [`crate::transport::pq_attestation_message`] by the
    /// post-quantum key of `validator`.
    #[codec(index = 1)]
    MlDsa65 {
        validator: H160,
        signature: PqSignature,
    },
    /// Both: the secp256k1 signature names the validator, and its post-quantum key signs
    /// too. A forger then needs to break both schemes.
    #[codec(index = 2)]
    Hybrid { secp: [u8; 65], pq: PqSignature },
}

/// Which proofs of attestation the hub takes.
///
/// The path to post-quantum attestations: validators register their keys while the hub
/// takes secp256k1 alone; the admin then asks for both; at last for the post-quantum
/// signature alone. The checkpoint signatures that the hub keeps for the spokes stay
/// secp256k1 for as long as the security modules of the portals verify secp256k1:
/// that part changes with the spokes, not here.
#[derive(
    Clone,
    Copy,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub enum AttestationPolicy {
    /// A secp256k1 signature; a hybrid proof passes too, if both of its signatures do.
    #[default]
    #[codec(index = 0)]
    SecpOnly,
    /// Hybrid proofs only.
    #[codec(index = 1)]
    Hybrid,
    /// An ML-DSA-65 signature; a hybrid proof passes too, if both of its signatures do.
    #[codec(index = 2)]
    PqOnly,
}

/// A message of the hub that has not been delivered yet, as Hyperlane carries it.
#[freeze_struct("7c5390aca5453a46")]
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
pub struct OutboundRecord {
    /// What the message tells the portal.
    pub message: Message,
    /// The set of bridge validators that signs it.
    pub epoch: u32,
    /// Its leaf in the hub's merkle tree: the index of its checkpoint.
    pub leaf: u32,
    /// The root of the tree with its leaf in it: the root of its checkpoint.
    pub root: sp_core::H256,
    /// The Hyperlane id of the message: the hash of its bytes.
    pub id: sp_core::H256,
    /// The block that queued it. A validator signs it once that block is final.
    pub queued_at: u32,
}

/// The hub's merkle tree of its messages, as Hyperlane's `MerkleTreeHook` keeps it.
#[freeze_struct("a9d919ae69478a5e")]
#[derive(
    Clone,
    Decode,
    DecodeWithMemTracking,
    Default,
    Encode,
    Eq,
    MaxEncodedLen,
    PartialEq,
    RuntimeDebug,
    TypeInfo,
)]
pub struct MerkleTree {
    pub branch: [sp_core::H256; 32],
    pub count: u32,
}

/// The rules by which the hub opens the markets of subnets and lists their tokens by
/// itself ([`crate::markets`]).
#[freeze_struct("b3d069fb50b50187")]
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
pub struct MarketRules {
    /// Whether the hub opens and lists markets by itself, and holds the purchases of a
    /// subnet whose pool is too thin. Off: only the admin opens and lists.
    pub automatic: bool,
    /// The least age of a subnet, in blocks.
    pub min_age: u64,
    /// The least TAO in a subnet's pool. Below it a market takes sales only.
    pub min_pool_tao: TaoBalance,
    /// The cap of a market that the hub opens: this share of the alpha in the subnet's
    /// pool when the market opens.
    pub cap_share: Permill,
    /// The most messages that the hub queues for the markets in one block, on all bridges
    /// together: listings and new names.
    pub per_block: u32,
}

impl Default for MarketRules {
    /// Seven days of 12-second blocks, 1,000 TAO, a cap of a fifth of the pool's alpha,
    /// two messages a block.
    fn default() -> Self {
        Self {
            automatic: true,
            min_age: 7 * 7_200,
            min_pool_tao: TaoBalance::from(1_000_000_000_000u64),
            cap_share: Permill::from_percent(20),
            per_block: 2,
        }
    }
}

/// The rules by which the hub opens a basket for each validator registered on root and
/// lists it on the bridges by itself ([`crate::validator_baskets`]).
#[freeze_struct("ba26c04a09485c88")]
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
pub struct BasketRules {
    /// Whether the hub opens and lists baskets by itself. Off: it opens none and lists
    /// none; the baskets it opened keep their tokens and take orders.
    pub automatic: bool,
    /// The cap of a basket that the hub opens: the most TAO it may hold.
    pub cap: TaoBalance,
    /// The most messages that the hub queues for the baskets in one block, on all
    /// bridges together.
    pub per_block: u32,
}

impl Default for BasketRules {
    /// On, a cap of 100,000 TAO, two messages a block.
    fn default() -> Self {
        Self {
            automatic: true,
            cap: TaoBalance::from(100_000_000_000_000u64),
            per_block: 2,
        }
    }
}

#[derive(
    Clone, Copy, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, RuntimeDebug, TypeInfo,
)]
pub enum MarketStatus {
    /// Purchases and sales.
    Open,
    /// Only sales: the subnet's pool is too thin, or the admin blocked the subnet.
    SalesOnly,
    /// The subnet is gone or was registered again: holders sell what the vault has left.
    WindingDown,
}

/// One validator of a basket, for clients ([`crate::runtime_api`]).
#[derive(Clone, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, RuntimeDebug, TypeInfo)]
pub struct BasketValidatorView<AccountId> {
    pub validator: AccountId,
    /// The name in the on-chain identity of the validator's owner; empty if it has none.
    pub name: Vec<u8>,
    pub weight: Permill,
    /// What the basket has staked at the validator.
    pub staked: TaoBalance,
}

/// Whether a basket takes orders on a bridge.
#[derive(
    Clone, Copy, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, RuntimeDebug, TypeInfo,
)]
pub enum BasketStatus {
    /// Its token is on the bridge's spoke, and it takes purchases and sales.
    Open,
    /// It holds as much as its cap: it takes only sales.
    Full,
    /// Its validators hold less than the hub left there: it takes no order until the
    /// walk of the baskets follows its validator to the hotkey that holds the stake.
    Impaired,
    /// Its token is not on the bridge's spoke.
    NotListed,
    /// It takes only sales: its validator left root or is on the blocklist, or it is a
    /// basket of several validators that the admin opened before the hub opened them.
    SalesOnly,
}

/// A validator basket, for clients ([`crate::runtime_api`]).
#[derive(Clone, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, RuntimeDebug, TypeInfo)]
pub struct BasketView<AccountId> {
    pub basket: BasketId,
    pub name: TokenName,
    pub symbol: TokenSymbol,
    /// The basket's token on the bridge's spoke, if it is there.
    pub token: Option<H160>,
    /// The most TAO the basket may hold.
    pub cap: TaoBalance,
    /// What it holds: staked and idle.
    pub held: TaoBalance,
    /// The TAO one share is worth, times 1e18.
    pub rate: u128,
    pub status: BasketStatus,
    pub validators: Vec<BasketValidatorView<AccountId>>,
}

/// A subnet's alpha token on a bridge, for clients ([`crate::runtime_api`]).
#[derive(Clone, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, RuntimeDebug, TypeInfo)]
pub struct MarketView {
    /// The id that the spokes know the market by: the netuid of the subnet's first
    /// market, or an id of its own for a later registration of the netuid.
    pub netuid: NetUid,
    pub token: TokenInfo,
    pub status: MarketStatus,
    /// The netuid of the subnet that the market was opened for.
    pub subnet: NetUid,
}

/// The most payers that one call puts on the beta allowlist or takes off it.
pub const MAX_BETA_PAYERS: u32 = 256;
