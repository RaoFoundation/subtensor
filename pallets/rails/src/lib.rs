//! # Rails
//!
//! The hub of the canonical rails. Portals on other chains ("spokes") lock a stablecoin or
//! burn a canonical token and send an [`Order`]; the hub settles it along the one route
//!
//! ```text
//! stablecoin <-> tUSD <-> TAO <-> subnet alpha -> service credits
//! ```
//!
//! and answers with a [`Message`] that tells the spoke what to pay out. A dollar reaches
//! alpha only through TAO, and TAO only through the canonical pool.
//!
//! ## What an order can buy
//!
//! - **Canonical TAO** on the spoke, backed one for one by TAO in [`Pallet::reserve_account`].
//! - **A subnet's alpha token** on the spoke: shares of that subnet's vault, which stakes at
//!   the subnet's index hotkey. A share is worth more alpha as the stake earns; the number
//!   of tokens never changes (see [`router`]).
//! - **Service credits**: the alpha is burned and its gamma spent at a service for an
//!   address, at once. Nothing is left to redeem.
//! - **The stablecoin back**, by selling a canonical token.
//! - **TAO or tUSD at an account on Bittensor.**
//!
//! Accounts on Bittensor pay with TAO or tUSD through [`Pallet::bridge_out`].
//!
//! ## How an order is settled
//!
//! The gateway contract on Bittensor's EVM is the only caller of [`Pallet::execute`]. It
//! is called by the transport after the transport's security module accepted a message
//! from a portal. The hub then:
//!
//! 1. finds the bridge of the portal, and refuses a portal it does not know;
//! 2. takes the order only if its nonce is the next of that bridge: each order settles
//!    once, in sequence;
//! 3. runs the route in a storage layer. If any step fails (slippage, a cap, a deadline, a
//!    closed market), everything is rolled back and the spoke is told to return to the
//!    payer exactly what it took;
//! 4. records a [`Receipt`].
//!
//! Only a message that cannot be taken at all makes `execute` fail: then the transport
//! tries again later, and what the payer locked stays locked on the spoke.
//!
//! ## How an answer leaves, and who pays for it
//!
//! The hub cannot call a contract. It puts each message for a spoke in that bridge's
//! queue ([`Outbox`]). Settling an order and handing over its answer are two steps: the
//! gateway takes messages out when anyone asks it to, and hands them to the transport.
//! So nothing that happens on the way out can undo an order.
//!
//! Each bridge has its own queue, and the gateway takes its messages in order. A message
//! that cannot leave now, because the transport charges more for it than is paid, is
//! deferred ([`Pallet::defer_outbound`]): it leaves the line and stays in the hub, with
//! its reserve. Anyone can have the gateway send it later, and the messages behind it go
//! on. The spoke takes the hub's messages in any order.
//!
//! A deferred message takes no place in the queue ([`Config::MaxOutbox`]). It holds its
//! reserve, as every message does that has not left, and that bounds their number.
//!
//! A message that the gateway cannot hand over, because the transport refuses it, stays
//! at the head of its queue. When it has been there for [`Config::StaleAfter`] blocks,
//! anyone can defer it, so that the messages behind it do not wait for it for ever.
//!
//! ## Order slots: what a spoke may send
//!
//! A spoke must not take a payer's funds for an order that the hub cannot answer. So the
//! hub tells the portal of each bridge how far its orders may go: the bridge's order
//! limit ([`OrderLimit`]). The portal sends the orders whose nonce is below the limit,
//! and no other. Each order below the limit that the hub has not taken yet is an order
//! slot that is out ([`Pallet::order_slots`]). A slot is the hub's promise to answer one
//! order: the hub has set aside a place in the bridge's queue and a reserve in the
//! bridge's account for that answer.
//!
//! The limit goes to the portal with the hub's messages. Each payment that the hub queues
//! for a portal first raises the limit, as far as [`MaxOrderSlots`], the queue and the
//! account have room, and takes the limit along. The limit is a total, not a number of
//! new slots, and the hub never lowers it. The portal keeps the highest limit that it
//! has seen. So a message that is late, deferred or never carried out costs the portal
//! nothing: the next message says the same or more, and no slot counts twice. When a
//! portal is short of slots and no payment is on its way, anyone can have the hub send
//! the limit in a message of its own ([`Pallet::grant_slots`]), and pays for that
//! message.
//!
//! So every order that a portal sends has its answer paid for, whether the hub settles
//! the order or refunds it. If the hub's messages do not leave, or nobody pays into the
//! bridge's account, the portal runs out of slots and takes no more orders. Its payers
//! keep their funds.
//!
//! The transport charges the gateway for each message. The TAO for that is the hub's, not
//! the gateway's. Each bridge has an account ([`Pallet::message_account`]) that anyone
//! fills ([`Pallet::fund_messages`]), and the messages to a bridge's spoke are paid for
//! from its account alone:
//!
//! - The admin sets two amounts for the bridge. The reserve ([`MessageReserve`]) is what
//!   the hub sets aside for each message. The ceiling ([`MessageCeiling`]) is the most it
//!   pays for one. Until they are set the bridge takes no order. The reserve is never
//!   zero: it is what bounds the messages that have not left.
//! - The account always holds the reserve for every message of the bridge that has not
//!   left: in line or deferred. The hub queues a message only if that still holds with
//!   the new message. With less, the hub does not take the bridge's next order: it stays
//!   with the transport.
//! - An account that pays through [`Pallet::bridge_out`] first pays the reserve into the
//!   bridge's account itself.
//! - An account that has the hub send the order limit alone ([`Pallet::grant_slots`])
//!   first pays the ceiling into the bridge's account: no payment stands behind that
//!   message, so it brings the most that it can cost.
//! - When the gateway takes a message out, it says what the transport charges for it. The
//!   hub moves that much from the bridge's account to the gateway
//!   ([`Pallet::ack_outbound`]), which pays the transport in the same transaction. Up to
//!   the reserve, the message has its own TAO. Above the reserve and up to the ceiling,
//!   the hub pays from what the account holds beyond the reserves of the waiting
//!   messages: never from the reserve of another message. What the transport charges
//!   beyond that is for whoever asks the gateway to send the message.
//!
//! So a message that the hub queued can always leave at a charge up to the reserve,
//! whatever the messages before it cost, and messages that a higher charge defers leave
//! as soon as the account holds enough to spare. The gateway holds no TAO between
//! transactions, and the messages of one bridge never use what was paid in for another.
//!
//! ## Limits: what the bridges of a chain may carry
//!
//! Each chain has limits in dollars ([`BridgeLimits`]), and the bridges of the chain share
//! them. The admin sets them ([`Pallet::set_bridge_limits`]). A chain that has none yet
//! has the tight ones of [`ChainLimits::PHASE_ONE`].
//!
//! - **The escrow cap.** The most of the stablecoin that the chain's portals may hold for
//!   the hub: what their bridges have outstanding in tUSD. A deposit that would raise it
//!   above the cap is refunded.
//! - **The least of one deposit.** The protocol pays to carry a deposit and its answer:
//!   the payer pays nothing but the stablecoin. So a deposit must be worth carrying, and
//!   a smaller one is refunded. The portal refuses it first, before it takes the funds.
//! - **The limit of one message.** No message carries more.
//! - **The hourly rate of the chain**, one window for each direction
//!   ([`ChainWindows`]), and **the hourly rate of each subnet** on the chain, likewise
//!   ([`NetuidWindows`]). A subnet has the rate that the chain's limits give every subnet,
//!   or one of its own ([`NetuidLimits`]). A window refills evenly over
//!   [`Config::LimitPeriod`] blocks, one hour.
//!
//! The hub counts every message that carries value, in dollars: tUSD at its face, and TAO
//! at the higher of the pool's price over time and the oracle's price. An order is counted
//! once, when what it pays with has become tUSD or TAO in the hub account:
//!
//! - against the limit of one message;
//! - against the windows of the way in: the chain's, and those of the subnets that the
//!   order names (the subnet whose token it sells, and the subnet whose token or credits
//!   it buys);
//! - if the hub answers it with a payment on the spoke, against the same windows of the
//!   way out.
//!
//! An order that does not fit is refunded in full, as every order that the hub cannot
//! settle. A refund returns what the order brought, and is not counted again. A payment
//! from Bittensor ([`Pallet::bridge_out`]) is counted against the limit of one message
//! and the windows of the way out, and fails as a whole if it does not fit.
//!
//! A lower limit holds from the block that sets it. Each portal keeps a copy, so that it
//! can refuse a deposit before it takes the funds: a change of the limits queues a message
//! for every portal of the chain ([`Message::Limits`], [`Message::NetuidLimit`]). The
//! messages carry a version that only rises ([`LimitsVersion`]), and a portal keeps the
//! newest. Anyone can have the hub send a portal its limits again
//! ([`Pallet::send_bridge_limits`]). The hub's limits are the ones that count: a portal
//! applies them under a ceiling of its own, and knows the dollar value of the stablecoin
//! only.
//!
//! ## Reserved for lock-and-mint
//!
//! Wrapped gamma (gamma that an account locks on the hub, minted one for one on another
//! chain) is not in this version. Three places are kept for it, so that it can come later
//! without a breaking change, and nothing uses them now:
//!
//! - [`BridgeEscrow`], the gamma in escrow for each subnet and chain. It holds nothing.
//! - [`Pallet::bridge_lock_gamma`], a call at a fixed index that always fails.
//! - [`Message::MintGamma`], a message that the hub never queues.
//!
//! ## Invariants
//!
//! 1. [`Pallet::reserve_account`] holds at least the sum of [`TaoSupply`].
//! 2. `Markets(n).shares` equals the sum of `AlphaSupply(n, ·)`.
//! 3. The hub tells a spoke to mint a canonical token only when it added as much to that
//!    spoke's supply, and takes a burned token only up to that supply.
//! 4. An order nonce is settled at most once, and a message nonce is issued at most once.
//! 5. The account of a bridge holds, on top of the existential deposit, at least the
//!    bridge's reserve for each message of the bridge that has not left and for each of
//!    its order slots that are out. TAO leaves that account only when a message of the
//!    bridge leaves the hub: what the gateway says the transport charges, at most the
//!    bridge's ceiling.
//! 6. A message leaves the hub only when the gateway takes it to hand it to the
//!    transport. A deferred message stays in [`Outbox`], and [`Deferred`] counts it.
//! 7. For each order slot that is out, the bridge's queue keeps a place and the bridge's
//!    account holds a reserve, on top of those of the messages that have not left.
//! 8. The order limit of a bridge never falls, and no message of the bridge carries a
//!    limit above it. So a portal that keeps the highest limit it has seen holds no slot
//!    that the hub does not count, in whatever order the messages arrive, and however
//!    often a limit is sent.
//! 9. The order slots of a bridge that are out are fewer than the places of its queue.
//!    So an empty queue always has a place for a message of the order limit.
//! 10. The reserve of a bridge is never zero. So every message that has not left, in line
//!     or deferred, has TAO behind it in the bridge's account, and that bounds their
//!     number.
//! 11. An order settles, and a payment from Bittensor leaves, only within the limits of
//!     its chain as they are in that block: the escrow cap and the least of one deposit,
//!     the limit of one message, and the windows of the chain and of the subnets that it
//!     names. A window never admits more than its rate at once, and gives back what it
//!     admitted evenly over one hour.
//! 12. Only the admin changes the limits of a chain. The version of a chain's limits
//!     rises with every change, and no message carries a version above it.
//! 13. No gamma is in escrow, and the hub queues no message that mints wrapped gamma.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod baskets;
#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
pub mod limits;
#[cfg(test)]
mod mock;
pub mod router;
pub mod runtime_api;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_baskets;
#[cfg(test)]
mod tests_limits;
pub mod types;
pub mod weights;

use alloc::vec::Vec;
use frame_support::{
    PalletId,
    dispatch::DispatchErrorWithPostInfo,
    pallet_prelude::*,
    storage::with_storage_layer,
    traits::{
        EnsureOrigin, UnixTime,
        fungible::{Inspect, Mutate},
        tokens::{Fortitude, Preservation},
    },
};
use frame_system::pallet_prelude::*;
use sp_core::{H160, H256};
use sp_runtime::traits::AccountIdConversion;
pub use subtensor_runtime_common::rails::{
    BridgeRecipient, ChainLimits, Direction, Payer, RailsStaking, SubnetStatus,
};
use subtensor_runtime_common::{
    AlphaBalance, GammaBalance, NetUid, TaoBalance, Token, TusdBalance,
    rails::{BasketId, BridgeId, HUB_PALLET_ID, OriginChain, RateWindow, StableAsset},
};

pub use pallet::*;
pub use types::*;
pub use weights::WeightInfo;

/// The currency the hub moves TAO in: the pool's.
pub type CurrencyOf<T> = <T as pallet_canonical_pool::Config>::Currency;

/// The most portals of one chain that the hub serves: each has a bridge of its own. A
/// change of the chain's limits queues a message for each of them.
pub const MAX_CHAIN_PORTALS: u32 = 8;

/// Passes an origin signed by the account in [`Guardian`]. Use it, joined with the admin
/// origin, as the pause origin of this pallet, of the pool and of tUSD.
pub struct EnsureGuardian<T>(PhantomData<T>);

impl<T: Config> EnsureOrigin<T::RuntimeOrigin> for EnsureGuardian<T> {
    type Success = T::AccountId;

    fn try_origin(origin: T::RuntimeOrigin) -> Result<Self::Success, T::RuntimeOrigin> {
        match (origin.clone().into(), Guardian::<T>::get()) {
            (Ok(frame_system::RawOrigin::Signed(who)), Some(guardian)) if who == guardian => {
                Ok(who)
            }
            _ => Err(origin),
        }
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn try_successful_origin() -> Result<T::RuntimeOrigin, ()> {
        Guardian::<T>::get()
            .map(|guardian| frame_system::RawOrigin::Signed(guardian).into())
            .ok_or(())
    }
}

// The FRAME macros expand to `expect` on infallible codec paths.
#[frame_support::pallet]
#[allow(clippy::expect_used)]
pub mod pallet {
    use super::*;

    #[pallet::pallet]
    pub struct Pallet<T>(_);

    #[pallet::config]
    pub trait Config:
        frame_system::Config + pallet_tusd::Config + pallet_canonical_pool::Config
    {
        /// Staking at index hotkeys and spending gamma, over the subtensor pallet.
        type Staking: RailsStaking<Self::AccountId>;

        /// The clock that order deadlines are read against.
        type Time: UnixTime;

        /// Sets the gateway and the guardian, opens markets, sets caps, lifts a pause.
        type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// May pause the hub, and nothing else.
        type PauseOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// Derives the accounts of the hub.
        #[pallet::constant]
        type PalletId: Get<PalletId>;

        /// The places in the queue of one bridge: for the messages that wait in it, and
        /// for the answers to the orders that the bridge's order slots allow. The slots
        /// never take every place ([`MaxOrderSlots`] is below this). Deferred messages do
        /// not count: like every message that has not left, each holds its reserve in the
        /// bridge's account, and that is their bound.
        #[pallet::constant]
        type MaxOutbox: Get<u32>;

        /// How many blocks a message stays at the head of a queue before anyone can
        /// defer it. A message that the gateway can hand over leaves long before that.
        #[pallet::constant]
        type StaleAfter: Get<u32>;

        /// How many receipts the hub keeps for each bridge. Older ones are dropped.
        #[pallet::constant]
        type ReceiptsKept: Get<u64>;

        /// The blocks of one hour: over that many a rate window gives back what it
        /// admitted ([`ChainLimits`]).
        #[pallet::constant]
        type LimitPeriod: Get<u32>;

        /// The blocks of one day. A validator basket is rebalanced at most once in that
        /// many, and what a harvest stakes enters the basket's index evenly over them.
        #[pallet::constant]
        type BasketPeriod: Get<u32>;

        /// How many blocks the weights that the admin sets for a validator basket wait
        /// before a rebalance can put them in force: 48 hours.
        #[pallet::constant]
        type BasketWeightDelay: Get<u32>;

        /// The least TAO that a harvest at a validator of a basket's list must bring.
        ///
        /// A claim of the staking pallet uses up all that the claimant earned at the
        /// validator, and pays nothing for the parts of it that are too small to sell:
        /// those stay in the validator's fund, for its other stakers. The smaller the
        /// claim, the larger that part. Anyone can send a harvest, so the hub takes
        /// none that uses up what a basket earned and brings less than this.
        #[pallet::constant]
        type MinHarvest: Get<TaoBalance>;

        /// Weights of this pallet's calls.
        type WeightInfo: WeightInfo;
    }

    /// The limits of a chain that has none of its own yet.
    #[pallet::type_value]
    pub fn PhaseOneLimits() -> ChainLimits {
        ChainLimits::PHASE_ONE
    }

    /// ITEM --> account | The account of the gateway contract: the only caller of `execute`
    /// and `ack_outbound`.
    #[pallet::storage]
    pub type Gateway<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

    /// ITEM --> account | The account that may pause the rails and nothing else.
    #[pallet::storage]
    pub type Guardian<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

    /// ITEM --> bool | While set, the hub takes no order, queues no message and hands none
    /// to the gateway.
    #[pallet::storage]
    pub type Paused<T> = StorageValue<_, bool, ValueQuery>;

    /// MAP ( bridge ) --> nonce | The next order the hub takes from the bridge.
    #[pallet::storage]
    pub type NextOrder<T> = StorageMap<_, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// DMAP ( bridge, nonce ) --> Receipt | What became of the bridge's recent orders.
    #[pallet::storage]
    pub type Receipts<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, Receipt, OptionQuery>;

    /// MAP ( bridge ) --> nonce | The nonce of the next message to the bridge: the tail of
    /// its queue.
    #[pallet::storage]
    pub type NextMessage<T> = StorageMap<_, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// MAP ( bridge ) --> nonce | The nonce of the bridge's first message that waits in
    /// line: the head of its queue. A message below it that is still in [`Outbox`] is
    /// deferred.
    #[pallet::storage]
    pub type NextOutbound<T> = StorageMap<_, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// DMAP ( bridge, nonce ) --> Message | The messages that have not left: for each
    /// bridge, those in line from the head on, and the deferred ones below the head.
    #[pallet::storage]
    pub type Outbox<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, Message, OptionQuery>;

    /// MAP ( bridge ) --> count | How many of the bridge's messages are deferred: they
    /// left the line and have not left the hub. Each keeps its reserve in the bridge's
    /// account.
    #[pallet::storage]
    pub type Deferred<T> = StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery>;

    /// MAP ( bridge ) --> block | The block at which the message at the head of the
    /// bridge's queue became the head.
    #[pallet::storage]
    pub type HeadSince<T> = StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery>;

    /// MAP ( bridge ) --> nonce | The order limit of the bridge: its portal may send the
    /// orders whose nonce is below it. The hub raises it and never lowers it, and each
    /// payment to the portal takes it along. The orders below the limit that the hub has
    /// not taken yet are the bridge's order slots that are out ([`Pallet::order_slots`]).
    /// For each, the hub keeps a place in the bridge's queue and a reserve in the bridge's
    /// account, so an order that used a slot always has its answer paid for.
    #[pallet::storage]
    pub type OrderLimit<T> = StorageMap<_, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// MAP ( bridge ) --> count | The most order slots of the bridge that are out at one
    /// time, as the admin set it. While it is zero the hub does not raise the bridge's
    /// order limit, and the portal takes no order.
    #[pallet::storage]
    pub type MaxOrderSlots<T> = StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery>;

    /// MAP ( bridge ) --> TAO | What the hub sets aside for each message to the bridge's
    /// spoke, as the admin set it. The bridge's account holds this much for each message
    /// of the bridge that has not left and for each order slot that is out, and an exit
    /// pays it in. Set it above what the transport charges: what a message does not use
    /// stays in the account. While it is not set, the hub takes no order from the bridge
    /// and no payment to it.
    #[pallet::storage]
    pub type MessageReserve<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, OptionQuery>;

    /// MAP ( bridge ) --> TAO | The most the hub pays the transport for one message to the
    /// bridge's spoke, as the admin set it: at least the reserve. What a message costs
    /// above the reserve comes from what the bridge's account holds beyond the reserves
    /// of the messages that have not left and of the order slots that are out.
    #[pallet::storage]
    pub type MessageCeiling<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, ValueQuery>;

    /// DMAP ( bridge, asset ) --> TokenInfo | The canonical tokens: the one registry of
    /// which contract on which chain stands for which asset.
    #[pallet::storage]
    pub type Tokens<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        BridgeId,
        Blake2_128Concat,
        SpokeAsset,
        TokenInfo,
        OptionQuery,
    >;

    /// MAP ( bridge ) --> TAO | Canonical TAO outstanding on the bridge's spoke.
    #[pallet::storage]
    pub type TaoSupply<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, ValueQuery>;

    /// MAP ( bridge ) --> TAO | The most canonical TAO the bridge's spoke may have.
    #[pallet::storage]
    pub type TaoCap<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, ValueQuery>;

    /// MAP ( netuid ) --> Market | The subnets with an alpha token.
    #[pallet::storage]
    pub type Markets<T> = StorageMap<_, Twox64Concat, NetUid, Market, OptionQuery>;

    /// DMAP ( netuid, bridge ) --> shares | Shares of the subnet's vault outstanding on the
    /// bridge's spoke, as its alpha token.
    #[pallet::storage]
    pub type AlphaSupply<T> =
        StorageDoubleMap<_, Twox64Concat, NetUid, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// MAP ( chain ) --> ChainLimits | The limits on what the bridges of the chain carry, in
    /// dollars: the escrow cap, the limit of one message, and the hourly rates of the chain
    /// and of each subnet. A chain that the admin has set none for has the tight ones of
    /// [`ChainLimits::PHASE_ONE`].
    #[pallet::storage]
    pub type BridgeLimits<T> =
        StorageMap<_, Twox64Concat, OriginChain, ChainLimits, ValueQuery, PhaseOneLimits>;

    /// DMAP ( chain, netuid ) --> dollars | The hourly rate of the subnet on the chain, where
    /// the admin gave it one of its own. Every other subnet has the rate in the chain's
    /// limits.
    #[pallet::storage]
    pub type NetuidLimits<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        OriginChain,
        Twox64Concat,
        NetUid,
        TusdBalance,
        OptionQuery,
    >;

    /// MAP ( chain ) --> version | How often the admin changed the limits of the chain. A
    /// message that takes limits to a portal says this number, and a portal keeps the
    /// limits with the highest.
    #[pallet::storage]
    pub type LimitsVersion<T> = StorageMap<_, Twox64Concat, OriginChain, u64, ValueQuery>;

    /// DMAP ( chain, direction ) --> RateWindow | What the messages of the chain's bridges
    /// have used of the chain's hourly rate, for each direction.
    #[pallet::storage]
    pub type ChainWindows<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        OriginChain,
        Twox64Concat,
        Direction,
        RateWindow,
        ValueQuery,
    >;

    /// NMAP ( chain, netuid, direction ) --> RateWindow | What the messages that name the
    /// subnet have used of its hourly rate on the chain, for each direction.
    #[pallet::storage]
    pub type NetuidWindows<T> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, OriginChain>,
            NMapKey<Twox64Concat, NetUid>,
            NMapKey<Twox64Concat, Direction>,
        ),
        RateWindow,
        ValueQuery,
    >;

    /// MAP ( chain ) --> bridges | The bridges of the chain that the hub serves: those whose
    /// reserve for a message the admin has set. They share the chain's limits, and each
    /// has a portal that keeps a copy of them.
    #[pallet::storage]
    pub type ChainPortals<T> = StorageMap<
        _,
        Twox64Concat,
        OriginChain,
        BoundedVec<BridgeId, ConstU32<MAX_CHAIN_PORTALS>>,
        ValueQuery,
    >;

    /// DMAP ( netuid, chain ) --> gamma | Reserved for lock-and-mint: the gamma of the
    /// subnet in escrow behind wrapped gamma on the chain. Nothing writes it in this
    /// version, so it holds nothing.
    #[pallet::storage]
    pub type BridgeEscrow<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        NetUid,
        Twox64Concat,
        OriginChain,
        GammaBalance,
        ValueQuery,
    >;

    /// MAP ( basket ) --> Basket | The validator baskets: their validators and weights,
    /// their shares and their cap.
    #[pallet::storage]
    pub type Baskets<T: Config> =
        StorageMap<_, Twox64Concat, BasketId, Basket<T::AccountId>, OptionQuery>;

    /// DMAP ( basket, bridge ) --> shares | The shares of the basket that the spoke of the
    /// bridge has outstanding: what the hub let it mint, less what it burned.
    #[pallet::storage]
    pub type BasketSupply<T> =
        StorageDoubleMap<_, Twox64Concat, BasketId, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// MAP ( basket ) --> PendingWeights | The weights that the admin set for the basket
    /// and that are not in force yet, with the first block at which a rebalance puts
    /// them in force.
    #[pallet::storage]
    pub type PendingBasketWeights<T: Config> =
        StorageMap<_, Twox64Concat, BasketId, PendingWeights<T::AccountId>, OptionQuery>;

    /// NMAP ( chain, basket, direction ) --> RateWindow | What the messages that name the
    /// basket have used of its hourly rate on the chain, for each direction.
    #[pallet::storage]
    pub type BasketWindows<T> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, OriginChain>,
            NMapKey<Twox64Concat, BasketId>,
            NMapKey<Twox64Concat, Direction>,
        ),
        RateWindow,
        ValueQuery,
    >;

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// An order was settled.
        OrderSettled {
            bridge: BridgeId,
            nonce: u64,
            payer: H160,
            source: SpokeAsset,
            amount: u64,
            destination: Destination<T::AccountId>,
            amount_out: u64,
        },
        /// An order could not be settled; the spoke returns to the payer what it took.
        OrderRefunded {
            bridge: BridgeId,
            nonce: u64,
            payer: H160,
            source: SpokeAsset,
            amount: u64,
            error: DispatchError,
        },
        /// An order was dropped: its spoke burned more than the hub let it mint.
        OrderRejected {
            bridge: BridgeId,
            nonce: u64,
            error: DispatchError,
        },
        /// The admin origin passed over an order.
        OrderSkipped { bridge: BridgeId, nonce: u64 },
        /// Service credits were bought: `gamma` was burned at `service` for `payer`. The
        /// service credits the payer by the growth of the payer total in the subtensor
        /// pallet; this event tells it which total to read.
        CreditsPurchased {
            bridge: BridgeId,
            /// The order that paid, or `None` if an account on Bittensor paid.
            nonce: Option<u64>,
            /// Who the credit is for: the chain of the bridge, and the address there that
            /// the order named.
            payer: Payer<T::AccountId>,
            netuid: NetUid,
            service: T::AccountId,
            tao: TaoBalance,
            alpha_burned: AlphaBalance,
            gamma: GammaBalance,
        },
        /// An account on Bittensor paid for something delivered on a spoke, and paid `fee`,
        /// the bridge's reserve, into the bridge's account for the message.
        BridgedOut {
            who: T::AccountId,
            bridge: BridgeId,
            source: NativeAsset,
            amount: u64,
            destination: Destination<T::AccountId>,
            amount_out: u64,
            fee: TaoBalance,
        },
        /// Message `nonce` was queued for the gateway in the queue of `bridge`.
        MessageQueued { bridge: BridgeId, nonce: u64 },
        /// The order limit of `bridge` was raised: the bridge's portal may send the orders
        /// whose nonce is below `limit`. The message that is queued next takes it there.
        OrderLimitRaised { bridge: BridgeId, limit: u64 },
        /// The most order slots of `bridge` that are out at one time was set.
        MaxOrderSlotsSet { bridge: BridgeId, max: u32 },
        /// Message `nonce` of `bridge` was deferred: it left the line, so that the messages
        /// behind it can leave. It is still in the hub, and anyone can have the gateway
        /// send it.
        MessageDeferred { bridge: BridgeId, nonce: u64 },
        /// The gateway took message `nonce` of `bridge` to hand it to the transport, and
        /// the bridge's account paid the gateway `paid` for it.
        MessageDispatched {
            bridge: BridgeId,
            nonce: u64,
            paid: TaoBalance,
        },
        /// The gateway account was set.
        GatewaySet { gateway: Option<T::AccountId> },
        /// The guardian account was set.
        GuardianSet { guardian: Option<T::AccountId> },
        /// The hub was paused or resumed.
        PausedSet { paused: bool },
        /// A canonical token was entered in the registry.
        TokenRegistered {
            bridge: BridgeId,
            asset: SpokeAsset,
            token: TokenInfo,
        },
        /// The cap on canonical TAO on a spoke was set.
        TaoCapSet { bridge: BridgeId, cap: TaoBalance },
        /// What the hub sets aside for a message to a bridge's spoke, and the most it pays
        /// for one, were set.
        MessageReserveSet {
            bridge: BridgeId,
            reserve: TaoBalance,
            ceiling: TaoBalance,
        },
        /// `who` paid `amount` into the account of `bridge`, for the transport of messages
        /// to the bridge's spoke.
        MessagesFunded {
            who: T::AccountId,
            bridge: BridgeId,
            amount: TaoBalance,
        },
        /// A subnet's market was opened.
        MarketOpened { netuid: NetUid, generation: u64 },
        /// The cap on a market's vault was set.
        MarketCapSet { netuid: NetUid, cap: AlphaBalance },
        /// The limits of `chain` were set. `version` counts the changes of the chain's
        /// limits: a portal keeps the limits with the highest version.
        BridgeLimitsSet {
            chain: OriginChain,
            limits: ChainLimits,
            version: u64,
        },
        /// The hourly rate of `netuid` on `chain` was set, or with `None` it is the rate
        /// that the chain's limits give every subnet again.
        BridgeNetuidLimitSet {
            chain: OriginChain,
            netuid: NetUid,
            hourly: Option<TusdBalance>,
            version: u64,
        },
        /// The hub could not queue the limits for the portal of `bridge`: its queue or its
        /// account has no room. The limits hold on the hub. Anyone can have them sent
        /// when there is room ([`Pallet::send_bridge_limits`]).
        BridgeLimitsNotSent {
            bridge: BridgeId,
            error: DispatchError,
        },
        /// A validator basket was opened.
        BasketOpened { basket: BasketId, cap: TaoBalance },
        /// The cap on a basket's stake was set.
        BasketCapSet { basket: BasketId, cap: TaoBalance },
        /// The admin set weights for a basket. A rebalance puts them in force from
        /// block `effective_at`.
        BasketWeightsScheduled { basket: BasketId, effective_at: u32 },
        /// A rebalance put the weights in force that the admin had set for the basket.
        BasketWeightsActivated { basket: BasketId },
        /// A basket was rebalanced: `moved` TAO of stake went from validators above
        /// their targets to validators below.
        BasketRebalanced { basket: BasketId, moved: TaoBalance },
        /// What a basket's stake earned at `validator` was claimed. The basket holds
        /// `tao` more: staked there, or in the basket's account if the validator is not
        /// in the basket's list. It enters the basket's index over one basket period.
        BasketHarvested {
            basket: BasketId,
            validator: T::AccountId,
            tao: TaoBalance,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// The caller is not the gateway.
        NotGateway,
        /// The hub is paused.
        Paused,
        /// No bridge has this portal on this domain.
        UnknownPortal,
        /// The bridge is unknown or disabled.
        BridgeDisabled,
        /// The order is not the next of its bridge: it was settled before, or an earlier
        /// one has not arrived.
        OrderOutOfSequence,
        /// The destination is the asset the order pays with, or cannot be paid for this way.
        InvalidRoute,
        /// The order's deadline has passed.
        Expired,
        /// The order would buy less than its minimum.
        SlippageExceeded,
        /// The amount is too small to settle.
        AmountTooLow,
        /// The spoke burned more of a token than it has outstanding.
        Unbacked,
        /// The destination token is not in the registry for this spoke.
        TokenNotRegistered,
        /// The spoke would hold more canonical TAO than its cap.
        TaoCapExceeded,
        /// The reserve would be left with less TAO than an account can hold.
        ReserveDust,
        /// The subnet has no market.
        MarketUnknown,
        /// The subnet already has a market.
        MarketExists,
        /// The market's subnet is gone: its token can be sold, not bought.
        MarketClosed,
        /// The market's subnet is being dissolved; its token can be sold once that is done.
        MarketSettling,
        /// The vault would hold more alpha than the market's cap.
        MarketCapExceeded,
        /// There is no subnet at this netuid to open a market for.
        SubnetUnknown,
        /// The pool has no time-weighted price yet to value credits with.
        TwapUnavailable,
        /// The bridge's queue has no place left: its messages in line and its order slots
        /// that are out take all of them.
        OutboxFull,
        /// The message is not the head of its bridge's queue, and, where a deferred
        /// message will do, is not one of those either.
        NotOutboxHead,
        /// Arithmetic overflowed.
        Overflow,
        /// The bridge's reserve for a message is not set, or the bridge's account does not
        /// hold the reserve for every message that has not left, for every order slot
        /// that is out, and for one more message.
        MessagesNotFunded,
        /// The gateway asked for more than the hub pays for the message: more than the
        /// bridge's ceiling, or more than its reserve while the bridge's account has
        /// nothing to spare.
        FeeAboveLimit,
        /// The most the hub pays for a message cannot be less than what it sets aside
        /// for one.
        CeilingBelowReserve,
        /// The account does not hold the existential deposit, so it could not hold what
        /// the hub hands the gateway for the transport.
        GatewayNotFunded,
        /// The bridge has no order slot that a message could tell its portal of: none is
        /// out, and the hub can give none. The admin allows none, or the bridge's queue or
        /// account has no room for one.
        NoSlotsToGrant,
        /// The message has not been at the head of its queue for long enough: only the
        /// gateway and the admin may defer it now.
        NotStale,
        /// The order slots would take every place of the bridge's queue. One place at
        /// least stays free of them ([`Config::MaxOutbox`]), so that the hub can always
        /// queue a message of the order limit when the queue is empty.
        TooManyOrderSlots,
        /// The reserve for a message cannot be zero: with no TAO behind each message,
        /// nothing would bound the messages that have not left.
        ZeroReserve,
        /// The message carries more dollars than the chain's limit for one message.
        AboveMessageLimit,
        /// The hourly rate of the chain, or of a subnet that the message names, has no
        /// room for the message now. The window gives back what it admitted over an hour.
        RateLimited,
        /// The chain's portals would hold more of the stablecoin for the hub than the
        /// chain's escrow cap.
        EscrowCapExceeded,
        /// The hub has no price to count TAO in dollars with: the pool has no price over
        /// time yet, and the oracle has no fresh one.
        PriceUnavailable,
        /// The hub serves no more bridges of one chain than [`MAX_CHAIN_PORTALS`].
        TooManyPortals,
        /// Lock-and-mint is not in this version: the call and its message are reserved.
        LockAndMintDisabled,
        /// The deposit is less than the chain's least for one deposit.
        BelowMinimumDeposit,
        /// There is no such validator basket.
        BasketUnknown,
        /// The basket exists, or its token is listed on the spoke already.
        BasketExists,
        /// The validators of a basket are one to eight, each once, with weights that add
        /// up to one and are within each validator's largest share, and none that the
        /// basket has now is left out.
        InvalidBasketWeights,
        /// A validator that has a weight in a basket is not registered on root.
        NotARootValidator,
        /// The caps of the basket's validators leave no room for the purchase.
        BasketFull,
        /// The basket would hold more TAO than its cap, or the chain would have more of
        /// the basket outstanding than the chain's cap for one basket.
        BasketCapExceeded,
        /// The basket was rebalanced less than one basket period ago.
        RebalanceTooSoon,
        /// The rebalance would lose more of what it moves than the limit.
        RebalanceSlippage,
        /// The validators of the basket hold less for it than the hub left there:
        /// something outside moved the stake, as a validator that swaps its hotkey does.
        /// The basket takes no order, harvest or rebalance until the admin's weights list
        /// the validators that hold the stake and a rebalance puts them in force.
        BasketImpaired,
        /// The account of a basket with this number stakes somewhere already: someone
        /// sent stake to it. The basket opens under another number.
        BasketAccountInUse,
        /// The claim would use up what the basket earned at the validator and bring less
        /// than the least for a harvest. Too much of it would stay with the validator's
        /// other stakers. The harvest waits until the basket has earned more there.
        HarvestTooSmall,
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        /// The hub keeps funds apart by account. The account id must be wide enough for the
        /// accounts derived from the pallet id to differ. And the pallet id must be the one
        /// that the staking pallet knows: it refuses stake that another account sends to
        /// an account of the hub at a hotkey where the account has none.
        fn integrity_test() {
            assert!(
                <T as Config>::PalletId::get() == HUB_PALLET_ID,
                "the hub's pallet id is not the one that the staking pallet protects"
            );
            let accounts = [
                Self::hub_account(),
                Self::reserve_account(),
                Self::vault_account(NetUid::from(0)),
                Self::vault_account(NetUid::from(1)),
                Self::vault_account(NetUid::from(256)),
                Self::message_account(0),
                Self::message_account(1),
                Self::message_account(256),
            ];
            for (position, account) in accounts.iter().enumerate() {
                assert!(
                    !accounts
                        .iter()
                        .skip(position.saturating_add(1))
                        .any(|other| other == account),
                    "the account id is too narrow to keep the hub's accounts apart"
                );
            }
        }

        #[cfg(feature = "try-runtime")]
        fn try_state(_n: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
            Self::do_try_state()
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        #![deny(clippy::expect_used)]

        /// Settles the order that the portal `sender` on transport domain `domain` sent.
        /// Only the gateway may call this.
        ///
        /// Fails, and so leaves the order with the transport to deliver again, only if the
        /// hub is paused, the portal or its bridge is not live, or the order is out of
        /// sequence. An order that cannot be settled for any other reason is taken and
        /// refunded. The answer always has room: the order is below the bridge's order
        /// limit, so it used an order slot, and the hub set aside a place in the queue and
        /// a reserve when it gave the slot ([`OrderLimit`]). An order that is not below
        /// the limit used no slot: it is taken only if its answer has room all the same.
        ///
        /// The weight is that of the heaviest route. Each of these benchmarks runs an order
        /// to its end, through the staking pallet where the route stakes, unstakes or
        /// spends, and every other route that the hub takes does a part of what one of
        /// them does. On top comes what the order's unstakes read of the vault's list of
        /// hotkeys ([`Pallet::unstake_walks`]).
        #[pallet::call_index(0)]
        #[pallet::weight(
            <T as Config>::WeightInfo::execute()
                .max(<T as Config>::WeightInfo::execute_stable_for_alpha())
                .max(<T as Config>::WeightInfo::execute_stable_for_credits())
                .max(<T as Config>::WeightInfo::execute_alpha_for_alpha())
                .max(<T as Config>::WeightInfo::execute_alpha_for_stable())
                .max(<T as Config>::WeightInfo::execute_alpha_for_credits())
                .max(<T as Config>::WeightInfo::execute_alpha_for_alpha_refunded())
                .max(<T as Config>::WeightInfo::execute_stable_for_basket())
                .max(<T as Config>::WeightInfo::execute_basket_for_stable())
                .saturating_add(Pallet::<T>::unstake_walks(order.source))
        )]
        pub fn execute(
            origin: OriginFor<T>,
            domain: u32,
            sender: H256,
            order: Order<T::AccountId>,
        ) -> DispatchResult {
            Self::ensure_gateway(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let bridge = pallet_tusd::Pallet::<T>::bridge_of(domain, sender)
                .ok_or(Error::<T>::UnknownPortal)?;
            Self::ensure_bridge_enabled(bridge)?;
            ensure!(
                order.nonce == NextOrder::<T>::get(bridge),
                Error::<T>::OrderOutOfSequence
            );
            // Every order has an answer, if only its refund. The order's slot kept room
            // for it.
            Self::take_order(bridge, order.nonce)?;
            let outcome = Self::settle(bridge, &order)?;
            Self::record(bridge, order.nonce, outcome);
            Ok(())
        }

        /// Takes message `nonce` of `bridge` out of the hub, and moves `paid`, what the
        /// transport charges the gateway for the message, from the bridge's account to the
        /// gateway. The message is the head of the bridge's queue, or a deferred one. Only
        /// the gateway may call this, in the transaction in which it pays the transport and
        /// hands it the message: if that fails, this is undone with it.
        ///
        /// Fails if `paid` is more than the hub pays for a message of the bridge now
        /// ([`Pallet::message_limit`]). The bridge's account holds the reserve for every
        /// message that has not left, so a charge up to the reserve can always be paid.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as Config>::WeightInfo::ack_outbound())]
        pub fn ack_outbound(
            origin: OriginFor<T>,
            bridge: BridgeId,
            nonce: u64,
            paid: TaoBalance,
        ) -> DispatchResult {
            let gateway = Self::ensure_gateway(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let head = NextOutbound::<T>::get(bridge);
            ensure!(
                nonce <= head && Outbox::<T>::contains_key(bridge, nonce),
                Error::<T>::NotOutboxHead
            );
            ensure!(
                paid <= Self::message_limit(bridge),
                Error::<T>::FeeAboveLimit
            );
            if !paid.is_zero() {
                CurrencyOf::<T>::transfer(
                    &Self::message_account(bridge),
                    &gateway,
                    paid,
                    Preservation::Preserve,
                )?;
            }
            Outbox::<T>::remove(bridge, nonce);
            if nonce == head {
                Self::advance_head(bridge, head);
            } else {
                Deferred::<T>::mutate(bridge, |deferred| *deferred = deferred.saturating_sub(1));
            }
            Self::deposit_event(Event::MessageDispatched {
                bridge,
                nonce,
                paid,
            });
            Ok(())
        }

        /// Defers message `nonce`, the head of the queue of `bridge`: takes it out of the
        /// line, so that the messages behind it can leave. The message stays in the hub
        /// with its reserve, and the gateway can send it at any time.
        ///
        /// The gateway calls this for a message that is not paid for: the transport
        /// charges more for it than the hub and the caller pay. The admin may call it at
        /// any time. Anyone may call it for a message that has been at the head of its
        /// queue for [`Config::StaleAfter`] blocks: the gateway could not hand it over in
        /// that time, because the transport refuses it or because no keeper asked.
        #[pallet::call_index(14)]
        #[pallet::weight(<T as Config>::WeightInfo::defer_outbound())]
        pub fn defer_outbound(
            origin: OriginFor<T>,
            bridge: BridgeId,
            nonce: u64,
        ) -> DispatchResult {
            if <T as Config>::AdminOrigin::try_origin(origin.clone()).is_err() {
                let who = ensure_signed(origin)?;
                let waited = Self::now().saturating_sub(HeadSince::<T>::get(bridge));
                ensure!(
                    Gateway::<T>::get().as_ref() == Some(&who) || waited >= T::StaleAfter::get(),
                    Error::<T>::NotStale
                );
            }
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            ensure!(
                nonce == NextOutbound::<T>::get(bridge) && nonce < NextMessage::<T>::get(bridge),
                Error::<T>::NotOutboxHead
            );
            Self::advance_head(bridge, nonce);
            Deferred::<T>::mutate(bridge, |deferred| *deferred = deferred.saturating_add(1));
            Self::deposit_event(Event::MessageDeferred { bridge, nonce });
            Ok(())
        }

        /// Pays `amount` of the signer's TAO or tUSD for `destination`, delivered on the
        /// spoke of `bridge`: the stablecoin, canonical TAO or an alpha token. Fails as a
        /// whole if it would deliver less than `min_out`. The signer also pays the
        /// bridge's [`MessageReserve`] in TAO into the bridge's account, for the message.
        ///
        /// The weight is that of the heavier of two routes: a swap and a burn at the
        /// bridge, or a swap and a stake. Every other route does a part of one of them,
        /// but a purchase of a validator basket ([`Pallet::bridge_out_weight`]).
        #[pallet::call_index(2)]
        #[pallet::weight(Pallet::<T>::bridge_out_weight(destination))]
        pub fn bridge_out(
            origin: OriginFor<T>,
            bridge: BridgeId,
            source: NativeAsset,
            amount: u64,
            destination: Destination<T::AccountId>,
            min_out: u64,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            Self::ensure_bridge_enabled(bridge)?;
            let fee = MessageReserve::<T>::get(bridge).ok_or(Error::<T>::MessagesNotFunded)?;
            let amount_out =
                Self::route_native(&who, bridge, source, amount, &destination, min_out)?;
            Self::deposit_event(Event::BridgedOut {
                who,
                bridge,
                source,
                amount,
                destination,
                amount_out,
                fee,
            });
            Ok(())
        }

        /// Sets the account of the gateway contract, or removes it. The account must hold
        /// the existential deposit already: the hub hands it only what it pays on to the
        /// transport. The TAO for messages is in the bridges' accounts, so a new gateway
        /// starts with all of it.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::set_gateway())]
        pub fn set_gateway(origin: OriginFor<T>, gateway: Option<T::AccountId>) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            if let Some(account) = &gateway {
                ensure!(
                    CurrencyOf::<T>::balance(account) >= CurrencyOf::<T>::minimum_balance(),
                    Error::<T>::GatewayNotFunded
                );
            }
            Gateway::<T>::set(gateway.clone());
            Self::deposit_event(Event::GatewaySet { gateway });
            Ok(())
        }

        /// Sets the account that may pause the rails, or removes it.
        #[pallet::call_index(4)]
        #[pallet::weight(<T as Config>::WeightInfo::set_guardian())]
        pub fn set_guardian(
            origin: OriginFor<T>,
            guardian: Option<T::AccountId>,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Guardian::<T>::set(guardian.clone());
            Self::deposit_event(Event::GuardianSet { guardian });
            Ok(())
        }

        /// Pauses or resumes the hub. The pause origin may only pause.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::set_paused())]
        pub fn set_paused(origin: OriginFor<T>, paused: bool) -> DispatchResult {
            let may_pause =
                paused && <T as Config>::PauseOrigin::try_origin(origin.clone()).is_ok();
            if !may_pause {
                <T as Config>::AdminOrigin::ensure_origin(origin)?;
            }
            Paused::<T>::put(paused);
            Self::deposit_event(Event::PausedSet { paused });
            Ok(())
        }

        /// Enters in the registry the contract that stands for the stablecoin or for
        /// canonical TAO on the spoke of `bridge`, or corrects the address of an alpha
        /// token. An alpha token enters through [`Pallet::list_market`], which also has the
        /// spoke create it; this call only changes the address the registry shows for it.
        #[pallet::call_index(6)]
        #[pallet::weight(<T as Config>::WeightInfo::register_token())]
        pub fn register_token(
            origin: OriginFor<T>,
            bridge: BridgeId,
            asset: SpokeAsset,
            address: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let stable = pallet_tusd::Bridges::<T>::get(bridge)
                .ok_or(Error::<T>::BridgeDisabled)?
                .route
                .asset;
            let named = |name: &[u8], symbol: &[u8]| TokenInfo {
                address,
                name: TokenName::truncate_from(name.to_vec()),
                symbol: TokenSymbol::truncate_from(symbol.to_vec()),
            };
            let token = match (asset, stable) {
                (SpokeAsset::Tao, _) => named(b"Bittensor", b"TAO"),
                (SpokeAsset::Stable, StableAsset::Usdc) => named(b"USD Coin", b"USDC"),
                (SpokeAsset::Stable, StableAsset::Usdt) => named(b"Tether USD", b"USDT"),
                // A stablecoin this runtime does not know yet.
                (SpokeAsset::Stable, _) => return Err(Error::<T>::InvalidRoute.into()),
                (SpokeAsset::Alpha(_) | SpokeAsset::Basket(_), _) => TokenInfo {
                    address,
                    ..Tokens::<T>::get(bridge, asset).ok_or(Error::<T>::TokenNotRegistered)?
                },
            };
            Tokens::<T>::insert(bridge, asset, token.clone());
            Self::deposit_event(Event::TokenRegistered {
                bridge,
                asset,
                token,
            });
            Ok(())
        }

        /// Sets the most canonical TAO the spoke of `bridge` may have outstanding.
        #[pallet::call_index(7)]
        #[pallet::weight(<T as Config>::WeightInfo::set_tao_cap())]
        pub fn set_tao_cap(
            origin: OriginFor<T>,
            bridge: BridgeId,
            cap: TaoBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            TaoCap::<T>::insert(bridge, cap);
            Self::deposit_event(Event::TaoCapSet { bridge, cap });
            Ok(())
        }

        /// Opens a market for the subnet at `netuid`: opens its index hotkey, owned by the
        /// market's vault, and lets the vault hold up to `cap` alpha.
        #[pallet::call_index(8)]
        #[pallet::weight(<T as Config>::WeightInfo::open_market().saturating_add(T::Staking::open_index_weight()))]
        pub fn open_market(
            origin: OriginFor<T>,
            netuid: NetUid,
            cap: AlphaBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                !Markets::<T>::contains_key(netuid),
                Error::<T>::MarketExists
            );
            let SubnetStatus::Live { generation } = T::Staking::subnet_status(netuid) else {
                return Err(Error::<T>::SubnetUnknown.into());
            };
            T::Staking::open_index(netuid, &Self::vault_account(netuid))?;
            Markets::<T>::insert(
                netuid,
                Market {
                    generation,
                    shares: 0,
                    cap,
                },
            );
            Self::deposit_event(Event::MarketOpened { netuid, generation });
            Ok(())
        }

        /// Lists the alpha token of `netuid` on the spoke of `bridge`: enters it in the
        /// registry at `address`, under the name the subnet published on chain, and tells
        /// the spoke to create it. The portal creates the token at its own address for the
        /// subnet (`Portal.alphaTokenAddress`). If `address` is another, the portal reports
        /// the difference and [`Pallet::register_token`] corrects the registry.
        #[pallet::call_index(9)]
        #[pallet::weight(<T as Config>::WeightInfo::list_market())]
        pub fn list_market(
            origin: OriginFor<T>,
            netuid: NetUid,
            bridge: BridgeId,
            address: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                Markets::<T>::contains_key(netuid),
                Error::<T>::MarketUnknown
            );
            Self::ensure_bridge_enabled(bridge)?;
            let asset = SpokeAsset::Alpha(netuid);
            ensure!(
                !Tokens::<T>::contains_key(bridge, asset),
                Error::<T>::MarketExists
            );
            let (name, symbol) = Self::token_identity(netuid);
            let token = TokenInfo {
                address,
                name: name.clone(),
                symbol: symbol.clone(),
            };
            Tokens::<T>::insert(bridge, asset, token.clone());
            Self::enqueue(
                bridge,
                Message::RegisterToken {
                    netuid,
                    token: address,
                    name,
                    symbol,
                },
            )?;
            Self::deposit_event(Event::TokenRegistered {
                bridge,
                asset,
                token,
            });
            Ok(())
        }

        /// Sets the most alpha the vault of `netuid` may hold after a purchase.
        #[pallet::call_index(10)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_market_cap(
            origin: OriginFor<T>,
            netuid: NetUid,
            cap: AlphaBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Markets::<T>::try_mutate(netuid, |market| {
                market.as_mut().ok_or(Error::<T>::MarketUnknown)?.cap = cap;
                Ok::<(), Error<T>>(())
            })?;
            Self::deposit_event(Event::MarketCapSet { netuid, cap });
            Ok(())
        }

        /// Sets what the hub pays the transport for one message to the spoke of `bridge`.
        ///
        /// - `reserve`: what the hub sets aside for each message that has not left. Set it
        ///   above what the transport charges. Zero is refused: the reserve is what bounds
        ///   the messages that have not left, and what a message of the order limit costs
        ///   the account that asks for it.
        /// - `ceiling`: the most the hub pays for one message, at least `reserve`. What a
        ///   message costs above the reserve comes from what the bridge's account holds
        ///   beyond the reserves of those messages. It is the bound on what a wrong price
        ///   from the transport can take for one message.
        ///
        /// A bridge takes no order before this is set. Fails if the bridge's account does
        /// not hold the new reserve for every message that has not left and every order
        /// slot that is out: pay in first ([`Pallet::fund_messages`]).
        #[pallet::call_index(12)]
        #[pallet::weight(<T as Config>::WeightInfo::set_message_reserve())]
        pub fn set_message_reserve(
            origin: OriginFor<T>,
            bridge: BridgeId,
            reserve: TaoBalance,
            ceiling: TaoBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            ensure!(!reserve.is_zero(), Error::<T>::ZeroReserve);
            ensure!(ceiling >= reserve, Error::<T>::CeilingBelowReserve);
            ensure!(
                Self::holds_reserve(bridge, reserve, Self::backed(bridge)),
                Error::<T>::MessagesNotFunded
            );
            // From now the hub serves the bridge: it shares the limits of its chain.
            ChainPortals::<T>::try_mutate(Self::chain_of(bridge)?, |portals| {
                if portals.contains(&bridge) {
                    return Ok(());
                }
                portals
                    .try_push(bridge)
                    .map_err(|_| Error::<T>::TooManyPortals)
            })?;
            MessageReserve::<T>::insert(bridge, reserve);
            MessageCeiling::<T>::insert(bridge, ceiling);
            Self::deposit_event(Event::MessageReserveSet {
                bridge,
                reserve,
                ceiling,
            });
            Ok(())
        }

        /// Pays `amount` of the signer's TAO into the account of `bridge`, for the
        /// transport of messages to the bridge's spoke. Anyone may pay. The operator of a
        /// spoke pays in what the spoke's portal collected as answer fees. What is paid in
        /// is spent on messages and cannot be taken back.
        #[pallet::call_index(13)]
        #[pallet::weight(<T as Config>::WeightInfo::fund_messages())]
        pub fn fund_messages(
            origin: OriginFor<T>,
            bridge: BridgeId,
            amount: TaoBalance,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::ensure_bridge_known(bridge)?;
            Self::pay_for_messages(&who, bridge, amount)
        }

        /// Passes over the next order of `bridge` without reading it, so that the orders
        /// behind it can settle. For an order that the gateway cannot decode: what its
        /// payer locked stays on the spoke and has to be returned by governance.
        #[pallet::call_index(11)]
        #[pallet::weight(<T as Config>::WeightInfo::skip_order())]
        pub fn skip_order(origin: OriginFor<T>, bridge: BridgeId, nonce: u64) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                nonce == NextOrder::<T>::get(bridge),
                Error::<T>::OrderOutOfSequence
            );
            // The portal used an order slot for the order. No answer needs its room.
            NextOrder::<T>::insert(bridge, nonce.saturating_add(1));
            Self::record(bridge, nonce, Outcome::Skipped);
            Ok(())
        }

        /// Sets the most order slots of `bridge` that are out at one time: the most orders
        /// that the bridge's portal can have on their way before an answer arrives. The
        /// hub keeps a place in the bridge's queue and a reserve for each, so set it well
        /// below the queue's size. Lowering it takes no slot back: the hub does not raise
        /// the bridge's order limit until fewer are out.
        ///
        /// Fails unless `max` is below the places of the queue ([`Config::MaxOutbox`]).
        /// The slots that are out keep their places while the queue is empty. If they
        /// took every place, the hub could not queue the message that tells the portal
        /// its order limit again, and a portal that missed the limit would stay without
        /// slots.
        #[pallet::call_index(15)]
        #[pallet::weight(<T as Config>::WeightInfo::set_max_order_slots())]
        pub fn set_max_order_slots(
            origin: OriginFor<T>,
            bridge: BridgeId,
            max: u32,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            ensure!(max < T::MaxOutbox::get(), Error::<T>::TooManyOrderSlots);
            MaxOrderSlots::<T>::insert(bridge, max);
            Self::deposit_event(Event::MaxOrderSlotsSet { bridge, max });
            Ok(())
        }

        /// Sends the portal of `bridge` the bridge's order limit in a message of its own,
        /// after the hub raised the limit as far as it has room. Anyone may call this. The
        /// signer pays the bridge's [`MessageCeiling`] in TAO into the bridge's account:
        /// the most that the hub pays the transport for one message. So the message never
        /// costs the account more than it brought, however often someone asks for one.
        ///
        /// The limit goes to a portal with the hub's payments. This is for a portal that
        /// is short of slots while no payment brings it the limit: at the start, after
        /// orders that needed no payment on the spoke, after the bridge's account was paid
        /// into, or while the payments that carry the limit do not arrive. The limit is a
        /// total, so a message that says it again gives the portal no slot twice.
        ///
        /// Fails if no order slot of the bridge is out after that: the message would tell
        /// the portal nothing.
        #[pallet::call_index(16)]
        #[pallet::weight(<T as Config>::WeightInfo::grant_slots())]
        pub fn grant_slots(origin: OriginFor<T>, bridge: BridgeId) -> DispatchResult {
            let who = ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            Self::ensure_bridge_enabled(bridge)?;
            let reserve = MessageReserve::<T>::get(bridge).ok_or(Error::<T>::MessagesNotFunded)?;
            let price = MessageCeiling::<T>::get(bridge).max(reserve);
            Self::pay_for_messages(&who, bridge, price)?;
            Self::enqueue(bridge, Message::OrderLimit { limit: 0 })?;
            ensure!(Self::order_slots(bridge) != 0, Error::<T>::NoSlotsToGrant);
            Ok(())
        }

        /// Sets the limits on what the bridges of `chain` carry, in dollars with 9
        /// decimals: the escrow cap, the limit of one message, and the hourly rates of the
        /// chain and of each subnet ([`ChainLimits`]). Only the admin.
        ///
        /// The limits hold on the hub from this block: a lower limit at once, and a window
        /// keeps what it has admitted. The hub also queues a message that takes the
        /// limits to every portal of the chain, so that each portal can refuse a deposit
        /// before it takes the funds. Where a portal's queue or account has no room for
        /// that message, the call does not fail: the limits must hold on the hub whatever
        /// the state of a queue. It reports the bridge
        /// ([`Event::BridgeLimitsNotSent`]), and anyone can have the limits sent later
        /// ([`Pallet::send_bridge_limits`]).
        #[pallet::call_index(17)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_limits())]
        pub fn set_bridge_limits(
            origin: OriginFor<T>,
            chain: OriginChain,
            limits: ChainLimits,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            BridgeLimits::<T>::insert(chain, limits);
            let version = Self::next_limits_version(chain);
            Self::deposit_event(Event::BridgeLimitsSet {
                chain,
                limits,
                version,
            });
            Self::tell_portals(chain, Message::Limits { version, limits });
            Ok(())
        }

        /// Gives the subnet at `netuid` an hourly rate of its own on `chain`, for each
        /// direction, or with `None` the rate that the chain's limits give every subnet.
        /// Only the admin. As [`Pallet::set_bridge_limits`], it holds on the hub at once
        /// and goes to every portal of the chain in a message.
        #[pallet::call_index(18)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_netuid_limit())]
        pub fn set_bridge_netuid_limit(
            origin: OriginFor<T>,
            chain: OriginChain,
            netuid: NetUid,
            hourly: Option<TusdBalance>,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            NetuidLimits::<T>::set(chain, netuid, hourly);
            let version = Self::next_limits_version(chain);
            Self::deposit_event(Event::BridgeNetuidLimitSet {
                chain,
                netuid,
                hourly,
                version,
            });
            Self::tell_portals(
                chain,
                Message::NetuidLimit {
                    version,
                    netuid,
                    hourly,
                },
            );
            Ok(())
        }

        /// Sends the portal of `bridge` the limits of its chain as they are now: the
        /// chain's limits, or with `netuid` the hourly rate of that subnet. Anyone may
        /// call this. As for a message of the order limit ([`Pallet::grant_slots`]), the
        /// signer pays the bridge's [`MessageCeiling`] in TAO into the bridge's account, so
        /// the message never costs the account more than it brought.
        ///
        /// This is for a portal that does not have the hub's limits: a new portal, or one
        /// whose message was not queued or did not arrive. The message says the version
        /// of the limits as it is now, so a portal that has them already changes nothing.
        #[pallet::call_index(19)]
        #[pallet::weight(<T as Config>::WeightInfo::send_bridge_limits())]
        pub fn send_bridge_limits(
            origin: OriginFor<T>,
            bridge: BridgeId,
            netuid: Option<NetUid>,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let chain = Self::chain_of(bridge)?;
            let reserve = MessageReserve::<T>::get(bridge).ok_or(Error::<T>::MessagesNotFunded)?;
            let price = MessageCeiling::<T>::get(bridge).max(reserve);
            Self::pay_for_messages(&who, bridge, price)?;
            let version = LimitsVersion::<T>::get(chain);
            let message = match netuid {
                Some(netuid) => Message::NetuidLimit {
                    version,
                    netuid,
                    hourly: NetuidLimits::<T>::get(chain, netuid),
                },
                None => Message::Limits {
                    version,
                    limits: BridgeLimits::<T>::get(chain),
                },
            };
            Self::enqueue(bridge, message)
        }

        /// Reserved for lock-and-mint, which is not in this version: always fails.
        ///
        /// It will move `amount` of the signer's gamma at `hotkey` on `netuid` into the
        /// escrow of `dest_chain` ([`BridgeEscrow`]) and have the wrapped gamma minted to
        /// `recipient` there. The call keeps its index and its arguments until then, so
        /// that it can be switched on without a change that breaks callers.
        #[pallet::call_index(20)]
        #[pallet::weight(<T as Config>::WeightInfo::bridge_lock_gamma())]
        pub fn bridge_lock_gamma(
            origin: OriginFor<T>,
            _hotkey: T::AccountId,
            _netuid: NetUid,
            _dest_chain: OriginChain,
            _recipient: BridgeRecipient,
            _amount: GammaBalance,
        ) -> DispatchResult {
            ensure_signed(origin)?;
            Err(Error::<T>::LockAndMintDisabled.into())
        }

        /// Opens the validator basket `basket`: TAO staked on root at `validators`, by
        /// their weights and within their caps, and a token of `name` and `symbol` whose
        /// shares divide it. The basket may hold up to `cap` TAO. Only the admin.
        #[pallet::call_index(21)]
        #[pallet::weight(<T as Config>::WeightInfo::open_basket())]
        pub fn open_basket(
            origin: OriginFor<T>,
            basket: BasketId,
            name: TokenName,
            symbol: TokenSymbol,
            cap: TaoBalance,
            validators: Constituents<T::AccountId>,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                !Baskets::<T>::contains_key(basket),
                Error::<T>::BasketExists
            );
            Self::ensure_valid_weights(&validators, &[], &Self::basket_account(basket))?;
            // Someone can have sent stake to this account before the runtime protected
            // the hub's accounts. Each sale would read it for ever: the admin takes
            // another number.
            ensure!(
                T::Staking::is_unused(&Self::basket_account(basket)),
                Error::<T>::BasketAccountInUse
            );
            let now = Self::now();
            Baskets::<T>::insert(
                basket,
                Basket {
                    name,
                    symbol,
                    shares: 0,
                    cap,
                    validators,
                    rebalanced_at: now,
                    locked: TaoBalance::ZERO,
                    locked_at: now,
                    booked: TaoBalance::ZERO,
                },
            );
            Self::deposit_event(Event::BasketOpened { basket, cap });
            Ok(())
        }

        /// Sets the validators of `basket`, with their weights and caps. They come into
        /// force at the first rebalance that is at least [`Config::BasketWeightDelay`]
        /// blocks from now, and replace what the admin set before and is not in force
        /// yet. Every validator at which the basket has stake must be in the list: give
        /// it a weight of zero to have a rebalance move its stake to the others. A
        /// validator at which the basket has nothing can be left out: so the new hotkey
        /// of a validator takes the place of its old one. Only the admin.
        #[pallet::call_index(22)]
        #[pallet::weight(<T as Config>::WeightInfo::set_basket_weights())]
        pub fn set_basket_weights(
            origin: OriginFor<T>,
            basket: BasketId,
            validators: Constituents<T::AccountId>,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let current = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
            let vault = Self::basket_account(basket);
            Self::ensure_valid_weights(&validators, &current.validators, &vault)?;
            let effective_at = Self::now().saturating_add(T::BasketWeightDelay::get());
            PendingBasketWeights::<T>::insert(
                basket,
                PendingWeights {
                    validators,
                    effective_at,
                },
            );
            Self::deposit_event(Event::BasketWeightsScheduled {
                basket,
                effective_at,
            });
            Ok(())
        }

        /// Sets the most TAO that `basket` may hold after a purchase. Only the admin.
        #[pallet::call_index(23)]
        #[pallet::weight(<T as Config>::WeightInfo::set_basket_cap())]
        pub fn set_basket_cap(
            origin: OriginFor<T>,
            basket: BasketId,
            cap: TaoBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Baskets::<T>::try_mutate(basket, |record| {
                record.as_mut().ok_or(Error::<T>::BasketUnknown)?.cap = cap;
                Ok::<(), Error<T>>(())
            })?;
            Self::deposit_event(Event::BasketCapSet { basket, cap });
            Ok(())
        }

        /// Lists the token of `basket` on the spoke of `bridge`: enters it in the
        /// registry at `address`, under the basket's name, and tells the spoke to create
        /// it. The portal creates the token at its own address for the basket
        /// (`Portal.basketTokenAddress`). If `address` is another, the portal reports
        /// the difference and [`Pallet::register_token`] corrects the registry. Only
        /// the admin.
        #[pallet::call_index(24)]
        #[pallet::weight(<T as Config>::WeightInfo::list_basket())]
        pub fn list_basket(
            origin: OriginFor<T>,
            basket: BasketId,
            bridge: BridgeId,
            address: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let record = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
            Self::ensure_bridge_enabled(bridge)?;
            let asset = SpokeAsset::Basket(basket);
            ensure!(
                !Tokens::<T>::contains_key(bridge, asset),
                Error::<T>::BasketExists
            );
            let token = TokenInfo {
                address,
                name: record.name.clone(),
                symbol: record.symbol.clone(),
            };
            Tokens::<T>::insert(bridge, asset, token.clone());
            Self::enqueue(
                bridge,
                Message::RegisterBasket {
                    basket,
                    token: address,
                    name: record.name,
                    symbol: record.symbol,
                },
            )?;
            Self::deposit_event(Event::TokenRegistered {
                bridge,
                asset,
                token,
            });
            Ok(())
        }

        /// Rebalances `basket`: puts the weights in force that have waited out their
        /// delay, and moves stake from the validators above their targets to those
        /// below. Anyone may call this, once in a basket period, while the hub is not
        /// paused. Fails as a whole if it would lose more of what it moves than the
        /// limit.
        #[pallet::call_index(25)]
        #[pallet::weight(Pallet::<T>::rebalance_weight(*basket))]
        pub fn rebalance_basket(
            origin: OriginFor<T>,
            basket: BasketId,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let (_, used) = with_storage_layer(|| Self::do_rebalance_basket(basket))?;
            Ok(Some(<T as Config>::WeightInfo::rebalance_basket().saturating_add(used)).into())
        }

        /// Claims what the stake of `basket` has earned at `validator`: its part of the
        /// validator's basket of subnet alpha is sold for TAO and staked at the
        /// validator. If the validator is not in the basket's list, as one that left it,
        /// that stake is unstaked to the basket's account, where it counts. Anyone may
        /// call this while the hub is not paused, and pays for the weight of the claim
        /// and of that unstake. What the basket holds more enters its index evenly over
        /// one basket period.
        ///
        /// At a validator of the basket's list, a claim that would bring less than
        /// [`Config::MinHarvest`] fails with [`Error::HarvestTooSmall`] and changes
        /// nothing. A claim that the staking pallet does not carry out, because it is
        /// below the pallet's own least, uses up nothing: the harvest succeeds and
        /// brings nothing.
        #[pallet::call_index(26)]
        #[pallet::weight(
            <T as Config>::WeightInfo::harvest_basket()
                .saturating_add(T::Staking::claim_root_weight(validator))
                .saturating_add(Pallet::<T>::sweep_weight_bound())
        )]
        pub fn harvest_basket(
            origin: OriginFor<T>,
            basket: BasketId,
            validator: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let own = <T as Config>::WeightInfo::harvest_basket();
            match Self::do_harvest_basket(basket, &validator) {
                Ok((_, used)) => Ok(Some(own.saturating_add(used)).into()),
                Err((error, used)) => Err(DispatchErrorWithPostInfo {
                    post_info: Some(own.saturating_add(used)).into(),
                    error,
                }),
            }
        }
    }
}

impl<T: Config> Pallet<T> {
    /// The account in which an order's funds rest while it settles. Empty between orders.
    pub fn hub_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_account_truncating()
    }

    /// The account that holds the TAO behind all canonical TAO.
    pub fn reserve_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating(*b"tao/")
    }

    /// The account that stakes and spends on `netuid` for the hub, and owns the subnet's
    /// index hotkey. Staking keeps the existential deposit in it: the first stake or spend
    /// uses that much less than it was given, once.
    pub fn vault_account(netuid: NetUid) -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating((*b"vlt/", netuid))
    }

    /// At least the weight of an exit to `destination`: the heavier of the two routes that
    /// the benchmarks of [`Pallet::bridge_out`] measure. A purchase of a validator basket
    /// stakes at up to eight validators, which neither does: it has the weight of the
    /// order that does the same and more ([`WeightInfo::execute_stable_for_basket`]).
    pub fn bridge_out_weight(destination: &Destination<T::AccountId>) -> Weight {
        let weight = <T as Config>::WeightInfo::bridge_out()
            .max(<T as Config>::WeightInfo::bridge_out_for_alpha());
        if matches!(destination, Destination::Basket { .. }) {
            weight.max(<T as Config>::WeightInfo::execute_stable_for_basket())
        } else {
            weight
        }
    }

    /// At least the weight of what the unstakes of an order that sells `source` do on top
    /// of the benchmarks of [`Pallet::execute`]: the staking pallet reads the stake at
    /// every hotkey that the vault stakes at. The benchmarks measure a vault that stakes
    /// where the hub put its stake for them. A vault can have more hotkeys in its list:
    /// those of validators that left a basket, and what was sent to the vault before the
    /// runtime protected the hub's accounts.
    ///
    /// This counts the whole list for each unstake, and so counts again what the
    /// benchmarks read of their own vault's list: too much by a few reads, never too
    /// little. An order that sells stakes nothing for its vault before it unstakes, and
    /// only the gateway sends an order, in a call that is weighed when it runs: the list
    /// is no longer at the unstake than it is now.
    pub fn unstake_walks(source: SpokeAsset) -> Weight {
        match source {
            SpokeAsset::Stable | SpokeAsset::Tao => Weight::zero(),
            // One unstake, at the index hotkey.
            SpokeAsset::Alpha(netuid) => {
                T::Staking::unstake_walk_weight(&Self::vault_account(netuid), 0)
            }
            // An unstake at each validator.
            SpokeAsset::Basket(basket) => {
                T::Staking::unstake_walk_weight(&Self::basket_account(basket), 0).saturating_mul(
                    u64::from(MAX_BASKET_VALIDATORS)
                        .saturating_mul(baskets::WALKS_PER_ROOT_UNSTAKE),
                )
            }
        }
    }

    /// The account that holds the TAO for the transport of messages to the spoke of
    /// `bridge`. It keeps the existential deposit; the rest is the bridge's budget.
    pub fn message_account(bridge: BridgeId) -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating((*b"msg/", bridge))
    }

    /// What the account of `bridge` can pay the transport: its balance less the existential
    /// deposit, which it keeps.
    pub fn message_budget(bridge: BridgeId) -> TaoBalance {
        CurrencyOf::<T>::reducible_balance(
            &Self::message_account(bridge),
            Preservation::Preserve,
            Fortitude::Polite,
        )
    }

    /// The most the hub pays the transport for one message of `bridge` now: the bridge's
    /// reserve, and above it what the account holds beyond the reserves in use, up to the
    /// bridge's ceiling. The reserves in use are those of the messages that have not left
    /// and of the order slots that are out.
    pub fn message_limit(bridge: BridgeId) -> TaoBalance {
        let reserve = MessageReserve::<T>::get(bridge)
            .unwrap_or_default()
            .to_u64();
        let reserved = u128::from(reserve).saturating_mul(u128::from(Self::backed(bridge)));
        let spare = u128::from(Self::message_budget(bridge).to_u64()).saturating_sub(reserved);
        let ceiling = MessageCeiling::<T>::get(bridge).to_u64().max(reserve);
        u64::try_from(u128::from(reserve).saturating_add(spare))
            .unwrap_or(u64::MAX)
            .min(ceiling)
            .into()
    }

    /// The message at the head of the queue of `bridge`, and where the gateway sends it:
    /// the transport domain and portal of the bridge.
    pub fn next_outbound(bridge: BridgeId) -> Option<(u32, H256, Outbound)> {
        let head = NextOutbound::<T>::get(bridge);
        (head < NextMessage::<T>::get(bridge))
            .then(|| Self::outbound(bridge, head))
            .flatten()
    }

    /// Message `nonce` of `bridge`, if the gateway can take it now, and where the gateway
    /// sends it. The gateway can take the head of the bridge's queue and the deferred
    /// messages.
    pub fn outbound(bridge: BridgeId, nonce: u64) -> Option<(u32, H256, Outbound)> {
        if nonce > NextOutbound::<T>::get(bridge) || Paused::<T>::get() {
            return None;
        }
        let message = Outbox::<T>::get(bridge, nonce)?;
        let route = pallet_tusd::Bridges::<T>::get(bridge)?.route;
        let outbound = Outbound {
            bridge,
            nonce,
            message,
        };
        Some((route.domain, route.portal, outbound))
    }

    /// What an order from the spoke of `bridge` would deliver now, or why it would be
    /// refunded. Runs the order as [`Pallet::execute`] would and undoes it. As there, the
    /// order uses an order slot. If none is out, the quote fails unless the answer has
    /// room all the same: the portal holds no slot then, and takes no order.
    pub fn quote_order(
        bridge: BridgeId,
        source: SpokeAsset,
        amount: u64,
        destination: Destination<T::AccountId>,
    ) -> Result<u64, DispatchError> {
        let order = Order {
            nonce: NextOrder::<T>::get(bridge),
            payer: H160::zero(),
            source,
            amount,
            destination,
            min_out: 0,
            deadline: u64::MAX,
        };
        ensure!(!Paused::<T>::get(), Error::<T>::Paused);
        Self::ensure_bridge_enabled(bridge)?;
        Self::ensure_backed(bridge, source, amount)?;
        Self::undone(|| {
            Self::take_order(bridge, order.nonce)?;
            Self::route_order(bridge, &order)
        })
    }

    /// What a payment of `amount` of `who`'s `source` would deliver to `destination` on the
    /// spoke of `bridge` now, or why it would fail. Runs the payment as
    /// [`Pallet::bridge_out`] would and undoes it.
    pub fn quote_bridge_out(
        who: &T::AccountId,
        bridge: BridgeId,
        source: NativeAsset,
        amount: u64,
        destination: Destination<T::AccountId>,
    ) -> Result<u64, DispatchError> {
        ensure!(!Paused::<T>::get(), Error::<T>::Paused);
        Self::ensure_bridge_enabled(bridge)?;
        Self::undone(|| Self::route_native(who, bridge, source, amount, &destination, 0))
    }

    /// Runs `route` and rolls back whatever it changed: a quote changes nothing.
    fn undone(route: impl FnOnce() -> Result<u64, DispatchError>) -> Result<u64, DispatchError> {
        let mut quote = Err(Error::<T>::Overflow.into());
        let _ = with_storage_layer(|| {
            quote = route();
            Err::<(), DispatchError>(DispatchError::Other("quote"))
        });
        quote
    }

    /// Checks the invariants in the module documentation that hold between extrinsics.
    /// Runs in `try_state`; tests call it after every operation.
    ///
    /// Only what a transfer from outside cannot falsify is checked here. That an order
    /// leaves nothing in the hub account is true of orders, and tests assert it, but
    /// anyone can send TAO or tUSD to that account.
    pub fn do_try_state() -> Result<(), sp_runtime::TryRuntimeError> {
        let canonical_tao = TaoSupply::<T>::iter_values().fold(0u128, |sum, supply| {
            sum.saturating_add(u128::from(supply.to_u64()))
        });
        ensure!(
            u128::from(CurrencyOf::<T>::balance(&Self::reserve_account()).to_u64())
                >= canonical_tao,
            "the reserve holds less TAO than the canonical TAO outstanding"
        );
        for (netuid, market) in Markets::<T>::iter() {
            let on_spokes = AlphaSupply::<T>::iter_prefix_values(netuid)
                .fold(0u128, |sum, shares| sum.saturating_add(u128::from(shares)));
            ensure!(
                on_spokes == u128::from(market.shares),
                "a market's shares differ from what its spokes have outstanding"
            );
        }
        for (id, basket) in Baskets::<T>::iter() {
            let on_spokes = BasketSupply::<T>::iter_prefix_values(id)
                .fold(0u128, |sum, shares| sum.saturating_add(u128::from(shares)));
            ensure!(
                on_spokes == u128::from(basket.shares),
                "a basket's shares differ from what its spokes have outstanding"
            );
            ensure!(
                Self::ensure_well_formed_weights(&basket.validators).is_ok(),
                "a basket's validators or their weights are not well formed"
            );
            // What the hub left staked and what is idle in the basket's account: nothing
            // outside the hub lowers either.
            let held = u128::from(basket.booked.to_u64())
                .saturating_add(u128::from(Self::basket_idle(id).to_u64()));
            ensure!(
                u128::from(Self::basket_locked(&basket)) <= held,
                "a basket has locked more than it holds"
            );
        }
        for (bridge, max) in MaxOrderSlots::<T>::iter() {
            let places = T::MaxOutbox::get();
            ensure!(
                max < places && Self::order_slots(bridge) < u64::from(places),
                "a bridge's order slots take every place of its queue"
            );
        }
        ensure!(
            MessageReserve::<T>::iter_values().all(|reserve| !reserve.is_zero()),
            "a bridge's reserve for a message is zero"
        );
        for (chain, portals) in ChainPortals::<T>::iter() {
            ensure!(
                portals
                    .iter()
                    .all(|bridge| Self::chain_of(*bridge) == Ok(chain)
                        && MessageReserve::<T>::contains_key(bridge)),
                "a chain lists a bridge that is not one of its own, or that the hub does not serve"
            );
        }
        ensure!(
            BridgeEscrow::<T>::iter().next().is_none(),
            "gamma is in escrow, and lock-and-mint is not in this version"
        );
        for (bridge, tail) in NextMessage::<T>::iter() {
            let head = NextOutbound::<T>::get(bridge);
            let places = tail
                .saturating_sub(head)
                .saturating_add(Self::order_slots(bridge));
            ensure!(
                head <= tail && places <= u64::from(T::MaxOutbox::get()),
                "a bridge's queue is out of bounds"
            );
            // Every message from the head on is there, and the messages below the head
            // that are there are the deferred ones.
            let (in_line, deferred) = Outbox::<T>::iter_key_prefix(bridge).fold(
                (0u64, 0u64),
                |(in_line, deferred), nonce| {
                    if nonce >= head {
                        (in_line.saturating_add(1), deferred)
                    } else {
                        (in_line, deferred.saturating_add(1))
                    }
                },
            );
            ensure!(
                in_line == tail.saturating_sub(head)
                    && deferred == u64::from(Deferred::<T>::get(bridge)),
                "a bridge's messages differ from the count of them"
            );
            // No message says more than the hub's own count of the changes of its limits,
            // and none mints wrapped gamma.
            let version = Self::chain_of(bridge)
                .map(LimitsVersion::<T>::get)
                .unwrap_or_default();
            ensure!(
                Outbox::<T>::iter_prefix_values(bridge).all(|message| match message {
                    Message::Limits { version: said, .. }
                    | Message::NetuidLimit { version: said, .. } => said <= version,
                    Message::MintGamma { .. } => false,
                    _ => true,
                }),
                "a bridge's queue holds limits of a version that the hub has not reached, or a mint of wrapped gamma"
            );
            ensure!(
                Self::holds_reserve(
                    bridge,
                    MessageReserve::<T>::get(bridge).unwrap_or_default(),
                    Self::backed(bridge)
                ),
                "a bridge's account holds less than its reserves in use"
            );
        }
        Ok(())
    }

    /// The account of the gateway, if `origin` is signed by it.
    fn ensure_gateway(origin: OriginFor<T>) -> Result<T::AccountId, DispatchError> {
        let who = ensure_signed(origin)?;
        ensure!(
            Gateway::<T>::get().as_ref() == Some(&who),
            Error::<T>::NotGateway
        );
        Ok(who)
    }

    fn ensure_bridge_known(bridge: BridgeId) -> DispatchResult {
        ensure!(
            pallet_tusd::Bridges::<T>::contains_key(bridge),
            Error::<T>::BridgeDisabled
        );
        Ok(())
    }

    fn ensure_bridge_enabled(bridge: BridgeId) -> DispatchResult {
        ensure!(
            pallet_tusd::Bridges::<T>::get(bridge).is_some_and(|terms| terms.enabled),
            Error::<T>::BridgeDisabled
        );
        Ok(())
    }

    /// Settles `order` or arranges its refund. Fails only if the answer cannot be queued.
    fn settle(bridge: BridgeId, order: &Order<T::AccountId>) -> Result<Outcome, DispatchError> {
        if let Err(error) = Self::ensure_backed(bridge, order.source, order.amount) {
            Self::deposit_event(Event::OrderRejected {
                bridge,
                nonce: order.nonce,
                error,
            });
            return Ok(Outcome::Rejected { error });
        }
        match with_storage_layer(|| Self::route_order(bridge, order)) {
            Ok(amount_out) => {
                Self::deposit_event(Event::OrderSettled {
                    bridge,
                    nonce: order.nonce,
                    payer: order.payer,
                    source: order.source,
                    amount: order.amount,
                    destination: order.destination.clone(),
                    amount_out,
                });
                Ok(Outcome::Settled { amount_out })
            }
            Err(error) => {
                Self::enqueue(
                    bridge,
                    Message::Credit {
                        asset: order.source,
                        to: order.payer,
                        amount: order.amount,
                        order: Some(order.nonce),
                        refund: true,
                        rate: 0,
                        order_limit: 0,
                    },
                )?;
                Self::deposit_event(Event::OrderRefunded {
                    bridge,
                    nonce: order.nonce,
                    payer: order.payer,
                    source: order.source,
                    amount: order.amount,
                    error,
                });
                Ok(Outcome::Refunded { error })
            }
        }
    }

    /// Keeps the receipt of an order, and drops the one that fell out of the kept range.
    fn record(bridge: BridgeId, nonce: u64, outcome: Outcome) {
        if let Outcome::Skipped = outcome {
            Self::deposit_event(Event::OrderSkipped { bridge, nonce });
        }
        let block = Self::now();
        Receipts::<T>::insert(bridge, nonce, Receipt { block, outcome });
        if let Some(expired) = nonce.checked_sub(T::ReceiptsKept::get()) {
            Receipts::<T>::remove(bridge, expired);
        }
    }

    /// Queues `message` for the portal of `bridge` under the bridge's next nonce, if the
    /// queue and the bridge's account have room for it ([`Pallet::ensure_room`]). A
    /// payment, and a message of the order limit alone, take the bridge's order limit
    /// along, after the hub raised it as far as there is room for that too
    /// ([`Pallet::raise_order_limit`]).
    pub(crate) fn enqueue(bridge: BridgeId, mut message: Message) -> DispatchResult {
        // Reserved for lock-and-mint: no call queues it, and none could.
        ensure!(
            !matches!(message, Message::MintGamma { .. }),
            Error::<T>::LockAndMintDisabled
        );
        Self::ensure_room(bridge)?;
        let nonce = NextMessage::<T>::get(bridge);
        if nonce == NextOutbound::<T>::get(bridge) {
            // The queue was empty: this message is its head from now.
            HeadSince::<T>::insert(bridge, Self::now());
        }
        NextMessage::<T>::insert(bridge, nonce.saturating_add(1));
        // The message has its place and its reserve. What is left decides the limit.
        match &mut message {
            Message::Credit { order_limit, .. } | Message::OrderLimit { limit: order_limit } => {
                *order_limit = Self::raise_order_limit(bridge)
            }
            Message::RegisterToken { .. }
            | Message::Limits { .. }
            | Message::NetuidLimit { .. }
            | Message::MintGamma { .. }
            | Message::RegisterBasket { .. } => {}
        }
        Outbox::<T>::insert(bridge, nonce, message);
        Self::deposit_event(Event::MessageQueued { bridge, nonce });
        Ok(())
    }

    /// Passes only if `bridge` can have one more message. The queue must have a place
    /// that neither a message in line nor an order slot takes ([`Config::MaxOutbox`]). And
    /// the bridge's account must hold the bridge's [`MessageReserve`] for every reserve
    /// in use and for one more ([`Pallet::backed`]). The hub queues nothing that it could
    /// not pay the transport for.
    ///
    /// Deferred messages take no place in the queue. So a bridge whose messages are
    /// deferred, because nobody pays what the transport charges, still has room.
    pub(crate) fn ensure_room(bridge: BridgeId) -> DispatchResult {
        let places = Self::in_line(bridge).saturating_add(Self::order_slots(bridge));
        ensure!(
            places < u64::from(T::MaxOutbox::get()),
            Error::<T>::OutboxFull
        );
        let reserve = MessageReserve::<T>::get(bridge).ok_or(Error::<T>::MessagesNotFunded)?;
        ensure!(
            Self::holds_reserve(bridge, reserve, Self::backed(bridge).saturating_add(1)),
            Error::<T>::MessagesNotFunded
        );
        Ok(())
    }

    /// Takes order `nonce` of `bridge`, the next one. An order below the bridge's order
    /// limit used an order slot: the place and the reserve that the hub kept for the slot
    /// are free for the order's answer from now. An order that is not below the limit
    /// was sent without a slot: the hub takes it only if its answer has room all the
    /// same.
    fn take_order(bridge: BridgeId, nonce: u64) -> DispatchResult {
        if nonce >= OrderLimit::<T>::get(bridge) {
            Self::ensure_room(bridge)?;
        }
        NextOrder::<T>::insert(bridge, nonce.saturating_add(1));
        Ok(())
    }

    /// How many order slots of `bridge` are out: the orders below the bridge's order
    /// limit that the hub has not taken yet. The portal holds them, or the limit that
    /// gives them is on its way to the portal, or an order that used one is on its way to
    /// the hub.
    pub fn order_slots(bridge: BridgeId) -> u64 {
        OrderLimit::<T>::get(bridge).saturating_sub(NextOrder::<T>::get(bridge))
    }

    /// Raises the order limit of `bridge` by the slots that the hub can give now
    /// ([`Pallet::grantable`]), and returns the limit. The limit never falls.
    fn raise_order_limit(bridge: BridgeId) -> u64 {
        let limit = OrderLimit::<T>::get(bridge);
        let more = Self::grantable(bridge);
        if more == 0 {
            return limit;
        }
        // New slots count from the next order that the hub takes, if a portal sent
        // orders beyond its limit.
        let limit = limit.max(NextOrder::<T>::get(bridge)).saturating_add(more);
        OrderLimit::<T>::insert(bridge, limit);
        Self::deposit_event(Event::OrderLimitRaised { bridge, limit });
        limit
    }

    /// How many more order slots the hub can give the portal of `bridge` now: what is
    /// missing of [`MaxOrderSlots`], as far as the bridge's queue has places and the
    /// bridge's account holds reserves beyond those in use.
    pub fn grantable(bridge: BridgeId) -> u64 {
        let Some(reserve) = MessageReserve::<T>::get(bridge) else {
            return 0;
        };
        let out = Self::order_slots(bridge);
        let missing = u64::from(MaxOrderSlots::<T>::get(bridge)).saturating_sub(out);
        let places = u64::from(T::MaxOutbox::get())
            .saturating_sub(Self::in_line(bridge))
            .saturating_sub(out);
        let in_use = u128::from(reserve.to_u64()).saturating_mul(u128::from(Self::backed(bridge)));
        let free = u128::from(Self::message_budget(bridge).to_u64()).saturating_sub(in_use);
        let affordable = free
            .checked_div(u128::from(reserve.to_u64()))
            .unwrap_or(u128::MAX);
        let room = u128::from(places).min(affordable);
        missing.min(u64::try_from(room).unwrap_or(u64::MAX))
    }

    /// Moves the head of the queue of `bridge` on from message `head`, which leaves the
    /// line. The next message, if there is one, is the head from this block.
    fn advance_head(bridge: BridgeId, head: u64) {
        NextOutbound::<T>::insert(bridge, head.saturating_add(1));
        HeadSince::<T>::insert(bridge, Self::now());
    }

    /// The number of this block.
    fn now() -> u32 {
        frame_system::Pallet::<T>::block_number()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// How many messages wait in the queue of `bridge`.
    fn in_line(bridge: BridgeId) -> u64 {
        NextMessage::<T>::get(bridge).saturating_sub(NextOutbound::<T>::get(bridge))
    }

    /// How many messages of `bridge` have not left: those in line and those deferred.
    pub fn waiting(bridge: BridgeId) -> u64 {
        Self::in_line(bridge).saturating_add(u64::from(Deferred::<T>::get(bridge)))
    }

    /// How many reserves of `bridge` are in use: one for each message that has not left,
    /// and one for each order slot that is out.
    pub fn backed(bridge: BridgeId) -> u64 {
        Self::waiting(bridge).saturating_add(Self::order_slots(bridge))
    }

    /// Whether the account of `bridge` can pay `reserve` for each of `messages` messages.
    fn holds_reserve(bridge: BridgeId, reserve: TaoBalance, messages: u64) -> bool {
        u128::from(Self::message_budget(bridge).to_u64())
            >= u128::from(reserve.to_u64()).saturating_mul(u128::from(messages))
    }

    /// Moves `amount` of `who`'s TAO into the account of `bridge`.
    pub(crate) fn pay_for_messages(
        who: &T::AccountId,
        bridge: BridgeId,
        amount: TaoBalance,
    ) -> DispatchResult {
        CurrencyOf::<T>::transfer(
            who,
            &Self::message_account(bridge),
            amount,
            Preservation::Expendable,
        )?;
        Self::deposit_event(Event::MessagesFunded {
            who: who.clone(),
            bridge,
            amount,
        });
        Ok(())
    }

    /// The name and symbol of the alpha token of `netuid`, from the identity the subnet
    /// published on chain.
    ///
    /// The name is the subnet's name. The symbol is its first run of ASCII letters and
    /// digits, in upper case, cut to what wallets show: "Chutes" gives `CHUTES` and
    /// "lium.io" gives `LIUM`. A subnet without a usable name is `Subnet 64` and `SN64`.
    pub fn token_identity(netuid: NetUid) -> (TokenName, TokenSymbol) {
        let published = T::Staking::subnet_name(netuid).unwrap_or_default();
        let symbol: Vec<u8> = published
            .iter()
            .skip_while(|byte| !byte.is_ascii_alphanumeric())
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .map(u8::to_ascii_uppercase)
            .take(MAX_TOKEN_SYMBOL as usize)
            .collect();
        // The name must still be text after it is cut to length.
        let name: Vec<u8> = core::str::from_utf8(&published)
            .unwrap_or_default()
            .chars()
            .filter(|character| !character.is_control())
            .scan(0usize, |length, character| {
                *length = length.saturating_add(character.len_utf8());
                (*length <= MAX_TOKEN_NAME as usize).then_some(character)
            })
            .collect::<alloc::string::String>()
            .into_bytes();
        if symbol.is_empty() || name.is_empty() {
            let number = alloc::format!("{}", u16::from(netuid));
            return (
                TokenName::truncate_from([b"Subnet ", number.as_bytes()].concat()),
                TokenSymbol::truncate_from([b"SN", number.as_bytes()].concat()),
            );
        }
        (
            TokenName::truncate_from(name),
            TokenSymbol::truncate_from(symbol),
        )
    }
}
