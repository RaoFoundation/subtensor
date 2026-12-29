//! Shared types of the canonical rails: the bridges that mint tUSD, the identities that pay
//! from other chains, and the one rate-limit algorithm every rail uses.
//!
//! Every enum here is append-only: a variant keeps its codec index for ever, and consumers
//! must tolerate variants they do not know.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{PalletId, pallet_prelude::*, weights::Weight};
use scale_info::TypeInfo;
use sp_core::H160;
use sp_runtime::{DispatchError, Vec};
use subtensor_macros::freeze_struct;

use crate::{AlphaBalance, GammaBalance, NetUid, TaoBalance, TusdBalance};

/// The pallet id of the hub of the rails. Every account of the hub is derived from it:
/// the account that settles orders, the reserve, the vault of each subnet, the account of
/// each validator basket and the message account of each bridge. None of them has a key.
///
/// It is here, and not only in the hub's configuration, so that the staking pallet can
/// tell an account of the hub from any other ([`is_hub_account`]).
pub const HUB_PALLET_ID: PalletId = PalletId(*b"bt/rails");

/// What tells the account of a validator basket from the other accounts of the hub: the
/// account of the basket `n` is the sub-account `(BASKET_ACCOUNT_TAG, n)` of
/// [`HUB_PALLET_ID`].
pub const BASKET_ACCOUNT_TAG: [u8; 4] = *b"bkt/";

/// The longest list of staking hotkeys that the account of a validator basket may come to
/// hold. No other account can add a hotkey to the list of an account of the hub, so it
/// grows only by the hub's own stakes and claims, and the staking pallet lets it grow no
/// further than this.
///
/// Every other coldkey may stake at 256 hotkeys, and can take its stake from one to make
/// room. The account of a basket has no key. And each unstake reads the stake at every
/// hotkey of the list: the hub declares the weight of what a basket unstakes for a list
/// of this length, and that weight must fit in a block with the heaviest root claim. A
/// basket stakes at 8 validators at most at a time, and a validator that left can stay
/// in the list, so this leaves room for 56 that left.
pub const BASKET_MAX_STAKING_HOTKEYS: u32 = 64;

/// The coldkey that stakes the TAO behind canonical TAO on the spokes: the TAO that the
/// bridges' payers bought. It has no key, and no key of a scheme that a quantum computer
/// breaks can sign for it: it is the first full hash of its domain that is neither an
/// Ed25519 nor an Sr25519 public key (`subtensor_hashed::safe::safe_derived_account` of
/// `TAO_VAULT_DOMAIN` and `()`). Only the hub moves it, by running the staking code with
/// it as the signer.
pub const TAO_VAULT_ACCOUNT: [u8; 32] = [
    200, 220, 190, 239, 214, 199, 103, 155, 240, 125, 106, 216, 182, 92, 181, 148, 92, 180, 45,
    240, 205, 80, 184, 129, 152, 183, 112, 93, 151, 217, 168, 177,
];

/// The domain that [`TAO_VAULT_ACCOUNT`] is derived from.
pub const TAO_VAULT_DOMAIN: &[u8] = b"subtensor/rails-tao-coldkey/v1";

/// The hotkey that the TAO of [`TAO_VAULT_ACCOUNT`] is staked at on root. It has no key
/// either, and it is not registered on root or on any subnet: it validates nothing. It
/// lends its stake weight to the leading validators of every subnet that has an index
/// hotkey, as their parent, with the rule of the index hotkeys, and earns as a parent
/// does. Derived as [`TAO_VAULT_ACCOUNT`], from `TAO_HOTKEY_DOMAIN`.
pub const TAO_HOTKEY_ACCOUNT: [u8; 32] = [
    212, 155, 35, 224, 12, 74, 125, 9, 10, 247, 143, 227, 225, 120, 85, 27, 146, 80, 112, 131, 4,
    32, 18, 251, 43, 183, 200, 133, 247, 77, 93, 39,
];

/// The domain that [`TAO_HOTKEY_ACCOUNT`] is derived from.
pub const TAO_HOTKEY_DOMAIN: &[u8] = b"subtensor/rails-tao-hotkey/v1";

/// The coldkey that stakes the alpha behind the alpha tokens of every subnet, and owns
/// every subnet's index hotkey. It has no key, as [`TAO_VAULT_ACCOUNT`], and is derived the
/// same way from `ALPHA_VAULT_DOMAIN`. Its stake on a subnet is per subnet anyway: alpha is
/// held per (hotkey, coldkey, subnet). When a subnet is dissolved, the staking pallet counts
/// what it paid this account for the subnet, so that the hub can divide the TAO of each
/// subnet among that subnet's tokens.
pub const ALPHA_VAULT_ACCOUNT: [u8; 32] = [
    10, 63, 41, 28, 254, 132, 50, 109, 225, 152, 109, 92, 239, 3, 201, 176, 170, 115, 233, 142,
    146, 70, 163, 81, 231, 130, 195, 148, 200, 97, 139, 0,
];

/// The domain that [`ALPHA_VAULT_ACCOUNT`] is derived from.
pub const ALPHA_VAULT_DOMAIN: &[u8] = b"subtensor/rails-alpha-coldkey/v1";

/// Whether `account` is [`ALPHA_VAULT_ACCOUNT`].
pub fn is_alpha_vault<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| bytes == ALPHA_VAULT_ACCOUNT)
}

/// Whether `account` is [`TAO_HOTKEY_ACCOUNT`].
pub fn is_tao_hotkey<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| bytes == TAO_HOTKEY_ACCOUNT)
}

/// Whether `account` is [`TAO_VAULT_ACCOUNT`].
pub fn is_tao_vault<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| bytes == TAO_VAULT_ACCOUNT)
}

/// Whether `account` is an account of the hub: derived from [`HUB_PALLET_ID`], or one of
/// the coldkeys that stake the bridges' TAO ([`TAO_VAULT_ACCOUNT`]) and alpha
/// ([`ALPHA_VAULT_ACCOUNT`]).
///
/// A pallet's account is the bytes `modl`, the pallet id and what tells its accounts
/// apart, cut or filled with zeros to the length of an account. An account with a key is
/// the key's public half or a hash, so nobody can make one that begins with these twelve
/// bytes.
pub fn is_hub_account<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| {
        hub_sub_account(bytes).is_some()
            || bytes == TAO_VAULT_ACCOUNT
            || bytes == ALPHA_VAULT_ACCOUNT
    })
}

/// Whether `account` is the account of a validator basket of the hub
/// ([`BASKET_ACCOUNT_TAG`]).
pub fn is_basket_account<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| {
        hub_sub_account(bytes).is_some_and(|sub| sub.starts_with(&BASKET_ACCOUNT_TAG))
    })
}

/// What follows the pallet id in the bytes of an account of the hub. `None` for any
/// other account.
fn hub_sub_account(bytes: &[u8]) -> Option<&[u8]> {
    pallet_sub_account(bytes, &HUB_PALLET_ID)
}

/// The pallet id of the tUSD/TAO pool (`pallet-liquidity-book`). Its accounts are the
/// one that holds the reserves and the one that owns the protocol's liquidity. Neither
/// has a key.
///
/// It is here, and not only in the pool's configuration, so that the staking pallet can
/// tell an account of the pool from any other ([`is_pool_account`]).
pub const LIQUIDITY_BOOK_PALLET_ID: PalletId = PalletId(*b"bt/lbook");

/// Whether `account` is an account of the tUSD/TAO pool: derived from
/// [`LIQUIDITY_BOOK_PALLET_ID`], as [`is_hub_account`] tells the hub's.
pub fn is_pool_account<AccountId: Encode>(account: &AccountId) -> bool {
    account.using_encoded(|bytes| pallet_sub_account(bytes, &LIQUIDITY_BOOK_PALLET_ID).is_some())
}

/// What follows `pallet` in the bytes of an account derived from it. `None` for any other
/// account.
fn pallet_sub_account<'a>(bytes: &'a [u8], pallet: &PalletId) -> Option<&'a [u8]> {
    bytes
        .strip_prefix(b"modl")
        .and_then(|rest| rest.strip_prefix(&pallet.0))
}

/// Identifies an approved bridge: one portal contract on one origin chain.
pub type BridgeId = u32;

/// Identifies a validator basket of the rails.
pub type BasketId = u16;

/// The chain a payment was authorized on.
#[non_exhaustive]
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
pub enum OriginChain {
    /// A native Bittensor extrinsic.
    #[codec(index = 0)]
    Bittensor,
    /// Bittensor's own EVM.
    #[codec(index = 1)]
    BittensorEvm,
    /// An external EVM chain, by EIP-155 chain id (Base is 8453, Ethereum is 1).
    #[codec(index = 2)]
    Evm(u64),
    /// An external SVM chain, by transport domain id.
    #[codec(index = 3)]
    Svm(u32),
}

impl OriginChain {
    /// The EIP-155 id of the chain, if it is an EVM chain other than Bittensor's own.
    pub const fn evm_chain_id(self) -> Option<u64> {
        match self {
            Self::Evm(chain_id) => Some(chain_id),
            Self::Bittensor | Self::BittensorEvm | Self::Svm(_) => None,
        }
    }
}

/// Who paid: the identity a service credits and later authenticates.
///
/// An identity on another chain is the chain together with the address there, never the
/// address alone. One key controls an externally owned address on every EVM chain, but a
/// contract wallet at an address on one chain says nothing about who controls that address
/// on another. So the same 20 bytes on two chains are two payers.
///
/// The codec indices 2 and 3 are kept for the payers of chains that are not EVM chains.
#[non_exhaustive]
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
pub enum Payer<AccountId> {
    /// A Bittensor hotkey.
    #[codec(index = 0)]
    Ss58(AccountId),
    /// An address on an EVM chain other than Bittensor's own: the chain's EIP-155 id (Base
    /// is 8453) and the 20 bytes. An externally owned account or a contract wallet.
    #[codec(index = 1)]
    Evm { chain_id: u64, address: H160 },
}

/// Who submitted a spend on Bittensor.
#[non_exhaustive]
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
pub enum SpenderKind {
    /// The payer's own hotkey signed the spend, or was charged for mining (a registration or
    /// a commitment).
    #[codec(index = 0)]
    Hotkey,
    /// A protocol bridge relayed a payment authorized on `chain`.
    #[codec(index = 1)]
    Bridge { chain: OriginChain },
    /// A contract on Bittensor's own EVM.
    #[codec(index = 2)]
    EvmContract,
    /// A multisig or proxy held the deposit.
    #[codec(index = 3)]
    Multisig,
}

/// The way a message goes between the hub and a chain.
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
pub enum Direction {
    /// From the chain to the hub: an order of a portal.
    #[codec(index = 0)]
    Inbound,
    /// From the hub to the chain: what the hub tells a portal to pay or to mint.
    #[codec(index = 1)]
    Outbound,
}

/// The limits on what the bridges of one chain carry, in dollars with 9 decimals.
///
/// The hub counts every message in dollars: the stablecoin and tUSD at their face, and TAO
/// at the price of the canonical pool. A rate is what a window of one hour admits: what a
/// message uses of it is given back evenly over the hour.
#[freeze_struct("b234cca793267a0a")]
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
pub struct ChainLimits {
    /// The most that may be in escrow for the chain: the stablecoin that the chain's
    /// portals hold for the hub. A deposit that would raise it above this is refunded.
    pub escrow_cap: TusdBalance,
    /// The most that one message carries.
    pub per_message: TusdBalance,
    /// The hourly rate of the chain, for each direction.
    pub chain_hourly: TusdBalance,
    /// The hourly rate of each subnet on the chain, for each direction, unless the subnet
    /// has a rate of its own there.
    pub netuid_hourly: TusdBalance,
    /// The least of the stablecoin that one deposit locks. The protocol pays to carry a
    /// deposit and its answer, so a deposit must be worth carrying.
    pub min_deposit: TusdBalance,
    /// The hourly rate of each validator basket on the chain, for each direction.
    pub basket_hourly: TusdBalance,
    /// The most of one validator basket that the chain may have outstanding: the worth of
    /// the basket's shares on the chain. A purchase that would raise it above this is
    /// refunded.
    pub basket_cap: TusdBalance,
}

impl ChainLimits {
    /// The limits of a chain until the admin sets others: an escrow of 50,000 dollars,
    /// 2,000 dollars a message, 5,000 dollars an hour for the chain, 2,000 dollars an
    /// hour for each subnet and for each basket, deposits of five dollars or more, and
    /// 25,000 dollars of one basket outstanding.
    pub const PHASE_ONE: Self = Self {
        escrow_cap: TusdBalance::new(50_000_000_000_000),
        per_message: TusdBalance::new(2_000_000_000_000),
        chain_hourly: TusdBalance::new(5_000_000_000_000),
        netuid_hourly: TusdBalance::new(2_000_000_000_000),
        min_deposit: TusdBalance::new(5_000_000_000),
        basket_hourly: TusdBalance::new(2_000_000_000_000),
        basket_cap: TusdBalance::new(25_000_000_000_000),
    };
}

/// Where a bridge delivers on another chain what an account locked on Bittensor.
///
/// Reserved for lock-and-mint, which no runtime carries out yet.
#[non_exhaustive]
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
pub enum BridgeRecipient {
    /// An address on an EVM chain.
    #[codec(index = 0)]
    Evm(H160),
    /// An account on an SVM chain.
    #[codec(index = 1)]
    Svm([u8; 32]),
}

/// A payment that a bridge relays: who paid, on which chain, and the bridge's sequence number
/// of the payment there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgedPayment<AccountId> {
    pub payer: Payer<AccountId>,
    pub origin_chain: OriginChain,
    pub origin_nonce: u64,
}

/// Whether a netuid holds a subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubnetStatus {
    /// A subnet lives there. `generation` changes when the netuid is registered again.
    Live { generation: u64 },
    /// A subnet was dissolved and its stake is still being paid out.
    Dissolving,
    /// No subnet, and nothing left to pay out.
    Absent,
}

/// What a claim on root did ([`RailsStaking::claim_root`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootClaim {
    /// The weight that the claim used.
    pub weight: Weight,
    /// Whether the claim used up what the vault had earned at the validator. A claim that
    /// the staking pallet carries out uses up all of it, also the parts that it does not
    /// pay for because they are too small to sell. A claim that the pallet does not carry
    /// out, because it would pay less than the pallet's least, uses up nothing.
    pub used_up: bool,
}

/// What the hub of the rails needs from staking. The subtensor pallet implements it; the hub
/// does not depend on that pallet.
pub trait RailsStaking<AccountId> {
    /// Whether `netuid` holds a subnet.
    fn subnet_status(netuid: NetUid) -> SubnetStatus;

    /// The name in the identity the subnet published on chain, if it published one.
    fn subnet_name(netuid: NetUid) -> Option<Vec<u8>>;

    /// The block in which the subnet that lives at `netuid` was registered.
    fn subnet_registered_at(netuid: NetUid) -> u64;

    /// The TAO and the alpha in the pool of `netuid`.
    fn pool_reserves(netuid: NetUid) -> (TaoBalance, AlphaBalance);

    /// One above the highest netuid that a subnet can have. A new subnet takes the lowest
    /// netuid that is free, so the netuids of subnets stay below the limit of subnets.
    fn netuid_bound() -> u16;

    /// Opens the index hotkey of `netuid`, owned by `vault`.
    fn open_index(netuid: NetUid, vault: &AccountId) -> DispatchResult;

    /// Opens [`TAO_HOTKEY_ACCOUNT`] for staking on root, owned by `vault`
    /// ([`TAO_VAULT_ACCOUNT`]). It is not registered on root: it takes nothing, and on
    /// each subnet with an index hotkey it lends its stake weight to the children that
    /// the rule of the index hotkeys gives there. Opening it again changes nothing.
    fn open_tao_index(vault: &AccountId) -> DispatchResult;

    /// Whether `account` stakes at no hotkey and owns none.
    ///
    /// The staking pallet lets no other account add a hotkey to the list of an account
    /// of the hub ([`is_hub_account`]). This is for what was sent to an account before
    /// the runtime had that rule. The hub asks before it opens a validator basket, which
    /// unstakes at many validators in one order: the admin can open the basket under
    /// another number. A subnet has one vault, so the hub does not refuse it: the weight
    /// of an order covers the vault's list as it is
    /// ([`RailsStaking::unstake_walk_weight`]).
    fn is_unused(account: &AccountId) -> bool;

    /// At least the weight of what one unstake reads of the longest list of hotkeys that
    /// the account of a validator basket can come to have
    /// ([`BASKET_MAX_STAKING_HOTKEYS`]). The staking pallet lets such a list grow no
    /// further, and only by the hub's own stakes and claims. A call in a batch is weighed
    /// before the batch runs, and the calls before it can make a list longer: this bound
    /// holds whatever they do, for an account that staked nowhere when the hub opened its
    /// basket ([`RailsStaking::is_unused`]).
    fn unstake_walk_bound() -> Weight;

    /// At least the weight of what one unstake of `vault` does on top of the hub's
    /// benchmarks: the staking pallet reads the stake at every hotkey that the vault
    /// stakes at. The weight is for the list as it is now and `more` hotkeys: those that
    /// the hub itself can add before the unstake runs. The list grows no further than the
    /// longest that the account can come to have.
    fn unstake_walk_weight(vault: &AccountId, more: u32) -> Weight;

    /// At least the weight of one stake or one unstake on root.
    fn root_leg_weight() -> Weight;

    /// The alpha that `vault` has staked at the index hotkey of `netuid`.
    fn staked(vault: &AccountId, netuid: NetUid) -> AlphaBalance;

    /// Stakes `tao` of `vault`'s balance at the index hotkey of `netuid`. Returns the alpha
    /// it bought.
    fn stake(
        vault: &AccountId,
        netuid: NetUid,
        tao: TaoBalance,
    ) -> Result<AlphaBalance, DispatchError>;

    /// Unstakes `alpha` of `vault`'s from the index hotkey of `netuid`. Returns the TAO that
    /// reached `vault`'s balance.
    fn unstake(
        vault: &AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError>;

    /// Spends `tao` of `funder`'s balance as gamma of `netuid` at `service` for the payer of
    /// `payment`, valuing a TAO at no more than `tao_usd_price_cap`. Returns the alpha burned
    /// and the gamma spent.
    fn spend_at_service(
        funder: &AccountId,
        netuid: NetUid,
        service: &AccountId,
        tao: TaoBalance,
        tao_usd_price_cap: u64,
        payment: BridgedPayment<AccountId>,
    ) -> Result<(AlphaBalance, GammaBalance), DispatchError>;

    /// Takes the record of the TAO that the dissolution of `netuid` paid
    /// [`ALPHA_VAULT_ACCOUNT`] for its stake there: the TAO is in the vault's account.
    fn take_dissolved_tao(netuid: NetUid) -> TaoBalance;

    /// At least the weight of [`RailsStaking::open_index`].
    fn open_index_weight() -> Weight;

    /// The name in the on-chain identity of the coldkey that owns `hotkey`, if it has one.
    /// For clients: what to call a validator.
    fn identity_name(hotkey: &AccountId) -> Option<Vec<u8>>;

    /// Whether `validator` is registered on root. Root is the network of the validators
    /// that are paid a part of every subnet's emission. An account that stakes TAO at one
    /// of them earns a part of that validator's basket: the fund of subnet alpha that the
    /// validator's root dividends build.
    fn is_root_validator(validator: &AccountId) -> bool;

    /// The validators registered on root now, each with its uid there. A uid keeps its
    /// validator when the validator swaps its hotkey: the new hotkey takes the uid.
    fn root_validators() -> Vec<(u16, AccountId)>;

    /// At least the weight of [`RailsStaking::root_validators`].
    fn root_validators_weight() -> Weight;

    /// The TAO that `vault` has staked on root at `validator`.
    fn root_staked(vault: &AccountId, validator: &AccountId) -> TaoBalance;

    /// The least TAO that one stake or one unstake on root moves. An unstake of all that
    /// is staked at a validator may be less.
    fn min_root_stake() -> TaoBalance;

    /// Stakes `tao` of `vault`'s balance on root at `validator`: one for one, no pool.
    /// Returns the stake that it added. That can be less than `tao`: staking keeps the
    /// existential deposit in `vault`.
    fn stake_root(
        vault: &AccountId,
        validator: &AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError>;

    /// Unstakes `tao` of `vault`'s stake on root at `validator`. Returns the TAO that
    /// reached `vault`'s balance. That can be more than `tao`: if less than the smallest
    /// nomination would stay at the validator, that rest is unstaked with it.
    fn unstake_root(
        vault: &AccountId,
        validator: &AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError>;

    /// Claims what `vault` has earned on root at `validator`: its part of the validator's
    /// basket is sold for TAO, and the TAO is staked on root at `validator`. Returns what
    /// the claim did, or why it failed and the weight that it used until then.
    fn claim_root(
        vault: &AccountId,
        validator: &AccountId,
    ) -> Result<RootClaim, (DispatchError, Weight)>;

    /// At least the weight of [`RailsStaking::claim_root`] at `validator` now.
    fn claim_root_weight(validator: &AccountId) -> Weight;

    /// Benchmark setup: makes sure a subnet lives on which a vault can stake, unstake and
    /// buy credits, and returns its netuid. Each `index` is another subnet.
    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_subnet(index: u16) -> NetUid;

    /// Benchmark setup: makes sure a service takes credits on the subnet at `netuid`, and
    /// returns its account.
    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_service(netuid: NetUid) -> AccountId;

    /// Benchmark setup: makes sure a validator is registered on root at which a vault can
    /// stake, and returns its hotkey. Each `index` is another validator.
    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_root_validator(index: u16) -> AccountId;
}

/// The stablecoin a bridge locks on its origin chain.
#[non_exhaustive]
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
pub enum StableAsset {
    #[codec(index = 0)]
    Usdc,
    #[codec(index = 1)]
    Usdt,
}

impl StableAsset {
    /// The decimals the stablecoin has on its origin chain. The hub counts in 9, so a
    /// bridge pays out in units of `10^(9 - decimals)` of the hub's.
    ///
    /// Both have 6 on Ethereum and on Base. A chain where the stablecoin has other
    /// decimals needs an asset of its own here.
    pub const fn decimals(self) -> u32 {
        match self {
            Self::Usdc | Self::Usdt => 6,
        }
    }
}

/// A linearly refilling allowance.
///
/// At most `limit` can be consumed at once, and what was consumed is given back evenly over
/// `period` blocks: an empty window is full again after `period` blocks. The contracts on
/// the other side of a bridge implement the same algorithm over seconds.
#[freeze_struct("7774687af4f0bd66")]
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
pub struct RateWindow {
    /// The most that can be outstanding in the window.
    pub limit: u64,
    /// Blocks an exhausted window takes to refill. Zero behaves as one.
    pub period: u32,
    /// What was consumed, as of `updated_at`.
    pub used: u64,
    /// The block `used` was last brought up to date.
    pub updated_at: u32,
}

impl RateWindow {
    /// A full window.
    pub const fn new(limit: u64, period: u32) -> Self {
        Self {
            limit,
            period,
            used: 0,
            updated_at: 0,
        }
    }

    /// What is still consumed at `now`, after the refill since `updated_at`.
    pub fn used_at(&self, now: u32) -> u64 {
        let elapsed = u128::from(now.saturating_sub(self.updated_at));
        let refill = u128::from(self.limit)
            .saturating_mul(elapsed)
            .checked_div(u128::from(self.period.max(1)))
            .unwrap_or(u128::MAX);
        self.used
            .saturating_sub(u64::try_from(refill).unwrap_or(u64::MAX))
    }

    /// What can be consumed at `now`.
    pub fn available_at(&self, now: u32) -> u64 {
        self.limit.saturating_sub(self.used_at(now))
    }

    /// Consumes `amount` at `now`. Returns `false`, changing nothing, if it does not fit.
    pub fn try_consume(&mut self, now: u32, amount: u64) -> bool {
        let used = self.used_at(now);
        match used.checked_add(amount) {
            Some(next) if next <= self.limit => {
                self.used = next;
                self.updated_at = now;
                true
            }
            _ => false,
        }
    }

    /// The same consumption under new terms, as an administrator sets them at `now`.
    pub fn retargeted(&self, now: u32, limit: u64, period: u32) -> Self {
        Self {
            limit,
            period,
            used: self.used_at(now),
            updated_at: now,
        }
    }

    /// The same consumption at `now` under terms that changed at some block since
    /// `updated_at`, for a window that is brought up to date only when it is used.
    ///
    /// What was consumed is given back at the slower of the two rates for the whole of
    /// that time. So the window never admits more than the old terms or the new ones
    /// allow, whenever the change was: lower terms hold from the block that set them.
    pub fn under_new_terms(&self, now: u32, limit: u64, period: u32) -> Self {
        let refilled_slowly = Self {
            limit,
            period,
            ..*self
        }
        .used_at(now);
        Self {
            limit,
            period,
            used: self.used_at(now).max(refilled_slowly),
            updated_at: now,
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use sp_runtime::{AccountId32, traits::AccountIdConversion};

    use super::*;
    use crate::Token;

    #[test]
    fn window_consumes_up_to_its_limit() {
        let mut window = RateWindow::new(100, 10);
        assert!(window.try_consume(5, 60));
        assert!(window.try_consume(5, 40));
        assert!(!window.try_consume(5, 1));
        assert_eq!(window.available_at(5), 0);
    }

    #[test]
    fn window_refills_linearly_and_never_past_its_limit() {
        let mut window = RateWindow::new(100, 10);
        assert!(window.try_consume(0, 100));
        assert_eq!(window.available_at(1), 10);
        assert_eq!(window.available_at(5), 50);
        assert_eq!(window.available_at(10), 100);
        assert_eq!(window.available_at(u32::MAX), 100);
    }

    #[test]
    fn failed_consume_changes_nothing() {
        let mut window = RateWindow::new(100, 10);
        assert!(window.try_consume(0, 100));
        let before = window;
        assert!(!window.try_consume(3, 31));
        assert_eq!(window, before);
        assert!(window.try_consume(3, 30));
    }

    #[test]
    fn window_does_not_overflow() {
        let mut window = RateWindow::new(u64::MAX, 1);
        assert!(window.try_consume(0, u64::MAX));
        assert!(!window.try_consume(0, 1));
        assert_eq!(window.available_at(u32::MAX), u64::MAX);
    }

    #[test]
    fn zero_period_refills_every_block() {
        let mut window = RateWindow::new(100, 0);
        assert!(window.try_consume(7, 100));
        assert!(!window.try_consume(7, 1));
        assert!(window.try_consume(8, 100));
    }

    #[test]
    fn zero_limit_admits_nothing() {
        let mut window = RateWindow::new(0, 10);
        assert!(!window.try_consume(1, 1));
        assert!(window.try_consume(1, 0));
    }

    #[test]
    fn retargeting_keeps_consumption() {
        let mut window = RateWindow::new(100, 10);
        assert!(window.try_consume(0, 100));
        // Half refilled, then the limit drops below what is still consumed.
        let lowered = window.retargeted(5, 20, 10);
        assert_eq!(lowered.used, 50);
        assert_eq!(lowered.available_at(5), 0);
        // 20 per 10 blocks: the excess clears at the new rate.
        assert_eq!(lowered.available_at(20), 0);
        assert_eq!(lowered.available_at(30), 20);
    }

    #[test]
    fn new_terms_give_back_at_the_slower_rate() {
        let mut window = RateWindow::new(1_000, 100);
        assert!(window.try_consume(0, 800));

        // The terms fell to 500 at block 0, and the window is first used again later. It
        // gives back five a block from block 0 on, not ten.
        assert_eq!(window.under_new_terms(0, 500, 100).available_at(0), 0);
        assert_eq!(window.under_new_terms(60, 500, 100).used, 500);
        assert_eq!(window.under_new_terms(60, 500, 100).available_at(60), 0);
        assert_eq!(window.under_new_terms(100, 500, 100).available_at(100), 200);

        // The terms rose: what was consumed is given back at the old rate until the
        // window is used, and the higher limit holds at once.
        let raised = window.under_new_terms(10, 5_000, 100);
        assert_eq!(raised.used, 700);
        assert_eq!(raised.available_at(10), 4_300);

        // The same terms change nothing, and a window that was never used is full.
        assert_eq!(
            window.under_new_terms(30, 1_000, 100).used,
            window.used_at(30)
        );
        assert_eq!(
            RateWindow::default()
                .under_new_terms(7, 300, 100)
                .available_at(7),
            300
        );
    }

    #[test]
    fn codec_indices_are_pinned() {
        assert_eq!(OriginChain::Bittensor.encode(), vec![0]);
        assert_eq!(OriginChain::BittensorEvm.encode(), vec![1]);
        assert_eq!(OriginChain::Evm(8453).encode()[0], 2);
        assert_eq!(OriginChain::Svm(1).encode()[0], 3);
        assert_eq!(Payer::<u64>::Ss58(1).encode()[0], 0);
        // The chain comes first in a payer on an EVM chain: 8 bytes, then the 20 of the
        // address.
        let payer = Payer::<u64>::Evm {
            chain_id: 8453,
            address: H160::repeat_byte(0xAB),
        };
        assert_eq!(
            payer.encode(),
            [&[1][..], &8453u64.to_le_bytes(), &[0xAB; 20]].concat()
        );
        assert_eq!(SpenderKind::Hotkey.encode(), vec![0]);
        assert_eq!(
            SpenderKind::Bridge {
                chain: OriginChain::Evm(1)
            }
            .encode()[0],
            1
        );
        assert_eq!(SpenderKind::EvmContract.encode(), vec![2]);
        assert_eq!(SpenderKind::Multisig.encode(), vec![3]);
        assert_eq!(StableAsset::Usdc.encode(), vec![0]);
        assert_eq!(StableAsset::Usdt.encode(), vec![1]);
        assert_eq!(Direction::Inbound.encode(), vec![0]);
        assert_eq!(Direction::Outbound.encode(), vec![1]);
        assert_eq!(BridgeRecipient::Evm(H160::zero()).encode()[0], 0);
        assert_eq!(BridgeRecipient::Svm([0; 32]).encode()[0], 1);
    }

    #[test]
    fn the_first_limits_of_a_chain_are_the_tight_ones() {
        const DOLLAR: u64 = 1_000_000_000;
        let limits = ChainLimits::PHASE_ONE;
        assert_eq!(limits.escrow_cap.to_u64(), 50_000 * DOLLAR);
        assert_eq!(limits.per_message.to_u64(), 2_000 * DOLLAR);
        assert_eq!(limits.chain_hourly.to_u64(), 5_000 * DOLLAR);
        assert_eq!(limits.netuid_hourly.to_u64(), 2_000 * DOLLAR);
        assert_eq!(limits.min_deposit.to_u64(), 5 * DOLLAR);
        assert_eq!(limits.basket_hourly.to_u64(), 2_000 * DOLLAR);
        assert_eq!(limits.basket_cap.to_u64(), 25_000 * DOLLAR);
    }

    #[test]
    fn the_tao_accounts_are_derived_off_both_curves() {
        for (domain, account) in [
            (TAO_VAULT_DOMAIN, TAO_VAULT_ACCOUNT),
            (TAO_HOTKEY_DOMAIN, TAO_HOTKEY_ACCOUNT),
            (ALPHA_VAULT_DOMAIN, ALPHA_VAULT_ACCOUNT),
        ] {
            assert_eq!(
                subtensor_hashed::safe::safe_derived_account(domain, &()),
                Some(account)
            );
            assert!(subtensor_hashed::mldsa::rejects_legacy_public_keys(
                &account
            ));
        }
        assert!(is_hub_account(&TAO_VAULT_ACCOUNT));
        assert!(is_hub_account(&ALPHA_VAULT_ACCOUNT));
        assert!(is_alpha_vault(&ALPHA_VAULT_ACCOUNT));
        assert!(!is_hub_account(&TAO_HOTKEY_ACCOUNT));
        assert!(is_tao_hotkey(&TAO_HOTKEY_ACCOUNT));
        assert!(is_tao_vault(&TAO_VAULT_ACCOUNT));
    }

    #[test]
    fn an_account_of_the_hub_is_told_by_its_first_bytes() {
        let hub: AccountId32 = HUB_PALLET_ID.into_account_truncating();
        let vault: AccountId32 = HUB_PALLET_ID.into_sub_account_truncating((*b"vlt/", 7u16));
        let basket: AccountId32 = HUB_PALLET_ID.into_sub_account_truncating((*b"bkt/", 1u16));
        for account in [&hub, &vault, &basket] {
            assert!(is_hub_account(account));
        }
        // Only the account of a basket is one.
        assert!(is_basket_account(&basket));
        let any_basket: AccountId32 =
            HUB_PALLET_ID.into_sub_account_truncating((BASKET_ACCOUNT_TAG, u16::MAX));
        assert!(is_basket_account(&any_basket));
        assert!(!is_basket_account(&hub));
        assert!(!is_basket_account(&vault));
        // The tag of a basket under another pallet id is no basket of the hub.
        let elsewhere: AccountId32 =
            PalletId(*b"bt/cpool").into_sub_account_truncating((BASKET_ACCOUNT_TAG, 1u16));
        assert!(!is_basket_account(&elsewhere));
        // The account of another pallet, and accounts with keys.
        let other: AccountId32 = PalletId(*b"bt/cpool").into_account_truncating();
        assert!(!is_hub_account(&other));
        assert!(!is_hub_account(&AccountId32::new([0u8; 32])));
        assert!(!is_hub_account(&AccountId32::new([0x6d; 32])));
        // The pallet id alone, without the tag of a pallet account, is no hub account.
        let mut bare = [0u8; 32];
        bare[..8].copy_from_slice(&HUB_PALLET_ID.0);
        assert!(!is_hub_account(&AccountId32::new(bare)));
    }

    #[test]
    fn the_same_address_on_two_chains_is_two_payers() {
        let address = H160::repeat_byte(0xAB);
        let on = |chain_id| Payer::<u64>::Evm { chain_id, address };
        assert_ne!(on(8453), on(1));
        assert_ne!(on(8453).encode(), on(1).encode());
        assert_eq!(OriginChain::Evm(8453).evm_chain_id(), Some(8453));
        for chain in [
            OriginChain::Bittensor,
            OriginChain::BittensorEvm,
            OriginChain::Svm(8453),
        ] {
            assert_eq!(chain.evm_chain_id(), None);
        }
    }
}
