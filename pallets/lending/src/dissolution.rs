//! Positions at subnet dissolution.
//!
//! From the dissolution flag of a subnet until its cleanup ends, no position of the subnet
//! opens or closes, and its scheduled charges do not run: the dissolution alone
//! settles its positions. No position is added to the subnet while it is settled.
//!
//! FILL-IN (awaiting Jacob): confirm that every call that opens, closes or charges a position
//! of a dissolving subnet stays refused until the settlement ends. Today each open and close
//! checks `is_dissolving` first, and each scheduled charge of a dissolving subnet returns
//! without charging.
//!
//! The settlement runs in pages, over as many blocks as it needs, so no cap on the number of
//! positions is needed. The cleanup starts it once, with [`Pallet::start_dissolution`], when
//! it has counted the subnet's alpha and before it pays any of the subnet's pot. That call
//! freezes what every position settles on, the subnet's moving price and the alpha the
//! cleanup counted, in `DissolveProgress`. The cleanup then runs one page a block, with
//! [`Pallet::settle_dissolution_page`], and does not start its staker walk until the
//! settlement is done (`DissolveProgress` has no entry for the subnet). A page does at most
//! `MaxDissolveSettlementsPerBlock` steps; a step settles one short, sums the claim of one
//! long or pays one long. The weight of a page is bounded
//! ([`Pallet::dissolution_page_weight`]), and the cleanup runs a page only when its meter has
//! room for that bound.
//!
//! The settlement walks no staker and pays no staker. What the positions owe goes into the
//! pot (`SubnetTAO`), and the cleanup's own staker walk pays it with the rest of the pot, by
//! its own rules: every staker by its alpha, and the protocol's alpha its usual share.
//!
//! The settlement charges no interest, on either side. The interest that accrued since a
//! position's last charge is not paid.
//!
//! FILL-IN (awaiting Jacob): confirm that no interest is charged at dissolution, on either
//! side, for the blocks since a position's last charge.
//!
//! The stages, in order. Each page goes on from where the last one stopped, and a page that
//! ends a stage goes on with the next one within its budget of steps.
//!
//! 1. The start: the subnet's moving price (`SubnetMovingPrice`, the price the
//!    deregistration ranking reads) is read once and frozen: `S_dereg`. A subnet with no
//!    position has its records dropped here, and has no page.
//! 2. Shorts. Each page takes the first shorts of the subnet and settles each at `S_dereg`:
//!    - it owes `q * S_dereg`. Of what its custody holds, that much (or all of it, if it
//!      holds less) is paid onto the subnet account and into the pot;
//!    - the rest of custody goes back to the holder;
//!    - `q` leaves `SyntheticOutstanding`, its proceeds leave `ShortProceedsTotal`, and the
//!      position is removed. The minted alpha stays where the sale put it: none is burned.
//!
//!    A settled short is removed, so a page never reads it again. What a page's shorts paid
//!    goes into `SubnetTAO` with that page.
//! 3. The split. When no short is left, the split the longs are settled on is frozen. The
//!    collateral of a long is ordinary alpha in the split of the pot: it gets the share any
//!    staked alpha gets, of the pot as it is with the lifted TAO of the longs in it. The pot
//!    `P` is `SubnetTAO`, with what every short paid in it. The lifted TAO of the subnet's
//!    longs, `LongLiftTotal`, is counted with it: the longs took that TAO out of the pool and
//!    hold it. `P + LongLiftTotal` is split over `N`: the alpha the cleanup counted (the alpha
//!    value of the stakers and of the protocol), plus the collateral of the subnet's longs
//!    (`LongCollateralTotal`).
//! 4. Claims. Each page sums what the next longs are owed, walking the walk-away longs and
//!    then the buying longs from a cursor (the last holder summed). Nothing moves and no
//!    long is removed. For one long:
//!    - its share is `floor((P + LongLiftTotal) * A / N)`: what the same alpha would get as
//!      stake if the lifted TAO were in the pot;
//!    - what the long owes, its lifted TAO `L`, or all of the share if it is less, is
//!      deducted from the share: the holder has that TAO already, and the part of the pot
//!      it stands for stays with the stakers;
//!    - it is owed the rest of the share, `max(0, share - L)`, out of the pot.
//!
//!    A coldkey swap during this stage moves a long to a new key and so to a new place in
//!    the walk. The swap corrects the sum, so each long is counted exactly once
//!    ([`Pallet::follow_rekey_in_claims`]).
//! 5. Payments. When every claim is summed, what the pot can pay is fixed: what it holds,
//!    and no more than the subnet account can pay and stay alive. If it can pay what every
//!    holder is owed, each is paid in full. If it cannot, every payment is scaled down by the
//!    same factor, what the pot can pay over what the holders are owed in all, so the
//!    shortfall falls on every long in proportion and not on the longs the settlement
//!    happens to read last. Each scaled payment is rounded down, and the few rao the rounding
//!    leaves stay in the pot. The payments of all pages together never pass what the pot can
//!    pay. Each page takes the first longs left, pays each holder out of the pot and removes
//!    the long: its lifted TAO leaves `LongLiftTotal` and its collateral leaves
//!    `LongCollateralTotal`. Its collateral and its lifted alpha are on no stake: they are
//!    retired with the subnet's alpha. The lifted alpha gets no share. A paid long is
//!    removed, so a page never pays it again. `SubnetTAO` is lowered by what each page paid.
//!
//!    A long whose share covers its debt leaves the stakers what they would get with the
//!    lift in the pot and the collateral staked. A long whose share is below its debt gets
//!    nothing, and the stakers take the gap.
//!
//!    A buying long is settled as a long: its locked alpha, the holder's and the bought,
//!    gets its share, and its lifted TAO is deducted from it.
//! 6. The end. When no long is left, the subnet's lending records and its progress entry
//!    are dropped, and the cleanup goes on with its staker walk.
//!
//! Every position settles on what was frozen: shorts at `S_dereg`, longs on the split and
//! the factor. So the order of the positions and the number of pages change nothing that
//! any holder or the pot gets.
//!
//! Nothing here can fail. Every transfer is one of the operations of `custody`, which move
//! what the source holds and report the amount moved; the amounts paid are read from custody
//! and from the pot, not from the position's books.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::SubnetTAO;
use scale_info::TypeInfo;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use crate::{
    BlockStartPools, BuyLongPositions, Config, DebtIndexes, DissolveProgress, Event,
    LongCollateralTotal, LongLiftTotal, LongPositions, Pallet, Positions, ResidualAlpha,
    ShortProceedsTotal, SyntheticOutstanding, WeightInfo,
    longs::LongOf,
    math::{Price, mul_div_floor, pot_price, pro_rata_floor, value_floor},
    types::{Position, Side},
};

/// The split of a dissolved subnet's pot that its longs are settled on.
#[freeze_struct("9ebcebc068aaca06")]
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

/// Where the settlement of a dissolved subnet stands between two pages.
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub enum DissolveStage<AccountId> {
    /// The shorts are settled. Every short still stored is unsettled.
    Shorts,
    /// The claims of the longs are summed. Nothing moves.
    LongClaims {
        /// The split every long is settled on, frozen when the last short was settled.
        split: PotSplit,
        /// The map the walk is in: the walk-away longs (`Side::Long`), then the buying longs
        /// (`Side::BuyLong`).
        side: Side,
        /// The last holder summed in that map; `None` before the first.
        last: Option<AccountId>,
        /// What the holders of the longs summed so far are owed, in rao.
        owed_in_all: u128,
    },
    /// The longs are paid and removed. Every long still stored is unpaid.
    LongPay {
        /// The split every long is settled on.
        split: PotSplit,
        /// What the holders of all the subnet's longs are owed, in rao.
        owed_in_all: u128,
        /// What can leave the pot for them in all, in rao.
        payable: u64,
        /// What has left the pot for them so far, in rao. Never more than `payable`.
        pot_taken: u64,
    },
}

/// The settlement of a dissolved subnet in progress: what was frozen at its start, and its
/// stage.
#[freeze_struct("697a2887d01c9c45")]
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub struct DissolveState<AccountId> {
    /// The subnet's moving price, read once at the start: `S_dereg`. Every short settles at
    /// it.
    pub price: Price,
    /// The alpha the cleanup counted for the subnet and splits its pot over.
    pub counted_alpha: u128,
    /// The stage, with the cursor and the sums the next page goes on from.
    pub stage: DissolveStage<AccountId>,
}

/// What one or more pages of the settlement of a dissolved subnet did. The weight of a page
/// follows its counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Dissolved {
    /// Shorts settled.
    pub shorts: u32,
    /// Longs whose claim was summed.
    pub claimed: u32,
    /// Longs paid and removed.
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
}

impl Dissolved {
    fn add(&mut self, page: &Self) {
        self.shorts = self.shorts.saturating_add(page.shorts);
        self.claimed = self.claimed.saturating_add(page.claimed);
        self.longs = self.longs.saturating_add(page.longs);
        self.paid_into_pot = self.paid_into_pot.saturating_add(page.paid_into_pot);
        self.debts_deducted = self.debts_deducted.saturating_add(page.debts_deducted);
        self.long_shares = self.long_shares.saturating_add(page.long_shares);
        self.pot_taken = self.pot_taken.saturating_add(page.pot_taken);
    }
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
    /// The reads and writes of a page besides its positions: the progress entry, the books
    /// and the pot read to freeze the split, the two reserve updates, and the records the
    /// last page drops.
    fn page_base_weight() -> Weight {
        T::DbWeight::get().reads_writes(8, 12)
    }

    /// The weight of a page that did `done`: the measured weight of that many shorts, and
    /// of that many longs for the claims and again for the payments, and the reads and
    /// writes of a page with no position. A part with no position adds nothing.
    ///
    /// FILL-IN (weights): the sum of a claim reads one long and moves nothing; it is charged
    /// as a full long settlement until it has a benchmark of its own.
    #[must_use]
    pub fn dissolution_weight(done: &Dissolved) -> Weight {
        let part = |count: u32, weight: fn(u32) -> Weight| {
            if count == 0 {
                Weight::zero()
            } else {
                weight(count)
            }
        };
        Self::page_base_weight()
            .saturating_add(part(
                done.shorts,
                <T as Config>::WeightInfo::settle_on_dissolution,
            ))
            .saturating_add(part(
                done.claimed,
                <T as Config>::WeightInfo::settle_longs_on_dissolution,
            ))
            .saturating_add(part(
                done.longs,
                <T as Config>::WeightInfo::settle_longs_on_dissolution,
            ))
    }

    /// The most a page can weigh: its base, the fixed part of each measured weight, and
    /// `MaxDissolveSettlementsPerBlock` steps of whichever kind costs the most per position.
    /// A page does at most that many steps of all kinds together, so the weight of any page
    /// ([`Self::dissolution_weight`]) is at most this.
    #[must_use]
    pub fn dissolution_page_weight() -> Weight {
        let steps = T::MaxDissolveSettlementsPerBlock::get();
        let shorts = <T as Config>::WeightInfo::settle_on_dissolution;
        let longs = <T as Config>::WeightInfo::settle_longs_on_dissolution;
        let per_steps = shorts(steps)
            .saturating_sub(shorts(0))
            .max(longs(steps).saturating_sub(longs(0)));
        Self::page_base_weight()
            .saturating_add(shorts(0))
            .saturating_add(longs(0))
            .saturating_add(longs(0))
            .saturating_add(per_steps)
    }

    /// Starts the settlement of the positions of the dissolved subnet `netuid` (see the
    /// module doc). `counted_alpha` is the alpha the cleanup counted for the subnet and
    /// splits its pot over. Freezes the subnet's moving price and that count; a subnet with
    /// no position has its records dropped and needs no page. Starting a settlement that is
    /// already in progress changes nothing. Returns the weight used, a few reads and writes.
    pub fn start_dissolution(netuid: NetUid, counted_alpha: u128) -> Weight {
        if DissolveProgress::<T>::contains_key(netuid) {
            return T::DbWeight::get().reads(1);
        }
        let any = Positions::<T>::iter_key_prefix(netuid).next().is_some()
            || LongPositions::<T>::iter_key_prefix(netuid).next().is_some()
            || BuyLongPositions::<T>::iter_key_prefix(netuid)
                .next()
                .is_some();
        if !any {
            Self::drop_subnet_records(netuid);
            // The progress entry and three empty prefixes read, seven books removed.
            return T::DbWeight::get().reads_writes(4, 7);
        }
        let price = pallet_subtensor::Pallet::<T>::get_moving_alpha_price(netuid);
        DissolveProgress::<T>::insert(
            netuid,
            DissolveState {
                price,
                counted_alpha,
                stage: DissolveStage::Shorts,
            },
        );
        // The progress entry, up to three prefixes and the moving price read; the entry
        // written.
        T::DbWeight::get().reads_writes(5, 1)
    }

    /// Whether the settlement of the dissolved subnet `netuid` has started and not ended.
    pub fn dissolution_pending(netuid: NetUid) -> bool {
        DissolveProgress::<T>::contains_key(netuid)
    }

    /// Runs the next page of the settlement of `netuid`. Returns the weight it used, at
    /// most [`Self::dissolution_page_weight`]. A subnet with no settlement in progress costs
    /// one read.
    pub fn settle_dissolution_page(netuid: NetUid) -> Weight {
        if !Self::dissolution_pending(netuid) {
            return T::DbWeight::get().reads(1);
        }
        Self::dissolution_weight(&Self::dissolve_page(netuid).0)
    }

    /// [`Self::settle_dissolution_page`], returning what the page did and whether the
    /// settlement is done.
    pub fn dissolve_page(netuid: NetUid) -> (Dissolved, bool) {
        let mut done = Dissolved::default();
        let Some(mut state) = DissolveProgress::<T>::get(netuid) else {
            return (done, true);
        };
        let mut budget =
            usize::try_from(T::MaxDissolveSettlementsPerBlock::get().max(1)).unwrap_or(1);
        let finished = loop {
            let next = match &mut state.stage {
                DissolveStage::Shorts => {
                    let page: Vec<(T::AccountId, Position<BlockNumberFor<T>>)> =
                        Positions::<T>::iter_prefix(netuid).take(budget).collect();
                    let exhausted = page.len() < budget;
                    budget = budget.saturating_sub(page.len());
                    let mut paid = 0u64;
                    for (who, pos) in page {
                        paid =
                            paid.saturating_add(Self::settle_short(netuid, &who, pos, state.price));
                        done.shorts = done.shorts.saturating_add(1);
                    }
                    // What the shorts paid is on the subnet account. It is part of the pot
                    // now: the cleanup splits it with the rest.
                    pallet_subtensor::Pallet::<T>::increase_provided_tao_reserve(
                        netuid,
                        TaoBalance::from(paid),
                    );
                    done.paid_into_pot = done.paid_into_pot.saturating_add(paid);
                    if !exhausted {
                        break false;
                    }
                    DissolveStage::LongClaims {
                        split: PotSplit {
                            pot: SubnetTAO::<T>::get(netuid).to_u64(),
                            lifted: LongLiftTotal::<T>::get(netuid),
                            alpha: state
                                .counted_alpha
                                .saturating_add(u128::from(LongCollateralTotal::<T>::get(netuid))),
                        },
                        side: Side::Long,
                        last: None,
                        owed_in_all: 0,
                    }
                }
                DissolveStage::LongClaims {
                    split,
                    side,
                    last,
                    owed_in_all,
                } => {
                    let page = Self::longs_after(netuid, *side, last.as_ref(), budget);
                    let exhausted = page.len() < budget;
                    budget = budget.saturating_sub(page.len());
                    for (who, pos) in page {
                        let claim = Self::claim(split, &pos);
                        *owed_in_all = owed_in_all.saturating_add(u128::from(claim.owed));
                        *last = Some(who);
                        done.claimed = done.claimed.saturating_add(1);
                    }
                    if !exhausted {
                        break false;
                    }
                    match side {
                        Side::Short | Side::Long => DissolveStage::LongClaims {
                            split: *split,
                            side: Side::BuyLong,
                            last: None,
                            owed_in_all: *owed_in_all,
                        },
                        Side::BuyLong => DissolveStage::LongPay {
                            split: *split,
                            owed_in_all: *owed_in_all,
                            payable: Self::payable(netuid, split),
                            pot_taken: 0,
                        },
                    }
                }
                DissolveStage::LongPay {
                    split,
                    owed_in_all,
                    payable,
                    pot_taken,
                } => {
                    let page: Vec<(Side, T::AccountId, LongOf<T>)> =
                        LongPositions::<T>::iter_prefix(netuid)
                            .map(|(who, pos)| (Side::Long, who, pos))
                            .chain(
                                BuyLongPositions::<T>::iter_prefix(netuid)
                                    .map(|(who, pos)| (Side::BuyLong, who, pos)),
                            )
                            .take(budget)
                            .collect();
                    let exhausted = page.len() < budget;
                    let taken = Self::pay_longs(
                        netuid,
                        page,
                        split,
                        *owed_in_all,
                        *payable,
                        pot_taken,
                        &mut done,
                    );
                    // What the holders were paid is no longer in the pot the cleanup
                    // distributes.
                    pallet_subtensor::Pallet::<T>::decrease_provided_tao_reserve(
                        netuid,
                        TaoBalance::from(taken),
                    );
                    break exhausted;
                }
            };
            state.stage = next;
            if budget == 0 {
                break false;
            }
        };
        if finished {
            Self::drop_subnet_records(netuid);
            DissolveProgress::<T>::remove(netuid);
        } else {
            DissolveProgress::<T>::insert(netuid, state);
        }
        (done, finished)
    }

    /// The whole settlement of `netuid`: its start and every page, in this one call.
    /// Returns what all the pages did together. The cleanup does not call it: it runs one
    /// page a block. The tests and the benchmarks do.
    pub fn dissolve_positions(netuid: NetUid, counted_alpha: u128) -> Dissolved {
        Self::start_dissolution(netuid, counted_alpha);
        let mut all = Dissolved::default();
        loop {
            let (page, finished) = Self::dissolve_page(netuid);
            all.add(&page);
            if finished {
                return all;
            }
        }
    }

    /// The next `count` longs of the map of `side` after the holder `last`, or from the
    /// first if there is none, in the order of their storage keys.
    fn longs_after(
        netuid: NetUid,
        side: Side,
        last: Option<&T::AccountId>,
        count: usize,
    ) -> Vec<(T::AccountId, LongOf<T>)> {
        match (side, last) {
            (Side::BuyLong, Some(last)) => BuyLongPositions::<T>::iter_prefix_from(
                netuid,
                BuyLongPositions::<T>::hashed_key_for(netuid, last),
            )
            .take(count)
            .collect(),
            (Side::BuyLong, None) => BuyLongPositions::<T>::iter_prefix(netuid)
                .take(count)
                .collect(),
            (Side::Short | Side::Long, Some(last)) => LongPositions::<T>::iter_prefix_from(
                netuid,
                LongPositions::<T>::hashed_key_for(netuid, last),
            )
            .take(count)
            .collect(),
            (Side::Short | Side::Long, None) => LongPositions::<T>::iter_prefix(netuid)
                .take(count)
                .collect(),
        }
    }

    /// Whether the claim walk at (`at`, `last`) has summed the long of `who` in the map of
    /// `side`: the walk reads the walk-away longs, then the buying longs, each map in the
    /// order of its storage keys, and `last` is the last key it read.
    fn claim_summed(
        netuid: NetUid,
        side: Side,
        who: &T::AccountId,
        at: Side,
        last: Option<&T::AccountId>,
    ) -> bool {
        let rank = |side: Side| u8::from(side == Side::BuyLong);
        match rank(side).cmp(&rank(at)) {
            core::cmp::Ordering::Less => true,
            core::cmp::Ordering::Greater => false,
            core::cmp::Ordering::Equal => last.is_some_and(|last| {
                let key = |who: &T::AccountId| match side {
                    Side::BuyLong => BuyLongPositions::<T>::hashed_key_for(netuid, who),
                    Side::Short | Side::Long => LongPositions::<T>::hashed_key_for(netuid, who),
                };
                key(who) <= key(last)
            }),
        }
    }

    /// Keeps the claim sum of a settlement exact when a coldkey swap moves the long `pos` of
    /// `side` on `netuid` from `old` to `new`. The move changes the long's place in the claim
    /// walk: if the walk had summed it at `old` and will sum it again at `new`, its claim
    /// leaves the sum; if the walk had not summed it at `old` and will not reach it at `new`,
    /// its claim is added. Outside the claim stage, a move changes nothing: every stored
    /// position is still to be settled, and the next page reads it under its new key.
    /// Returns the weight used.
    pub(crate) fn follow_rekey_in_claims(
        side: Side,
        netuid: NetUid,
        old: &T::AccountId,
        new: &T::AccountId,
        pos: &LongOf<T>,
    ) -> Weight {
        let read = T::DbWeight::get().reads(1);
        let Some(mut state) = DissolveProgress::<T>::get(netuid) else {
            return read;
        };
        let DissolveStage::LongClaims {
            split,
            side: at,
            last,
            owed_in_all,
        } = &mut state.stage
        else {
            return read;
        };
        let was = Self::claim_summed(netuid, side, old, *at, last.as_ref());
        let will = Self::claim_summed(netuid, side, new, *at, last.as_ref());
        let owed = u128::from(Self::claim(split, pos).owed);
        match (was, will) {
            (true, false) => *owed_in_all = owed_in_all.saturating_sub(owed),
            (false, true) => *owed_in_all = owed_in_all.saturating_add(owed),
            (true, true) | (false, false) => return read,
        }
        DissolveProgress::<T>::insert(netuid, state);
        T::DbWeight::get().reads_writes(1, 1)
    }

    /// What can leave the pot for the longs: what it holds, and no more than the subnet
    /// account can pay and stay alive.
    fn payable(netuid: NetUid, split: &PotSplit) -> u64 {
        pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
            .map_or(0, |pot| {
                pallet_subtensor::Pallet::<T>::get_keep_alive_balance(&pot).to_u64()
            })
            .min(split.pot)
    }

    /// What the long `pos` gets under `split`. The share of the collateral is what the same
    /// alpha gets as stake of the pot with the lifted TAO in it, rounded down. The long owes
    /// its lifted TAO: the holder has that TAO, so it is deducted.
    fn claim(split: &PotSplit, pos: &LongOf<T>) -> LongClaim {
        let share = pro_rata_floor(split.with_lifts(), pos.collateral, split.alpha);
        let debt = pos.lifted_tao.min(share);
        LongClaim {
            share,
            debt,
            owed: share.saturating_sub(debt),
        }
    }

    /// Settles one short of a dissolved subnet and removes it. No interest is charged.
    /// Returns the TAO it paid onto the subnet account, for the pot.
    fn settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: Position<BlockNumberFor<T>>,
        price: Price,
    ) -> u64 {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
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

    /// Pays and removes the longs of one page, of both kinds. What each holder is owed
    /// under `split` is scaled, when the pot cannot pay what all the holders are owed
    /// (`owed_in_all`), by the same factor for every long: what the pot can pay
    /// (`payable`) over `owed_in_all`, rounded down. No payment takes the pot past
    /// `payable`, counted with what earlier pages took (`pot_taken`). No interest is
    /// charged. Returns what left the pot in this page.
    fn pay_longs(
        netuid: NetUid,
        page: Vec<(Side, T::AccountId, LongOf<T>)>,
        split: &PotSplit,
        owed_in_all: u128,
        payable: u64,
        pot_taken: &mut u64,
        done: &mut Dissolved,
    ) -> u64 {
        let pot = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid);
        let price = pot_price(split.with_lifts(), split.alpha);
        let mut taken = 0u64;
        for (side, who, pos) in page {
            let claim = Self::claim(split, &pos);
            let due = if owed_in_all <= u128::from(payable) {
                claim.owed
            } else {
                // The same factor for every long, rounded down. A product that does not
                // fit pays nothing: it cannot happen, the factor is below one.
                mul_div_floor(u128::from(claim.owed), u128::from(payable), owed_in_all)
                    .and_then(|scaled| u64::try_from(scaled).ok())
                    .unwrap_or(0)
            }
            .min(payable.saturating_sub(*pot_taken));
            let refund = pot.as_ref().map_or(0, |pot| Self::pay(pot, &who, due));
            *pot_taken = pot_taken.saturating_add(refund);
            taken = taken.saturating_add(refund);
            done.long_shares = done.long_shares.saturating_add(claim.share);
            done.debts_deducted = done.debts_deducted.saturating_add(claim.debt);
            done.pot_taken = done.pot_taken.saturating_add(refund);
            done.longs = done.longs.saturating_add(1);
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
        taken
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
        BlockStartPools::<T>::remove(netuid);
    }
}
