//! Validator baskets: TAO staked on root at a weighted set of validators, and the shares
//! that divide it.
//!
//! Root is the network of the validators that are paid a part of every subnet's emission.
//! An account that stakes TAO at a root validator keeps its TAO one for one: root has no
//! pool, so a stake and an unstake there have no price. What the stake earns is a part of
//! the validator's basket, the fund of subnet alpha that the validator's root dividends
//! build ("beta"). A claim sells that part for TAO and stakes it.
//!
//! A basket of the rails holds such stake at up to [`MAX_BASKET_VALIDATORS`] validators
//! for the holders of its token. Its account has no key, like an index hotkey, and takes
//! nothing. Child keys do not exist on root, so the basket cannot lend its stake through
//! an index hotkey as the vault of a subnet does: it stakes at each validator directly.
//!
//! ```text
//! a purchase   TAO is staked so that each validator comes to its weight, the one that
//!              is furthest below first, within each validator's caps
//! a sale       what is idle pays first; the rest is unstaked from every validator in
//!              proportion to the stake there
//! a harvest    what the stake earned at one validator is claimed and staked there
//! a rebalance  stake moves from validators above their weight to those below, and what
//!              is idle is staked
//! ```
//!
//! ## The index
//!
//! A share is worth what the basket holds divided by its shares, with the virtual shares
//! of every vault of the rails ([`crate::router::VIRTUAL`]). The number of shares stands
//! still while the stake earns, so a share is worth more TAO over time: the token never
//! rebases.
//!
//! Yield reaches the stake only when someone harvests it. If the index rose by a harvest
//! at once, a buyer could come just before a harvest and leave just after with a part of
//! what the earlier holders earned. So the stake of a harvest enters the index evenly
//! over one basket period ([`Config::BasketPeriod`]): `locked` in [`Basket`] is the part
//! that the shares do not divide yet. A harvest locks all that the basket holds more
//! after the claim than before it.
//!
//! A claim of the staking pallet uses up all that the claimant earned at the validator.
//! It sells the claimant's part of each subnet position of the validator's fund, but not
//! a part that is too small to sell: that part stays in the fund, for the validator's
//! other stakers. A small claim is mostly such parts. A staker chooses when to claim.
//! The holders of a basket cannot, because anyone can send a harvest. So a harvest at a
//! validator of the list fails, and changes nothing, if its claim would use up what the
//! basket earned there and bring less than [`Config::MinHarvest`].
//!
//! ## What a basket holds
//!
//! The hub does not trust a stake or an unstake to be exact. Staking keeps the
//! existential deposit in the basket's account, once. An unstake that leaves less than
//! the smallest nomination at a validator pays that rest out too. So the hub measures
//! what the basket holds before and after each step, and counts what it finds:
//!
//! - the stake at the basket's validators, and
//! - the TAO in the basket's account above the existential deposit ("idle").
//!
//! A sale pays from what is idle first. A rebalance stakes what is idle. A gift of stake
//! or of TAO to the basket's account raises the index: it is a gift to the holders.
//!
//! Stake on root does not move by itself. So the stake at the validators is what the hub
//! left there ([`Basket::booked`]), less what the staking pallet's rounding took: that
//! pallet keeps the stake at a validator in shares, and a position can read a few rao
//! lower after other accounts staked or unstaked there. If the validators hold less
//! than that, by more than [`BASKET_STAKE_TOLERANCE`], something outside moved the
//! stake: a validator that swaps its hotkey takes it to the new hotkey. The shares would
//! then be priced without that stake, so the basket takes no order, harvest or rebalance
//! ([`Error::BasketImpaired`]) until the admin's weights list the hotkey that holds the
//! stake and a rebalance puts them in force.
//!
//! ## Weights, caps and the rebalance
//!
//! Each validator has a weight, and two caps: the largest part of the basket's stake
//! that may be there, and the most TAO. The caps bound what a purchase or a rebalance
//! puts at a validator. They never force stake out.
//!
//! The admin sets weights ([`Pallet::set_basket_weights`]). They come into force no
//! sooner than [`Config::BasketWeightDelay`] blocks later, at a rebalance. Anyone can
//! rebalance a basket, once in a basket period. A rebalance that loses more than
//! [`BASKET_MAX_SLIPPAGE`] of what it moves fails as a whole. On root a move loses
//! nothing; the limit holds if that ever changes.
//!
//! A validator of weight zero is on its way out: a rebalance moves its stake to the
//! others as far as their caps have room, and it leaves the list when it holds nothing.
//! What the basket earned there and did not claim is still the basket's. A harvest takes
//! any validator: at one that is not in the list, the claim's stake would not count, so
//! the hub unstakes it to the basket's account in the same step.

use alloc::{vec, vec::Vec};
use codec::Encode;
use core::cmp::Reverse;
use frame_support::{
    BoundedVec, ensure, storage::with_storage_layer, traits::fungible::Inspect, weights::Weight,
};
use sp_arithmetic::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use sp_core::{Get, H256};
use sp_runtime::{DispatchError, DispatchResult, Permill, traits::AccountIdConversion};
use subtensor_runtime_common::{
    TaoBalance, Token,
    rails::{BASKET_ACCOUNT_TAG, BasketId, BridgeId},
};

use crate::{
    Basket, BasketStatus, BasketSupply, BasketValidatorView, BasketView, Baskets, BridgeLimits,
    ChainPortals, Config, Constituent, CurrencyOf, Error, Event, MAX_BASKET_VALIDATORS, Message,
    Pallet, PendingBasketWeights, RailsStaking, SpokeAsset, Tokens, WeightInfo,
    router::{alpha_for_shares, rate, shares_for_alpha},
};

/// The most that a rebalance may lose of what it moves.
pub const BASKET_MAX_SLIPPAGE: Permill = Permill::from_parts(5_000);

/// How far the staking pallet's rounding may take a basket below what the hub counted,
/// as a part of that count, before the basket stops: one part in 10,000. Rounding moves
/// single rao. A validator that takes the stake away takes all that the basket has
/// there, which is more unless the basket has almost nothing there.
pub const BASKET_STAKE_TOLERANCE: Permill = Permill::from_parts(100);

/// The most moves of one rebalance: each move brings one validator to its target, so with
/// eight validators the eighth is at its target after seven.
pub const MAX_REBALANCE_MOVES: u32 = MAX_BASKET_VALIDATORS.saturating_sub(1);

/// The most unstakes of one rebalance: what is at each validator that a new list leaves
/// out, one for each move, and what is left at each validator of weight zero. At least
/// one validator of a list has a weight.
pub const MAX_REBALANCE_UNSTAKES: u32 = MAX_BASKET_VALIDATORS
    .saturating_add(MAX_REBALANCE_MOVES)
    .saturating_add(MAX_REBALANCE_MOVES);

/// The most stakes and unstakes of one rebalance beyond the moves that its benchmark
/// measures: what is at each validator that a new list leaves out, and then for each
/// validator of the list either the rest at a validator of weight zero or a part of what
/// is idle.
pub const MAX_REBALANCE_LEGS: u32 = MAX_BASKET_VALIDATORS.saturating_mul(2);

/// How often an unstake at a validator of a basket can read the list of the hotkeys that
/// the basket's account stakes at. The account is a nominator there. If an unstake leaves
/// less than the smallest nomination, the staking pallet unstakes that rest too, and
/// reads the list again.
pub const WALKS_PER_ROOT_UNSTAKE: u64 = 2;

/// The most hotkeys that the hub can add to the list of a basket's account between the
/// moment a rebalance is weighed and its last unstake. A batch is weighed before its
/// first call runs: a purchase in the same batch can stake at each validator of the list
/// in force, and the rebalance at each validator of a new list.
pub const REBALANCE_LIST_GROWTH: u32 = MAX_BASKET_VALIDATORS.saturating_mul(2);

/// One validator of a basket as a plan sees it: what is staked there, and its terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub stake: u64,
    pub weight: Permill,
    pub max_share: Permill,
    pub max_stake: u64,
}

impl Slot {
    /// The most that may be staked here when the basket holds `total`.
    pub fn ceiling(&self, total: u64) -> u64 {
        self.max_stake.min(self.max_share.mul_floor(total))
    }

    /// What should be staked here when the basket holds `total`: its weight of the
    /// whole, within its caps.
    pub fn target(&self, total: u64) -> u64 {
        self.weight.mul_floor(total).min(self.ceiling(total))
    }
}

/// What a basket holds.
struct Holdings {
    /// The basket's validators in the order of its list, with what is staked at each.
    slots: Vec<Slot>,
    /// All that is staked at them.
    staked: u64,
    /// The TAO in the basket's account above the existential deposit.
    idle: u64,
}

impl Holdings {
    /// All that the basket holds for its shares.
    fn assets(&self) -> u64 {
        self.staked.saturating_add(self.idle)
    }
}

/// `amount * numerator / denominator`, rounded down.
fn part(amount: u64, numerator: u64, denominator: u64) -> Option<u64> {
    multiply_by_rational_with_rounding(
        amount.into(),
        numerator.into(),
        denominator.into(),
        Rounding::Down,
    )
    .and_then(|part| u64::try_from(part).ok())
}

/// Where a purchase of `tao` is staked. First each validator is brought to its target,
/// the one that is furthest below its weight first: a purchase of a basket that is at
/// its weights is divided by the weights. Then, if the caps of some left a rest, the
/// rest goes where the caps of the others have room.
///
/// A part of less than `min_leg` cannot be staked on its own: a rest that small goes
/// with the part before it. `None` if the caps leave no room for all of it.
pub fn plan_purchase(slots: &[Slot], tao: u64, min_leg: u64) -> Option<Vec<u64>> {
    let total = slots
        .iter()
        .try_fold(tao, |sum, slot| sum.checked_add(slot.stake))?;
    let mut order: Vec<(usize, &Slot)> = slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| !slot.weight.is_zero())
        .collect();
    // Furthest below its weight first. The sort keeps the order of the list among equals.
    order.sort_by_key(|(_, slot)| {
        Reverse(i128::from(slot.weight.mul_floor(total)).saturating_sub(i128::from(slot.stake)))
    });
    let room = |slot: &Slot, leg: u64| {
        slot.ceiling(total)
            .saturating_sub(slot.stake)
            .saturating_sub(leg)
    };
    let mut legs = vec![0u64; slots.len()];
    let mut left = tao;
    for (index, slot) in &order {
        let mut leg = left.min(slot.target(total).saturating_sub(slot.stake));
        if left.saturating_sub(leg) < min_leg {
            leg = left.min(room(slot, 0));
        }
        if leg < min_leg {
            continue;
        }
        if let Some(entry) = legs.get_mut(*index) {
            *entry = leg;
        }
        left = left.saturating_sub(leg);
    }
    for (index, slot) in &order {
        if let Some(entry) = legs.get_mut(*index) {
            let more = left.min(room(slot, *entry));
            *entry = entry.saturating_add(more);
            left = left.saturating_sub(more);
        }
    }
    (left == 0).then_some(legs)
}

/// What a sale that needs `tao` unstakes at each validator: a part in proportion to the
/// stake there. A part of less than `min_leg` cannot be unstaked on its own, unless it is
/// all that is staked there: the validator with the most stake gives it, and what
/// rounding left. If the part of that validator is then less than `min_leg` too, it gives
/// `min_leg`, or all that it has.
///
/// So the parts add up to `tao`, or to less than `min_leg` more. What a sale unstakes
/// beyond its need stays in the basket's account, where it counts for the basket. `None`
/// if the validators do not have `tao`.
pub fn plan_redemption(stakes: &[u64], tao: u64, min_leg: u64) -> Option<Vec<u64>> {
    let total = stakes
        .iter()
        .try_fold(0u64, |sum, stake| sum.checked_add(*stake))?;
    if tao > total {
        return None;
    }
    // The first of the validators with the most stake.
    let largest = stakes
        .iter()
        .enumerate()
        .max_by_key(|(index, stake)| (**stake, Reverse(*index)))?
        .0;
    let mut legs = Vec::with_capacity(stakes.len());
    let mut planned = 0u64;
    for (index, stake) in stakes.iter().enumerate() {
        let share = part(tao, *stake, total.max(1))?;
        let leg = if index != largest && share < min_leg && share != *stake {
            0
        } else {
            share
        };
        planned = planned.checked_add(leg)?;
        legs.push(leg);
    }
    let rest = tao.checked_sub(planned)?;
    let most = *stakes.get(largest)?;
    let entry = legs.get_mut(largest)?;
    *entry = entry.checked_add(rest)?;
    if *entry != 0 && *entry < min_leg {
        *entry = min_leg.min(most);
    }
    (*entry <= most).then_some(legs)
}

/// The moves of a rebalance, each `(from, to, tao)`: stake goes from the validator that
/// is furthest above its target to the one that is furthest below, until what is left to
/// move is less than `min_leg`. Each move brings one of the two to its target. A move
/// needs one validator above its target and one below, so there are fewer moves than
/// validators.
pub fn plan_rebalance(slots: &[Slot], min_leg: u64) -> Vec<(usize, usize, u64)> {
    let mut moves = Vec::new();
    let Some(total) = slots
        .iter()
        .try_fold(0u64, |sum, slot| sum.checked_add(slot.stake))
    else {
        return moves;
    };
    let mut stakes: Vec<u64> = slots.iter().map(|slot| slot.stake).collect();
    for _ in 1..slots.len() {
        let furthest = |above: bool| {
            slots
                .iter()
                .zip(&stakes)
                .enumerate()
                .map(|(index, (slot, stake))| {
                    let target = slot.target(total);
                    let gap = if above {
                        stake.saturating_sub(target)
                    } else {
                        target.saturating_sub(*stake)
                    };
                    (index, gap)
                })
                .max_by_key(|(index, gap)| (*gap, Reverse(*index)))
        };
        let (Some((from, excess)), Some((to, deficit))) = (furthest(true), furthest(false)) else {
            break;
        };
        let amount = excess.min(deficit);
        if amount == 0 || amount < min_leg {
            break;
        }
        if let Some(stake) = stakes.get_mut(from) {
            *stake = stake.saturating_sub(amount);
        }
        if let Some(stake) = stakes.get_mut(to) {
            *stake = stake.saturating_add(amount);
        }
        moves.push((from, to, amount));
    }
    moves
}

impl<T: Config> Pallet<T> {
    /// The account that stakes for the basket `basket`. It has no key. Staking keeps the
    /// existential deposit in it: its first stake uses that much less than it was given.
    pub fn basket_account(basket: BasketId) -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating((BASKET_ACCOUNT_TAG, basket))
    }

    /// What `basket` holds now: the stake at the validators of its list, and what is
    /// idle in its account `vault`.
    fn basket_holdings(vault: &T::AccountId, basket: &Basket<T::AccountId>) -> Holdings {
        let slots: Vec<Slot> = basket
            .validators
            .iter()
            .map(|constituent| Slot {
                stake: T::Staking::root_staked(vault, &constituent.validator).to_u64(),
                weight: constituent.weight,
                max_share: constituent.max_share,
                max_stake: constituent.max_stake.to_u64(),
            })
            .collect();
        let staked = slots
            .iter()
            .fold(0u64, |sum, slot| sum.saturating_add(slot.stake));
        let idle = CurrencyOf::<T>::balance(vault)
            .to_u64()
            .saturating_sub(CurrencyOf::<T>::minimum_balance().to_u64());
        Holdings {
            slots,
            staked,
            idle,
        }
    }

    /// What `basket` holds now, if its validators have the stake that the hub left at
    /// them, to within what rounding takes. If they have less, something outside moved
    /// it, and the shares must not be priced without it.
    fn sound_holdings(
        vault: &T::AccountId,
        basket: &Basket<T::AccountId>,
    ) -> Result<Holdings, DispatchError> {
        let holdings = Self::basket_holdings(vault, basket);
        Self::ensure_stake_holds(holdings.staked, basket.booked.to_u64())?;
        Ok(holdings)
    }

    /// Passes only if `staked` is what the hub left staked (`booked`), to within what the
    /// staking pallet's rounding takes.
    fn ensure_stake_holds(staked: u64, booked: u64) -> DispatchResult {
        ensure!(
            staked.saturating_add(BASKET_STAKE_TOLERANCE.mul_ceil(booked)) >= booked,
            Error::<T>::BasketImpaired
        );
        Ok(())
    }

    /// The part of the basket's harvests that the shares do not divide yet: what was
    /// locked at the last harvest, less what one basket period has let in since. Rounded
    /// up, so that the index never counts yield early.
    pub fn basket_locked(basket: &Basket<T::AccountId>) -> u64 {
        let period = T::BasketPeriod::get().max(1);
        let left = period.saturating_sub(Self::now().saturating_sub(basket.locked_at));
        multiply_by_rational_with_rounding(
            basket.locked.to_u64().into(),
            left.into(),
            period.into(),
            Rounding::Up,
        )
        .and_then(|locked| u64::try_from(locked).ok())
        .unwrap_or(u64::MAX)
    }

    /// What the validators of `basket` hold for it, in the order of its list.
    pub fn basket_stakes(basket: BasketId) -> Vec<(T::AccountId, TaoBalance)> {
        let vault = Self::basket_account(basket);
        Baskets::<T>::get(basket)
            .map(|basket| {
                basket
                    .validators
                    .iter()
                    .map(|constituent| {
                        let validator = constituent.validator.clone();
                        let staked = T::Staking::root_staked(&vault, &validator);
                        (validator, staked)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The baskets, as a client of `bridge` shows them: with their validators' names.
    pub fn baskets_of(bridge: BridgeId) -> Vec<BasketView<T::AccountId>> {
        Baskets::<T>::iter()
            .map(|(basket, record)| {
                let vault = Self::basket_account(basket);
                let holdings = Self::basket_holdings(&vault, &record);
                let held = holdings.assets();
                let token =
                    Tokens::<T>::get(bridge, SpokeAsset::Basket(basket)).map(|token| token.address);
                let status = if token.is_none() {
                    BasketStatus::NotListed
                } else if Self::sound_holdings(&vault, &record).is_err() {
                    BasketStatus::Impaired
                } else if held >= record.cap.to_u64() {
                    BasketStatus::Full
                } else {
                    BasketStatus::Open
                };
                let index = held.saturating_sub(Self::basket_locked(&record));
                let validators = record
                    .validators
                    .iter()
                    .zip(holdings.slots.iter())
                    .map(|(constituent, slot)| BasketValidatorView {
                        validator: constituent.validator.clone(),
                        name: T::Staking::identity_name(&constituent.validator).unwrap_or_default(),
                        weight: constituent.weight,
                        staked: slot.stake.into(),
                    })
                    .collect();
                BasketView {
                    basket,
                    name: record.name.clone(),
                    symbol: record.symbol.clone(),
                    token,
                    cap: record.cap,
                    held: held.into(),
                    rate: rate(index, record.shares),
                    status,
                    validators,
                }
            })
            .collect()
    }

    /// The TAO in the account of `basket` that is not staked and counts for the basket.
    pub fn basket_idle(basket: BasketId) -> TaoBalance {
        Baskets::<T>::get(basket)
            .map(|record| Self::basket_holdings(&Self::basket_account(basket), &record).idle)
            .unwrap_or_default()
            .into()
    }

    /// Tells the spokes of `bridges` that have the token of `basket` its validators and
    /// their weights in force, for explorers. A queue that is full misses it.
    pub(crate) fn send_basket_composition(basket: BasketId, bridges: &[BridgeId]) {
        let Some(record) = Baskets::<T>::get(basket) else {
            return;
        };
        let validators = BoundedVec::truncate_from(
            record
                .validators
                .iter()
                .map(|constituent| {
                    let mut bytes = [0u8; 32];
                    constituent.validator.using_encoded(|encoded| {
                        let length = encoded.len().min(32);
                        if let (Some(to), Some(from)) =
                            (bytes.get_mut(..length), encoded.get(..length))
                        {
                            to.copy_from_slice(from);
                        }
                    });
                    (H256(bytes), constituent.weight)
                })
                .collect::<Vec<_>>(),
        );
        for bridge in bridges.iter().copied() {
            if !Tokens::<T>::contains_key(bridge, SpokeAsset::Basket(basket)) {
                continue;
            }
            let message = Message::BasketComposition {
                basket,
                validators: validators.clone(),
            };
            let _ = with_storage_layer(|| Self::enqueue(bridge, message));
        }
    }

    /// What stands behind the shares of `basket` now, and the shares: its totals. `None`
    /// if there is no such basket.
    pub fn basket_totals(basket: BasketId) -> Option<(u64, u64)> {
        let record = Baskets::<T>::get(basket)?;
        let holdings = Self::basket_holdings(&Self::basket_account(basket), &record);
        let index = holdings
            .assets()
            .saturating_sub(Self::basket_locked(&record));
        Some((index, record.shares))
    }

    /// The TAO that one share of `basket` is worth now, times
    /// [`crate::router::RATE_SCALE`]. `None` if there is no such basket.
    pub fn basket_rate(basket: BasketId) -> Option<u128> {
        let record = Baskets::<T>::get(basket)?;
        let holdings = Self::basket_holdings(&Self::basket_account(basket), &record);
        let index = holdings
            .assets()
            .saturating_sub(Self::basket_locked(&record));
        Some(rate(index, record.shares))
    }

    /// Passes only if `validators` can be a basket's list: one to
    /// [`MAX_BASKET_VALIDATORS`] of them, each once, with weights that add up to one and
    /// are each within the validator's largest share.
    pub(crate) fn ensure_well_formed_weights(
        validators: &[Constituent<T::AccountId>],
    ) -> DispatchResult {
        let invalid = Error::<T>::InvalidBasketWeights;
        ensure!(
            !validators.is_empty() && validators.len() <= MAX_BASKET_VALIDATORS as usize,
            invalid
        );
        let mut weights = 0u32;
        for (index, constituent) in validators.iter().enumerate() {
            let listed_before = validators
                .iter()
                .take(index)
                .any(|other| other.validator == constituent.validator);
            ensure!(!listed_before, invalid);
            ensure!(constituent.weight <= constituent.max_share, invalid);
            weights = weights.saturating_add(constituent.weight.deconstruct());
        }
        ensure!(weights == Permill::one().deconstruct(), invalid);
        Ok(())
    }

    /// Passes only if the admin may set `validators` for a basket whose list is `current`
    /// and whose account is `vault`. The list is well formed. A validator with a weight
    /// is registered on root. Every validator of `current` at which the basket has stake
    /// is in the list, with a weight of zero if it leaves: no stake of the basket is left
    /// out of its count.
    ///
    /// A validator at which the basket has nothing can be left out. That is how a basket
    /// with the most validators follows one of them to a new hotkey: the stake is at the
    /// new hotkey, which takes the place of the old one in the list.
    pub(crate) fn ensure_valid_weights(
        validators: &[Constituent<T::AccountId>],
        current: &[Constituent<T::AccountId>],
        vault: &T::AccountId,
    ) -> DispatchResult {
        Self::ensure_well_formed_weights(validators)?;
        for constituent in validators {
            ensure!(
                constituent.weight.is_zero()
                    || T::Staking::is_root_validator(&constituent.validator),
                Error::<T>::NotARootValidator
            );
        }
        ensure!(
            Self::left_out(validators, current, vault).is_empty(),
            Error::<T>::InvalidBasketWeights
        );
        Ok(())
    }

    /// The validators of `current` that `validators` leaves out and at which the basket
    /// has stake now, with that stake.
    fn left_out(
        validators: &[Constituent<T::AccountId>],
        current: &[Constituent<T::AccountId>],
        vault: &T::AccountId,
    ) -> Vec<(T::AccountId, u64)> {
        let keeps = |validator: &T::AccountId| {
            validators
                .iter()
                .any(|constituent| &constituent.validator == validator)
        };
        current
            .iter()
            .filter(|constituent| !keeps(&constituent.validator))
            .map(|constituent| {
                let stake = T::Staking::root_staked(vault, &constituent.validator).to_u64();
                (constituent.validator.clone(), stake)
            })
            .filter(|(_, stake)| *stake != 0)
            .collect()
    }

    /// Stakes each part of `legs` at the validator of `basket` in its place.
    fn stake_legs(
        vault: &T::AccountId,
        basket: &Basket<T::AccountId>,
        legs: Vec<u64>,
    ) -> DispatchResult {
        for (constituent, leg) in basket.validators.iter().zip(legs) {
            if leg != 0 {
                T::Staking::stake_root(vault, &constituent.validator, leg.into())?;
            }
        }
        Ok(())
    }

    /// Stakes `tao` from the hub account in the basket `basket` and counts the shares it
    /// buys to the spoke of `bridge`. Returns the shares and the rate after.
    pub(crate) fn mint_basket(
        bridge: BridgeId,
        basket: BasketId,
        tao: TaoBalance,
    ) -> Result<(u64, u128), DispatchError> {
        let mut record = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
        ensure!(
            Tokens::<T>::contains_key(bridge, SpokeAsset::Basket(basket)),
            Error::<T>::TokenNotRegistered
        );
        let vault = Self::basket_account(basket);
        let before = Self::sound_holdings(&vault, &record)?;
        let index = before.assets().saturating_sub(Self::basket_locked(&record));
        let legs = plan_purchase(
            &before.slots,
            tao.to_u64(),
            T::Staking::min_root_stake().to_u64(),
        )
        .ok_or(Error::<T>::BasketFull)?;
        Self::transfer_tao(&Self::hub_account(), &vault, tao)?;
        Self::stake_legs(&vault, &record, legs)?;
        // What the purchase added to the basket, whatever staking made of it.
        let after = Self::basket_holdings(&vault, &record);
        let added = after.assets().saturating_sub(before.assets());
        let shares = shares_for_alpha(added, index, record.shares).ok_or(Error::<T>::Overflow)?;
        ensure!(shares != 0, Error::<T>::AmountTooLow);
        ensure!(
            after.assets() <= record.cap.to_u64(),
            Error::<T>::BasketCapExceeded
        );
        let index = index.saturating_add(added);
        record.shares = record
            .shares
            .checked_add(shares)
            .ok_or(Error::<T>::Overflow)?;
        record.booked = after.staked.into();
        let total_shares = record.shares;
        Baskets::<T>::insert(basket, record);
        BasketSupply::<T>::mutate(basket, bridge, |supply| {
            *supply = supply.saturating_add(shares)
        });
        Self::ensure_basket_within_chain_cap(bridge, basket, index, total_shares)?;
        Ok((shares, rate(index, total_shares)))
    }

    /// Passes only if the shares of `basket` on the chain of `bridge` are worth no more
    /// dollars than the chain's cap for one basket. `index` is what the basket's
    /// `shares` divide.
    fn ensure_basket_within_chain_cap(
        bridge: BridgeId,
        basket: BasketId,
        index: u64,
        shares: u64,
    ) -> DispatchResult {
        let chain = Self::chain_of(bridge)?;
        let on_chain = ChainPortals::<T>::get(chain)
            .into_iter()
            .fold(0u64, |sum, portal| {
                sum.saturating_add(BasketSupply::<T>::get(basket, portal))
            });
        let worth = alpha_for_shares(on_chain, index, shares).ok_or(Error::<T>::Overflow)?;
        ensure!(
            Self::dollars_of_tao(worth.into())?
                <= BridgeLimits::<T>::get(chain).basket_cap.to_u64(),
            Error::<T>::BasketCapExceeded
        );
        Ok(())
    }

    /// Takes `shares` that the spoke of `bridge` burned out of the basket `basket`, and
    /// brings what they are worth into the hub account as TAO. What is idle in the
    /// basket's account pays first. The validators give the rest, in proportion to the
    /// stake at each.
    pub(crate) fn redeem_basket(
        bridge: BridgeId,
        basket: BasketId,
        shares: u64,
    ) -> Result<TaoBalance, DispatchError> {
        let mut record = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
        let supply = BasketSupply::<T>::get(basket, bridge)
            .checked_sub(shares)
            .ok_or(Error::<T>::Unbacked)?;
        let vault = Self::basket_account(basket);
        let before = Self::sound_holdings(&vault, &record)?;
        let index = before.assets().saturating_sub(Self::basket_locked(&record));
        let tao = alpha_for_shares(shares, index, record.shares).ok_or(Error::<T>::Overflow)?;
        ensure!(tao != 0, Error::<T>::AmountTooLow);
        let needed = tao.saturating_sub(before.idle);
        if needed != 0 {
            let stakes: Vec<u64> = before.slots.iter().map(|slot| slot.stake).collect();
            let legs = plan_redemption(&stakes, needed, T::Staking::min_root_stake().to_u64())
                .ok_or(Error::<T>::AmountTooLow)?;
            for (constituent, leg) in record.validators.iter().zip(legs) {
                if leg != 0 {
                    T::Staking::unstake_root(&vault, &constituent.validator, leg.into())?;
                }
            }
        }
        // The sale is paid what its shares are worth, and no more: what the validators
        // gave beyond that stays with the basket. If rounding made an unstake free a rao
        // less than it was asked for, the sale is paid that much less. A larger
        // shortfall is not rounding.
        let after = Self::basket_holdings(&vault, &record);
        let paid = tao.min(after.idle);
        ensure!(
            paid.saturating_add(BASKET_STAKE_TOLERANCE.mul_ceil(tao)) >= tao,
            Error::<T>::BasketImpaired
        );
        Self::transfer_tao(&vault, &Self::hub_account(), paid.into())?;
        record.shares = record.shares.saturating_sub(shares);
        record.booked = after.staked.into();
        Baskets::<T>::insert(basket, record);
        BasketSupply::<T>::insert(basket, bridge, supply);
        Ok(paid.into())
    }

    /// At least the weight of a rebalance of `basket` now: what the call declares. It is
    /// charged what it did ([`Self::do_rebalance_basket`]).
    ///
    /// - What the call does with the most moves, which its benchmark measures.
    /// - The most stakes and unstakes beyond those moves ([`MAX_REBALANCE_LEGS`]).
    /// - What each unstake reads of the list of hotkeys that the basket's account stakes
    ///   at, for the list as it is and what the hub can add to it before that unstake.
    ///   The staking pallet lets the list grow no further than its cap, so this is never
    ///   more than [`MAX_REBALANCE_UNSTAKES`] walks of the longest list.
    pub fn rebalance_weight(basket: BasketId) -> Weight {
        let walk =
            T::Staking::unstake_walk_weight(&Self::basket_account(basket), REBALANCE_LIST_GROWTH);
        <T as Config>::WeightInfo::rebalance_basket()
            .saturating_add(
                T::Staking::root_leg_weight().saturating_mul(u64::from(MAX_REBALANCE_LEGS)),
            )
            .saturating_add(walk.saturating_mul(
                u64::from(MAX_REBALANCE_UNSTAKES).saturating_mul(WALKS_PER_ROOT_UNSTAKE),
            ))
    }

    /// At least the weight of what a harvest does after its claim at a validator that is
    /// not in the basket's list, whatever ran before it: it unstakes what the basket has
    /// there. A harvest declares this. A call in a batch is weighed before the batch
    /// runs, and the calls before it can make the list of the account's hotkeys longer:
    /// so this counts the longest list that the account of a basket can come to have
    /// ([`RailsStaking::unstake_walk_bound`]).
    pub fn sweep_weight_bound() -> Weight {
        T::Staking::root_leg_weight()
            .saturating_add(T::Staking::unstake_walk_bound().saturating_mul(WALKS_PER_ROOT_UNSTAKE))
    }

    /// At least the weight of one unstake of `vault` on root beyond the moves that the
    /// benchmark of a rebalance measures, for the list of the account's hotkeys as it is
    /// now: what a call is charged for an unstake that it is about to do.
    fn unstake_weight_now(vault: &T::AccountId) -> Weight {
        T::Staking::root_leg_weight().saturating_add(Self::walk_weight_now(vault))
    }

    /// At least the weight of what one unstake of `vault` reads of the list of the
    /// account's hotkeys as it is now.
    fn walk_weight_now(vault: &T::AccountId) -> Weight {
        T::Staking::unstake_walk_weight(vault, 0).saturating_mul(WALKS_PER_ROOT_UNSTAKE)
    }

    /// Claims what the stake of the basket `record`, whose account is `vault`, has earned
    /// at `validator`. With `sweep`, it then unstakes all that the basket has there: the
    /// validator is not in the basket's list, and stake at it would not count. Locks what
    /// the basket holds more after that: it enters the index over one basket period.
    /// Returns that and the weight that the claim and the unstake used, or why it failed
    /// and the weight used until then. A failure changes nothing.
    ///
    /// Without `sweep`, a claim that used up what the basket earned at the validator
    /// brings at least [`Config::MinHarvest`], or it fails. The staking pallet says
    /// whether it carried the claim out (`RootClaim::used_up`): it carries none out
    /// that would pay less than its own least, and such a claim uses up nothing and
    /// passes. The hub does not judge by what the claim brought alone. The pallet
    /// carries out a claim of any size while the validator's fund holds a position that
    /// no pool can buy, to write that position off, and such a claim can use up what
    /// the basket earned and bring nothing. At a validator that left the list the basket
    /// earns no more, so what it earned there is claimed at any size.
    fn claim_for_basket(
        vault: &T::AccountId,
        record: &mut Basket<T::AccountId>,
        validator: &T::AccountId,
        sweep: bool,
    ) -> Result<(u64, Weight), (DispatchError, Weight)> {
        let before = Self::basket_holdings(vault, record).assets();
        let mut used = Weight::zero();
        let after = with_storage_layer(|| {
            let claim = match T::Staking::claim_root(vault, validator) {
                Ok(claim) => claim,
                Err((error, weight)) => {
                    used = weight;
                    return Err(error);
                }
            };
            used = claim.weight;
            if sweep {
                // The list is read here, after the claim: the claim can have added the
                // validator to it.
                used = used.saturating_add(Self::unstake_weight_now(vault));
                let there = T::Staking::root_staked(vault, validator);
                if there.to_u64() != 0 {
                    T::Staking::unstake_root(vault, validator, there)?;
                }
            }
            let after = Self::basket_holdings(vault, record);
            let earned = after.assets().saturating_sub(before);
            let nothing_happened = earned == 0 && !claim.used_up;
            ensure!(
                sweep || nothing_happened || earned >= T::MinHarvest::get().to_u64(),
                Error::<T>::HarvestTooSmall
            );
            Ok(after)
        })
        .map_err(|error| (error, used))?;
        let earned = after.assets().saturating_sub(before);
        if earned != 0 {
            record.locked = Self::basket_locked(record).saturating_add(earned).into();
            record.locked_at = Self::now();
        }
        record.booked = after.staked.into();
        Ok((earned, used))
    }

    /// Rebalances `basket`: puts the weights in force that have waited out their delay,
    /// moves stake from the validators above their targets to those below, and stakes
    /// what is idle. A validator of weight zero whose stake is gone leaves the basket.
    /// What the basket earned there and has not claimed is not lost: a harvest claims it
    /// at a validator that is not in the list too.
    ///
    /// Returns what moved, and at least the weight of what the call did beyond the moves
    /// that its benchmark measures.
    pub(crate) fn do_rebalance_basket(
        basket: BasketId,
    ) -> Result<(TaoBalance, Weight), DispatchError> {
        let mut record = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
        let now = Self::now();
        ensure!(
            now.saturating_sub(record.rebalanced_at) >= T::BasketPeriod::get(),
            Error::<T>::RebalanceTooSoon
        );
        let vault = Self::basket_account(basket);
        let min_leg = T::Staking::min_root_stake().to_u64();
        let mut moved = 0u64;
        let mut used = Weight::zero();
        let mut composition_changed = false;
        let due =
            PendingBasketWeights::<T>::get(basket).filter(|pending| now >= pending.effective_at);
        // What the basket holds before the rebalance, for the limit on what it may lose.
        let held = if let Some(pending) = due {
            // The admin's list can leave out a validator at which the basket had nothing
            // when the list was set. What the basket has there now, by a purchase or a
            // gift since, comes to its account: it counts there, and is staked below.
            let left_out = Self::left_out(&pending.validators, &record.validators, &vault);
            let outside = left_out
                .iter()
                .fold(0u64, |sum, (_, stake)| sum.saturating_add(*stake));
            record.validators = pending.validators;
            PendingBasketWeights::<T>::remove(basket);
            Self::deposit_event(Event::BasketWeightsActivated { basket });
            composition_changed = true;
            // The validators of the new list and those that it leaves out hold together
            // what the hub left staked. If they hold less, something outside moved stake
            // to where the new list does not name it.
            let listed = Self::basket_holdings(&vault, &record);
            Self::ensure_stake_holds(
                listed.staked.saturating_add(outside),
                record.booked.to_u64(),
            )?;
            for (validator, stake) in left_out {
                used = used.saturating_add(Self::unstake_weight_now(&vault));
                T::Staking::unstake_root(&vault, &validator, stake.into())?;
                moved = moved.saturating_add(stake);
            }
            listed.assets().saturating_add(outside)
        } else {
            // The stake is counted at the validators of the list that is in force.
            Self::sound_holdings(&vault, &record)?.assets()
        };
        let before = Self::basket_holdings(&vault, &record);
        for (from, to, amount) in plan_rebalance(&before.slots, min_leg) {
            let (Some(source), Some(target)) =
                (record.validators.get(from), record.validators.get(to))
            else {
                continue;
            };
            // The benchmark measures the two legs of a move, but not the list.
            used = used.saturating_add(Self::walk_weight_now(&vault));
            let freed = T::Staking::unstake_root(&vault, &source.validator, amount.into())?;
            // No more than the plan: what the unstake freed beyond it is idle, and is
            // staked below within the caps.
            T::Staking::stake_root(&vault, &target.validator, freed.min(amount.into()))?;
            moved = moved.saturating_add(amount);
        }
        // What is left at a validator of weight zero and is too little to move leaves at
        // once: all that is staked at a validator can always be unstaked.
        for constituent in record.validators.iter() {
            let dust = T::Staking::root_staked(&vault, &constituent.validator).to_u64();
            if constituent.weight.is_zero() && dust != 0 && dust < min_leg {
                used = used.saturating_add(Self::unstake_weight_now(&vault));
                T::Staking::unstake_root(&vault, &constituent.validator, dust.into())?;
                moved = moved.saturating_add(dust);
            }
        }
        // What is idle is staked as a purchase is, if it is enough to stake and the caps
        // have room for it.
        let holdings = Self::basket_holdings(&vault, &record);
        let legs = Some(holdings.idle)
            .filter(|idle| *idle >= min_leg)
            .and_then(|idle| plan_purchase(&holdings.slots, idle, min_leg));
        if let Some(legs) = legs {
            let stakes = legs.iter().filter(|leg| **leg != 0).count() as u64;
            used = used.saturating_add(T::Staking::root_leg_weight().saturating_mul(stakes));
            Self::stake_legs(&vault, &record, legs)?;
            moved = moved.saturating_add(holdings.idle);
        }
        let after = Self::basket_holdings(&vault, &record);
        let lost = held.saturating_sub(after.assets());
        ensure!(
            lost <= BASKET_MAX_SLIPPAGE.mul_floor(moved),
            Error::<T>::RebalanceSlippage
        );
        let mut slots = after.slots.iter();
        record.validators.retain(|_| {
            slots
                .next()
                .is_some_and(|slot| !slot.weight.is_zero() || slot.stake != 0)
        });
        record.rebalanced_at = now;
        record.booked = after.staked.into();
        Baskets::<T>::insert(basket, record);
        if composition_changed {
            let bridges: Vec<BridgeId> = ChainPortals::<T>::iter_values().flatten().collect();
            Self::send_basket_composition(basket, &bridges);
        }
        Self::deposit_event(Event::BasketRebalanced {
            basket,
            moved: moved.into(),
        });
        Ok((moved.into(), used))
    }

    /// Claims what the stake of `basket` has earned at `validator`, and locks what the
    /// basket holds more after the claim: it enters the index over one basket period.
    ///
    /// The claim stakes what it realizes at the validator. At a validator of the basket's
    /// list that stake counts, and stays. A validator that left the list can still owe
    /// the basket what its stake earned there: the claim is the same, and the hub then
    /// unstakes what the basket has at that validator, so that it is in the basket's
    /// account and counts.
    ///
    /// Returns what the basket holds more and the weight that the claim and the unstake
    /// used, or why it failed and the weight used until then.
    pub(crate) fn do_harvest_basket(
        basket: BasketId,
        validator: &T::AccountId,
    ) -> Result<(TaoBalance, Weight), (DispatchError, Weight)> {
        let none = Weight::zero();
        let mut record =
            Baskets::<T>::get(basket).ok_or((Error::<T>::BasketUnknown.into(), none))?;
        let vault = Self::basket_account(basket);
        Self::sound_holdings(&vault, &record).map_err(|error| (error, none))?;
        let listed = record
            .validators
            .iter()
            .any(|constituent| &constituent.validator == validator);
        let (earned, used) = Self::claim_for_basket(&vault, &mut record, validator, !listed)?;
        Baskets::<T>::insert(basket, record);
        Self::deposit_event(Event::BasketHarvested {
            basket,
            validator: validator.clone(),
            tao: earned.into(),
        });
        Ok((earned.into(), used))
    }
}
