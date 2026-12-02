//! Positions at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no position of the subnet
//! opens or closes, and its scheduled charges and expiries do not run: the dissolution alone
//! settles its positions.
//!
//! The cleanup calls [`Pallet::settle_at_dissolution`] before the subnet's pot is
//! distributed, once per cleanup step until it reports that it is done. The first step reads
//! the subnet's moving price (`SubnetMovingPrice`, the price the deregistration ranking
//! reads) once and keeps it in the settlement record: `S_dereg`, for shorts and longs alike.
//! It also takes the subnet's debt index out of the per-block step and keeps its sums in the
//! record, so every position pays interest up to the first step and no further. Each step
//! settles one batch of positions, the shorts first and then the longs, each position in one
//! visit.
//!
//! A short:
//!
//! 1. its interest is accrued to the debt sums of the first step and burned;
//! 2. it owes `q * S_dereg`. Of what its custody holds, that much (or all of it, if it holds
//!    less) is paid onto the subnet account for the subnet's stakers;
//! 3. the rest of custody goes back to the holder;
//! 4. `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!    position is removed. The minted alpha stays where the sale put it: none is burned.
//!
//! A long:
//!
//! 1. its collateral is worth `A * S_dereg`, paid once out of the subnet's pot
//!    (`SubnetTAO`), and at most what the pot still holds;
//! 2. its interest is accrued to the rate sums of the first step and paid out of that
//!    worth. No collateral is sold: the pool is being dissolved, so the interest is settled
//!    at the settlement price, not by a sale. The TAO of the interest leaves the pot and is
//!    burned, as the proceeds of an interest sale are. Interest above the worth of the
//!    collateral is unpaid;
//! 3. `V` is what is left of the worth. Of `V`, what the long owes (`D`, its lifted TAO
//!    plus unpaid interest), or all of `V` if it is less, stays on the subnet account for
//!    the subnet's stakers;
//! 4. the rest of `V` is paid to the holder;
//! 5. its lifted TAO leaves `LongLiftTotal` and the position is removed. Its collateral and
//!    its lifted alpha are on no stake: they are retired with the subnet's alpha and are not
//!    paid again.
//!
//! The pot is lowered by what the longs took when the walk ends, not visit by visit, so
//! every long's interest reads the same pool, whichever step reaches it.
//!
//! A visit cannot fail. Every transfer is one of the operations of `custody`, which move what
//! the source holds and report the amount moved; the amounts paid are read from custody and
//! from the pot, not from the position's books. A visit always removes its position, so a
//! step starts at the first position still stored and the walk needs no cursor: a position
//! is settled exactly once.
//!
//! What is set apart for the stakers is recorded in the settlement record and is not part of
//! `SubnetTAO`. `pallet_subtensor` pays it to the stakers by their alpha value alone. For a
//! subnet with shorts only, the pot and the owner refund are those of the same subnet with
//! no lending.

use alloc::vec::Vec;
use frame_support::weights::{Weight, WeightMeter};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::SubnetTAO;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    Config, DebtIndexes, DissolvingSubnets, Event, LendingParamsStore, LongLiftTotal,
    LongPositions, Pallet, Positions, ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding,
    WeightInfo,
    longs::LongOf,
    math::{alpha_for_tao, value_floor},
    params::LendingParams,
    types::{Position, Settlement},
};

impl<T: Config> Pallet<T> {
    /// The weight one settlement step of `visits` positions takes from the meter: the
    /// measured weight of that many shorts or that many longs, whichever is larger, so it
    /// covers any mix of the two.
    #[must_use]
    pub fn settlement_weight(visits: u32) -> Weight {
        <T as Config>::WeightInfo::settle_on_dissolution(visits).max(
            <T as Config>::WeightInfo::settle_longs_on_dissolution(visits),
        )
    }

    /// One step of the settlement of the positions of `netuid` (see the module doc). Returns
    /// whether the settlement is done: `false` while positions are left, and also when
    /// `meter` cannot take one visit, in which case nothing is read or written.
    ///
    /// The step takes the weight of the visits it made from `meter`
    /// ([`Self::settlement_weight`]); the step's own reads and writes are part of that
    /// measurement.
    pub fn settle_at_dissolution(netuid: NetUid, meter: &mut WeightMeter) -> bool {
        let batch = Self::work_budgets().settlement_batch_size;
        let Some(budget) = (1..=batch)
            .rev()
            .find(|visits| meter.can_consume(Self::settlement_weight(*visits)))
        else {
            return false;
        };
        let lending = LendingParamsStore::<T>::get();
        let mut record = DissolvingSubnets::<T>::get(netuid).unwrap_or_else(|| {
            let now = frame_system::Pallet::<T>::block_number();
            let index = Self::close_debt_index(netuid, now, &lending);
            Settlement {
                price: pallet_subtensor::Pallet::<T>::get_moving_alpha_price(netuid),
                at: now,
                sums: index.sums,
                rates: index.rates,
                settled_tao: 0,
                pot_taken: 0,
                done: false,
            }
        });
        let room = usize::try_from(budget).unwrap_or(usize::MAX);
        // One key past the batch tells whether this step ends the walk.
        let reach = room.saturating_add(1);
        let (mut shorts, mut longs): (Vec<T::AccountId>, Vec<T::AccountId>) = if record.done {
            (Vec::new(), Vec::new())
        } else {
            let shorts: Vec<_> = Positions::<T>::iter_key_prefix(netuid)
                .take(reach)
                .collect();
            let longs = LongPositions::<T>::iter_key_prefix(netuid)
                .take(reach.saturating_sub(shorts.len()))
                .collect();
            (shorts, longs)
        };
        let ended = shorts.len().saturating_add(longs.len()) <= room;
        shorts.truncate(room);
        longs.truncate(room.saturating_sub(shorts.len()));
        let mut visits = 0u32;
        for who in shorts {
            visits = visits.saturating_add(1);
            if let Some(pos) = Positions::<T>::get(netuid, &who) {
                let paid = Self::settle_short(netuid, &who, pos, &record, &lending);
                record.settled_tao = record.settled_tao.saturating_add(paid);
            }
        }
        for who in longs {
            visits = visits.saturating_add(1);
            if let Some(pos) = LongPositions::<T>::get(netuid, &who) {
                Self::settle_long(netuid, &who, pos, &mut record, &lending);
            }
        }
        if ended && !record.done {
            record.done = true;
            // What the longs took is no longer in the pot the cleanup distributes.
            pallet_subtensor::Pallet::<T>::decrease_provided_tao_reserve(
                netuid,
                TaoBalance::from(record.pot_taken),
            );
        }
        DissolvingSubnets::<T>::insert(netuid, record);
        meter.consume(Self::settlement_weight(visits));
        ended
    }

    /// Settles one short of a dissolved subnet and removes it. Returns the TAO it paid onto
    /// the subnet account.
    fn settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: Position<BlockNumberFor<T>>,
        record: &Settlement<BlockNumberFor<T>>,
        lending: &LendingParams,
    ) -> u64 {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        Self::settle_interest(netuid, who, &mut pos, &custody, &record.sums, lending);
        let owed = value_floor(pos.q, record.price);
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let (paid, refund) = Self::pay_out(&custody, pot.as_ref(), owed, who);
        Self::retire(netuid, who, &pos, 0);
        Self::deposit_event(Event::ShortSettledOnDissolution {
            who: who.clone(),
            netuid,
            price: record.price,
            paid,
            refund,
        });
        paid
    }

    /// Settles one long of a dissolved subnet and removes it. Its interest is burned out of
    /// the pot, what the long owed out of the worth of its collateral is added to
    /// `record.settled_tao`, and everything it took out of the pot to `record.pot_taken`.
    fn settle_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        record: &mut Settlement<BlockNumberFor<T>>,
        lending: &LendingParams,
    ) {
        // The rate of the last blocks, by the sale value on the pool as the walk found it.
        let sale = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(
            sale,
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        let due = pos.accrue_to(&record.rates, sale);
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        // What the pot can still pay out, leaving the subnet account alive.
        let movable = pot.as_ref().map_or(0, |pot| {
            pallet_subtensor::Pallet::<T>::get_keep_alive_balance(pot).to_u64()
        });
        let pot_left = SubnetTAO::<T>::get(netuid)
            .to_u64()
            .saturating_sub(record.pot_taken);
        let worth = value_floor(pos.collateral, record.price).min(pot_left);

        // The interest, out of the worth of the collateral at the settlement price.
        let interest = due.min(worth).min(movable);
        let burned = pot.as_ref().map_or(0, |pot| Self::burn(pot, interest));
        if burned > 0 {
            let alpha_sold = alpha_for_tao(burned, record.price)
                .map_or(pos.collateral, |alpha| alpha.min(pos.collateral));
            pos.collateral = pos.collateral.saturating_sub(alpha_sold);
            Self::deposit_event(Event::LongInterestCharged {
                who: who.clone(),
                netuid,
                burned,
                alpha_sold,
                rate_bps,
            });
        }
        let unpaid = due.saturating_sub(burned);

        // `V`: what is left of the worth. The long owes its lifted TAO and unpaid interest.
        let value = worth.saturating_sub(burned);
        let paid = pos.lifted_tao.saturating_add(unpaid).min(value);
        let (refund, left_pot) = pot.as_ref().map_or((0, 0), |pot| {
            let amount = value
                .saturating_sub(paid)
                .min(movable.saturating_sub(burned));
            (Self::pay(pot, who, amount), amount)
        });
        record.settled_tao = record.settled_tao.saturating_add(paid);
        record.pot_taken = record
            .pot_taken
            .saturating_add(burned)
            .saturating_add(paid)
            .saturating_add(left_pot);
        Self::retire_long(netuid, who, &pos);
        Self::deposit_event(Event::LongSettledOnDissolution {
            who: who.clone(),
            netuid,
            price: record.price,
            paid,
            refund,
        });
    }

    /// Drops the lending records of a dissolved subnet once its cleanup has paid its stakers
    /// and its owner: the settlement record and the subnet's books. The residual alpha of its
    /// defaulted shorts stays in the pool's issuance, which the cleanup removes with the pool.
    pub(crate) fn drop_subnet_records(netuid: NetUid) {
        DissolvingSubnets::<T>::remove(netuid);
        DebtIndexes::<T>::remove(netuid);
        SyntheticOutstanding::<T>::remove(netuid);
        ResidualAlpha::<T>::remove(netuid);
        ShortProceedsTotal::<T>::remove(netuid);
        LongLiftTotal::<T>::remove(netuid);
    }
}
