//! Forward-only credited demand. No account scan on block production.
use super::*;
use crate::staking::lock::ConvictionModel;
use alloc::collections::BTreeMap;
use frame_support::{traits::Get, weights::Weight};
use safe_math::FixedExt;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, TaoBalance};

const DAY: u64 = 7200;
pub const FLOW_TAU: u64 = 7 * DAY;

fn decay(age: u64) -> U64F64 {
    if age > FLOW_TAU.saturating_mul(44) {
        return U64F64::default();
    }
    ConvictionModel::exp_decay(age, FLOW_TAU)
}

/// Liquid mass plus fixed-credit tranches grouped by UTC-independent chain day.
/// At most 309 future days can have a representable discount.
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
pub struct Unmatured {
    last: u64,
    liquid: U64F64,
    held: BTreeMap<u64, U64F64>,
}

impl Unmatured {
    fn advance(&mut self, now: u64) {
        if self.last == now {
            return;
        }
        self.liquid = self
            .liquid
            .saturating_mul(decay(now.saturating_sub(self.last)));
        self.last = now;
        while let Some((&end, &mass)) = self.held.first_key_value() {
            if end > now {
                break;
            }
            self.liquid = self
                .liquid
                .saturating_add(mass.saturating_mul(decay(now.saturating_sub(end))));
            self.held.remove(&end);
        }
    }
    fn total(&self) -> U64F64 {
        self.held
            .values()
            .fold(self.liquid, |a, b| a.saturating_add(*b))
    }
    fn combine(&mut self, other: &Self, add: bool) {
        let adjust = |a: U64F64, b| {
            if add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            }
        };
        self.liquid = adjust(self.liquid, other.liquid);
        for (end, mass) in &other.held {
            let entry = self.held.entry(*end).or_default();
            *entry = adjust(*entry, *mass);
            if *entry == U64F64::default() {
                self.held.remove(end);
            }
        }
    }
    fn lock(&mut self, amount: U64F64, end: u64) {
        self.liquid = self.liquid.saturating_sub(amount);
        let discounted = amount.saturating_mul(decay(end.saturating_sub(self.last)));
        if discounted > U64F64::default() {
            let entry = self.held.entry(end).or_default();
            *entry = entry.saturating_add(discounted);
        }
    }
}

impl<T: Config> Pallet<T> {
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
            n.saturating_mul(2).saturating_add(2),
            n.saturating_mul(2).saturating_add(2),
        )
    }
    pub(crate) fn init_flow(net: NetUid) {
        if !net.is_root() && FlowStartBlock::<T>::exists() {
            FlowNet::<T>::insert(net, 0);
            FlowUnmatured::<T>::insert(net, Unmatured::default());
        }
    }
    pub fn credited_flow(net: NetUid) -> (i128, U64F64, I96F32) {
        let n = FlowNet::<T>::get(net);
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(Self::get_current_block_as_u64());
        let u = aggregate.total();
        (
            n,
            u,
            I96F32::saturating_from_num(n).saturating_sub(I96F32::saturating_from_num(u)),
        )
    }
    pub(crate) fn flow_in(net: NetUid, c: TaoBalance) {
        if FlowNet::<T>::contains_key(net) {
            FlowNet::<T>::mutate(net, |n| *n = n.saturating_add(i128::from(u64::from(c))));
        }
    }
    pub(crate) fn flow_out(net: NetUid, c: TaoBalance) {
        if FlowNet::<T>::contains_key(net) {
            FlowNet::<T>::mutate(net, |n| *n = n.saturating_sub(i128::from(u64::from(c))));
        }
    }
    fn update_mass(net: NetUid, owner: &T::AccountId, mut f: impl FnMut(&mut Unmatured)) {
        let now = Self::get_current_block_as_u64();
        FlowPosition::<T>::mutate_exists(net, owner, |slot| {
            let mass = slot.get_or_insert_default();
            mass.advance(now);
            f(mass);
            if mass.total() == U64F64::default() {
                *slot = None;
            }
        });
        FlowUnmatured::<T>::mutate(net, |mass| {
            mass.advance(now);
            f(mass);
        });
    }
    pub(crate) fn flow_buy(net: NetUid, owner: &T::AccountId, c: TaoBalance) {
        if !FlowNet::<T>::contains_key(net) {
            return;
        }
        Self::flow_in(net, c);
        Self::update_mass(net, owner, |m| {
            m.liquid = m
                .liquid
                .saturating_add(U64F64::saturating_from_num(u64::from(c)))
        });
    }
    pub(crate) fn flow_lock(
        net: NetUid,
        owner: &T::AccountId,
        amount: AlphaBalance,
        available: AlphaBalance,
    ) {
        let Ok(mut m) = FlowPosition::<T>::try_get(net, owner) else {
            return;
        };
        let now = Self::get_current_block_as_u64();
        m.advance(now);
        let part = m
            .liquid
            .saturating_mul(Self::flow_fraction(amount, available));
        // Equivalent fixed term = area under the exponential locked-fraction curve.
        let term = if Self::is_perpetual_lock(owner, net) {
            u64::MAX
        } else {
            UnlockRate::<T>::get()
        };
        let end = now.saturating_add(term).div_ceil(DAY).saturating_mul(DAY);
        Self::update_mass(net, owner, |m| m.lock(part, end));
    }
    fn flow_fraction(part: AlphaBalance, total: AlphaBalance) -> U64F64 {
        U64F64::saturating_from_num(u64::from(part))
            .safe_div(U64F64::saturating_from_num(u64::from(total)))
    }
    // Caller has debited the source, but has not credited the destination yet.
    fn flow_take(
        net: NetUid,
        owner: &T::AccountId,
        alpha: Option<AlphaBalance>,
    ) -> Option<Unmatured> {
        let mut part = FlowPosition::<T>::try_get(net, owner).ok()?;
        part.advance(Self::get_current_block_as_u64());
        if let Some(sold) = alpha {
            let total = Self::total_coldkey_alpha_on_subnet(owner, net).saturating_add(sold);
            let fraction = Self::flow_fraction(sold, total);
            part.liquid = part.liquid.saturating_mul(fraction);
            for v in part.held.values_mut() {
                *v = v.saturating_mul(fraction);
            }
        }
        Self::update_mass(net, owner, |m| m.combine(&part, false));
        Some(part)
    }
    pub(crate) fn flow_sell(net: NetUid, owner: &T::AccountId, sold: AlphaBalance, c: TaoBalance) {
        Self::flow_out(net, c);
        Self::flow_take(net, owner, Some(sold));
    }
    pub(crate) fn flow_transfer(
        net: NetUid,
        owner: &T::AccountId,
        to: &T::AccountId,
        alpha: Option<AlphaBalance>,
    ) {
        if owner != to
            && let Some(part) = Self::flow_take(net, owner, alpha)
        {
            Self::update_mass(net, to, |m| m.combine(&part, true));
        }
    }
}
