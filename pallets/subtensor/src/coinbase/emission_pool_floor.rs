use super::subnet_emissions::GatePass;
use super::*;
use alloc::collections::BTreeMap;
use safe_math::FixedExt;
use substrate_fixed::types::U96F32;

const BLOCKS_PER_DAY: u64 = 7_200;
const MAX_BPS: u64 = 10_000;

impl<T: Config> Pallet<T> {
    pub(crate) fn emission_pool_floor_active() -> bool {
        let (tranche, daily_bps) = EmissionPoolFloor::<T>::get();
        tranche > 0 && daily_bps > 0 && FlowPriceLiquidityK::<T>::get() > 0
    }

    pub(crate) fn apply_emission_pool_floor(
        subnets_to_emit_to: &[NetUid],
        block_emission: U96F32,
        emissions: &mut BTreeMap<NetUid, U96F32>,
    ) {
        if !Self::emission_pool_floor_active() {
            return;
        }
        let (tranche, daily_bps) = EmissionPoolFloor::<T>::get();
        let (shares, _, _) =
            Self::evaluate_emission_gate_pass(subnets_to_emit_to, GatePass::WithoutRamp);
        let without_ramp = Self::emissions_from_shares(shares, block_emission);
        let bps = U96F32::saturating_from_num(daily_bps);
        let divisor = U96F32::saturating_from_num(MAX_BPS.saturating_mul(BLOCKS_PER_DAY));
        let floors = without_ramp
            .into_iter()
            .map(|(netuid, emission)| {
                let depth = SubnetTAO::<T>::get(netuid).to_u64().min(tranche);
                let limit = U96F32::saturating_from_num(depth)
                    .saturating_mul(bps)
                    .safe_div(divisor);
                (netuid, emission.min(limit))
            })
            .collect();
        Self::raise_to_floors(emissions, &floors);
    }

    pub(crate) fn raise_to_floors(
        emissions: &mut BTreeMap<NetUid, U96F32>,
        floors: &BTreeMap<NetUid, U96F32>,
    ) {
        let zero = U96F32::saturating_from_num(0);
        let mut others = emissions
            .values()
            .fold(zero, |sum, emission| sum.saturating_add(*emission));
        let mut left = others;
        let mut order: Vec<(U96F32, NetUid, U96F32, U96F32)> = emissions
            .iter()
            .filter_map(|(&netuid, &emission)| {
                let floor = floors.get(&netuid).copied().unwrap_or(zero);
                (floor > zero).then(|| {
                    let need = floor.safe_div_or(emission, U96F32::max_value());
                    (need, netuid, emission, floor)
                })
            })
            .collect();
        order.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut raised = BTreeMap::new();
        for (need, netuid, emission, floor) in order {
            if floor > left || need <= left.safe_div(others) {
                break;
            }
            others = others.saturating_sub(emission);
            left = left.saturating_sub(floor);
            raised.insert(netuid, floor);
        }
        if raised.is_empty() {
            return;
        }
        let scale = left.safe_div(others);
        for (netuid, emission) in emissions.iter_mut() {
            *emission = match raised.get(netuid) {
                Some(floor) => *floor,
                None => emission.saturating_mul(scale),
            };
        }
    }
}
