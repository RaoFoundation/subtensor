//! Pin the production `SubstrateWeight` envelopes for `swap_coldkey` and
//! `swap_coldkey_announced` under PQ, gen-0 Hashed, EVM, `as_protected_derivative`,
//! and 2-layer Hashed wrapper combinations so all fit under `Normal::max_extrinsic`.

#![allow(clippy::expect_used, clippy::panic)]

use codec::Encode;
use frame_support::dispatch::{DispatchClass, GetDispatchInfo};
use frame_support::weights::Weight;
use node_subtensor_runtime::{
    BlockWeights, BuildStorage, Runtime, RuntimeCall, RuntimeGenesisConfig, System, TxExtension,
    check_mortality, check_nonce, check_nonzero_sender, sudo_wrapper,
    transaction_payment_wrapper::ChargeTransactionPaymentWrapper,
};
use pallet_evm::{AddressMapping as _, GasWeightMapping as _};
use pallet_hashed_accounts::weights::WeightInfo as HashedWeightInfo;
use pallet_pq_keys::weights::WeightInfo as PqWeightInfo;
use sp_runtime::{generic::Era, traits::TransactionExtension};
use subtensor_runtime_common::{AccountId, TaoBalance};

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis storage builds")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn base_extension_weight(call: &RuntimeCall) -> Weight {
    let extensions: TxExtension = (
        (
            check_nonzero_sender::CheckNonZeroSender::<Runtime>::new(),
            frame_system::CheckSpecVersion::<Runtime>::new(),
            frame_system::CheckTxVersion::<Runtime>::new(),
            frame_system::CheckGenesis::<Runtime>::new(),
            check_mortality::CheckMortality::<Runtime>::from(Era::mortal(64, 0)),
            check_nonce::CheckNonce::<Runtime>::from(0),
            frame_system::CheckWeight::<Runtime>::new(),
        ),
        (
            ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::<Runtime>::new(),
            pallet_shield::CheckShieldedTxValidity::<Runtime>::new(),
            pallet_subtensor::SubtensorTransactionExtension::<Runtime>::new(),
            pallet_drand::drand_priority::DrandPriority::<Runtime>::new(),
            pallet_pq_keys::CheckPqBinding::<Runtime>::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(true),
    );
    extensions.weight(call)
}

fn max_normal_extrinsic() -> Weight {
    BlockWeights::get()
        .get(DispatchClass::Normal)
        .max_extrinsic
        .expect("normal extrinsics have a configured maximum")
}

fn assert_fits(label: &str, call_weight: Weight, ext_weight: Weight) {
    let total = call_weight.saturating_add(ext_weight);
    let max_ext = max_normal_extrinsic();
    assert!(
        total.all_lte(max_ext),
        "{label}: total weight {total:?} (call={call_weight:?} + ext={ext_weight:?}) exceeds Normal::max_extrinsic {max_ext:?}"
    );
}

#[test]
fn coldkey_swap_fits_under_normal_max_extrinsic_for_pq_hashed_evm_and_wrappers() {
    new_test_ext().execute_with(|| {
        type PqW = <Runtime as pallet_pq_keys::Config>::WeightInfo;
        type HashedW = <Runtime as pallet_hashed_accounts::Config>::WeightInfo;

        let dest = AccountId::new([7u8; 32]);
        let swap_calls = [
            (
                "swap_coldkey",
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_coldkey {
                    destination_coldkey: dest.clone(),
                }),
            ),
            (
                "swap_coldkey_announced",
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_coldkey_announced {
                    new_coldkey: dest.clone(),
                }),
            ),
        ];

        for (name, swap_call) in swap_calls {
            let swap_info = swap_call.get_dispatch_info();
            let swap_len = swap_call.encoded_size() as u32;
            let base_ext = base_extension_weight(&swap_call);

            // 1. SLH-DSA-SHAKE-128s (+ commitment reveal)
            let slh_ext = base_ext
                .saturating_add(PqW::slh_dsa_shake_128s_signature_verify(swap_len))
                .saturating_add(PqW::reveal_ml_dsa_commitment());
            assert_fits(
                &format!("{name} + SLH-DSA-SHAKE-128s"),
                swap_info.call_weight,
                slh_ext,
            );

            // 2. Gen-0 Hashed accounts (V1 Sr25519/Ed25519, ML-DSA-65, Falcon-512/1024)
            let v1_sr_ext = base_ext
                .saturating_add(HashedW::authorize(swap_len))
                .saturating_add(HashedW::register());
            let v1_ed_ext = base_ext
                .saturating_add(HashedW::authorize_ed25519(swap_len))
                .saturating_add(HashedW::register());
            let mldsa_gen0_ext = base_ext
                .saturating_add(
                    HashedW::authorize_mldsa65(swap_len)
                        .max(HashedW::authorize_mldsa65_invalid(swap_len)),
                )
                .saturating_add(HashedW::register_mldsa65());
            let falcon1024_gen0_ext = base_ext
                .saturating_add(
                    HashedW::authorize_falcon1024(swap_len)
                        .max(HashedW::authorize_falcon1024_invalid(swap_len)),
                )
                .saturating_add(HashedW::register_falcon());
            assert_fits(
                &format!("{name} + Hashed V1 Sr25519 gen0"),
                swap_info.call_weight,
                v1_sr_ext,
            );
            assert_fits(
                &format!("{name} + Hashed V1 Ed25519 gen0"),
                swap_info.call_weight,
                v1_ed_ext,
            );
            assert_fits(
                &format!("{name} + Hashed ML-DSA-65 gen0"),
                swap_info.call_weight,
                mldsa_gen0_ext,
            );
            assert_fits(
                &format!("{name} + Hashed Falcon-1024 gen0"),
                swap_info.call_weight,
                falcon1024_gen0_ext,
            );

            // 3. Hashed PQ EVM::call covering swap_coldkey precompile dispatch + intrinsic gas
            let swap_gas = <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(
                swap_info.call_weight,
            )
            .saturating_add(30_000);
            let evm_call_weight =
                <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(swap_gas, true)
                    .saturating_add(
                        <Runtime as pallet_evm::Config>::AddressMapping::extra_read_weight(),
                    );
            assert_fits(
                &format!("{name} + Hashed PQ EVM::call"),
                evm_call_weight,
                falcon1024_gen0_ext,
            );

            // 4. Single-layer Utility::as_protected_derivative with worst-case auth
            let one_layer =
                RuntimeCall::Utility(pallet_subtensor_utility::Call::as_protected_derivative {
                    index: 0,
                    call: Box::new(swap_call.clone()),
                });
            let one_layer_len = one_layer.encoded_size() as u32;
            let one_layer_ext = base_extension_weight(&one_layer)
                .saturating_add(PqW::slh_dsa_shake_128s_signature_verify(one_layer_len))
                .saturating_add(PqW::reveal_ml_dsa_commitment());
            assert_fits(
                &format!("{name} + Utility::as_protected_derivative + SLH"),
                one_layer.get_dispatch_info().call_weight,
                one_layer_ext,
            );

            // 5. Two-layer Hashed wrappers: as_protected_derivative(as_protected_derivative(swap))
            let two_layer =
                RuntimeCall::Utility(pallet_subtensor_utility::Call::as_protected_derivative {
                    index: 1,
                    call: Box::new(one_layer.clone()),
                });
            let two_layer_len = two_layer.encoded_size() as u32;
            let two_layer_ext = base_extension_weight(&two_layer)
                .saturating_add(
                    HashedW::authorize_falcon1024(two_layer_len)
                        .max(HashedW::authorize_falcon1024_invalid(two_layer_len)),
                )
                .saturating_add(HashedW::register_falcon());
            assert_fits(
                &format!("{name} + 2-layer as_protected_derivative + Hashed Falcon-1024 gen0"),
                two_layer.get_dispatch_info().call_weight,
                two_layer_ext,
            );

            // 6. Two-layer Proxy::proxy(Utility::as_protected_derivative(swap))
            let proxy_two_layer = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: sp_runtime::MultiAddress::Id(dest.clone()),
                force_proxy_type: None,
                call: Box::new(one_layer),
            });
            let proxy_len = proxy_two_layer.encoded_size() as u32;
            let proxy_ext = base_extension_weight(&proxy_two_layer)
                .saturating_add(
                    HashedW::authorize_mldsa65(proxy_len)
                        .max(HashedW::authorize_mldsa65_invalid(proxy_len)),
                )
                .saturating_add(HashedW::register_mldsa65());
            assert_fits(
                &format!("{name} + Proxy(as_protected_derivative) + Hashed ML-DSA-65 gen0"),
                proxy_two_layer.get_dispatch_info().call_weight,
                proxy_ext,
            );
        }
    });
}
