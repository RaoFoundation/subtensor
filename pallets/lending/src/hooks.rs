//! What `pallet_subtensor` asks of lending (`pallet_subtensor::LendingInterface`): the re-key
//! of positions at a coldkey swap and the settlement of a dissolved subnet's positions.

use frame_support::{pallet_prelude::Weight, traits::Get, weights::WeightMeter};
use pallet_subtensor::LendingInterface;
use subtensor_runtime_common::{NetUid, TaoBalance};

use crate::{
    Config, DissolvingSubnets, Due, Event, Expiries, HolderPositions, LongPositions, Pallet,
    Positions, WeightInfo, types::Side,
};

impl<T: Config> Pallet<T> {
    /// The re-key of [`LendingInterface::on_coldkey_swap`]: every position of `old`, short or
    /// long, moves to `new`, with its scheduled charge and its expiry entry. Its TAO moves
    /// from the custody account derived from `old` to the one derived from `new`, so a
    /// position's custody is always the account its own key derives. The alpha of a long is
    /// its books and moves with them; collateral that goes back to stake later goes to the
    /// stake of `new` on the long's hotkey.
    ///
    /// It has no failure path: every step is a storage move decided from values already
    /// read, or a custody operation that cannot fail.
    ///
    /// `new` holds no position: the swap checked
    /// [`LendingInterface::coldkey_swap_destination_ok`] in this dispatch. So no key of `new`
    /// is taken and the whole list fits. If a caller skipped the check, nothing moves.
    ///
    /// Returns the weight of moving the positions it found (`Self::rekey_weight`); a swap
    /// that moves nothing is charged the measured admission check, which reads the same two
    /// lists.
    pub(crate) fn rekey_positions(old: &T::AccountId, new: &T::AccountId) -> Weight {
        let nothing_moved = <T as Config>::WeightInfo::coldkey_swap_destination_ok();
        if old == new {
            return nothing_moved;
        }
        let held = HolderPositions::<T>::get(old);
        if held.is_empty() {
            return nothing_moved;
        }
        if HolderPositions::<T>::decode_len(new).unwrap_or(0) != 0 {
            return nothing_moved;
        }
        let moved = u32::try_from(held.len()).unwrap_or(u32::MAX);
        for (side, netuid) in held.iter().copied() {
            let (charge_at, opened_at) = match side {
                Side::Short => {
                    let Some(mut pos) = Positions::<T>::take(netuid, old) else {
                        continue;
                    };
                    let from = Self::custody_of(old, netuid, pos.opened_at);
                    let to = Self::custody_of(new, netuid, pos.opened_at);
                    Self::sweep(&from, &to);
                    let written_off = Self::follow_custody(&mut pos, &to);
                    Self::lower_proceeds_total(netuid, written_off);
                    Positions::<T>::insert(netuid, new, pos);
                    (pos.charge_at, pos.opened_at)
                }
                Side::Long => {
                    let Some(mut pos) = LongPositions::<T>::take(netuid, old) else {
                        continue;
                    };
                    let from = Self::long_custody_of(old, netuid, pos.opened_at);
                    let to = Self::long_custody_of(new, netuid, pos.opened_at);
                    Self::sweep(&from, &to);
                    Self::follow_long_custody(&mut pos, &to);
                    let moved = (pos.charge_at, pos.opened_at);
                    LongPositions::<T>::insert(netuid, new, pos);
                    moved
                }
            };
            if Due::<T>::take(charge_at, (side, netuid, old.clone())).is_some() {
                Due::<T>::insert(charge_at, (side, netuid, new.clone()), ());
            }
            let opened = Self::block_key(opened_at);
            if Expiries::<T>::take((side, opened, netuid, old.clone())).is_some() {
                Expiries::<T>::insert((side, opened, netuid, new.clone()), ());
            }
            Self::deposit_event(Event::PositionRekeyed {
                old: old.clone(),
                new: new.clone(),
                netuid,
            });
        }
        HolderPositions::<T>::remove(old);
        HolderPositions::<T>::insert(new, held);
        Self::rekey_weight(moved)
    }

    /// The weight of the re-key of `moved` positions: the measured weight of that many
    /// shorts or that many longs, whichever is larger, so it covers any mix of the two.
    fn rekey_weight(moved: u32) -> Weight {
        <T as Config>::WeightInfo::rekey_positions(moved)
            .max(<T as Config>::WeightInfo::rekey_long_positions(moved))
    }
}

impl<T: Config> LendingInterface<T::AccountId> for Pallet<T> {
    fn coldkey_swap_destination_ok(old: &T::AccountId, new: &T::AccountId) -> bool {
        old == new
            || HolderPositions::<T>::decode_len(old).unwrap_or(0) == 0
            || HolderPositions::<T>::decode_len(new).unwrap_or(0) == 0
    }

    /// Both holders' position lists, as measured.
    fn coldkey_swap_admission_weight() -> Weight {
        <T as Config>::WeightInfo::coldkey_swap_destination_ok()
    }

    fn on_coldkey_swap(old: &T::AccountId, new: &T::AccountId) -> Weight {
        Self::rekey_positions(old, new)
    }

    /// The admission check and the measured re-key of the most positions the old key can
    /// hold, `MaxPositionsPerHolder`, all of the side that costs more to move.
    fn coldkey_swap_weight() -> Weight {
        Self::coldkey_swap_admission_weight()
            .saturating_add(Self::rekey_weight(T::MaxPositionsPerHolder::get()))
    }

    fn on_dissolve(netuid: NetUid, meter: &mut WeightMeter) -> bool {
        Self::settle_at_dissolution(netuid, meter)
    }

    fn dissolution_settled_tao(netuid: NetUid) -> TaoBalance {
        TaoBalance::from(DissolvingSubnets::<T>::get(netuid).map_or(0, |record| record.settled_tao))
    }

    /// One read: the settlement record of the subnet.
    fn dissolution_settled_tao_weight() -> Weight {
        T::DbWeight::get().reads(1)
    }

    fn on_dissolve_done(netuid: NetUid) {
        Self::drop_subnet_records(netuid);
    }
}
