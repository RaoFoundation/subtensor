//! Positions at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no position of the subnet
//! opens or closes, and its scheduled charges and expiries do not run: the dissolution alone
//! settles its positions.
//!
//! The settlement is atomic. The cleanup calls
//! [`pallet_subtensor::LendingInterface::on_dissolve`] once, when
//! it has counted the subnet's alpha and before it pays any of the subnet's pot. That one
//! call, in one block, settles every short and every long and drops the subnet's lending
//! records. Nothing is left for a later block: there is no batch, no cursor, no record of
//! progress and no share that waits. The call walks no staker and pays no staker. What the
//! positions owe goes into the pot (`SubnetTAO`), and the cleanup's own staker walk pays it
//! with the rest of the pot, by its own rules: every staker by its alpha, and the
//! protocol's alpha its usual share. The call returns the weight of its work, which grows
//! with the positions of the subnet, and the cleanup charges it in full.
//!
//! The settlement charges no interest, on either side. The interest that accrued since a
//! position's last charge is not paid.
//!
//! The order within the call:
//!
//! 1. The slow averages of spot price and pool alpha are read once. Missing entries fall
//!    back to the live pool spot price and the current alpha reserve.
//! 2. Every short is settled at those averages, as though buying back only its own `q`:
//!    - it owes `floor(q * price) * alpha / (alpha - q)`, with the second multiplication
//!      also rounded down. Unbounded debt means all of custody. Otherwise the computed debt
//!      (or all of custody, if it holds less) is paid onto the subnet account and into the pot;
//!    - a lift-funded short also pays back the TAO `L` it lifted out of the pool, first:
//!      the pot gets `L + debt`, capped at custody. Its `L` is then in `SubnetTAO`, so it is
//!      counted once, and `LongLiftTotal` (the longs' lift alone) does not count it again;
//!    - TAO restored above what the open took out (`L + P`) is burned from the pot rather
//!      than left for the distribution (Karl / Jacob, 2026-12-10–11);
//!    - the rest of custody goes back to the holder;
//!    - `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!      position is removed. The sold alpha (minted or lifted) stays where the sale put it:
//!      none is burned.
//! 3. Every long is settled against the same frozen snapshot, as though selling enough of
//!    its locked alpha to repay its lifted TAO (Karl / Jacob, 2026-12-10–11):
//!    - `alpha_for_debt` is the least alpha whose constant-product sale raises `L`, or all
//!      of the collateral if the alpha is short;
//!    - the remaining equity participates in the pro-rata TAO distribution;
//!    - pool-bound alpha (`lifted_alpha + alpha_for_debt`), after the excess-alpha cap that
//!      also counts interest already returned, is protocol-owned in the split on a subnet
//!      whose cleanup counts the pool's own alpha (post-June / `dissolution_counts_pool_alpha`);
//!      on a legacy (pre-June) subnet it is excluded;
//!    - the holder is paid the equity's share out of the pot. Walk-away holders keep the
//!      lifted TAO they already hold; buying-long holders never held it.
//! 4. The subnet's lending records are dropped.
//!
//! Nothing here can fail. Every transfer is one of the operations of `custody`, which move
//! what the source holds and report the amount moved; the amounts paid are read from custody
//! and from the pot, not from the position's books.
//!
//! A subnet with no position costs a few reads and writes.

use alloc::vec::Vec;
use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::SubnetTAO;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    BlockStartPools, BuyLongPositions, Config, DebtIndexes, Event, LongCollateralTotal,
    LongInterestAlphaSold, LongLiftTotal, LongPositions, Pallet, Positions, ResidualAlpha,
    ShortProceedsTotal, ShortSettleAlpha, ShortSettlePrice, SyntheticOutstanding, WeightInfo,
    longs::LongOf,
    math::{Price, mul_div_floor, pot_price, pro_rata_floor, settle_short_owed},
    types::{Position, ShortKind, Side},
};

/// The split of a dissolved subnet's pot that its longs are settled on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PotSplit {
    /// The pot: `SubnetTAO` with what the shorts paid in it, before any long took its
    /// share, in rao.
    pub pot: u64,
    /// The lifted TAO of the subnet's longs (`LongLiftTotal`) at the start of settlement,
    /// in rao. Recorded for diagnostics; the share no longer counts it in (the simulated
    /// alpha sale handles each long's debt instead).
    pub lifted: u64,
    /// The alpha the cleanup counted plus the equity of the subnet's longs, less any
    /// unabsorbed interest excess already restored above the lift (post-June), in rao.
    pub alpha: u128,
    /// Protocol-owned alpha counted back on a subnet whose cleanup count includes pool
    /// alpha: capped pool-bound alpha of the longs (lift return plus alpha sold for the
    /// debt), after the excess-alpha burn exclusion.
    pub returned_alpha: u128,
}

impl PotSplit {
    /// What the shares of the longs are computed on: the pot alone. Lifted TAO is no longer
    /// counted in: each long's debt is handled by the simulated alpha sale instead.
    #[must_use]
    pub fn with_lifts(&self) -> u64 {
        self.pot
    }
}

/// What the settlement of a dissolved subnet did. Its weight follows the counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Dissolved {
    /// Shorts settled.
    pub shorts: u32,
    /// Longs settled.
    pub longs: u32,
    /// TAO the shorts paid into the pot, in rao, after any excess squeeze burn.
    pub paid_into_pot: u64,
    /// The simulated TAO debts repaid by selling long alpha, in rao.
    pub debts_deducted: u64,
    /// The shares of the longs' equity, in rao.
    pub long_shares: u64,
    /// TAO of those shares that left the pot, in rao: what the holders were paid.
    pub pot_taken: u64,
    /// The capped pool-bound alpha of the longs, in rao, counted back for the cleanup's
    /// split on a post-June subnet.
    pub returned_alpha: u128,
    /// Interest alpha already restored above the lift that the pot denominator debited
    /// (post-June). The cleanup subtracts it from `subnet_total_alpha_value`.
    pub unabsorbed_alpha: u128,
}

/// What one long of a dissolved subnet gets in the split of the pot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct LongClaim {
    /// The share of its remaining equity of the pot.
    share: u64,
    /// The simulated TAO raised by selling alpha for the debt (≤ lifted TAO).
    debt: u64,
    /// What the holder is owed out of the pot: the equity's share.
    owed: u64,
    /// Equity alpha that participated in the split.
    equity: u64,
    /// Capped protocol-owned alpha for this long.
    protocol_alpha: u64,
}

impl<T: Config> Pallet<T> {
    /// The weight of a settlement that did `done`: the measured weight of that many shorts
    /// and that many longs, and the reads and writes of a settlement with nothing to
    /// settle. A side with no position adds nothing.
    #[must_use]
    pub fn dissolution_weight(done: &Dissolved) -> Weight {
        let part = |count: u32, weight: fn(u32) -> Weight| {
            if count == 0 {
                Weight::zero()
            } else {
                weight(count)
            }
        };
        // Two empty prefixes and the two settlement-average reads; nine removals,
        // including the empty outstanding book, both averages and the interest-alpha book.
        // When a long exists, two reads select the count of the pool's own alpha.
        T::DbWeight::get()
            .reads_writes(
                4u64.saturating_add(u64::from(done.longs > 0).saturating_mul(2)),
                9,
            )
            .saturating_add(part(
                done.shorts,
                <T as Config>::WeightInfo::settle_on_dissolution,
            ))
            .saturating_add(part(
                done.longs,
                <T as Config>::WeightInfo::settle_longs_on_dissolution,
            ))
    }

    /// The whole settlement of the positions of the dissolved subnet `netuid`, in this one
    /// call (see the module doc). `counted_alpha` is the alpha the cleanup counted for the
    /// subnet and splits its pot over. Returns what it did, including the capped
    /// pool-bound alpha the cleanup must count back on a subnet whose split includes the
    /// pool's own alpha.
    pub fn dissolve_positions(netuid: NetUid, counted_alpha: u128) -> Dissolved {
        let mut done = Dissolved::default();
        let shorts: Vec<T::AccountId> = Positions::<T>::iter_key_prefix(netuid).collect();
        // The longs of both kinds, as one list: the walk-away longs first, then the buying
        // longs.
        let longs: Vec<(Side, T::AccountId, LongOf<T>)> = LongPositions::<T>::iter_prefix(netuid)
            .map(|(who, pos)| (Side::Long, who, pos))
            .chain(
                BuyLongPositions::<T>::iter_prefix(netuid)
                    .map(|(who, pos)| (Side::BuyLong, who, pos)),
            )
            .collect();
        if shorts.is_empty() && longs.is_empty() {
            Self::drop_subnet_records(netuid);
            return done;
        }
        // Prefer the slow average; if it was never seeded, use the live pool spot so a
        // settlement above parity is not capped the way SubnetMovingPrice is.
        let price = ShortSettlePrice::<T>::get(netuid).unwrap_or_else(|| Self::spot_price(netuid));
        let alpha = ShortSettleAlpha::<T>::get(netuid)
            .unwrap_or_else(|| pallet_subtensor::SubnetAlphaIn::<T>::get(netuid).to_u64());

        for who in shorts {
            if let Some(pos) = Positions::<T>::get(netuid, &who) {
                let paid = Self::settle_short(netuid, &who, pos, price, alpha);
                done.paid_into_pot = done.paid_into_pot.saturating_add(paid);
                done.shorts = done.shorts.saturating_add(1);
            }
        }
        // What the shorts paid is on the subnet account. It is part of the pot now: the
        // cleanup splits it with the rest.
        pallet_subtensor::Pallet::<T>::increase_provided_tao_reserve(
            netuid,
            TaoBalance::from(done.paid_into_pot),
        );

        if !longs.is_empty() {
            let counts_pool = pallet_subtensor::Pallet::<T>::dissolution_counts_pool_alpha(netuid);
            // First pass: legs of each long against the frozen snapshot, and the
            // capped protocol alpha after the excess burn exclusion.
            let mut equity_total = 0u128;
            let mut protocol_total = 0u128;
            let mut unabsorbed_total = 0u128;
            let mut legs: Vec<(u64, u64, u64)> = Vec::with_capacity(longs.len());
            for (side, who, pos) in &longs {
                let (alpha_for_debt, equity, pool_bound) =
                    Self::long_dissolution_legs(pos, price, alpha);
                let (protocol, unabsorbed) = Self::long_dissolution_protocol_alpha(
                    netuid,
                    who,
                    *side,
                    pos.lifted_alpha,
                    pool_bound,
                );
                let protocol = if counts_pool {
                    // Post-June: debit unabsorbed interest excess from the pot alpha.
                    unabsorbed_total = unabsorbed_total.saturating_add(u128::from(unabsorbed));
                    protocol
                } else {
                    // Legacy (pre-June): exclude pool-owned alpha. Still clear the
                    // interest book and report any excess that would have been burned.
                    // Unabsorbed does not debit the pot on legacy cleanups.
                    0
                };
                equity_total = equity_total.saturating_add(u128::from(equity));
                protocol_total = protocol_total.saturating_add(u128::from(protocol));
                legs.push((alpha_for_debt, equity, protocol));
            }
            done.unabsorbed_alpha = unabsorbed_total;
            let split = PotSplit {
                pot: SubnetTAO::<T>::get(netuid).to_u64(),
                lifted: LongLiftTotal::<T>::get(netuid),
                alpha: counted_alpha
                    .saturating_add(equity_total)
                    .saturating_sub(unabsorbed_total),
                returned_alpha: protocol_total,
            };
            Self::settle_longs(netuid, longs, legs, &split, &mut done);
            // What the holders of the longs were paid is no longer in the pot the cleanup
            // distributes.
            pallet_subtensor::Pallet::<T>::decrease_provided_tao_reserve(
                netuid,
                TaoBalance::from(done.pot_taken),
            );
        }

        Self::drop_subnet_records(netuid);
        done
    }

    /// Settles one short of a dissolved subnet and removes it. No interest is charged.
    /// The debt is the constant-product cost of buying only this short's `q` from the
    /// averaged pool. If `q >= alpha`, custody alone caps the payment. A lift-funded short
    /// pays its lifted TAO `L` with it, `L` first. TAO restored above `L + P` is burned
    /// from the pot. Returns the TAO that remains in the pot from this short.
    fn settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: Position<BlockNumberFor<T>>,
        price: Price,
        alpha: u64,
    ) -> u64 {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let owed = settle_short_owed(pos.q, price, alpha).unwrap_or(u64::MAX);
        // A lift-funded short also owes back its lifted TAO, first: the pot is paid
        // `L + owed`, capped at what custody holds. A minted short owes `owed` alone.
        let due = owed.saturating_add(pos.lifted_tao);
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let (paid, refund) = Self::pay_out(&custody, pot.as_ref(), due, who);
        // Cap restoration at what the open took out; burn the excess from the pot rather
        // than leaving it for the distribution.
        let originally_removed = pos.proceeds.saturating_add(pos.lifted_tao);
        let burned = pot.as_ref().map_or(0, |subnet| {
            // The paid TAO is on the subnet account but not yet in SubnetTAO; the caller
            // raises the reserve by the net amount after this burn. Burn against the
            // account balance directly, then the net paid below is what enters the pot.
            let excess = crate::math::restoration_excess(paid, originally_removed);
            if excess == 0 {
                0
            } else {
                let tao = Self::burn(subnet, excess);
                if tao > 0 {
                    Self::deposit_event(Event::ShortSqueezeBurned {
                        who: who.clone(),
                        netuid,
                        tao,
                    });
                }
                tao
            }
        });
        let net_paid = paid.saturating_sub(burned);
        Self::retire(netuid, who, &pos, 0);
        if pos.kind == ShortKind::Lift {
            Self::deposit_event(Event::ShortLiftReturned {
                who: who.clone(),
                netuid,
                lifted_tao: net_paid.min(pos.lifted_tao),
                alpha_returned: 0,
            });
        }
        Self::deposit_event(Event::ShortSettledOnDissolution {
            who: who.clone(),
            netuid,
            price,
            paid: net_paid,
            refund,
        });
        net_paid
    }

    /// Settles the longs of a dissolved subnet, of both kinds, and removes them. Each
    /// long's remaining equity gets its share under `split`. No interest is charged.
    ///
    /// If the pot can pay what every holder is owed, each is paid in full. If it cannot,
    /// every payment is scaled by the same factor, what the pot can pay over what the
    /// holders are owed in all, rounded down. What the rounding leaves stays in the pot.
    /// What left the pot is added to `done.pot_taken`.
    fn settle_longs(
        netuid: NetUid,
        longs: Vec<(Side, T::AccountId, LongOf<T>)>,
        legs: Vec<(u64, u64, u64)>,
        split: &PotSplit,
        done: &mut Dissolved,
    ) {
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let denominator = split.alpha.saturating_add(split.returned_alpha);
        done.returned_alpha = split.returned_alpha;
        let price = pot_price(split.with_lifts(), denominator);
        // The first pass: what each long is owed. Nothing moves.
        // `paid` on the event is the lifted TAO the simulated sale was sized for (the
        // outstanding liability). When collateral was short, the holder still keeps any
        // walk-away L the alpha could not cover; equity is then zero.
        let claims: Vec<LongClaim> = longs
            .iter()
            .zip(legs.iter())
            .map(
                |((_, _, pos), &(_alpha_for_debt, equity, protocol_alpha))| {
                    let share = pro_rata_floor(split.with_lifts(), equity, denominator);
                    LongClaim {
                        share,
                        debt: pos.lifted_tao,
                        owed: share,
                        equity,
                        protocol_alpha,
                    }
                },
            )
            .collect();
        let owed_in_all: u128 = claims.iter().fold(0u128, |sum, claim| {
            sum.saturating_add(u128::from(claim.owed))
        });
        // What can leave the pot: what it holds, and no more than the subnet account can
        // pay and stay alive.
        let payable = pot
            .as_ref()
            .map_or(0, |pot| {
                pallet_subtensor::Pallet::<T>::get_keep_alive_balance(pot).to_u64()
            })
            .min(split.pot);
        // The second pass: the payments, and the removal of the positions.
        for ((side, who, pos), claim) in longs.into_iter().zip(claims) {
            let due = if owed_in_all <= u128::from(payable) {
                claim.owed
            } else {
                mul_div_floor(u128::from(claim.owed), u128::from(payable), owed_in_all)
                    .and_then(|scaled| u64::try_from(scaled).ok())
                    .unwrap_or(0)
            };
            let refund = pot.as_ref().map_or(0, |pot| Self::pay(pot, &who, due));
            done.long_shares = done.long_shares.saturating_add(claim.share);
            done.debts_deducted = done.debts_deducted.saturating_add(claim.debt);
            done.pot_taken = done.pot_taken.saturating_add(due);
            done.longs = done.longs.saturating_add(1);
            let _ = (claim.equity, claim.protocol_alpha);
            match side {
                Side::BuyLong => Self::retire_buy_long(netuid, &who, &pos),
                Side::Short | Side::Long => Self::retire_long(netuid, &who, &pos),
            }
            Self::deposit_event(Event::LongSettledOnDissolution {
                who,
                netuid,
                price,
                paid: claim.debt,
                refund,
            });
        }
    }

    /// Drops the lending books of a dissolved subnet once its positions are settled. The
    /// residual alpha of its defaulted shorts stays in the pool's issuance, which the
    /// cleanup removes with the pool.
    pub(crate) fn drop_subnet_records(netuid: NetUid) {
        DebtIndexes::<T>::remove(netuid);
        SyntheticOutstanding::<T>::remove(netuid);
        ResidualAlpha::<T>::remove(netuid);
        ShortProceedsTotal::<T>::remove(netuid);
        crate::ShortLiftTotal::<T>::remove(netuid);
        crate::ShortClosedCountedThisBlock::<T>::remove(netuid);
        ShortSettlePrice::<T>::remove(netuid);
        ShortSettleAlpha::<T>::remove(netuid);
        crate::ShortSlowPrice::<T>::remove(netuid);
        LongLiftTotal::<T>::remove(netuid);
        LongCollateralTotal::<T>::remove(netuid);
        let _ = LongInterestAlphaSold::<T>::clear_prefix((netuid,), u32::MAX, None);
        BlockStartPools::<T>::remove(netuid);
    }
}
