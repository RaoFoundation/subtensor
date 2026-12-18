//! Integration tests for `pallet_personhood` in the full runtime:
//! direct dispatch, `Utility::batch`, `Proxy::proxy` (`Any` allowed, restricted denied),
//! `swap_coldkey` isolation, EVM `Dispatch (0x06)` contract-origin writes, and
//! `PersonhoodPrecompile (2070)` `getAttestation` reads.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use codec::Encode;
use frame_support::{assert_noop, assert_ok, traits::fungible::InspectHold};
use node_subtensor_runtime::{
    AdminUtils, AttestationDeposit, Balances, BuildStorage, Personhood, Proxy, Runtime,
    RuntimeCall, RuntimeGenesisConfig, RuntimeHoldReason, RuntimeOrigin, SubtensorModule, System,
    Utility,
};
use pallet_admin_utils::PrecompileEnum;
use pallet_evm::{AddressMapping, Runner};
use pallet_personhood::{Attestation, Attestations, HoldReason};
use sp_core::{H160, U256};
use subtensor_runtime_common::{AccountId, ProxyType, TaoBalance, Token};

// Initcode deploying a 33-byte contract that forwards all calldata via `CALL` to
// `Dispatch` (0x06) and reverts if the inner call returns 0.
const DISPATCH_FORWARDER_INITCODE: &[u8] = &[
    // Initcode (12 bytes): CODECOPY(0, 12, 33); RETURN(0, 33)
    0x60, 0x21, 0x60, 0x0c, 0x60, 0x00, 0x39, 0x60, 0x21, 0x60, 0x00, 0xf3,
    // Runtime (33 bytes): CALLDATACOPY(0, 0, calldatasize);
    // CALL(gas, 0x06, 0, 0, calldatasize, 0, 0); JUMPI(0x1b); REVERT(0, 0); JUMPDEST; RETURN(0, 0)
    0x36, 0x60, 0x00, 0x60, 0x00, 0x37, 0x60, 0x00, 0x60, 0x00, 0x36, 0x60, 0x00, 0x60, 0x00, 0x60,
    0x06, 0x5a, 0xf1, 0x60, 0x1b, 0x57, 0x60, 0x00, 0x60, 0x00, 0xfd, 0x5b, 0x60, 0x00, 0x60, 0x00,
    0xf3,
];

const RAO: u64 = 1_000_000_000;

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis builds")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn fund(who: &AccountId, rao: u64) {
    let credit = SubtensorModule::mint_tao(rao.into());
    let _ = SubtensorModule::spend_tao(who, credit, rao.into());
}

#[test]
fn direct_batch_and_proxy_dispatch_enforce_authority() {
    new_test_ext().execute_with(|| {
        let attester = AccountId::new([0x11; 32]);
        let coldkey_a = AccountId::new([0x21; 32]);
        let coldkey_b = AccountId::new([0x22; 32]);
        let any_delegate = AccountId::new([0x31; 32]);
        let non_transfer_delegate = AccountId::new([0x32; 32]);
        fund(&attester, 10 * RAO);
        fund(&coldkey_a, RAO);
        fund(&any_delegate, RAO);
        fund(&non_transfer_delegate, RAO);

        // Batch attest two coldkeys for the same human.
        let person_id = [0xAA; 32];
        assert_ok!(Utility::batch_all(
            RuntimeOrigin::signed(attester.clone()),
            vec![
                RuntimeCall::Personhood(pallet_personhood::Call::attest {
                    coldkey: coldkey_a.clone(),
                    person_id,
                    expires_at: None,
                }),
                RuntimeCall::Personhood(pallet_personhood::Call::attest {
                    coldkey: coldkey_b.clone(),
                    person_id,
                    expires_at: Some(500),
                }),
            ],
        ));
        let deposit = AttestationDeposit::get();
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            TaoBalance::new(deposit.to_u64() * 2),
        );
        assert_eq!(
            Attestations::<Runtime>::get(&attester, &coldkey_a),
            Some(Attestation {
                person_id,
                expires_at: None,
                deposit,
            })
        );

        // Proxy: `Any` may dispatch Personhood calls; `NonTransfer` is denied.
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(attester.clone()),
            any_delegate.clone().into(),
            ProxyType::Any,
            0,
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(attester.clone()),
            non_transfer_delegate.clone().into(),
            ProxyType::NonTransfer,
            0,
        ));

        let revoke_call = Box::new(RuntimeCall::Personhood(pallet_personhood::Call::revoke {
            coldkey: coldkey_b.clone(),
        }));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(non_transfer_delegate),
            attester.clone().into(),
            None,
            revoke_call.clone(),
        ));
        // Filtered inner call fails cleanly; attestation remains intact.
        assert!(Attestations::<Runtime>::get(&attester, &coldkey_b).is_some());

        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(any_delegate),
            attester.clone().into(),
            None,
            revoke_call,
        ));
        assert!(Attestations::<Runtime>::get(&attester, &coldkey_b).is_none());
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            deposit,
        );

        // Coldkey unlinks itself; hold returns to attester.
        assert_ok!(Personhood::unlink(
            RuntimeOrigin::signed(coldkey_a.clone()),
            attester.clone(),
        ));
        assert!(Attestations::<Runtime>::get(&attester, &coldkey_a).is_none());
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            TaoBalance::ZERO,
        );
    });
}

#[test]
fn coldkey_swap_does_not_migrate_attestations() {
    new_test_ext().execute_with(|| {
        let attester = AccountId::new([0x41; 32]);
        let old_coldkey = AccountId::new([0x42; 32]);
        let new_coldkey = AccountId::new([0x43; 32]);
        fund(&attester, 10 * RAO);
        fund(&old_coldkey, 10 * RAO);

        let person_id = [0xBB; 32];
        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester.clone()),
            old_coldkey.clone(),
            person_id,
            None,
        ));

        // Direct coldkey swap moves funds from old to new without migrating attestations.
        assert_ok!(SubtensorModule::swap_coldkey(
            RuntimeOrigin::signed(old_coldkey.clone()),
            new_coldkey.clone(),
        ));

        assert!(Attestations::<Runtime>::get(&attester, &new_coldkey).is_none());
        assert_eq!(
            Attestations::<Runtime>::get(&attester, &old_coldkey).map(|a| a.person_id),
            Some(person_id)
        );
        // Attester can still revoke old_coldkey and reclaim its hold.
        assert_ok!(Personhood::revoke(
            RuntimeOrigin::signed(attester.clone()),
            old_coldkey.clone(),
        ));
        assert!(Attestations::<Runtime>::get(&attester, &old_coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            TaoBalance::ZERO,
        );

        // Attester swap: holds and attestations stay on the original attester account,
        // and subsequent unlink refunds the original attester (not the swap destination).
        let attester_dest = AccountId::new([0x44; 32]);
        fund(&attester_dest, RAO);
        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester.clone()),
            new_coldkey.clone(),
            person_id,
            None,
        ));
        assert_ok!(SubtensorModule::swap_coldkey(
            RuntimeOrigin::signed(attester.clone()),
            attester_dest.clone(),
        ));
        assert_eq!(
            Attestations::<Runtime>::get(&attester, &new_coldkey).map(|a| a.person_id),
            Some(person_id)
        );
        assert!(Attestations::<Runtime>::get(&attester_dest, &new_coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            AttestationDeposit::get(),
        );
        let free_before_unlink = Balances::free_balance(&attester);
        assert_ok!(Personhood::unlink(
            RuntimeOrigin::signed(new_coldkey.clone()),
            attester.clone(),
        ));
        assert_eq!(
            Balances::balance_on_hold(&RuntimeHoldReason::from(HoldReason::Attestation), &attester),
            TaoBalance::ZERO,
        );
        assert_eq!(
            Balances::free_balance(&attester),
            free_before_unlink + AttestationDeposit::get(),
        );
    });
}

#[test]
fn evm_dispatch_and_precompile_read_work_end_to_end() {
    new_test_ext().execute_with(|| {
        let caller_h160 = H160::from_low_u64_be(0xCAFE);
        let mapped_attester =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(caller_h160);
        let coldkey = AccountId::new([0x55; 32]);
        let person_id = [0xCC; 32];
        fund(&mapped_attester, 10 * RAO);

        // 1. Dispatch `Personhood::attest` through generic Dispatch precompile (0x06).
        let encoded_call = RuntimeCall::Personhood(pallet_personhood::Call::attest {
            coldkey: coldkey.clone(),
            person_id,
            expires_at: Some(100),
        })
        .encode();
        let dispatch_addr = H160::from_low_u64_be(6);
        let attest_info = <Runtime as pallet_evm::Config>::Runner::call(
            caller_h160,
            dispatch_addr,
            encoded_call,
            U256::zero(),
            500_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("Dispatch 0x06 attest call runs");
        assert!(
            attest_info.exit_reason.is_succeed(),
            "expected Dispatch 0x06 attest to succeed, got {:?}",
            attest_info.exit_reason
        );

        let stored = Attestations::<Runtime>::get(&mapped_attester, &coldkey)
            .expect("attestation written via Dispatch 0x06");
        assert_eq!(stored.person_id, person_id);
        assert_eq!(stored.expires_at, Some(100));
        assert_eq!(stored.deposit, AttestationDeposit::get());

        // 2. Read back via `IPersonhood` precompile (2070 / 0x...0816) using pallet_evm Runner.
        let selector = &sp_io::hashing::keccak_256(b"getAttestation(bytes32,bytes32)")[..4];
        let mut input = Vec::with_capacity(68);
        input.extend_from_slice(selector);
        input.extend_from_slice(&<[u8; 32]>::from(mapped_attester.clone()));
        input.extend_from_slice(&<[u8; 32]>::from(coldkey.clone()));

        let precompile_addr = H160::from_low_u64_be(2070);
        let info = <Runtime as pallet_evm::Config>::Runner::call(
            caller_h160,
            precompile_addr,
            input,
            U256::zero(),
            100_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("precompile call succeeds");
        assert_eq!(
            info.exit_reason,
            fp_evm::ExitReason::Succeed(fp_evm::ExitSucceed::Returned)
        );
        // ABI-encoded (bool true, bytes32 person_id, uint64 100) = 96 bytes.
        assert_eq!(info.value.len(), 96);
        assert_eq!(info.value[31], 1);
        assert_eq!(&info.value[32..64], &person_id);
        assert_eq!(
            u64::from_be_bytes(info.value[88..96].try_into().unwrap()),
            100
        );

        // 3. Revoke through Dispatch 0x06 and verify hold returns to zero.
        let revoke_call = RuntimeCall::Personhood(pallet_personhood::Call::revoke {
            coldkey: coldkey.clone(),
        })
        .encode();
        let revoke_info = <Runtime as pallet_evm::Config>::Runner::call(
            caller_h160,
            dispatch_addr,
            revoke_call,
            U256::zero(),
            500_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("Dispatch 0x06 revoke call runs");
        assert!(
            revoke_info.exit_reason.is_succeed(),
            "expected Dispatch 0x06 revoke to succeed, got {:?}",
            revoke_info.exit_reason
        );
        assert!(Attestations::<Runtime>::get(&mapped_attester, &coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(
                &RuntimeHoldReason::from(HoldReason::Attestation),
                &mapped_attester
            ),
            TaoBalance::ZERO,
        );
        assert_noop!(
            Personhood::revoke(RuntimeOrigin::signed(mapped_attester), coldkey),
            pallet_personhood::Error::<Runtime>::AttestationNotFound
        );

        // 4. Contract-origin dispatch: a deployed EVM contract invoking `Dispatch (0x06)`
        // attests under the *contract's* mapped AccountId and holds its own deposit.
        let create = <Runtime as pallet_evm::Config>::Runner::create(
            caller_h160,
            DISPATCH_FORWARDER_INITCODE.to_vec(),
            U256::zero(),
            500_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            true,
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("contract deployment runs");
        assert!(create.exit_reason.is_succeed());
        let contract_h160 = create.value;
        let contract_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(contract_h160);
        fund(&contract_account, 10 * RAO);

        let contract_coldkey = AccountId::new([0x66; 32]);
        let contract_person_id = [0xDD; 32];
        let contract_attest_call = RuntimeCall::Personhood(pallet_personhood::Call::attest {
            coldkey: contract_coldkey.clone(),
            person_id: contract_person_id,
            expires_at: Some(250),
        })
        .encode();
        let contract_exec = <Runtime as pallet_evm::Config>::Runner::call(
            caller_h160,
            contract_h160,
            contract_attest_call,
            U256::zero(),
            500_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("contract forward call runs");
        assert!(
            contract_exec.exit_reason.is_succeed(),
            "expected contract Dispatch 0x06 attest to succeed, got {:?}",
            contract_exec.exit_reason
        );
        assert_eq!(
            Attestations::<Runtime>::get(&contract_account, &contract_coldkey).map(|a| (
                a.person_id,
                a.expires_at,
                a.deposit
            )),
            Some((contract_person_id, Some(250), AttestationDeposit::get()))
        );
        assert_eq!(
            Balances::balance_on_hold(
                &RuntimeHoldReason::from(HoldReason::Attestation),
                &contract_account
            ),
            AttestationDeposit::get()
        );

        // 5. Toggling PrecompileEnum::Personhood disabled blocks IPersonhood (2070).
        assert_ok!(AdminUtils::sudo_toggle_evm_precompile(
            RuntimeOrigin::root(),
            PrecompileEnum::Personhood,
            false,
        ));
        let mut disabled_input = Vec::with_capacity(68);
        disabled_input.extend_from_slice(selector);
        disabled_input.extend_from_slice(&<[u8; 32]>::from(contract_account));
        disabled_input.extend_from_slice(&<[u8; 32]>::from(contract_coldkey));
        let disabled_info = <Runtime as pallet_evm::Config>::Runner::call(
            caller_h160,
            precompile_addr,
            disabled_input,
            U256::zero(),
            100_000,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("disabled precompile call runs");
        assert!(!disabled_info.exit_reason.is_succeed());
    });
}
