//! Shorts at subnet dissolution (SPEC 1.8 and 7.4 phase E, I8).
//!
//! `pallet_subtensor` flags a subnet for dissolution once
//! ([`crate::hooks::LendingInterface::on_dissolve_flag`]). From the flag until the subnet's record is dropped (`on_dissolve_done`) no short of the
//! subnet opens, grows, closes or takes collateral (`positions::ensure_not_dissolving`), and
//! its scheduled charges do not run (`interest`): the dissolution alone settles the shorts.
//!
//! The cleanup then calls [`crate::hooks::LendingInterface::on_dissolve`] before the pot is
//! distributed to stakers, once per cleanup step until it reports that it is done. The first
//! step reads the subnet's slow price `S` once and keeps it ([`Settlement::price`]); the flag
//! took the subnet out of the per-block update, so it is `S` at the deregistration. The steps
//! together settle every short of the subnet, each short in one visit:
//!
//! 1. its interest is accrued to the block of the first step at its rate and recycled, as
//!    every interest charge is;
//! 2. it pays `max(S, floor)` per alpha it owes, `floor` being the price it stored at its mints
//!    (`positions::mint_floor`), out of its collateral and proceeds `C + P`, in two parts
//!    (`math::dereg::settle_short`): the market part `q * S` goes into the subnet pot for the
//!    stakers, and the excess `q * (max(S, floor) - S)` is recycled. A short that holds less
//!    than both pays the market part first and the excess from what is left;
//! 3. the rest of its custody, the deposit included, goes back to the holder. The minted alpha
//!    `q` leaves `SyntheticOutstanding` and stays in the pool, so no alpha is minted or burned
//!    (SPEC I2, I7).
//!
//! The walk. The shorts are read off the per-subnet index `PositionsByNetuid`, prefix
//! `(netuid, Short)`, so a step reads that subnet's shorts and no other position. A step visits
//! at most [`MAX_SETTLEMENTS_PER_BLOCK`] shorts and at most what its `WeightMeter` affords at the
//! measured weight of a visit (`WeightInfo::on_dissolve`); the stage, the block of the accrual,
//! the price and the cursor are kept in `DissolutionSettlements` ([`Settlement`]) for the next
//! step. The walk settles every short, then the later steps try again the shorts that failed.
//!
//! Failures. Every visited short ends settled (`ShortSettledOnDissolution`, the position gone) or
//! failed: `ShortSettlementFailed` with the error, the short as it was (the visit runs in a
//! storage layer) and an entry in `SettlementRetry`. Once the walk has ended, each later step
//! tries the queued shorts again, one attempt per short per step, and reports each that fails
//! again. The settlement is done, and the cleanup goes on to pay the pot, only when the queue is
//! empty. Terminal case: a short whose settlement can never succeed (its custody no longer holds
//! what the position records, or the pool or the holder cannot be credited) is reported on every
//! step and holds the subnet's cleanup at the lending phase, with its custody untouched, until
//! the cause is removed. It is never dropped and never settled twice; the pot of the subnet is
//! not paid without it (SPEC I8).
//!
//! The way out. The cleanup works on one subnet at a time, so a short held this way also holds
//! every subnet queued behind its own. Root ends that with `force_settle_short(netuid, who,
//! write_off)`, for one short that is queued in `SettlementRetry`:
//!
//! 1. it runs the settlement of that short, the same one the retry pass runs, in the call, so
//!    that it lands as soon as the cause is removed and its error is returned to the caller if
//!    it is not (`ShortSettlementForced`);
//! 2. only with `write_off`, and only if (1) failed: the short is removed without that
//!    settlement ([`Pallet::write_off_short`], `ShortSettlementWrittenOff`). Each of the three
//!    payments (pot, recycle, holder, in that order) is made if it can be and for at most what
//!    custody holds; what cannot move stays in the custody account.
//!
//! Both add what the short paid the pot to [`Dissolving::settled_tao`] and take the short out of
//! the queue and the index, so the next cleanup step finds the queue without it and the cleanup
//! of this subnet and of the ones behind it goes on. A short is still settled at most once: the
//! call needs the queue entry, which goes with the position.
//!
//! The market parts are recorded in [`Dissolving::settled_tao`]. `pallet_subtensor` pays that to
//! the stakers and takes it out of the pool reserve before the owner refund reads the pot, so
//! the refund is computed as it is for the same subnet with no lending (see the subtensor
//! side). The recycled excess never enters the pot.
//!
//! Longs are not settled here; see the TODO on `on_dissolve` in `hooks`.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    weights::{Weight, WeightMeter},
};
use frame_system::pallet_prelude::BlockNumberFor;
use scale_info::TypeInfo;
use sp_runtime::DispatchError;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DissolutionSettlements, DissolvingSubnets, Error, Event, LendingParamsStore,
    LendingPoolInterface, Pallet, Positions, PositionsByNetuid, ResidualAlpha, SettlementRetry,
    SyntheticOutstanding, WeightInfo,
    math::{
        default::Launch,
        dereg::{ShortSettlement, settle_short},
        fixed::Price,
        rate::RateCurve,
    },
    types::{Leg, Position, PositionId, Side},
};

/// The most shorts one step of a subnet's dissolution settlement visits (one call of
/// `on_dissolve`, so one block of the cleanup). A visit accrues a short, settles it, or tries a
/// failed one again. `WeightInfo::on_dissolve` is measured up to this many visits, each of them
/// the costliest kind (an accrual and a settlement), and a step takes fewer when its meter
/// affords fewer. A larger book is settled over several steps.
pub const MAX_SETTLEMENTS_PER_BLOCK: u32 = 64;

/// The lending record of a subnet being dissolved, kept until the owner refund has read it.
#[freeze_struct("bc9332ddadf6c06")]
#[derive(
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct Dissolving {
    /// The lending alpha of the subnet at the flag (`SyntheticOutstanding` plus
    /// `ResidualAlpha`). Frozen until the refund, so the legacy owner-cut deduction reads the
    /// same value as it does for the subnet with no lending, whose issuance it was taken from.
    pub lending_alpha: u64,
    /// TAO the shorts settled into the pot, in rao: the market parts `q * S` they paid. Paid to
    /// the stakers, not the refund.
    pub settled_tao: u64,
}

/// Where the settlement of a dissolving subnet's shorts stands (see the module doc).
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub enum SettlementStage {
    /// Walking the subnet's shorts and settling each.
    Settling,
    /// The walk has ended; trying again the shorts queued in `SettlementRetry`.
    Retrying,
    /// Every short of the subnet is settled.
    Done,
}

/// The progress of the settlement of one dissolving subnet's shorts, kept between cleanup steps.
#[freeze_struct("14c7cbc001580f75")]
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub struct Settlement<AccountId, BlockNumber> {
    /// The stage the next step resumes in.
    pub stage: SettlementStage,
    /// The block of the first step: every short's interest is accrued to it, whichever step
    /// reaches the short.
    pub at: BlockNumber,
    /// The subnet's slow price `S` at the first step: every short pays the stakers at it.
    pub price: Price,
    /// The last holder the walk of the current stage visited; the next step resumes after its
    /// key. `None` at the start of a stage.
    pub cursor: Option<AccountId>,
}

/// What one settlement step may still do and what it has done.
struct Step {
    /// Visits the meter and [`MAX_SETTLEMENTS_PER_BLOCK`] allow in this step.
    budget: u32,
    /// Visits made.
    visits: u32,
    /// TAO the shorts settled in this step paid into the pot, in rao: their market parts.
    paid: u64,
}

impl Step {
    /// Visits left in this step.
    fn room(&self) -> usize {
        usize::try_from(self.budget.saturating_sub(self.visits)).unwrap_or(usize::MAX)
    }
}

/// What a settlement step reads once for every short it visits.
struct Terms<BlockNumber> {
    /// The block the shorts are accrued to.
    at: BlockNumber,
    /// The slow price of the subnet at the first step.
    price: Price,
    /// The subnet's rate curve.
    curve: RateCurve,
}

impl<T: Config> Pallet<T> {
    /// The lending alpha of `netuid` as it stands: the open shorts' `q` and the defaulted shorts'
    /// residual alpha.
    #[must_use]
    pub(crate) fn live_lending_alpha(netuid: NetUid) -> u64 {
        SyntheticOutstanding::<T>::get(netuid).saturating_add(ResidualAlpha::<T>::get(netuid))
    }

    /// Credits `amount` TAO from `from` to the subnet's pool reserve while the subnet is being
    /// dissolved: the TAO joins `SubnetTAO` and not `TotalStake`, which the flag already took the
    /// pool out of. Refuses a pool that credited any other amount.
    pub(crate) fn credit_dissolving(
        netuid: NetUid,
        from: &T::AccountId,
        amount: u64,
    ) -> DispatchResult {
        let moved = T::Pool::credit_dissolving_tao(netuid, from, amount)?;
        ensure!(moved == amount, Error::<T>::QuoteMismatch);
        Ok(())
    }

    /// The flag of `do_dissolve_network` (see the module doc). Records the subnet's lending
    /// alpha, for a subnet with no lending too: the record is what closes the subnet to the
    /// short calls until `on_dissolve_done` drops it.
    ///
    /// The write is deliberately not limited to subnets that have positions or residual alpha.
    /// A subnet with neither can still be opened on, and `positions::ensure_not_dissolving`
    /// (`DissolutionInProgress`) reads this record and nothing else. Without it, the only thing
    /// between the flag and a new short on the dissolving subnet would be the emission-set gate
    /// of the pool adapter, which is another pallet's rule and is not a statement about
    /// dissolution; a short opened there would be minted after `lending_alpha` was taken and
    /// after the pool left `TotalStake`. The first settlement step writes the record anyway, so
    /// skipping it here would save one write per dissolution and no storage.
    pub fn record_dissolve_flag(netuid: NetUid) {
        DissolvingSubnets::<T>::insert(
            netuid,
            Dissolving {
                lending_alpha: Self::live_lending_alpha(netuid),
                settled_tao: 0,
            },
        );
    }

    /// What the settlement of `netuid` reads once for every short it visits.
    fn settlement_terms(
        netuid: NetUid,
        progress: &Settlement<T::AccountId, BlockNumberFor<T>>,
    ) -> Terms<BlockNumberFor<T>> {
        Terms {
            at: progress.at,
            price: progress.price,
            curve: Self::rate_curve(netuid, &LendingParamsStore::<T>::get()),
        }
    }

    /// The most visits a settlement step may make on `meter`: the largest count up to
    /// [`MAX_SETTLEMENTS_PER_BLOCK`] whose measured weight the meter can take, or `None` when it
    /// cannot take one visit.
    fn settlement_budget(meter: &WeightMeter) -> Option<u32> {
        (1..=MAX_SETTLEMENTS_PER_BLOCK)
            .rev()
            .find(|visits| meter.can_consume(T::WeightInfo::on_dissolve(*visits)))
    }

    /// One step of the settlement of the shorts of `netuid` (see the module doc). Returns whether
    /// the settlement is done: `false` while shorts are left to walk or to try again, and also
    /// when `meter` cannot take one visit, in which case nothing is read or written.
    ///
    /// The step takes the measured weight of the visits it made from `meter`
    /// (`WeightInfo::on_dissolve`, at least one visit: the step's own reads and writes are part
    /// of that measurement).
    pub fn settle_shorts_at_dissolution(netuid: NetUid, meter: &mut WeightMeter) -> bool {
        let Some(budget) = Self::settlement_budget(meter) else {
            return false;
        };
        let now = frame_system::Pallet::<T>::block_number();
        let mut progress = DissolutionSettlements::<T>::get(netuid).unwrap_or_else(|| Settlement {
            stage: SettlementStage::Settling,
            at: now,
            price: T::Pool::slow_price(netuid),
            cursor: None,
        });
        if progress.stage == SettlementStage::Done {
            meter.consume(T::WeightInfo::on_dissolve(1));
            return true;
        }
        // The frozen value: the flag's, or the subnet's as it stands if the flag never ran.
        let mut record = DissolvingSubnets::<T>::get(netuid).unwrap_or_else(|| Dissolving {
            lending_alpha: Self::live_lending_alpha(netuid),
            settled_tao: 0,
        });
        let terms = Self::settlement_terms(netuid, &progress);
        let mut step = Step {
            budget,
            visits: 0,
            paid: 0,
        };

        if progress.stage == SettlementStage::Settling {
            Self::settling_stage(netuid, &mut progress, &terms, &mut step);
        } else {
            Self::retry_stage(netuid, &mut progress, &terms, &mut step);
        }

        let done = progress.stage == SettlementStage::Done;
        if done {
            // The residual alpha of the defaulted shorts stays in the pool's issuance.
            ResidualAlpha::<T>::remove(netuid);
        }
        record.settled_tao = record.settled_tao.saturating_add(step.paid);
        DissolvingSubnets::<T>::insert(netuid, record);
        DissolutionSettlements::<T>::insert(netuid, progress);
        meter.consume(T::WeightInfo::on_dissolve(step.visits.max(1)));
        done
    }

    /// The holders of the next shorts of `netuid` in the per-subnet index, after `cursor`: at
    /// most `room` of them, and whether they are the last of the walk.
    fn next_shorts(
        netuid: NetUid,
        cursor: Option<&T::AccountId>,
        room: usize,
    ) -> (Vec<T::AccountId>, bool) {
        let prefix = (netuid, Side::Short);
        let keys = match cursor {
            Some(last) => PositionsByNetuid::<T>::iter_key_prefix_from(
                prefix,
                PositionsByNetuid::<T>::hashed_key_for((netuid, Side::Short, last.clone())),
            ),
            None => PositionsByNetuid::<T>::iter_key_prefix(prefix),
        };
        Self::take_with_end(keys, room)
    }

    /// The first `room` items of `keys` and whether `keys` has no more after them. Reads one
    /// key past `room`, so a walk that ends exactly on a step's last visit ends in that step.
    fn take_with_end<I: Iterator<Item = T::AccountId>>(
        keys: I,
        room: usize,
    ) -> (Vec<T::AccountId>, bool) {
        let mut taken: Vec<T::AccountId> = keys.take(room.saturating_add(1)).collect();
        let ended = taken.len() <= room;
        taken.truncate(room);
        (taken, ended)
    }

    /// The walk: settles the next shorts of the subnet. When the walk ends the
    /// settlement is done if no short is queued to be tried again; otherwise the next step
    /// starts the retry pass.
    fn settling_stage(
        netuid: NetUid,
        progress: &mut Settlement<T::AccountId, BlockNumberFor<T>>,
        terms: &Terms<BlockNumberFor<T>>,
        step: &mut Step,
    ) {
        let (holders, ended) = Self::next_shorts(netuid, progress.cursor.as_ref(), step.room());
        for who in holders {
            Self::settlement_visit(netuid, &who, terms, step);
            progress.cursor = Some(who);
        }
        if ended {
            progress.cursor = None;
            progress.stage = if SettlementRetry::<T>::iter_key_prefix(netuid)
                .next()
                .is_none()
            {
                SettlementStage::Done
            } else {
                SettlementStage::Retrying
            };
        }
    }

    /// The retry pass: tries the next queued shorts again. A pass that reaches the end of the
    /// queue starts over in the next step, so a short is tried once per pass; the settlement is
    /// done when a pass ends with the queue empty.
    fn retry_stage(
        netuid: NetUid,
        progress: &mut Settlement<T::AccountId, BlockNumberFor<T>>,
        terms: &Terms<BlockNumberFor<T>>,
        step: &mut Step,
    ) {
        let (holders, ended) = match progress.cursor.as_ref() {
            Some(last) => Self::take_with_end(
                SettlementRetry::<T>::iter_key_prefix_from(
                    netuid,
                    SettlementRetry::<T>::hashed_key_for(netuid, last),
                ),
                step.room(),
            ),
            None => Self::take_with_end(SettlementRetry::<T>::iter_key_prefix(netuid), step.room()),
        };
        for who in holders {
            Self::settlement_visit(netuid, &who, terms, step);
            progress.cursor = Some(who);
        }
        if ended {
            progress.cursor = None;
            if SettlementRetry::<T>::iter_key_prefix(netuid)
                .next()
                .is_none()
            {
                progress.stage = SettlementStage::Done;
            }
        }
    }

    /// One visit of the walk or the retry pass: settles the short of `who`, or records that it
    /// failed.
    fn settlement_visit(
        netuid: NetUid,
        who: &T::AccountId,
        terms: &Terms<BlockNumberFor<T>>,
        step: &mut Step,
    ) {
        step.visits = step.visits.saturating_add(1);
        let id = (who.clone(), netuid, Side::Short);
        match with_storage_layer(|| Self::settle_short(&id, terms)) {
            Ok(paid) => step.paid = step.paid.saturating_add(paid.market),
            Err(error) => Self::record_settlement_failure(netuid, who, error),
        }
    }

    /// Queues the short of `who` to be tried again and reports the failure. The caller ran the
    /// failed attempt in a storage layer, so the short is as it was.
    fn record_settlement_failure(netuid: NetUid, who: &T::AccountId, error: DispatchError) {
        // An index key or a retry entry with no position behind it has nothing to settle. The
        // index and the queue are kept exact (`try_state`), so this only clears a stale key.
        if !Positions::<T>::contains_key((who.clone(), netuid, Side::Short)) {
            PositionsByNetuid::<T>::remove((netuid, Side::Short, who.clone()));
            SettlementRetry::<T>::remove(netuid, who);
            return;
        }
        SettlementRetry::<T>::mutate(netuid, who, |attempts| {
            *attempts = Some(attempts.unwrap_or(0).saturating_add(1));
        });
        Self::deposit_event(Event::ShortSettlementFailed {
            who: who.clone(),
            netuid,
            error,
        });
    }

    /// Accrues the short `id` to `terms.at` and recycles the interest. Returns the short as
    /// stored after it. A short already accrued to that block is returned as it is.
    fn accrue_for_settlement(
        id: &PositionId<T::AccountId>,
        terms: &Terms<BlockNumberFor<T>>,
    ) -> Result<Position<BlockNumberFor<T>>, DispatchError> {
        let pos = Positions::<T>::get(id).ok_or(Error::<T>::NoPosition)?;
        if pos.accrual.last_accrued >= terms.at {
            return Ok(pos);
        }
        let (settled, charge) = pos.settle_with::<Launch>(terms.price, &terms.curve, terms.at);
        let custody = Self::position_custody(id, pos.opened_at);
        with_storage_layer(|| {
            Self::pay_interest(
                &id.0,
                id.1,
                Side::Short,
                &custody,
                charge.amount,
                charge.rate_bps,
            )
        })?;
        Positions::<T>::insert(id, settled);
        Ok(settled)
    }

    /// What the short `pos` pays at the price `price` out of what its position records.
    fn short_payment(
        pos: &Position<BlockNumberFor<T>>,
        price: Price,
    ) -> Result<(u64, ShortSettlement), DispatchError> {
        let Leg::Short {
            minted,
            proceeds,
            floor,
        } = pos.leg
        else {
            return Err(Error::<T>::NoPosition.into());
        };
        let holdings = pos.collateral.saturating_add(proceeds);
        Ok((minted, settle_short(minted, price, floor, holdings)))
    }

    /// Settles the short `id` and removes it: accrues it, pays its market part from custody into
    /// the pot, recycles its excess, returns the rest of custody to the holder, and takes `q`
    /// off the short book and the position with its records. Returns what it paid.
    fn settle_short(
        id: &PositionId<T::AccountId>,
        terms: &Terms<BlockNumberFor<T>>,
    ) -> Result<ShortSettlement, DispatchError> {
        let (who, netuid, _) = id;
        let pos = Self::accrue_for_settlement(id, terms)?;
        let (minted, pay) = Self::short_payment(&pos, terms.price)?;
        let custody = Self::position_custody(id, pos.opened_at);
        if pay.market > 0 {
            Self::credit_dissolving(*netuid, &custody, pay.market)?;
        }
        if pay.excess > 0 {
            Self::recycle(&custody, pay.excess)?;
        }
        let refund = pay.refund.saturating_add(pos.deposit);
        if refund > 0 {
            Self::move_tao(&custody, who, refund)?;
        }
        let book = SyntheticOutstanding::<T>::get(netuid)
            .checked_sub(minted)
            .ok_or(Error::<T>::Overflow)?;
        SyntheticOutstanding::<T>::insert(netuid, book);
        Self::forget_position(id, pos.charge_at);
        Self::deposit_event(Event::ShortSettledOnDissolution {
            who: who.clone(),
            netuid: *netuid,
            price: terms.price,
            paid: pay.market,
            recycled: pay.excess,
        });
        Ok(pay)
    }

    /// `force_settle_short` (see the module doc and the call). Refuses a short that is not
    /// queued in `SettlementRetry` (`ShortNotStuck`).
    pub(crate) fn do_force_settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        write_off: bool,
    ) -> DispatchResult {
        ensure!(
            SettlementRetry::<T>::contains_key(netuid, who),
            Error::<T>::ShortNotStuck
        );
        // The step that queued the short wrote both records.
        let progress = DissolutionSettlements::<T>::get(netuid).ok_or(Error::<T>::ShortNotStuck)?;
        let mut record = DissolvingSubnets::<T>::get(netuid).ok_or(Error::<T>::ShortNotStuck)?;
        let id = (who.clone(), netuid, Side::Short);
        let pos = Positions::<T>::get(&id).ok_or(Error::<T>::NoPosition)?;
        let terms = Self::settlement_terms(netuid, &progress);
        let paid = match with_storage_layer(|| Self::settle_short(&id, &terms)) {
            Ok(pay) => {
                Self::deposit_event(Event::ShortSettlementForced {
                    who: who.clone(),
                    netuid,
                    price: terms.price,
                    paid: pay.market,
                    recycled: pay.excess,
                });
                pay.market
            }
            Err(error) => {
                ensure!(write_off, error);
                Self::write_off_short(&id, &pos, terms.price, error)?
            }
        };
        record.settled_tao = record.settled_tao.saturating_add(paid);
        DissolvingSubnets::<T>::insert(netuid, record);
        Ok(())
    }

    /// The last resort of `force_settle_short`: removes the short `id`, whose settlement just
    /// failed with `error`, without that settlement. Returns what it paid into the pot.
    ///
    /// The position is taken as stored: the interest since its last accrual is not charged,
    /// because the accrual is one of the steps that may be what fails. From the position's
    /// records it owes what the settlement would pay (`math::dereg::settle_short`): the market
    /// part to the pot, the excess to be recycled, and the holder the rest of `C + P` and the
    /// deposit. Then, in this order:
    ///
    /// 1. the pot is paid its part through the dissolving credit;
    /// 2. the excess is recycled;
    /// 3. the holder is paid what the settlement would have returned. The holder never gets a
    ///    part the pot or the recycling was owed;
    /// 4. `q` leaves `SyntheticOutstanding` and the position goes with its index key, custody
    ///    record, schedule, counts and retry entry.
    ///
    /// Each payment is capped at the TAO custody holds when its turn comes, and one that fails
    /// moves nothing. Whatever no payment could move stays in the custody account, reported as
    /// `left_in_custody` with the account. No position refers to that account afterwards and
    /// the pallet has no call that moves it; recovering it takes a further root decision. The
    /// only TAO that leaves issuance is what was recycled. The cost of a write-off falls on
    /// whoever the failed payment was for: the stakers of the subnet for an unpaid pot, the
    /// holder for an unpaid refund.
    pub(crate) fn write_off_short(
        id: &PositionId<T::AccountId>,
        pos: &Position<BlockNumberFor<T>>,
        price: Price,
        error: DispatchError,
    ) -> Result<u64, DispatchError> {
        let (who, netuid, _) = id;
        let (minted, owed) = Self::short_payment(pos, price)?;
        let custody = Self::position_custody(id, pos.opened_at);
        // Pays up to `owed` of what custody holds through `leg`; a leg that fails pays nothing.
        let pay = |owed: u64, leg: &dyn Fn(u64) -> DispatchResult| {
            let amount = owed.min(T::Pool::tao_balance(&custody));
            if amount > 0 && with_storage_layer(|| leg(amount)).is_ok() {
                amount
            } else {
                0
            }
        };
        let paid = pay(owed.market, &|amount| {
            Self::credit_dissolving(*netuid, &custody, amount)
        });
        let recycled = pay(owed.excess, &|amount| Self::recycle(&custody, amount));
        let refunded = pay(owed.refund.saturating_add(pos.deposit), &|amount| {
            Self::move_tao(&custody, who, amount)
        });

        SyntheticOutstanding::<T>::mutate(netuid, |book| *book = book.saturating_sub(minted));
        Self::forget_position(id, pos.charge_at);
        Self::deposit_event(Event::ShortSettlementWrittenOff {
            who: who.clone(),
            netuid: *netuid,
            price,
            paid,
            recycled,
            refunded,
            left_in_custody: T::Pool::tao_balance(&custody),
            custody,
            error,
        });
        Ok(paid)
    }

    /// The measured weight of a settlement step that makes `visits` visits
    /// (`WeightInfo::on_dissolve`); a step is charged for one visit at least.
    #[must_use]
    pub fn dissolution_weight(visits: u32) -> Weight {
        T::WeightInfo::on_dissolve(visits.max(1))
    }
}
