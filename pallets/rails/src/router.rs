//! The route an order takes through the hub, and the arithmetic of the vaults.
//!
//! Every order follows one line:
//!
//! ```text
//! stablecoin <-> tUSD <-> TAO <-> subnet alpha -> service credits
//!                          ^
//!                          +----> stake of a validator basket
//! ```
//!
//! [`Pallet::collect`] brings what the spoke took onto that line as tUSD or TAO in the hub
//! account, and [`Pallet::deliver`] walks it to what the order asked for. An order leaves
//! nothing in the hub account. Every step moves an amount that it was given, never a
//! balance that it read, so funds that someone sends to the hub account from outside
//! change no order: they rest there.
//!
//! Between the two, the hub counts what it collected against the limits of the order's
//! chain ([`crate::limits`]): once in dollars, on the way in, and again on the way out
//! where the hub pays on the spoke. An order that does not fit fails here, and is
//! refunded as every order that fails on this line.
//!
//! ## Alpha tokens
//!
//! The alpha token of a subnet is a share of that subnet's vault. The vault stakes at the
//! subnet's index hotkey, so its alpha grows with emissions while the number of shares
//! stands still: a share is worth more alpha over time, and the token never rebases.
//!
//! ```text
//! shares minted = alpha staked * (shares + V) / (alpha in vault + V)
//! alpha paid    = shares burned * (alpha in vault + V) / (shares + V)
//! ```
//!
//! `V` is a thousandth of a unit of each ([`VIRTUAL`]): shares and alpha that nobody holds.
//! It fixes the first share at one alpha. It also bounds what rounding can cost a buyer:
//! a share is never worth more than `(alpha in vault + V) / V` units, so to make the next
//! buyer lose one unit to rounding, an attacker must give the vault a million units, and
//! loses them to the virtual shares. The price is that the virtual shares earn as real
//! ones do: `V / (shares + V)` of a vault's earnings stay in it unowned, a millionth for a
//! vault of a thousand alpha. Both divisions round against the trader.

use frame_support::{
    ensure,
    traits::{UnixTime, fungible::Mutate, tokens::Preservation},
};
use sp_arithmetic::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use sp_core::{Get, H160};
use sp_runtime::{DispatchError, DispatchResult};
use subtensor_runtime_common::{
    GammaBalance, NetUid, TaoBalance, Token, TusdBalance,
    rails::{BasketId, BridgeId, BridgedPayment, Direction},
};

use crate::{
    AlphaSupply, BasketSupply, BetaAllowlist, BetaAllowlistEnabled, BridgeLimits, Config,
    CurrencyOf, Destination, DissolvedPot, Error, Event, Markets, Message, NativeAsset, Order,
    Pallet, Payer, RailsStaking, SpokeAsset, SubnetStatus, TaoSupply, Tokens, TusdFee,
    limits::{BASIS_POINTS, Carried},
};

/// The virtual alpha and the virtual shares of every vault: a thousandth of a unit of each.
pub const VIRTUAL: u128 = 1_000_000;

/// The scale of a rate: a rate of `RATE_SCALE` is one alpha per share.
pub const RATE_SCALE: u128 = 1_000_000_000_000_000_000;

/// The decimals of every amount on the hub.
pub const HUB_DECIMALS: u32 = 9;

/// What the hub account holds for an order while it settles.
#[derive(Clone, Copy)]
enum Funds {
    Tusd(TusdBalance),
    Tao(TaoBalance),
}

/// The shares that `alpha` newly staked buys from a vault of `staked` alpha and `shares`.
pub fn shares_for_alpha(alpha: u64, staked: u64, shares: u64) -> Option<u64> {
    multiply_by_rational_with_rounding(
        u128::from(alpha),
        u128::from(shares).checked_add(VIRTUAL)?,
        u128::from(staked).checked_add(VIRTUAL)?,
        Rounding::Down,
    )
    .and_then(|minted| u64::try_from(minted).ok())
}

/// The alpha that `burned` shares redeem from a vault of `staked` alpha and `shares`: never
/// more than the vault holds.
pub fn alpha_for_shares(burned: u64, staked: u64, shares: u64) -> Option<u64> {
    multiply_by_rational_with_rounding(
        u128::from(burned),
        u128::from(staked).checked_add(VIRTUAL)?,
        u128::from(shares).checked_add(VIRTUAL)?,
        Rounding::Down,
    )
    .and_then(|paid| u64::try_from(paid).ok())
    .map(|paid| paid.min(staked))
}

/// The alpha one share of a vault of `staked` alpha and `shares` is worth, times
/// [`RATE_SCALE`].
pub fn rate(staked: u64, shares: u64) -> u128 {
    u128::from(staked)
        .saturating_add(VIRTUAL)
        .saturating_mul(RATE_SCALE)
        .checked_div(u128::from(shares).saturating_add(VIRTUAL))
        .unwrap_or(RATE_SCALE)
}

impl<T: Config> Pallet<T> {
    /// The alpha one share of the market `netuid` is worth now, times [`RATE_SCALE`].
    /// `None` if there is no such market or it only winds down.
    pub fn alpha_rate(netuid: NetUid) -> Option<u128> {
        let market = Self::live_market(netuid).ok()?;
        let staked = T::Staking::staked(&Self::alpha_vault(), Self::market_subnet(netuid));
        Some(rate(staked.to_u64(), market.shares))
    }

    /// Whether the hub let the spoke of `bridge` mint the `amount` of `source` that the
    /// spoke says it burned. The stablecoin is not minted by the hub and always passes.
    pub(crate) fn ensure_backed(
        bridge: BridgeId,
        source: SpokeAsset,
        amount: u64,
    ) -> Result<(), DispatchError> {
        let supply = match source {
            SpokeAsset::Stable => return Ok(()),
            SpokeAsset::Tao => TaoSupply::<T>::get(bridge).to_u64(),
            SpokeAsset::Alpha(netuid) => AlphaSupply::<T>::get(netuid, bridge),
            SpokeAsset::Basket(basket) => BasketSupply::<T>::get(basket, bridge),
        };
        ensure!(amount <= supply, Error::<T>::Unbacked);
        Ok(())
    }

    /// Runs `order` from the spoke of `bridge` to its end. Returns what it delivered. The
    /// caller runs this in a storage layer and discards it on failure.
    pub(crate) fn route_order(
        bridge: BridgeId,
        order: &Order<T::AccountId>,
    ) -> Result<u64, DispatchError> {
        ensure!(
            T::Time::now().as_secs() <= order.deadline,
            Error::<T>::Expired
        );
        // The portal's interest is the protocol's, not a user's: the allowlist does not
        // apply to it.
        if order.destination == Destination::Interest {
            return Self::route_interest(bridge, order);
        }
        ensure!(
            !BetaAllowlistEnabled::<T>::get() || BetaAllowlist::<T>::contains_key(order.payer),
            Error::<T>::NotAllowlisted
        );
        let no_route = match (order.source, &order.destination) {
            // An order that asks for what it pays with.
            (SpokeAsset::Stable, Destination::Stable { .. }) => true,
            (SpokeAsset::Tao, Destination::Tao { .. }) => true,
            (SpokeAsset::Alpha(sold), Destination::Alpha { netuid, .. }) => sold == *netuid,
            // A basket is bought with the stablecoin or with TAO, and sold for the
            // stablecoin, TAO or tUSD. It is not traded for an alpha token, for credits
            // or for another basket: such a route would unstake at eight validators and
            // then stake or spend again, and no benchmark of the hub measures that.
            (SpokeAsset::Basket(_), destination) => matches!(
                destination,
                Destination::Alpha { .. }
                    | Destination::Credits { .. }
                    | Destination::Basket { .. }
            ),
            (SpokeAsset::Alpha(_), Destination::Basket { .. }) => true,
            _ => false,
        };
        ensure!(!no_route, Error::<T>::InvalidRoute);
        Self::ensure_payable(&order.destination)?;
        let funds = Self::collect(bridge, order.source, order.amount)?;
        let (sold, sold_basket) = match order.source {
            SpokeAsset::Alpha(netuid) => (Some(netuid), None),
            SpokeAsset::Basket(basket) => (None, Some(basket)),
            SpokeAsset::Stable | SpokeAsset::Tao => (None, None),
        };
        let carried = Self::carried(
            bridge,
            funds,
            [sold, Self::subnet_of(&order.destination)],
            [sold_basket, Self::basket_of(&order.destination)],
        )?;
        // A deposit for tUSD on Bittensor is the first leg of a round trip through tUSD:
        // it nets against what exits of tUSD paid out on the chain.
        if order.source == SpokeAsset::Stable
            && matches!(order.destination, Destination::NativeTusd { .. })
        {
            Self::count_netted(&carried, Direction::Inbound)?;
        } else {
            Self::count(&carried, Direction::Inbound)?;
        }
        Self::deliver(
            bridge,
            funds,
            &order.destination,
            order.min_out,
            Some(order.nonce),
            &carried,
        )
    }

    /// The interest that the vault of `bridge`'s spoke earned: its portal locked it as a
    /// deposit of its own. Minted as tUSD and put into the pool's bins below the price, for
    /// the protocol. Only the portal of the bridge sends it, from the stablecoin.
    fn route_interest(bridge: BridgeId, order: &Order<T::AccountId>) -> Result<u64, DispatchError> {
        let portal = pallet_tusd::Bridges::<T>::get(bridge)
            .map(|route| {
                H160::from_slice(route.route.portal.as_bytes().get(12..).unwrap_or_default())
            })
            .ok_or(Error::<T>::InvalidRoute)?;
        ensure!(
            order.source == SpokeAsset::Stable && order.payer == portal,
            Error::<T>::InvalidRoute
        );
        let Funds::Tusd(tusd) = Self::collect(bridge, order.source, order.amount)? else {
            return Err(Error::<T>::InvalidRoute.into());
        };
        pallet_liquidity_book::Pallet::<T>::add_protocol_tusd(&Self::hub_account(), tusd)?;
        Self::deposit_event(Event::InterestAdded { bridge, tusd });
        Ok(tusd.to_u64())
    }

    /// Runs a payment by `who`, an account on Bittensor, to a destination on the spoke of
    /// `bridge`. Returns what it delivered.
    pub(crate) fn route_native(
        who: &T::AccountId,
        bridge: BridgeId,
        source: NativeAsset,
        amount: u64,
        destination: &Destination<T::AccountId>,
        min_out: u64,
    ) -> Result<u64, DispatchError> {
        // An account on Bittensor swaps in the pool and mints gamma directly.
        ensure!(Self::pays_on_spoke(destination), Error::<T>::InvalidRoute);
        Self::ensure_payable(destination)?;
        let hub = Self::hub_account();
        let funds = match source {
            NativeAsset::Tusd => {
                pallet_tusd::Pallet::<T>::do_transfer(who, &hub, amount.into())?;
                Funds::Tusd(amount.into())
            }
            NativeAsset::Tao => {
                Self::transfer_tao(who, &hub, amount.into())?;
                Funds::Tao(amount.into())
            }
        };
        let carried = Self::carried(
            bridge,
            funds,
            [None, Self::subnet_of(destination)],
            [None, Self::basket_of(destination)],
        )?;
        // An exit carries at least the chain's least deposit: dust exits would fill the
        // bridge's queue for next to nothing.
        ensure!(
            carried.dollars >= BridgeLimits::<T>::get(carried.chain).min_deposit.to_u64(),
            Error::<T>::BelowMinimumDeposit
        );
        Self::deliver(bridge, funds, destination, min_out, None, &carried)
    }

    /// What `funds` of an order or an exit of `bridge` count as against the limits of the
    /// bridge's chain: their dollars, and the subnets and the baskets that the message
    /// names.
    fn carried(
        bridge: BridgeId,
        funds: Funds,
        netuids: [Option<NetUid>; 2],
        baskets: [Option<BasketId>; 2],
    ) -> Result<Carried, DispatchError> {
        Ok(Carried {
            chain: Self::chain_of(bridge)?,
            dollars: match funds {
                Funds::Tusd(tusd) => tusd.to_u64(),
                Funds::Tao(tao) => Self::dollars_of_tao(tao)?,
            },
            netuids,
            baskets,
        })
    }

    /// The validator basket whose token `destination` buys, if it buys one.
    fn basket_of(destination: &Destination<T::AccountId>) -> Option<BasketId> {
        match destination {
            Destination::Basket { basket, .. } => Some(*basket),
            _ => None,
        }
    }

    /// The subnet whose token or credits `destination` buys, if it buys either.
    fn subnet_of(destination: &Destination<T::AccountId>) -> Option<NetUid> {
        match destination {
            Destination::Alpha { netuid, .. } => Some(*netuid),
            // Credits name the subnet, a token its market: the limits are the market's.
            Destination::Credits { netuid, .. } => Some(Self::market_of(*netuid)),
            Destination::Stable { .. }
            | Destination::Tao { .. }
            | Destination::NativeTusd { .. }
            | Destination::NativeTao { .. }
            | Destination::Basket { .. }
            | Destination::Interest => None,
        }
    }

    /// Whether `destination` is paid out on the spoke, by a message of the hub.
    fn pays_on_spoke(destination: &Destination<T::AccountId>) -> bool {
        matches!(
            destination,
            Destination::Stable { .. }
                | Destination::Tao { .. }
                | Destination::Alpha { .. }
                | Destination::Basket { .. }
        )
    }

    /// Refuses a destination that the spoke could never pay: the zero address. A token
    /// cannot be minted to it, so the hub would settle the order and the payout would
    /// fail for ever. The portal refuses such an order too; an order refused here is
    /// refunded to its payer.
    fn ensure_payable(destination: &Destination<T::AccountId>) -> Result<(), DispatchError> {
        let recipient = match destination {
            Destination::Stable { to, .. }
            | Destination::Tao { to }
            | Destination::Alpha { to, .. }
            | Destination::Basket { to, .. } => to,
            Destination::Credits { beneficiary, .. } => beneficiary,
            Destination::NativeTusd { .. }
            | Destination::NativeTao { .. }
            | Destination::Interest => return Ok(()),
        };
        ensure!(!recipient.is_zero(), Error::<T>::InvalidRoute);
        Ok(())
    }

    /// Moves the fee of a leg of a round trip through tUSD ([`TusdFee`]) out of `tusd` in
    /// the hub account, to the treasury, and returns the rest. The fee is rounded up. An
    /// empty treasury could not hold a fee below the least balance of tUSD, so it takes
    /// none such: the first fees of a new treasury may be lost to it, never a leg.
    fn take_tusd_fee(
        bridge: BridgeId,
        carried: &Carried,
        tusd: TusdBalance,
    ) -> Result<TusdBalance, DispatchError> {
        let fee = multiply_by_rational_with_rounding(
            u128::from(tusd.to_u64()),
            u128::from(TusdFee::<T>::get(carried.chain)),
            BASIS_POINTS,
            Rounding::Up,
        )
        .and_then(|fee| u64::try_from(fee).ok())
        .ok_or(Error::<T>::Overflow)?
        .min(tusd.to_u64());
        let treasury = Self::treasury_account();
        let held = pallet_tusd::Pallet::<T>::balance(&treasury).to_u64();
        let least = <T as pallet_tusd::Config>::MinBalance::get().to_u64();
        if fee == 0 || held.saturating_add(fee) < least {
            return Ok(tusd);
        }
        // The hub account holds the rest of the leg until the next step moves it out.
        pallet_tusd::Pallet::<T>::do_transfer_from_reserve(
            &Self::hub_account(),
            &treasury,
            fee.into(),
        )?;
        Self::deposit_event(Event::TusdFeeTaken {
            bridge,
            tusd: fee.into(),
        });
        Ok(tusd.to_u64().saturating_sub(fee).into())
    }

    /// What the spoke of `bridge` can pay of `tusd`: the stablecoin has fewer decimals
    /// than the hub, and the spoke pays whole units of it.
    fn payable_stable(bridge: BridgeId, tusd: u64) -> Result<u64, DispatchError> {
        let decimals = pallet_tusd::Bridges::<T>::get(bridge)
            .ok_or(Error::<T>::BridgeDisabled)?
            .route
            .asset
            .decimals();
        let unit = 10u64
            .checked_pow(HUB_DECIMALS.saturating_sub(decimals))
            .ok_or(Error::<T>::Overflow)?;
        Ok(tusd.saturating_sub(tusd.checked_rem(unit).unwrap_or_default()))
    }

    /// Brings what the spoke took for an order into the hub account, as tUSD or TAO.
    fn collect(bridge: BridgeId, source: SpokeAsset, amount: u64) -> Result<Funds, DispatchError> {
        ensure!(amount != 0, Error::<T>::AmountTooLow);
        let hub = Self::hub_account();
        match source {
            // The portal locked the stablecoin: its bridge mints as much tUSD, if the
            // deposit is large enough to carry and the chain's portals may hold that much
            // more for the hub.
            SpokeAsset::Stable => {
                Self::ensure_deposit_fits(bridge, amount)?;
                pallet_tusd::Pallet::<T>::mint(bridge, &hub, amount.into())?;
                Ok(Funds::Tusd(amount.into()))
            }
            // The portal burned shares of the TAO vault: the vault pays what they are
            // worth, unstaking what is not idle.
            SpokeAsset::Tao => Self::redeem_tao(bridge, amount).map(Funds::Tao),
            // The portal burned shares of a vault: the vault unstakes their alpha.
            SpokeAsset::Alpha(netuid) => {
                Self::redeem_shares(bridge, netuid, amount).map(Funds::Tao)
            }
            // The portal burned shares of a basket: the basket unstakes their TAO.
            SpokeAsset::Basket(basket) => {
                Self::redeem_basket(bridge, basket, amount).map(Funds::Tao)
            }
        }
    }

    /// Walks `funds` in the hub account to `destination`, and queues what the spoke of
    /// `bridge` must pay out. Returns the amount delivered, at least `min_out`.
    ///
    /// A payment on the spoke is counted against the limits of the way out, as `carried`:
    /// what the order or the exit brought, in dollars. A payment of the stablecoin counts
    /// at no less than the tUSD that is burned for it. A destination on Bittensor, and
    /// credits, send the spoke nothing.
    fn deliver(
        bridge: BridgeId,
        funds: Funds,
        destination: &Destination<T::AccountId>,
        min_out: u64,
        order: Option<u64>,
        carried: &Carried,
    ) -> Result<u64, DispatchError> {
        let hub = Self::hub_account();
        let credit = |asset: SpokeAsset, to: H160, amount: u64, rate: u128| Message::Credit {
            asset,
            to,
            amount,
            order,
            refund: false,
            rate,
            order_limit: 0,
            coin: 0,
        };
        // tUSD that leaves as the stablecoin, or the stablecoin that arrives as tUSD on
        // Bittensor: a leg of a round trip through tUSD. It pays the fee of its chain and
        // nets in the chain's windows. Funds that arrive as tUSD came from the stablecoin
        // or from an account's tUSD on Bittensor.
        let round_trip = matches!(funds, Funds::Tusd(_));
        let amount_out = match destination {
            Destination::Stable { to, coin } => {
                let mut tusd = Self::as_tusd(funds)?;
                if round_trip {
                    tusd = Self::take_tusd_fee(bridge, carried, tusd)?;
                }
                // The minimum is for what the recipient gets: whole units of the
                // stablecoin. The part of the tUSD below one unit is burned with the
                // rest, and its stablecoin stays in the vault.
                let payout = Self::payable_stable(bridge, tusd.to_u64())?;
                ensure!(payout != 0, Error::<T>::AmountTooLow);
                ensure!(payout >= min_out, Error::<T>::SlippageExceeded);
                pallet_tusd::Pallet::<T>::burn(bridge, &hub, tusd)?;
                if round_trip {
                    Self::count_netted(carried, Direction::Outbound)?;
                } else {
                    // The pool sold the TAO at a price of its own, which can be above both
                    // prices that valued it: the way out counts what leaves, if it is more.
                    let paid_out = Carried {
                        dollars: carried.dollars.max(tusd.to_u64()),
                        ..*carried
                    };
                    Self::count(&paid_out, Direction::Outbound)?;
                }
                let mut paid = credit(SpokeAsset::Stable, *to, payout, 0);
                if let Message::Credit { coin: named, .. } = &mut paid {
                    *named = *coin;
                }
                Self::enqueue(bridge, paid)?;
                payout
            }
            Destination::NativeTusd { to } => {
                let mut tusd = Self::as_tusd(funds)?;
                if round_trip {
                    tusd = Self::take_tusd_fee(bridge, carried, tusd)?;
                }
                ensure!(tusd.to_u64() >= min_out, Error::<T>::SlippageExceeded);
                pallet_tusd::Pallet::<T>::do_transfer(&hub, to, tusd)?;
                tusd.to_u64()
            }
            // The TAO is staked on root in the TAO vault, and the spoke mints its shares.
            // The minimum is for the shares, as for an alpha token and a basket: the quote
            // of an order gives shares, and the clients take the minimum from it.
            Destination::Tao { to } => {
                let tao = Self::as_tao(funds)?;
                let (shares, rate) = Self::mint_tao(bridge, tao)?;
                ensure!(shares >= min_out, Error::<T>::SlippageExceeded);
                Self::count(carried, Direction::Outbound)?;
                Self::enqueue(bridge, credit(SpokeAsset::Tao, *to, shares, rate))?;
                shares
            }
            Destination::NativeTao { to } => {
                let tao = Self::as_tao(funds)?;
                ensure!(tao.to_u64() >= min_out, Error::<T>::SlippageExceeded);
                Self::transfer_tao(&hub, to, tao)?;
                tao.to_u64()
            }
            Destination::Alpha { netuid, to } => {
                let tao = Self::as_tao(funds)?;
                let (shares, rate) = Self::mint_shares(bridge, *netuid, tao)?;
                ensure!(shares >= min_out, Error::<T>::SlippageExceeded);
                Self::count(carried, Direction::Outbound)?;
                Self::enqueue(
                    bridge,
                    credit(SpokeAsset::Alpha(*netuid), *to, shares, rate),
                )?;
                shares
            }
            Destination::Basket { basket, to } => {
                let tao = Self::as_tao(funds)?;
                let (shares, rate) = Self::mint_basket(bridge, *basket, tao)?;
                ensure!(shares >= min_out, Error::<T>::SlippageExceeded);
                Self::count(carried, Direction::Outbound)?;
                Self::enqueue(
                    bridge,
                    credit(SpokeAsset::Basket(*basket), *to, shares, rate),
                )?;
                shares
            }
            Destination::Credits {
                netuid,
                service,
                beneficiary,
            } => {
                let tao = Self::as_tao(funds)?;
                // Dollars that bought the TAO in the pool: at what the hub paid a TAO.
                let paid = match funds {
                    Funds::Tusd(tusd) => multiply_by_rational_with_rounding(
                        u128::from(tusd.to_u64()),
                        u128::from(pallet_liquidity_book::PRICE_SCALE),
                        u128::from(tao.to_u64().max(1)),
                        Rounding::Down,
                    )
                    .and_then(|price| u64::try_from(price).ok()),
                    Funds::Tao(_) => None,
                };
                let gamma =
                    Self::buy_credits(bridge, tao, paid, *netuid, service, *beneficiary, order)?;
                ensure!(gamma.to_u64() >= min_out, Error::<T>::SlippageExceeded);
                gamma.to_u64()
            }
            // Only the portal's own order goes there, and it takes another way
            // (`route_interest`).
            Destination::Interest => return Err(Error::<T>::InvalidRoute.into()),
        };
        Ok(amount_out)
    }

    /// Buys service credits with `tao` in the hub account: gamma of `netuid`, burned at
    /// `service` for `beneficiary` at once. No deposit opens, and nothing is left to
    /// redeem. Returns the gamma.
    ///
    /// The payer is `beneficiary` on the chain of `bridge`: the chain's id and the address
    /// together, `evm:8453:0x…` for Base. The address alone names no payer: a contract
    /// wallet at it on another chain may be someone else's. The service credits the payer
    /// by the growth of the payer total in the subtensor pallet.
    ///
    /// `order` is the order of `bridge` that pays, or `None` if an account on Bittensor
    /// does. The caller runs this in a storage layer, and discards it if the gamma is
    /// less than the payer accepts.
    fn buy_credits(
        bridge: BridgeId,
        tao: TaoBalance,
        paid: Option<u64>,
        netuid: NetUid,
        service: &T::AccountId,
        beneficiary: H160,
        order: Option<u64>,
    ) -> Result<GammaBalance, DispatchError> {
        let origin_chain = Self::chain_of(bridge)?;
        // An address is a payer only on an EVM chain.
        let payer = Payer::Evm {
            chain_id: origin_chain
                .evm_chain_id()
                .ok_or(Error::<T>::InvalidRoute)?,
            address: beneficiary,
        };
        // The hub bought this TAO in the pool. It counts for no more dollars than the
        // pool's price over time, so that a pool pushed cheap for a moment cannot turn a
        // dollar into more than a dollar of credit. Nor for more than the hub paid a TAO,
        // `paid`, when dollars bought it: a pool cheap at the swap is cheap for it too.
        let twap =
            pallet_liquidity_book::Pallet::<T>::twap_price().ok_or(Error::<T>::TwapUnavailable)?;
        let price_cap = paid.map_or(twap, |paid| twap.min(paid));
        // The subnet's vault pays: staking keeps the existential deposit in the account
        // that pays, and the hub account must end empty.
        let vault = Self::alpha_vault();
        Self::transfer_tao(&Self::hub_account(), &vault, tao)?;
        let (alpha_burned, gamma) = T::Staking::spend_at_service(
            &vault,
            netuid,
            service,
            tao,
            price_cap,
            BridgedPayment {
                payer: payer.clone(),
                origin_chain,
                origin_nonce: order.unwrap_or_default(),
            },
        )?;
        Self::deposit_event(Event::CreditsPurchased {
            bridge,
            nonce: order,
            payer,
            netuid,
            service: service.clone(),
            tao,
            alpha_burned,
            gamma,
        });
        Ok(gamma)
    }

    /// `funds` as tUSD, selling TAO in the canonical pool if that is what they are.
    fn as_tusd(funds: Funds) -> Result<TusdBalance, DispatchError> {
        match funds {
            Funds::Tusd(tusd) => Ok(tusd),
            Funds::Tao(tao) => pallet_liquidity_book::Pallet::<T>::do_swap_tao_for_tusd(
                &Self::hub_account(),
                tao,
                TusdBalance::ZERO,
            ),
        }
    }

    /// `funds` as TAO, buying it in the canonical pool if they are tUSD.
    fn as_tao(funds: Funds) -> Result<TaoBalance, DispatchError> {
        match funds {
            Funds::Tao(tao) => Ok(tao),
            Funds::Tusd(tusd) => pallet_liquidity_book::Pallet::<T>::do_swap_tusd_for_tao(
                &Self::hub_account(),
                tusd,
                TaoBalance::ZERO,
            ),
        }
    }

    /// The market `netuid`, if the subnet at its netuid is the one it was opened for.
    pub(crate) fn live_market(netuid: NetUid) -> Result<crate::Market, DispatchError> {
        let market = Markets::<T>::get(netuid).ok_or(Error::<T>::MarketUnknown)?;
        match T::Staking::subnet_status(Self::market_subnet(netuid)) {
            SubnetStatus::Live { generation } if generation == market.generation => Ok(market),
            SubnetStatus::Dissolving => Err(Error::<T>::MarketSettling.into()),
            _ => Err(Error::<T>::MarketClosed.into()),
        }
    }

    /// Stakes `tao` from the hub account in the vault of `netuid` and counts the shares it
    /// buys to the spoke of `bridge`. Returns the shares and the rate after.
    fn mint_shares(
        bridge: BridgeId,
        netuid: NetUid,
        tao: TaoBalance,
    ) -> Result<(u64, u128), DispatchError> {
        let mut market = Self::live_market(netuid)?;
        ensure!(
            Tokens::<T>::contains_key(bridge, SpokeAsset::Alpha(netuid)),
            Error::<T>::TokenNotRegistered
        );
        ensure!(Self::takes_purchases(netuid), Error::<T>::MarketSalesOnly);
        let vault = Self::alpha_vault();
        let subnet = Self::market_subnet(netuid);
        let staked = T::Staking::staked(&vault, subnet).to_u64();
        Self::transfer_tao(&Self::hub_account(), &vault, tao)?;
        let alpha = T::Staking::stake(&vault, subnet, tao)?.to_u64();
        let shares = shares_for_alpha(alpha, staked, market.shares).ok_or(Error::<T>::Overflow)?;
        ensure!(shares != 0, Error::<T>::AmountTooLow);
        let staked = staked.checked_add(alpha).ok_or(Error::<T>::Overflow)?;
        ensure!(staked <= market.cap.to_u64(), Error::<T>::MarketCapExceeded);
        market.shares = market
            .shares
            .checked_add(shares)
            .ok_or(Error::<T>::Overflow)?;
        Markets::<T>::insert(netuid, market);
        AlphaSupply::<T>::mutate(netuid, bridge, |supply| {
            *supply = supply.saturating_add(shares)
        });
        Ok((shares, rate(staked, market.shares)))
    }

    /// Takes `shares` that the spoke of `bridge` burned out of the vault of `netuid` and
    /// brings what they are worth into the hub account as TAO.
    ///
    /// While the market's subnet lives, the vault unstakes the shares' alpha. Once the
    /// subnet is gone, its stake has been paid out to the vault account in TAO, and the
    /// shares divide that TAO among them.
    fn redeem_shares(
        bridge: BridgeId,
        netuid: NetUid,
        shares: u64,
    ) -> Result<TaoBalance, DispatchError> {
        let mut market = Markets::<T>::get(netuid).ok_or(Error::<T>::MarketUnknown)?;
        let supply = AlphaSupply::<T>::get(netuid, bridge)
            .checked_sub(shares)
            .ok_or(Error::<T>::Unbacked)?;
        let vault = Self::alpha_vault();
        let subnet = Self::market_subnet(netuid);
        let tao = match Self::live_market(netuid) {
            Ok(_) => {
                let staked = T::Staking::staked(&vault, subnet).to_u64();
                let alpha =
                    alpha_for_shares(shares, staked, market.shares).ok_or(Error::<T>::Overflow)?;
                ensure!(alpha != 0, Error::<T>::AmountTooLow);
                T::Staking::unstake(&vault, subnet, alpha.into())?
            }
            Err(error) if error == Error::<T>::MarketClosed.into() => {
                // What the staking pallet paid the vault for this subnet joins the pot. A
                // market of a later registration of the netuid took it already, and what
                // the staking pallet holds now is for that one.
                let paid = if Self::market_of(subnet) == netuid {
                    T::Staking::take_dissolved_tao(subnet)
                } else {
                    TaoBalance::ZERO
                };
                let pot = DissolvedPot::<T>::get(netuid).saturating_add(paid);
                let tao: TaoBalance = multiply_by_rational_with_rounding(
                    u128::from(shares),
                    u128::from(pot.to_u64()),
                    u128::from(market.shares),
                    Rounding::Down,
                )
                .and_then(|tao| u64::try_from(tao).ok())
                .ok_or(Error::<T>::Overflow)?
                .into();
                DissolvedPot::<T>::insert(netuid, pot.saturating_sub(tao));
                tao
            }
            Err(error) => return Err(error),
        };
        market.shares = market.shares.saturating_sub(shares);
        Markets::<T>::insert(netuid, market);
        AlphaSupply::<T>::insert(netuid, bridge, supply);
        Self::transfer_tao(&vault, &Self::hub_account(), tao)?;
        Ok(tao)
    }

    pub(crate) fn transfer_tao(
        from: &T::AccountId,
        to: &T::AccountId,
        amount: TaoBalance,
    ) -> DispatchResult {
        CurrencyOf::<T>::transfer(from, to, amount, Preservation::Expendable).map(|_| ())
    }
}
