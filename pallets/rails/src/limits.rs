//! The limits on what the bridges of a chain carry, and how the hub counts a message
//! against them.
//!
//! A chain has limits in dollars ([`ChainLimits`]): an escrow cap, a limit for one
//! message, an hourly rate for the chain, for each subnet and for each validator basket,
//! the least of one deposit, and the most of one basket that the chain may have
//! outstanding. The hub counts a message once, as [`Carried`]: its chain, its dollars,
//! and the subnets and the baskets that it names.
//!
//! ```text
//! a deposit     the least of one deposit and the escrow cap, and then as every order
//! an order      the limit of one message, the windows of the way in,
//!               and, if the hub pays on the spoke for it, the windows of the way out
//! an exit       the limit of one message, the windows of the way out
//! a refund      nothing: it returns what an order brought
//! ```
//!
//! A deposit is an order that pays with the stablecoin.
//!
//! What an order or an exit brings is valued before the hub sells it. If the pool then
//! pays more tUSD for it than that and the hub pays the stablecoin on the spoke, the way
//! out counts the tUSD that is burned for the payout: no more of the stablecoin leaves
//! than the limits of the way out admit.
//!
//! A round trip through tUSD nets: a deposit of the stablecoin for tUSD on Bittensor, and
//! an exit of tUSD to the stablecoin, first take back what legs of round trips in the
//! other direction counted in the chain's window of that direction, and count only the
//! rest in their own ([`Pallet::count_netted`], [`RoundTripWindows`]). So one payer who
//! deposits and exits the same dollars again and again shuts out nobody, and pays the fee
//! of each leg ([`crate::TusdFee`]). A leg nets only against the other leg: what sales of
//! tokens, payouts of tokens and every other route use of a window counts gross, and no
//! leg takes it back. Neither window ever holds less than nothing, and the tUSD that a
//! deposit mints is bounded on its own by the bridge's mint window.
//!
//! Every message also counts at its full amount in the chain's gross window of its
//! direction, which admits [`GROSS_HOURLY_FACTOR`] times the chain's hourly rate and which
//! netting never lowers ([`GrossWindows`]). So in one hour a chain pays out at most three
//! times its hourly rate of the stablecoin through exits, whatever comes in, also when
//! the orders that came in were forged.
//!
//! A window is a [`RateWindow`] over [`Config::LimitPeriod`] blocks. It is stored with the
//! rate that it last ran under, and brought up to date when a message uses it. When the
//! admin changes a rate, the window keeps what it has admitted, and gives it back at the
//! slower of the two rates until its next message ([`RateWindow::under_new_terms`]). So a
//! lower rate holds from the block that sets it, and no change needs a write for every
//! window.

use frame_support::{ensure, storage::with_storage_layer};
use pallet_liquidity_book::{PRICE_SCALE, TaoUsdOracle};
use sp_arithmetic::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use sp_core::Get;
use sp_runtime::{DispatchError, DispatchResult};
use subtensor_runtime_common::{
    NetUid, TaoBalance, Token, TusdBalance,
    rails::{BasketId, BridgeId, ChainLimits, Direction, OriginChain, RateWindow},
};

use crate::{
    BasketWindows, BridgeLimits, ChainPortals, ChainWindows, Config, Error, Event, GrossWindows,
    LimitsVersion, Message, NetuidLimits, NetuidWindows, Pallet, RoundTripWindows,
};

/// The basis points of a whole amount.
pub const BASIS_POINTS: u128 = 10_000;

/// How many times the chain's hourly rate its gross window of each direction admits in an
/// hour ([`GrossWindows`]): every message counts there in full, netted or not.
pub const GROSS_HOURLY_FACTOR: u64 = 3;

/// What the hub counts a message as against the limits of its chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    /// The chain of the message's bridge.
    pub chain: OriginChain,
    /// What the message carries, in dollars with 9 decimals.
    pub dollars: u64,
    /// The subnets that the message names: the one whose token it sells, and the one
    /// whose token or credits it buys.
    pub netuids: [Option<NetUid>; 2],
    /// The validator baskets that the message names: the one whose token it sells, and
    /// the one whose token it buys.
    pub baskets: [Option<BasketId>; 2],
}

impl<T: Config> Pallet<T> {
    /// The chain of `bridge`.
    pub fn chain_of(bridge: BridgeId) -> Result<OriginChain, DispatchError> {
        Ok(pallet_tusd::Bridges::<T>::get(bridge)
            .ok_or(Error::<T>::BridgeDisabled)?
            .route
            .origin)
    }

    /// The hourly rate of `netuid` on `chain`: its own, or the one that the chain's limits
    /// give every subnet.
    pub fn netuid_limit(chain: OriginChain, netuid: NetUid) -> TusdBalance {
        NetuidLimits::<T>::get(chain, netuid)
            .unwrap_or_else(|| BridgeLimits::<T>::get(chain).netuid_hourly)
    }

    /// What the hourly rate of `chain`, or with `netuid` that of the subnet on the chain,
    /// admits in `direction` now, in dollars. For the chain, the lesser of what its window
    /// and its gross window admit: what a message that does not net fits. A leg of a round
    /// trip through tUSD can fit more, by what it takes back.
    pub fn limit_available(
        chain: OriginChain,
        netuid: Option<NetUid>,
        direction: Direction,
    ) -> TusdBalance {
        let now = Self::now();
        let period = T::LimitPeriod::get();
        let available = |window: RateWindow, rate: TusdBalance| {
            window
                .under_new_terms(now, rate.to_u64(), period)
                .available_at(now)
        };
        match netuid {
            Some(netuid) => available(
                NetuidWindows::<T>::get((chain, netuid, direction)),
                Self::netuid_limit(chain, netuid),
            ),
            None => {
                let limits = BridgeLimits::<T>::get(chain);
                available(
                    ChainWindows::<T>::get(chain, direction),
                    limits.chain_hourly,
                )
                .min(available(
                    GrossWindows::<T>::get(chain, direction),
                    Self::gross_hourly(&limits),
                ))
            }
        }
        .into()
    }

    /// The hourly rate of the gross windows of a chain with `limits`.
    fn gross_hourly(limits: &ChainLimits) -> TusdBalance {
        limits
            .chain_hourly
            .to_u64()
            .saturating_mul(GROSS_HOURLY_FACTOR)
            .into()
    }

    /// The stablecoin that the portals of `chain` hold for the hub: what their bridges
    /// have outstanding in tUSD.
    pub fn chain_escrow(chain: OriginChain) -> TusdBalance {
        ChainPortals::<T>::get(chain)
            .into_iter()
            .fold(0u64, |escrow, bridge| {
                escrow.saturating_add(pallet_tusd::BridgeOutstanding::<T>::get(bridge).to_u64())
            })
            .into()
    }

    /// Passes only if the limits of the chain of `bridge` take a deposit of `deposit` of
    /// the stablecoin at its portal: the deposit is no less than the least of one deposit,
    /// and with it the chain's escrow stays within its cap.
    pub(crate) fn ensure_deposit_fits(bridge: BridgeId, deposit: u64) -> DispatchResult {
        let chain = Self::chain_of(bridge)?;
        let limits = BridgeLimits::<T>::get(chain);
        ensure!(
            deposit >= limits.min_deposit.to_u64(),
            Error::<T>::BelowMinimumDeposit
        );
        let escrow = Self::chain_escrow(chain).to_u64().checked_add(deposit);
        ensure!(
            escrow.is_some_and(|escrow| escrow <= limits.escrow_cap.to_u64()),
            Error::<T>::EscrowCapExceeded
        );
        Ok(())
    }

    /// The dollars of `tao`, at the higher of the pool's price over time and the oracle's
    /// price, rounded up. The higher price counts more against a limit. A price of one
    /// moment in the pool counts for nothing: a swap can move it.
    pub(crate) fn dollars_of_tao(tao: TaoBalance) -> Result<u64, DispatchError> {
        let price = pallet_liquidity_book::Pallet::<T>::twap_price()
            .into_iter()
            .chain(<T as pallet_liquidity_book::Config>::PriceOracle::tao_usd_price())
            .max()
            .ok_or(Error::<T>::PriceUnavailable)?;
        multiply_by_rational_with_rounding(
            u128::from(tao.to_u64()),
            u128::from(price),
            u128::from(PRICE_SCALE),
            Rounding::Up,
        )
        .and_then(|dollars| u64::try_from(dollars).ok())
        .ok_or(Error::<T>::Overflow.into())
    }

    /// Counts `carried` against the limit of one message and against the windows of
    /// `direction`: the chain's, its gross window, and that of each subnet and each basket
    /// that the message names. Fails, and so counts nothing, if the message does not fit
    /// one of them: the caller runs this in a storage layer and discards it on failure.
    pub(crate) fn count(carried: &Carried, direction: Direction) -> DispatchResult {
        Self::count_against(carried, direction, false)
    }

    /// Counts `carried`, a leg of a round trip through tUSD, as [`Pallet::count`] does,
    /// but nets it in the chain's window of `direction`: it first takes back what legs of
    /// round trips in the other direction counted in that direction's window
    /// ([`RoundTripWindows`]), at most its own dollars, and counts only the rest. What
    /// other routes used is never taken back. The limit of one message and the chain's
    /// gross window ([`GrossWindows`]) hold for the whole of it.
    pub(crate) fn count_netted(carried: &Carried, direction: Direction) -> DispatchResult {
        Self::count_against(carried, direction, true)
    }

    fn count_against(carried: &Carried, direction: Direction, netted: bool) -> DispatchResult {
        let limits = BridgeLimits::<T>::get(carried.chain);
        ensure!(
            carried.dollars <= limits.per_message.to_u64(),
            Error::<T>::AboveMessageLimit
        );
        // Every leg counts in full against the gross window, which netting never lowers.
        GrossWindows::<T>::try_mutate(carried.chain, direction, |window| {
            Self::admit(window, Self::gross_hourly(&limits), carried.dollars)
        })?;
        let now = Self::now();
        let rate = limits.chain_hourly.to_u64();
        let period = T::LimitPeriod::get();
        let mut counted = carried.dollars;
        if netted {
            let opposite = match direction {
                Direction::Inbound => Direction::Outbound,
                Direction::Outbound => Direction::Inbound,
            };
            let mut legs = RoundTripWindows::<T>::get(carried.chain, opposite)
                .under_new_terms(now, rate, period);
            let mut against =
                ChainWindows::<T>::get(carried.chain, opposite).under_new_terms(now, rate, period);
            // Only what legs of round trips counted there, and still there.
            let offset = legs.used.min(against.used).min(counted);
            if offset != 0 {
                legs.used = legs.used.saturating_sub(offset);
                against.used = against.used.saturating_sub(offset);
                RoundTripWindows::<T>::insert(carried.chain, opposite, legs);
                ChainWindows::<T>::insert(carried.chain, opposite, against);
                counted = counted.saturating_sub(offset);
            }
        }
        // A leg that the other direction took in full uses nothing of its own window.
        if counted != 0 {
            let used = ChainWindows::<T>::try_mutate(carried.chain, direction, |window| {
                Self::admit(window, limits.chain_hourly, counted).map(|()| window.used)
            })?;
            // What a leg of the other direction may take back: what legs of round trips
            // added, never more than the chain's window holds. It is brought up to date
            // whenever the chain's window is, at the same block and under the same rate,
            // so both give back alike, and what other routes used stays in the chain's
            // window out of its reach.
            RoundTripWindows::<T>::mutate(carried.chain, direction, |window| {
                let mut current = window.under_new_terms(now, rate, period);
                if netted {
                    current.used = current.used.saturating_add(counted);
                }
                current.used = current.used.min(used);
                *window = current;
            });
        }
        let [sold, bought] = carried.netuids;
        // A message that sells and buys on one subnet names it once.
        let bought = bought.filter(|netuid| Some(*netuid) != sold);
        for netuid in [sold, bought].into_iter().flatten() {
            let rate = Self::netuid_limit(carried.chain, netuid);
            NetuidWindows::<T>::try_mutate((carried.chain, netuid, direction), |window| {
                Self::admit(window, rate, carried.dollars)
            })?;
        }
        // An order that sells the token of a basket for the same basket is refused before
        // it is counted, so the two are different baskets.
        for basket in carried.baskets.into_iter().flatten() {
            BasketWindows::<T>::try_mutate((carried.chain, basket, direction), |window| {
                Self::admit(window, limits.basket_hourly, carried.dollars)
            })?;
        }
        Ok(())
    }

    /// What the hourly rate of the basket `basket` on `chain` admits in `direction` now,
    /// in dollars.
    pub fn basket_limit_available(
        chain: OriginChain,
        basket: BasketId,
        direction: Direction,
    ) -> TusdBalance {
        let now = Self::now();
        BasketWindows::<T>::get((chain, basket, direction))
            .under_new_terms(
                now,
                BridgeLimits::<T>::get(chain).basket_hourly.to_u64(),
                T::LimitPeriod::get(),
            )
            .available_at(now)
            .into()
    }

    /// Admits `dollars` to `window` under the hourly rate `rate`, or fails. The window
    /// keeps what it admitted under its last rate.
    fn admit(window: &mut RateWindow, rate: TusdBalance, dollars: u64) -> DispatchResult {
        let now = Self::now();
        let mut current = window.under_new_terms(now, rate.to_u64(), T::LimitPeriod::get());
        ensure!(current.try_consume(now, dollars), Error::<T>::RateLimited);
        *window = current;
        Ok(())
    }

    /// Counts a change of the limits of `chain` and returns its number.
    pub(crate) fn next_limits_version(chain: OriginChain) -> u64 {
        LimitsVersion::<T>::mutate(chain, |version| {
            *version = version.saturating_add(1);
            *version
        })
    }

    /// Queues `message` for every portal of `chain`. Where a portal's queue or account
    /// has no room, the hub reports the bridge and goes on: the limits hold on the hub
    /// all the same.
    pub(crate) fn tell_portals(chain: OriginChain, message: Message) {
        for bridge in ChainPortals::<T>::get(chain) {
            if let Err(error) = with_storage_layer(|| Self::enqueue(bridge, message.clone())) {
                Self::deposit_event(Event::BridgeLimitsNotSent { bridge, error });
            }
        }
    }

    /// The limits of `chain` and their version, as a portal should have them.
    pub fn bridge_limits(chain: OriginChain) -> (ChainLimits, u64) {
        (
            BridgeLimits::<T>::get(chain),
            LimitsVersion::<T>::get(chain),
        )
    }
}
