//! Forward-only credited demand. No account scan on block production.
use super::*;
use crate::staking::lock::ConvictionModel;
use frame_support::{traits::Get, weights::Weight};
use safe_math::FixedExt;
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, TaoBalance};

// One clock tick is one time constant. Checkpointing this integral on rate
// changes keeps untouched positions and frequently updated totals in sync.
fn periods(blocks: u64, rate: u64) -> U64F64 {
    U64F64::saturating_from_num(blocks).safe_div(U64F64::saturating_from_num(rate))
}

fn decay(elapsed: U64F64) -> U64F64 {
    if elapsed > U64F64::saturating_from_num(44) {
        return U64F64::default();
    }
    // Express the ratio in Q8.56 to reuse conviction's integer-argument helper.
    ConvictionModel::exp_decay((elapsed.to_bits() >> 8) as u64, 1 << 56)
}

fn decay_net(net: i128, elapsed: U64F64) -> i128 {
    if net == 0 || elapsed == U64F64::default() {
        return net;
    }
    // Widen the product before division, including for i128::MIN. Round
    // toward zero for either sign. Never squeeze net through a fixed-point type.
    let factor = decay(elapsed);
    if factor >= U64F64::saturating_from_num(1) {
        return net;
    }
    let magnitude = sp_runtime::helpers_128bit::multiply_by_rational_with_rounding(
        net.unsigned_abs(),
        factor.to_bits(),
        1u128 << 64,
        sp_runtime::Rounding::Down,
    )
    .unwrap_or_default();
    let amount = i128::try_from(magnitude).unwrap_or(i128::MAX);
    if net < 0 {
        amount.saturating_neg()
    } else {
        amount
    }
}

type Clocks = (U64F64, U64F64);

fn aging(now: Clocks, last: Clocks) -> U64F64 {
    decay(
        now.0
            .saturating_sub(last.0)
            .saturating_add(now.1.saturating_sub(last.1)),
    )
}

fn scaled(value: u64, bps: u64) -> u64 {
    u64::try_from(
        u128::from(value)
            .saturating_mul(u128::from(bps))
            .checked_div(10_000)
            .unwrap_or_default(),
    )
    .unwrap_or(u64::MAX)
}

// Bonus amounts use Q64.64 RAO multiplied by basis points. The extra
// 64 bits of a U256 hold the full multiplier even at u64::MAX. Keep
// principal and withheld amounts separate until projecting the query.
#[crate::freeze_struct("a00f0e1fdc2caba9")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
struct Bonus {
    principal: U256,
    pending: U256,
}

impl Bonus {
    fn new(principal: U64F64, pending: U64F64, bps: u64) -> Self {
        let weighted = |x: U64F64| U256::from(x.to_bits()).saturating_mul(U256::from(bps));
        Self {
            principal: weighted(principal),
            pending: weighted(pending),
        }
    }
    fn scale(&mut self, d: U64F64, dm: U64F64) {
        self.principal = self
            .principal
            .saturating_mul(U256::from(d.to_bits()))
            .checked_div(U256::from(1u128 << 64))
            .unwrap_or_default();
        self.pending = self
            .pending
            .saturating_mul(U256::from(dm.to_bits()))
            .checked_div(U256::from(1u128 << 64))
            .unwrap_or_default();
    }
    fn combine(&mut self, other: &Self, add: bool) {
        let apply = |a: U256, b| {
            if add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            }
        };
        self.principal = apply(self.principal, other.principal);
        self.pending = apply(self.pending, other.pending);
    }
    fn earned(&self) -> i128 {
        let whole: U256 = self
            .principal
            .saturating_sub(self.pending)
            .checked_div(U256::from(1u128 << 64))
            .unwrap_or_default();
        let rao = whole.checked_div(U256::from(10_000)).unwrap_or_default();
        i128::try_from(rao).unwrap_or(i128::MAX)
    }
}

#[crate::freeze_struct("7ad94bb5c0bb221b")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
pub struct Unmatured {
    last: Clocks,
    withheld: U64F64,
    covers: U64F64,
    // Same-block closes already reserve the full opening principal in Lending.
    new_covers: u64,
    bonus: Bonus,
}

impl Unmatured {
    fn advance(&mut self, now: Clocks) {
        let factor = aging(now, self.last);
        if self.last != now {
            self.new_covers = 0;
        }
        self.bonus
            .scale(decay(now.0.saturating_sub(self.last.0)), factor);
        self.last = now;
        self.withheld = self.withheld.saturating_mul(factor);
        self.covers = self.covers.saturating_mul(factor);
    }
}

#[crate::freeze_struct("9c5c7176aca038ae")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
struct Exposure {
    principal: U64F64,
    pending: U64F64,
    bonus: Bonus,
}
impl Exposure {
    fn new(principal: U64F64, pending: U64F64, bps: u64) -> Self {
        Self {
            principal,
            pending,
            bonus: Bonus::new(principal, pending, bps),
        }
    }
    fn combine(&mut self, other: &Self, add: bool) {
        let apply = |a: U64F64, b| {
            if add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            }
        };
        self.principal = apply(self.principal, other.principal);
        self.pending = apply(self.pending, other.pending);
        self.bonus.combine(&other.bonus, add);
    }
    fn scale(&mut self, d: U64F64, dm: U64F64) {
        self.principal = self.principal.saturating_mul(d);
        self.pending = self.pending.saturating_mul(dm);
        self.bonus.scale(d, dm);
    }
}

// Once accelerated, a purchase cannot return to the liquid bucket on unlock.
#[crate::freeze_struct("8c68be543eedf702")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
struct Slice {
    liquid: Exposure,
    decaying: Exposure,
    perpetual: Exposure,
}
impl Slice {
    fn total(&self) -> Exposure {
        let mut sum = self.liquid.clone();
        sum.combine(&self.decaying, true);
        sum.combine(&self.perpetual, true);
        sum
    }
    fn combine(&mut self, other: &Self, add: bool) {
        self.liquid.combine(&other.liquid, add);
        self.decaying.combine(&other.decaying, add);
        self.perpetual.combine(&other.perpetual, add);
    }
    fn advance(&mut self, d: U64F64, dm: U64F64) {
        self.liquid.scale(d, dm);
        self.decaying.scale(d, dm);
        self.perpetual.scale(d, dm);
    }
    fn scale(&mut self, f: U64F64) {
        self.advance(f, f);
    }
}

#[crate::freeze_struct("1a37a8fa6d78f676")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
pub struct Purchase {
    last: Clocks,
    stake: Slice,
    borrow: Slice,
    buy_long: Slice,
}
impl Purchase {
    fn advance(&mut self, now: Clocks) {
        let f = aging(now, self.last);
        let d = decay(now.0.saturating_sub(self.last.0));
        self.last = now;
        self.stake.advance(d, f);
        self.borrow.advance(d, f);
        self.buy_long.advance(d, f);
    }
    fn total(&self) -> Slice {
        let mut s = self.stake.clone();
        s.combine(&self.borrow, true);
        s.combine(&self.buy_long, true);
        s
    }
}

impl<T: Config> Pallet<T> {
    /// Cumulative decay periods, including any previous root rate changes.
    pub fn flow_clock() -> U64F64 {
        let (block, elapsed) = FlowDecayCheckpoint::<T>::get();
        let dt = Self::get_current_block_as_u64().saturating_sub(block);
        elapsed.saturating_add(periods(dt, FlowDecayRate::<T>::get()))
    }

    pub fn set_flow_decay_rate(blocks: u64) {
        FlowDecayCheckpoint::<T>::put((Self::get_current_block_as_u64(), Self::flow_clock()));
        FlowDecayRate::<T>::put(blocks);
    }

    pub fn start_flow() -> Weight {
        let db = T::DbWeight::get();
        if FlowStartBlock::<T>::exists() {
            return db.reads(1);
        }
        // Executive runs runtime migrations before System initializes the new block.
        FlowStartBlock::<T>::put(Self::get_current_block_as_u64().saturating_add(1));
        FlowGateEnabled::<T>::put(false);
        let nets = Self::get_all_subnet_netuids();
        let n = nets.len() as u64;
        for net in nets {
            Self::init_flow(net);
        }
        db.reads_writes(
            n.saturating_mul(4).saturating_add(2),
            n.saturating_mul(3).saturating_add(2),
        )
    }
    pub(crate) fn init_flow(net: NetUid) {
        if !net.is_root() && FlowStartBlock::<T>::exists() {
            FlowNet::<T>::insert(net, 0);
            FlowNetLast::<T>::insert(net, Self::flow_clock());
            FlowUnmatured::<T>::insert(net, Unmatured::default());
        }
    }
    fn maturity_clock() -> U64F64 {
        let (block, elapsed) = FlowMaturityCheckpoint::<T>::get();
        elapsed.saturating_add(periods(
            Self::get_current_block_as_u64().saturating_sub(block),
            FlowMaturityRate::<T>::get(),
        ))
    }
    pub fn set_flow_maturity_rate(blocks: u64) {
        FlowMaturityCheckpoint::<T>::put((
            Self::get_current_block_as_u64(),
            Self::maturity_clock(),
        ));
        FlowMaturityRate::<T>::put(blocks);
    }
    pub(super) fn flow_clocks() -> Clocks {
        (Self::flow_clock(), Self::maturity_clock())
    }

    pub(super) fn unmatured_liquid_at(net: NetUid, now: Clocks) -> U64F64 {
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(now);
        aggregate.withheld
    }

    pub fn credited_flow(net: NetUid) -> (i128, U64F64, I96F32) {
        Self::credited_flow_at(net, Self::flow_clocks())
    }
    pub(super) fn credited_flow_at(net: NetUid, now: Clocks) -> (i128, U64F64, I96F32) {
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(now);
        let n = decay_net(
            FlowNet::<T>::get(net),
            now.0.saturating_sub(FlowNetLast::<T>::get(net)),
        )
        .saturating_add(aggregate.bonus.earned());
        let u = aggregate.withheld.saturating_add(aggregate.covers);
        (
            n,
            u,
            I96F32::saturating_from_num(n).saturating_sub(I96F32::saturating_from_num(u)),
        )
    }
    fn update_net(net: NetUid, delta: i128) {
        FlowNet::<T>::mutate_exists(net, |stored| {
            if let Some(n) = stored {
                let now = Self::flow_clock();
                *n = decay_net(*n, now.saturating_sub(FlowNetLast::<T>::get(net)))
                    .saturating_add(delta);
                FlowNetLast::<T>::insert(net, now);
            }
        });
    }
    pub(crate) fn flow_in(net: NetUid, c: TaoBalance) {
        Self::update_net(net, i128::from(u64::from(c)));
    }
    pub fn flow_out(net: NetUid, c: TaoBalance) {
        Self::update_net(net, i128::from(u64::from(c)).saturating_neg());
    }
    pub(crate) fn flow_gamma(net: NetUid, c: TaoBalance) {
        Self::flow_registration(net, c.into());
    }
    pub(crate) fn flow_registration(net: NetUid, c: u64) {
        let amount = U64F64::saturating_from_num(c);
        let bonus = Bonus::new(amount, U64F64::default(), FlowBurnBonusBps::<T>::get());
        Self::update_net(net, i128::from(c).saturating_add(bonus.earned()));
    }
    pub fn pending_short_covers(net: NetUid) -> u64 {
        let mut a = FlowUnmatured::<T>::get(net);
        a.advance(Self::flow_clocks());
        scaled(
            a.covers
                .saturating_to_num::<u64>()
                .saturating_sub(a.new_covers),
            FlowPendingCoverBps::<T>::get(),
        )
    }
    pub fn flow_cover(net: NetUid, paid: u64, proceeds: u64, opened: U64F64) {
        Self::record_flow_cover(net, paid, proceeds, opened, true);
    }
    pub fn record_flow_cover(net: NetUid, paid: u64, proceeds: u64, opened: U64F64, short: bool) {
        if !FlowNet::<T>::contains_key(net) {
            return;
        }
        let now = Self::flow_clocks();
        let remaining = decay_net(i128::from(proceeds), now.0.saturating_sub(opened));
        let credit = paid.min(scaled(
            u64::try_from(remaining).unwrap_or_default(),
            FlowCoverCapBps::<T>::get(),
        ));
        Self::flow_in(net, credit.into());
        FlowUnmatured::<T>::mutate(net, |a| {
            a.advance(now);
            let bucket = if short {
                a.new_covers = a.new_covers.saturating_add(credit);
                &mut a.covers
            } else {
                &mut a.withheld
            };
            *bucket = bucket.saturating_add(U64F64::saturating_from_num(credit));
        });
    }

    // Apply only the change in holder liabilities to the subnet. Moving
    // collateral between custody and stake never changes the total.
    fn edit_purchase(net: NetUid, owner: &T::AccountId, f: impl FnOnce(&mut Purchase)) {
        let now = Self::flow_clocks();
        FlowPosition::<T>::mutate_exists(net, owner, |slot| {
            let p = slot.get_or_insert_default();
            p.advance(now);
            let before = p.total().total();
            f(p);
            let after = p.total().total();
            if before != after {
                FlowUnmatured::<T>::mutate(net, |a| {
                    a.advance(now);
                    a.withheld = a
                        .withheld
                        .saturating_sub(before.pending)
                        .saturating_add(after.pending);
                    a.bonus.combine(&before.bonus, false);
                    a.bonus.combine(&after.bonus, true);
                });
            }
            if after == Exposure::default() {
                *slot = None;
            }
        });
    }
    pub(crate) fn flow_buy(net: NetUid, owner: &T::AccountId, c: TaoBalance) {
        if !FlowNet::<T>::contains_key(net) {
            return;
        }
        Self::flow_in(net, c);
        let fill = U64F64::saturating_from_num(u64::from(c));
        let buy = Exposure::new(fill, fill, FlowStakeBonusBps::<T>::get());
        Self::edit_purchase(net, owner, |p| p.stake.liquid.combine(&buy, true));
    }

    fn lock_bonus(perpetual: bool) -> u64 {
        if perpetual {
            FlowPerpetualLockBonusBps::<T>::get()
        } else {
            FlowDecayingLockBonusBps::<T>::get()
        }
    }

    fn reconcile(s: &mut Slice, perpetual: bool) {
        let (from, to) = if perpetual {
            (&mut s.decaying, &mut s.perpetual)
        } else {
            (&mut s.perpetual, &mut s.decaying)
        };
        if *from != Exposure::default() {
            let mut moved = core::mem::take(from);
            moved.bonus = Bonus::new(moved.principal, moved.pending, Self::lock_bonus(perpetual));
            to.combine(&moved, true);
        }
    }
    pub(crate) fn flow_set_perpetual(net: NetUid, owner: &T::AccountId, enabled: bool) {
        if FlowPosition::<T>::contains_key(net, owner) {
            Self::edit_purchase(net, owner, |p| {
                for bucket in [&mut p.stake, &mut p.borrow, &mut p.buy_long] {
                    Self::reconcile(bucket, enabled);
                }
            });
        }
    }
    pub(crate) fn flow_lock(
        net: NetUid,
        owner: &T::AccountId,
        alpha: AlphaBalance,
        available: AlphaBalance,
    ) {
        if !FlowPosition::<T>::contains_key(net, owner) {
            return;
        }
        Self::edit_purchase(net, owner, |p| {
            let s = &mut p.stake;
            let fraction =
                periods(alpha.into(), available.into()).min(U64F64::from_bits(1u128 << 64));
            // Only unearned exposure moves. Already earned stake credit
            // and its bonus are unaffected by locking mature alpha.
            let mut moved = s.liquid.clone();
            moved.scale(fraction, fraction);
            moved.principal = moved.pending;
            moved.bonus.principal = moved.bonus.pending;
            if moved.pending == U64F64::default() {
                return;
            }
            s.liquid.combine(&moved, false);

            // A holder can turn perpetual off immediately. Both modes
            // guarantee exactly the same decay-weighted exposure.
            let unlock = u128::from(UnlockRate::<T>::get());
            let total = unlock.saturating_add(u128::from(FlowDecayRate::<T>::get()));
            let guaranteed =
                U64F64::from_bits((unlock << 64).checked_div(total).unwrap_or_default());
            let pending = moved
                .pending
                .saturating_sub(moved.pending.saturating_mul(guaranteed));
            let perpetual = Self::is_perpetual_lock(owner, net);
            let bucket = if perpetual {
                &mut s.perpetual
            } else {
                &mut s.decaying
            };
            bucket.combine(
                &Exposure::new(moved.principal, pending, Self::lock_bonus(perpetual)),
                true,
            );
        });
    }

    // Source already debited. Basket accounting maintains the post-sale
    // denominator even for escrow with thousands of historical validators.
    fn flow_take(
        net: NetUid,
        owner: &T::AccountId,
        alpha: Option<AlphaBalance>,
        total_before: Option<AlphaBalance>,
    ) -> Option<Purchase> {
        if !FlowNet::<T>::contains_key(net)
            || !NetworksAdded::<T>::get(net)
            || Self::lending_is_dissolving(net)
            || !FlowPosition::<T>::contains_key(net, owner)
        {
            return None;
        }
        let mut part = Purchase::default();
        Self::edit_purchase(net, owner, |p| {
            if let Some(sold) = alpha {
                let total = if owner == &Self::get_beta_escrow_account_id() {
                    SubnetBasketLiveAlpha::<T>::get(net).saturating_add(sold.into())
                } else {
                    total_before
                        .unwrap_or_else(|| {
                            Self::total_coldkey_alpha_on_subnet(owner, net).saturating_add(sold)
                        })
                        .into()
                };
                part.stake = p.stake.clone();
                part.stake.scale(periods(sold.into(), total));
                p.stake.combine(&part.stake, false);
            } else {
                part = core::mem::take(p);
            }
        });
        Some(part)
    }
    pub(crate) fn flow_sell(net: NetUid, owner: &T::AccountId, sold: AlphaBalance, c: TaoBalance) {
        Self::flow_out(net, c);
        Self::flow_take(net, owner, Some(sold), None);
    }
    pub(crate) fn flow_unstake(
        net: NetUid,
        owner: &T::AccountId,
        sold: AlphaBalance,
        total: AlphaBalance,
    ) {
        Self::flow_take(net, owner, Some(sold), Some(total));
    }
    pub(crate) fn flow_burn(
        net: NetUid,
        owner: &T::AccountId,
        amount: AlphaBalance,
        total: AlphaBalance,
    ) {
        if let Some(part) = Self::flow_take(net, owner, Some(amount), Some(total)) {
            // The original purchase is already in N. Its reversible
            // bonus leaves with the position. Only the burn bonus is new.
            let bonus = Bonus::new(
                part.stake.total().principal,
                U64F64::default(),
                FlowBurnBonusBps::<T>::get(),
            )
            .earned();
            if bonus > 0 {
                Self::update_net(net, bonus);
            }
        }
    }
    pub(crate) fn flow_transfer(
        net: NetUid,
        owner: &T::AccountId,
        to: &T::AccountId,
        alpha: Option<AlphaBalance>,
    ) {
        Self::flow_transfer_from_total(net, owner, to, alpha, None)
    }
    pub(crate) fn flow_transfer_from_total(
        net: NetUid,
        owner: &T::AccountId,
        to: &T::AccountId,
        alpha: Option<AlphaBalance>,
        total_before: Option<AlphaBalance>,
    ) {
        if owner != to
            && let Some(mut part) = Self::flow_take(net, owner, alpha, total_before)
        {
            let perpetual = Self::is_perpetual_lock(to, net);
            for bucket in [&mut part.stake, &mut part.borrow, &mut part.buy_long] {
                Self::reconcile(bucket, perpetual);
            }
            Self::edit_purchase(net, to, |p| {
                p.stake.combine(&part.stake, true);
                p.borrow.combine(&part.borrow, true);
                p.buy_long.combine(&part.buy_long, true);
            });
        }
    }
    pub(crate) fn flow_pledge(
        net: NetUid,
        owner: &T::AccountId,
        amount: AlphaBalance,
        total: AlphaBalance,
        buy: bool,
    ) {
        if let Some(part) = Self::flow_take(net, owner, Some(amount), Some(total)) {
            Self::edit_purchase(net, owner, |p| {
                let bucket = if buy { &mut p.buy_long } else { &mut p.borrow };
                bucket.combine(&part.stake, true);
            });
        }
    }
    pub fn flow_retire_collateral(
        net: NetUid,
        owner: &T::AccountId,
        sold: u64,
        total: u64,
        buy: bool,
    ) {
        if sold > 0 && FlowPosition::<T>::contains_key(net, owner) {
            Self::edit_purchase(net, owner, |p| {
                let bucket = if buy { &mut p.buy_long } else { &mut p.borrow };
                bucket.scale(periods(total.saturating_sub(sold), total));
            });
        }
    }
    // A buy-long principal sale can consume the entire refund. In that
    // case the remaining U continues its ramp without a sellable claim.
    pub(crate) fn flow_detach_buy_long(net: NetUid, owner: &T::AccountId) {
        if !FlowPosition::<T>::contains_key(net, owner) {
            return;
        }
        let mut pending = U64F64::default();
        Self::edit_purchase(net, owner, |p| {
            pending = core::mem::take(&mut p.buy_long).total().pending;
        });
        if pending > U64F64::default() {
            FlowUnmatured::<T>::mutate(net, |a| a.withheld = a.withheld.saturating_add(pending));
        }
    }
    pub(crate) fn flow_release(net: NetUid, owner: &T::AccountId, buy: bool) {
        if FlowPosition::<T>::contains_key(net, owner) {
            Self::edit_purchase(net, owner, |p| {
                let mut part = core::mem::take(if buy { &mut p.buy_long } else { &mut p.borrow });
                Self::reconcile(&mut part, Self::is_perpetual_lock(owner, net));
                p.stake.combine(&part, true);
            });
        }
    }
}
