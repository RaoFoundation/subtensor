#![allow(clippy::expect_used)]

use frame_support::dispatch::GetDispatchInfo;
use node_subtensor_runtime::{BuildStorage, Runtime, RuntimeCall, RuntimeGenesisConfig};
use subtensor_runtime_common::NetUid;

#[test]
fn only_removal_from_the_gamma_emission_whitelist_pays_for_the_splits() {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds")
        .into();
    ext.execute_with(|| {
        let weight = |whitelisted| {
            RuntimeCall::AdminUtils(
                pallet_admin_utils::Call::sudo_set_subnet_gamma_emission_whitelisted {
                    netuid: NetUid::from(1),
                    whitelisted,
                },
            )
            .get_dispatch_info()
            .call_weight
        };
        let removal = pallet_subtensor::Pallet::<Runtime>::remove_gamma_emission_target_weight();
        assert!(removal.ref_time() > 0);
        assert_eq!(weight(false), weight(true).saturating_add(removal));
    });
}
