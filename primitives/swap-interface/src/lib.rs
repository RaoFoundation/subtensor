#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::too_many_arguments)]
use core::ops::Neg;

use frame_support::pallet_prelude::*;
use frame_support::weights::WeightMeter;
pub use order::*;
use substrate_fixed::types::U64F64;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

mod order;

/// Coarse failure classification for protocol-owned basket operations. Callers may recover from
/// an oversized input by chunking, and may explicitly write off a terminally untradeable asset;
/// every other error remains fatal so accounting/transfer failures are never mistaken for dust.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwapFailureKind {
    InputTooLarge,
    TerminalLiquidity,
    Other,
}

pub trait SwapEngine<O: Order>: DefaultPriceLimit<O::PaidIn, O::PaidOut> {
    fn swap(
        netuid: NetUid,
        order: O,
        price_limit: TaoBalance,
        drop_fees: bool,
        should_rollback: bool,
    ) -> Result<SwapResult<O::PaidIn, O::PaidOut>, DispatchError>;

    /// Execute all swap validation and AMM math without writing storage, returning
    /// the metadata required to commit or validate reuse against unchanged pool state.
    fn prepare_swap(
        netuid: NetUid,
        order: O,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> Result<PreparedSwap<O::PaidIn, O::PaidOut>, DispatchError>;

    /// Return `true` when `prepared` produces the exact same `SwapResult` and
    /// success/error outcome as executing `(netuid, order, price_limit, drop_fees)`
    /// against the same unchanged pool state.
    fn can_reuse_prepared_swap(
        prepared: &PreparedSwap<O::PaidIn, O::PaidOut>,
        netuid: NetUid,
        order: &O,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> bool;
}

pub trait SwapHandler {
    fn swap<O: Order>(
        netuid: NetUid,
        order: O,
        price_limit: TaoBalance,
        drop_fees: bool,
        should_rollback: bool,
    ) -> Result<SwapResult<O::PaidIn, O::PaidOut>, DispatchError>
    where
        Self: SwapEngine<O>;
    fn sim_swap<O: Order>(
        netuid: NetUid,
        order: O,
    ) -> Result<SwapResult<O::PaidIn, O::PaidOut>, DispatchError>
    where
        Self: SwapEngine<O>;

    /// Execute all swap validation and AMM math without writing storage, returning
    /// the metadata required to commit or validate reuse against unchanged pool state.
    fn prepare_swap<O: Order>(
        netuid: NetUid,
        order: O,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> Result<PreparedSwap<O::PaidIn, O::PaidOut>, DispatchError>
    where
        Self: SwapEngine<O>;

    /// Return `true` when `prepared` produces the exact same `SwapResult` and
    /// success/error outcome as executing `(netuid, order, price_limit, drop_fees)`
    /// against the same unchanged pool state.
    fn can_reuse_prepared_swap<O: Order>(
        prepared: &PreparedSwap<O::PaidIn, O::PaidOut>,
        netuid: NetUid,
        order: &O,
        price_limit: TaoBalance,
        drop_fees: bool,
    ) -> bool
    where
        Self: SwapEngine<O>;

    /// Persist the side effects of a prepared swap (initializing PalSwap if needed)
    /// without re-running AMM math or re-reading reserves.
    fn commit_prepared_swap<PaidIn: Token, PaidOut: Token>(
        prepared: &PreparedSwap<PaidIn, PaidOut>,
    );

    fn approx_fee_amount<T: Token>(netuid: NetUid, amount: T) -> T;
    fn current_alpha_price(netuid: NetUid) -> U64F64;

    /// Returns `(price, tao_reserve, alpha_reserve)` using whatever reserves were already
    /// loaded while computing the spot price (`None` if the reserve was not read).
    ///
    /// Callers that reuse a returned `Some(tao_reserve)` / `Some(alpha_reserve)` in place of
    /// reading `SubnetTAO` / `SubnetAlphaIn` rely on the swap implementation's configured
    /// `TaoReserve` / `AlphaReserve` sharing the same backing storage (as in Subtensor's
    /// runtime wiring).
    fn current_alpha_price_with_reserves(
        netuid: NetUid,
    ) -> (U64F64, Option<TaoBalance>, Option<AlphaBalance>) {
        (Self::current_alpha_price(netuid), None, None)
    }

    /// Same as [`Self::current_alpha_price`], reusing an already-loaded subnet mechanism.
    ///
    /// Precondition: `mechanism` must match the value returned by the swap implementation's
    /// `SubnetInfo::mechanism(netuid)` (in Subtensor's runtime wiring,
    /// `SubnetMechanism::<T>::get(netuid)`).
    fn current_alpha_price_with_mechanism(netuid: NetUid, _mechanism: u16) -> U64F64 {
        Self::current_alpha_price(netuid)
    }

    /// Same as [`Self::current_alpha_price`], reusing an already-loaded alpha reserve.
    ///
    /// Precondition: `alpha_reserve` must match the value returned by the swap
    /// implementation's `AlphaReserve::reserve(netuid)` (in Subtensor's runtime wiring,
    /// `SubnetAlphaIn::<T>::get(netuid)`).
    fn current_alpha_price_with_alpha_reserve(
        netuid: NetUid,
        _alpha_reserve: AlphaBalance,
    ) -> U64F64 {
        Self::current_alpha_price(netuid)
    }

    fn max_price<C: Token>() -> C;
    fn min_price<C: Token>() -> C;
    fn adjust_protocol_liquidity(
        netuid: NetUid,
        tao_delta: TaoBalance,
        alpha_delta: AlphaBalance,
    ) -> (TaoBalance, AlphaBalance);
    fn protocol_alpha_reservoir(netuid: NetUid) -> AlphaBalance;
    fn protocol_tao_reservoir(netuid: NetUid) -> TaoBalance;
    fn clear_protocol_liquidity_reservoirs(netuid: NetUid);
    fn clear_protocol_liquidity(netuid: NetUid, weight_meter: &mut WeightMeter) -> bool;
    fn init_swap(netuid: NetUid, maybe_price: Option<U64F64>);
    fn get_alpha_amount_for_tao(netuid: NetUid, tao_amount: TaoBalance) -> AlphaBalance;

    /// Maximum conservative gross input accepted by one swap for this order. Protocol basket
    /// swaps drop fees, so the input-reserve multiple is exact for their use. Larger operations
    /// must be executed in sequential chunks so each chunk observes the reserves left by the
    /// previous one.
    fn max_swap_input<O: Order>(netuid: NetUid) -> O::PaidIn
    where
        Self: SwapEngine<O>;

    /// Classify a swap error without making callers depend on a concrete swap pallet's module
    /// error indices.
    fn classify_failure(error: &DispatchError) -> SwapFailureKind;
}

/// Combined swap + balance execution interface for limit orders.
///
/// Wraps the complete buy/sell operation: AMM state update (via `SwapHandler`),
/// pool reserve accounting, and user balance changes (TAO free balance /
/// alpha staking). Implemented by `pallet_subtensor::Pallet<T>` using
/// `stake_into_subnet` / `unstake_from_subnet`.
pub trait OrderSwapInterface<AccountId> {
    /// Buy alpha with TAO: debit `tao_amount` from `coldkey`'s free balance,
    /// credit resulting alpha as stake at `hotkey` on `netuid`.
    ///
    /// When `validate` is `true` the implementation enforces subnet
    /// existence, hotkey registration, minimum stake amount, sufficient
    /// coldkey balance, and sets the staking rate-limit flag for `(hotkey,
    /// coldkey, netuid)` after a successful stake. Pass `false` for internal
    /// pallet-intermediary swaps that must bypass these user-facing guards.
    /// Buy alpha with TAO: debit `tao_amount` from `coldkey`'s free balance,
    /// credit resulting alpha as stake at `hotkey` on `netuid`.
    ///
    /// **Implementations MUST be transactional** (wrap in
    /// `frame_support::storage::with_transaction` or annotate with
    /// `#[frame_support::transactional]`). The implementation debits the
    /// caller's balance before the pool swap; if the swap fails the debit
    /// must be rolled back to leave the caller's state unchanged.
    fn buy_alpha(
        coldkey: &AccountId,
        hotkey: &AccountId,
        netuid: NetUid,
        tao_amount: TaoBalance,
        limit_price: TaoBalance,
        validate: bool,
    ) -> Result<AlphaBalance, DispatchError>;

    /// Sell alpha for TAO: remove `alpha_amount` from `coldkey`'s stake at
    /// `hotkey` on `netuid`, credit resulting TAO to `coldkey`'s free balance.
    ///
    /// When `validate` is `true` the implementation enforces subnet
    /// existence, hotkey registration, minimum stake amount, sufficient alpha
    /// balance, and checks that the staking rate-limit flag is not set for
    /// `(hotkey, coldkey, netuid)` (i.e. the account did not stake this
    /// block). Pass `false` for internal pallet-intermediary swaps.
    /// Sell alpha for TAO: remove `alpha_amount` from `coldkey`'s stake at
    /// `hotkey` on `netuid`, credit resulting TAO to `coldkey`'s free balance.
    ///
    /// **Implementations MUST be transactional** (wrap in
    /// `frame_support::storage::with_transaction` or annotate with
    /// `#[frame_support::transactional]`). The implementation decrements the
    /// caller's stake before the pool swap; if the swap fails the decrement
    /// must be rolled back to leave the caller's state unchanged.
    fn sell_alpha(
        coldkey: &AccountId,
        hotkey: &AccountId,
        netuid: NetUid,
        alpha_amount: AlphaBalance,
        limit_price: TaoBalance,
        validate: bool,
    ) -> Result<TaoBalance, DispatchError>;

    /// Current spot price: TAO per alpha, same scale as
    /// `SwapHandler::current_alpha_price`.
    fn current_alpha_price(netuid: NetUid) -> U64F64;

    /// Transfer `amount` TAO from `from`'s free balance to `to`'s free balance.
    ///
    /// Used by the batch executor to distribute TAO from the pallet intermediary
    /// account (which may drain to zero) to sell-order signers and fee recipients.
    fn transfer_tao(from: &AccountId, to: &AccountId, amount: TaoBalance) -> DispatchResult;

    /// Transfer `amount` TAO from `from` to `to` while preserving `from` above
    /// the existential deposit so order execution cannot silently reap a maker
    /// account and wipe its remaining `ApprovedOrders` and nonce watermark.
    fn transfer_tao_keep_alive(
        from: &AccountId,
        to: &AccountId,
        amount: TaoBalance,
    ) -> DispatchResult;

    /// Total spendable TAO balance for `who`, including the existential deposit
    /// (`Preservation::Expendable`, `Fortitude::Polite`).
    fn expendable_tao_balance(who: &AccountId) -> TaoBalance;

    /// Maximum TAO balance that `who` can spend without dropping below the
    /// existential deposit (`Preservation::Preserve`, `Fortitude::Polite`).
    fn keep_alive_tao_balance(who: &AccountId) -> TaoBalance;

    /// Move `amount` staked alpha directly between two (coldkey, hotkey) pairs
    /// on `netuid` **without going through the AMM pool**.
    ///
    /// This is a pure stake-accounting transfer used for internal order
    /// matching in `execute_batched_orders`: it lets the pallet collect alpha
    /// from sell-order signers into its intermediary account, and later
    /// distribute alpha to buy-order signers, all without touching the pool.
    ///
    /// When `validate_sender` is `true`, the sender side is validated before
    /// the transfer: subnet existence, subtoken enabled, minimum stake amount,
    /// and the staking rate-limit flag for `(from_hotkey, from_coldkey,
    /// netuid)` is checked — the transfer is rejected if `from_coldkey`
    /// already staked this block.
    ///
    /// When `validate_receiver` is `true`, the staking rate-limit flag for
    /// `(to_hotkey, to_coldkey, netuid)` is set after the transfer, marking
    /// that `to_coldkey` has received stake this block.
    ///
    /// The two flags are intentionally separate so that each call site can
    /// opt into only the half it needs:
    /// - Collecting alpha from users into the pallet intermediary:
    ///   `validate_sender: true, validate_receiver: false` — validates the
    ///   user but does not rate-limit the intermediary account.
    /// - Distributing alpha from the pallet intermediary to buyers:
    ///   `validate_sender: false, validate_receiver: true` — skips checking
    ///   the intermediary (which would fail) and rate-limits the buyer.
    fn transfer_staked_alpha(
        from_coldkey: &AccountId,
        from_hotkey: &AccountId,
        to_coldkey: &AccountId,
        to_hotkey: &AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
        validate_sender: bool,
        validate_receiver: bool,
    ) -> DispatchResult;

    /// Set up a subnet for benchmark execution.
    ///
    /// Called once per benchmark before any orders are built. Implementations
    /// should initialise the subnet (registers it, enables the subtoken, seeds
    /// pool reserves) so that price queries and swaps succeed.
    /// The default is a no-op; override in runtime implementations.
    #[cfg(feature = "runtime-benchmarks")]
    fn set_up_netuid_for_benchmark(_netuid: NetUid) {}

    /// Register `hotkey` as owned by `coldkey`.
    ///
    /// Called during `on_genesis` and `on_runtime_upgrade` to claim ownership of
    /// the pallet's hotkey before any external actor can register it. Safe to call
    /// multiple times — is a no-op if the hotkey account already exists.
    fn register_pallet_hotkey(coldkey: &AccountId, hotkey: &AccountId) -> DispatchResult;

    /// Returns `true` if `coldkey` is the registered owner of `hotkey`.
    fn pallet_hotkey_registered(coldkey: &AccountId, hotkey: &AccountId) -> bool;

    /// Set up accounts for benchmark execution.
    ///
    /// Called once per order before the benchmarked extrinsic runs. Implementations
    /// should fund `coldkey` with sufficient TAO (and alpha for sell orders) and
    /// register `hotkey` on the relevant subnet so that swap operations succeed.
    /// The default is a no-op; override in runtime implementations.
    #[cfg(feature = "runtime-benchmarks")]
    fn set_up_acc_for_benchmark(_hotkey: &AccountId, _coldkey: &AccountId) {}
}

pub trait DefaultPriceLimit<PaidIn, PaidOut>
where
    PaidIn: Token,
    PaidOut: Token,
{
    fn default_price_limit<C: Token>() -> C;
}

/// In-memory result of a simulated dynamic AMM swap together with the minimal
/// metadata needed to commit it or prove exact reuse for another price limit
/// without re-running Balancer math or re-reading pool state.
///
/// Callers must guarantee that subnet mechanism, pool reserves, balancer weights,
/// fee rate, and initialization state have not changed since preparation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSwap<PaidIn, PaidOut>
where
    PaidIn: Token,
    PaidOut: Token,
{
    pub result: SwapResult<PaidIn, PaidOut>,
    pub netuid: NetUid,
    pub amount_in: PaidIn,
    pub price_limit: TaoBalance,
    pub drop_fees: bool,
    pub initialized: bool,
    pub current_price: U64F64,
    /// `Some(target_price)` when the prepared swap filled `requested_delta_in`
    /// without clamping to `price_limit`.
    pub full_fill_target_price: Option<U64F64>,
}

/// Externally used swap result (for RPC)
#[freeze_struct("6a03533fc53ccfb8")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct SwapResult<PaidIn, PaidOut>
where
    PaidIn: Token,
    PaidOut: Token,
{
    pub amount_paid_in: PaidIn,
    pub amount_paid_out: PaidOut,
    pub fee_paid: PaidIn,
    pub fee_to_block_author: PaidIn,
}

impl<PaidIn, PaidOut> SwapResult<PaidIn, PaidOut>
where
    PaidIn: Token,
    PaidOut: Token,
{
    pub fn paid_in_reserve_delta(&self) -> i128 {
        self.amount_paid_in.to_u64() as i128
    }

    pub fn paid_in_reserve_delta_i64(&self) -> i64 {
        self.paid_in_reserve_delta()
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    pub fn paid_out_reserve_delta(&self) -> i128 {
        (self.amount_paid_out.to_u64() as i128).neg()
    }

    pub fn paid_out_reserve_delta_i64(&self) -> i64 {
        (self.amount_paid_out.to_u64() as i128)
            .neg()
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }
}
