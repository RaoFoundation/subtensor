//! The totals of the tokens on the spokes: what stands behind the shares of each token, all
//! chains together ([`Message::Totals`]). A token keeps the newest and derives what one
//! share is worth from them, so that no holder's balance needs a write (lazy accounting).
//!
//! The hub walks the alpha markets on idle, [`TOTALS_NETUIDS_PER_BLOCK`] netuids a block,
//! and looks at the baskets at the start of each walk. A token's totals are due when
//! [`TotalsPolicy::period`] blocks have passed since the hub last sent them and what a
//! share is worth has changed, or as soon as it changed by [`TotalsPolicy::change`]. The
//! walk gathers what is due ([`PendingTotals`]) and sends it at its end, in one message
//! to each spoke that has the tokens. Canonical TAO's totals change only at a harvest, and
//! the harvest sends them ([`Pallet::report_tao_totals`]).

use frame_support::{storage::with_storage_layer, weights::Weight};
use sp_core::Get;
use subtensor_runtime_common::{NetUid, rails::BasketId};

use crate::{
    Baskets, Config, Event, Markets, Message, Pallet, PendingTotals, RailsStaking, ReportedTotals,
    SpokeAsset, Tokens, TotalsEntry, TotalsPolicy, TotalsPolicyOf, TotalsWalk, router::rate,
};

/// The netuids that the walk looks at in a block.
pub const TOTALS_NETUIDS_PER_BLOCK: u16 = 16;

/// The baskets that the walk looks at, at its start.
pub const TOTALS_BASKETS: usize = 16;

/// The rate that [`ReportedTotals`] records for totals that a spoke which has the token
/// missed: its queue had no room. No share is worth nothing ([`rate`] counts the virtual
/// shares and alpha), so no rate is this. Such totals are due again after the policy's
/// period, whatever the rate is then.
pub const UNDELIVERED_RATE: u128 = 0;

impl<T: Config> Pallet<T> {
    /// Looking at one token: its market or basket, the subnet, the stake, and when its
    /// totals were last sent.
    fn totals_look() -> Weight {
        T::DbWeight::get().reads(8)
    }

    /// Sending what is pending to `bridges` bridges: for each, its queue and code, the
    /// tokens it has and the message; then the record of each token.
    fn totals_send_weight(bridges: u64) -> Weight {
        let db = T::DbWeight::get();
        let entries = u64::from(crate::MAX_TOTALS_ENTRIES);
        db.reads_writes(6u64.saturating_add(entries), 4)
            .saturating_mul(bridges)
            .saturating_add(db.writes(entries))
    }

    /// Takes the next step of the walk, if `remaining` has room for its worst case.
    pub(crate) fn report_totals_on_idle(remaining: Weight) -> Weight {
        let db = T::DbWeight::get();
        let bridges = Self::listing_bridges();
        let count = u64::try_from(bridges.len()).unwrap_or(u64::MAX);
        let used = db.reads(4u64.saturating_add(count));
        // The netuids, the baskets, and sTAO.
        let looks = u64::from(TOTALS_NETUIDS_PER_BLOCK)
            .saturating_add(TOTALS_BASKETS as u64)
            .saturating_add(1);
        let worst = used
            .saturating_add(Self::totals_look().saturating_mul(looks))
            .saturating_add(Self::totals_send_weight(count))
            .saturating_add(db.writes(3));
        if remaining.any_lt(worst) {
            return used;
        }
        let policy = TotalsPolicyOf::<T>::get();
        let now = Self::now();
        let mut pending = PendingTotals::<T>::get();
        let bound = T::Staking::netuid_bound().max(2);
        let mut netuid = TotalsWalk::<T>::get();
        if netuid == 0 || netuid >= bound {
            netuid = 1;
            // [`TOTALS_BASKETS`] baskets in each round, after the last one looked at.
            let after = crate::TotalsBasketWalk::<T>::get();
            let mut baskets: alloc::vec::Vec<BasketId> = match after {
                Some(last) => Baskets::<T>::iter_keys_from(Baskets::<T>::hashed_key_for(last))
                    .take(TOTALS_BASKETS)
                    .collect(),
                None => Baskets::<T>::iter_keys().take(TOTALS_BASKETS).collect(),
            };
            if baskets.len() < TOTALS_BASKETS && after.is_some() {
                let room = TOTALS_BASKETS.saturating_sub(baskets.len());
                let more: alloc::vec::Vec<BasketId> = Baskets::<T>::iter_keys()
                    .take(room)
                    .filter(|basket| !baskets.contains(basket))
                    .collect();
                baskets.extend(more);
            }
            match baskets.last() {
                Some(last) => crate::TotalsBasketWalk::<T>::put(*last),
                None => crate::TotalsBasketWalk::<T>::kill(),
            }
            // sTAO: what a harvest brought enters its index over a basket period, after
            // the harvest reported it. The rate that the lock releases reaches the
            // spokes here, even when no harvest follows.
            Self::consider_totals(
                &mut pending,
                &policy,
                now,
                SpokeAsset::Tao,
                Self::tao_index(),
                crate::TaoShares::<T>::get(),
            );
            for basket in baskets {
                if let Some((stake, shares)) = Self::basket_totals(basket) {
                    Self::consider_totals(
                        &mut pending,
                        &policy,
                        now,
                        SpokeAsset::Basket(basket),
                        stake,
                        shares,
                    );
                }
            }
        }
        let vault = Self::alpha_vault();
        let mut finished = false;
        for _ in 0..TOTALS_NETUIDS_PER_BLOCK {
            let subnet = NetUid::from(netuid);
            let id = Self::market_of(subnet);
            if Markets::<T>::contains_key(id)
                && let Ok(market) = Self::live_market(id)
            {
                let stake = T::Staking::staked(&vault, subnet).into();
                Self::consider_totals(
                    &mut pending,
                    &policy,
                    now,
                    SpokeAsset::Alpha(id),
                    stake,
                    market.shares,
                );
            }
            netuid = netuid.saturating_add(1);
            if netuid >= bound {
                finished = true;
                break;
            }
        }
        TotalsWalk::<T>::put(if finished { 0 } else { netuid });
        if (finished || pending.is_full()) && !pending.is_empty() {
            Self::send_totals(&bridges, &pending, now);
            pending.clear();
        }
        PendingTotals::<T>::put(pending);
        worst
    }

    /// Adds the totals of `asset` to `pending` if they are due.
    fn consider_totals(
        pending: &mut frame_support::BoundedVec<
            TotalsEntry,
            sp_core::ConstU32<{ crate::MAX_TOTALS_ENTRIES }>,
        >,
        policy: &TotalsPolicy,
        now: u32,
        asset: SpokeAsset,
        stake: u64,
        shares: u64,
    ) {
        if shares == 0 || !Self::totals_due(asset, rate(stake, shares), policy, now) {
            return;
        }
        let entry = TotalsEntry {
            asset,
            stake: u128::from(stake),
            shares: u128::from(shares),
        };
        match pending.iter_mut().find(|held| held.asset == asset) {
            Some(held) => *held = entry,
            // A full list waits for the next walk.
            None => {
                let _ = pending.try_push(entry);
            }
        }
    }

    /// Whether the totals of `asset`, whose share is worth `rate` now, are due.
    pub fn totals_due(asset: SpokeAsset, rate: u128, policy: &TotalsPolicy, now: u32) -> bool {
        let Some((at, last)) = ReportedTotals::<T>::get(asset) else {
            return true;
        };
        // A spoke missed the last totals: they go again after the period, also to the
        // spokes that have them, which keep the newest.
        if last == UNDELIVERED_RATE {
            return now.saturating_sub(at) >= policy.period;
        }
        if rate == last {
            return false;
        }
        if now.saturating_sub(at) >= policy.period {
            return true;
        }
        // |rate - last| / last >= change, without a division.
        rate.abs_diff(last).saturating_mul(1_000_000)
            >= u128::from(policy.change.deconstruct()).saturating_mul(last)
    }

    /// Sends `entries` to each of `bridges` that has room, in one message with the tokens
    /// that it has, and records them as sent. A bridge whose queue is full misses them:
    /// totals that one of `bridges` with the token missed are recorded as not sent
    /// everywhere ([`UNDELIVERED_RATE`]), and go again after the policy's period. Until
    /// then the next payment tells the bridge the rate.
    pub(crate) fn send_totals(bridges: &[crate::BridgeId], entries: &[TotalsEntry], now: u32) {
        let mut missed: alloc::vec::Vec<SpokeAsset> = alloc::vec::Vec::new();
        for bridge in bridges.iter().copied() {
            let held: alloc::vec::Vec<TotalsEntry> = entries
                .iter()
                .filter(|entry| Tokens::<T>::contains_key(bridge, entry.asset))
                .copied()
                .collect();
            if held.is_empty() {
                continue;
            }
            let queued = Self::has_room(bridge) && {
                let message = Message::Totals {
                    entries: frame_support::BoundedVec::truncate_from(held.clone()),
                };
                with_storage_layer(|| Self::enqueue(bridge, message)).is_ok()
            };
            if !queued {
                missed.extend(held.iter().map(|entry| entry.asset));
            }
        }
        for entry in entries {
            let stake = u64::try_from(entry.stake).unwrap_or(u64::MAX);
            let shares = u64::try_from(entry.shares).unwrap_or(u64::MAX);
            let sent = if missed.contains(&entry.asset) {
                UNDELIVERED_RATE
            } else {
                rate(stake, shares)
            };
            ReportedTotals::<T>::insert(entry.asset, (now, sent));
        }
        Self::deposit_event(Event::TotalsReported {
            count: u32::try_from(entries.len()).unwrap_or(u32::MAX),
        });
    }
}
