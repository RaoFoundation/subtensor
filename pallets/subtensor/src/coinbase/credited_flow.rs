//! Forward-only credited demand. No account scan on block production.
use super::*;
use crate::staking::lock::ConvictionModel;
use alloc::collections::BTreeMap;
use frame_support::{traits::Get, weights::Weight};
use safe_math::FixedExt;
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

/// Liquid mass plus prepaid maturity tranches. Expiry buckets span 1/30
/// of a period (one chain day at the default rate).
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
pub struct Unmatured {
    last: U64F64,
    liquid: U64F64,
    held: BTreeMap<u64, U64F64>,
}

impl Unmatured {
    fn advance(&mut self, now: U64F64) {
        if now <= self.last {
            return;
        }
        let shared = decay(now.saturating_sub(self.last));
        self.last = now;
        // All mass forgets at the net rate. Liquid mass additionally matures
        // at that rate. Locked mass already received its maturity discount.
        self.liquid = self.liquid.saturating_mul(shared).saturating_mul(shared);
        self.held.retain(|day, mass| {
            *mass = mass.saturating_mul(shared);
            let end = periods(*day, 30);
            if end <= now {
                self.liquid = self
                    .liquid
                    .saturating_add(mass.saturating_mul(decay(now.saturating_sub(end))));
                false
            } else {
                *mass > U64F64::default()
            }
        });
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
    fn lock(&mut self, amount: U64F64, end: Option<u64>) {
        self.liquid = self.liquid.saturating_sub(amount);
        let Some(end) = end else { return };
        let discounted = amount.saturating_mul(decay(periods(end, 30).saturating_sub(self.last)));
        if discounted > U64F64::default() {
            let entry = self.held.entry(end).or_default();
            *entry = entry.saturating_add(discounted);
        }
    }
}

impl<T: Config> Pallet<T> {
    fn flow_clock() -> U64F64 {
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
    pub fn credited_flow(net: NetUid) -> (i128, U64F64, I96F32) {
        let now = Self::flow_clock();
        let n = decay_net(
            FlowNet::<T>::get(net),
            now.saturating_sub(FlowNetLast::<T>::get(net)),
        );
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(now);
        let u = aggregate.total();
        (
            n,
            u,
            I96F32::saturating_from_num(n).saturating_sub(I96F32::saturating_from_num(u)),
        )
    }
    fn update_net(net: NetUid, delta: i128) {
        if delta == 0 {
            return;
        }
        FlowNet::<T>::mutate_exists(net, |stored| {
            if let Some(value) = stored {
                let now = Self::flow_clock();
                let elapsed = now.saturating_sub(FlowNetLast::<T>::get(net));
                *value = decay_net(*value, elapsed).saturating_add(delta);
                FlowNetLast::<T>::insert(net, now);
            }
        });
    }
    pub(crate) fn flow_in(net: NetUid, c: TaoBalance) {
        Self::update_net(net, i128::from(u64::from(c)));
    }
    pub(crate) fn flow_out(net: NetUid, c: TaoBalance) {
        Self::update_net(net, i128::from(u64::from(c)).saturating_neg());
    }
    fn update_mass(net: NetUid, owner: &T::AccountId, mut f: impl FnMut(&mut Unmatured)) {
        let now = Self::flow_clock();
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
        let now = Self::flow_clock();
        m.advance(now);
        let part = m
            .liquid
            .saturating_mul(Self::flow_fraction(amount, available));
        // Equivalent fixed term = area under the exponential locked-fraction curve.
        let end = (!Self::is_perpetual_lock(owner, net)).then(|| {
            let term = periods(UnlockRate::<T>::get(), FlowDecayRate::<T>::get());
            now.saturating_add(term)
                .saturating_mul(U64F64::saturating_from_num(30))
                .saturating_ceil()
                .saturating_to_num::<u64>()
        });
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
        part.advance(Self::flow_clock());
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
