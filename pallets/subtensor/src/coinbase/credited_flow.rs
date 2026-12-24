//! Forward-only credited demand with subnet-level LIFO unmatured mass.
//! No per-account flow storage and no account scan on block production.
use super::*;
use crate::staking::lock::ConvictionModel;
use frame_support::{traits::Get, weights::Weight};
use safe_math::FixedExt;
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, TaoBalance};

// One clock tick is one time constant. Checkpointing this integral on rate
// changes keeps untouched totals and frequently updated totals in sync.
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

fn bonus_rao(value: u64, bps: u64) -> i128 {
    if value == 0 || bps == 0 {
        return 0;
    }
    let rao = U256::from(value)
        .saturating_mul(U256::from(bps))
        .checked_div(U256::from(10_000))
        .unwrap_or_default();
    i128::try_from(rao).unwrap_or(i128::MAX)
}

#[crate::freeze_struct("dbfa643b0408a191")]
#[derive(
    Default, Clone, codec::Encode, codec::Decode, scale_info::TypeInfo, Debug, PartialEq, Eq,
)]
pub struct Unmatured {
    last: Clocks,
    withheld: U64F64,
    covers: U64F64,
    // Same-block closes already reserve the full opening principal in Lending.
    new_covers: u64,
}

impl Unmatured {
    fn advance(&mut self, now: Clocks) {
        let factor = aging(now, self.last);
        if self.last != now {
            self.new_covers = 0;
        }
        self.last = now;
        self.withheld = self.withheld.saturating_mul(factor);
        self.covers = self.covers.saturating_mul(factor);
    }

    /// Retire `amount` LIFO from `self.withheld`. Returns the retired amount.
    fn retire_lifo(&mut self, amount: U64F64) -> U64F64 {
        let retired = self.withheld.min(amount);
        self.withheld = self.withheld.saturating_sub(retired);
        retired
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
        let now_block = Self::get_current_block_as_u64();
        FlowStartBlock::<T>::put(now_block.saturating_add(1));
        FlowGateEnabled::<T>::put(false);
        let clocks = Self::flow_clocks();
        let decay_rate = FlowDecayRate::<T>::get();
        let maturity_rate = FlowMaturityRate::<T>::get();
        let nets = Self::get_all_subnet_netuids();
        let n = nets.len() as u64;
        for net in nets {
            Self::init_flow(net);
            if !net.is_root() && !SubnetInitialFunding::<T>::contains_key(net) {
                let locked = u64::from(SubnetLocked::<T>::get(net));
                if locked > 0 {
                    let age = now_block.saturating_sub(NetworkRegisteredAt::<T>::get(net));
                    let factor = decay(periods(age, decay_rate))
                        .saturating_mul(decay(periods(age, maturity_rate)));
                    let aged = U64F64::saturating_from_num(locked)
                        .saturating_mul(factor)
                        .saturating_to_num::<u64>();
                    if aged > 0 {
                        SubnetInitialFunding::<T>::insert(net, (aged, clocks));
                    }
                }
            }
        }
        db.reads_writes(
            n.saturating_mul(7).saturating_add(4),
            n.saturating_mul(4).saturating_add(2),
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
    pub(crate) fn flow_clocks() -> Clocks {
        (Self::flow_clock(), Self::maturity_clock())
    }

    pub(super) fn unmatured_liquid_at(net: NetUid, now: Clocks) -> U64F64 {
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(now);
        aggregate.withheld
    }

    /// Record the actual TAO deposited into a subnet's pool at registration as a
    /// price-only pending component. Never enters CreditedFlow.
    pub(crate) fn record_initial_pool_funding(net: NetUid, amount: TaoBalance) {
        let rao = u64::from(amount);
        if !net.is_root() && rao > 0 {
            SubnetInitialFunding::<T>::insert(net, (rao, Self::flow_clocks()));
        } else {
            SubnetInitialFunding::<T>::remove(net);
        }
    }

    /// Price-only pending initial pool funding for `net` at `now`, aged on the exact
    /// same checkpointed decay and maturity clocks as `FlowUnmatured.withheld`.
    /// Pre-upgrade subnets are snapshotted once in `start_flow()` so subsequent rate
    /// changes never cause a step jump.
    pub(super) fn pending_initial_funding_at(net: NetUid, now: Clocks) -> U64F64 {
        let Some((amount, registered_at)) = SubnetInitialFunding::<T>::get(net) else {
            return U64F64::default();
        };
        U64F64::saturating_from_num(amount).saturating_mul(aging(now, registered_at))
    }

    pub fn credited_flow(net: NetUid) -> (i128, U64F64, I96F32) {
        Self::credited_flow_at(net, Self::flow_clocks())
    }
    pub(crate) fn credited_flow_at(net: NetUid, now: Clocks) -> (i128, U64F64, I96F32) {
        let mut aggregate = FlowUnmatured::<T>::get(net);
        aggregate.advance(now);
        let n = decay_net(
            FlowNet::<T>::get(net),
            now.0.saturating_sub(FlowNetLast::<T>::get(net)),
        );
        // A cover only reverses its own opening debit, so it does not mature.
        // `covers` still counts toward the short open-interest cap.
        let u = aggregate.withheld;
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
    fn edit_unmatured(net: NetUid, f: impl FnOnce(&mut Unmatured)) {
        let now = Self::flow_clocks();
        FlowUnmatured::<T>::mutate(net, |u| {
            u.advance(now);
            f(u);
        });
    }
    pub(crate) fn flow_in(net: NetUid, c: TaoBalance) {
        Self::update_net(net, i128::from(u64::from(c)));
    }
    /// Subnet-level LIFO outflow: debits `N -= c` and retires `min(U.withheld, c)`.
    pub fn flow_out(net: NetUid, c: TaoBalance) {
        let amount = u64::from(c);
        if amount == 0 || !FlowNet::<T>::contains_key(net) {
            return;
        }
        Self::update_net(net, i128::from(amount).saturating_neg());
        let a = U64F64::saturating_from_num(amount);
        Self::edit_unmatured(net, |u| {
            u.retire_lifo(a);
        });
    }
    pub(crate) fn flow_sell(net: NetUid, c: TaoBalance) {
        Self::flow_out(net, c);
    }
    /// Lending outflow (cash-borrow long lift or short open): debits `FlowNet` by `-c`
    /// ONLY without shrinking `U.withheld`, so opening a borrow/short immediately lowers
    /// `R` and never prematurely matures pending `U`.
    pub fn flow_borrow_out(net: NetUid, c: TaoBalance) {
        let amount = u64::from(c);
        if amount > 0 && FlowNet::<T>::contains_key(net) {
            Self::update_net(net, i128::from(amount).saturating_neg());
        }
    }
    /// Cash-borrow long repayment: credits `FlowNet` by `min(paid, scaled(decayed_principal,
    /// FlowCoverCapBps))` ONLY without touching `U`. Cover credit never exceeds 100% of the
    /// remaining opening debit (`FlowCoverCapBps` is clamped to `<= 10_000`).
    pub fn flow_borrow_repay(net: NetUid, paid: u64, principal: u64, opened: U64F64) {
        if !FlowNet::<T>::contains_key(net) {
            return;
        }
        let now = Self::flow_clock();
        let remaining = decay_net(i128::from(principal), now.saturating_sub(opened));
        let credit = paid.min(scaled(
            u64::try_from(remaining).unwrap_or_default(),
            FlowCoverCapBps::<T>::get().min(10_000),
        ));
        if credit > 0 {
            Self::update_net(net, i128::from(credit));
        }
    }
    pub(crate) fn flow_gamma(net: NetUid, c: TaoBalance) {
        Self::flow_registration(net, c.into());
    }
    pub(crate) fn flow_registration(net: NetUid, c: u64) {
        let bonus = bonus_rao(c, FlowBurnBonusBps::<T>::get());
        Self::update_net(net, i128::from(c).saturating_add(bonus));
    }
    /// Immediate flow bonus for TAO atomically bought and locked via `add_stake_and_lock`.
    /// Credits `bonus_rao(tao, FlowLockBonusBps)` to `FlowNet` only without touching `U.withheld`.
    pub(crate) fn flow_lock_bonus(net: NetUid, tao: TaoBalance) {
        if FlowStartBlock::<T>::get().is_none() || net.is_root() || tao.is_zero() {
            return;
        }
        let bps = FlowLockBonusBps::<T>::get();
        if bps == 0 {
            return;
        }
        let bonus = bonus_rao(u64::from(tao), bps);
        if bonus > 0 {
            Self::update_net(net, bonus);
        }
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
    /// Short cover/default: credits `+C` to `N` (restoring `R`) and records `+C` in
    /// `U.covers` under the decayed opening-proceeds cap for the short open-interest
    /// limit. Cover credit never exceeds 100% of the remaining opening debit
    /// (`FlowCoverCapBps` is clamped to `<= 10_000`). Covers do not enter reported `U`
    /// or subtract from `R`.
    pub fn flow_cover(net: NetUid, paid: u64, proceeds: u64, opened: U64F64) {
        if !FlowNet::<T>::contains_key(net) {
            return;
        }
        let now = Self::flow_clocks();
        let remaining = decay_net(i128::from(proceeds), now.0.saturating_sub(opened));
        let credit = paid.min(scaled(
            u64::try_from(remaining).unwrap_or_default(),
            // Never credit more than what is left of the opening debit.
            FlowCoverCapBps::<T>::get().min(10_000),
        ));
        Self::flow_in(net, credit.into());
        FlowUnmatured::<T>::mutate(net, |a| {
            a.advance(now);
            a.new_covers = a.new_covers.saturating_add(credit);
            a.covers = a.covers.saturating_add(U64F64::saturating_from_num(credit));
        });
    }

    /// Subnet-level buy: `N += c`, `U.withheld += c` (`DeltaR = 0`).
    pub(crate) fn flow_buy(net: NetUid, c: TaoBalance) {
        let amount = u64::from(c);
        if amount == 0 || !FlowNet::<T>::contains_key(net) {
            return;
        }
        Self::update_net(net, i128::from(amount));
        let a = U64F64::saturating_from_num(amount);
        Self::edit_unmatured(net, |u| {
            u.withheld = u.withheld.saturating_add(a);
        });
    }

    /// Current-value alpha burn / recycle / terminal basket write-off:
    /// values `alpha` at the current pool's realizable TAO (`v`), retires `min(U.withheld, v)`
    /// LIFO, and credits `burn_bonus_rao(v, FlowBurnBonusBps)` immediately into `FlowNet`.
    pub(crate) fn flow_burn(net: NetUid, alpha: AlphaBalance) {
        if alpha.is_zero() || !FlowNet::<T>::contains_key(net) {
            return;
        }
        let v = u64::from(Self::lending_sim_sell(net, alpha));
        if v == 0 {
            return;
        }
        let v_fp = U64F64::saturating_from_num(v);
        Self::edit_unmatured(net, |u| {
            u.retire_lifo(v_fp);
        });
        let bonus = bonus_rao(v, FlowBurnBonusBps::<T>::get());
        if bonus > 0 {
            Self::update_net(net, bonus);
        }
    }
}
