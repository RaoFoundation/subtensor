//! Shorts at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no short of the subnet
//! opens, closes or takes collateral, and its scheduled charges and expiries do not run: the
//! dissolution alone settles its shorts.
//!
//! The cleanup calls [`Pallet::settle_shorts_at_dissolution`] before the subnet's pot is
//! distributed, once per cleanup step until it reports that it is done. The first step reads
//! the subnet's moving price (`SubnetMovingPrice`, the price the deregistration ranking
//! reads) once and keeps it in the settlement record: `S_dereg`. It also takes the subnet's
//! debt index out of the per-block step and keeps its sums in the record, so every short
//! pays interest up to the first step and no further. Each step settles one batch of
//! shorts, each short in one visit:
//!
//! 1. its interest is accrued to the debt sums of the first step and burned;
//! 2. it owes `q * S_dereg`. Of what its custody holds, that much (or all of it, if it holds
//!    less) is paid onto the subnet account for the subnet's stakers;
//! 3. the rest of custody goes back to the holder;
//! 4. `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!    position is removed. The minted alpha stays where the sale put it: none is burned.
//!
//! A visit cannot fail. Every transfer is one of the operations of `custody`, which move what
//! the source holds and report the amount moved; the amounts paid are read from custody, not
//! from the position's books. A visit always removes its short, so a step starts at the first
//! short still stored and the walk needs no cursor: a short is settled exactly once.
//!
//! What the shorts paid is recorded in the settlement record and is not part of `SubnetTAO`.
//! `pallet_subtensor` pays it to the stakers by their alpha value alone, so the pot and the
//! owner refund are those of the same subnet with no lending.

use alloc::vec::Vec;
use frame_support::weights::WeightMeter;
use frame_system::pallet_prelude::BlockNumberFor;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DebtIndexes, DissolvingSubnets, Event, LendingParamsStore, Pallet, Positions,
    ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding, WeightInfo,
    math::value_floor,
    params::LendingParams,
    types::{Position, Settlement},
};

impl<T: Config> Pallet<T> {
    /// One step of the settlement of the shorts of `netuid` (see the module doc). Returns
    /// whether the settlement is done: `false` while shorts are left, and also when `meter`
    /// cannot take one visit, in which case nothing is read or written.
    ///
    /// The step takes the measured weight of the visits it made from `meter`
    /// (`WeightInfo::settle_on_dissolution`); the step's own reads and writes are part of
    /// that measurement.
    pub fn settle_shorts_at_dissolution(netuid: NetUid, meter: &mut WeightMeter) -> bool {
        let batch = Self::work_budgets().settlement_batch_size;
        let Some(budget) = (1..=batch).rev().find(|visits| {
            meter.can_consume(<T as Config>::WeightInfo::settle_on_dissolution(*visits))
        }) else {
            return false;
        };
        let lending = LendingParamsStore::<T>::get();
        let mut record = DissolvingSubnets::<T>::get(netuid).unwrap_or_else(|| {
            let now = frame_system::Pallet::<T>::block_number();
            Settlement {
                price: pallet_subtensor::Pallet::<T>::get_moving_alpha_price(netuid),
                at: now,
                sums: Self::close_debt_index(netuid, now, &lending),
                settled_tao: 0,
                done: false,
            }
        });
        let room = usize::try_from(budget).unwrap_or(usize::MAX);
        // One key past the batch tells whether this step ends the walk.
        let mut holders: Vec<T::AccountId> = if record.done {
            Vec::new()
        } else {
            Positions::<T>::iter_key_prefix(netuid)
                .take(room.saturating_add(1))
                .collect()
        };
        let ended = holders.len() <= room;
        holders.truncate(room);
        let mut visits = 0u32;
        for who in holders {
            visits = visits.saturating_add(1);
            if let Some(pos) = Positions::<T>::get(netuid, &who) {
                let paid = Self::settle_short(netuid, &who, pos, &record, &lending);
                record.settled_tao = record.settled_tao.saturating_add(paid);
            }
        }
        if ended {
            record.done = true;
        }
        DissolvingSubnets::<T>::insert(netuid, record);
        meter.consume(<T as Config>::WeightInfo::settle_on_dissolution(visits));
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

    /// Drops the lending records of a dissolved subnet once its cleanup has paid its stakers
    /// and its owner: the settlement record and the subnet's books. The residual alpha of its
    /// defaulted shorts stays in the pool's issuance, which the cleanup removes with the pool.
    pub(crate) fn drop_subnet_records(netuid: NetUid) {
        DissolvingSubnets::<T>::remove(netuid);
        DebtIndexes::<T>::remove(netuid);
        SyntheticOutstanding::<T>::remove(netuid);
        ResidualAlpha::<T>::remove(netuid);
        ShortProceedsTotal::<T>::remove(netuid);
    }
}
