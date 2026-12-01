//! The pool adapter the pallet reads through and moves funds through (DESIGN-v2 section 2).
//!
//! `pallet_lending` does not depend on `pallet_subtensor`; subtensor implements this trait. The
//! reads feed the gates and quotes. The legs move TAO, alpha, reserves and issuance; the pallet
//! checks every gate and computes every quote before it calls a leg, so a leg never decides a
//! position's outcome. Each swap leg moves the reserves as `Config::Curve` quotes it from the
//! pool's reserves, weight and fee, and returns the amount the pool actually gave; the pallet
//! refuses a leg whose result differs from its quote.

use alloc::vec::Vec;
use frame_support::dispatch::DispatchResult;
use sp_arithmetic::Perquintill;
use sp_runtime::DispatchError;
use subtensor_runtime_common::NetUid;

use crate::math::{curve::FeeRate, fixed::Price};

/// Read access to subnet pools and the write legs of the positions. `AccountId` is the holder
/// of TAO balances and of the alpha that custody keeps.
pub trait LendingPoolInterface<AccountId> {
    /// Every live non-root subnet.
    fn live_subnets() -> Vec<NetUid>;
    /// Upper bound on `live_subnets().len()` (the registration `SubnetLimit`): the emission-set
    /// gate of `open_short` and `increase_short` is charged per live subnet.
    fn subnet_limit() -> u32;
    /// The subnet's slow price `S`, rao TAO per rao alpha: the per-block EMA of the pool's spot
    /// price that the runtime keeps for every live subnet and ranks deregistration by. It is
    /// the one price lending reads: a short's debt, cover, rate and minimum size.
    fn slow_price(netuid: NetUid) -> Price;
    /// Live pool TAO reserve (`SubnetTAO`) in rao; lending custody is not in it.
    fn pool_tao(netuid: NetUid) -> u64;
    /// Live pool alpha reserve (`SubnetAlphaIn`) in rao.
    fn subnet_alpha_in(netuid: NetUid) -> u64;
    /// The pool's Balancer quote (TAO) weight; 1/2 is constant product.
    fn quote_weight(netuid: NetUid) -> Perquintill;
    /// The fee rate the pool's swaps take from their input, in units of 1/65535.
    fn swap_fee(netuid: NetUid) -> FeeRate;
    /// Total alpha issued on the subnet (`SubnetAlphaOut` plus the pool reserve), in rao. The
    /// synthetic mint counts against the supply cap (SPEC P23).
    fn alpha_issuance(netuid: NetUid) -> u64;
    /// Whether `netuid` is in the emission set now: the subnets the coinbase gives a nonzero
    /// share of the block's TAO emission, by the runtime's own eligibility and share logic.
    /// Shorts open and grow only on such a subnet (Jacob, Nov 27). Read-only. The cost is one
    /// pass over the live subnets, which the benchmarks of `open_short` and `increase_short`
    /// measure per live subnet.
    fn is_in_emission_set(netuid: NetUid) -> bool;
    /// The subnet `get_network_to_prune` would deregister now, if any. No short is minted on it.
    /// The cost is one pass over the live subnets.
    fn prune_candidate() -> Option<NetUid>;
    /// Alpha outside the pool (`SubnetAlphaOut`) in rao, on a subnet whose dissolution pays its
    /// holders by the legacy rule (registered at or before `TaoInRefundDeploymentBlock`, where
    /// `dissolution_protocol_alpha_value` leaves the pool's alpha out); `None` on any other.
    fn legacy_alpha_out(netuid: NetUid) -> Option<u64>;
    /// The yearly yield `y` of the subnet's stakers in bps, from what the coinbase wrote for
    /// the last block: `floor(v * BLOCKS_PER_YEAR * 10_000 / A)`, with `v` the alpha of the
    /// block's emission that went to the validators and their stakers (`SubnetAlphaOutEmission`
    /// times the validator share less root's share, floored: what the block added to
    /// `PendingValidatorEmission`) and `A` the alpha held outside the pool (`SubnetAlphaOut`).
    /// Both are alpha, so no price enters. Zero on a subnet with no alpha outside the pool or
    /// one the coinbase does not emit to; saturates at `u32::MAX`. A position's rate floor is
    /// `max(apr, y + m)` (`LendingParams::rate_curve`).
    fn staker_yield_bps(netuid: NetUid) -> u32;
    /// Free TAO balance of `who` in rao.
    fn tao_balance(who: &AccountId) -> u64;
    /// Alpha of `netuid` held by `who` (the custody's locked alpha for a long).
    fn held_alpha(who: &AccountId, netuid: NetUid) -> u64;

    /// Registers `hotkey`, the hotkey custody alpha is staked on, as owned by `coldkey`. A
    /// no-op if it is already registered to `coldkey`.
    fn register_pallet_hotkey(coldkey: &AccountId, hotkey: &AccountId) -> DispatchResult;

    /// Moves `amount` TAO from `from` to `to`. Returns the TAO moved. Like every leg below, it
    /// records no TAO flow, protocol flow or subnet volume (SPEC I18, I19).
    fn transfer_tao(from: &AccountId, to: &AccountId, amount: u64) -> Result<u64, DispatchError>;
    /// Moves `amount` TAO from `from` into the subnet pool's TAO reserve: the proceeds of a
    /// defaulted short and the repayment of a long's debt. Pool-internal; not flow (SPEC I19).
    /// Returns the TAO credited.
    fn credit_pool_tao(netuid: NetUid, from: &AccountId, amount: u64)
    -> Result<u64, DispatchError>;
    /// [`Self::credit_pool_tao`] for a subnet being dissolved: the TAO moves into its pool
    /// reserve but is not added to `TotalStake`, which dissolution already took the subnet's
    /// pool TAO out of (`do_dissolve_network`). Returns the TAO credited.
    fn credit_dissolving_tao(
        netuid: NetUid,
        from: &AccountId,
        amount: u64,
    ) -> Result<u64, DispatchError>;
    /// Burns `amount` TAO of `from`, the way the runtime burns TAO elsewhere: the deposit of a
    /// defaulted short (SPEC section 1 item 4). Returns the TAO burned.
    fn burn_tao(from: &AccountId, amount: u64) -> Result<u64, DispatchError>;
    /// Recycles `amount` TAO of `from`, the way the runtime recycles TAO elsewhere: the TAO
    /// leaves `from` and total issuance falls by it. Every interest payment (v2.2). Returns
    /// the TAO recycled.
    fn recycle_tao(from: &AccountId, amount: u64) -> Result<u64, DispatchError>;
    /// Mints `q` alpha, sells it into the pool and pays the TAO out to `to`. Returns the TAO
    /// paid (`P`).
    fn mint_and_sell(netuid: NetUid, q: u64, to: &AccountId) -> Result<u64, DispatchError>;
    /// Buys `alpha` out of the pool with TAO from `from` and burns it. Returns the TAO cost.
    fn buy_and_burn(netuid: NetUid, from: &AccountId, alpha: u64) -> Result<u64, DispatchError>;
    /// Lifts `lift` TAO out of the pool's reserve, swaps it for alpha and credits that alpha to
    /// `to`'s custody. Returns the alpha bought (`A`).
    fn lift_and_buy(netuid: NetUid, lift: u64, to: &AccountId) -> Result<u64, DispatchError>;
    /// Sells `alpha` from `from`'s custody into the pool and pays the TAO out to `from`.
    /// Returns the TAO paid.
    fn sell_alpha(netuid: NetUid, from: &AccountId, alpha: u64) -> Result<u64, DispatchError>;
}

/// What the benchmarks need from the runtime to build the pools the calls run against. The
/// runtime implements it over the real subnet pools, so the benchmarks measure the adapter's
/// legs; `()` is for the mocks of pallets that only carry this pallet's `Config`.
#[cfg(feature = "runtime-benchmarks")]
pub trait BenchmarkHelper<AccountId> {
    /// Removes every live non-root subnet, so that a benchmark sets the number of them.
    fn clear_subnets();
    /// Makes `netuid` a live subnet whose pool holds `tao` and `alpha` in reserve, backed as
    /// the chain backs a pool, with the swap fee on and the slow price at the pool's spot.
    fn setup_pool(netuid: NetUid, tao: u64, alpha: u64);
    /// Sets the slow price of `netuid`.
    fn set_slow_price(netuid: NetUid, slow: Price);
    /// Makes `netuid` a subnet the dissolution pays by the legacy rule, with `alpha_out` alpha
    /// outside its pool, and one the coinbase emits to, so that a mint runs every gate and
    /// every read of the rate floor.
    fn set_legacy(netuid: NetUid, alpha_out: u64);
    /// Adds `tao` to the free balance of `who`.
    fn fund(who: &AccountId, tao: u64);
    /// Gives the current block a known author, so that a swap leg settles its fee to an
    /// account, the costlier of its two paths.
    fn set_block_author();
}

#[cfg(feature = "runtime-benchmarks")]
impl<AccountId> BenchmarkHelper<AccountId> for () {
    fn clear_subnets() {}
    fn setup_pool(_netuid: NetUid, _tao: u64, _alpha: u64) {}
    fn set_slow_price(_netuid: NetUid, _slow: Price) {}
    fn set_legacy(_netuid: NetUid, _alpha_out: u64) {}
    fn fund(_who: &AccountId, _tao: u64) {}
    fn set_block_author() {}
}
