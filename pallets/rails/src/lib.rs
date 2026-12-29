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
//! - **Canonical TAO** on the spoke: shares of the TAO vault, which stakes on root at a
//!   hotkey of its own and earns through that hotkey's children (see [`tao`]). A share is
//!   worth more TAO as the stake earns; the number of tokens never changes.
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
//! A portal emits each order as an event. The bridge validators, which the admin registers
//! by the Ethereum addresses of their bridge keys ([`Pallet::add_bridge_authority`]), watch
//! the portals in their nodes' offchain workers ([`offchain`]). Each validator attests
//! each order once it is final on its chain ([`ChainConfirmations`]), in an unsigned
//! transaction signed with its bridge key ([`Pallet::attest`], [`transport`]). When the
//! threshold of validators ([`BridgeThreshold`]) attested the same body, the hub:
//!
//! 1. takes the order only if its nonce is the next of that bridge: each order settles
//!    once, in sequence. An order that the threshold attested out of turn waits and
//!    settles as soon as those before it did;
//! 2. runs the route in a storage layer. If any step fails (slippage, a cap, a deadline, a
//!    closed market), everything is rolled back and the spoke is told to return to the
//!    payer exactly what it took;
//! 3. records a [`Receipt`].
//!
//! An order that the hub cannot take now (it is paused, or the bridge's queue is full)
//! keeps its attestations, and the hub settles it once it can ([`Hooks::on_idle`]).
//!
//! ## How an answer leaves
//!
//! The hub puts each message for a spoke in that bridge's queue ([`Outbox`]), as a
//! Hyperlane message, and adds its id to its merkle tree, as Hyperlane's `MerkleTreeHook`
//! does ([`Tree`]). Once the block that queued it is final, the validators of the set that
//! was in force then sign its checkpoint ([`Signatures`]). A relayer, paid by the
//! operator, reads each message with its signatures ([`Pallet::relayable`]) and hands
//! it to the spoke's Mailbox, whose security module checks the signatures against the
//! validator set that the portal knows. When the threshold of validators saw the message
//! delivered, the hub deletes it. A message is delivered at most once: the Mailbox keeps
//! the ids that it delivered.
//!
//! The hub pays nothing for its messages, and nobody pays the hub for them.
//!
//! A change of the validator set ([`Pallet::add_bridge_authority`],
//! [`Pallet::remove_bridge_authority`], [`Pallet::set_bridge_threshold`]) starts a new
//! epoch and queues the new set for every portal, signed by the set before the change.
//!
//! Every bridge starts disabled, on Bittensor and on its chain. The admin starts it
//! ([`Pallet::start`]): every bridge, those of one chain, or one. The start goes to the
//! portal as a message. Before its start a bridge takes no order and is sent nothing but
//! validator sets.
//!
//! ## Order slots: what a spoke may send
//!
//! A spoke must not take a payer's funds for an order that the hub cannot answer. So the
//! hub tells the portal of each bridge how far its orders may go: the bridge's order
//! limit ([`OrderLimit`]). The portal sends the orders whose nonce is below the limit,
//! and no other. Each order below the limit that the hub has not taken yet is an order
//! slot that is out ([`Pallet::order_slots`]). A slot is the hub's promise to answer one
//! order: the hub has set aside a place in the bridge's queue for that answer.
//!
//! The limit goes to the portal with the hub's messages. Each payment that the hub queues
//! for a portal first raises the limit, as far as [`MaxOrderSlots`] and the queue have
//! room, and takes the limit along. The limit is a total, not a number of new slots, and
//! the hub never lowers it. The portal keeps the highest limit that it has seen. So a
//! message that is late costs the portal nothing: the next message says the same or
//! more, and no slot counts twice. When a portal is short of slots and no payment is on
//! its way, anyone can have the hub send the limit in a message of its own
//! ([`Pallet::grant_slots`]).
//!
//! So every order that a portal sends has a place for its answer, whether the hub
//! settles the order or refunds it. If the hub's messages are not delivered, the queue
//! fills, the portal runs out of slots and takes no more orders, and the hub takes no
//! more payments to that spoke: the bridge stops until the queue drains. Its payers keep
//! their funds.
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
//!   [`Config::LimitPeriod`] blocks, one hour. A round trip through tUSD nets in the
//!   chain's windows, against round trips only, and every message also counts in full
//!   in a window of three times the chain's rate that netting never lowers
//!   ([`GrossWindows`], see [`limits`]).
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
//! 1. [`TaoShares`] equals the sum of [`TaoSupply`].
//! 2. `Markets(n).shares` equals the sum of `AlphaSupply(n, ·)`.
//! 3. The hub tells a spoke to mint a canonical token only when it added as much to that
//!    spoke's supply, and takes a burned token only up to that supply.
//! 4. An order nonce is settled at most once, and a message nonce is issued at most once.
//! 5. An order settles only when the threshold of the bridge validators attested the same
//!    body for it.
//! 6. A message leaves [`Outbox`] only when the threshold of the bridge validators saw it
//!    delivered, and [`Pending`] counts the messages in it.
//! 7. For each order slot that is out, the bridge's queue keeps a place, on top of those
//!    of the messages that have not been delivered.
//! 8. The order limit of a bridge never falls, and no message of the bridge carries a
//!    limit above it. So a portal that keeps the highest limit it has seen holds no slot
//!    that the hub does not count, in whatever order the messages arrive, and however
//!    often a limit is sent.
//! 9. The order slots of a bridge that are out are fewer than the places of its queue.
//!    So an empty queue always has a place for a message of the order limit.
//! 10. The leaves of the hub's merkle tree are the ids of its messages, in the order it
//!     queued them, and the root in each message's record is the tree's root with it.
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
pub mod markets;
#[cfg(test)]
mod mock;
pub mod offchain;
pub mod router;
pub mod runtime_api;
pub mod tao;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_baskets;
#[cfg(test)]
mod tests_limits;
#[cfg(test)]
mod tests_markets;
pub mod totals;
pub mod transport;
pub mod types;
pub mod validator_baskets;
pub mod weights;
pub mod wire;

use alloc::{boxed::Box, vec::Vec};
use frame_support::{
    PalletId,
    dispatch::DispatchErrorWithPostInfo,
    pallet_prelude::*,
    storage::with_storage_layer,
    traits::{Contains, EnsureOrigin, UnixTime, fungible::Inspect},
};
use frame_system::{offchain::CreateBare, pallet_prelude::*};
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
pub type CurrencyOf<T> = <T as pallet_liquidity_book::Config>::Currency;

/// The most portals of one chain that the hub serves: each has a bridge of its own. A
/// change of the chain's limits queues a message for each of them.
pub const MAX_CHAIN_PORTALS: u32 = 8;

/// The order slots of a bridge until the admin sets them ([`MaxOrderSlots`]).
pub const DEFAULT_ORDER_SLOTS: u32 = 16;

/// The fewest blocks between two harvests of the TAO vault by the call: an hour.
pub const MIN_TAO_HARVEST_GAP: u32 = 300;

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
        frame_system::Config<RuntimeCall: From<Call<Self>>>
        + pallet_tusd::Config
        + pallet_liquidity_book::Config
        + CreateBare<Call<Self>>
    {
        /// Staking at index hotkeys and spending gamma, over the subtensor pallet.
        type Staking: RailsStaking<Self::AccountId>;

        /// The clock that order deadlines are read against.
        type Time: UnixTime;

        /// Sets the bridge validators and the guardian, starts bridges, opens markets, sets
        /// caps, lifts a pause.
        type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// May pause the hub, and nothing else.
        type PauseOrigin: EnsureOrigin<Self::RuntimeOrigin>;

        /// Derives the accounts of the hub.
        #[pallet::constant]
        type PalletId: Get<PalletId>;

        /// The places in the queue of one bridge: for the messages that wait in it, and
        /// for the answers to the orders that the bridge's order slots allow. The slots
        /// never take every place ([`MaxOrderSlots`] is below this). A message keeps its
        /// place until the bridge validators saw it delivered.
        #[pallet::constant]
        type MaxOutbox: Get<u32>;

        /// The hub's domain in Hyperlane's messages: the origin of every message that it
        /// sends to a portal.
        #[pallet::constant]
        type HubDomain: Get<u32>;
        /// The most attestations of bridge validators in one block.
        #[pallet::constant]
        type MaxAttestationsPerBlock: Get<u32>;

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

        /// The least TAO that a harvest must bring: at a validator of a basket's list, and
        /// at the TAO hotkey while the TAO vault has stake there.
        ///
        /// A claim of the staking pallet uses up all that the claimant earned at the
        /// hotkey, and pays nothing for the parts of it that are too small to sell: those
        /// stay in the hotkey's fund, for its other stakers. The smaller the claim, the
        /// larger that part. Anyone can send a harvest, so the hub takes none that uses up
        /// what a basket or the TAO vault earned and brings less than this.
        #[pallet::constant]
        type MinHarvest: Get<TaoBalance>;

        /// The fee of a chain whose admin set none, in basis points: what the hub keeps, in
        /// tUSD for the treasury ([`Pallet::treasury_account`]), of a deposit of the
        /// stablecoin for tUSD on Bittensor and of an exit of tUSD to the stablecoin
        /// ([`TusdFee`]).
        #[pallet::constant]
        type DefaultTusdFee: Get<u16>;

        /// Weights of this pallet's calls.
        type WeightInfo: WeightInfo;
    }

    /// The limits of a chain that has none of its own yet.
    #[pallet::type_value]
    pub fn PhaseOneLimits() -> ChainLimits {
        ChainLimits::PHASE_ONE
    }

    /// The fee of a chain whose admin set none ([`Config::DefaultTusdFee`]).
    #[pallet::type_value]
    pub fn DefaultTusdFee<T: Config>() -> u16 {
        T::DefaultTusdFee::get()
    }

    /// The order slots of a bridge whose admin set none: well below the places of the
    /// queue ([`Config::MaxOutbox`]).
    #[pallet::type_value]
    pub fn DefaultOrderSlots() -> u32 {
        DEFAULT_ORDER_SLOTS
    }

    /// ITEM --> account | The account that may pause the rails and nothing else.
    #[pallet::storage]
    pub type Guardian<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

    /// ITEM --> bool | While set, the hub settles no order and queues no message.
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

    /// DMAP ( bridge, nonce ) --> OutboundRecord | The messages to the bridge's portal
    /// that the threshold of bridge validators has not yet seen delivered.
    #[pallet::storage]
    pub type Outbox<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, OutboundRecord, OptionQuery>;

    /// MAP ( bridge ) --> count | How many messages of the bridge are in [`Outbox`].
    #[pallet::storage]
    pub type Pending<T> = StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery>;

    /// DMAP ( bridge, nonce ) --> signatures | The signatures of the checkpoint of a
    /// message, each with the position of its validator in the message's set.
    #[pallet::storage]
    pub type Signatures<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        BridgeId,
        Twox64Concat,
        u64,
        BoundedVec<(u8, [u8; 65]), ConstU32<MAX_AUTHORITIES>>,
        ValueQuery,
    >;

    /// DMAP ( bridge, nonce ) --> validators | The validators that attested that a
    /// message was delivered.
    #[pallet::storage]
    pub type Deliveries<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, Voters, ValueQuery>;

    /// ITEM --> MerkleTree | The tree of every message that the hub sent, as Hyperlane's
    /// `MerkleTreeHook` keeps it.
    #[pallet::storage]
    pub type Tree<T> = StorageValue<_, MerkleTree, ValueQuery>;

    /// ITEM --> addresses | The bridge validators: the Ethereum addresses of their bridge
    /// keys. Only the admin changes them.
    #[pallet::storage]
    pub type BridgeAuthorities<T> = StorageValue<_, Authorities, ValueQuery>;

    /// MAP ( bridge key ) --> ML-DSA-65 key | The post-quantum key of a bridge validator,
    /// known by the address of its bridge key. See [`AttestationPolicy`].
    #[pallet::storage]
    pub type PqKeys<T> = StorageMap<_, Twox64Concat, H160, PqKey, OptionQuery>;

    /// ITEM --> AttestationPolicy | Which proofs of attestation the hub takes. Secp256k1
    /// until the admin sets another.
    #[pallet::storage]
    pub type AttestationPolicyOf<T> = StorageValue<_, AttestationPolicy, ValueQuery>;

    /// ITEM --> count | How many bridge validators must agree: from one to their number.
    #[pallet::storage]
    pub type BridgeThreshold<T> = StorageValue<_, u32, ValueQuery>;

    /// ITEM --> epoch | How often the set of bridge validators or the threshold changed.
    #[pallet::storage]
    pub type AuthorityEpoch<T> = StorageValue<_, u32, ValueQuery>;

    /// MAP ( epoch ) --> AuthoritySet | The sets of recent epochs: the messages that a set
    /// signed are checked against it until they are delivered.
    #[pallet::storage]
    pub type AuthoritySets<T> = StorageMap<_, Twox64Concat, u32, AuthoritySet, OptionQuery>;

    /// MAP ( bridge ) --> count | The changes of the validator set among the messages of
    /// the bridge that wait. They take places beyond the queue's size, so that no order
    /// slot loses the place promised to its answer.
    #[pallet::storage]
    pub type PendingSetChanges<T> = StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery>;

    /// MAP ( bridge ) --> (below, heir) | The epochs that `retire_epochs` retired for the
    /// portal of the bridge: a message of an epoch below `below` is signed by the set of
    /// `heir`. The portal's `RailsIsm` keeps the same pair.
    #[pallet::storage]
    pub type RetiredEpochs<T> = StorageMap<_, Twox64Concat, BridgeId, (u32, u32), OptionQuery>;

    /// DMAP ( bridge, nonce ) --> validators | Who attested an order of the bridge.
    #[pallet::storage]
    pub type OrderVoters<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, Voters, ValueQuery>;

    /// NMAP ( bridge, nonce, hash ) --> validators | Who attested an order with a body
    /// of this hash.
    #[pallet::storage]
    pub type OrderVotes<T> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, BridgeId>,
            NMapKey<Twox64Concat, u64>,
            NMapKey<Identity, H256>,
        ),
        Voters,
        ValueQuery,
    >;

    /// NMAP ( bridge, nonce, hash ) --> body | The bodies of the orders that validators
    /// attested.
    #[pallet::storage]
    pub type OrderBodies<T> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, BridgeId>,
            NMapKey<Twox64Concat, u64>,
            NMapKey<Identity, H256>,
        ),
        OrderBody,
        OptionQuery,
    >;

    /// DMAP ( bridge, nonce ) --> hash | The orders that the threshold attested, by the
    /// hash of their body, waiting for the hub to settle them in sequence.
    #[pallet::storage]
    pub type ReadyOrders<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, u64, H256, OptionQuery>;

    /// ITEM --> count | The attestations in this block.
    #[pallet::storage]
    pub type AttestationsInBlock<T> = StorageValue<_, u32, ValueQuery>;

    /// MAP ( chain ) --> Confirmations | How long the bridge validators wait on the chain.
    #[pallet::storage]
    pub type ChainConfirmations<T> =
        StorageMap<_, Twox64Concat, OriginChain, Confirmations, ValueQuery>;

    /// MAP ( bridge ) --> address | The Hyperlane Mailbox on the bridge's chain that
    /// delivers the hub's messages to its portal.
    #[pallet::storage]
    pub type BridgeMailbox<T> = StorageMap<_, Twox64Concat, BridgeId, H160, OptionQuery>;

    /// MAP ( bridge ) --> nonce | The order limit of the bridge: its portal may send the
    /// orders whose nonce is below it. The hub raises it and never lowers it, and each
    /// payment to the portal takes it along. The orders below the limit that the hub has
    /// not taken yet are the bridge's order slots that are out ([`Pallet::order_slots`]).
    /// For each, the hub keeps a place in the bridge's queue and a reserve in the bridge's
    /// account, so an order that used a slot always has its answer paid for.
    #[pallet::storage]
    pub type OrderLimit<T> = StorageMap<_, Twox64Concat, BridgeId, u64, ValueQuery>;

    /// MAP ( bridge ) --> count | The most order slots of the bridge that are out at one
    /// time: [`DEFAULT_ORDER_SLOTS`] until the admin sets it. While it is zero the hub
    /// does not raise the bridge's order limit, and the portal takes no order.
    #[pallet::storage]
    pub type MaxOrderSlots<T> =
        StorageMap<_, Twox64Concat, BridgeId, u32, ValueQuery, DefaultOrderSlots>;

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

    /// MAP ( bridge ) --> shares | Canonical TAO outstanding on the bridge's spoke: shares
    /// of the TAO vault ([`crate::tao`]), with 9 decimals.
    #[pallet::storage]
    pub type TaoSupply<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, ValueQuery>;

    /// MAP ( bridge ) --> TAO | The most TAO that the canonical TAO of the bridge's spoke
    /// may be worth.
    #[pallet::storage]
    pub type TaoCap<T> = StorageMap<_, Twox64Concat, BridgeId, TaoBalance, ValueQuery>;

    /// The shares of the TAO vault, on all bridges together.
    #[pallet::storage]
    pub type TaoShares<T> = StorageValue<_, u64, ValueQuery>;

    /// What the TAO vault's last harvests locked, and when: as [`Basket::locked`].
    #[pallet::storage]
    pub type TaoLocked<T> = StorageValue<_, (TaoBalance, u32), ValueQuery>;

    /// Every how many blocks the hub harvests the TAO vault on idle. Zero: only by
    /// [`Pallet::harvest_tao`].
    #[pallet::storage]
    pub type TaoHarvestPeriod<T> = StorageValue<_, u32, ValueQuery>;

    /// The block of the TAO vault's last harvest.
    #[pallet::storage]
    pub type TaoHarvestedAt<T> = StorageValue<_, u32, ValueQuery>;

    /// ITEM --> bool | While set, the hub settles only the orders of the payers on
    /// [`BetaAllowlist`] and refunds the others, as every order that it cannot settle.
    /// The portals do not check the list.
    #[pallet::storage]
    pub type BetaAllowlistEnabled<T> = StorageValue<_, bool, ValueQuery>;

    /// MAP ( payer ) --> () | The EVM addresses whose orders the hub settles while
    /// [`BetaAllowlistEnabled`] is set: the soft launch of the bridge.
    #[pallet::storage]
    pub type BetaAllowlist<T> = StorageMap<_, Twox64Concat, H160, (), OptionQuery>;

    /// ITEM --> TotalsPolicy | When the hub sends the totals of a token.
    #[pallet::storage]
    pub type TotalsPolicyOf<T> = StorageValue<_, TotalsPolicy, ValueQuery>;

    /// MAP ( asset ) --> (block, rate) | When the hub last sent the totals of the token of
    /// `asset`, and what one share was worth then, times `RATE_SCALE`. A rate of
    /// [`totals::UNDELIVERED_RATE`]: a spoke with the token missed them.
    #[pallet::storage]
    pub type ReportedTotals<T> =
        StorageMap<_, Blake2_128Concat, SpokeAsset, (u32, u128), OptionQuery>;

    /// ITEM --> [TotalsEntry] | Totals that a walk found due and that wait for the walk to
    /// finish, so that one message carries them all.
    #[pallet::storage]
    pub type PendingTotals<T> =
        StorageValue<_, BoundedVec<TotalsEntry, ConstU32<MAX_TOTALS_ENTRIES>>, ValueQuery>;

    /// ITEM --> netuid | The next netuid whose totals the walk looks at.
    #[pallet::storage]
    pub type TotalsWalk<T> = StorageValue<_, u16, ValueQuery>;

    /// ITEM --> basket | The last basket whose totals the walk looked at: the next round
    /// of the walk goes on after it, so that every basket has its turn.
    #[pallet::storage]
    pub type TotalsBasketWalk<T> = StorageValue<_, BasketId, OptionQuery>;

    /// MAP ( market ) --> Market | The markets of alpha tokens, by the id that the spokes
    /// know them by. The first market of a netuid has the netuid as its id; a market for a
    /// later registration of the netuid has an id from [`NextMarketId`], and
    /// [`MarketSubnet`] names its netuid.
    #[pallet::storage]
    pub type Markets<T> = StorageMap<_, Twox64Concat, NetUid, Market, OptionQuery>;

    /// MAP ( market ) --> netuid | The netuid of each market whose id is not its netuid.
    #[pallet::storage]
    pub type MarketSubnet<T> = StorageMap<_, Twox64Concat, NetUid, NetUid, OptionQuery>;

    /// MAP ( netuid ) --> market | The market of the netuid's latest registration, where its
    /// id is not the netuid.
    #[pallet::storage]
    pub type CurrentMarket<T> = StorageMap<_, Twox64Concat, NetUid, NetUid, OptionQuery>;

    #[pallet::type_value]
    pub fn DefaultNextMarketId() -> u16 {
        u16::MAX
    }

    /// ITEM --> id | The id of the next market for a netuid registered again. Ids count down
    /// from the top of the netuids, so that no netuid takes one.
    #[pallet::storage]
    pub type NextMarketId<T> = StorageValue<_, u16, ValueQuery, DefaultNextMarketId>;

    /// MAP ( netuid ) --> TAO | What the dissolution of the market's subnet paid the alpha
    /// vault for its stake there and the subnet's tokens have not redeemed yet. Their
    /// shares divide it.
    #[pallet::storage]
    pub type DissolvedPot<T> = StorageMap<_, Identity, NetUid, TaoBalance, ValueQuery>;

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

    /// MAP ( chain ) --> basis points | What the hub keeps, in tUSD for the treasury, of a
    /// deposit of the chain's stablecoin for tUSD on Bittensor, and of an exit of tUSD to
    /// the stablecoin on the chain: each leg of a round trip through tUSD pays it. A
    /// chain that the admin has set none for has [`Config::DefaultTusdFee`].
    #[pallet::storage]
    pub type TusdFee<T: Config> =
        StorageMap<_, Twox64Concat, OriginChain, u16, ValueQuery, DefaultTusdFee<T>>;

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

    /// DMAP ( chain, direction ) --> RateWindow | What the legs of round trips through
    /// tUSD in `direction` counted in the chain's window of `direction` ([`ChainWindows`]),
    /// under the chain's hourly rate: a leg of the other direction may take back this
    /// much of that window, and no more. Only such legs fill it and take from it
    /// ([`Pallet::count_netted`]), so a round trip never takes back room that other
    /// routes used.
    #[pallet::storage]
    pub type RoundTripWindows<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        OriginChain,
        Twox64Concat,
        Direction,
        RateWindow,
        ValueQuery,
    >;

    /// DMAP ( chain, direction ) --> RateWindow | What every message of the chain's
    /// bridges carried in `direction`, at its full amount, under
    /// [`limits::GROSS_HOURLY_FACTOR`] times the chain's hourly rate. Netting never takes
    /// from it: it bounds what round trips through tUSD move in an hour.
    #[pallet::storage]
    pub type GrossWindows<T> = StorageDoubleMap<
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

    /// The rules by which the hub opens and lists the markets of subnets by itself.
    #[pallet::storage]
    pub type MarketRulesOf<T> = StorageValue<_, MarketRules, ValueQuery>;

    /// MAP ( netuid ) --> () | The subnets whose markets the hub neither opens nor sells:
    /// their holders can still sell.
    #[pallet::storage]
    pub type MarketBlocklist<T> = StorageMap<_, Twox64Concat, NetUid, (), OptionQuery>;

    /// MAP ( netuid ) --> generation | A block that the admin set for the subnet that
    /// lives at a netuid registered again, before its market opened: the market of a new
    /// id that it gets opens blocked.
    #[pallet::storage]
    pub type EarlyMarketBlocks<T> = StorageMap<_, Twox64Concat, NetUid, u64, OptionQuery>;

    /// DMAP ( netuid, chain ) --> (generation, hourly) | As [`EarlyMarketBlocks`], for the
    /// hourly rate of the chain's deposits into the subnet: it is the market's rate once
    /// the market opens, and the portals hear of it then.
    #[pallet::storage]
    pub type EarlyNetuidLimits<T> = StorageDoubleMap<
        _,
        Twox64Concat,
        NetUid,
        Twox64Concat,
        OriginChain,
        (u64, Option<TusdBalance>),
        OptionQuery,
    >;

    /// The netuid that the walk of the markets looks at next.
    #[pallet::storage]
    pub type MarketWalk<T> = StorageValue<_, u16, ValueQuery>;

    /// DMAP ( bridge, netuid ) --> block | When the hub last renamed the token of the
    /// market on the bridge. A subnet may change its name as often as it likes; the hub
    /// renames the token at most once a [`markets::RENAME_INTERVAL`], since each rename is
    /// a message that takes a place in the queue and that the relayer pays to deliver.
    #[pallet::storage]
    pub type TokenRenamedAt<T> =
        StorageDoubleMap<_, Twox64Concat, BridgeId, Twox64Concat, NetUid, u32, OptionQuery>;

    /// MAP ( bridge ) --> hash | The keccak hash of the creation code of the alpha token
    /// that the portal of the bridge creates: with the portal's address it gives where
    /// each token will be. The hub lists no market on a bridge by itself without it.
    #[pallet::storage]
    pub type AlphaTokenCode<T> = StorageMap<_, Twox64Concat, BridgeId, H256, OptionQuery>;

    /// The rules by which the hub opens and lists the baskets of root validators by
    /// itself.
    #[pallet::storage]
    pub type BasketRulesOf<T> = StorageValue<_, BasketRules, ValueQuery>;

    /// MAP ( hotkey ) --> basket | The basket of each root validator that has one: TAO
    /// staked at that validator alone. A validator that swaps its hotkey keeps its basket
    /// under the new hotkey.
    #[pallet::storage]
    pub type ValidatorBaskets<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, BasketId, OptionQuery>;

    /// MAP ( uid ) --> basket | The basket of the validator that the walk last saw at
    /// each uid of root. A swapped hotkey takes the uid of the old one: so the hub knows
    /// whose basket a new hotkey continues.
    #[pallet::storage]
    pub type RootUidBaskets<T> = StorageMap<_, Twox64Concat, u16, BasketId, OptionQuery>;

    /// MAP ( hotkey ) --> () | The root validators that the hub opens no basket for and
    /// whose basket takes no purchase: its holders can still sell.
    #[pallet::storage]
    pub type BasketBlocklist<T: Config> =
        StorageMap<_, Blake2_128Concat, T::AccountId, (), OptionQuery>;

    /// MAP ( symbol ) --> basket | The symbols that baskets have taken: each is one
    /// basket's.
    #[pallet::storage]
    pub type BasketSymbols<T> = StorageMap<_, Blake2_128Concat, TokenSymbol, BasketId, OptionQuery>;

    /// The number that the next basket the hub opens takes, if it is free.
    #[pallet::storage]
    pub type NextBasketId<T> = StorageValue<_, BasketId, ValueQuery>;

    /// The place in the list of root uids that the walk of the baskets looks at next.
    #[pallet::storage]
    pub type BasketWalk<T> = StorageValue<_, u16, ValueQuery>;

    /// MAP ( bridge ) --> address | The code of the basket token that the portal of the
    /// bridge clones for each basket (EIP-1167): with the portal's address it gives where
    /// each basket's token will be. The hub lists no basket on a bridge by itself without
    /// it.
    #[pallet::storage]
    pub type BasketTokenCode<T> = StorageMap<_, Twox64Concat, BridgeId, H160, OptionQuery>;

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
        /// An account on Bittensor paid for something delivered on a spoke.
        BridgedOut {
            who: T::AccountId,
            bridge: BridgeId,
            source: NativeAsset,
            amount: u64,
            destination: Destination<T::AccountId>,
            amount_out: u64,
        },
        /// Message `nonce` was queued for the portal of `bridge`, as Hyperlane message
        /// `id`, the leaf `leaf` of the hub's tree.
        MessageQueued {
            bridge: BridgeId,
            nonce: u64,
            id: H256,
            leaf: u32,
        },
        /// The order limit of `bridge` was raised: the bridge's portal may send the orders
        /// whose nonce is below `limit`. The message that is queued next takes it there.
        OrderLimitRaised { bridge: BridgeId, limit: u64 },
        /// The most order slots of `bridge` that are out at one time was set.
        MaxOrderSlotsSet { bridge: BridgeId, max: u32 },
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
        /// A subnet's market was opened, by the admin or by the hub itself.
        MarketOpened {
            netuid: NetUid,
            generation: u64,
            automatic: bool,
            /// The id that the spokes know the market by: the netuid, or for a later
            /// registration of the netuid, an id of its own.
            market: NetUid,
        },
        /// The alpha token of `netuid` on the spoke of `bridge` takes a new name.
        TokenRenamed {
            bridge: BridgeId,
            netuid: NetUid,
            name: TokenName,
        },
        /// The rules of the markets that the hub opens itself were set.
        MarketRulesSet { rules: MarketRules },
        /// The admin blocked or unblocked the market of a subnet.
        MarketBlocked { netuid: NetUid, blocked: bool },
        /// The hash of the creation code of the alpha tokens of a bridge's portal was set.
        AlphaTokenCodeSet { bridge: BridgeId, code: H256 },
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
        /// The hub opened the basket of a root validator.
        BasketOpened {
            basket: BasketId,
            validator: T::AccountId,
            cap: TaoBalance,
        },
        /// A root validator swapped its hotkey, and its basket followed it: the basket's
        /// stake is at the new hotkey.
        BasketFollowedHotkey {
            basket: BasketId,
            from: T::AccountId,
            to: T::AccountId,
        },
        /// The admin set the rules by which the hub opens baskets.
        BasketRulesSet { rules: BasketRules },
        /// The admin put a validator on the blocklist of the baskets or took it off.
        BasketBlocklistSet {
            validator: T::AccountId,
            blocked: bool,
        },
        /// The admin set the code of the basket token of a bridge.
        BasketTokenCodeSet { bridge: BridgeId, code: H160 },
        /// The cap on a basket's stake was set.
        BasketCapSet { basket: BasketId, cap: TaoBalance },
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
        /// The TAO vault claimed what its stake earned: it holds `tao` more. It enters the
        /// index over one basket period, and the bridges were sent the totals.
        TaoHarvested { tao: TaoBalance },
        /// The TAO of the old reserve moved to the TAO vault, and the canonical TAO of
        /// the bridges became `shares` of it.
        TaoReserveAdopted { tao: TaoBalance, shares: u64 },
        /// The TAO vault is harvested on idle every `period` blocks; zero: never.
        TaoHarvestPeriodSet { period: u32 },
        /// The hub serves only the payers on the beta allowlist, or, if not `enabled`,
        /// everyone.
        BetaAllowlistSet { enabled: bool },
        /// `count` payers were put on the beta allowlist, or taken off it if not
        /// `allowed`.
        BetaPayersSet { count: u32, allowed: bool },
        /// The bridge validators or their threshold changed: a new epoch.
        BridgeAuthoritiesSet {
            epoch: u32,
            validators: Authorities,
            threshold: u32,
        },
        /// A bridge validator attested order `nonce` of `bridge`.
        OrderAttested {
            bridge: BridgeId,
            nonce: u64,
            validator: H160,
        },
        /// The threshold of bridge validators attested order `nonce` of `bridge`.
        OrderAccepted { bridge: BridgeId, nonce: u64 },
        /// A bridge validator signed message `nonce` of `bridge`.
        MessageSigned {
            bridge: BridgeId,
            nonce: u64,
            validator: H160,
        },
        /// The threshold of bridge validators saw message `nonce` of `bridge` delivered,
        /// and the hub dropped it.
        MessageDelivered { bridge: BridgeId, nonce: u64 },
        /// The bridge was started: it takes orders from now.
        BridgeStarted { bridge: BridgeId },
        /// How long the bridge validators wait on `chain` was set.
        ConfirmationsSet {
            chain: OriginChain,
            confirmations: Confirmations,
        },
        /// The Mailbox that delivers the hub's messages to the portal of `bridge` was set.
        BridgeMailboxSet { bridge: BridgeId, mailbox: H160 },
        /// The interest of the vault of `bridge`'s spoke became `tusd` of the protocol's
        /// liquidity in the pool.
        InterestAdded { bridge: BridgeId, tusd: TusdBalance },
        /// When the hub sends the totals of the tokens was set.
        TotalsPolicySet { policy: TotalsPolicy },
        /// The totals of `count` tokens were sent to the spokes that have them.
        TotalsReported { count: u32 },
        /// The post-quantum key of a bridge validator was set, or removed.
        PqKeySet { validator: H160, set: bool },
        /// The hub takes these proofs of attestation from now on.
        AttestationPolicySet { policy: AttestationPolicy },
        /// The `messages` to the portal of `bridge` that sets of epochs below `below`
        /// signed are signed by the set of epoch `heir` from now.
        EpochsRetired {
            bridge: BridgeId,
            below: u32,
            heir: u32,
            messages: u32,
        },
        /// The fee of a round trip through tUSD on `chain` was set, in basis points.
        TusdFeeSet {
            chain: OriginChain,
            basis_points: u16,
        },
        /// The hub kept `tusd` for the treasury of a deposit for tUSD or of an exit of tUSD
        /// at `bridge`.
        TusdFeeTaken { bridge: BridgeId, tusd: TusdBalance },
        /// The admin paid `tusd` of the treasury to `to`.
        TreasuryPaid { to: T::AccountId, tusd: TusdBalance },
    }

    #[pallet::error]
    pub enum Error<T> {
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
        /// The market takes sales only: its subnet's pool is too thin, or the admin
        /// blocked it.
        MarketSalesOnly,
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
        /// Arithmetic overflowed.
        Overflow,
        /// The bridge has no order slot that a message could tell its portal of: none is
        /// out, and the hub can give none. The admin allows none, or the bridge's queue or
        /// account has no room for one.
        NoSlotsToGrant,
        /// The order slots would take every place of the bridge's queue. One place at
        /// least stays free of them ([`Config::MaxOutbox`]), so that the hub can always
        /// queue a message of the order limit when the queue is empty.
        TooManyOrderSlots,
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
        /// The basket takes no order, harvest or rebalance until the walk of the baskets
        /// follows the validator to the hotkey that holds the stake.
        BasketImpaired,
        /// The account of a basket with this number stakes somewhere already: someone
        /// sent stake to it. The basket opens under another number.
        BasketAccountInUse,
        /// The claim would use up what the basket earned at the validator, or the TAO vault
        /// at its hotkey, and bring less than the least for a harvest. Too much of it would
        /// stay with the other stakers there. The harvest waits until more is earned.
        HarvestTooSmall,
        /// The threshold must be at least one and at most the number of bridge validators.
        InvalidThreshold,
        /// The bridge validator is registered already.
        AuthorityExists,
        /// There is no such bridge validator.
        AuthorityUnknown,
        /// No more bridge validators fit in a set.
        TooManyAuthorities,
        /// The hub's merkle tree is full.
        TreeFull,
        /// The bridge was started already.
        AlreadyStarted,
        /// The TAO vault has shares already: the old reserve was adopted.
        TaoReserveAdopted,
        /// The attestation is not one that the hub takes now: its signer is not a bridge
        /// validator, it was given before, or it is about nothing that waits.
        InvalidAttestation,
        /// The payer is not on the beta allowlist.
        NotAllowlisted,
        /// The basket takes sales only: its validator left root or is on the blocklist,
        /// or the basket holds more than one validator, as the baskets the admin opened
        /// before the hub opened them by itself.
        BasketClosed,
        /// The last bridge validator cannot be removed: no set could sign the message that
        /// tells the portals, and a portal takes no set without a validator.
        LastAuthority,
        /// No bridge validator is set: no message could be signed.
        NoAuthorities,
        /// The TAO vault was harvested too recently.
        HarvestTooSoon,
        /// The policy asks for post-quantum signatures, and a bridge validator has no
        /// post-quantum key.
        PqKeyMissing,
        /// No market id is left for a netuid registered again.
        NoMarketId,
        /// A change of the validator set to the portal is not delivered yet: the portal
        /// would not know the heir.
        SetChangePending,
        /// The epochs to retire are not above the ones retired before.
        AlreadyRetired,
        /// A bridge validator's key is the zero address, or is in the set twice.
        InvalidAuthority,
        /// Canonical TAO is registered on as many bridges as the hub reports its totals to
        /// ([`crate::types::MAX_TAO_BRIDGES`]).
        TooManyTaoBridges,
        /// A fee is more than the whole amount: above 10,000 basis points.
        InvalidFee,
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
                Self::alpha_vault(),
                Self::hook_account(),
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

        fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
            AttestationsInBlock::<T>::kill();
            T::DbWeight::get().writes(1)
        }

        /// Settles the orders that the threshold attested and that wait for an earlier
        /// one, as far as the block has room.
        fn on_idle(_n: BlockNumberFor<T>, remaining: Weight) -> Weight {
            // A paused hub settles no order and queues no message: none of the walks run,
            // since each of them can queue messages to the spokes.
            let check = T::DbWeight::get().reads(1);
            if remaining.any_lt(check) {
                return Weight::zero();
            }
            if Paused::<T>::get() {
                return check;
            }
            let settled = Self::settle_ready(remaining.saturating_sub(check)).saturating_add(check);
            let walked = Self::walk_markets(remaining.saturating_sub(settled));
            let used = settled.saturating_add(walked);
            let used = used.saturating_add(Self::walk_baskets(remaining.saturating_sub(used)));
            let used =
                used.saturating_add(Self::harvest_tao_on_idle(remaining.saturating_sub(used)));
            used.saturating_add(Self::report_totals_on_idle(remaining.saturating_sub(used)))
        }

        /// The bridge validator: watches the portals and signs the hub's messages. See
        /// [`crate::offchain`].
        fn offchain_worker(n: BlockNumberFor<T>) {
            crate::offchain::run::<T>(n);
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        #![deny(clippy::expect_used)]

        /// Pays `amount` of the signer's TAO or tUSD for `destination`, delivered on the
        /// spoke of `bridge`: the stablecoin, canonical TAO or an alpha token. Fails as a
        /// whole if it would deliver less than `min_out`.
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
            let amount_out =
                Self::route_native(&who, bridge, source, amount, &destination, min_out)?;
            Self::deposit_event(Event::BridgedOut {
                who,
                bridge,
                source,
                amount,
                destination,
                amount_out,
            });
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
            // The hub reports the totals of sTAO to at most `MAX_TAO_BRIDGES` bridges: a
            // bridge past them would hold a token whose rate never moves.
            if asset == SpokeAsset::Tao && !Tokens::<T>::contains_key(bridge, asset) {
                let listed = Tokens::<T>::iter_keys()
                    .filter(|(_, listed)| *listed == SpokeAsset::Tao)
                    .count();
                ensure!(
                    listed < crate::types::MAX_TAO_BRIDGES as usize,
                    Error::<T>::TooManyTaoBridges
                );
            }
            let token = match (asset, stable) {
                (SpokeAsset::Tao, _) => named(b"Staked TAO", b"sTAO"),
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
            Self::do_open_market(netuid, cap, false)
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
            Self::do_list_market(netuid, bridge, address)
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

        /// Passes over the next order of `bridge` without reading it, so that the orders
        /// behind it can settle. For an order that the validators cannot agree on or the hub cannot decode: what its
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
            // What the validators sent for it would otherwise stay: no order settles it.
            Self::forget_order(bridge, nonce);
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
            // The hub serves the bridge only from its start: `start` sends the slots of
            // a bridge that is not started yet.
            MaxOrderSlots::<T>::insert(bridge, max);
            Self::deposit_event(Event::MaxOrderSlotsSet { bridge, max });
            Ok(())
        }

        /// Sends the portal of `bridge` the bridge's order limit in a message of its own,
        /// after the hub raised the limit as far as it has room. Anyone may call this, but
        /// only when it gives the portal slots that it does not have: the queue is not
        /// filled with messages that tell the portal nothing new.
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
            ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            Self::ensure_bridge_enabled(bridge)?;
            ensure!(Self::grantable(bridge) != 0, Error::<T>::NoSlotsToGrant);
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
            // A subnet registered again whose market has not opened yet: the rate is its
            // market's once it opens.
            if let Some(generation) = Self::awaited_market(netuid) {
                EarlyNetuidLimits::<T>::insert(netuid, chain, (generation, hourly));
                Self::deposit_event(Event::BridgeNetuidLimitSet {
                    chain,
                    netuid,
                    hourly,
                    version: LimitsVersion::<T>::get(chain),
                });
                return Ok(());
            }
            // A netuid registered again has a market of another id: the rate is for the
            // market of the subnet that lives at the netuid now. A portal counts credits
            // under the netuid, so for a netuid registered again it applies the old
            // market's rate to them: the hub keeps that rate for the old market's holders,
            // who sell out of it, and the portal needs a market id for credits to tell the
            // two apart.
            Self::put_netuid_limit(chain, Self::market_of(netuid), hourly);
            Ok(())
        }

        /// Sends the portal of `bridge` the limits of its chain as they are now: the
        /// chain's limits, or with `netuid` the hourly rate of that subnet. Only the admin:
        /// messages are free, and a free call that anyone could repeat would fill the
        /// bridge's queue.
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
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let chain = Self::chain_of(bridge)?;
            ensure!(
                ChainPortals::<T>::get(chain).contains(&bridge),
                Error::<T>::BridgeDisabled
            );
            let version = LimitsVersion::<T>::get(chain);
            let message = match netuid.map(Self::market_of) {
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
            Self::do_list_basket(basket, bridge, address)
        }

        /// Rebalances `basket`: moves stake from the validators above their targets to
        /// those below, and stakes what is idle. Anyone may call this, once in a basket period, while the hub is not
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

        /// An attestation of a bridge validator: an unsigned transaction, signed by the
        /// validator's bridge key. See [`crate::transport`]. Free, admitted only as
        /// [`Pallet::validate_attestation`] allows.
        ///
        /// The weight is that of an order that the attestation may complete and the hub
        /// settles; what it does not use is given back.
        #[pallet::call_index(29)]
        #[pallet::weight(Pallet::<T>::attest_weight())]
        pub fn attest(
            origin: OriginFor<T>,
            attestation: Attestation,
            signature: [u8; 65],
        ) -> DispatchResultWithPostInfo {
            ensure_none(origin)?;
            let proof = AttestationProof::Secp256k1(signature);
            let (validator, position) = Self::validate_attestation(&attestation, &proof)
                .map_err(|_| Error::<T>::InvalidAttestation)?;
            AttestationsInBlock::<T>::mutate(|count| *count = count.saturating_add(1));
            let settled = Self::record_attestation(attestation, validator, position)?;
            let weight = if settled {
                Self::attest_weight()
            } else {
                <T as Config>::WeightInfo::attest()
            };
            Ok(Some(weight).into())
        }

        /// Registers a bridge validator by the Ethereum address of its bridge key. Only the
        /// admin. A new epoch begins: the portals learn the new set in a message that the
        /// set before the change signs.
        #[pallet::call_index(30)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn add_bridge_authority(origin: OriginFor<T>, key: H160) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let mut validators = BridgeAuthorities::<T>::get();
            ensure!(!validators.contains(&key), Error::<T>::AuthorityExists);
            ensure!(
                AttestationPolicyOf::<T>::get() == AttestationPolicy::SecpOnly
                    || PqKeys::<T>::contains_key(key),
                Error::<T>::PqKeyMissing
            );
            let before = validators.len() as u32;
            validators
                .try_push(key)
                .map_err(|_| Error::<T>::TooManyAuthorities)?;
            // A new validator keeps the share of the set that must agree: the threshold
            // grows with the set, rounded up. Otherwise each validator added would weaken
            // the quorum without a word. Root lowers it with `set_bridge_threshold`.
            let threshold = BridgeThreshold::<T>::get().max(1);
            let threshold = if before == 0 {
                threshold
            } else {
                u32::try_from(
                    u64::from(threshold)
                        .saturating_mul(u64::from(before.saturating_add(1)))
                        .div_ceil(u64::from(before)),
                )
                .unwrap_or(u32::MAX)
                .min(before.saturating_add(1))
            };
            Self::change_authorities(validators, threshold)
        }

        /// Removes a bridge validator. Only the admin. A threshold above the number of
        /// validators left falls to that number. The last validator stays: add another
        /// first.
        #[pallet::call_index(31)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn remove_bridge_authority(origin: OriginFor<T>, key: H160) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let mut validators = BridgeAuthorities::<T>::get();
            let position = validators
                .iter()
                .position(|validator| *validator == key)
                .ok_or(Error::<T>::AuthorityUnknown)?;
            ensure!(validators.len() > 1, Error::<T>::LastAuthority);
            validators.remove(position);
            let threshold = BridgeThreshold::<T>::get().min(validators.len() as u32);
            Self::change_authorities(validators, threshold)
        }

        /// Replaces the bridge validator `old` with `new` in one change of the set. Only the
        /// admin. The set keeps its size and its threshold: adding a validator and then
        /// removing one would raise the threshold, and each replacement would bring it
        /// closer to every validator.
        #[pallet::call_index(51)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn replace_bridge_authority(
            origin: OriginFor<T>,
            old: H160,
            new: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let mut validators = BridgeAuthorities::<T>::get();
            ensure!(!validators.contains(&new), Error::<T>::AuthorityExists);
            ensure!(
                AttestationPolicyOf::<T>::get() == AttestationPolicy::SecpOnly
                    || PqKeys::<T>::contains_key(new),
                Error::<T>::PqKeyMissing
            );
            let slot = validators
                .iter_mut()
                .find(|validator| **validator == old)
                .ok_or(Error::<T>::AuthorityUnknown)?;
            *slot = new;
            Self::change_authorities(validators, BridgeThreshold::<T>::get())
        }

        /// Has the set of epoch `heir` sign again every message to the portal of `bridge`
        /// that a set of an epoch below `below` signs and that is not delivered. Only the
        /// admin, when keys of a set that left may be lost, together with the portal's
        /// owner retiring the same epochs on the spoke (`RailsIsm.retire(below, heir)`):
        /// from then the old keys sign nothing that the portal takes. The heir is a set of
        /// an epoch from `below` to the one in force.
        #[pallet::call_index(52)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities().saturating_add(
            // It reads every message that waits and may drop the signatures of each.
            T::DbWeight::get().reads_writes(
                u64::from(T::MaxOutbox::get()).saturating_mul(2),
                u64::from(T::MaxOutbox::get()).saturating_mul(2),
            )
        ))]
        pub fn retire_epochs(
            origin: OriginFor<T>,
            bridge: BridgeId,
            below: u32,
            heir: u32,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            ensure!(
                below <= heir
                    && heir <= AuthorityEpoch::<T>::get()
                    && AuthoritySets::<T>::contains_key(heir),
                Error::<T>::InvalidThreshold
            );
            // As the portal's `RailsIsm.retire`: each retirement goes above the last one.
            ensure!(
                RetiredEpochs::<T>::get(bridge).is_none_or(|(before, _)| below > before),
                Error::<T>::AlreadyRetired
            );
            // The change to the heir's set is itself signed by an older set: until the
            // portal has it, the portal does not know the heir, and would refuse every
            // message that the heir signs.
            ensure!(
                !Outbox::<T>::iter_prefix_values(bridge)
                    .any(|record| matches!(record.message, Message::ValidatorSet { .. })),
                Error::<T>::SetChangePending
            );
            // A record keeps the epoch it was queued in, as the portal knows it; the
            // signing set follows from the retirement ([`Pallet::signing_epoch`]).
            let retired: Vec<u64> = Outbox::<T>::iter_prefix(bridge)
                .filter(|(_, record)| {
                    record.epoch < below && Self::signing_epoch(bridge, record.epoch) != heir
                })
                .map(|(nonce, _)| nonce)
                .collect();
            RetiredEpochs::<T>::insert(bridge, (below, heir));
            for nonce in &retired {
                Signatures::<T>::remove(bridge, nonce);
            }
            Self::deposit_event(Event::EpochsRetired {
                bridge,
                below,
                heir,
                messages: retired.len() as u32,
            });
            Ok(())
        }

        /// Sets how many bridge validators must agree: any number from one to their
        /// number. Only the admin.
        #[pallet::call_index(32)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn set_bridge_threshold(origin: OriginFor<T>, threshold: u32) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let validators = BridgeAuthorities::<T>::get();
            ensure!(
                threshold >= 1 && threshold <= validators.len() as u32,
                Error::<T>::InvalidThreshold
            );
            Self::change_authorities(validators, threshold)
        }

        /// Sets the post-quantum key of the bridge validator `validator`, or removes it.
        /// Only the admin. While the policy asks for post-quantum signatures, a validator
        /// of the set keeps one.
        #[pallet::call_index(48)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn set_pq_key(
            origin: OriginFor<T>,
            validator: H160,
            key: Option<Box<PqKey>>,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            let set = key.is_some();
            match key {
                Some(key) => PqKeys::<T>::insert(validator, *key),
                None => {
                    // A validator that left still signs the messages of its sets that
                    // wait: without its key they would wait for good.
                    ensure!(
                        AttestationPolicyOf::<T>::get() == AttestationPolicy::SecpOnly
                            || (!BridgeAuthorities::<T>::get().contains(&validator)
                                && !Outbox::<T>::iter().any(|(bridge, _, record)| {
                                    Self::signing_set(bridge, record.epoch)
                                        .validators
                                        .contains(&validator)
                                })),
                        Error::<T>::PqKeyMissing
                    );
                    PqKeys::<T>::remove(validator);
                }
            }
            Self::deposit_event(Event::PqKeySet { validator, set });
            Ok(())
        }

        /// Sets which proofs of attestation the hub takes. Only the admin. A policy that
        /// asks for post-quantum signatures needs a key for every bridge validator.
        #[pallet::call_index(49)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn set_attestation_policy(
            origin: OriginFor<T>,
            policy: AttestationPolicy,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            if policy != AttestationPolicy::SecpOnly {
                ensure!(
                    BridgeAuthorities::<T>::get()
                        .iter()
                        .all(PqKeys::<T>::contains_key),
                    Error::<T>::PqKeyMissing
                );
                // A message that waits is signed by the set of its epoch, which may hold
                // validators that left: each needs a key too, or the message would wait
                // for good. `retire_epochs` has such messages signed by a later set.
                let mut epochs: Vec<u32> = Outbox::<T>::iter()
                    .map(|(bridge, _, record)| Self::signing_epoch(bridge, record.epoch))
                    .collect();
                epochs.sort_unstable();
                epochs.dedup();
                ensure!(
                    epochs.into_iter().all(|epoch| Self::authority_set(epoch)
                        .validators
                        .iter()
                        .all(PqKeys::<T>::contains_key)),
                    Error::<T>::PqKeyMissing
                );
            }
            AttestationPolicyOf::<T>::put(policy);
            Self::deposit_event(Event::AttestationPolicySet { policy });
            Ok(())
        }

        /// An attestation of a bridge validator with any proof that the policy takes
        /// ([`AttestationPolicy`]), as [`Pallet::attest`] otherwise.
        #[pallet::call_index(50)]
        #[pallet::weight(Pallet::<T>::attest_weight().saturating_add(crate::transport::PQ_VERIFY_WEIGHT))]
        pub fn attest_with_proof(
            origin: OriginFor<T>,
            attestation: Attestation,
            proof: Box<AttestationProof>,
        ) -> DispatchResultWithPostInfo {
            ensure_none(origin)?;
            let (validator, position) = Self::validate_attestation(&attestation, &proof)
                .map_err(|_| Error::<T>::InvalidAttestation)?;
            AttestationsInBlock::<T>::mutate(|count| *count = count.saturating_add(1));
            let settled = Self::record_attestation(attestation, validator, position)?;
            let weight = if settled {
                Self::attest_weight()
            } else {
                <T as Config>::WeightInfo::attest()
            };
            Ok(Some(weight.saturating_add(crate::transport::PQ_VERIFY_WEIGHT)).into())
        }

        /// Starts the bridges of `target`: every bridge, those of one chain, or one. Only
        /// the admin. A bridge starts disabled on Bittensor and on its chain; from this
        /// call the hub takes its orders, and the portal takes orders once the start
        /// message that this queues reaches it, with the chain's limits and the bridge's
        /// first order slots. A bridge starts once: a bridge that a guardian disabled
        /// after its start stays disabled. Fails if no bridge of the target was waiting
        /// to start, or if no bridge validator is set.
        #[pallet::call_index(33)]
        #[pallet::weight(<T as Config>::WeightInfo::start())]
        pub fn start(origin: OriginFor<T>, target: StartTarget) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            // The start message needs signatures: without validators it would wait for
            // good.
            ensure!(
                !BridgeAuthorities::<T>::get().is_empty() && BridgeThreshold::<T>::get() >= 1,
                Error::<T>::NoAuthorities
            );
            let mut started = false;
            let bridges: Vec<(BridgeId, pallet_tusd::Bridge)> =
                pallet_tusd::Bridges::<T>::iter().collect();
            for (bridge, terms) in bridges {
                let matches = match target {
                    StartTarget::All => true,
                    StartTarget::Chain(chain) => terms.route.origin == chain,
                    StartTarget::Bridge(id) => id == bridge,
                };
                let chain = terms.route.origin;
                // A bridge starts once. One that a guardian disabled after its start stays
                // disabled: only `Tusd.set_bridge_enabled` enables it again.
                if !matches
                    || chain == OriginChain::Bittensor
                    || ChainPortals::<T>::get(chain).contains(&bridge)
                {
                    continue;
                }
                pallet_tusd::Pallet::<T>::set_enabled(bridge, true)?;
                Self::enqueue(bridge, Message::Start)?;
                // From now the hub serves the bridge: it shares the limits of its chain.
                Self::serve(bridge, chain)?;
                Self::enqueue(
                    bridge,
                    Message::Limits {
                        version: LimitsVersion::<T>::get(chain),
                        limits: BridgeLimits::<T>::get(chain),
                    },
                )?;
                // The portal's first order slots, in a message of their own: no payment
                // brings them before the first order.
                if MaxOrderSlots::<T>::get(bridge) != 0 {
                    Self::enqueue(bridge, Message::OrderLimit { limit: 0 })?;
                }
                Self::deposit_event(Event::BridgeStarted { bridge });
                started = true;
            }
            ensure!(started, Error::<T>::AlreadyStarted);
            Ok(())
        }

        /// Sets how long the bridge validators wait on `chain` before they attest what
        /// happened there. Only the admin.
        #[pallet::call_index(34)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn set_chain_confirmations(
            origin: OriginFor<T>,
            chain: OriginChain,
            confirmations: Confirmations,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ChainConfirmations::<T>::insert(chain, confirmations);
            Self::deposit_event(Event::ConfirmationsSet {
                chain,
                confirmations,
            });
            Ok(())
        }

        /// Sets the Hyperlane Mailbox that delivers the hub's messages to the portal of
        /// `bridge`: the validators read from it which messages were delivered. Only the
        /// admin.
        #[pallet::call_index(35)]
        #[pallet::weight(<T as Config>::WeightInfo::set_bridge_authorities())]
        pub fn set_bridge_mailbox(
            origin: OriginFor<T>,
            bridge: BridgeId,
            mailbox: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            BridgeMailbox::<T>::insert(bridge, mailbox);
            Self::deposit_event(Event::BridgeMailboxSet { bridge, mailbox });
            Ok(())
        }

        /// Sets the rules by which the hub opens and lists the markets of subnets by
        /// itself. Only the admin.
        #[pallet::call_index(36)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_market_rules(origin: OriginFor<T>, rules: MarketRules) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            MarketRulesOf::<T>::put(rules);
            Self::deposit_event(Event::MarketRulesSet { rules });
            Ok(())
        }

        /// Blocks the market of the subnet at `netuid`, or lets it be again: the market of
        /// its latest registration, or the market of that id. A blocked market takes no
        /// purchase, and the hub does not open or list it by itself; holders can sell.
        /// Only the admin.
        #[pallet::call_index(37)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_market_blocked(
            origin: OriginFor<T>,
            netuid: NetUid,
            blocked: bool,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            // A subnet registered again whose market has not opened yet: its market opens
            // blocked.
            if let Some(generation) = Self::awaited_market(netuid) {
                if blocked {
                    EarlyMarketBlocks::<T>::insert(netuid, generation);
                } else {
                    EarlyMarketBlocks::<T>::remove(netuid);
                }
                Self::deposit_event(Event::MarketBlocked { netuid, blocked });
                return Ok(());
            }
            // The market of the subnet that lives at the netuid now: a netuid registered
            // again has a market of another id. An id above every netuid is its own.
            let netuid = Self::market_of(netuid);
            if blocked {
                MarketBlocklist::<T>::insert(netuid, ());
            } else {
                MarketBlocklist::<T>::remove(netuid);
            }
            Self::deposit_event(Event::MarketBlocked { netuid, blocked });
            Ok(())
        }

        /// Sets the keccak hash of the creation code of the alpha token that the portal of
        /// `bridge` creates (`keccak256(type(AlphaToken).creationCode)`). With it the hub
        /// knows where each token will be, and lists markets on the bridge by itself.
        /// Only the admin.
        #[pallet::call_index(38)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_alpha_token_code(
            origin: OriginFor<T>,
            bridge: BridgeId,
            code: H256,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            AlphaTokenCode::<T>::insert(bridge, code);
            Self::deposit_event(Event::AlphaTokenCodeSet { bridge, code });
            Ok(())
        }

        /// Claims what the TAO vault's stake earned and sends the bridges the totals.
        /// Anyone, unless the hub is paused, once in [`TaoHarvestPeriod`] blocks and at
        /// least [`MIN_TAO_HARVEST_GAP`] blocks after the last harvest: each harvest
        /// sends every bridge a message and locks what it brought for a basket period,
        /// so a harvest in every block would fill the queues and hold the yield back.
        ///
        /// While the vault has stake, a claim that would bring less than
        /// [`Config::MinHarvest`] fails with [`Error::HarvestTooSmall`] and changes
        /// nothing. A claim that the staking pallet does not carry out uses up nothing:
        /// the harvest succeeds and brings nothing.
        #[pallet::call_index(39)]
        #[pallet::weight(Pallet::<T>::harvest_tao_weight())]
        pub fn harvest_tao(origin: OriginFor<T>) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            ensure!(!Paused::<T>::get(), Error::<T>::Paused);
            let gap = TaoHarvestPeriod::<T>::get().max(MIN_TAO_HARVEST_GAP);
            ensure!(
                Self::now() >= TaoHarvestedAt::<T>::get().saturating_add(gap),
                Error::<T>::HarvestTooSoon
            );
            match Self::do_harvest_tao() {
                Ok(_) => Ok(().into()),
                Err((error, used)) => Err(DispatchErrorWithPostInfo {
                    post_info: Some(used).into(),
                    error,
                }),
            }
        }

        /// Sets every how many blocks the hub harvests the TAO vault on idle. Zero: only
        /// by [`Pallet::harvest_tao`]. Only the admin.
        #[pallet::call_index(40)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_tao_harvest_period(origin: OriginFor<T>, period: u32) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            TaoHarvestPeriod::<T>::put(period);
            Self::deposit_event(Event::TaoHarvestPeriodSet { period });
            Ok(())
        }

        /// Moves the TAO of the old reserve into the TAO vault and stakes it on root. The
        /// canonical TAO of each bridge becomes as many shares. Once. Only the admin.
        #[pallet::call_index(41)]
        #[pallet::weight(Pallet::<T>::harvest_tao_weight())]
        pub fn adopt_tao_reserve(origin: OriginFor<T>) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::do_adopt_tao_reserve()
        }

        /// Turns the beta allowlist on or off: while it is on, the hub settles only the
        /// orders of the payers on it. Only the admin.
        #[pallet::call_index(42)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_beta_allowlist(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            BetaAllowlistEnabled::<T>::put(enabled);
            Self::deposit_event(Event::BetaAllowlistSet { enabled });
            Ok(())
        }

        /// Puts `payers` on the beta allowlist, or takes them off it if not `allowed`.
        /// Only the admin.
        #[pallet::call_index(43)]
        #[pallet::weight(
            <T as Config>::WeightInfo::set_market_cap()
                .saturating_add(T::DbWeight::get().writes(payers.len() as u64))
        )]
        pub fn set_beta_payers(
            origin: OriginFor<T>,
            payers: BoundedVec<H160, ConstU32<MAX_BETA_PAYERS>>,
            allowed: bool,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            for payer in payers.iter() {
                if allowed {
                    BetaAllowlist::<T>::insert(payer, ());
                } else {
                    BetaAllowlist::<T>::remove(payer);
                }
            }
            Self::deposit_event(Event::BetaPayersSet {
                count: payers.len() as u32,
                allowed,
            });
            Ok(())
        }

        /// Sets when the hub sends the totals of the tokens ([`TotalsPolicy`]). A period
        /// of zero sends every change. Only the admin.
        #[pallet::call_index(44)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_totals_policy(origin: OriginFor<T>, policy: TotalsPolicy) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            TotalsPolicyOf::<T>::put(policy);
            Self::deposit_event(Event::TotalsPolicySet { policy });
            Ok(())
        }

        /// Sets the rules by which the hub opens a basket for each root validator and
        /// lists it on the bridges. Only the admin.
        #[pallet::call_index(45)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_basket_rules(origin: OriginFor<T>, rules: BasketRules) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            BasketRulesOf::<T>::put(rules);
            Self::deposit_event(Event::BasketRulesSet { rules });
            Ok(())
        }

        /// Puts a root validator on the blocklist of the baskets, or takes it off. The hub
        /// opens no basket for a validator on the list, and its basket takes sales only.
        /// Only the admin.
        #[pallet::call_index(46)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_basket_blocked(
            origin: OriginFor<T>,
            validator: T::AccountId,
            blocked: bool,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            if blocked {
                BasketBlocklist::<T>::insert(&validator, ());
            } else {
                BasketBlocklist::<T>::remove(&validator);
            }
            Self::deposit_event(Event::BasketBlocklistSet { validator, blocked });
            Ok(())
        }

        /// Sets the address of the basket token code that the portal of `bridge` clones
        /// for each basket (`Portal.basketCode`). With it the hub knows where each token
        /// will be, and lists baskets on the bridge by itself. Only the admin.
        #[pallet::call_index(47)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_basket_token_code(
            origin: OriginFor<T>,
            bridge: BridgeId,
            code: H160,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            Self::ensure_bridge_known(bridge)?;
            BasketTokenCode::<T>::insert(bridge, code);
            Self::deposit_event(Event::BasketTokenCodeSet { bridge, code });
            Ok(())
        }

        /// Sets what the hub keeps for the treasury, in basis points, of a deposit of the
        /// stablecoin of `chain` for tUSD on Bittensor and of an exit of tUSD to the
        /// stablecoin on `chain` ([`TusdFee`]). Only the admin.
        #[pallet::call_index(53)]
        #[pallet::weight(<T as Config>::WeightInfo::set_market_cap())]
        pub fn set_tusd_fee(
            origin: OriginFor<T>,
            chain: OriginChain,
            basis_points: u16,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            ensure!(
                u128::from(basis_points) <= limits::BASIS_POINTS,
                Error::<T>::InvalidFee
            );
            TusdFee::<T>::insert(chain, basis_points);
            Self::deposit_event(Event::TusdFeeSet {
                chain,
                basis_points,
            });
            Ok(())
        }

        /// Pays `tusd` of what the treasury holds ([`Pallet::treasury_account`]) to `to`.
        /// The treasury has no key: only the admin moves what it holds.
        #[pallet::call_index(54)]
        #[pallet::weight(
            <T as Config>::WeightInfo::set_market_cap()
                .saturating_add(T::DbWeight::get().reads_writes(2, 2))
        )]
        pub fn pay_treasury(
            origin: OriginFor<T>,
            to: T::AccountId,
            tusd: TusdBalance,
        ) -> DispatchResult {
            <T as Config>::AdminOrigin::ensure_origin(origin)?;
            pallet_tusd::Pallet::<T>::do_transfer(&Self::treasury_account(), &to, tusd)?;
            Self::deposit_event(Event::TreasuryPaid { to, tusd });
            Ok(())
        }
    }

    #[pallet::validate_unsigned]
    impl<T: Config> ValidateUnsigned for Pallet<T> {
        type Call = Call<T>;

        /// Admits an attestation of a bridge validator with a valid signature of a
        /// registered bridge key, once for each validator, kind and message, while the
        /// runtime's call filter lets it dispatch.
        fn validate_unsigned(_source: TransactionSource, call: &Self::Call) -> TransactionValidity {
            let (attestation, proof) = match call {
                Call::attest {
                    attestation,
                    signature,
                } => (attestation, AttestationProof::Secp256k1(*signature)),
                Call::attest_with_proof { attestation, proof } => {
                    (attestation, proof.as_ref().clone())
                }
                _ => return InvalidTransaction::Call.into(),
            };
            // What the runtime's call filter refuses (in safe mode, for one) would fail at
            // dispatch, record nothing and still be charged its whole weight, block after
            // block: the pool does not take it.
            ensure!(
                <T as frame_system::Config>::BaseCallFilter::contains(&From::from(call.clone())),
                InvalidTransaction::Call
            );
            let (validator, _) = Self::validate_attestation(attestation, &proof)?;
            let (bridge, nonce) = attestation.subject();
            ValidTransaction::with_tag_prefix("RailsAttestation")
                .priority(TransactionPriority::MAX / 2)
                .and_provides((attestation.kind(), bridge, nonce, validator))
                .longevity(64)
                .propagate(true)
                .build()
        }

        /// As [`Self::validate_unsigned`], and only while the block has room for one more
        /// attestation.
        fn pre_dispatch(call: &Self::Call) -> Result<(), TransactionValidityError> {
            ensure!(
                AttestationsInBlock::<T>::get() < T::MaxAttestationsPerBlock::get(),
                InvalidTransaction::ExhaustsResources
            );
            Self::validate_unsigned(TransactionSource::InBlock, call).map(|_| ())
        }
    }
}

impl<T: Config> Pallet<T> {
    /// The account in which an order's funds rest while it settles. Empty between orders.
    pub fn hub_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_account_truncating()
    }

    /// The treasury of the rails: the account that keeps the fees of the round trips
    /// through tUSD ([`TusdFee`]). No key signs for it: the admin pays out of it
    /// ([`Pallet::pay_treasury`]).
    pub fn treasury_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating(*b"fee/")
    }

    /// The account that holds the TAO behind all canonical TAO.
    pub fn reserve_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating(*b"tao/")
    }

    /// The account that stakes and spends on every subnet for the hub, and owns every
    /// subnet's index hotkey ([`rails::ALPHA_VAULT_ACCOUNT`]): no key, of any scheme, signs
    /// for it. Staking keeps the existential deposit in it: the first stake or spend uses
    /// that much less than it was given, once.
    pub fn alpha_vault() -> T::AccountId {
        Self::decode_account(&subtensor_runtime_common::rails::ALPHA_VAULT_ACCOUNT)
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
    /// of the benchmarks of the settlement of an order: the staking pallet reads the stake at
    /// every hotkey that the vault stakes at. The benchmarks measure a vault that stakes
    /// where the hub put its stake for them. A vault can have more hotkeys in its list:
    /// those of validators that left a basket, and what was sent to the vault before the
    /// runtime protected the hub's accounts.
    ///
    /// This counts the whole list for each unstake, and so counts again what the
    /// benchmarks read of their own vault's list: too much by a few reads, never too
    /// little. An order that sells stakes nothing for its vault before it unstakes. An
    /// attestation that settles an order is weighed for the longest list that the staking
    /// pallet allows ([`Pallet::settle_weight`]); this is the part of one order.
    pub fn unstake_walks(source: SpokeAsset) -> Weight {
        match source {
            SpokeAsset::Stable | SpokeAsset::Tao => Weight::zero(),
            // One unstake, at the index hotkey.
            SpokeAsset::Alpha(_) => T::Staking::unstake_walk_weight(&Self::alpha_vault(), 0),
            // An unstake at each validator.
            SpokeAsset::Basket(basket) => {
                T::Staking::unstake_walk_weight(&Self::basket_account(basket), 0).saturating_mul(
                    u64::from(MAX_BASKET_VALIDATORS)
                        .saturating_mul(baskets::WALKS_PER_ROOT_UNSTAKE),
                )
            }
        }
    }

    /// What an order from the spoke of `bridge` would deliver now, or why it would be
    /// refunded. Runs the order as its settlement would and undoes it. As there, the
    /// order uses an order slot. If none is out, the quote fails unless the answer has
    /// room all the same: the portal holds no slot then, and takes no order. A quote knows
    /// no payer, so the beta allowlist does not bind it: a client asks the list itself.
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
            coin: 0,
            amount,
            destination,
            min_out: 0,
            deadline: u64::MAX,
        };
        ensure!(!Paused::<T>::get(), Error::<T>::Paused);
        Self::ensure_bridge_enabled(bridge)?;
        Self::ensure_backed(bridge, source, amount)?;
        Self::undone(|| {
            BetaAllowlistEnabled::<T>::put(false);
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
        // Before the old reserve is adopted, its TAO backs the canonical TAO one for one.
        ensure!(
            canonical_tao == u128::from(TaoShares::<T>::get())
                || (TaoShares::<T>::get() == 0
                    && u128::from(CurrencyOf::<T>::balance(&Self::reserve_account()).to_u64())
                        >= canonical_tao),
            "the TAO vault's shares differ from the canonical TAO outstanding"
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
        for (chain, portals) in ChainPortals::<T>::iter() {
            ensure!(
                portals
                    .iter()
                    .all(|bridge| Self::chain_of(*bridge) == Ok(chain)),
                "a chain lists a bridge that is not one of its own, or that the hub does not serve"
            );
        }
        ensure!(
            BridgeEscrow::<T>::iter().next().is_none(),
            "gamma is in escrow, and lock-and-mint is not in this version"
        );
        for (bridge, _) in NextMessage::<T>::iter() {
            let pending = Outbox::<T>::iter_key_prefix(bridge).count() as u64;
            // Changes of the validator set take places beyond the queue's size.
            let set_changes = Outbox::<T>::iter_prefix_values(bridge)
                .filter(|record| matches!(record.message, Message::ValidatorSet { .. }))
                .count() as u64;
            ensure!(
                pending == u64::from(Pending::<T>::get(bridge))
                    && set_changes == u64::from(PendingSetChanges::<T>::get(bridge))
                    && pending.saturating_add(Self::order_slots(bridge))
                        <= u64::from(T::MaxOutbox::get()).saturating_add(set_changes),
                "a bridge's queue is out of bounds, or differs from the count of it"
            );
            // No message says more than the hub's own count of the changes of its limits,
            // and none mints wrapped gamma.
            let version = Self::chain_of(bridge)
                .map(LimitsVersion::<T>::get)
                .unwrap_or_default();
            ensure!(
                Outbox::<T>::iter_prefix_values(bridge).all(|record| match record.message {
                    Message::Limits { version: said, .. }
                    | Message::NetuidLimit { version: said, .. } => said <= version,
                    Message::MintGamma { .. } => false,
                    _ => true,
                }),
                "a bridge's queue holds limits of a version that the hub has not reached, or a mint of wrapped gamma"
            );
        }
        let validators = BridgeAuthorities::<T>::get();
        let threshold = BridgeThreshold::<T>::get();
        ensure!(
            (validators.is_empty() && threshold == 0)
                || (threshold >= 1 && threshold as usize <= validators.len()),
            "the threshold of the bridge validators is out of range"
        );
        Ok(())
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
                        coin: order.coin,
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
    /// queue has room for it ([`Pallet::ensure_room`]), as a Hyperlane message and a leaf
    /// of the hub's tree. A payment, and a message of the order limit alone, take the
    /// bridge's order limit along, after the hub raised it as far as there is room for
    /// that too ([`Pallet::raise_order_limit`]).
    ///
    /// Before the bridge is started, only its start and the sets of bridge validators go
    /// to it.
    pub(crate) fn enqueue(bridge: BridgeId, mut message: Message) -> DispatchResult {
        // Reserved for lock-and-mint: no call queues it, and none could.
        ensure!(
            !matches!(message, Message::MintGamma { .. }),
            Error::<T>::LockAndMintDisabled
        );
        let terms = pallet_tusd::Bridges::<T>::get(bridge).ok_or(Error::<T>::BridgeDisabled)?;
        ensure!(
            terms.enabled || matches!(message, Message::Start | Message::ValidatorSet { .. }),
            Error::<T>::BridgeDisabled
        );
        // A change of the validator set always has a place: only the admin makes one,
        // and it must reach the portal even while exits or orders fill the queue, or a
        // stolen key could not be removed.
        if !matches!(message, Message::ValidatorSet { .. }) {
            Self::ensure_room(bridge)?;
        }
        let nonce = NextMessage::<T>::get(bridge);
        NextMessage::<T>::insert(bridge, nonce.saturating_add(1));
        // The message has its place. What is left decides the limit.
        match &mut message {
            Message::Credit { order_limit, .. } | Message::OrderLimit { limit: order_limit } => {
                *order_limit = Self::raise_order_limit(bridge)
            }
            _ => {}
        }
        let body = wire::encode_message(&Outbound {
            bridge,
            nonce,
            message: message.clone(),
        });
        let bytes = transport::hyperlane_message(
            u32::try_from(nonce).map_err(|_| Error::<T>::Overflow)?,
            T::HubDomain::get(),
            Self::hub_sender(),
            terms.route.domain,
            terms.route.portal,
            &body,
        );
        let id = H256(sp_io::hashing::keccak_256(&bytes));
        let mut tree = Tree::<T>::get();
        tree.insert(id).map_err(|_| Error::<T>::TreeFull)?;
        let leaf = tree.count.saturating_sub(1);
        let root = tree.root();
        Tree::<T>::put(tree);
        if matches!(message, Message::ValidatorSet { .. }) {
            PendingSetChanges::<T>::mutate(bridge, |count| *count = count.saturating_add(1));
        }
        Outbox::<T>::insert(
            bridge,
            nonce,
            OutboundRecord {
                message,
                epoch: AuthorityEpoch::<T>::get(),
                leaf,
                root,
                id,
                queued_at: Self::now(),
            },
        );
        Pending::<T>::mutate(bridge, |pending| *pending = pending.saturating_add(1));
        Self::deposit_event(Event::MessageQueued {
            bridge,
            nonce,
            id,
            leaf,
        });
        Ok(())
    }

    /// Passes only if `bridge` can have one more message: the queue must have a place
    /// that neither a message that waits nor an order slot takes ([`Config::MaxOutbox`]).
    /// When the queue is full, the bridge takes no order until delivered messages free
    /// their places.
    pub(crate) fn ensure_room(bridge: BridgeId) -> DispatchResult {
        let places = Self::queue_used(bridge).saturating_add(Self::order_slots(bridge));
        ensure!(
            places < u64::from(T::MaxOutbox::get()),
            Error::<T>::OutboxFull
        );
        Ok(())
    }

    /// The places of the queue of `bridge` that messages take: the changes of the
    /// validator set take places of their own ([`PendingSetChanges`]).
    pub(crate) fn queue_used(bridge: BridgeId) -> u64 {
        u64::from(Pending::<T>::get(bridge))
            .saturating_sub(u64::from(PendingSetChanges::<T>::get(bridge)))
    }

    /// Takes order `nonce` of `bridge`, the next one. An order below the bridge's order
    /// limit used an order slot: the place and the reserve that the hub kept for the slot
    /// are free for the order's answer from now. An order that is not below the limit
    /// was sent without a slot: the hub takes it only if its answer has room all the
    /// same.
    pub(crate) fn take_order(bridge: BridgeId, nonce: u64) -> DispatchResult {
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
    /// missing of [`MaxOrderSlots`], as far as the bridge's queue has places.
    pub fn grantable(bridge: BridgeId) -> u64 {
        if MaxOrderSlots::<T>::get(bridge) == 0 {
            return 0;
        }
        let out = Self::order_slots(bridge);
        let missing = u64::from(MaxOrderSlots::<T>::get(bridge)).saturating_sub(out);
        let places = u64::from(T::MaxOutbox::get())
            .saturating_sub(Self::queue_used(bridge))
            .saturating_sub(out)
            // One place stays free for the message that brings the limit.
            .saturating_sub(1);
        missing.min(places)
    }

    /// Counts `bridge` among the portals of `chain`, which share the chain's limits.
    pub(crate) fn serve(bridge: BridgeId, chain: OriginChain) -> DispatchResult {
        ChainPortals::<T>::try_mutate(chain, |portals| {
            if portals.contains(&bridge) {
                return Ok(());
            }
            portals
                .try_push(bridge)
                .map_err(|_| Error::<T>::TooManyPortals.into())
        })
    }

    /// The number of this block.
    /// Sets the hourly rate of `netuid` on `chain` and tells the chain's portals.
    pub(crate) fn put_netuid_limit(
        chain: OriginChain,
        netuid: NetUid,
        hourly: Option<TusdBalance>,
    ) {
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
    }

    fn now() -> u32 {
        frame_system::Pallet::<T>::block_number()
            .try_into()
            .unwrap_or(u32::MAX)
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
