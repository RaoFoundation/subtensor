use frame_support::{
    assert_noop, assert_ok,
    traits::{StorePreimage, fungible::Mutate},
};
use node_subtensor_runtime::{
    AbsoluteMinimumContribution, Balances, Crowdloan, MinimumBlockDuration, MinimumDeposit,
    Preimage, Runtime, RuntimeCall, RuntimeOrigin, System,
};
use pallet_crowdloan::{Crowdloans, Error};
use subtensor_runtime_common::{AccountId, NetUid, Token};

fn registration_call() -> RuntimeCall {
    RuntimeCall::SubtensorModule(pallet_subtensor::Call::register_limit {
        netuid: NetUid::from(1),
        hotkey: AccountId::new([2; 32]),
        limit_price: u64::MAX,
    })
}

#[test]
fn crowdloan_rejects_direct_and_batched_burned_registration_before_storing() {
    sp_io::TestExternalities::default().execute_with(|| {
        System::set_block_number(1);
        let creator = AccountId::new([1; 32]);
        let deposit = MinimumDeposit::get();
        let minimum = AbsoluteMinimumContribution::get();
        let cap = deposit.saturating_add(minimum);
        let end = System::block_number() + MinimumBlockDuration::get();
        assert_ok!(Balances::mint_into(&creator, cap));

        let hotkey = AccountId::new([2; 32]);
        let burned = RuntimeCall::SubtensorModule(pallet_subtensor::Call::burned_register {
            netuid: NetUid::from(1),
            hotkey: hotkey.clone(),
        });
        let historical = RuntimeCall::SubtensorModule(pallet_subtensor::Call::register {
            netuid: NetUid::from(1),
            block_number: 0,
            nonce: 0,
            work: Vec::new(),
            hotkey,
            coldkey: creator.clone(),
        });
        let batched = RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
            calls: vec![registration_call()],
        });
        for call in [registration_call(), burned, historical, batched] {
            assert_noop!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator.clone()),
                    deposit,
                    minimum,
                    cap,
                    end,
                    Some(Box::new(call)),
                    None,
                ),
                Error::<Runtime>::FinalizationCallNotAllowed
            );
        }
    });
}

#[test]
#[allow(clippy::unwrap_used)]
fn stored_registration_from_before_the_rule_can_still_be_refunded() {
    sp_io::TestExternalities::default().execute_with(|| {
        System::set_block_number(1);
        let creator = AccountId::new([1; 32]);
        let contributor = AccountId::new([3; 32]);
        let deposit = MinimumDeposit::get();
        let minimum = AbsoluteMinimumContribution::get();
        let cap = deposit.saturating_add(minimum);
        let end = System::block_number() + MinimumBlockDuration::get();
        assert_ok!(Balances::mint_into(&creator, cap));
        assert_ok!(Balances::mint_into(&contributor, cap));

        let origin = RuntimeOrigin::signed(creator.clone());
        assert_ok!(Crowdloan::create(
            origin.clone(),
            deposit,
            minimum,
            cap,
            end,
            None,
            Some(creator),
        ));
        assert_ok!(Crowdloan::contribute(
            RuntimeOrigin::signed(contributor.clone()),
            0,
            minimum,
        ));
        pallet_subtensor::NetworksAdded::<Runtime>::insert(NetUid::from(1), true);
        let stored = Preimage::bound(registration_call()).unwrap();
        Crowdloans::<Runtime>::mutate(0, |loan| {
            let loan = loan.as_mut().unwrap();
            loan.target_address = None;
            loan.call = Some(stored);
        });

        assert_noop!(
            Crowdloan::finalize(origin.clone(), 0),
            Error::<Runtime>::FinalizationCallNotAllowed,
        );
        assert_ok!(Crowdloan::refund(origin, 0));
        assert_eq!(Balances::free_balance(&contributor), cap);
    });
}

#[test]
fn burned_registration_guard_survives_recreated_origin() {
    sp_io::TestExternalities::default().execute_with(|| {
        let creator = AccountId::new([1; 32]);
        let hotkey = AccountId::new([2; 32]);
        subtensor_runtime_common::crowdloan_context::with_finalization(|| {
            assert_noop!(
                node_subtensor_runtime::SubtensorModule::burned_register(
                    RuntimeOrigin::signed(creator),
                    NetUid::from(1),
                    hotkey,
                ),
                node_subtensor_runtime::SubtensorModule::fail_with_weight(
                    Error::<Runtime>::FinalizationCallNotAllowed,
                    node_subtensor_runtime::SubtensorModule::registration_precheck_weight(),
                )
            );
        });
        assert!(!subtensor_runtime_common::crowdloan_context::is_finalizing());
    });
}
