use frame_support::{assert_noop, assert_ok};
use node_subtensor_runtime::{
    Balances, Runtime, RuntimeCall, RuntimeEvent, RuntimeOrigin, SubtensorModule, Sudo, System,
};
use pallet_subtensor::{
    Call, ColdkeySwapAnnouncements, ColdkeySwapDestinationReservations, ColdkeySwapDisputes,
    ColdkeySwapReservedDestination, Error,
};
use sp_runtime::{
    MultiAddress,
    traits::{Dispatchable, Hash},
};
use subtensor_runtime_common::{AccountId, TaoBalance, Token};

#[test]
fn sudo_as_recovers_a_disputed_coldkey_and_reports_inner_failures() {
    sp_io::TestExternalities::default().execute_with(|| {
        System::set_block_number(1);
        let sudo = AccountId::new([1; 32]);
        let source = AccountId::new([2; 32]);
        let reserved = AccountId::new([3; 32]);
        let destination = AccountId::new([4; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);
        let hash = <Runtime as frame_system::Config>::Hashing::hash_of(&reserved);
        ColdkeySwapAnnouncements::<Runtime>::insert(&source, (1, hash));
        ColdkeySwapDisputes::<Runtime>::insert(&source, 1);
        ColdkeySwapReservedDestination::<Runtime>::insert(&source, &reserved);
        ColdkeySwapDestinationReservations::<Runtime>::insert(&reserved, &source);

        let swap = RuntimeCall::SubtensorModule(Call::swap_coldkey {
            destination_coldkey: destination.clone(),
        });
        assert_noop!(
            swap.clone().dispatch(RuntimeOrigin::signed(source.clone())),
            Error::<Runtime>::ColdkeySwapDisputed
        );

        let sudo_as = |call| {
            Sudo::sudo_as(
                RuntimeOrigin::signed(sudo.clone()),
                MultiAddress::Id(source.clone()),
                Box::new(call),
            )
        };
        assert_ok!(sudo_as(swap.clone()));
        assert!(System::events().iter().any(|record| matches!(
            record.event,
            RuntimeEvent::Sudo(pallet_sudo::Event::SudoAsDone {
                sudo_result: Err(_)
            })
        )));
        assert!(ColdkeySwapAnnouncements::<Runtime>::contains_key(&source));
        assert_eq!(
            ColdkeySwapDestinationReservations::<Runtime>::get(&reserved),
            Some(source.clone())
        );

        let amount = TaoBalance::new(1_000_000_000);
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            MultiAddress::Id(source.clone()),
            amount,
        ));
        assert_ok!(sudo_as(swap));
        System::assert_last_event(RuntimeEvent::Sudo(pallet_sudo::Event::SudoAsDone {
            sudo_result: Ok(()),
        }));
        assert_eq!(
            Balances::free_balance(&destination),
            amount.saturating_sub(SubtensorModule::get_key_swap_cost())
        );
        assert!(!ColdkeySwapAnnouncements::<Runtime>::contains_key(&source));
        assert!(!ColdkeySwapDisputes::<Runtime>::contains_key(&source));
        assert!(!ColdkeySwapReservedDestination::<Runtime>::contains_key(
            &source
        ));
        assert!(!ColdkeySwapDestinationReservations::<Runtime>::contains_key(&reserved));
    });
}
