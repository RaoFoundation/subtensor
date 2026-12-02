//! Positions at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no position of the subnet
//! opens or closes, and its scheduled charges and expiries do not run: the dissolution alone
//! settles its positions.
//!
//! The settlement is atomic. The cleanup calls [`Pallet::settle_at_dissolution`] once,
//! before it counts the subnet's alpha and before it pays any of the subnet's pot. That one
//! call, in one block, settles every short, settles every long, pays every staker of the
//! subnet its share of what the positions owed the stakers, and drops the subnet's lending
//! records. Nothing is left for a later block: there is no batch, no cursor, no record of
//! progress and no share that waits. The call returns the weight of all that work, which
//! grows with the positions and the stakers of the subnet, and the cleanup charges it in
//! full.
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
//!      holds less) is paid onto the subnet account for the subnet's stakers;
//!    - the rest of custody goes back to the holder;
//!    - `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!      position is removed. The minted alpha stays where the sale put it: none is burned.
//! 3. The subnet's stakers are listed with the alpha value the cleanup counts for each
//!    (`pallet_subtensor::Pallet::lending_dissolution_stakers`).
//! 4. Every long is settled. The collateral of a long is ordinary alpha in the split of the
//!    pot: it gets the share any staked alpha gets. The pot `P` is `SubnetTAO`, and it is
//!    split over `N`: the alpha value of the stakers and of the protocol, as the cleanup
//!    counts it, plus the collateral of the subnet's longs (`LongCollateralTotal`).
//!    - its share is `floor(P * A / N)`: what the same alpha would get as stake;
//!    - its interest is accrued to the rate sums and paid out of that share. No collateral
//!      is sold: the pool is being dissolved. The TAO of the interest leaves the pot and is
//!      burned, as the proceeds of an interest sale are. Interest above the share is
//!      unpaid;
//!    - `V` is what is left of the share. Of `V`, what the long owes (`D`, its lifted TAO
//!      plus unpaid interest), or all of `V` if it is less, stays on the subnet account
//!      for the subnet's stakers;
//!    - the rest of `V`, `max(0, V - D)`, is paid to the holder;
//!    - its lifted TAO leaves `LongLiftTotal`, its collateral leaves `LongCollateralTotal`
//!      and the position is removed. Its collateral and its lifted alpha are on no stake:
//!      they are retired with the subnet's alpha. The lifted alpha gets no share.
//!
//!    The pot is then lowered by the shares of the longs. The cleanup's own staker walk
//!    later splits the rest of the pot over the alpha it counts, which is the same TAO per
//!    alpha the collateral of the longs got, or a little more: the shares of the longs are
//!    rounded down.
//! 5. What the shorts paid and what the longs owed is paid to the stakers, by their alpha
//!    value, one transfer per staking coldkey.
//! 6. The subnet's lending records are dropped.
//!
//! Nothing here can fail. Every transfer is one of the operations of `custody`, which move
//! what the source holds and report the amount moved; the amounts paid are read from custody
//! and from the pot, not from the position's books. A share below the existential deposit
//! to an account that does not exist is burned, as any dust is.
//!
//! A subnet with no position costs a few reads and writes: nothing is walked.

use alloc::vec::Vec;
use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{SubnetTAO, staking::lending::DissolutionStakers};
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    Config, DebtIndexes, Event, LendingParamsStore, LongCollateralTotal, LongLiftTotal,
    LongPositions, Pallet, Positions, ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding,
    WeightInfo,
    longs::LongOf,
    math::{
        DebtSums, Price, RateSums, alpha_for_tao, mul_div_floor, pot_price, pro_rata_floor,
        saturate_u64, value_floor,
    },
    params::LendingParams,
    types::Position,
};

/// The split of a dissolved subnet's pot that its longs are settled on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PotSplit {
    /// The pot: `SubnetTAO` before any long took its share, in rao.
    pub pot: u64,
    /// The alpha the pot is split over, in rao: the alpha value of the subnet's stakers and
    /// of the protocol, as the cleanup counts it, plus the collateral of the subnet's
    /// longs. The collateral of a long gets the share any staked alpha gets.
    pub alpha: u128,
}

/// What the settlement of a dissolved subnet did. Its weight follows the counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Dissolved {
    /// Shorts settled.
    pub shorts: u32,
    /// Longs settled.
    pub longs: u32,
    /// Staking coldkeys paid a share of what the positions owed the stakers.
    pub stakers: u32,
    /// Stake rows of this subnet the staker walk read. The weight counts each as a staker
    /// that is paid: a coldkey with stake on several hotkeys has several rows and one
    /// payment.
    pub stake_rows: u64,
    /// Other storage rows the staker walk read: every hotkey total of the chain, and the
    /// stake rows of other subnets under the hotkeys of this subnet.
    pub other_rows: u64,
    /// TAO the positions set apart for the stakers, in rao: what the shorts paid and what
    /// the longs owed out of their shares of the pot.
    pub owed_to_stakers: u64,
    /// TAO of that the stakers received, in rao. The rest could not be paid: a share below
    /// the existential deposit of an account that does not exist is burned, as any dust
    /// is, and TAO the subnet account does not hold above its pot is not paid.
    pub paid_to_stakers: u64,
    /// TAO the longs took out of the pot, in rao: their shares.
    pub pot_taken: u64,
}

impl<T: Config> Pallet<T> {
    /// The weight of a settlement that did `done`: the measured weight of that many shorts,
    /// that many longs and that many stake rows (each as a staker that is paid), one read
    /// for every other row the staker walk read, and the reads and writes of a settlement
    /// with nothing to settle. A part with a count of zero adds nothing.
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
            .saturating_add(part(
                u32::try_from(done.stake_rows).unwrap_or(u32::MAX),
                <T as Config>::WeightInfo::pay_stakers_on_dissolution,
            ))
            .saturating_add(T::DbWeight::get().reads(done.other_rows))
    }

    /// The whole settlement of the positions of the dissolved subnet `netuid`, in this one
    /// call (see the module doc). Returns the weight it used.
    pub fn settle_at_dissolution(netuid: NetUid) -> Weight {
        Self::dissolution_weight(&Self::dissolve_positions(netuid))
    }

    /// [`Self::settle_at_dissolution`], returning what it did.
    pub fn dissolve_positions(netuid: NetUid) -> Dissolved {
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
                done.owed_to_stakers = done.owed_to_stakers.saturating_add(paid);
                done.shorts = done.shorts.saturating_add(1);
            }
        }

        // The stakers are needed for the share of a long and to pay what the positions
        // owed them. A subnet whose shorts paid nothing and that has no long needs neither.
        if longs.is_empty() && done.owed_to_stakers == 0 {
            Self::drop_subnet_records(netuid);
            return done;
        }
        let stakers = pallet_subtensor::Pallet::<T>::lending_dissolution_stakers(netuid);
        done.stake_rows = stakers.stake_rows;
        done.other_rows = stakers.other_rows;

        if !longs.is_empty() {
            let split = PotSplit {
                pot: SubnetTAO::<T>::get(netuid).to_u64(),
                alpha: stakers
                    .staked
                    .saturating_add(stakers.protocol)
                    .saturating_add(u128::from(LongCollateralTotal::<T>::get(netuid))),
            };
            for who in longs {
                if let Some(pos) = LongPositions::<T>::get(netuid, &who) {
                    Self::settle_long(netuid, &who, pos, &split, &index.rates, &mut done, &lending);
                    done.longs = done.longs.saturating_add(1);
                }
            }
            // The shares of the longs are no longer in the pot the cleanup distributes.
            pallet_subtensor::Pallet::<T>::decrease_provided_tao_reserve(
                netuid,
                TaoBalance::from(done.pot_taken),
            );
        }

        Self::pay_stakers(netuid, &stakers, &mut done);
        Self::drop_subnet_records(netuid);
        done
    }

    /// Settles one short of a dissolved subnet and removes it. Returns the TAO it paid onto
    /// the subnet account.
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
    /// of the pot under `split`. The interest is burned out of that share, what the long
    /// owed out of the rest is added to `done.owed_to_stakers`, and the whole share to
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
        // What the pot can still pay out, leaving the subnet account alive.
        let movable = pot.as_ref().map_or(0, |pot| {
            pallet_subtensor::Pallet::<T>::get_keep_alive_balance(pot).to_u64()
        });
        // The share of the collateral: what the same alpha gets as stake, rounded down.
        let share = pro_rata_floor(split.pot, pos.collateral, split.alpha)
            .min(split.pot.saturating_sub(done.pot_taken));
        let price = pot_price(split.pot, split.alpha);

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

        // `V`: what is left of the share. The long owes its lifted TAO and unpaid interest;
        // that part stays on the subnet account for the stakers. The holder gets the rest.
        let value = share.saturating_sub(burned);
        let paid = pos.lifted_tao.saturating_add(unpaid).min(value);
        let (refund, left_pot) = pot.as_ref().map_or((0, 0), |pot| {
            let amount = value
                .saturating_sub(paid)
                .min(movable.saturating_sub(burned));
            (Self::pay(pot, who, amount), amount)
        });
        done.owed_to_stakers = done.owed_to_stakers.saturating_add(paid);
        done.pot_taken = done
            .pot_taken
            .saturating_add(burned)
            .saturating_add(paid)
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

    /// Pays `done.owed_to_stakers` from the subnet account to the stakers of `netuid`, by
    /// their alpha value: one transfer per staking coldkey. The shares are the steps of
    /// `floor(owed * walked / staked)` over the walk, so they add up to exactly what is
    /// owed. A subnet with no staker pays nobody: the TAO stays on the subnet account and
    /// is recycled with it.
    ///
    /// The payment never takes the TAO that backs the pot the cleanup distributes: it is
    /// at most what the subnet account holds above `SubnetTAO`, and it leaves the account
    /// alive.
    pub(crate) fn pay_stakers(
        netuid: NetUid,
        stakers: &DissolutionStakers<T::AccountId>,
        done: &mut Dissolved,
    ) {
        if done.owed_to_stakers == 0 || stakers.staked == 0 {
            return;
        }
        let Some(pot) = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid) else {
            return;
        };
        // What the account holds above the pot, and above what keeps it alive.
        let free = Self::balance(&pot)
            .saturating_sub(SubnetTAO::<T>::get(netuid).to_u64())
            .min(pallet_subtensor::Pallet::<T>::get_keep_alive_balance(&pot).to_u64());
        let owed = done.owed_to_stakers.min(free);
        if owed == 0 {
            return;
        }
        let upto = |walked: u128| {
            saturate_u64(mul_div_floor(u128::from(owed), walked, stakers.staked)).min(owed)
        };
        let mut walked = 0u128;
        let mut paid_upto = 0u64;
        for (coldkey, value) in &stakers.values {
            walked = walked.saturating_add(*value);
            let next = upto(walked);
            let share = next.saturating_sub(paid_upto);
            paid_upto = next;
            if share == 0 {
                continue;
            }
            done.stakers = done.stakers.saturating_add(1);
            done.paid_to_stakers = done
                .paid_to_stakers
                .saturating_add(Self::pay(&pot, coldkey, share));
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
        LongLiftTotal::<T>::remove(netuid);
        LongCollateralTotal::<T>::remove(netuid);
    }
}
