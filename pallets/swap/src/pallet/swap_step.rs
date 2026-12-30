use core::marker::PhantomData;

use frame_support::ensure;
use safe_math::*;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, TaoBalance, Token};

use super::pallet::*;
use crate::pallet::Balancer;

pub(crate) const MAX_SWAP_INPUT_RESERVE_MULTIPLIER: u64 = 1_000;

/// A struct representing a single swap step with all its parameters and state
pub(crate) struct BasicSwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
{
    alpha_reserve: AlphaBalance,
    tao_reserve: TaoBalance,
    balancer: Balancer,
    fee_rate: u16,
    current_price: U64F64,
    _phantom: PhantomData<(T, PaidIn, PaidOut)>,
}

impl<T, PaidIn, PaidOut> BasicSwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
    Self: SwapStep<T, PaidIn, PaidOut>,
{
    /// Creates a swap step from already-loaded pool state (zero storage reads).
    pub(crate) fn new(
        alpha_reserve: AlphaBalance,
        tao_reserve: TaoBalance,
        balancer: Balancer,
        fee_rate: u16,
        current_price: U64F64,
    ) -> Self {
        Self {
            alpha_reserve,
            tao_reserve,
            balancer,
            fee_rate,
            current_price,
            _phantom: PhantomData,
        }
    }

    /// Execute the swap step against the loaded pool state.
    pub(crate) fn execute(
        &self,
        requested_delta_in: PaidIn,
        mut fee: PaidIn,
        limit_price: U64F64,
        reserve_out: PaidOut,
    ) -> Result<SwapStepResult<PaidIn, PaidOut>, Error<T>> {
        // Full-fill output amount (one pow), shared by target-price check and full-fill execution.
        let requested_delta_out = SwapStep::convert_deltas(self, requested_delta_in);
        // On unequal-weight pools, `swap_out` conservatively leaves >= 1 rao even when the
        // power underflows, so near-depletion (`remaining <= 1`) can understate `price_target`.
        let target_price = if !self.balancer.is_equal_weight()
            && requested_delta_out.saturating_add(PaidOut::from(1)) >= reserve_out
        {
            self.price_target(requested_delta_in, reserve_out)
        } else {
            self.price_target(requested_delta_in, requested_delta_out)
        };

        let full_fill_target_price =
            Self::price_is_closer(&target_price, &limit_price).then_some(target_price);
        let delta_in = if full_fill_target_price.is_some() {
            requested_delta_in
        } else {
            self.delta_in(self.current_price, limit_price)
                .min(requested_delta_in)
        };

        log::trace!("\tCurrent Price    : {}", self.current_price);
        log::trace!("\tTarget Price     : {}", target_price);
        log::trace!("\tLimit Price      : {}", limit_price);
        log::trace!("\tDelta In         : {}", delta_in);

        // Recalculate fee if the swap was clamped by the limit price.
        if delta_in < requested_delta_in {
            let u16_max = U64F64::saturating_from_num(u16::MAX);
            let fee_rate = U64F64::saturating_from_num(self.fee_rate);
            let delta_fixed = U64F64::saturating_from_num(delta_in);
            fee = delta_fixed
                .saturating_mul(fee_rate.safe_div(u16_max.saturating_sub(fee_rate)))
                .saturating_to_num::<u64>()
                .into();
        }

        let (delta_out, fee_to_block_author) = if delta_in.is_zero() {
            (PaidOut::ZERO, PaidIn::ZERO)
        } else {
            let mut delta_out = if delta_in == requested_delta_in {
                requested_delta_out
            } else {
                SwapStep::convert_deltas(self, delta_in)
            };
            // A finite Balancer swap mathematically leaves strictly positive output reserve;
            // when fixed-point power underflows to 0, round output down in the pool's favor.
            if delta_out >= reserve_out {
                delta_out = reserve_out.saturating_sub(PaidOut::from(1));
            }
            ensure!(!delta_out.is_zero(), Error::<T>::InsufficientInputAmount);
            (delta_out, fee)
        };
        log::trace!("\tDelta Out        : {delta_out}");

        Ok(SwapStepResult {
            fee_paid: fee,
            delta_in,
            delta_out,
            fee_to_block_author,
            full_fill_target_price,
        })
    }
}

impl<T: Config> SwapStep<T, TaoBalance, AlphaBalance>
    for BasicSwapStep<T, TaoBalance, AlphaBalance>
{
    fn reserves(&self) -> (TaoBalance, AlphaBalance) {
        (self.tao_reserve, self.alpha_reserve)
    }

    fn delta_in(&self, price_curr: U64F64, price_target: U64F64) -> TaoBalance {
        TaoBalance::from(self.balancer.calculate_quote_delta_in(
            price_curr,
            price_target,
            self.tao_reserve.into(),
        ))
    }

    fn price_target(&self, delta_in: TaoBalance, delta_out: AlphaBalance) -> U64F64 {
        self.balancer.calculate_price(
            u64::from(self.alpha_reserve.saturating_sub(delta_out)),
            u64::from(self.tao_reserve.saturating_add(delta_in)),
        )
    }

    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool {
        price1 <= price2
    }

    fn convert_deltas(&self, delta_in: TaoBalance) -> AlphaBalance {
        AlphaBalance::from(self.balancer.swap_out(
            self.tao_reserve.into(),
            self.alpha_reserve.into(),
            delta_in.into(),
            false,
        ))
    }
}

impl<T: Config> SwapStep<T, AlphaBalance, TaoBalance>
    for BasicSwapStep<T, AlphaBalance, TaoBalance>
{
    fn reserves(&self) -> (AlphaBalance, TaoBalance) {
        (self.alpha_reserve, self.tao_reserve)
    }

    fn delta_in(&self, price_curr: U64F64, price_target: U64F64) -> AlphaBalance {
        AlphaBalance::from(self.balancer.calculate_base_delta_in(
            price_curr,
            price_target,
            self.alpha_reserve.into(),
        ))
    }

    fn price_target(&self, delta_in: AlphaBalance, delta_out: TaoBalance) -> U64F64 {
        self.balancer.calculate_price(
            u64::from(self.alpha_reserve.saturating_add(delta_in)),
            u64::from(self.tao_reserve.saturating_sub(delta_out)),
        )
    }

    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool {
        price1 >= price2
    }

    fn convert_deltas(&self, delta_in: AlphaBalance) -> TaoBalance {
        TaoBalance::from(self.balancer.swap_out(
            self.alpha_reserve.into(),
            self.tao_reserve.into(),
            delta_in.into(),
            true,
        ))
    }
}

pub(crate) trait SwapStep<T, PaidIn, PaidOut>
where
    T: Config,
    PaidIn: Token,
    PaidOut: Token,
{
    /// Return `(reserve_in, reserve_out)` from the loaded step state.
    fn reserves(&self) -> (PaidIn, PaidOut);

    /// Get the input amount needed to reach the target price
    fn delta_in(&self, price_curr: U64F64, price_target: U64F64) -> PaidIn;

    /// Get the target price based on the input amount and its precomputed output
    fn price_target(&self, delta_in: PaidIn, delta_out: PaidOut) -> U64F64;

    /// Returns True if price1 is closer to the current price than price2
    ///    For buying:  price1 <= price2
    ///    For selling: price1 >= price2
    fn price_is_closer(price1: &U64F64, price2: &U64F64) -> bool;

    /// Convert input amount (delta_in) to output amount (delta_out)
    fn convert_deltas(&self, delta_in: PaidIn) -> PaidOut;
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
    pub(crate) full_fill_target_price: Option<U64F64>,
}
