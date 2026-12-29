use frame_support::assert_ok;
use node_subtensor_runtime::{
    Balances, Runtime, RuntimeCall, RuntimeEvent, RuntimeOrigin, SubtensorModule, Sudo, System,
};
use pallet_subtensor::Call;
use sp_runtime::MultiAddress;
use subtensor_runtime_common::{AccountId, TaoBalance, Token};

#[test]
fn sudo_as_swaps_a_coldkey_and_reports_inner_failures() {
    sp_io::TestExternalities::default().execute_with(|| {
        System::set_block_number(1);
        let sudo = AccountId::new([1; 32]);
        let source = AccountId::new([2; 32]);
        let destination = AccountId::new([4; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);

        let swap = RuntimeCall::SubtensorModule(Call::swap_coldkey {
            destination_coldkey: destination.clone(),
        });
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
    });
}
