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
//!    - the rest of custody goes back to the holder;
//!    - `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!      position is removed. The sold alpha (minted or lifted) stays where the sale put it:
//!      dissolution does not burn residual from the reserve (the cleanup retires the pool;
//!      burning mid-settlement would move `SubnetAlphaIn` before the pot is split).
//! 3. Every long is settled. The collateral of a long is ordinary alpha in the split of the
//!    pot: it gets the share any staked alpha gets, of the pot as it is with the lifted TAO
//!    of the longs in it. The pot `P` is `SubnetTAO`, with what the shorts paid in it. The
//!    lifted TAO of the subnet's longs, `LongLiftTotal`, is counted with it: the longs
//!    took that TAO out of the pool and hold it. `P + LongLiftTotal` is split over `N`:
//!    the alpha the cleanup counted (the alpha value of the stakers and of the protocol),
//!    plus the collateral of the subnet's longs (`LongCollateralTotal`), plus the lifted
//!    alpha on a subnet whose cleanup count includes the pool's own alpha. The lifted alpha
//!    gets no payment: counting it back keeps a lift from increasing every alpha's share.
//!    - its share is `floor((P + LongLiftTotal) * A / N)`: what the same alpha would get as
//!      stake if the lifted TAO were in the pot;
//!    - what the long owes, its lifted TAO `L`, or all of the share if it is less, is
//!      deducted from the share: the holder has that TAO already, and the part of the pot
//!      it stands for stays with the stakers;
//!    - the rest of the share, `max(0, share - L)`, is paid to the holder out of the pot;
//!    - its lifted TAO leaves `LongLiftTotal`, its collateral leaves `LongCollateralTotal`
//!      and the position is removed. Its collateral and its lifted alpha are on no stake:
//!      they are retired with the subnet's alpha. The lifted alpha gets no share.
//!
//!    The pot is then lowered by what left it: the holders' payments. The cleanup's staker
//!    walk splits the rest over the alpha it counted plus the returned lifted alpha. A
//!    long whose share covers its debt leaves the stakers what they would get with the
//!    lift in the pot and the collateral staked. A long whose share is below its debt gets
//!    nothing, and the stakers take the gap.
//!
//!    The lifted TAO is counted in the split and is not in the pot. So when a long's share
//!    is below its debt, what the holders of the other longs are owed can add up to more
//!    than the pot can pay. Then every payment is scaled down by the same factor, what the
//!    pot can pay over what the holders are owed, so the shortfall falls on every long in
//!    proportion and not on the longs the settlement happens to read last. Each scaled
//!    payment is rounded down, and the few rao the rounding leaves stay in the pot.
//!
//!    A buying long is settled as a long: its locked alpha, the holder's and the bought,
//!    gets its share, and its lifted TAO is deducted from it.
//! 4. The subnet's lending records are dropped.
//!
//! Nothing here can fail. Every transfer is one of the operations of `custody`, which move
//! what the source holds and report the amount moved; the amounts paid are read from custody
//! and from the pot, not from the position's books.
//!
//! A subnet with no position costs a few reads and writes.

use alloc::{vec, vec::Vec};
use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::SubnetTAO;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    BlockStartPools, BuyLongPositions, Config, DebtIndexes, Event, LongCollateralTotal,
    LongLiftTotal, LongPositions, Pallet, Positions, ResidualAlpha, ShortProceedsTotal,
    ShortSettleAlpha, ShortSettlePrice, SyntheticOutstanding, WeightInfo,
    longs::LongOf,
    math::{Price, mul_div_floor, pot_price, pro_rata_floor, value_floor},
    types::{Position, ShortKind, Side},
};

/// The split of a dissolved subnet's pot that its longs are settled on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PotSplit {
    /// The pot: `SubnetTAO` with what the shorts paid in it, before any long took its
    /// share, in rao.
    pub pot: u64,
    /// The lifted TAO of the subnet's longs (`LongLiftTotal`) before any of them is
    /// settled, in rao: TAO the longs took out of the pool and hold. The shares of the
    /// longs count it with the pot.
    pub lifted: u64,
    /// The alpha the cleanup counted plus the collateral of the subnet's longs, in rao.
    pub alpha: u128,
    /// The lifted alpha counted back on a subnet whose cleanup count includes pool alpha.
    pub returned_alpha: u128,
}

impl PotSplit {
    /// What the shares of the longs are computed on: the pot with the lifted TAO of the
    /// longs counted in it.
    #[must_use]
    pub fn with_lifts(&self) -> u64 {
        self.pot.saturating_add(self.lifted)
    }
}

/// What the settlement of a dissolved subnet did. Its weight follows the counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Dissolved {
    /// Shorts settled.
    pub shorts: u32,
    /// Longs settled.
    pub longs: u32,
    /// TAO the shorts paid into the pot, in rao.
    pub paid_into_pot: u64,
    /// The debts deducted from the longs' shares, in rao: TAO the holders have already.
    /// The part of the pot it stands for stays with the stakers.
    pub debts_deducted: u64,
    /// The shares of the longs, in rao, of the pot with their lifted TAO counted in it.
    pub long_shares: u64,
    /// TAO of those shares that left the pot, in rao: what the holders were paid.
    pub pot_taken: u64,
    /// The alpha the longs lifted, in rao, counted back for the cleanup's split.
    pub returned_alpha: u128,
    /// Basket-flush weight incurred by root-collateral draws during short settlement.
    pub flush_weight: Weight,
}

/// What one long of a dissolved subnet gets in the split of the pot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct LongClaim {
    /// The share of its collateral, of the pot with the lifted TAO counted in it.
    share: u64,
    /// The debt deducted from the share: the lifted TAO, or all of the share if it is less.
    debt: u64,
    /// What the holder is owed out of the pot: the share less the debt.
    owed: u64,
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
        // Two empty prefixes and the two settlement-average reads; thirteen map
        // removals in [`Self::drop_subnet_records`] (outstanding, residual, proceeds,
        // cap principal,
        // lift totals, settle/slow prices, collateral total, block-start pools, …).
        // When a long exists, two reads select the count of the pool's own alpha.
        T::DbWeight::get()
            .reads_writes(
                4u64.saturating_add(u64::from(done.longs > 0).saturating_mul(2)),
                13,
            )
            .saturating_add(part(
                done.shorts,
                <T as Config>::WeightInfo::settle_on_dissolution,
            ))
            .saturating_add(part(
                done.longs,
                <T as Config>::WeightInfo::settle_longs_on_dissolution,
            ))
            .saturating_add(done.flush_weight)
    }

    /// The whole settlement of the positions of the dissolved subnet `netuid`, in this one
    /// call (see the module doc). `counted_alpha` is the alpha the cleanup counted for the
    /// subnet and splits its pot over. Returns what it did, including the lifted alpha the
    /// cleanup must count back on a subnet whose split includes the pool's own alpha.
    ///
    /// Settling every position together, atomically in one block and before any staker
    /// payout, is intentional. Occasional longer blocks from that work are acceptable.
    /// Duration alone is not grounds to split the settlement across blocks; a demonstrated
    /// inability to make chain progress would be a separate concern.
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
                let (paid, flush_weight) = Self::settle_short(netuid, &who, pos, price, alpha);
                done.paid_into_pot = done.paid_into_pot.saturating_add(paid);
                done.flush_weight = done.flush_weight.saturating_add(flush_weight);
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
            let split = PotSplit {
                pot: SubnetTAO::<T>::get(netuid).to_u64(),
                lifted: LongLiftTotal::<T>::get(netuid),
                alpha: counted_alpha
                    .saturating_add(u128::from(LongCollateralTotal::<T>::get(netuid))),
                returned_alpha: if pallet_subtensor::Pallet::<T>::dissolution_counts_pool_alpha(
                    netuid,
                ) {
                    longs.iter().fold(0u128, |sum, (_, _, pos)| {
                        sum.saturating_add(u128::from(pos.lifted_alpha))
                    })
                } else {
                    0
                },
            };
            Self::settle_longs(netuid, longs, counted_alpha, &split, &mut done);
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
    /// averaged pool: `q * price * alpha / (alpha - q)`, rounded down. If `q >= alpha`,
    /// custody alone caps the payment. A lift-funded short pays its lifted TAO `L` with it,
    /// `L` first. Returns the TAO paid onto the subnet account.
    fn settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: Position<BlockNumberFor<T>>,
        price: Price,
        alpha: u64,
    ) -> (u64, Weight) {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let owed = alpha
            .checked_sub(pos.q)
            .filter(|remaining| *remaining > 0)
            .and_then(|remaining| {
                mul_div_floor(
                    u128::from(value_floor(pos.q, price)),
                    u128::from(alpha),
                    u128::from(remaining),
                )
            })
            .map_or(u64::MAX, |owed| owed.try_into().unwrap_or(u64::MAX));
        // A lift-funded short also owes back its lifted TAO, first: the pot is paid
        // `L + owed`, capped at what custody holds. A minted short owes `owed` alone.
        let due = owed.saturating_add(pos.lifted_tao);
        // A root-backed short moves into custody only the locked stake the payment needs;
        // `retire` releases the rest of the lock as free stake.
        let (_, flush_weight) = Self::materialize_root_collateral(
            netuid,
            who,
            &custody,
            due.saturating_sub(Self::balance(&custody)),
        );
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let (paid, refund) = Self::pay_out(&custody, pot.as_ref(), due, who);
        // No buy-back and no residual burn: the cleanup retires the pool. Burning from
        // SubnetAlphaIn here would move the reserve before the pot is split.
        Self::retire(netuid, who, &pos, 0);
        if pos.kind == ShortKind::Lift {
            Self::deposit_event(Event::ShortLiftReturned {
                who: who.clone(),
                netuid,
                lifted_tao: paid.min(pos.lifted_tao),
                alpha_returned: 0,
            });
        }
        Self::deposit_event(Event::ShortSettledOnDissolution {
            who: who.clone(),
            netuid,
            price,
            paid,
            refund,
        });
        (paid, flush_weight)
    }

    /// Settles the longs of a dissolved subnet, of both kinds, and removes them. The
    /// collateral of each gets its share under `split`, of the pot with the lifted TAO of
    /// the longs counted in it. What a long owes, its lifted TAO, is deducted from its
    /// share, and the holder is owed the rest out of the pot. No interest is charged.
    ///
    /// If the pot can pay what every holder is owed, each is paid in full. If it cannot,
    /// every payment is scaled by the same factor, what the pot can pay over what the
    /// holders are owed in all, rounded down: the shortfall is spread over every long in
    /// proportion, whatever the order the longs are read in. What the rounding leaves stays
    /// in the pot. What left the pot is added to `done.pot_taken`.
    fn settle_longs(
        netuid: NetUid,
        longs: Vec<(Side, T::AccountId, LongOf<T>)>,
        counted_alpha: u128,
        split: &PotSplit,
        done: &mut Dissolved,
    ) {
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        done.returned_alpha = split.returned_alpha;
        // Compute the solvent/collectible set of longs in O(N log N):
        // - Both `Side::Long` and `Side::BuyLong` have their collateral in the denominator
        //   and their `lifted_tao` deducted from their share, so both must be included in
        //   `effective_lifted` to preserve double-entry conservation and monotonicity.
        // - Sort by `lifted_tao / collateral` descending (exact u128 cross-multiplication)
        //   and peel underwater longs in a single O(N) pass: since `floor(P*C/D) < L` iff
        //   `P/D < L/C` (L is integer) and peeling a long with `L/C > P/D` strictly lowers
        //   `P/D`, stopping at the first solvent long finds the exact fixed point.
        let mut active = vec![true; longs.len()];
        let mut order: Vec<(usize, u64, u64)> = longs
            .iter()
            .enumerate()
            .map(|(idx, (_, _, pos))| (idx, pos.lifted_tao, pos.collateral))
            .collect();
        order.sort_by(
            |&(_, a_lift, a_col), &(_, b_lift, b_col)| match (a_col == 0, b_col == 0) {
                (true, true) => b_lift.cmp(&a_lift),
                (true, false) => {
                    if a_lift > 0 {
                        core::cmp::Ordering::Less
                    } else if b_lift > 0 {
                        core::cmp::Ordering::Greater
                    } else {
                        core::cmp::Ordering::Equal
                    }
                }
                (false, true) => {
                    if b_lift > 0 {
                        core::cmp::Ordering::Greater
                    } else if a_lift > 0 {
                        core::cmp::Ordering::Less
                    } else {
                        core::cmp::Ordering::Equal
                    }
                }
                (false, false) => {
                    let lhs = u128::from(a_lift).saturating_mul(u128::from(b_col));
                    let rhs = u128::from(b_lift).saturating_mul(u128::from(a_col));
                    rhs.cmp(&lhs)
                }
            },
        );
        let base_denom = counted_alpha.saturating_add(split.returned_alpha);
        let mut lifted_sum = longs
            .iter()
            .fold(0u64, |sum, (_, _, pos)| sum.saturating_add(pos.lifted_tao));
        let mut active_col = longs.iter().fold(0u128, |sum, (_, _, pos)| {
            sum.saturating_add(u128::from(pos.collateral))
        });
        for (idx, lift, col) in order {
            let denom = base_denom.saturating_add(active_col);
            let with_lifts = split.pot.saturating_add(lifted_sum);
            if pro_rata_floor(with_lifts, col, denom) < lift {
                if let Some(slot) = active.get_mut(idx) {
                    *slot = false;
                }
                lifted_sum = lifted_sum.saturating_sub(lift);
                active_col = active_col.saturating_sub(u128::from(col));
            } else {
                break;
            }
        }
        let effective_lifted = lifted_sum;
        let denominator = base_denom.saturating_add(active_col);
        let with_lifts = split.pot.saturating_add(effective_lifted);
        let price = pot_price(with_lifts, denominator);
        // The first pass: what each long is owed. Nothing moves.
        let claims: Vec<LongClaim> = longs
            .iter()
            .zip(&active)
            .map(|((_, _, pos), &is_active)| {
                let share = pro_rata_floor(with_lifts, pos.collateral, denominator);
                if !is_active {
                    LongClaim {
                        share,
                        debt: pos.lifted_tao.min(share),
                        owed: 0,
                    }
                } else {
                    let debt = pos.lifted_tao.min(share);
                    LongClaim {
                        share,
                        debt,
                        owed: share.saturating_sub(debt),
                    }
                }
            })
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
                // The same factor for every long, rounded down. A product that does not
                // fit pays nothing: it cannot happen, the factor is below one.
                mul_div_floor(u128::from(claim.owed), u128::from(payable), owed_in_all)
                    .and_then(|scaled| u64::try_from(scaled).ok())
                    .unwrap_or(0)
            };
            let refund = pot.as_ref().map_or(0, |pot| Self::pay(pot, &who, due));
            done.long_shares = done.long_shares.saturating_add(claim.share);
            done.debts_deducted = done.debts_deducted.saturating_add(claim.debt);
            done.pot_taken = done.pot_taken.saturating_add(due);
            done.longs = done.longs.saturating_add(1);
            match side {
                Side::BuyLong => {
                    Self::reduce_buy_long_locked_collateral(netuid, &who, 0);
                    Self::retire_buy_long(netuid, &who, &pos);
                }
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
        crate::ShortCapPrincipalTotal::<T>::remove(netuid);
        crate::ShortLiftTotal::<T>::remove(netuid);
        crate::ShortClosedCountedThisBlock::<T>::remove(netuid);
        ShortSettlePrice::<T>::remove(netuid);
        ShortSettleAlpha::<T>::remove(netuid);
        crate::ShortSlowPrice::<T>::remove(netuid);
        LongLiftTotal::<T>::remove(netuid);
        LongCollateralTotal::<T>::remove(netuid);
        BlockStartPools::<T>::remove(netuid);
    }
}
