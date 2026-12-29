#![cfg(test)]
#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use frame_support::{
    StorageDoubleMap, assert_err, assert_noop, assert_ok,
    dispatch::{GetDispatchInfo, Pays, PostDispatchInfo},
    traits::{QueryPreimage, StorePreimage},
    weights::Weight,
};
use frame_system::pallet_prelude::BlockNumberFor;
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::TaoBalance;

use crate::{
    BalanceOf, CrowdloanId, CrowdloanInfo, mock::*, pallet as pallet_crowdloan, weights::WeightInfo,
};

#[test]
fn test_create_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id = 0;
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            // ensure the crowdloan is stored correctly
            let call = pallet_preimage::Pallet::<Test>::bound(*noop_call()).unwrap();
            assert_eq!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id),
                Some(CrowdloanInfo {
                    creator,
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    funds_account,
                    raised: deposit,
                    target_address: None,
                    call: Some(call),
                    finalized: false,
                    contributors_count: 1,
                })
            );
            // ensure the crowdloan account has the deposit
            assert_eq!(Balances::free_balance(funds_account), deposit);
            // ensure the creator has been deducted the deposit
            assert_eq!(
                Balances::free_balance(creator),
                TaoBalance::from(100) - deposit
            );
            // ensure the contributions have been updated
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::iter_prefix(crowdloan_id)
                    .collect::<Vec<_>>(),
                vec![(creator, deposit)]
            );
            // ensure the raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == deposit)
            );
            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Created {
                    crowdloan_id,
                    creator,
                    end,
                    cap,
                }
                .into()
            );
            // ensure next crowdloan id is incremented
            assert_eq!(
                pallet_crowdloan::NextCrowdloanId::<Test>::get(),
                crowdloan_id + 1
            );
        });
}

#[test]
fn test_create_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let deposit: BalanceOf<Test> = 50.into();
        let min_contribution: BalanceOf<Test> = 10.into();
        let cap: BalanceOf<Test> = 300.into();
        let end: BlockNumberFor<Test> = 50;

        assert_err!(
            Crowdloan::create(
                RuntimeOrigin::none(),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::create(
                RuntimeOrigin::root(),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_create_fails_if_deposit_is_too_low() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 20.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::DepositTooLow
            );
        });
}

#[test]
fn test_create_fails_if_cap_is_not_greater_than_deposit() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 40.into();
            let end: BlockNumberFor<Test> = 50;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::CapTooLow
            );
        });
}

#[test]
fn test_create_fails_if_min_contribution_is_too_low() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 5.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::MinimumContributionTooLow
            );
        });
}

#[test]
fn test_create_fails_if_call_and_target_address_are_provided() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;
            let target_address: AccountOf<Test> = U256::from(42);

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    Some(target_address),
                ),
                pallet_crowdloan::Error::<Test>::InvalidFinalizationConfig
            );
        });
}

#[test]
fn test_create_fails_if_call_and_target_address_are_missing() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    None,
                    None,
                ),
                pallet_crowdloan::Error::<Test>::InvalidFinalizationConfig
            );
        });
}

#[test]
fn test_set_max_contribution_fails_if_max_contribution_is_too_low() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let max_contribution: BalanceOf<Test> = 40.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            assert_err!(
                Crowdloan::set_max_contribution(
                    RuntimeOrigin::signed(creator),
                    0,
                    Some(max_contribution)
                ),
                pallet_crowdloan::Error::<Test>::MaximumContributionTooLow
            );
        });
}

#[test]
fn test_create_fails_if_end_is_in_the_past() {
    let current_block_number: BlockNumberFor<Test> = 10;

    TestState::default()
        .with_block_number(current_block_number)
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = current_block_number - 5;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::CannotEndInPast
            );
        });
}

#[test]
fn test_create_fails_if_block_duration_is_too_short() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 11;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::BlockDurationTooShort
            );
        });
}

#[test]
fn test_create_fails_if_block_duration_is_too_long() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 1000;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::BlockDurationTooLong
            );
        });
}

#[test]
fn test_create_fails_if_creator_has_insufficient_balance() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 200.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_err!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    deposit,
                    min_contribution,
                    cap,
                    end,
                    Some(noop_call()),
                    None
                ),
                pallet_crowdloan::Error::<Test>::InsufficientBalance
            );
        });
}

#[test]
fn test_contribute_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .with_balance(U256::from(2), 500.into())
        .with_balance(U256::from(3), 200.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;

            // only the creator has contributed so far
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );

            // first contribution to the crowdloan from creator
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: creator,
                    amount,
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, creator),
                Some(100.into())
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );
            assert_eq!(
                Balances::free_balance(creator),
                TaoBalance::from(200) - amount - initial_deposit
            );

            // second contribution to the crowdloan
            let contributor1: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 100.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor1),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: contributor1,
                    amount,
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor1),
                Some(100.into())
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 2)
            );
            assert_eq!(
                Balances::free_balance(contributor1),
                TaoBalance::from(500) - amount
            );

            // third contribution to the crowdloan
            let contributor2: AccountOf<Test> = U256::from(3);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor2),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: contributor2,
                    amount,
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor2),
                Some(50.into())
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 3)
            );
            assert_eq!(
                Balances::free_balance(contributor2),
                TaoBalance::from(200) - amount
            );

            // ensure the contributions are present in the funds account
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), 250.into());

            // ensure the crowdloan raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == 250.into())
            );
        });
}

#[test]
fn test_contribute_succeeds_if_contribution_will_make_the_raised_amount_exceed_the_cap() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .with_balance(U256::from(2), 500.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // first contribution to the crowdloan from creator
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: creator,
                    amount,
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, creator),
                Some(100.into())
            );
            assert_eq!(
                Balances::free_balance(creator),
                TaoBalance::from(200) - amount - initial_deposit
            );

            // second contribution to the crowdloan above the cap
            let contributor1: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 300.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor1),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: contributor1,
                    amount: 200.into(), // the amount is capped at the cap
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor1),
                Some(200.into())
            );
            assert_eq!(Balances::free_balance(contributor1), (500 - 200).into());

            // ensure the contributions are present in the crowdloan account up to the cap
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), 300.into());

            // ensure the crowdloan raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == 300.into())
            );
        });
}

#[test]
fn test_contribute_caps_amount_at_max_contribution() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .with_balance(U256::from(2), 500.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let max_contribution: BalanceOf<Test> = 120.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::set_max_contribution(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                Some(max_contribution)
            ));

            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 200.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor,
                    amount: max_contribution,
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor),
                Some(max_contribution)
            );
            assert_eq!(
                Balances::free_balance(contributor),
                TaoBalance::from(500) - max_contribution
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit + max_contribution)
            );

            assert_err!(
                Crowdloan::contribute(
                    RuntimeOrigin::signed(contributor),
                    crowdloan_id,
                    min_contribution
                ),
                pallet_crowdloan::Error::<Test>::MaxContributionReached
            );
        });
}

#[test]
fn test_contribute_can_be_capped_below_minimum_when_filling_cap() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .with_balance(U256::from(2), 100.into())
        .with_balance(U256::from(3), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 115.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;
            let first_contributor: AccountOf<Test> = U256::from(2);
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(first_contributor),
                crowdloan_id,
                60.into()
            ));

            let final_contributor: AccountOf<Test> = U256::from(3);
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(final_contributor),
                crowdloan_id,
                min_contribution
            ));

            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor: final_contributor,
                    amount: 5.into(),
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, final_contributor),
                Some(5.into())
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == cap)
            );
        });
}

#[test]
fn test_contribute_can_be_capped_below_minimum_when_reaching_max_contribution() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .with_balance(U256::from(2), 500.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let max_contribution: BalanceOf<Test> = 105.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::set_max_contribution(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                Some(max_contribution)
            ));

            let contributor: AccountOf<Test> = U256::from(2);
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                100.into()
            ));
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                min_contribution
            ));

            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Contributed {
                    crowdloan_id,
                    contributor,
                    amount: 5.into(),
                }
                .into()
            );
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor),
                Some(max_contribution)
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit + max_contribution)
            );
        });
}

#[test]
fn test_contribute_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;
        let amount: BalanceOf<Test> = 100.into();

        assert_err!(
            Crowdloan::contribute(RuntimeOrigin::none(), crowdloan_id, amount),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::contribute(RuntimeOrigin::root(), crowdloan_id, amount),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_contribute_fails_if_crowdloan_does_not_exist() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let contributor: AccountOf<Test> = U256::from(1);
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 20.into();

            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
            );
        });
}

#[test]
fn test_contribute_fails_if_contribution_period_ended() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run past the end of the crowdloan
            run_to_block(60);

            // contribute to the crowdloan
            let contributor: AccountOf<Test> = U256::from(2);
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 20.into();
            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::ContributionPeriodEnded
            );
        });
}

#[test]
fn test_contribute_fails_if_cap_has_been_raised() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 1000.into())
        .with_balance(U256::from(3), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // first contribution to the crowdloan fully raise the cap
            let crowdloan_id: CrowdloanId = 0;
            let contributor1: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = cap - initial_deposit;
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor1),
                crowdloan_id,
                amount
            ));

            // second contribution to the crowdloan
            let contributor2: AccountOf<Test> = U256::from(3);
            let amount: BalanceOf<Test> = 10.into();
            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor2), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::CapRaised
            );
        });
}

#[test]
fn test_contribute_fails_if_contribution_is_below_minimum_contribution() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // contribute to the crowdloan
            let contributor: AccountOf<Test> = U256::from(2);
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 5.into();
            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::ContributionTooLow
            );
        });
}

#[test]
fn test_contribute_fails_if_max_contributors_has_been_reached() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .with_balance(U256::from(3), 100.into())
        .with_balance(U256::from(4), 100.into())
        .with_balance(U256::from(5), 100.into())
        .with_balance(U256::from(6), 100.into())
        .with_balance(U256::from(7), 100.into())
        .with_balance(U256::from(8), 100.into())
        .with_balance(U256::from(9), 100.into())
        .with_balance(U256::from(10), 100.into())
        .with_balance(U256::from(11), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 1000.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // contribute to the crowdloan
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 20.into();
            for i in 2..=10 {
                let contributor: AccountOf<Test> = U256::from(i);
                assert_ok!(Crowdloan::contribute(
                    RuntimeOrigin::signed(contributor),
                    crowdloan_id,
                    amount
                ));
            }

            // Existing contributor can still top up at MaxContributors.
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(U256::from(2)),
                crowdloan_id,
                amount
            ));
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, U256::from(2)),
                Some(40.into())
            );

            // Brand-new contributor is rejected at MaxContributors.
            let contributor: AccountOf<Test> = U256::from(11);
            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::MaxContributorsReached
            );
        });
}

#[test]
fn test_contribute_fails_if_contributor_has_insufficient_balance() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 50.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // contribute to the crowdloan
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 100.into();

            assert_err!(
                Crowdloan::contribute(RuntimeOrigin::signed(contributor), crowdloan_id, amount),
                pallet_crowdloan::Error::<Test>::InsufficientBalance
            );
        });
}

#[test]
fn test_withdraw_from_contributor_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .with_balance(U256::from(3), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // contribute to the crowdloan
            let crowdloan_id: CrowdloanId = 0;

            let contributor1: AccountOf<Test> = U256::from(2);
            let amount1: BalanceOf<Test> = 100.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor1),
                crowdloan_id,
                amount1
            ));

            let contributor2: AccountOf<Test> = U256::from(3);
            let amount2: BalanceOf<Test> = 100.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor2),
                crowdloan_id,
                amount2
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // ensure the contributor count is correct
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 3)
            );

            // withdraw from contributor1
            assert_ok!(Crowdloan::withdraw(
                RuntimeOrigin::signed(contributor1),
                crowdloan_id
            ));
            // ensure the contributor1 contribution has been removed
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor1),
                None,
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 2)
            );
            // ensure the contributor1 has the correct amount
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(contributor1),
                100.into()
            );

            // withdraw from contributor2
            assert_ok!(Crowdloan::withdraw(
                RuntimeOrigin::signed(contributor2),
                crowdloan_id
            ));
            // ensure the contributor2 contribution has been removed
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor2),
                None,
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );
            // ensure the contributor2 has the correct amount
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(contributor2),
                100.into()
            );

            // ensure the crowdloan account has the correct amount
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), initial_deposit);
            // ensure the crowdloan raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit)
            );
        });
}

#[test]
fn test_withdraw_from_creator_with_contribution_over_deposit_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // contribute to the crowdloan as the creator
            let crowdloan_id: CrowdloanId = 0;

            let amount: BalanceOf<Test> = 100.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                amount
            ));

            // ensure the contributor count is correct
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );

            // withdraw
            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::withdraw(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // ensure the creator has the correct amount
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(creator),
                TaoBalance::from(200) - initial_deposit
            );
            // ensure the creator contribution has been removed
            assert_eq!(
                pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, creator),
                Some(initial_deposit),
            );
            // ensure the contributor count hasn't changed because deposit is kept
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );

            // ensure the crowdloan account has the correct amount
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), initial_deposit);
            // ensure the crowdloan raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit)
            );
        });
}
#[test]
fn test_withdraw_fails_from_creator_with_no_contribution_over_deposit() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 200.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // try to withdraw
            let crowdloan_id: CrowdloanId = 0;
            assert_err!(
                Crowdloan::withdraw(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::DepositCannotBeWithdrawn
            );

            // ensure the crowdloan account has the correct amount
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), initial_deposit);
            // ensure the crowdloan raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit)
            );
        });
}

#[test]
fn test_withdraw_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::withdraw(RuntimeOrigin::none(), crowdloan_id),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::withdraw(RuntimeOrigin::root(), crowdloan_id),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_withdraw_fails_if_crowdloan_does_not_exists() {
    TestState::default().build_and_execute(|| {
        let contributor: AccountOf<Test> = U256::from(1);
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::withdraw(RuntimeOrigin::signed(contributor), crowdloan_id),
            pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
        );
    });
}

#[test]
fn test_withdraw_fails_if_crowdloan_has_already_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 200.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // finalize the crowdloan
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try to withdraw
            assert_err!(
                Crowdloan::withdraw(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_withdraw_fails_if_no_contribution_exists() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 200.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // try to withdraw
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            assert_err!(
                Crowdloan::withdraw(RuntimeOrigin::signed(contributor), crowdloan_id),
                pallet_crowdloan::Error::<Test>::NoContribution
            );
        });
}

// PROTECTED_REGRESSION: finalize requires full settlement and preserves unsolicited deposits; changes require explicit human approval.
#[test]
fn test_finalize_requires_full_settlement_and_preserves_unsolicited_deposits() {
    for amount in [0u64, 50, 99, 100] {
        TestState::default()
            .with_balance(U256::from(1), 200.into())
            .with_balance(U256::from(2), 100.into())
            .build_and_execute(|| {
                let creator = U256::from(1);
                let contributor = U256::from(2);
                let dest = U256::from(42);
                assert_ok!(Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    50.into(),
                    10.into(),
                    100.into(),
                    50,
                    Some(Box::new(RuntimeCall::TestPallet(
                        pallet_test::Call::<Test>::transfer_some_funds {
                            dest,
                            amount: amount.into(),
                        },
                    ))),
                    None,
                ));
                assert_ok!(Crowdloan::contribute(
                    RuntimeOrigin::signed(contributor),
                    0,
                    50.into(),
                ));
                let before = pallet_crowdloan::Crowdloans::<Test>::get(0).unwrap();
                // An unsolicited deposit must neither count as settlement nor prevent it.
                assert_ok!(Balances::transfer_allow_death(
                    RuntimeOrigin::signed(creator),
                    before.funds_account,
                    7.into(),
                ));
                if amount < 100 {
                    frame_support::assert_noop!(
                        Crowdloan::finalize(RuntimeOrigin::signed(creator), 0),
                        pallet_crowdloan::Error::<Test>::FundsNotSettled,
                    );
                    assert_eq!(Balances::free_balance(before.funds_account), 107.into());
                    assert_eq!(Balances::free_balance(dest), 0.into());
                    assert_eq!(pallet_crowdloan::Crowdloans::<Test>::get(0), Some(before));
                    assert!(pallet_crowdloan::CurrentCrowdloanId::<Test>::get().is_none());
                    run_to_block(60);
                    assert_ok!(Crowdloan::withdraw(RuntimeOrigin::signed(contributor), 0));
                } else {
                    assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), 0));
                    assert_eq!(Balances::free_balance(before.funds_account), 7.into());
                    assert_eq!(Balances::free_balance(dest), 100.into());
                    assert!(
                        pallet_crowdloan::Crowdloans::<Test>::get(0)
                            .unwrap()
                            .finalized
                    );
                }
            });
    }
}

// PROTECTED_REGRESSION: finalize preserves inherited call filters; changes require explicit human approval.
#[test]
fn test_finalize_preserves_inherited_call_filters() {
    use frame_support::traits::OriginTrait;

    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator = U256::from(1);
            let call = Box::new(RuntimeCall::TestPallet(
                pallet_test::Call::<Test>::transfer_funds {
                    dest: U256::from(42),
                },
            ));
            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                50.into(),
                10.into(),
                100.into(),
                50,
                Some(call),
                None,
            ));
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(U256::from(2)),
                0,
                50.into(),
            ));

            let before = pallet_crowdloan::Crowdloans::<Test>::get(0);
            let events = System::events();
            let mut origin = RuntimeOrigin::signed(creator);
            origin.add_filter(|call| !matches!(call, RuntimeCall::TestPallet(_)));
            assert_err!(
                Crowdloan::finalize(origin, 0),
                frame_system::Error::<Test>::CallFiltered,
            );
            assert_eq!(pallet_crowdloan::Crowdloans::<Test>::get(0), before);
            assert_eq!(System::events(), events);
            assert!(pallet_crowdloan::CurrentCrowdloanId::<Test>::get().is_none());

            // A permitted stored call still executes through a filtered origin.
            let mut origin = RuntimeOrigin::signed(creator);
            origin.add_filter(|_| true);
            assert_ok!(Crowdloan::finalize(origin, 0));
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(0)
                    .unwrap()
                    .finalized
            );
            assert!(pallet_crowdloan::CurrentCrowdloanId::<Test>::get().is_none());
        });
}

#[test]
fn test_finalize_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let call = Box::new(RuntimeCall::TestPallet(
                pallet_test::Call::<Test>::transfer_funds {
                    dest: U256::from(42),
                },
            ));

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(call),
                None
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // finalize the crowdloan
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // ensure the transfer was a success from the dispatched call
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(U256::from(42)),
                100.into()
            );

            // ensure the crowdloan is marked as finalized
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.finalized)
            );

            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Finalized { crowdloan_id }.into()
            );

            // ensure the current crowdloan id was accessible from the dispatched call
            assert_eq!(
                pallet_test::PassedCrowdloanId::<Test>::get(),
                Some(crowdloan_id)
            );
        });
}

#[test]
fn test_finalize_succeeds_with_target_address() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let target_address: AccountOf<Test> = U256::from(42);

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                None,
                Some(target_address),
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // A transfer-only crowdloan does not reserve the stored-call budget.
            let base_weight = <Test as pallet_crowdloan::Config>::WeightInfo::finalize();
            assert_eq!(
                pallet_crowdloan::Pallet::<Test>::finalize_weight(crowdloan_id),
                base_weight
            );

            // finalize the crowdloan
            assert_eq!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                Ok(PostDispatchInfo {
                    actual_weight: Some(base_weight),
                    pays_fee: Pays::Yes,
                })
            );

            // ensure the target address has received the funds
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(target_address),
                100.into()
            );

            // ensure the crowdloan is marked as finalized
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.finalized)
            );

            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Finalized { crowdloan_id }.into()
            );
        })
}

#[test]
fn test_finalize_fails_if_call_and_target_address_are_provided() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            let target_address: AccountOf<Test> = U256::from(42);
            pallet_crowdloan::Crowdloans::<Test>::mutate(crowdloan_id, |crowdloan| {
                crowdloan.as_mut().unwrap().target_address = Some(target_address);
            });

            run_to_block(60);

            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidFinalizationConfig
            );

            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(target_address),
                0.into()
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| !c.finalized)
            );
        });
}

#[test]
fn test_finalize_fails_if_call_and_target_address_are_missing() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            run_to_block(10);

            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            pallet_crowdloan::Crowdloans::<Test>::mutate(crowdloan_id, |crowdloan| {
                crowdloan.as_mut().unwrap().call = None;
            });

            run_to_block(60);

            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidFinalizationConfig
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| !c.finalized)
            );
        });
}

#[test]
fn test_finalize_fails_if_bad_origin() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let crowdloan_id: CrowdloanId = 0;

            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::none(), crowdloan_id),
                DispatchError::BadOrigin
            );

            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::root(), crowdloan_id),
                DispatchError::BadOrigin
            );
        });
}

#[test]
fn test_finalize_fails_if_crowdloan_does_not_exist() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let crowdloan_id: CrowdloanId = 0;

            // try to finalize
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
            );
        });
}

#[test]
fn test_finalize_fails_if_not_creator_origin() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // try finalize the crowdloan
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(contributor), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidOrigin
            );
        });
}

#[test]
fn test_finalize_fails_if_crowdloan_cap_is_not_raised() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 49.into(); // below cap

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // try finalize the crowdloan
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::CapNotRaised
            );
        });
}

#[test]
fn test_finalize_fails_if_crowdloan_has_already_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // finalize the crowdloan
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try finalize the crowdloan a second time
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_finalize_fails_if_call_fails() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let call = Box::new(RuntimeCall::TestPallet(
                pallet_test::Call::<Test>::failing_extrinsic {},
            ));

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(call),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // try finalize the crowdloan
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_test::Error::<Test>::ShouldFail
            );
        });
}

#[test]
fn test_finalize_fails_if_another_finalize_is_in_progress() {
    TestState::default()
        .with_balance(U256::from(1), 300.into())
        .with_balance(U256::from(2), 300.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let contributor: AccountOf<Test> = U256::from(2);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let first_crowdloan_id: CrowdloanId = 0;
            let second_crowdloan_id: CrowdloanId = 1;

            let nested_finalize_call = Box::new(RuntimeCall::Crowdloan(pallet_crowdloan::Call::<
                Test,
            >::finalize {
                crowdloan_id: second_crowdloan_id,
            }));

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(nested_finalize_call),
                None,
            ));
            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            run_to_block(10);

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                first_crowdloan_id,
                50.into()
            ));
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                second_crowdloan_id,
                50.into()
            ));

            run_to_block(60);

            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), first_crowdloan_id),
                pallet_crowdloan::Error::<Test>::AlreadyFinalizing
            );

            assert_eq!(pallet_crowdloan::CurrentCrowdloanId::<Test>::get(), None);
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(first_crowdloan_id)
                    .is_some_and(|c| !c.finalized)
            );
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(second_crowdloan_id)
                    .is_some_and(|c| !c.finalized)
            );
        });
}

// The finalize `call` cannot re-enter `withdraw` on the same crowdloan: it is rejected and
// the extrinsic reverts, so no funds move and `raised` stays consistent with the real balance.
// PROTECTED_REGRESSION: finalize blocks reentrant withdraw; changes require explicit human approval.
#[test]
fn test_finalize_blocks_reentrant_withdraw() {
    TestState::default()
        .with_balance(U256::from(1), 200.into()) // creator
        .with_balance(U256::from(2), 200.into()) // contributor
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let contributor: AccountOf<Test> = U256::from(2);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let crowdloan_id: CrowdloanId = 0;

            // The finalize call re-enters `withdraw` on the same crowdloan.
            let reentrant_call = Box::new(RuntimeCall::Crowdloan(
                pallet_crowdloan::Call::<Test>::withdraw { crowdloan_id },
            ));

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(reentrant_call),
                None,
            ));
            run_to_block(10);

            // Creator contributes 30 over the deposit (total 80); contributor fills the cap.
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                30.into()
            ));
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                20.into()
            ));

            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(Balances::free_balance(funds_account), cap);
            let creator_balance_before = Balances::free_balance(creator);

            run_to_block(60);

            // Finalize dispatches the re-entrant withdraw, which is rejected with
            // `AlreadyFinalized`. Wrap in a storage layer to model the per-extrinsic
            // transaction the runtime applies in production, so the revert is observable.
            let outcome = frame_support::storage::with_storage_layer(|| {
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id)
            });
            assert_err!(outcome, pallet_crowdloan::Error::<Test>::AlreadyFinalized);

            // No funds were extracted and accounting is intact.
            assert_eq!(Balances::free_balance(creator), creator_balance_before);
            assert_eq!(Balances::free_balance(funds_account), cap);
            assert_eq!(pallet_crowdloan::CurrentCrowdloanId::<Test>::get(), None);
            let crowdloan = pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id).unwrap();
            assert!(!crowdloan.finalized);
            assert_eq!(crowdloan.raised, cap);

            // Contributor funds are not frozen: the contributor can still withdraw.
            assert_ok!(Crowdloan::withdraw(
                RuntimeOrigin::signed(contributor),
                crowdloan_id
            ));
            assert_eq!(Balances::free_balance(contributor), 200.into());
        });
}

// A re-entrant `refund` embedded as the finalize call is likewise rejected before moving funds.
// PROTECTED_REGRESSION: finalize blocks reentrant refund; changes require explicit human approval.
#[test]
fn test_finalize_blocks_reentrant_refund() {
    TestState::default()
        .with_balance(U256::from(1), 200.into()) // creator
        .with_balance(U256::from(2), 200.into()) // contributor
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let contributor: AccountOf<Test> = U256::from(2);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;
            let crowdloan_id: CrowdloanId = 0;

            let reentrant_call = Box::new(RuntimeCall::Crowdloan(
                pallet_crowdloan::Call::<Test>::refund { crowdloan_id },
            ));

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(reentrant_call),
                None,
            ));
            run_to_block(10);

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                30.into()
            ));
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                20.into()
            ));

            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            run_to_block(60);

            // The re-entrant refund hits the `finalized` guard before transferring anything.
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
            assert_eq!(Balances::free_balance(funds_account), cap);
        });
}

#[test]
fn test_refund_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .with_balance(U256::from(3), 100.into())
        .with_balance(U256::from(4), 100.into())
        .with_balance(U256::from(5), 100.into())
        .with_balance(U256::from(6), 100.into())
        .with_balance(U256::from(7), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 400.into();
            let end: BlockNumberFor<Test> = 50;
            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // make 6 contributions to reach 350 raised amount (initial deposit + contributions)
            let crowdloan_id: CrowdloanId = 0;
            let amount: BalanceOf<Test> = 50.into();
            for i in 2..8 {
                let contributor: AccountOf<Test> = U256::from(i);
                assert_ok!(Crowdloan::contribute(
                    RuntimeOrigin::signed(contributor),
                    crowdloan_id,
                    amount
                ));
            }

            // ensure the contributor count is correct
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 7)
            );

            // run some more blocks before the end of the contribution period
            run_to_block(20);

            //  first round of refund
            assert_ok!(Crowdloan::refund(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // ensure the contributor count is correct, we processed 5 refunds
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 2)
            );

            // ensure the crowdloan account has the correct amount
            let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
            assert_eq!(
                Balances::free_balance(funds_account),
                TaoBalance::from(350) - TaoBalance::from(5) * amount
            );
            // ensure raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id).is_some_and(
                    |c| c.raised == TaoBalance::from(350) - TaoBalance::from(5) * amount
                )
            );
            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::PartiallyRefunded { crowdloan_id }.into()
            );

            // run some more blocks past the end of the contribution period
            run_to_block(70);

            //  second round of refund
            assert_ok!(Crowdloan::refund(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // ensure the contributor count is correct, we processed 1 more refund
            // keeping deposit
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );

            // ensure the crowdloan account has the correct amount
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(funds_account),
                initial_deposit
            );
            // ensure the raised amount is updated correctly
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.raised == initial_deposit)
            );

            // ensure creator has the correct amount
            assert_eq!(
                pallet_balances::Pallet::<Test>::free_balance(creator),
                initial_deposit
            );

            // ensure each contributor has been refunded and  removed from the crowdloan
            for i in 2..8 {
                let contributor: AccountOf<Test> = U256::from(i);
                assert_eq!(
                    pallet_balances::Pallet::<Test>::free_balance(contributor),
                    100.into()
                );
                assert_eq!(
                    pallet_crowdloan::Contributions::<Test>::get(crowdloan_id, contributor),
                    None,
                );
            }

            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::AllRefunded { crowdloan_id }.into()
            );
        })
}

#[test]
fn test_refund_fails_if_bad_or_invalid_origin() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let crowdloan_id: CrowdloanId = 0;
            let creator: AccountOf<Test> = U256::from(1);
            let initial_deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;
            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                initial_deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            assert_err!(
                Crowdloan::refund(RuntimeOrigin::none(), crowdloan_id),
                DispatchError::BadOrigin
            );

            assert_err!(
                Crowdloan::refund(RuntimeOrigin::root(), crowdloan_id),
                DispatchError::BadOrigin
            );

            // run some blocks
            run_to_block(60);

            // try to refund
            let unknown_contributor: AccountOf<Test> = U256::from(2);
            assert_err!(
                Crowdloan::refund(RuntimeOrigin::signed(unknown_contributor), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidOrigin,
            );
        });
}

#[test]
fn test_refund_fails_if_crowdloan_does_not_exist() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let crowdloan_id: CrowdloanId = 0;

            assert_err!(
                Crowdloan::refund(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
            );
        });
}

#[test]
fn test_dissolve_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::set_max_contribution(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                Some(cap)
            ));

            // run some blocks past end
            run_to_block(60);

            // ensure the contributor count is correct
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.contributors_count == 1)
            );

            // dissolve the crowdloan
            assert_ok!(Crowdloan::dissolve(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // ensure the crowdloan is removed from the crowdloans map
            assert!(pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id).is_none());

            // ensure the contributions are removed
            assert!(!pallet_crowdloan::Contributions::<Test>::contains_prefix(
                crowdloan_id
            ));

            // ensure the maximum contribution is removed
            assert!(pallet_crowdloan::MaxContributions::<Test>::get(crowdloan_id).is_none());

            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::Dissolved { crowdloan_id }.into()
            )
        });
}

#[test]
fn test_dissolve_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::dissolve(RuntimeOrigin::none(), crowdloan_id),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::dissolve(RuntimeOrigin::root(), crowdloan_id),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_dissolve_fails_if_crowdloan_does_not_exist() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;
        assert_err!(
            Crowdloan::dissolve(RuntimeOrigin::signed(U256::from(1)), crowdloan_id),
            pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
        );
    });
}

#[test]
fn test_dissolve_fails_if_crowdloan_has_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();

            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some more blocks past the end of the contribution period
            run_to_block(60);

            // finalize the crowdloan
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try dissolve the crowdloan
            assert_err!(
                Crowdloan::dissolve(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_dissolve_fails_if_origin_is_not_creator() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;

            // try dissolve the crowdloan
            assert_err!(
                Crowdloan::dissolve(RuntimeOrigin::signed(U256::from(2)), crowdloan_id),
                pallet_crowdloan::Error::<Test>::InvalidOrigin
            );
        });
}

#[test]
fn test_dissolve_fails_if_not_everyone_has_been_refunded() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // run some blocks
            run_to_block(10);

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some blocks
            run_to_block(10);

            // try to dissolve the crowdloan
            let crowdloan_id = 0;
            assert_err!(
                Crowdloan::dissolve(RuntimeOrigin::signed(creator), crowdloan_id),
                pallet_crowdloan::Error::<Test>::NotReadyToDissolve
            );
        });
}

#[test]
fn test_update_min_contribution_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            // create a crowdloan
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_min_contribution: BalanceOf<Test> = 20.into();

            // update the min contribution
            assert_ok!(Crowdloan::update_min_contribution(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                new_min_contribution
            ));

            // ensure the min contribution is updated
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.min_contribution == new_min_contribution)
            );
            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::MinContributionUpdated {
                    crowdloan_id,
                    new_min_contribution
                }
                .into()
            );
        });
}

#[test]
fn test_update_min_contribution_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_min_contribution(RuntimeOrigin::none(), crowdloan_id, 20.into()),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::update_min_contribution(RuntimeOrigin::root(), crowdloan_id, 20.into()),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_update_min_contribution_fails_if_crowdloan_does_not_exist() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_min_contribution(
                RuntimeOrigin::signed(U256::from(1)),
                crowdloan_id,
                20.into()
            ),
            pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
        );
    });
}

#[test]
fn test_update_min_contribution_fails_if_crowdloan_has_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some blocks
            run_to_block(50);

            // finalize the crowdloan
            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try update the min contribution
            let new_min_contribution: BalanceOf<Test> = 20.into();
            assert_err!(
                Crowdloan::update_min_contribution(
                    RuntimeOrigin::signed(creator),
                    crowdloan_id,
                    new_min_contribution
                ),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_update_min_contribution_fails_if_not_creator() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_min_contribution: BalanceOf<Test> = 20.into();

            // try update the min contribution
            assert_err!(
                Crowdloan::update_min_contribution(
                    RuntimeOrigin::signed(U256::from(2)),
                    crowdloan_id,
                    new_min_contribution
                ),
                pallet_crowdloan::Error::<Test>::InvalidOrigin
            );
        });
}

#[test]
fn test_update_min_contribution_fails_if_new_min_contribution_is_too_low() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_min_contribution: BalanceOf<Test> = 9.into();

            // try update the min contribution
            assert_err!(
                Crowdloan::update_min_contribution(
                    RuntimeOrigin::signed(creator),
                    crowdloan_id,
                    new_min_contribution
                ),
                pallet_crowdloan::Error::<Test>::MinimumContributionTooLow
            );
        });
}

#[test]
fn test_update_min_contribution_fails_if_new_min_contribution_exceeds_max_contribution() {
    TestState::default()
        .with_balance(U256::from(1), 200.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let max_contribution: BalanceOf<Test> = 60.into();
            let cap: BalanceOf<Test> = 300.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::set_max_contribution(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                Some(max_contribution)
            ));

            assert_err!(
                Crowdloan::update_min_contribution(
                    RuntimeOrigin::signed(creator),
                    crowdloan_id,
                    70.into()
                ),
                pallet_crowdloan::Error::<Test>::MinimumContributionTooHigh
            );
        });
}

#[test]
fn test_update_end_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_end: BlockNumberFor<Test> = 60;

            // update the end
            assert_ok!(Crowdloan::update_end(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                new_end
            ));

            // ensure the end is updated
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.end == new_end)
            );
            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::EndUpdated {
                    crowdloan_id,
                    new_end
                }
                .into()
            );
        });
}

#[test]
fn test_update_end_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_end(RuntimeOrigin::none(), crowdloan_id, 60),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::update_end(RuntimeOrigin::root(), crowdloan_id, 60),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_update_end_fails_if_crowdloan_does_not_exist() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_end(RuntimeOrigin::signed(U256::from(1)), crowdloan_id, 60),
            pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
        );
    });
}

#[test]
fn test_update_end_fails_if_crowdloan_has_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;

            // some contribution
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some blocks
            run_to_block(60);

            // finalize the crowdloan
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try update the end
            let new_end: BlockNumberFor<Test> = 60;
            assert_err!(
                Crowdloan::update_end(RuntimeOrigin::signed(creator), crowdloan_id, new_end),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_update_end_fails_if_not_creator() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_end: BlockNumberFor<Test> = 60;

            // try update the end
            assert_err!(
                Crowdloan::update_end(RuntimeOrigin::signed(U256::from(2)), crowdloan_id, new_end),
                pallet_crowdloan::Error::<Test>::InvalidOrigin
            );
        });
}

#[test]
fn test_update_end_fails_if_new_end_is_in_past() {
    TestState::default()
        .with_block_number(50)
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 100;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_end: BlockNumberFor<Test> = 40;

            // try update the end to a past block number
            assert_err!(
                Crowdloan::update_end(RuntimeOrigin::signed(creator), crowdloan_id, new_end),
                pallet_crowdloan::Error::<Test>::CannotEndInPast
            );
        });
}

#[test]
fn test_update_end_fails_if_block_duration_is_too_short() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // run some blocks
            run_to_block(50);

            let crowdloan_id: CrowdloanId = 0;
            let new_end: BlockNumberFor<Test> = 51;

            // try update the end to a block number that is too long
            assert_err!(
                Crowdloan::update_end(RuntimeOrigin::signed(creator), crowdloan_id, new_end),
                pallet_crowdloan::Error::<Test>::BlockDurationTooShort
            );
        });
}

#[test]
fn test_update_end_fails_if_block_duration_is_too_long() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            let crowdloan_id: CrowdloanId = 0;
            let new_end: BlockNumberFor<Test> = 1000;

            // try update the end to a block number that is too long
            assert_err!(
                Crowdloan::update_end(RuntimeOrigin::signed(creator), crowdloan_id, new_end),
                pallet_crowdloan::Error::<Test>::BlockDurationTooLong
            );
        });
}

#[test]
fn test_update_cap_succeeds() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // try update the cap
            let crowdloan_id: CrowdloanId = 0;
            let new_cap: BalanceOf<Test> = 200.into();
            assert_ok!(Crowdloan::update_cap(
                RuntimeOrigin::signed(creator),
                crowdloan_id,
                new_cap
            ));

            // ensure the cap is updated
            assert!(
                pallet_crowdloan::Crowdloans::<Test>::get(crowdloan_id)
                    .is_some_and(|c| c.cap == new_cap)
            );
            // ensure the event is emitted
            assert_eq!(
                last_event(),
                pallet_crowdloan::Event::<Test>::CapUpdated {
                    crowdloan_id,
                    new_cap
                }
                .into()
            );
        });
}

#[test]
fn test_update_cap_fails_if_bad_origin() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_cap(RuntimeOrigin::none(), crowdloan_id, 200.into()),
            DispatchError::BadOrigin
        );

        assert_err!(
            Crowdloan::update_cap(RuntimeOrigin::root(), crowdloan_id, 200.into()),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn test_update_cap_fails_if_crowdloan_does_not_exist() {
    TestState::default().build_and_execute(|| {
        let crowdloan_id: CrowdloanId = 0;

        assert_err!(
            Crowdloan::update_cap(
                RuntimeOrigin::signed(U256::from(1)),
                crowdloan_id,
                200.into()
            ),
            pallet_crowdloan::Error::<Test>::InvalidCrowdloanId
        );
    });
}

#[test]
fn test_update_cap_fails_if_crowdloan_has_been_finalized() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(Box::new(RuntimeCall::TestPallet(
                    pallet_test::Call::<Test>::transfer_funds {
                        dest: U256::from(42)
                    },
                ))),
                None,
            ));

            // some contribution
            let crowdloan_id: CrowdloanId = 0;
            let contributor: AccountOf<Test> = U256::from(2);
            let amount: BalanceOf<Test> = 50.into();
            assert_ok!(Crowdloan::contribute(
                RuntimeOrigin::signed(contributor),
                crowdloan_id,
                amount
            ));

            // run some blocks
            run_to_block(60);

            // finalize the crowdloan
            let crowdloan_id: CrowdloanId = 0;
            assert_ok!(Crowdloan::finalize(
                RuntimeOrigin::signed(creator),
                crowdloan_id
            ));

            // try update the cap
            let new_cap: BalanceOf<Test> = 200.into();
            assert_err!(
                Crowdloan::update_cap(RuntimeOrigin::signed(creator), crowdloan_id, new_cap),
                pallet_crowdloan::Error::<Test>::AlreadyFinalized
            );
        });
}

#[test]
fn test_update_cap_fails_if_not_creator() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .with_balance(U256::from(2), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // try update the cap
            let crowdloan_id: CrowdloanId = 0;
            let new_cap: BalanceOf<Test> = 200.into();
            assert_err!(
                Crowdloan::update_cap(RuntimeOrigin::signed(U256::from(2)), crowdloan_id, new_cap),
                pallet_crowdloan::Error::<Test>::InvalidOrigin
            );
        });
}

#[test]
fn test_update_cap_fails_if_new_cap_is_too_low() {
    TestState::default()
        .with_balance(U256::from(1), 100.into())
        .build_and_execute(|| {
            let creator: AccountOf<Test> = U256::from(1);
            let deposit: BalanceOf<Test> = 50.into();
            let min_contribution: BalanceOf<Test> = 10.into();
            let cap: BalanceOf<Test> = 100.into();
            let end: BlockNumberFor<Test> = 50;

            assert_ok!(Crowdloan::create(
                RuntimeOrigin::signed(creator),
                deposit,
                min_contribution,
                cap,
                end,
                Some(noop_call()),
                None,
            ));

            // try update the cap
            let crowdloan_id: CrowdloanId = 0;
            let new_cap: BalanceOf<Test> = 49.into();
            assert_err!(
                Crowdloan::update_cap(RuntimeOrigin::signed(creator), crowdloan_id, new_cap),
                pallet_crowdloan::Error::<Test>::CapTooLow
            );
        });
}

fn weighted_call(
    settle_to: Option<U256>,
    declared_weight: Option<Weight>,
    actual_weight: Option<Weight>,
    pays_fee: Pays,
    payload: Vec<u8>,
) -> Box<RuntimeCall> {
    Box::new(RuntimeCall::TestPallet(
        pallet_test::Call::weighted_action {
            settle_to,
            declared_weight,
            actual_weight,
            pays_fee,
            payload,
        },
    ))
}

fn create_crowdloan(creator: U256, call: Box<RuntimeCall>) -> CrowdloanId {
    let id = pallet_crowdloan::NextCrowdloanId::<Test>::get();
    assert_ok!(Crowdloan::create(
        RuntimeOrigin::signed(creator),
        50.into(),
        10.into(),
        100.into(),
        50,
        Some(call),
        None,
    ));
    id
}

fn fund(contributor: U256, id: CrowdloanId) {
    assert_ok!(Crowdloan::contribute(
        RuntimeOrigin::signed(contributor),
        id,
        50.into()
    ));
}

#[test]
fn test_finalize_static_weight_cap_and_post_dispatch_refund() {
    let max_call = pallet_crowdloan::Pallet::<Test>::max_finalize_call_weight();

    TestState::default()
        .with_balance(U256::from(1), 500.into())
        .with_balance(U256::from(2), 500.into())
        .build_and_execute(|| {
            // A crowdloan that does not exist yet may be created with a call in the same batch.
            let finalize_info =
                RuntimeCall::Crowdloan(pallet_crowdloan::Call::finalize { crowdloan_id: 999 })
                    .get_dispatch_info();
            assert_eq!(finalize_info.call_weight, max_call);
            assert_eq!(finalize_info.pays_fee, Pays::Yes);

            let (creator, contributor, dest) = (U256::from(1), U256::from(2), U256::from(42));
            let too_heavy = max_call.saturating_add(Weight::from_parts(1, 0));

            // create rejects calls exceeding the static finalize budget.
            assert_noop!(
                Crowdloan::create(
                    RuntimeOrigin::signed(creator),
                    50.into(),
                    10.into(),
                    100.into(),
                    50,
                    Some(weighted_call(
                        Some(dest),
                        Some(too_heavy),
                        None,
                        Pays::Yes,
                        vec![]
                    )),
                    None,
                ),
                pallet_crowdloan::Error::<Test>::CallWeightExceeded
            );

            // Call that fits at create, then grows dynamically past max_call, is rejected before dispatch.
            let initial = Weight::from_parts(10_000_000_000, 1_024);
            pallet_test::DynamicCallWeight::<Test>::put(initial);
            let id = create_crowdloan(
                creator,
                weighted_call(Some(dest), None, None, Pays::Yes, vec![]),
            );
            fund(contributor, id);

            pallet_test::DynamicCallWeight::<Test>::put(too_heavy);
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), id),
                pallet_crowdloan::Error::<Test>::CallWeightExceeded
            );
            assert!(pallet_test::PassedCrowdloanId::<Test>::get().is_none());

            // Within budget succeeds and refunds unused inner weight while keeping Pays::Yes.
            let actual_inner = Weight::from_parts(4_000_000_000, 512);
            let id = create_crowdloan(
                creator,
                weighted_call(
                    Some(dest),
                    Some(initial),
                    Some(actual_inner),
                    Pays::No,
                    vec![0xAB; 256],
                ),
            );
            fund(contributor, id);
            let bounded = pallet_crowdloan::Crowdloans::<Test>::get(id)
                .unwrap()
                .call
                .unwrap();
            let preimage_weight = pallet_crowdloan::Pallet::<Test>::preimage_lookup_weight(
                bounded.lookup_len().unwrap(),
            );
            assert_eq!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), id).unwrap(),
                PostDispatchInfo {
                    actual_weight: Some(pallet_crowdloan::Pallet::<Test>::call_dispatch_weight(
                        preimage_weight,
                        actual_inner,
                    )),
                    pays_fee: Pays::Yes,
                }
            );
            assert!(!Preimage::have(&bounded));

            // Failed finalize (FundsNotSettled) never refunds weight.
            let id = create_crowdloan(
                creator,
                weighted_call(None, Some(initial), None, Pays::Yes, vec![]),
            );
            fund(contributor, id);
            assert_err!(
                Crowdloan::finalize(RuntimeOrigin::signed(creator), id),
                pallet_crowdloan::Error::<Test>::FundsNotSettled
            );
        });
}

// PROTECTED_REGRESSION: dissolving one crowdloan must not drop a preimage another crowdloan still needs to finalize; changes require explicit human approval.
#[test]
fn test_shared_lookup_preimage_refcounting() {
    use codec::Encode;
    use sp_runtime::traits::Hash;

    TestState::default()
        .with_balance(U256::from(1), 600.into())
        .with_balance(U256::from(2), 600.into())
        .with_balance(U256::from(3), 100.into())
        .build_and_execute(|| {
            let (creator, contributor, depositor, dest) =
                (U256::from(1), U256::from(2), U256::from(3), U256::from(42));
            let shared = |byte: u8| {
                weighted_call(
                    Some(dest),
                    Some(Weight::from_parts(10_000_000_000, 1_024)),
                    None,
                    Pays::Yes,
                    vec![byte; 256],
                )
            };
            let stored_call = |id| {
                pallet_crowdloan::Crowdloans::<Test>::get(id)
                    .unwrap()
                    .call
                    .unwrap()
            };

            // Two crowdloans sharing a fresh >128B call: dissolving one leaves the other intact.
            let (a, b) = (
                create_crowdloan(creator, shared(0xCC)),
                create_crowdloan(creator, shared(0xCC)),
            );
            let bounded = stored_call(a);
            assert!(bounded.lookup_needed() && Preimage::have(&bounded));
            assert_ok!(Crowdloan::dissolve(RuntimeOrigin::signed(creator), b));
            assert!(Preimage::have(&bounded));
            fund(contributor, a);
            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), a));
            assert_eq!(Balances::free_balance(dest), 100.into());
            assert!(!Preimage::have(&bounded));

            // Pre-existing Unrequested preimage stays available for its original depositor.
            let pre_noted = shared(0xEE);
            let encoded = pre_noted.encode();
            let hash = <Test as frame_system::Config>::Hashing::hash(&encoded);
            assert_ok!(Preimage::note_preimage(
                RuntimeOrigin::signed(depositor),
                encoded
            ));
            let (c, d) = (
                create_crowdloan(creator, pre_noted.clone()),
                create_crowdloan(creator, pre_noted),
            );
            let bounded_pre = stored_call(c);
            assert_ok!(Crowdloan::dissolve(RuntimeOrigin::signed(creator), d));
            assert!(Preimage::have(&bounded_pre));
            fund(contributor, c);
            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), c));
            assert_eq!(Balances::free_balance(dest), 200.into());
            assert!(Preimage::have(&bounded_pre));
            assert_ok!(Preimage::unnote_preimage(
                RuntimeOrigin::signed(depositor),
                hash
            ));
            assert!(!Preimage::have(&bounded_pre));
        });
}

/// Insert a crowdloan that mimics the pre-upgrade `bound()` path: the call is stored as a
/// Lookup without a per-crowdloan `pick()` reference and without a `PreimageOwned` entry.
fn insert_legacy_crowdloan(
    creator: U256,
    call: RuntimeCall,
    deposit: BalanceOf<Test>,
    cap: BalanceOf<Test>,
    end: BlockNumberFor<Test>,
) -> CrowdloanId {
    let crowdloan_id = pallet_crowdloan::NextCrowdloanId::<Test>::get();
    pallet_crowdloan::NextCrowdloanId::<Test>::put(crowdloan_id + 1);

    let funds_account = pallet_crowdloan::Pallet::<Test>::funds_account(crowdloan_id);
    System::inc_providers(&funds_account);

    // `bound` notes the bytes once without incrementing a per-crowdloan request count.
    // A second crowdloan with the same call reuses that single shared status entry.
    let bounded = pallet_preimage::Pallet::<Test>::bound(call).unwrap();
    assert!(
        bounded.lookup_needed(),
        "legacy shared-preimage tests require a non-inline call"
    );

    assert_ok!(Balances::transfer_allow_death(
        RuntimeOrigin::signed(creator),
        funds_account,
        deposit,
    ));

    pallet_crowdloan::Crowdloans::<Test>::insert(
        crowdloan_id,
        CrowdloanInfo {
            creator,
            deposit,
            min_contribution: 10.into(),
            end,
            cap,
            funds_account,
            raised: deposit,
            target_address: None,
            call: Some(bounded),
            finalized: false,
            contributors_count: 1,
        },
    );
    pallet_crowdloan::Contributions::<Test>::insert(crowdloan_id, creator, deposit);

    assert!(
        pallet_crowdloan::PreimageOwned::<Test>::get(crowdloan_id).is_none(),
        "legacy crowdloans must not have PreimageOwned entries"
    );

    crowdloan_id
}

#[test]
fn test_legacy_shared_preimage_survives_first_dissolve_and_finalize() {
    TestState::default()
        .with_balance(U256::from(1), 600.into())
        .with_balance(U256::from(2), 600.into())
        .build_and_execute(|| {
            let (creator, contributor, dest) = (U256::from(1), U256::from(2), U256::from(42));
            let shared = || {
                weighted_call(
                    Some(dest),
                    Some(Weight::from_parts(10_000_000_000, 1_024)),
                    None,
                    Pays::Yes,
                    vec![0xAA; 256],
                )
            };

            // Two legacy crowdloans sharing one `bound()` preimage, with no PreimageOwned flags.
            let a = insert_legacy_crowdloan(creator, *shared(), 50.into(), 100.into(), 50);
            let b = insert_legacy_crowdloan(creator, *shared(), 50.into(), 100.into(), 50);
            let bounded = pallet_crowdloan::Crowdloans::<Test>::get(a)
                .unwrap()
                .call
                .unwrap();
            assert!(Preimage::have(&bounded));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(a).is_none());
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(b).is_none());

            // Dissolving the first must not delete the shared preimage.
            assert_ok!(Crowdloan::dissolve(RuntimeOrigin::signed(creator), a));
            assert!(Preimage::have(&bounded));

            // The second can still finalize and settle funds.
            fund(contributor, b);
            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), b));
            assert_eq!(Balances::free_balance(dest), 100.into());
            // Legacy path never acquired a pick() reference, so the noted preimage remains.
            assert!(Preimage::have(&bounded));
        });
}

#[test]
fn test_legacy_shared_preimage_survives_first_finalize() {
    TestState::default()
        .with_balance(U256::from(1), 600.into())
        .with_balance(U256::from(2), 600.into())
        .build_and_execute(|| {
            let (creator, contributor, dest) = (U256::from(1), U256::from(2), U256::from(42));
            let shared = || {
                weighted_call(
                    Some(dest),
                    Some(Weight::from_parts(10_000_000_000, 1_024)),
                    None,
                    Pays::Yes,
                    vec![0xBB; 256],
                )
            };

            let a = insert_legacy_crowdloan(creator, *shared(), 50.into(), 100.into(), 50);
            let b = insert_legacy_crowdloan(creator, *shared(), 50.into(), 100.into(), 50);
            let bounded = pallet_crowdloan::Crowdloans::<Test>::get(a)
                .unwrap()
                .call
                .unwrap();
            assert!(Preimage::have(&bounded));

            fund(contributor, a);
            fund(contributor, b);

            // Finalizing the first must leave the shared preimage for the second.
            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), a));
            assert_eq!(Balances::free_balance(dest), 100.into());
            assert!(Preimage::have(&bounded));

            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), b));
            assert_eq!(Balances::free_balance(dest), 200.into());
            assert!(Preimage::have(&bounded));
        });
}

#[test]
fn test_new_shared_preimage_refcount_across_finalize_and_dissolve() {
    TestState::default()
        .with_balance(U256::from(1), 800.into())
        .with_balance(U256::from(2), 800.into())
        .build_and_execute(|| {
            let (creator, contributor, dest) = (U256::from(1), U256::from(2), U256::from(42));
            let shared = |byte: u8| {
                weighted_call(
                    Some(dest),
                    Some(Weight::from_parts(10_000_000_000, 1_024)),
                    None,
                    Pays::Yes,
                    vec![byte; 256],
                )
            };
            let stored_call = |id| {
                pallet_crowdloan::Crowdloans::<Test>::get(id)
                    .unwrap()
                    .call
                    .unwrap()
            };

            // Two new crowdloans: each `create` acquires a pick() reference and PreimageOwned.
            let (a, b) = (
                create_crowdloan(creator, shared(0xDD)),
                create_crowdloan(creator, shared(0xDD)),
            );
            let bounded = stored_call(a);
            assert!(bounded.lookup_needed() && Preimage::have(&bounded));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(a).is_some());
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(b).is_some());

            fund(contributor, a);
            fund(contributor, b);

            // Finalizing the first releases one reference; the second still has the preimage.
            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), a));
            assert_eq!(Balances::free_balance(dest), 100.into());
            assert!(Preimage::have(&bounded));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(a).is_none());
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(b).is_some());

            assert_ok!(Crowdloan::finalize(RuntimeOrigin::signed(creator), b));
            assert_eq!(Balances::free_balance(dest), 200.into());
            assert!(!Preimage::have(&bounded));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(b).is_none());

            // Dissolve path: first dissolve leaves the shared preimage; second releases it.
            let (c, d) = (
                create_crowdloan(creator, shared(0xEF)),
                create_crowdloan(creator, shared(0xEF)),
            );
            let bounded2 = stored_call(c);
            assert!(Preimage::have(&bounded2));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(c).is_some());
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(d).is_some());

            assert_ok!(Crowdloan::dissolve(RuntimeOrigin::signed(creator), c));
            assert!(Preimage::have(&bounded2));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(c).is_none());
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(d).is_some());

            assert_ok!(Crowdloan::dissolve(RuntimeOrigin::signed(creator), d));
            assert!(!Preimage::have(&bounded2));
            assert!(pallet_crowdloan::PreimageOwned::<Test>::get(d).is_none());
        });
}

#[test]
fn test_create_weight_includes_inner_call_weight() {
    TestState::default().build_and_execute(|| {
        let heavy = weighted_call(
            None,
            Some(Weight::from_parts(500_000_000_000, 10_000)),
            None,
            Pays::Yes,
            vec![0xAA; 256],
        );
        let inner_weight = heavy.get_dispatch_info().call_weight;
        let expected = <Test as pallet_crowdloan::Config>::WeightInfo::create()
            .saturating_add(pallet_crowdloan::Pallet::<Test>::preimage_lookup_weight(
                codec::Encode::encoded_size(&*heavy) as u32,
            ))
            .saturating_add(inner_weight);
        let create_call = RuntimeCall::Crowdloan(pallet_crowdloan::Call::create {
            deposit: 50.into(),
            min_contribution: 10.into(),
            cap: 100.into(),
            end: 50,
            call: Some(heavy),
            target_address: None,
        });
        assert_eq!(create_call.get_dispatch_info().call_weight, expected);
    });
}
