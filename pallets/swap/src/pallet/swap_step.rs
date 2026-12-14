use core::marker::PhantomData;

use frame_support::ensure;
use safe_math::*;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token, TokenReserve};

use super::pallet::*;

pub(crate) const MAX_SWAP_INPUT_RESERVE_MULTIPLIER: u64 = 1_000;

/// A struct representing a single swap step with all its parameters and state
pub(crate) struct BasicSwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
{
    // Input parameters
    netuid: NetUid,
    drop_fees: bool,
    requested_delta_in: PaidIn,
    limit_price: U64F64,

    // Intermediate calculations
    target_price: U64F64,
    current_price: U64F64,

    // Result values
    delta_in: PaidIn,
    /// Output for swapping the full `requested_delta_in`, computed once at construction.
    /// `convert_deltas` runs a 256-bit bignum pow, by far the most expensive part of a
    /// swap, so the full-fill execution reuses this instead of recomputing it.
    requested_delta_out: PaidOut,
    fee: PaidIn,

    _phantom: PhantomData<(T, PaidIn, PaidOut)>,
}

impl<T, PaidIn, PaidOut> BasicSwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
    Self: SwapStep<T, PaidIn, PaidOut>,
{
    /// Creates and initializes a new swap step
    pub(crate) fn new(
        netuid: NetUid,
        amount_remaining: PaidIn,
        limit_price: U64F64,
        drop_fees: bool,
    ) -> Self {
        let fee = Pallet::<T>::calculate_fee_amount(netuid, amount_remaining, drop_fees);
        let requested_delta_in = amount_remaining.saturating_sub(fee);

        // Full-fill output amount (one bignum pow), shared by the target-price
        // computation here and the execution in `process_swap`.
        let requested_delta_out = Self::convert_deltas(netuid, requested_delta_in);

        // Target and current prices
        let target_price = Self::price_target(netuid, requested_delta_in, requested_delta_out);
        let current_price = Pallet::<T>::current_price(netuid);

        Self {
            netuid,
            drop_fees,
            requested_delta_in,
            limit_price,
            target_price,
            current_price,
            delta_in: PaidIn::ZERO,
            requested_delta_out,
            fee,
            _phantom: PhantomData,
        }
    }

    /// Execute the swap step and return the result
    pub(crate) fn execute(
        &mut self,
        reserve_out: PaidOut,
    ) -> Result<SwapStepResult<PaidIn, PaidOut>, Error<T>> {
        self.determine_action();
        self.process_swap(reserve_out)
    }

    /// Determine the appropriate action for this swap step
    fn determine_action(&mut self) {
        // Calculate the stopping price: the price at which we either reach the limit price,
        // or exchange the full amount.
        self.delta_in = if Self::price_is_closer(&self.target_price, &self.limit_price) {
            self.requested_delta_in
        } else {
            Self::delta_in(self.netuid, self.current_price, self.limit_price)
                .min(self.requested_delta_in)
        };

        log::trace!("\tCurrent Price    : {}", self.current_price);
        log::trace!("\tTarget Price     : {}", self.target_price);
        log::trace!("\tLimit Price      : {}", self.limit_price);
        log::trace!("\tDelta In         : {}", self.delta_in);

        // Because on step creation we calculate fee off the total amount, we might need to
        // recalculate it in case we hit the limit price.
        if self.delta_in < self.requested_delta_in {
            let u16_max = U64F64::saturating_from_num(u16::MAX);
            let fee_rate = if self.drop_fees {
                U64F64::saturating_from_num(0)
            } else {
                U64F64::saturating_from_num(FeeRate::<T>::get(self.netuid))
            };
            let delta_fixed = U64F64::saturating_from_num(self.delta_in);
            self.fee = delta_fixed
                .saturating_mul(fee_rate.safe_div(u16_max.saturating_sub(fee_rate)))
                .saturating_to_num::<u64>()
                .into();
        }
    }

    /// Process a single step of a swap
    fn process_swap(
        &self,
        reserve_out: PaidOut,
    ) -> Result<SwapStepResult<PaidIn, PaidOut>, Error<T>> {
        // Convert amounts, actual swap happens here. The full-fill case (limit price not
        // hit) reuses the output computed at construction; only a limit-clamped partial
        // fill pays for a second conversion.
        let (delta_out, fee_to_block_author) = if self.delta_in.is_zero() {
            (PaidOut::ZERO, PaidIn::ZERO)
        } else {
            let mut delta_out = if self.delta_in == self.requested_delta_in {
                self.requested_delta_out
            } else {
                Self::convert_deltas(self.netuid, self.delta_in)
            };
            // A finite Balancer swap mathematically leaves strictly positive output reserve;
            // when fixed-point power underflows to 0, round output down in the pool's favor.
            if delta_out >= reserve_out {
                delta_out = reserve_out.saturating_sub(PaidOut::from(1));
            }
            ensure!(!delta_out.is_zero(), Error::<T>::ReservesTooLow);
            (delta_out, self.fee)
        };
        log::trace!("\tDelta Out        : {delta_out}");

        Ok(SwapStepResult {
            fee_paid: self.fee,
            delta_in: self.delta_in,
            delta_out,
            fee_to_block_author,
        })
    }
}

impl<T: Config> SwapStep<T, TaoBalance, AlphaBalance>
    for BasicSwapStep<T, TaoBalance, AlphaBalance>
{
    fn delta_in(netuid: NetUid, price_curr: U64F64, price_target: U64F64) -> TaoBalance {
        let tao_reserve = T::TaoReserve::reserve(netuid.into());
        let balancer = SwapBalancer::<T>::get(netuid);
        TaoBalance::from(balancer.calculate_quote_delta_in(
            price_curr,
            price_target,
            tao_reserve.into(),
        ))
    }

    fn price_target(netuid: NetUid, delta_in: TaoBalance, delta_out: AlphaBalance) -> U64F64 {
        let tao_reserve = T::TaoReserve::reserve(netuid.into());
        let alpha_reserve = T::AlphaReserve::reserve(netuid.into());
        let balancer = SwapBalancer::<T>::get(netuid);
        let dy = delta_in;
        let dx = delta_out;
        balancer.calculate_price(
            u64::from(alpha_reserve.saturating_sub(dx)),
            u64::from(tao_reserve.saturating_add(dy)),
        )
    }

    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool {
        price1 <= price2
    }

    fn convert_deltas(netuid: NetUid, delta_in: TaoBalance) -> AlphaBalance {
        let alpha_reserve = T::AlphaReserve::reserve(netuid.into());
        let tao_reserve = T::TaoReserve::reserve(netuid.into());
        let balancer = SwapBalancer::<T>::get(netuid);
        let e = balancer.exp_quote_base(tao_reserve.into(), delta_in.into());
        let one = U64F64::from_num(1);
        let alpha_reserve_fixed = U64F64::from_num(alpha_reserve);
        AlphaBalance::from(
            alpha_reserve_fixed
                .saturating_mul(one.saturating_sub(e))
                .saturating_to_num::<u64>(),
        )
    }
}

impl<T: Config> SwapStep<T, AlphaBalance, TaoBalance>
    for BasicSwapStep<T, AlphaBalance, TaoBalance>
{
    fn delta_in(netuid: NetUid, price_curr: U64F64, price_target: U64F64) -> AlphaBalance {
        let alpha_reserve = T::AlphaReserve::reserve(netuid);
        let balancer = SwapBalancer::<T>::get(netuid);
        AlphaBalance::from(balancer.calculate_base_delta_in(
            price_curr,
            price_target,
            alpha_reserve.into(),
        ))
    }

    fn price_target(netuid: NetUid, delta_in: AlphaBalance, delta_out: TaoBalance) -> U64F64 {
        let tao_reserve = T::TaoReserve::reserve(netuid.into());
        let alpha_reserve = T::AlphaReserve::reserve(netuid.into());
        let balancer = SwapBalancer::<T>::get(netuid);
        let dx = delta_in;
        let dy = delta_out;
        balancer.calculate_price(
            u64::from(alpha_reserve.saturating_add(dx)),
            u64::from(tao_reserve.saturating_sub(dy)),
        )
    }

    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool {
        price1 >= price2
    }

    fn convert_deltas(netuid: NetUid, delta_in: AlphaBalance) -> TaoBalance {
        let alpha_reserve = T::AlphaReserve::reserve(netuid.into());
        let tao_reserve = T::TaoReserve::reserve(netuid.into());
        let balancer = SwapBalancer::<T>::get(netuid);
        let e = balancer.exp_base_quote(alpha_reserve.into(), delta_in.into());
        let one = U64F64::from_num(1);
        let tao_reserve_fixed = U64F64::from_num(u64::from(tao_reserve));
        TaoBalance::from(
            tao_reserve_fixed
                .saturating_mul(one.saturating_sub(e))
                .saturating_to_num::<u64>(),
        )
    }
}

pub(crate) trait SwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
{
    /// Get the input amount needed to reach the target price
    fn delta_in(netuid: NetUid, price_curr: U64F64, price_target: U64F64) -> PaidIn;

    /// Get the target price based on the input amount and its precomputed output
    /// (`delta_out` must be `Self::convert_deltas(netuid, delta_in)`; it is passed in so
    /// the expensive conversion is computed once and shared with swap execution)
    fn price_target(netuid: NetUid, delta_in: PaidIn, delta_out: PaidOut) -> U64F64;

    /// Returns True if price1 is closer to the current price than price2
    ///    For buying:  price1 <= price2
    ///    For selling: price1 >= price2
    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool;

    /// Convert input amount (delta_in) to output amount (delta_out)
    ///
    /// This is the core method of the swap that tells how much output token is given for an
    /// amount of input token within one price tick.
    fn convert_deltas(netuid: NetUid, delta_in: PaidIn) -> PaidOut;
}

#[derive(Debug, PartialEq)]
pub(crate) struct SwapStepResult<PaidIn, PaidOut>
where
    PaidIn: Token,
    PaidOut: Token,
{
    pub(crate) fee_paid: PaidIn,
    pub(crate) delta_in: PaidIn,
    pub(crate) delta_out: PaidOut,
    pub(crate) fee_to_block_author: PaidIn,
}
