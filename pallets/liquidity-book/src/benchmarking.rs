//! Benchmarks for `pallet_liquidity_book`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects
)]

use alloc::vec::Vec;
use frame_benchmarking::v2::*;
use frame_support::{
    BoundedVec,
    traits::{Get, fungible::Mutate},
};
use frame_system::RawOrigin;
use sp_runtime::Permill;
use subtensor_runtime_common::{TaoBalance, TusdBalance};

use sp_arithmetic::Rounding;

use crate::{ActiveId, BinDeposit, Call, Config, FeeParameters, Pallet, Positions, SwapCaps, math};

const UNIT: u64 = 1_000_000_000;
/// The bins that a call touches, at most: the runtime's limits per call and per swap.
const MAX_BINS: u32 = 64;

fn funded<T: Config>(name: &'static str) -> T::AccountId {
    let who: T::AccountId = account(name, 0, 0);
    <T as Config>::Currency::set_balance(&who, TaoBalance::from(10_000_000 * UNIT));
    pallet_tusd::Pallet::<T>::benchmark_fund(&who, TusdBalance::from(4_000_000_000 * UNIT))
        .unwrap();
    who
}

/// A pool with `bins` bins on each side of the price, and caps that let a swap cross all.
fn seed<T: Config>(bins: u32) -> T::AccountId {
    let provider: T::AccountId = account("provider", 0, 0);
    Pallet::<T>::benchmark_seed(&provider, bins).unwrap();
    crate::Caps::<T>::put(SwapCaps {
        per_swap: Permill::one(),
        per_window: Permill::one(),
        window: 300,
    });
    provider
}

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn add_liquidity(n: Linear<1, MAX_BINS>) {
        seed::<T>(2 * MAX_BINS);
        let caller = funded::<T>("caller");
        let active = ActiveId::<T>::get();
        let bins: Vec<BinDeposit> = (1..=n)
            .map(|i| BinDeposit {
                id: active + i,
                tao: TaoBalance::from(10 * UNIT),
                tusd: TusdBalance::from(0),
            })
            .collect();
        let bins: BoundedVec<_, _> = bins.try_into().unwrap();

        #[extrinsic_call]
        _(RawOrigin::Signed(caller.clone()), bins, active, 0);

        assert!(Positions::<T>::get(&caller, active + 1) > 0);
    }

    #[benchmark]
    fn remove_liquidity(n: Linear<1, MAX_BINS>) {
        let provider = seed::<T>(n);
        let active = ActiveId::<T>::get();
        let bins: Vec<(u32, u128)> = (1..=n)
            .map(|i| (active + i, Positions::<T>::get(&provider, active + i) / 2))
            .collect();
        let bins: BoundedVec<_, _> = bins.try_into().unwrap();

        #[extrinsic_call]
        _(
            RawOrigin::Signed(provider.clone()),
            bins,
            TaoBalance::from(0),
            TusdBalance::from(0),
        );
    }

    #[benchmark]
    fn swap_tusd_for_tao(n: Linear<1, MAX_BINS>) {
        seed::<T>(2 * MAX_BINS);
        let caller = funded::<T>("caller");
        // What empties the `n - 1` bins of 1,000 TAO above the price at the base fee
        // alone, so that the swap crosses `n` bins, the empty active bin included.
        crate::Fees::<T>::mutate(|fees| fees.variable_fee_control = 0);
        let active = ActiveId::<T>::get();
        let kept = math::P - math::P / 1_000 * 3;
        let amount: u128 = (1..n)
            .map(|i| {
                let price = math::price_of(active + i, T::BinStep::get()).unwrap();
                let net =
                    math::mul_div(1_000 * UNIT as u128, price, math::P, Rounding::Up).unwrap();
                math::mul_div(net, math::P, kept, Rounding::Up).unwrap()
            })
            .sum();
        let amount = TusdBalance::from((amount as u64).max(UNIT));
        // The caps follow the TAO that the swap takes from, valued at the active price:
        // TAO in the farthest bin that a swap reaches, which this swap does not cross,
        // lets it through. It counts from the next block.
        let far = BinDeposit {
            id: active + MAX_BINS,
            tao: TaoBalance::from(10_000 * UNIT),
            tusd: TusdBalance::from(0),
        };
        Pallet::<T>::add_liquidity(
            RawOrigin::Signed(caller.clone()).into(),
            BoundedVec::try_from(alloc::vec![far]).unwrap(),
            active,
            0,
        )
        .unwrap();
        frame_system::Pallet::<T>::set_block_number(
            frame_system::Pallet::<T>::block_number() + 1u32.into(),
        );

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), amount, TaoBalance::from(0));
    }

    #[benchmark]
    fn swap_tao_for_tusd(n: Linear<1, MAX_BINS>) {
        seed::<T>(2 * MAX_BINS);
        let caller = funded::<T>("caller");
        let amount = TaoBalance::from(u64::from(n) * 1_000 * UNIT);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), amount, TusdBalance::from(0));
    }

    #[benchmark]
    fn set_enabled() {
        #[extrinsic_call]
        _(RawOrigin::Root, true);
    }

    #[benchmark]
    fn set_fee_parameters() {
        #[extrinsic_call]
        _(
            RawOrigin::Root,
            FeeParameters {
                base_factor: 10_000,
                filter_period: 3,
                decay_period: 50,
                reduction_factor: 5_000,
                variable_fee_control: 40_000,
                max_volatility: 350_000,
            },
        );
    }

    #[benchmark]
    fn set_swap_caps() {
        #[extrinsic_call]
        _(
            RawOrigin::Root,
            SwapCaps {
                per_swap: Permill::from_percent(5),
                per_window: Permill::from_percent(30),
                window: 300,
            },
        );
    }

    impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
