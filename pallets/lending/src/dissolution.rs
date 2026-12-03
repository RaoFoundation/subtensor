//! Positions at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no position of the subnet
//! opens or closes, and its scheduled charges and expiries do not run: the dissolution alone
//! settles its positions.
//!
//! The settlement is atomic. The cleanup calls [`Pallet::settle_at_dissolution`] once, when
//! it has counted the subnet's alpha and before it pays any of the subnet's pot. That one
//! call, in one block, settles every short and every long and drops the subnet's lending
//! records. Nothing is left for a later block: there is no batch, no cursor, no record of
//! progress and no share that waits. The call walks no staker and pays no staker. What the
//! positions owe goes into the pot (`SubnetTAO`), and the cleanup's own staker walk pays it
//! with the rest of the pot, by its own rules: every staker by its alpha, and the
//! protocol's alpha its usual share. The call returns the weight of its work, which grows
//! with the positions of the subnet, and the cleanup charges it in full.
//!
//! The order within the call:
//!
//! 1. The subnet's debt index is taken out of the per-block step: every position pays
//!    interest up to this block and no further. The subnet's moving price
//!    (`SubnetMovingPrice`, the price the deregistration ranking reads) is read once:
//!    `S_dereg`.
//! 2. Every short is settled at `S_dereg`:
//!    - its interest is accrued to the debt sums and burned;
//!    - it owes `q * S_dereg`. Of what its custody holds, that much (or all of it, if it
//!      holds less) is paid onto the subnet account and into the pot;
//!    - the rest of custody goes back to the holder;
//!    - `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!      position is removed. The minted alpha stays where the sale put it: none is burned.
//! 3. Every long is settled. The collateral of a long is ordinary alpha in the split of the
//!    pot: it gets the share any staked alpha gets, of the pot as it is with the lifted TAO
//!    of the longs in it. The pot `P` is `SubnetTAO`, with what the shorts paid in it. The
//!    lifted TAO of the subnet's longs, `LongLiftTotal`, is counted with it: the longs
//!    took that TAO out of the pool and hold it. `P + LongLiftTotal` is split over `N`:
//!    the alpha the cleanup counted (the alpha value of the stakers and of the protocol),
//!    plus the collateral of the subnet's longs (`LongCollateralTotal`).
//!    - its share is `floor((P + LongLiftTotal) * A / N)`: what the same alpha would get as
//!      stake if the lifted TAO were in the pot;
//!    - its interest is accrued to the rate sums and paid out of that share. No collateral
//!      is sold: the pool is being dissolved. The TAO of the interest leaves the pot and is
//!      burned, as the proceeds of an interest sale are. Interest above the share is
//!      unpaid;
//!    - `V` is what is left of the share. What the long owes (`D`, its lifted TAO plus
//!      unpaid interest), or all of `V` if it is less, is deducted from it: the holder has
//!      that TAO already, and the part of the pot it stands for stays with the stakers;
//!    - the rest of `V`, `max(0, V - D)`, is paid to the holder out of the pot;
//!    - its lifted TAO leaves `LongLiftTotal`, its collateral leaves `LongCollateralTotal`
//!      and the position is removed. Its collateral and its lifted alpha are on no stake:
//!      they are retired with the subnet's alpha. The lifted alpha gets no share.
//!
//!    The pot is then lowered by what left it: the interest burned and the holders'
//!    payments. The cleanup's staker walk splits the rest over the alpha it counted. A
//!    long whose share covers its debt leaves the stakers what they would get with the
//!    lift in the pot and the collateral staked. A long whose share is below its debt gets
//!    nothing, and the stakers take the gap.
//!
//!    The lifted TAO is counted in the split and is not in the pot. So when a long's share
//!    is below its debt, the payments of the other longs can add up to more than the pot
//!    holds. Each payment is at most what the pot still holds: the longs are paid in the
//!    order the settlement reads them, and a later one gets what is left.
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
    Config, DebtIndexes, Event, LendingParamsStore, LongCollateralTotal, LongLiftTotal,
    LongPositions, Pallet, Positions, ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding,
    WeightInfo,
    longs::LongOf,
    math::{DebtSums, Price, RateSums, alpha_for_tao, pot_price, pro_rata_floor, value_floor},
    params::LendingParams,
    types::Position,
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
    /// The alpha the pot is split over, in rao: the alpha the cleanup counted (the alpha
    /// value of the subnet's stakers and of the protocol), plus the collateral of the
    /// subnet's longs. The collateral of a long gets the share any staked alpha gets.
    pub alpha: u128,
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
    /// TAO of those shares that left the pot, in rao: the interest that was burned and
    /// what the holders were paid.
    pub pot_taken: u64,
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
        // Two empty prefixes read, six books removed.
        T::DbWeight::get()
            .reads_writes(2, 6)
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
    /// subnet and splits its pot over. Returns the weight the call used.
    pub fn settle_at_dissolution(netuid: NetUid, counted_alpha: u128) -> Weight {
        Self::dissolution_weight(&Self::dissolve_positions(netuid, counted_alpha))
    }

    /// [`Self::settle_at_dissolution`], returning what it did.
    pub fn dissolve_positions(netuid: NetUid, counted_alpha: u128) -> Dissolved {
        let mut done = Dissolved::default();
        let shorts: Vec<T::AccountId> = Positions::<T>::iter_key_prefix(netuid).collect();
        let longs: Vec<T::AccountId> = LongPositions::<T>::iter_key_prefix(netuid).collect();
        if shorts.is_empty() && longs.is_empty() {
            Self::drop_subnet_records(netuid);
            return done;
        }
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        // No interest accrues on the subnet after these sums.
        let index = Self::close_debt_index(netuid, now, &lending);
        let price = pallet_subtensor::Pallet::<T>::get_moving_alpha_price(netuid);

        for who in shorts {
            if let Some(pos) = Positions::<T>::get(netuid, &who) {
                let paid = Self::settle_short(netuid, &who, pos, price, &index.sums, &lending);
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
            let split = PotSplit {
                pot: SubnetTAO::<T>::get(netuid).to_u64(),
                lifted: LongLiftTotal::<T>::get(netuid),
                alpha: counted_alpha
                    .saturating_add(u128::from(LongCollateralTotal::<T>::get(netuid))),
            };
            for who in longs {
                if let Some(pos) = LongPositions::<T>::get(netuid, &who) {
                    Self::settle_long(netuid, &who, pos, &split, &index.rates, &mut done, &lending);
                    done.longs = done.longs.saturating_add(1);
                }
            }
            // What the longs burned and what their holders were paid is no longer in the
            // pot the cleanup distributes.
            pallet_subtensor::Pallet::<T>::decrease_provided_tao_reserve(
                netuid,
                TaoBalance::from(done.pot_taken),
            );
        }

        Self::drop_subnet_records(netuid);
        done
    }

    /// Settles one short of a dissolved subnet and removes it. Returns the TAO it paid onto
    /// the subnet account, for the pot.
    fn settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: Position<BlockNumberFor<T>>,
        price: Price,
        sums: &DebtSums,
        lending: &LendingParams,
    ) -> u64 {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        Self::settle_interest(netuid, who, &mut pos, &custody, sums, lending);
        let owed = value_floor(pos.q, price);
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let (paid, refund) = Self::pay_out(&custody, pot.as_ref(), owed, who);
        Self::retire(netuid, who, &pos, 0);
        Self::deposit_event(Event::ShortSettledOnDissolution {
            who: who.clone(),
            netuid,
            price,
            paid,
            refund,
        });
        paid
    }

    /// Settles one long of a dissolved subnet and removes it. Its collateral gets its share
    /// under `split`, of the pot with the lifted TAO of the longs counted in it. The
    /// interest is burned out of that share, what the long owes is deducted from the rest,
    /// and the holder is paid what is left, out of the pot. What left the pot is added to
    /// `done.pot_taken`.
    fn settle_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        split: &PotSplit,
        rates: &RateSums,
        done: &mut Dissolved,
        lending: &LendingParams,
    ) {
        // The rate of the last blocks, by the sale value on the pool as the settlement
        // found it: the settlement does not trade.
        let sale = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(
            sale,
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        let due = pos.accrue_to(rates, sale);
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        // What can still leave the pot: what it holds after the longs settled before this
        // one, and no more than the subnet account can pay and stay alive.
        let movable = pot
            .as_ref()
            .map_or(0, |pot| {
                pallet_subtensor::Pallet::<T>::get_keep_alive_balance(pot).to_u64()
            })
            .min(split.pot.saturating_sub(done.pot_taken));
        // The share of the collateral: what the same alpha gets as stake of the pot with
        // the lifted TAO in it, rounded down.
        let share = pro_rata_floor(split.with_lifts(), pos.collateral, split.alpha);
        done.long_shares = done.long_shares.saturating_add(share);
        let price = pot_price(split.with_lifts(), split.alpha);

        // The interest, out of the share.
        let interest = due.min(share).min(movable);
        let burned = pot.as_ref().map_or(0, |pot| Self::burn(pot, interest));
        if burned > 0 {
            // The collateral that amount of the share stands for.
            let alpha_sold = alpha_for_tao(burned, price)
                .map_or(pos.collateral, |alpha| alpha.min(pos.collateral));
            pos.collateral = pos.collateral.saturating_sub(alpha_sold);
            Self::lower_collateral_total(netuid, alpha_sold);
            Self::deposit_event(Event::LongInterestCharged {
                who: who.clone(),
                netuid,
                burned,
                alpha_sold,
                rate_bps,
            });
        }
        let unpaid = due.saturating_sub(burned);

        // `V`: what is left of the share. The long owes its lifted TAO and unpaid interest:
        // the holder has that TAO, so it is deducted. The holder gets the rest.
        let value = share.saturating_sub(burned);
        let paid = pos.lifted_tao.saturating_add(unpaid).min(value);
        let (refund, left_pot) = pot.as_ref().map_or((0, 0), |pot| {
            let amount = value
                .saturating_sub(paid)
                .min(movable.saturating_sub(burned));
            (Self::pay(pot, who, amount), amount)
        });
        done.debts_deducted = done.debts_deducted.saturating_add(paid);
        done.pot_taken = done
            .pot_taken
            .saturating_add(burned)
            .saturating_add(left_pot);
        Self::retire_long(netuid, who, &pos);
        Self::deposit_event(Event::LongSettledOnDissolution {
            who: who.clone(),
            netuid,
            price,
            paid,
            refund,
        });
    }

    /// Drops the lending books of a dissolved subnet once its positions are settled. The
    /// residual alpha of its defaulted shorts stays in the pool's issuance, which the
    /// cleanup removes with the pool.
    pub(crate) fn drop_subnet_records(netuid: NetUid) {
        DebtIndexes::<T>::remove(netuid);
        SyntheticOutstanding::<T>::remove(netuid);
        ResidualAlpha::<T>::remove(netuid);
        ShortProceedsTotal::<T>::remove(netuid);
        LongLiftTotal::<T>::remove(netuid);
        LongCollateralTotal::<T>::remove(netuid);
    }
}
